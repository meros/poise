//! Desktop-ecosystem protocols that Sway users expect from a daily-driver compositor:
//!
//! - `zwlr_foreign_toplevel_management_v1` (waybar `wlr/taskbar`, rofi/fuzzel window switchers)
//! - `wp_presentation` (video players, games, frame pacing)
//! - `wp_tearing_control_v1` and `wp_content_type_v1` (games, mpv)
//! - `zwlr_data_control_v1` + `ext_data_control_v1` (wl-clipboard `--watch`, cliphist, clipman)
//! - `xdg_wm_dialog_v1`
//! - `wp_security_context_v1` (Flatpak): sandboxed clients cannot see privileged globals.
//!
//! Kept out of `state.rs` so the main compositor state only carries one extra field.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use poise_wm::{OutputId, WindowId, WmCommand};
use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback;
use smithay::reexports::wayland_server::Client;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{DisplayHandle, Resource};
use smithay::wayland::compositor::with_states;
use smithay::wayland::content_type::ContentTypeState;
use smithay::wayland::presentation::{PresentationFeedbackCachedState, PresentationState, Refresh};
use smithay::wayland::security_context::{
    SecurityContext, SecurityContextHandler, SecurityContextListenerSource, SecurityContextState,
};
use smithay::wayland::selection::ext_data_control::{
    DataControlHandler as ExtDataControlHandler, DataControlState as ExtDataControlState,
};
use smithay::wayland::selection::primary_selection::PrimarySelectionState;
use smithay::wayland::selection::wlr_data_control::{
    DataControlHandler as WlrDataControlHandler, DataControlState as WlrDataControlState,
};
use smithay::wayland::shell::xdg::ToplevelSurface;
use smithay::wayland::shell::xdg::dialog::{XdgDialogHandler, XdgDialogState};
use smithay::{
    delegate_content_type, delegate_data_control, delegate_ext_data_control, delegate_presentation,
    delegate_security_context, delegate_xdg_dialog,
};
use tracing::{debug, info, warn};

use crate::protocols::foreign_toplevel_management::{
    ToplevelInfo, WlrForeignToplevelHandler, WlrForeignToplevelState,
};
use crate::protocols::tearing_control::{
    TearingControlState, commit_surface_tearing,
    surface_allows_tearing as wl_surface_allows_tearing,
};
use crate::state::{PoiseClientState, PoiseState};
use crate::{delegate_tearing_control, delegate_wlr_foreign_toplevel};

/// `CLOCK_MONOTONIC`, the clock advertised by `wp_presentation`.
const PRESENTATION_CLOCK: u32 = libc::CLOCK_MONOTONIC as u32;

/// Shell run at bare-metal shutdown: stop `targets` and drop the session variables.
fn systemd_session_stop(targets: &str) -> String {
    format!(
        "command -v systemctl >/dev/null 2>&1 && systemctl --user stop {targets}; \
         command -v systemctl >/dev/null 2>&1 && systemctl --user unset-environment \
         WAYLAND_DISPLAY SWAYSOCK I3SOCK DISPLAY XDG_CURRENT_DESKTOP XDG_SESSION_TYPE XDG_SESSION_ID"
    )
}

/// What a login's Poise stops at exit. `graphical-session.target` is named: it is
/// StopWhenUnneeded, but xdg-desktop-portal's `Requisite=` on it keeps it up once
/// `poise-session.target` has stopped, and with it every service PartOf it (a polkit agent), which
/// would carry this login's `XDG_SESSION_ID` into the next login and fail to register there.
const SESSION_TARGETS: &str = "poise-session.target graphical-session.target";

/// What a Poise under `poise-host` stops at exit: only its own target. The host starts the next
/// Poise into the same login, whose session services must keep running.
const HOSTED_SESSION_TARGETS: &str = "poise-session.target";

/// Shell run once at bare-metal startup (`DISPLAY` is included when XWayland has set it).
/// `XDG_SESSION_ID` lets user services find the logind session, which a polkit agent must name to
/// register. `reset` first stops a `graphical-session.target` left over from an earlier login (a
/// sway whose log-out stops only `sway-session.target`), so its services restart with this login's
/// environment.
fn systemd_session_start(reset: bool) -> String {
    let reset = if reset {
        "command -v systemctl >/dev/null 2>&1 && systemctl --user stop graphical-session.target; "
    } else {
        ""
    };
    format!(
        "{reset}vars=\"WAYLAND_DISPLAY SWAYSOCK I3SOCK XDG_CURRENT_DESKTOP XDG_SESSION_TYPE${{DISPLAY:+ DISPLAY}}${{XDG_SESSION_ID:+ XDG_SESSION_ID}}\"; \
         if command -v dbus-update-activation-environment >/dev/null 2>&1; then \
         dbus-update-activation-environment --systemd $vars; \
         elif command -v systemctl >/dev/null 2>&1; then systemctl --user import-environment $vars; fi; \
         command -v systemctl >/dev/null 2>&1 && systemctl --user start --no-block poise-session.target"
    )
}

/// Globals for desktop-ecosystem compatibility (see module docs).
pub struct DesktopCompatState {
    pub presentation: PresentationState,
    pub content_type: ContentTypeState,
    pub tearing_control: TearingControlState,
    pub wlr_data_control: WlrDataControlState,
    pub ext_data_control: ExtDataControlState,
    pub security_context: SecurityContextState,
    pub xdg_dialog: XdgDialogState,
    pub wlr_foreign_toplevel: WlrForeignToplevelState,
    presentation_seq_by_output: HashMap<OutputId, u64>,
}

/// `true` for clients that did not connect through a `wp_security_context_v1` listener.
/// Privileged globals (clipboard snooping, taskbar control, nested security contexts) are hidden
/// from sandboxed (Flatpak) clients.
#[must_use]
pub fn is_unsandboxed(client: &Client) -> bool {
    client.get_data::<PoiseClientState>().is_none_or(|data| {
        let host = data.host.as_ref();
        data.security_context.is_none() && host.is_none_or(|h| h.sandbox.is_none())
    })
}

impl DesktopCompatState {
    #[must_use]
    pub fn new(dh: &DisplayHandle, primary_selection: &PrimarySelectionState) -> Self {
        // `xdg_toplevel_icon_v1` is deliberately not advertised: Smithay 0.7.1's
        // `remove_destruction_hook` never removes the hook (it compares with `!=`), so a client
        // that destroys its icon and then the icon's buffer, as it should, is disconnected with a
        // `no_buffer` error. Chrome does that at startup and could not run. Poise shows no icons.
        Self {
            presentation: PresentationState::new::<PoiseState>(dh, PRESENTATION_CLOCK),
            content_type: ContentTypeState::new::<PoiseState>(dh),
            tearing_control: TearingControlState::new::<PoiseState>(dh),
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
            security_context: SecurityContextState::new::<PoiseState, _>(dh, is_unsandboxed),
            xdg_dialog: XdgDialogState::new::<PoiseState>(dh),
            wlr_foreign_toplevel: WlrForeignToplevelState::new::<PoiseState, _>(dh, is_unsandboxed),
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
    /// Apply per-commit double-buffered state of the compat protocols.
    pub fn commit_desktop_compat(surface: &WlSurface) {
        let _ = commit_surface_tearing(surface);
    }

    /// Returns `true` when the surface identified by `sid` has a committed `wp_tearing_control_v1`
    /// `PresentationHint::Async` request.
    #[must_use]
    pub fn surface_allows_tearing(&self, sid: poise_scene::SurfaceId) -> bool {
        self.surface_id_to_wl
            .get(&sid)
            .is_some_and(|wl| wl.is_alive() && wl_surface_allows_tearing(wl))
    }

    /// Mark committed `wp_presentation_feedback`s on surfaces visible on `output_id` as presented,
    /// stamped with the real VBlank/presentation timestamp, refresh period, sequence, and flags.
    pub fn send_presentation_feedback_for_output(
        &mut self,
        output_id: OutputId,
        timestamp: Duration,
        hw_seq: Option<u64>,
        flags: wp_presentation_feedback::Kind,
    ) {
        self.callbacks_may_have_changed();
        let Some((output, refresh_mhz)) = self
            .outputs
            .get(&output_id)
            .map(|o| (o.smithay_output.clone(), o.refresh_mhz))
        else {
            return;
        };
        let vrr = self
            .wm
            .outputs
            .get(&output_id)
            .is_some_and(|o| o.adaptive_sync);
        let refresh = if refresh_mhz > 0 {
            let period = Duration::from_secs_f64(1_000.0 / f64::from(refresh_mhz));
            if vrr {
                Refresh::variable(period)
            } else {
                Refresh::fixed(period)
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
        let seq = hw_seq.filter(|&s| s > 0).unwrap_or(*counter);

        let visible = self.visible_surfaces_on_output(output_id);
        for sid in visible {
            let Some(wl_surf) = self.surface_id_to_wl.get(&sid) else {
                continue;
            };
            if !wl_surf.is_alive() {
                continue;
            }
            let feedbacks = with_states(wl_surf, |states| {
                std::mem::take(
                    &mut states
                        .cached_state
                        .get::<PresentationFeedbackCachedState>()
                        .current()
                        .callbacks,
                )
            });
            for fb in feedbacks {
                fb.presented(&output, timestamp, refresh, seq, flags);
            }
        }
    }

    /// Mark committed `wp_presentation_feedback`s across all outputs as presented using the
    /// monotonic clock (used by headless/nested/offscreen backends without kernel VBlank events).
    pub fn send_presentation_feedback(&mut self) {
        let now = monotonic_now();
        let output_ids: Vec<OutputId> = self.outputs.keys().copied().collect();
        for oid in output_ids {
            self.send_presentation_feedback_for_output(
                oid,
                now,
                None,
                wp_presentation_feedback::Kind::Vsync,
            );
        }
    }

    /// Export the session environment to systemd/D-Bus activation and start
    /// `poise-session.target` (which binds `graphical-session.target`), so user services such as
    /// waybar, mako and kanshi start. Bare-metal sessions only; `POISE_SYSTEMD_SESSION=0` opts out.
    /// The first Poise of a login first stops a `graphical-session.target` left by an earlier one.
    pub fn start_systemd_session(&self) {
        if std::env::var("POISE_SYSTEMD_SESSION").is_ok_and(|v| v == "0") {
            return;
        }
        self.spawn_command(&systemd_session_start(self.is_first_start()));
    }

    /// Stop the session targets (`graphical-session.target` too, unless `poise-host` runs the
    /// next Poise into this login) and drop the session variables from the systemd user manager,
    /// waiting so the stop is done before the compositor exits.
    pub fn stop_systemd_session(&self) {
        if std::env::var("POISE_SYSTEMD_SESSION").is_ok_and(|v| v == "0") {
            return;
        }
        let targets = if self.host.is_some() {
            HOSTED_SESSION_TARGETS
        } else {
            SESSION_TARGETS
        };
        let mut cmd = std::process::Command::new("sh");
        cmd.arg("-c").arg(systemd_session_stop(targets));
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

    fn compat_window(key: u64) -> WindowId {
        WindowId(key)
    }

    /// Mirror Plane 1 window state into `zwlr_foreign_toplevel_management_v1` handles.
    ///
    /// Like Sway, a toplevel is advertised once it is mapped (has a buffer) and withdrawn when it
    /// unmaps, so taskbars never show a half-initialised "Untitled" window.
    pub fn sync_wlr_foreign_toplevels(&mut self) {
        let focused = self.wm.focused_window();
        let mut snapshot = Vec::with_capacity(self.window_toplevels.len());
        let mut unmapped = Vec::new();
        for &window in self.window_toplevels.keys() {
            let mapped = self
                .shell
                .look
                .surface_for_window(window)
                .and_then(|sid| self.scene.surfaces.get(sid))
                .is_some_and(|s| s.live_buffer.is_some());
            if !mapped {
                unmapped.push(window);
                continue;
            }
            let Some(container) = self
                .wm
                .window_to_node
                .get(&window)
                .and_then(|n| self.wm.containers.get(n))
            else {
                continue;
            };
            let Some(meta) = container.as_leaf() else {
                continue;
            };
            let output = self
                .wm
                .window_workspace(window)
                .and_then(|ws| self.wm.workspaces.get(&ws))
                .and_then(|ws| ws.output)
                .and_then(|oid| self.outputs.get(&oid))
                .map(|o| o.smithay_output.clone());
            let info = ToplevelInfo {
                title: meta.title.clone(),
                app_id: meta.app_id.clone(),
                activated: focused == Some(window),
                maximized: false,
                minimized: false,
                fullscreen: container.fullscreen.is_fullscreen(),
            };
            snapshot.push((window, info, output));
        }
        let dh = self.display_handle.clone();
        let ftm = &mut self.desktop_compat.wlr_foreign_toplevel;
        for window in unmapped {
            if ftm.info(window.raw()).is_some() {
                ftm.remove(window.raw());
            }
        }
        for (window, info, output) in snapshot {
            if ftm.info(window.raw()).is_some() {
                ftm.update(window.raw(), info, output);
            } else {
                ftm.add::<Self>(&dh, window.raw(), info, output);
            }
        }
    }

    /// Withdraw a closed window from foreign-toplevel-management clients.
    pub fn remove_wlr_foreign_toplevel(&mut self, window: WindowId) {
        self.desktop_compat
            .wlr_foreign_toplevel
            .remove(window.raw());
    }

    fn apply_compat_command(&mut self, cmd: WmCommand) {
        let events = self.wm.apply(cmd);
        self.process_wm_events(events);
    }
}

impl WlrForeignToplevelHandler for PoiseState {
    fn wlr_foreign_toplevel_state(&mut self) -> &mut WlrForeignToplevelState {
        &mut self.desktop_compat.wlr_foreign_toplevel
    }

    fn foreign_activate(&mut self, key: u64) {
        let window = Self::compat_window(key);
        if self.window_toplevels.contains_key(&window) {
            self.apply_compat_command(WmCommand::FocusWindow(window));
        }
    }

    fn foreign_close(&mut self, key: u64) {
        let window = Self::compat_window(key);
        if let Some(toplevel) = self.window_toplevels.get(&window) {
            toplevel.send_close();
            self.ping_window(window, crate::xdg_ping::PingReason::Close);
        }
    }

    fn foreign_set_fullscreen(&mut self, key: u64, fullscreen: bool) {
        let window = Self::compat_window(key);
        let events = self.wm.set_window_fullscreen(window, fullscreen);
        self.process_wm_events(events);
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

impl SecurityContextHandler for PoiseState {
    fn context_created(&mut self, source: SecurityContextListenerSource, context: SecurityContext) {
        info!(
            sandbox = ?context.sandbox_engine,
            app_id = ?context.app_id,
            "wp_security_context_v1 listener created"
        );
        let result =
            self.loop_handle
                .insert_source(source, move |stream, (), state: &mut PoiseState| {
                    let data = PoiseClientState {
                        security_context: Some(context.clone()),
                        ..PoiseClientState::default()
                    };
                    if let Err(err) = state.display_handle.insert_client(stream, Arc::new(data)) {
                        warn!("failed to insert sandboxed client: {err}");
                    }
                });
        if let Err(err) = result {
            warn!("failed to register security context listener: {err}");
        }
    }
}

impl XdgDialogHandler for PoiseState {
    fn modal_changed(&mut self, toplevel: ToplevelSurface, is_modal: bool) {
        let Some(&window) = self.surface_to_window.get(&toplevel.wl_surface().id()) else {
            return;
        };
        debug!(%window, is_modal, "xdg_dialog modal changed");
        // Sway floats dialogs; float a modal dialog if it is the focused window (never steal focus).
        if is_modal && self.wm.focused_window() == Some(window) {
            self.apply_compat_command(WmCommand::SetFloating(true));
        }
    }
}

delegate_presentation!(PoiseState);
delegate_content_type!(PoiseState);
delegate_tearing_control!(PoiseState);
delegate_data_control!(PoiseState);
delegate_ext_data_control!(PoiseState);
delegate_security_context!(PoiseState);
delegate_xdg_dialog!(PoiseState);
delegate_wlr_foreign_toplevel!(PoiseState);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_login_stops_graphical_session_target_and_a_hosted_poise_does_not() {
        assert!(
            systemd_session_stop(SESSION_TARGETS)
                .contains("stop poise-session.target graphical-session.target;")
        );
        let hosted = systemd_session_stop(HOSTED_SESSION_TARGETS);
        assert!(hosted.contains("stop poise-session.target;"), "{hosted}");
        assert!(!hosted.contains("graphical-session.target"), "{hosted}");
    }

    #[test]
    fn only_the_first_start_resets_a_stale_graphical_session() {
        let first = systemd_session_start(true);
        let reset = first
            .find("stop graphical-session.target")
            .expect("first start stops a stale graphical-session.target");
        let start = first.find("start --no-block poise-session.target").unwrap();
        assert!(reset < start, "{first}");
        assert!(!systemd_session_start(false).contains("graphical-session.target"));
    }

    #[test]
    fn session_scripts_parse() {
        for script in [
            systemd_session_start(true),
            systemd_session_start(false),
            systemd_session_stop(SESSION_TARGETS),
        ] {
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
