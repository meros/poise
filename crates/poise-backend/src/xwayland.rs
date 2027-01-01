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
//!
//! `satellite` runs the program. This file connects it to the loop.

use std::process::{Command, ExitStatus};

use calloop::channel::{Event as ChannelEvent, Sender, channel};
use calloop::generic::Generic;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{Interest, LoopHandle, Mode, PostAction, RegistrationToken};
use poise_shell::config::XwaylandMode;
use serde_json::json;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use tracing::{info, warn};

mod satellite;

pub use poise_host::x11::find_satellite;
use poise_host::x11::{SATELLITE_ENV, XDisplay};
use satellite::Satellite;

use crate::state::PoiseState;

/// X11 for a Poise without `poise-host`, which otherwise has it.
#[derive(Default)]
pub(crate) struct XwaylandState {
    mode: XwaylandMode,
    /// `None`: it is off, or there is no such program.
    armed: Option<Armed>,
}

/// Waits for the first X11 app, or serves it.
struct Armed {
    satellite: Satellite,
    wake_sources: Vec<RegistrationToken>,
    exits: Sender<ExitStatus>,
}

impl Armed {
    /// Whether an app that connects wakes the loop.
    fn listen(&self, handle: &LoopHandle<'static, PoiseState>, on: bool) {
        for token in &self.wake_sources {
            let set = if on {
                handle.enable(token)
            } else {
                handle.disable(token)
            };
            if let Err(err) = set {
                warn!("xwayland: cannot re-arm X socket source: {err}");
            }
        }
    }
}

impl XwaylandState {
    /// The process of satellite, while it runs here.
    fn satellite_pid(&self) -> Option<u32> {
        self.armed.as_ref()?.satellite.pid()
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

        let (exits, rx) = channel::<ExitStatus>();
        if let Err(err) = handle.insert_source(rx, |event, _, state| {
            if let ChannelEvent::Msg(status) = event {
                state.on_satellite_exit(status);
            }
        }) {
            warn!("xwayland: cannot watch satellite exits: {err}");
            return;
        }

        let satellite = Satellite::new(bin, display);
        let mut wake_sources = Vec::new();
        for listener in satellite.listeners() {
            match handle.insert_source(
                Generic::new(listener, Interest::READ, Mode::Level),
                |_, _, state| {
                    state.spawn_satellite();
                    Ok(PostAction::Disable)
                },
            ) {
                Ok(token) => wake_sources.push(token),
                Err(err) => warn!("xwayland: cannot watch X socket: {err}"),
            }
        }
        self.xwayland.armed = Some(Armed {
            satellite,
            wake_sources,
            exits,
        });

        if mode == XwaylandMode::Force {
            self.spawn_satellite();
        }
    }

    /// Start xwayland-satellite with the X sockets and a private Wayland connection.
    fn spawn_satellite(&mut self) {
        let Some(armed) = &mut self.xwayland.armed else {
            return;
        };
        let exits = armed.exits.clone();
        let started = armed
            .satellite
            .start(&self.wayland_display_name, move |status| {
                let _ = exits.send(status);
            });
        match started {
            Ok(Some(pid)) => {
                info!(display = %armed.satellite.display_name(), pid, "started xwayland-satellite");
                armed.listen(&self.loop_handle, false);
            }
            Ok(None) => {}
            Err(err) => warn!("xwayland: failed to start {err}"),
        }
    }

    fn on_satellite_exit(&mut self, status: ExitStatus) {
        let Some(armed) = &mut self.xwayland.armed else {
            return;
        };
        let Some(delay) = armed.satellite.ended() else {
            warn!(%status, "xwayland-satellite exited; restarting on the next X11 connection");
            armed.listen(&self.loop_handle, true);
            return;
        };
        warn!(
            %status,
            failures = armed.satellite.failures(),
            delay_secs = delay.as_secs(),
            "xwayland-satellite exited right after starting; backing off before re-arming"
        );
        let timer = Timer::from_duration(delay);
        let waits = self.loop_handle.insert_source(timer, |_, _, state| {
            if let Some(armed) = &state.xwayland.armed
                && armed.satellite.pid().is_none()
            {
                armed.listen(&state.loop_handle, true);
            }
            TimeoutAction::Drop
        });
        if let Err(err) = waits {
            warn!("xwayland: cannot schedule re-arm: {err}");
            armed.listen(&self.loop_handle, true);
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
        let Some(satellite_pid) = self.xwayland.satellite_pid() else {
            return false;
        };
        self.display_handle
            .get_client(surface.id())
            .ok()
            .and_then(|c| c.get_credentials(&self.display_handle).ok())
            .is_some_and(|creds| u32::try_from(creds.pid) == Ok(satellite_pid))
    }

    fn x_display_name(&self) -> Option<String> {
        let here = self.xwayland.armed.as_ref();
        here.map(|armed| armed.satellite.display_name())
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
            "running": self.xwayland.satellite_pid().is_some(),
            "starts": self.xwayland.armed.as_ref().map_or(0, |armed| armed.satellite.starts()),
        }])
        .to_string()
    }
}
