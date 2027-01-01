//! Desktop-ecosystem protocols that Sway users expect from a daily-driver compositor:
//!
//! - `zwlr_data_control_v1` + `ext_data_control_v1` (wl-clipboard `--watch`, cliphist, clipman)
//! - `xdg_wm_dialog_v1`
//!
//! And which apps see all of Poise: [`is_unsandboxed`].
//!
//! Kept out of `state.rs` so the main compositor state only carries one extra field.

use std::collections::HashMap;
use std::time::Duration;

use poise_shell::{Event, Request};
use poise_types::{AskedShortcut, OutputId, ShortcutNews, ShortcutSession, SurfaceId, WindowId};
use poise_wayland::{Flip, Refresh, Shown, ShownWindow, WindowWish};
use smithay::reexports::wayland_server::Client;
use smithay::reexports::wayland_server::{DisplayHandle, Resource};
use smithay::wayland::selection::ext_data_control::{
    DataControlHandler as ExtDataControlHandler, DataControlState as ExtDataControlState,
};
use smithay::wayland::selection::primary_selection::PrimarySelectionState;
use smithay::wayland::selection::wlr_data_control::{
    DataControlHandler as WlrDataControlHandler, DataControlState as WlrDataControlState,
};
use smithay::wayland::shell::xdg::ToplevelSurface;
use smithay::wayland::shell::xdg::dialog::{XdgDialogHandler, XdgDialogState};
use smithay::{delegate_data_control, delegate_ext_data_control, delegate_xdg_dialog};
use tracing::{debug, warn};

use crate::state::{PoiseClientState, PoiseState};

/// Shell run at bare-metal shutdown: stop `targets` and drop the session variables.
fn systemd_session_stop() -> String {
    format!(
        "command -v systemctl >/dev/null 2>&1 && systemctl --user stop {SESSION_TARGETS}; \
         command -v systemctl >/dev/null 2>&1 && systemctl --user unset-environment \
         WAYLAND_DISPLAY SWAYSOCK I3SOCK DISPLAY XDG_CURRENT_DESKTOP XDG_SESSION_TYPE XDG_SESSION_ID"
    )
}

/// What a login's Poise stops at exit. `graphical-session.target` is named: it is
/// StopWhenUnneeded, but xdg-desktop-portal's `Requisite=` on it keeps it up once
/// `poise-session.target` has stopped, and with it every service PartOf it (a polkit agent), which
/// would carry this login's `XDG_SESSION_ID` into the next login and fail to register there.
const SESSION_TARGETS: &str = "poise-session.target graphical-session.target";

/// Shell run once at bare-metal startup (`DISPLAY` is included when XWayland has set it).
/// `XDG_SESSION_ID` lets user services find the logind session, which a polkit agent must name to
/// register. A `graphical-session.target` left over from an earlier login is stopped before Poise
/// runs, by `dist/poise-session`: stopped here, it would race with the config's `exec` lines,
/// one of which may start the same target (Home Manager's does), and systemd then drops one of the
/// two jobs.
const fn systemd_session_start() -> &'static str {
    "vars=\"WAYLAND_DISPLAY SWAYSOCK I3SOCK XDG_CURRENT_DESKTOP XDG_SESSION_TYPE${DISPLAY:+ DISPLAY}${XDG_SESSION_ID:+ XDG_SESSION_ID}\"; \
         if command -v dbus-update-activation-environment >/dev/null 2>&1; then \
         dbus-update-activation-environment --systemd $vars; \
         elif command -v systemctl >/dev/null 2>&1; then systemctl --user import-environment $vars; fi; \
         command -v systemctl >/dev/null 2>&1 && systemctl --user start --no-block poise-session.target"
}

/// Globals for desktop-ecosystem compatibility (see module docs).
pub struct DesktopCompatState {
    pub wlr_data_control: WlrDataControlState,
    pub ext_data_control: ExtDataControlState,
    pub xdg_dialog: XdgDialogState,
    presentation_seq_by_output: HashMap<OutputId, u64>,
}

/// `true` for clients that did not connect through a `wp_security_context_v1` listener.
/// Privileged globals (clipboard snooping, taskbar control, nested security contexts) are hidden
/// from sandboxed (Flatpak) clients.
#[must_use]
pub fn is_unsandboxed(client: &Client) -> bool {
    client.get_data::<PoiseClientState>().is_none_or(|data| {
        let host = data.host.as_ref();
        data.sandbox.is_none() && host.is_none_or(|h| h.sandbox.is_none())
    })
}

impl DesktopCompatState {
    #[must_use]
    pub fn new(dh: &DisplayHandle, primary_selection: &PrimarySelectionState) -> Self {
        // No `xdg_toplevel_icon_v1`: Poise shows no icons.
        Self {
            wlr_data_control: WlrDataControlState::new::<PoiseState, _>(
                dh,
                Some(primary_selection),
                is_unsandboxed,
            ),
            ext_data_control: ExtDataControlState::new::<PoiseState, _>(
                dh,
                Some(primary_selection),
                is_unsandboxed,
            ),
            xdg_dialog: XdgDialogState::new::<PoiseState>(dh),
            presentation_seq_by_output: HashMap::new(),
        }
    }
}

pub(crate) fn monotonic_now() -> Duration {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid, writable timespec and CLOCK_MONOTONIC is always available on Linux.
    unsafe {
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut ts);
    }
    Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32)
}

impl PoiseState {
    /// The app of `surface` would rather have its picture on the screen at once than whole.
    #[must_use]
    pub fn surface_allows_tearing(&self, surface: SurfaceId) -> bool {
        self.clients.said(surface, |said| said.tears) == Some(true)
    }

    /// Tell the apps whose surfaces are visible on `output_id` that they were shown. `flip` is for
    /// a real screen.
    pub fn send_presentation_feedback_for_output(
        &mut self,
        output_id: OutputId,
        timestamp: Duration,
        hw_seq: Option<u64>,
        flip: Option<Flip>,
    ) {
        self.callbacks_may_have_changed();
        let Some(refresh_mhz) = self.outputs.get(&output_id).map(|o| o.info.refresh_mhz) else {
            return;
        };
        let vrr = self
            .world
            .output_head(output_id)
            .is_some_and(|h| h.adaptive_sync);
        let refresh = if refresh_mhz > 0 {
            let period = Duration::from_secs_f64(1_000.0 / f64::from(refresh_mhz));
            if vrr {
                Refresh::AfterAtLeast(period)
            } else {
                Refresh::Every(period)
            }
        } else {
            Refresh::Unknown
        };
        let counter = self
            .desktop_compat
            .presentation_seq_by_output
            .entry(output_id)
            .or_insert(0);
        *counter = counter.saturating_add(1);
        let shown = Shown {
            at: timestamp,
            refresh,
            count: hw_seq.filter(|&s| s > 0).unwrap_or(*counter),
            flip,
        };

        let mut visible = self.visible_surfaces_on_output(output_id);
        self.leave_views_to_their_pace(output_id, &mut visible);
        for sid in visible {
            let object = self.clients.surfaces.object(sid);
            if object.is_some_and(Resource::is_alive) {
                self.clients.shown(sid, output_id, &shown);
            }
        }
    }

    /// Mark committed `wp_presentation_feedback`s across all outputs as presented using the
    /// monotonic clock (used by headless/nested/offscreen backends without kernel VBlank events).
    pub fn send_presentation_feedback(&mut self) {
        let now = monotonic_now();
        // Nothing reaches a screen that is off.
        let output_ids: Vec<OutputId> = (self.outputs.keys().copied())
            .filter(|id| !self.output_off(*id))
            .collect();
        for oid in output_ids {
            self.send_presentation_feedback_for_output(oid, now, None, None);
        }
    }

    /// Export the session environment to systemd/D-Bus activation and start
    /// `poise-session.target` (which binds `graphical-session.target`), so user services such as
    /// waybar, mako and kanshi start. Bare-metal sessions only; `POISE_SYSTEMD_SESSION=0` opts out.
    pub fn start_systemd_session(&self) {
        if std::env::var("POISE_SYSTEMD_SESSION").is_ok_and(|v| v == "0") {
            return;
        }
        self.spawn_with(systemd_session_start(), &[]);
    }

    /// Stop the session targets and drop the session variables from the systemd user manager,
    /// waiting so the stop is done before the compositor exits. Not when `poise-host` stops this
    /// Poise to run the next one: the login goes on, with all its services.
    pub fn stop_systemd_session(&self) {
        if std::env::var("POISE_SYSTEMD_SESSION").is_ok_and(|v| v == "0") || self.host_goes_on() {
            return;
        }
        let mut cmd = std::process::Command::new("sh");
        cmd.arg("-c").arg(systemd_session_stop());
        crate::child_env::sanitize_child_env(&mut cmd);
        crate::xcursor::apply_child_env(&mut cmd);
        let status = cmd.status();
        if let Err(err) = status {
            warn!("failed to stop the systemd session: {err}");
        }
    }

    /// XKB layout descriptions of the seat keyboard (e.g. `["Swedish"]`) and the active index,
    /// for Sway `GET_INPUTS` (`xkb_layout_names`, read by waybar `sway/language`).
    pub fn xkb_layout_names(&mut self) -> (Vec<String>, usize) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return (Vec::new(), 0);
        };
        keyboard.with_xkb_state(self, |ctx| {
            let xkb = ctx.xkb().lock().expect("xkb lock");
            let names = xkb
                .layouts()
                .map(|l| xkb.layout_name(l).to_string())
                .collect();
            (names, xkb.active_layout().0 as usize)
        })
    }

    /// Task bars see the windows as they are. One that shows nothing yet, or no more, is not there,
    /// as under sway: nobody sees an "Untitled" that is half made.
    pub(crate) fn sync_task_bars(&mut self) {
        let focused = self.focused_window();
        for &window in self.window_toplevels.keys() {
            let surface = self.window_surface_id(window);
            let shows = surface.and_then(|s| self.scene.surfaces.get(s));
            if shows.is_none_or(|s| s.live_buffer.is_none()) {
                self.clients.hide_from_bars(window);
                continue;
            }
            let (Some(meta), Some(plan)) = (self.world.window(window), self.window_plan(window))
            else {
                continue;
            };
            let now = ShownWindow {
                title: meta.title.clone(),
                app_id: meta.app_id.clone(),
                activated: focused == Some(window),
                maximized: plan.states.maximised,
                minimized: plan.states.minimised,
                fullscreen: plan.states.fullscreen,
                screen: plan.output.filter(|id| self.outputs.contains_key(id)),
            };
            self.clients.show_in_bars(window, now);
        }
    }

    /// An app asks for shortcuts that work without focus. The shell has the keys and decides.
    pub(crate) fn ask_for_shortcuts(
        &mut self,
        session: ShortcutSession,
        app: String,
        shortcuts: Vec<AskedShortcut>,
    ) {
        let event = Event::ShortcutsAsked {
            session,
            app,
            shortcuts,
        };
        let handled = self.call_shell(|shell, me, fx| shell.event(me, &event, fx));
        if !handled.is_handled() {
            // A shell without shortcuts for apps.
            let now_ms = self.now_ms();
            let closed = ShortcutNews::Closed(session);
            self.clients.tell_shortcuts(closed, now_ms);
        }
    }

    /// A task bar asks something of `window`.
    pub(crate) fn window_wished(&mut self, window: WindowId, wish: WindowWish) {
        let Some(toplevel) = self.window_toplevels.get(&window) else {
            return;
        };
        let request = match wish {
            WindowWish::Close => {
                toplevel.send_close();
                self.ping_window(window, crate::xdg_ping::PingReason::Close);
                return;
            }
            WindowWish::Activate => Request::Focus,
            WindowWish::Fullscreen(true) => Request::Fullscreen {
                output: None,
                before_open: false,
            },
            WindowWish::Fullscreen(false) => Request::Unfullscreen,
            WindowWish::Minimize(true) => Request::Minimise,
            WindowWish::Minimize(false) => Request::Unminimise,
            WindowWish::Maximize(true) => Request::Maximise { before_open: false },
            WindowWish::Maximize(false) => Request::Unmaximise,
        };
        self.deliver(&Event::Request { window, request });
    }
}

impl WlrDataControlHandler for PoiseState {
    fn data_control_state(&self) -> &WlrDataControlState {
        &self.desktop_compat.wlr_data_control
    }
}

impl ExtDataControlHandler for PoiseState {
    fn data_control_state(&self) -> &ExtDataControlState {
        &self.desktop_compat.ext_data_control
    }
}

impl XdgDialogHandler for PoiseState {
    fn modal_changed(&mut self, toplevel: ToplevelSurface, is_modal: bool) {
        let Some(&window) = self.surface_to_window.get(&toplevel.wl_surface().id()) else {
            return;
        };
        debug!(%window, is_modal, "xdg_dialog modal changed");
        let changes = self.world.update_window(window, |w| w.modal = is_modal);
        if changes.any() {
            self.deliver(&Event::WindowChanged { window, changes });
        }
    }
}

delegate_data_control!(PoiseState);
delegate_ext_data_control!(PoiseState);
delegate_xdg_dialog!(PoiseState);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_logout_stops_graphical_session_target() {
        assert!(
            systemd_session_stop().contains("stop poise-session.target graphical-session.target;")
        );
    }

    /// It would race with the config's startup line, which may start the same target.
    #[test]
    fn a_start_stops_nothing() {
        assert!(!systemd_session_start().contains(" stop "));
    }

    #[test]
    fn session_scripts_parse() {
        for script in [systemd_session_start().to_string(), systemd_session_stop()] {
            let status = std::process::Command::new("sh")
                .arg("-n")
                .arg("-c")
                .arg(&script)
                .status()
                .expect("run sh -n");
            assert!(status.success(), "{script}");
        }
    }
}
