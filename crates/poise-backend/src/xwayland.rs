//! XWayland through `xwayland-satellite`, started lazily on the first X11 connection.
//!
//! Poise reserves an X display (`/tmp/.X<n>-lock`, the `/tmp/.X11-unix/X<n>` socket and its
//! abstract twin) at startup and exports `DISPLAY=:<n>` to everything it spawns. Nothing runs
//! until an X11 client connects: the first connection wakes a calloop source, which starts
//! `xwayland-satellite :<n> -listenfd <fd> -listenfd <fd>` with the listening sockets inherited,
//! so satellite (and the Xwayland it launches) accepts that very connection. If satellite exits,
//! the sources are re-armed and the next X11 client starts it again.
//!
//! Satellite connects like any Wayland client and Poise recognises it by its peer pid (the process
//! Poise spawned): every toplevel from that client is an X11 window
//! (`shell: "xwayland"`, `class` = `WM_CLASS`). See `docs/internals/ARCHITECTURE.md` (XWayland) for why
//! Poise uses satellite instead of Smithay's built-in `X11Wm`.

use std::path::PathBuf;
use std::process::{Command, ExitStatus};
use std::time::{Duration, Instant};

use calloop::channel::{Event as ChannelEvent, Sender, channel};
use calloop::generic::Generic;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{Interest, LoopHandle, Mode, PostAction, RegistrationToken};
use poise_shell::config::XwaylandMode;
use serde_json::json;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use tracing::{info, warn};

use crate::state::PoiseState;

use poise_host::x11::{QUICK_EXIT, satellite_command};
pub use poise_host::x11::{SATELLITE_ENV, XDisplay, find_satellite, restart_backoff};

/// XWayland integration state held by `PoiseState`.
#[derive(Default)]
pub struct XwaylandState {
    pub mode: XwaylandMode,
    pub display: Option<XDisplay>,
    satellite_bin: Option<PathBuf>,
    /// Pid of the running satellite; toplevels of the Wayland client with this pid are X11 windows.
    satellite_pid: Option<u32>,
    started_at: Option<Instant>,
    /// Satellite exits in a row that came soon after its start (crash loop guard).
    quick_failures: u32,
    wake_sources: Vec<RegistrationToken>,
    exit_tx: Option<Sender<ExitStatus>>,
    loop_handle: Option<LoopHandle<'static, PoiseState>>,
    /// How many times satellite has been started (for IPC and tests).
    pub starts: u32,
}

impl XwaylandState {
    /// `DISPLAY` for spawned commands, when XWayland is enabled.
    #[must_use]
    pub fn display_name(&self) -> Option<String> {
        self.display.as_ref().map(XDisplay::name)
    }

    #[must_use]
    pub fn is_running(&self) -> bool {
        self.satellite_pid.is_some()
    }
}

impl Drop for XwaylandState {
    fn drop(&mut self) {
        if let Some(pid) = self.satellite_pid.take() {
            // SAFETY: plain kill(2) on the child we spawned.
            unsafe {
                libc::kill(pid as i32, libc::SIGTERM);
            }
        }
    }
}

impl PoiseState {
    /// Reserve the X display and arm lazy start (or start now for `xwayland force`).
    ///
    /// Call once per backend, after `PoiseState` exists and before startup `exec`s run, so they
    /// inherit `DISPLAY`.
    pub fn start_xwayland(&mut self, handle: &LoopHandle<'static, Self>) {
        let mode = self.engine_config.xwayland;
        self.xwayland.mode = mode;
        if mode == XwaylandMode::Disable {
            info!("xwayland disabled by config");
            return;
        }
        let Some(bin) = find_satellite() else {
            warn!("xwayland-satellite not found (PATH or ${SATELLITE_ENV}); X11 apps will not run");
            return;
        };
        let display = match XDisplay::reserve(0) {
            Ok(d) => d,
            Err(err) => {
                warn!("could not reserve an X display ({err}); X11 apps will not run");
                return;
            }
        };
        let display_name = display.name();
        info!(display = %display_name, satellite = %bin.display(), ?mode, "xwayland ready (lazy)");

        let (tx, rx) = channel::<ExitStatus>();
        if let Err(err) = handle.insert_source(rx, |event, _, state| {
            if let ChannelEvent::Msg(status) = event {
                state.on_satellite_exit(status);
            }
        }) {
            warn!("xwayland: cannot watch satellite exits: {err}");
            return;
        }

        let mut tokens = Vec::new();
        let listeners = display.listeners();
        for listener in listeners {
            match handle.insert_source(
                Generic::new(listener, Interest::READ, Mode::Level),
                |_, _, state| {
                    state.spawn_satellite();
                    Ok(PostAction::Disable)
                },
            ) {
                Ok(t) => tokens.push(t),
                Err(err) => warn!("xwayland: cannot watch X socket: {err}"),
            }
        }

        self.xwayland.display = Some(display);
        self.xwayland.satellite_bin = Some(bin);
        self.xwayland.wake_sources = tokens;
        self.xwayland.exit_tx = Some(tx);
        self.xwayland.loop_handle = Some(handle.clone());

        if mode == XwaylandMode::Force {
            self.spawn_satellite();
        }
    }

    fn set_wake_sources(&self, enabled: bool) {
        let Some(handle) = &self.xwayland.loop_handle else {
            return;
        };
        for token in &self.xwayland.wake_sources {
            let res = if enabled {
                handle.enable(token)
            } else {
                handle.disable(token)
            };
            if let Err(err) = res {
                warn!("xwayland: cannot re-arm X socket source: {err}");
            }
        }
    }

    /// Start xwayland-satellite with the X sockets and a private Wayland connection.
    fn spawn_satellite(&mut self) {
        if self.xwayland.is_running() {
            return;
        }
        let (Some(display), Some(bin), Some(tx)) = (
            self.xwayland.display.as_ref(),
            self.xwayland.satellite_bin.clone(),
            self.xwayland.exit_tx.clone(),
        ) else {
            return;
        };
        let display_name = display.name();
        let mut cmd = satellite_command(&bin, display, &self.wayland_display_name);
        match cmd.spawn() {
            Ok(mut child) => {
                let pid = child.id();
                info!(display = %display_name, pid, "started xwayland-satellite");
                self.xwayland.satellite_pid = Some(pid);
                self.xwayland.started_at = Some(Instant::now());
                self.xwayland.starts += 1;
                self.set_wake_sources(false);
                let spawned = std::thread::Builder::new()
                    .name("poise-xwayland-wait".into())
                    .spawn(move || {
                        if let Ok(status) = child.wait() {
                            let _ = tx.send(status);
                        }
                    });
                if let Err(err) = spawned {
                    warn!("xwayland: cannot watch satellite: {err}");
                }
            }
            Err(err) => {
                warn!("xwayland: failed to start {}: {err}", bin.display());
            }
        }
    }

    fn on_satellite_exit(&mut self, status: ExitStatus) {
        self.xwayland.satellite_pid = None;
        let uptime = self
            .xwayland
            .started_at
            .take()
            .map_or(Duration::MAX, |t| t.elapsed());
        if uptime >= QUICK_EXIT {
            self.xwayland.quick_failures = 0;
            warn!(%status, "xwayland-satellite exited; restarting on the next X11 connection");
            self.set_wake_sources(true);
            return;
        }
        self.xwayland.quick_failures += 1;
        let delay = restart_backoff(self.xwayland.quick_failures);
        warn!(
            %status,
            failures = self.xwayland.quick_failures,
            delay_secs = delay.as_secs(),
            "xwayland-satellite exited right after starting; backing off before re-arming"
        );
        let Some(handle) = self.xwayland.loop_handle.clone() else {
            return;
        };
        if let Err(err) = handle.insert_source(Timer::from_duration(delay), |_, _, state| {
            if !state.xwayland.is_running() {
                state.set_wake_sources(true);
            }
            TimeoutAction::Drop
        }) {
            warn!("xwayland: cannot schedule re-arm: {err}");
            self.set_wake_sources(true);
        }
    }

    /// Whether a surface belongs to the xwayland-satellite client (an X11 window).
    #[must_use]
    pub fn is_xwayland_surface(&self, surface: &WlSurface) -> bool {
        if let Some(client) = surface.client()
            && let Some(info) = crate::host::host_info(&client)
        {
            return info.xwayland;
        }
        let Some(satellite_pid) = self.xwayland.satellite_pid else {
            return false;
        };
        self.display_handle
            .get_client(surface.id())
            .ok()
            .and_then(|c| c.get_credentials(&self.display_handle).ok())
            .is_some_and(|creds| u32::try_from(creds.pid) == Ok(satellite_pid))
    }

    fn x_display_name(&self) -> Option<String> {
        self.xwayland
            .display_name()
            .or_else(|| self.host_x_display())
    }

    /// `DISPLAY` to set (or remove) on a spawned command.
    pub(crate) fn apply_display_env(&self, cmd: &mut Command) {
        match self.x_display_name() {
            Some(d) => cmd.env("DISPLAY", d),
            None => cmd.env_remove("DISPLAY"),
        };
    }

    /// `poise_xwayland` IPC command: report the X display and satellite state.
    pub(crate) fn xwayland_ipc_status(&self) -> String {
        json!([{
            "success": true,
            "mode": self.xwayland.mode,
            "display": self.x_display_name(),
            "running": self.xwayland.is_running(),
            "starts": self.xwayland.starts,
        }])
        .to_string()
    }
}
