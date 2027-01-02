//! Unified zero-poll `calloop` compositor runtime shared across DRM/KMS, nested winit,
//! offscreen GLES3, and headless backends.
//!
//! All event sources — Wayland client listener, `Display::backend().poll_fd()`, the shell's
//! sockets (`SWAYSOCK` and `POISE_AI_SOCK` of the i3 shell, through `Engine::fd_watch`),
//! `linux-drm-syncobj-v1` acquire blockers,
//! `wp_security_context_v1` listeners, XWayland lazy sockets, shutdown signal `eventfd`, and
//! backend-specific sources (DRM/udev/libinput/libseat/winit) — live on a single
//! `calloop::EventLoop<'static, PoiseState>`.
//!
//! When idle (no active animations, no held key repeat, no pending IPC/AI wait deadlines, and no
//! in-flight KMS flip watchdog), the event loop blocks indefinitely in `epoll_wait` with zero
//! timer wakeups.

use std::os::fd::OwnedFd;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use calloop::generic::Generic;
use calloop::{EventLoop, Interest, LoopHandle, Mode, PostAction, RegistrationToken};
use poise_host::control::FromPoise;
use smithay::reexports::wayland_server::{Display, ListeningSocket};
use tracing::error;

use crate::host::{HostConnection, Pretend};
use crate::safety;
use crate::state::{PoiseClientState, PoiseState};

/// How often the loop wakes while the look waits for a new window to settle.
const SETTLE_TICK_INTERVAL: Duration = Duration::from_millis(16);

/// How the Wayland listening socket should be bound.
pub enum WaylandSocketSpec {
    /// Auto-select `<prefix>-<n>` in `range` via Smithay's `ListeningSocket::bind_auto`.
    Auto {
        prefix: &'static str,
        range: std::ops::Range<usize>,
    },
    /// Bind a named socket inside `$XDG_RUNTIME_DIR` via `ListeningSocket::bind`.
    Named(String),
    /// Bind an explicit filesystem path (used by isolated test harnesses).
    ExplicitPath(PathBuf),
    /// `poise-host` has the socket, and hands over the apps.
    Host(Box<HostConnection>),
}

impl WaylandSocketSpec {
    /// The host when Poise was started by one, else `own`.
    ///
    /// # Errors
    /// The host does not accept this Poise.
    pub fn host_or(
        host: Option<&Arc<OwnedFd>>,
        config: &poise_shell::EngineConfig,
        pretend: &Pretend,
        own: impl FnOnce() -> Self,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        host.map_or_else(
            || Ok(own()),
            |fd| {
                Ok(Self::Host(Box::new(HostConnection::connect(
                    fd, config, pretend,
                )?)))
            },
        )
    }
}

/// Where the shell's sockets are: the IPC socket given, and the agents' socket given or beside it.
#[must_use]
pub fn shell_args(ipc_socket: &Path, ai_socket: Option<&Path>) -> poise_shell::ShellArgs {
    poise_shell::ShellArgs::new(ipc_socket, ai_socket)
}

/// Backend-specific hooks invoked by [`SharedRuntime::run`].
pub trait BackendLoopHooks {
    /// Answer the shell's commands for the engine, optionally with an offscreen GLES3 renderer
    /// or a lazy backend debug snapshot closure for `poisectl debug dump`.
    fn answer_engine_commands(&mut self, state: &mut PoiseState) {
        state.answer_engine_commands(None, None);
    }

    /// Runs once before the main loop enters `epoll_wait` (e.g. initial output render).
    fn on_start(&mut self, _state: &mut PoiseState) {}

    /// Runs after each `calloop` wakeup, Wayland dispatch, and IPC/AI dispatch.
    fn post_dispatch(&mut self, state: &mut PoiseState);

    /// Earliest backend wakeup deadline (e.g. active animation tick, flip watchdog, frame pacing),
    /// or `None` when the backend can sleep indefinitely until the next fd event.
    fn next_wakeup(&self, _state: &PoiseState) -> Option<Duration> {
        None
    }

    /// The loop is about to wait for `timeout` at most. Returns how long it may.
    fn wait(&self, timeout: Option<Duration>) -> Option<Duration> {
        timeout
    }

    /// The loop has been quiet for [`HEAP_TRIM_AFTER`]. Called once, until something happens again:
    /// the time to give back memory that a next frame would have freed.
    fn on_quiet(&mut self) {}

    /// External stop condition (e.g. in-process headless harness `AtomicBool`).
    fn should_stop(&self) -> bool {
        false
    }
}

/// Single-`EventLoop` runtime owning the Wayland display and listening socket. The shell's
/// sockets wake the same loop (`Engine::fd_watch`).
pub struct SharedRuntime {
    pub event_loop: EventLoop<'static, PoiseState>,
    pub loop_handle: LoopHandle<'static, PoiseState>,
    pub display: Display<PoiseState>,
    pub wayland_label: String,
    /// The shell's IPC socket (`SWAYSOCK`).
    ipc_socket: PathBuf,
    host: Option<HostConnection>,
    cleanup_wayland_path: Option<PathBuf>,
    display_poll_token: Option<RegistrationToken>,
    shutdown_token: Option<RegistrationToken>,
    wayland_listener_token: Option<RegistrationToken>,
    /// When the loop last woke for something other than its own heap trim.
    last_activity: Instant,
    /// Something happened since the heap was last given back ([`trim_heap`]).
    heap_dirty: bool,
}

/// How long the loop must have been quiet before it gives freed heap back to the system, once.
/// Later wakeups wait for something to happen again.
pub const HEAP_TRIM_AFTER: Duration = Duration::from_secs(10);

/// Give the pages of freed heap memory back to the system. glibc keeps them after large
/// transient buffers (a wallpaper decode, a capture, a reload), so a long session's heap grew to
/// about 100 MB of mostly free memory that went to swap.
fn trim_heap() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: malloc_trim has no preconditions; it only releases free memory.
    unsafe {
        libc::malloc_trim(0);
    }
}

impl SharedRuntime {
    /// Create the single `EventLoop`, Wayland `Display` and Wayland listener, registering every
    /// fd directly on the shared `calloop::EventLoop`.
    pub fn new(
        wayland_spec: WaylandSocketSpec,
        ipc_socket: &Path,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let mut display: Display<PoiseState> = Display::new()?;

        let event_loop: EventLoop<'static, PoiseState> = EventLoop::try_new()?;
        let loop_handle = event_loop.handle();

        // 1. Register Wayland client listener.
        let mut host = None;
        let (wayland_label, cleanup_wayland_path, wayland_listener_token) = match wayland_spec {
            WaylandSocketSpec::Host(connection) => {
                let label = connection.welcome.wayland_display.clone();
                host = Some(*connection);
                (label, None, None)
            }
            WaylandSocketSpec::ExplicitPath(explicit_path) => {
                if explicit_path.exists() {
                    let _ = std::fs::remove_file(&explicit_path);
                }
                if let Some(parent) = explicit_path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let listener = UnixListener::bind(&explicit_path)?;
                listener.set_nonblocking(true)?;
                let tok = loop_handle.insert_source(
                    Generic::new(listener, Interest::READ, Mode::Level),
                    |_, listener, state| {
                        while let Ok((stream, _)) = listener.accept() {
                            let data = PoiseClientState::connected_on(&stream);
                            if let Err(err) =
                                state.display_handle.insert_client(stream, Arc::new(data))
                            {
                                error!("failed to insert Wayland client: {err}");
                            }
                        }
                        Ok(PostAction::Continue)
                    },
                )?;
                (
                    explicit_path.display().to_string(),
                    Some(explicit_path),
                    Some(tok),
                )
            }
            WaylandSocketSpec::Named(name) => {
                let socket = ListeningSocket::bind(&name)?;
                let label = socket
                    .socket_name()
                    .and_then(|s| s.to_str().map(ToOwned::to_owned))
                    .unwrap_or(name);
                let tok = loop_handle.insert_source(
                    Generic::new(socket, Interest::READ, Mode::Level),
                    |_, socket, state| {
                        while let Ok(Some(stream)) = socket.accept() {
                            let data = PoiseClientState::connected_on(&stream);
                            if let Err(err) =
                                state.display_handle.insert_client(stream, Arc::new(data))
                            {
                                error!("failed to insert Wayland client: {err}");
                            }
                        }
                        Ok(PostAction::Continue)
                    },
                )?;
                (label, None, Some(tok))
            }
            WaylandSocketSpec::Auto { prefix, range } => {
                let socket = ListeningSocket::bind_auto(prefix, range)?;
                let label = socket
                    .socket_name()
                    .and_then(|s| s.to_str().map(ToOwned::to_owned))
                    .unwrap_or_else(|| format!("{prefix}-0"));
                let tok = loop_handle.insert_source(
                    Generic::new(socket, Interest::READ, Mode::Level),
                    |_, socket, state| {
                        while let Ok(Some(stream)) = socket.accept() {
                            let data = PoiseClientState::connected_on(&stream);
                            if let Err(err) =
                                state.display_handle.insert_client(stream, Arc::new(data))
                            {
                                error!("failed to insert Wayland client: {err}");
                            }
                        }
                        Ok(PostAction::Continue)
                    },
                )?;
                (label, None, Some(tok))
            }
        };

        // 2. Register Wayland Display backend epoll fd so client requests wake immediately.
        let display_poll_fd = display.backend().poll_fd().try_clone_to_owned()?;
        let display_poll_token = Some(loop_handle.insert_source(
            Generic::new(display_poll_fd, Interest::READ, Mode::Level),
            |_, _, _| Ok(PostAction::Continue),
        )?);

        // 3. Register async-signal-safe shutdown wake fd so SIGTERM/SIGINT/SIGHUP wake epoll_wait.
        let shutdown_token = safety::shutdown_wake_fd().and_then(|fd| {
            loop_handle
                .insert_source(Generic::new(fd, Interest::READ, Mode::Level), |_, _, _| {
                    Ok(PostAction::Continue)
                })
                .ok()
        });

        Ok(Self {
            event_loop,
            loop_handle,
            display,
            wayland_label,
            ipc_socket: ipc_socket.to_path_buf(),
            host,
            cleanup_wayland_path,
            display_poll_token,
            shutdown_token,
            wayland_listener_token,
            last_activity: Instant::now(),
            heap_dirty: true,
        })
    }

    /// Give `state` the output settings of the Poise before this one under `poise-host`. Call this
    /// before the outputs light up. Whether there was one.
    pub fn restore_outputs(&self, state: &mut PoiseState) -> bool {
        self.host
            .as_ref()
            .is_some_and(|host| state.restore_outputs(&host.welcome))
    }

    /// Connect the session to `state`: X11 support, and the apps when `poise-host` has them. Call
    /// this when the outputs are known, before startup commands run.
    pub fn start_session(&mut self, state: &mut PoiseState) {
        match self.host.take() {
            Some(host) => {
                // Under `poise-host` the clients of `SWAYSOCK` may connect to the host, which
                // keeps them over a switch and makes a connection to the shell for each.
                state.ipc_relayed = host.welcome.relays_ipc;
                state.start_shell();
                if state.ipc_relayed {
                    let path = &self.ipc_socket;
                    let channel = host.channel();
                    let mut channel = channel.borrow_mut();
                    channel.send(&FromPoise::IpcSocket {
                        listens: poise_shell::ipc_relay_socket(path)
                            .to_string_lossy()
                            .into_owned(),
                        path: path.to_string_lossy().into_owned(),
                    });
                    let _ = channel.flush();
                }
                state.join_host(host, &self.loop_handle);
            }
            None => {
                state.start_shell();
                state.start_xwayland(&self.loop_handle);
            }
        }
    }

    /// Compute the earliest wakeup duration across key repeat, AI wait deadlines, and backend hooks.
    /// Returns `None` when completely idle so `calloop` sleeps with zero polling.
    pub fn compute_next_wakeup(
        &self,
        state: &PoiseState,
        backend_wakeup: Option<Duration>,
    ) -> Option<Duration> {
        let mut earliest = backend_wakeup;
        let consider = |acc: &mut Option<Duration>, candidate: Option<Duration>| {
            if let Some(d) = candidate {
                *acc = Some(match *acc {
                    Some(cur) => cur.min(d),
                    None => d,
                });
            }
        };
        consider(&mut earliest, state.next_key_repeat_deadline());
        consider(&mut earliest, state.next_pointer_hide());
        consider(&mut earliest, state.next_suspend());
        consider(&mut earliest, state.next_long_wait());
        consider(&mut earliest, state.next_idle());
        consider(&mut earliest, state.next_keep_ready());
        // A new window settling: wake each frame until it commits or its timeout passes.
        consider(
            &mut earliest,
            state.look_settling().then_some(SETTLE_TICK_INTERVAL),
        );
        consider(&mut earliest, state.next_host_deadline());
        earliest
    }

    /// Run the unified zero-poll event loop until `state.running` becomes false, a shutdown signal
    /// arrives, or `hooks.should_stop()` returns true.
    pub fn run<H: BackendLoopHooks>(
        mut self,
        state: &mut PoiseState,
        hooks: &mut H,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut started = false;
        if state.hold_frames().is_none() {
            hooks.on_start(state);
            // Ready means that the first frame is out and the startup commands have run: a Poise
            // that dies before that has not started the session.
            state.host_ready();
            started = true;
        }
        state.report_to_host();
        let _ = self.display.flush_clients();
        let mut turn = turn::Turn::new(&self.loop_handle);

        while state.running && !safety::shutdown_requested() && !hooks.should_stop() {
            let holding = (!started).then(|| state.hold_frames().unwrap_or_default());
            let wakeup = holding.or_else(|| hooks.next_wakeup(state));
            let mut timeout = hooks.wait(self.compute_next_wakeup(state, wakeup));
            // About to sleep until something happens. Once the loop has been quiet for
            // HEAP_TRIM_AFTER, give freed memory back to the system: at most one wakeup after
            // activity stops, and none again until something else happens.
            let mut trim_due = None;
            if timeout.is_none() && self.heap_dirty {
                let quiet = self.last_activity.elapsed();
                if quiet >= HEAP_TRIM_AFTER {
                    hooks.on_quiet();
                    trim_heap();
                    self.heap_dirty = false;
                } else {
                    timeout = Some(HEAP_TRIM_AFTER - quiet);
                    trim_due = Some(self.last_activity + HEAP_TRIM_AFTER);
                }
            }
            turn.ends();
            self.event_loop.dispatch(timeout, state)?;
            turn.events_done();
            if trim_due.is_none_or(|due| Instant::now() < due) {
                self.last_activity = Instant::now();
                self.heap_dirty = true;
            }

            if !state.running || safety::shutdown_requested() || hooks.should_stop() {
                break;
            }

            // A device came in with the events above. What follows may already send to the apps.
            state.save_new_touchscreen();
            let _ = self.display.dispatch_clients(state);
            state.notice_ended_constraint();
            turn.done("requests of the apps");
            state.flush_scene_sync();
            state.clients.finish_requests();
            state.tick_key_repeat();
            state.tick_pointer_hide();
            state.tick_suspend();
            state.tell_long_waits();
            state.tick_idle();
            state.tick_keep_ready();

            // The shell answers what waits on its sockets (non-blocking) and sends its events.
            // The engine answers its part after `post_dispatch`, so that a command sees what
            // the commands before it queued (an output change, a frame to capture).
            state.poll_shell();
            turn.done("the shell");

            // Before the frame: an app starts on what it was told while this one is drawn.
            let _ = self.display.flush_clients();

            // Let the backend upload textures, reconcile outputs, and present frames/cursors.
            if started {
                hooks.post_dispatch(state);
            } else if state.hold_frames().is_none() {
                hooks.on_start(state);
                state.host_ready();
                started = true;
            }

            turn.done("the frame and the outputs");

            // Send what `post_dispatch` caused (output reconcile, captures, agents' waits), and
            // answer the engine's commands, through the backend hook so debug snapshots stay
            // lazy.
            state.poll_shell();
            hooks.answer_engine_commands(state);
            turn.done("answers to commands");
            state.report_to_host();
            let _ = self.display.flush_clients();
            turn.done("the state for poise-host");
        }
        state.leave_host(!state.running);

        // Remove calloop registrations cleanly before `display` and listeners drop.
        if let Some(tok) = self.display_poll_token.take() {
            self.loop_handle.remove(tok);
        }
        if let Some(tok) = self.shutdown_token.take() {
            self.loop_handle.remove(tok);
        }
        if let Some(tok) = self.wayland_listener_token.take() {
            self.loop_handle.remove(tok);
        }
        if let Some(path) = self.cleanup_wayland_path.take() {
            let _ = std::fs::remove_file(path);
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests;
mod turn;
