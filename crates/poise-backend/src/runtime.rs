//! Unified zero-poll `calloop` compositor runtime shared across DRM/KMS, nested winit,
//! offscreen GLES3, and headless backends.
//!
//! All event sources — Wayland client listener, `Display::backend().poll_fd()`, the shell's
//! sockets (`SWAYSOCK` and `POISE_AI_SOCK` of the i3 shell, through `Engine::fd_watch`),
//! `IdleNotifierState`, `linux-drm-syncobj-v1` acquire blockers,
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
use smithay::reexports::wayland_server::{Display, ListeningSocket};
use tracing::error;

use crate::host::{HostConnection, Pretend};
use crate::safety;
use crate::state::{PoiseClientState, PoiseState};
use poise_host::control::FromPoise;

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

        while state.running && !safety::shutdown_requested() && !hooks.should_stop() {
            let holding = (!started).then(|| state.hold_frames().unwrap_or_default());
            let wakeup = holding.or_else(|| hooks.next_wakeup(state));
            let mut timeout = self.compute_next_wakeup(state, wakeup);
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
            self.event_loop.dispatch(timeout, state)?;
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
            state.flush_scene_sync();
            state.finish_new_pointers();
            state.color_management_state.flush_pending_infos();
            state.tick_key_repeat();
            state.tick_pointer_hide();
            state.tick_suspend();

            // The shell answers what waits on its sockets (non-blocking) and sends its events.
            // The engine answers its part after `post_dispatch`, so that a command sees what
            // the commands before it queued (an output change, a frame to capture).
            state.poll_shell();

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

            // Send what `post_dispatch` caused (output reconcile, captures, agents' waits), and
            // answer the engine's commands, through the backend hook so debug snapshots stay
            // lazy.
            state.poll_shell();
            hooks.answer_engine_commands(state);
            state.prune_restored_selections();
            state.report_to_host();
            let _ = self.display.flush_clients();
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
mod tests {
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::{AtomicBool, Ordering};

    use poise_math::Point;
    use poise_scene::BufferHandle;
    use poise_shell_i3::ShellI3;
    use poise_wm::WmCommand;

    /// The i3 shell these tests run.
    fn i3(state: &mut PoiseState) -> &mut ShellI3 {
        state.shell.downcast_mut().expect("the i3 shell")
    }
    use smithay::backend::renderer::sync::{Fence, Interrupted, SyncPoint};
    use smithay::backend::renderer::utils::Buffer as RendererBuffer;
    use smithay::reexports::wayland_server::Resource;
    use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
    use smithay::wayland::single_pixel_buffer::SinglePixelBufferUserData;

    use super::*;

    /// Test `Fence` backed by a Linux `eventfd` so we can simulate an in-flight GPU finish fence
    /// without requiring GPU hardware.
    #[derive(Debug)]
    struct EventfdFenceInner {
        fd: OwnedFd,
        signaled: AtomicBool,
    }

    #[derive(Debug, Clone)]
    struct EventfdFence(Arc<EventfdFenceInner>);

    impl EventfdFence {
        fn new() -> Self {
            // SAFETY: `eventfd` with EFD_NONBLOCK | EFD_CLOEXEC has no memory preconditions.
            let raw = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
            assert!(raw >= 0, "eventfd failed");
            // SAFETY: `raw` is a valid freshly created fd.
            let fd = unsafe { OwnedFd::from_raw_fd(raw) };
            Self(Arc::new(EventfdFenceInner {
                fd,
                signaled: AtomicBool::new(false),
            }))
        }

        fn signal(&self) {
            self.0.signaled.store(true, Ordering::Release);
            let val: u64 = 1;
            // SAFETY: `write` on a valid eventfd with an 8-byte stack integer.
            let n = unsafe {
                libc::write(
                    self.0.fd.as_raw_fd(),
                    (&raw const val).cast(),
                    std::mem::size_of::<u64>(),
                )
            };
            assert_eq!(n, 8);
        }
    }

    impl Fence for EventfdFence {
        fn is_signaled(&self) -> bool {
            self.0.signaled.load(Ordering::Acquire)
        }

        fn wait(&self) -> Result<(), Interrupted> {
            Ok(())
        }

        fn is_exportable(&self) -> bool {
            true
        }

        fn export(&self) -> Option<OwnedFd> {
            // SAFETY: `fcntl(F_DUPFD_CLOEXEC)` on our open eventfd.
            let dup = unsafe { libc::fcntl(self.0.fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
            (dup >= 0).then(|| unsafe { OwnedFd::from_raw_fd(dup) })
        }
    }

    fn make_test_runtime_and_state() -> (tempfile::TempDir, SharedRuntime, PoiseState) {
        make_test_session(poise_config::PoiseConfig::default())
    }

    fn make_test_session(
        mut config: poise_config::PoiseConfig,
    ) -> (tempfile::TempDir, SharedRuntime, PoiseState) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let wl_sock = tmp.path().join("wayland-test.sock");
        let ipc_sock = tmp.path().join("sway.sock");
        let ai_sock = tmp.path().join("ai.sock");
        let runtime = SharedRuntime::new(WaylandSocketSpec::ExplicitPath(wl_sock), &ipc_sock)
            .expect("create shared runtime");
        // Windows jump into place, as the backend tests have always had it.
        config.appearance.animate_layout = false;
        let shell = poise_shell_i3::ShellI3::factory(config, None)
            .make(&shell_args(&ipc_sock, Some(&ai_sock)));
        let mut state = PoiseState::new(
            runtime.display.handle(),
            runtime.loop_handle.clone(),
            shell,
            runtime.wayland_label.clone(),
            "OUT-1",
            1280,
            720,
        );
        state.start_shell();
        (tmp, runtime, state)
    }

    /// What the apps are told in a turn of the loop is out before the backend draws in it.
    #[test]
    fn apps_hear_before_the_frame_is_drawn() {
        use std::io::{Read, Write};

        struct Hooks {
            app: UnixStream,
            heard: Vec<u8>,
            turns: u32,
        }
        impl BackendLoopHooks for Hooks {
            fn on_start(&mut self, _: &mut PoiseState) {
                // `wl_display.sync` with callback 2.
                let words = [1_u32, 12 << 16, 2];
                let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_ne_bytes()).collect();
                self.app.write_all(&bytes).expect("the app asks");
            }
            fn post_dispatch(&mut self, _: &mut PoiseState) {
                self.turns += 1;
                let mut buf = [0; 256];
                if let Ok(n) = self.app.read(&mut buf) {
                    self.heard.extend(&buf[..n]);
                }
            }
            fn next_wakeup(&self, _: &PoiseState) -> Option<Duration> {
                Some(Duration::from_millis(5))
            }
            fn should_stop(&self) -> bool {
                // The turn that read the request must have answered it before `post_dispatch`.
                !self.heard.is_empty() || self.turns > 200
            }
        }

        let (_tmp, runtime, mut state) = make_test_runtime_and_state();
        let (app, server) = UnixStream::pair().expect("a socket");
        app.set_nonblocking(true).expect("no waiting");
        state
            .display_handle
            .insert_client(server, Arc::new(PoiseClientState::default()))
            .expect("the app connects");
        let mut hooks = Hooks {
            app,
            heard: Vec::new(),
            turns: 0,
        };
        runtime.run(&mut state, &mut hooks).expect("the loop runs");
        assert!(
            !hooks.heard.is_empty(),
            "no answer in {} turns",
            hooks.turns
        );
        assert_eq!(hooks.turns, 1, "the answer came after a frame");
    }

    #[test]
    fn held_input_only_switches_the_vt() {
        use smithay::backend::input::KeyState::{Pressed, Released};
        const CTRL: u32 = 37;
        const ALT: u32 = 64;
        const SUPER: u32 = 133;
        const KEY_2: u32 = 11;
        const F2: u32 = 68;
        let (_tmp, _runtime, mut state) = make_test_runtime_and_state();
        let key = |state: &mut PoiseState, code: u32, dir| state.forward_key(code.into(), dir, 0);

        let chord = |state: &mut PoiseState| {
            for (code, dir) in [
                (SUPER, Pressed),
                (KEY_2, Pressed),
                (KEY_2, Released),
                (SUPER, Released),
            ] {
                key(state, code, dir);
            }
            i3(state).wm.active_workspace_id()
        };

        let first = i3(&mut state).wm.active_workspace_id();
        state.input_held = true;
        assert_eq!(chord(&mut state), first, "no other binding runs");
        assert_eq!(state.pending_vt_switch, None);

        for code in [CTRL, ALT, F2] {
            key(&mut state, code, Pressed);
        }
        assert_eq!(state.pending_vt_switch.take(), Some(2));

        // Released after the screens came back: the client never saw the press.
        state.input_held = false;
        for code in [F2, ALT, CTRL] {
            key(&mut state, code, Released);
        }
        for code in [CTRL, ALT, F2] {
            key(&mut state, code, Pressed);
        }
        assert_eq!(state.pending_vt_switch, Some(2), "keys work again");
        for code in [F2, ALT, CTRL] {
            key(&mut state, code, Released);
        }
        assert_ne!(chord(&mut state), first, "bindings work again");
    }

    const SUPER: u32 = 133;
    const KEY_Y: u32 = 29;
    const KEY_N: u32 = 57;

    /// A session with `poise_approve` and `poise_reject` on Super+y and Super+n, whose agent
    /// waits to go to workspace 7.
    fn waiting_agent(commands: &str) -> (tempfile::TempDir, SharedRuntime, PoiseState) {
        let config = poise_config::PoiseConfig::from_sway_config(
            "bindsym Mod4+y poise_approve\nbindsym Mod4+n poise_reject\n\
             bindsym --locked Mod4+Shift+y poise_approve\n",
        );
        let (tmp, runtime, mut state) = make_test_session(config);
        state.manual_clock_ms = Some(10_000);
        ask(&mut state, commands);
        (tmp, runtime, state)
    }

    fn ask(state: &mut PoiseState, commands: &str) {
        i3(state).ai.approval_queue.enqueue(
            "claude",
            Some("tok-1".to_string()),
            "ai.run_commands",
            serde_json::json!({ "commands": commands }).to_string(),
            format!("Run commands: {commands}"),
            None,
            Vec::new(),
            10_000,
            None,
            None,
            std::collections::BTreeMap::new(),
            None,
        );
    }

    /// Draw a frame, show it, and let `ms` go by.
    fn show(state: &mut PoiseState, ms: u64) {
        state.sync_scene(0.0);
        state.record_frame(0, false);
        *state.manual_clock_ms.as_mut().unwrap() += ms;
    }

    fn press_with_super(state: &mut PoiseState, code: u32) {
        use smithay::backend::input::KeyState::{Pressed, Released};
        for (code, dir) in [
            (SUPER, Pressed),
            (code, Pressed),
            (code, Released),
            (SUPER, Released),
        ] {
            state.forward_key(code.into(), dir, 0);
        }
    }

    fn waiting(state: &mut PoiseState) -> usize {
        i3(state).ai.approval_queue.pending_count()
    }

    fn workspace(state: &mut PoiseState) -> String {
        let wm = &i3(state).wm;
        wm.workspaces[&wm.active_workspace_id().unwrap()]
            .name
            .clone()
    }

    /// The texts that the shell draws over everything.
    fn labels(state: &PoiseState) -> Vec<String> {
        let nodes = state.scene.collect_paint_order();
        let text = nodes.iter().filter_map(|n| match &n.kind {
            poise_scene::SceneNodeKind::TextLabel { text, .. } => Some(text.clone()),
            _ => None,
        });
        text.collect()
    }

    #[test]
    fn a_key_answers_the_request_that_was_on_the_screen_for_half_a_second() {
        let (_tmp, _runtime, mut state) = waiting_agent("workspace 7");
        press_with_super(&mut state, KEY_Y);
        assert_eq!(waiting(&mut state), 1, "nothing was on the screen yet");
        show(&mut state, 499);
        assert_eq!(
            labels(&state),
            [
                "claude asks: Run commands: workspace 7",
                "Super+y: yes, Super+n: no"
            ]
        );
        press_with_super(&mut state, KEY_Y);
        assert_eq!(waiting(&mut state), 1, "too soon to have read it");
        show(&mut state, 1);
        press_with_super(&mut state, KEY_Y);
        assert_eq!(waiting(&mut state), 0);
        assert_eq!(workspace(&mut state), "7");
        state.sync_scene(0.0);
        assert!(labels(&state).is_empty());

        // The next one needs its own time, however long the key stays down.
        ask(&mut state, "workspace 8");
        ask(&mut state, "workspace 9");
        show(&mut state, 600);
        press_with_super(&mut state, KEY_N);
        assert_eq!(
            (waiting(&mut state), workspace(&mut state).as_str()),
            (1, "7")
        );
        press_with_super(&mut state, KEY_Y);
        assert_eq!(waiting(&mut state), 1);
        show(&mut state, 500);
        press_with_super(&mut state, KEY_Y);
        assert_eq!(
            (waiting(&mut state), workspace(&mut state).as_str()),
            (0, "9")
        );
    }

    #[test]
    fn a_new_request_waits_its_turn() {
        let (_tmp, _runtime, mut state) = waiting_agent("workspace 7");
        show(&mut state, 600);
        ask(&mut state, "exec evil");
        press_with_super(&mut state, KEY_Y);
        assert_eq!(
            (waiting(&mut state), workspace(&mut state).as_str()),
            (1, "7")
        );
        assert_eq!(
            i3(&mut state)
                .ai
                .approval_queue
                .pending()
                .next()
                .unwrap()
                .summary,
            "Run commands: exec evil"
        );
    }

    /// No socket, virtual keyboard or key repeat answers for the owner.
    #[test]
    fn only_a_device_answers_a_request() {
        use poise_shell::{KeyId, KeyReading, KeyReadings, Modifiers};
        use smithay::backend::input::KeyState::{Pressed, Released};
        let (_tmp, _runtime, mut state) = waiting_agent("workspace 7");
        show(&mut state, 600);
        for (code, down) in [(125_u32, 1), (21, 1), (21, 0), (125, 0)] {
            let done = state.handle_input_ipc_command(&format!("poise_key {code} {down}"));
            assert!(done.is_some());
        }
        assert_eq!(waiting(&mut state), 1, "a command that sends keys");

        let reading = KeyReading {
            modifiers: Modifiers::SUPER,
            key: "y".to_string(),
        };
        let readings = KeyReadings {
            binding: vec![reading.clone()],
            text: reading,
        };
        for pressed in [true, false] {
            let id = KeyId {
                source: 1,
                code: 29,
            };
            let _ = state.route_key(id, &readings, pressed);
            state.finish_key();
        }
        assert_eq!(waiting(&mut state), 1, "a virtual keyboard");

        for command in ["poise_approve", "poise_reject", "nop; poise_approve"] {
            let (_, results) = i3(&mut state).wm.run_commands(command);
            assert!(results.iter().any(Result::is_err), "{command}");
        }
        assert_eq!(waiting(&mut state), 1, "a command");

        // The key is held over the answer, and the next request comes on the screen.
        ask(&mut state, "workspace 8");
        state.forward_key(SUPER.into(), Pressed, 0);
        state.forward_key(KEY_Y.into(), Pressed, 0);
        assert_eq!(
            (waiting(&mut state), workspace(&mut state).as_str()),
            (1, "7")
        );
        for _ in 0..5 {
            show(&mut state, 600);
            state.tick_key_repeat();
        }
        state.forward_key(KEY_Y.into(), Released, 0);
        state.forward_key(SUPER.into(), Released, 0);
        assert_eq!(
            (waiting(&mut state), workspace(&mut state).as_str()),
            (1, "7")
        );
    }

    #[test]
    fn no_key_answers_a_request_behind_the_lock_or_right_after_it() {
        use crate::state::SessionLockStatus;
        use smithay::backend::input::KeyState::{Pressed, Released};
        const SHIFT: u32 = 50;
        let (_tmp, _runtime, mut state) = waiting_agent("workspace 7");
        show(&mut state, 600);
        let lock = |state: &mut PoiseState, status| {
            state.session_lock = status;
            state.sync_world_lock();
            state.deliver(&poise_shell::Event::LockChanged);
        };
        let locked = SessionLockStatus::Locked {
            owner: None,
            surfaces: std::collections::HashMap::new(),
        };
        lock(&mut state, locked);
        for _ in 0..2 {
            press_with_super(&mut state, KEY_Y);
            state.forward_key(SHIFT.into(), Pressed, 0);
            press_with_super(&mut state, KEY_Y);
            state.forward_key(SHIFT.into(), Released, 0);
            show(&mut state, 600);
        }
        assert!(labels(&state).is_empty(), "{:?}", labels(&state));
        assert_eq!(waiting(&mut state), 1);

        lock(&mut state, SessionLockStatus::Unlocked);
        press_with_super(&mut state, KEY_Y);
        assert_eq!(
            waiting(&mut state),
            1,
            "read before the lock does not count"
        );
        show(&mut state, 500);
        press_with_super(&mut state, KEY_Y);
        assert_eq!(waiting(&mut state), 0);
    }

    #[test]
    fn a_request_that_does_not_fit_is_not_approved_by_a_key() {
        let commands = format!("workspace 7; {}exec evil", "nop; ".repeat(100));
        let (_tmp, _runtime, mut state) = waiting_agent(&commands);
        show(&mut state, 600);
        assert!(labels(&state)[0].ends_with('…'));
        assert!(labels(&state)[1].starts_with("too long to show here"));
        press_with_super(&mut state, KEY_Y);
        assert_eq!(waiting(&mut state), 1);
        press_with_super(&mut state, KEY_N);
        assert_eq!(waiting(&mut state), 0);
        assert_eq!(workspace(&mut state), "1");
    }

    /// The agent wrote the text: nothing in it may be hidden or turn the line around.
    #[test]
    fn a_request_shows_what_is_hidden_in_it() {
        let (_tmp, _runtime, mut state) = waiting_agent("exec a\n\u{202e}b\u{200b}");
        show(&mut state, 0);
        assert_eq!(labels(&state)[0], "claude asks: Run commands: exec a⏎□b□");
    }

    /// The title is the app's: it is named, and a long one leaves the owner the yes key.
    #[test]
    fn a_request_for_a_picture_names_the_window() {
        let (_tmp, _runtime, mut state) = waiting_agent("exec a");
        let shell = i3(&mut state);
        let (window, _) = shell.wm.open_window("t".repeat(300), "bank");
        let queue = &mut shell.ai.approval_queue;
        queue.mark_rejected("apr-1", None, "owner", 10_000).unwrap();
        queue.enqueue(
            "claude",
            Some("tok-1".to_string()),
            "ai.capture_window",
            serde_json::json!({ "window_id": window.raw() }).to_string(),
            String::new(),
            None,
            vec![window.raw()],
            10_000,
            None,
            None,
            std::collections::BTreeMap::new(),
            None,
        );
        show(&mut state, 0);
        let labels = labels(&state);
        let line = format!("claude asks: Take a picture of bank, “{}…”", "t".repeat(60));
        assert_eq!(labels[0], line);
        assert!(labels[1].contains(": yes"), "{labels:?}");
    }

    /// An output command waits for the backend. A screen plugged in or out meanwhile lays the
    /// outputs out again with what the command sets; a reload goes back to the config.
    #[test]
    fn a_hotplug_keeps_an_output_command_that_waits_and_a_reload_drops_it() {
        use poise_types::OutputDirective;
        let (_tmp, _runtime, mut state) = make_test_runtime_and_state();
        state.process_virtual_output_requests();
        let position = |state: &PoiseState| {
            let set = state.output_mgmt.overrides.get("OUT-1");
            (
                set.and_then(|o| o.position),
                state.output_mgmt.heads["OUT-1"].position,
            )
        };

        state.request_output_directives("OUT-1", &[OutputDirective::Position { x: 600, y: 40 }]);
        state.request_output_reconcile();
        state.process_virtual_output_requests();
        assert_eq!(position(&state), (Some((600, 40)), (600, 40)), "hotplug");

        state.request_output_directives("OUT-1", &[OutputDirective::Position { x: 10, y: 10 }]);
        state.reload_outputs();
        state.process_virtual_output_requests();
        assert_eq!(position(&state), (None, (0, 0)), "reload");
    }

    /// `hdr try` goes back by itself to what was set before, and only `hdr on` keeps HDR.
    #[test]
    fn hdr_try_goes_back_unless_it_is_kept() {
        use poise_types::OutputDirective::{self, Hdr, HdrTry, Scale};
        let (_tmp, mut runtime, mut state) = make_test_runtime_and_state();
        state.process_virtual_output_requests();
        let ask = |state: &mut PoiseState, what: OutputDirective| {
            state.request_output_directives("OUT-1", &[what]);
            state.process_virtual_output_requests();
        };
        let hdr = |state: &PoiseState| {
            let set = state.output_mgmt.overrides.get("OUT-1");
            set.and_then(|o| o.hdr)
        };
        let saved = |state: &PoiseState| state.output_mgmt.lasting_overrides()["OUT-1"].hdr;
        // Longer than a try lasts in tests.
        let mut wait = |state: &mut PoiseState| {
            let until = std::time::Instant::now() + Duration::from_millis(150);
            while let Some(left) = until.checked_duration_since(std::time::Instant::now()) {
                runtime.event_loop.dispatch(Some(left), state).unwrap();
            }
            state.process_virtual_output_requests();
        };

        for before in [None, Some(false)] {
            if let Some(on) = before {
                ask(&mut state, Hdr(on));
            }
            ask(&mut state, HdrTry);
            ask(&mut state, HdrTry);
            ask(&mut state, Scale(1.5));
            assert_eq!(hdr(&state), Some(true));
            assert_eq!(saved(&state), before, "a live switch does not keep a try");
            wait(&mut state);
            assert_eq!(hdr(&state), before, "nobody kept it");
            assert_eq!(state.output_mgmt.heads["OUT-1"].scale, 1.5);
        }

        ask(&mut state, HdrTry);
        ask(&mut state, Hdr(true));
        assert_eq!(saved(&state), Some(true));
        wait(&mut state);
        assert_eq!(hdr(&state), Some(true), "kept");

        ask(&mut state, HdrTry);
        state.reload_outputs();
        state.process_virtual_output_requests();
        ask(&mut state, Scale(1.5));
        wait(&mut state);
        assert_eq!(
            hdr(&state),
            None,
            "a reload ends the try, and what was before it"
        );
    }

    #[test]
    fn emergency_exit_works_while_input_is_held() {
        use crate::drm::health::EmergencyChord;
        use crate::keys::PhysicalKey;
        use smithay::backend::input::KeyState::{Pressed, Released};
        const CTRL: u32 = 37;
        const ALT: u32 = 64;
        const SHIFT: u32 = 50;
        const ESCAPE: u32 = 9;
        const F2: u32 = 68;
        let (_tmp, _runtime, mut state) = make_test_runtime_and_state();
        let mut chord = EmergencyChord::default();
        state.hold_input();
        let mut key = |state: &mut PoiseState, code: u32, dir| {
            state.physical_key(&mut chord, code.into(), dir, 0)
        };
        assert_eq!(key(&mut state, CTRL, Pressed), PhysicalKey::Done);
        assert_eq!(key(&mut state, ALT, Pressed), PhysicalKey::Done);
        assert_eq!(key(&mut state, F2, Pressed), PhysicalKey::SwitchVt(2));
        assert_eq!(key(&mut state, F2, Released), PhysicalKey::Done);
        assert_eq!(key(&mut state, SHIFT, Pressed), PhysicalKey::Done);
        assert_eq!(key(&mut state, ESCAPE, Pressed), PhysicalKey::EmergencyExit);
    }

    #[test]
    fn idle_runtime_sleeps_with_zero_polling_timeout() {
        let (_tmp, runtime, state) = make_test_runtime_and_state();
        assert_eq!(
            runtime.compute_next_wakeup(&state, None),
            None,
            "idle compositor must pass timeout=None to epoll_wait (zero polling)"
        );
        assert_eq!(
            runtime.compute_next_wakeup(&state, Some(Duration::from_millis(8))),
            Some(Duration::from_millis(8)),
            "active backend deadline must be honored"
        );
    }

    #[test]
    fn cursor_motion_does_not_dirty_scene_damage() {
        let (_tmp, _runtime, mut state) = make_test_runtime_and_state();
        state.sync_scene(0.0);
        state.scene.damage.clear();
        assert!(!state.scene.damage.is_dirty());

        state.forward_pointer_motion(Point::new(320.0, 240.0), 10);
        state.forward_pointer_motion(Point::new(640.0, 360.0), 20);
        assert!(
            !state.scene.damage.is_dirty(),
            "cursor-only pointer motion must not inject full-desktop scene damage"
        );
    }

    /// A mouse that reports 1000 times a second moves a held window once a frame: the shell hears
    /// of the newest place right before the frame, or before the button that lets go.
    #[test]
    fn motion_of_a_held_window_waits_for_the_frame() {
        const LEFT: u32 = 0x110;
        let (_tmp, _runtime, mut state) = make_test_runtime_and_state();
        let (win, _) = i3(&mut state).wm.open_window("held", "app");
        i3(&mut state).wm.run_commands(
            "floating enable; resize set 300 200; move absolute position 100 100; floating_snap off",
        );
        state.sync_scene(0.0);
        let rect = |state: &mut PoiseState| {
            let wm = &i3(state).wm;
            wm.containers[&wm.window_to_node[&win]].rect
        };
        let start = rect(&mut state);
        state.forward_pointer_motion(Point::new(200.0, 150.0), 0);
        // The client asks for it, as when its title bar is dragged.
        let event = poise_shell::Event::Request {
            window: win,
            request: poise_shell::Request::Move,
        };
        let _ = state.call_shell(|shell, me, fx| shell.event(me, &event, fx));
        assert!(state.shell_pointer_capture && state.plan.dragging);

        for i in 1..=8_u8 {
            state.forward_pointer_motion(Point::new(200.0 + f32::from(i), 150.0), u32::from(i));
        }
        assert!(state.held_motion_waits());
        assert_eq!(rect(&mut state), start, "nothing moves between frames");
        state.sync_scene(0.0);
        assert!(!state.held_motion_waits());
        let moved = rect(&mut state);
        assert_eq!((moved.x, moved.y), (start.x + 8.0, start.y));
        let frame = state.window_plan(win).expect("planned").frame;
        assert_eq!(frame, moved, "the engine knows the new place too");

        // Let go before the next frame: it stays at the last place, not the last frame's.
        state.forward_pointer_motion(Point::new(250.0, 170.0), 9);
        state.forward_pointer_button(LEFT, false, 10);
        let end = rect(&mut state);
        assert_eq!((end.x, end.y), (start.x + 50.0, start.y + 20.0));
        assert!(!state.held_motion_waits());
    }

    #[test]
    fn per_output_visibility_isolates_outputs_and_excludes_hidden_workspaces() {
        let (_tmp, _runtime, mut state) = make_test_runtime_and_state();
        let out_a = state.primary_output_id.expect("primary output");
        let out_b = state.add_managed_output(
            "OUT-2",
            1280,
            720,
            60_000,
            (0, 0),
            ["Test", "B", ""],
            (1280, 0),
            1.0,
        );
        let ws_a = i3(&mut state).wm.outputs[&out_a].active_workspace;
        let ws_b = i3(&mut state).wm.outputs[&out_b].active_workspace;
        let ws_a_name = i3(&mut state).wm.workspaces[&ws_a].name.clone();
        let ws_b_name = i3(&mut state).wm.workspaces[&ws_b].name.clone();

        let sid_a = state.scene.surfaces.create_surface();
        let sid_b = state.scene.surfaces.create_surface();
        let sid_hidden = state.scene.surfaces.create_surface();

        let (win_a, _) = i3(&mut state)
            .wm
            .open_window_on_workspace(ws_a, "A", "a")
            .expect("win_a");
        let (win_b, _) = i3(&mut state)
            .wm
            .open_window_on_workspace(ws_b, "B", "b")
            .expect("win_b");
        let _ = i3(&mut state)
            .wm
            .apply(WmCommand::FocusWorkspace("hidden".into()));
        let ws_hidden = i3(&mut state).wm.active_workspace_id().expect("ws_hidden");
        let (win_hidden, _) = i3(&mut state)
            .wm
            .open_window_on_workspace(ws_hidden, "Hidden", "h")
            .expect("win_hidden");
        let _ = i3(&mut state)
            .wm
            .apply(WmCommand::FocusWorkspace(ws_b_name));
        let _ = i3(&mut state)
            .wm
            .apply(WmCommand::FocusWorkspace(ws_a_name));

        i3(&mut state).look.bind_surface(win_a, sid_a);
        i3(&mut state).look.bind_surface(win_b, sid_b);
        i3(&mut state).look.bind_surface(win_hidden, sid_hidden);
        for (idx, sid) in [sid_a, sid_b, sid_hidden].into_iter().enumerate() {
            state.scene.surfaces.commit_buffer(
                sid,
                Some(BufferHandle {
                    id: (idx + 1) as u64,
                    width: 640,
                    height: 360,
                    opaque: true,
                    generation: 1,
                }),
                Vec::new(),
            );
        }
        state.sync_scene(0.0);

        let vis_a = state.visible_surfaces_on_output(out_a);
        let vis_b = state.visible_surfaces_on_output(out_b);

        assert!(vis_a.contains(&sid_a), "OUT-1 must see window A");
        assert!(!vis_a.contains(&sid_b), "OUT-1 must NOT see window B");
        assert!(
            !vis_a.contains(&sid_hidden),
            "OUT-1 must NOT see hidden workspace window"
        );

        assert!(vis_b.contains(&sid_b), "OUT-2 must see window B");
        assert!(!vis_b.contains(&sid_a), "OUT-2 must NOT see window A");
        assert!(
            !vis_b.contains(&sid_hidden),
            "OUT-2 must NOT see hidden workspace window"
        );
    }

    #[test]
    fn explicit_sync_retains_buffer_until_fence_fd_signals() {
        let (_tmp, mut runtime, mut state) = make_test_runtime_and_state();
        let (server_sock, _client_sock) = UnixStream::pair().expect("socket pair");
        let client = runtime
            .display
            .handle()
            .insert_client(server_sock, Arc::new(PoiseClientState::default()))
            .expect("insert client");

        let fence = EventfdFence::new();
        let sync_point = SyncPoint::from(fence.clone());

        let wl_buf = client
            .create_resource::<WlBuffer, _, PoiseState>(
                &runtime.display.handle(),
                1,
                SinglePixelBufferUserData {
                    r: 0,
                    g: 0,
                    b: 0,
                    a: u32::MAX,
                },
            )
            .expect("create wl_buffer");
        let renderer_buf = RendererBuffer::with_implicit(wl_buf);

        assert_eq!(state.in_flight_gl_releases.load(Ordering::Relaxed), 0);
        let retained = state.retain_buffers_until_fence(vec![renderer_buf], &sync_point);
        assert!(
            retained,
            "exportable unsignaled fence must retain asynchronously"
        );
        assert_eq!(state.in_flight_gl_releases.load(Ordering::Relaxed), 1);

        // Dispatch before signaling: buffer MUST remain retained!
        runtime
            .event_loop
            .dispatch(Some(Duration::from_millis(5)), &mut state)
            .expect("dispatch before signal");
        assert_eq!(
            state.in_flight_gl_releases.load(Ordering::Relaxed),
            1,
            "buffer must not be released while GPU finish fence is unsignaled"
        );

        // Signal fence: calloop wakes immediately and drops the retained `RendererBuffer`.
        fence.signal();
        runtime
            .event_loop
            .dispatch(Some(Duration::from_millis(50)), &mut state)
            .expect("dispatch after signal");
        assert_eq!(
            state.in_flight_gl_releases.load(Ordering::Relaxed),
            0,
            "buffer must be released immediately once GPU finish fence signals"
        );
    }

    #[test]
    fn forget_surface_purges_surface_maps_and_pending_uploads() {
        let (_tmp, runtime, mut state) = make_test_runtime_and_state();
        let (server_sock, _client_sock) = UnixStream::pair().expect("socket pair");
        let client = runtime
            .display
            .handle()
            .insert_client(server_sock, Arc::new(PoiseClientState::default()))
            .expect("insert client");

        let dummy_res = client
            .create_resource::<WlBuffer, _, PoiseState>(
                &runtime.display.handle(),
                1,
                SinglePixelBufferUserData {
                    r: u32::MAX,
                    g: 0,
                    b: 0,
                    a: u32::MAX,
                },
            )
            .expect("create resource id");
        let key = dummy_res.id();
        let sid = state.scene.surfaces.create_surface();
        state.surface_to_id.insert(key.clone(), sid);
        let buf_id = 999u64;
        state.scene.surfaces.commit_buffer(
            sid,
            Some(BufferHandle {
                id: buf_id,
                width: 32,
                height: 32,
                opaque: false,
                generation: 1,
            }),
            Vec::new(),
        );
        state.surface_latest_buffer.insert(sid, buf_id);
        state
            .pending_shm_uploads
            .push(crate::state::PendingShmUpload::SinglePixel {
                surface_id: sid,
                buffer_id: buf_id,
                opaque: true,
                rgba: [255, 0, 0, 255],
            });
        assert!(state.surface_to_id.contains_key(&key));
        assert!(state.scene.surfaces.get(sid).is_some());
        assert_eq!(state.pending_shm_uploads.len(), 1);

        state.forget_surface(&key);

        assert!(!state.surface_to_id.contains_key(&key));
        assert!(!state.surface_id_to_wl.contains_key(&sid));
        assert!(!state.surface_latest_buffer.contains_key(&sid));
        assert!(state.scene.surfaces.get(sid).is_none());
        assert!(state.pending_shm_uploads.is_empty());
    }
}
