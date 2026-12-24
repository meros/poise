//! Windows (`xdg_toplevel`): configures, requests, decoration and activation.

use poise_shell::{Edges, SizeRule, WindowPlan, WindowStates};
use poise_types::WindowId;
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_seat::WlSeat;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::Size as SmithaySize;
use smithay::wayland::foreign_toplevel_list::{ForeignToplevelListHandler, ForeignToplevelListState};
use smithay::wayland::shell::xdg::decoration::XdgDecorationHandler;
use smithay::wayland::shell::xdg::{PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState};
use smithay::wayland::xdg_activation::{XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData};
use smithay::{delegate_foreign_toplevel_list, delegate_xdg_activation, delegate_xdg_decoration, delegate_xdg_shell};

use super::PoiseState;

impl PoiseState {
    /// The initial configure of a window that mapped before it was sent one: what the plan says.
    pub(crate) fn configure_from_plan(&mut self, window: WindowId) {
        let now = self.now_ms();
        let plan = self.shell.get_mut().plan(&self.world, now);
        let (Some(wp), Some(toplevel)) = (
            plan.windows.get(&window),
            self.window_toplevels.get(&window),
        ) else {
            return;
        };
        self.configure_serials.insert(window, wp.serial);
        if let Some(serial) = Self::configure_toplevel(toplevel, plan_size(wp), &wp.states) {
            self.transactions.send(window, serial);
        }
    }

    /// Send `toplevel` a configure with content size `(w, h)` and `states`. Returns its serial
    /// when it changes something the client was last told, for
    /// [`crate::transaction::Transactions::send`]: as sway's `should_configure`, a configure
    /// that repeats the last one is nothing to wait for.
    pub(crate) fn configure_toplevel(
        toplevel: &ToplevelSurface,
        (w, h): (i32, i32),
        states: &WindowStates,
    ) -> Option<smithay::utils::Serial> {
        toplevel.with_pending_state(|state| {
            state.size = Some(SmithaySize::from((w, h)));
            for (edge, on) in tiled_states(states.tiled) {
                if on {
                    state.states.set(edge);
                } else {
                    state.states.unset(edge);
                }
            }
            if states.activated {
                state.states.set(xdg_toplevel::State::Activated);
            } else {
                state.states.unset(xdg_toplevel::State::Activated);
            }
            if states.fullscreen {
                state.states.set(xdg_toplevel::State::Fullscreen);
            } else {
                state.states.unset(xdg_toplevel::State::Fullscreen);
            }
            if states.resizing {
                state.states.set(xdg_toplevel::State::Resizing);
            } else {
                state.states.unset(xdg_toplevel::State::Resizing);
            }
        });
        let changed = toplevel.has_pending_changes();
        let serial = toplevel.send_configure();
        changed.then_some(serial)
    }
}

/// The edges an `xdg_toplevel.resize` moves.
fn xdg_resize_edges(edge: xdg_toplevel::ResizeEdge) -> Option<Edges> {
    let (left, right, top, bottom) = match edge {
        xdg_toplevel::ResizeEdge::Top => (false, false, true, false),
        xdg_toplevel::ResizeEdge::Bottom => (false, false, false, true),
        xdg_toplevel::ResizeEdge::Left => (true, false, false, false),
        xdg_toplevel::ResizeEdge::Right => (false, true, false, false),
        xdg_toplevel::ResizeEdge::TopLeft => (true, false, true, false),
        xdg_toplevel::ResizeEdge::BottomLeft => (true, false, false, true),
        xdg_toplevel::ResizeEdge::TopRight => (false, true, true, false),
        xdg_toplevel::ResizeEdge::BottomRight => (false, true, false, true),
        _ => return None,
    };
    Some(Edges {
        left,
        right,
        top,
        bottom,
    })
}

impl ForeignToplevelListHandler for PoiseState {
    fn foreign_toplevel_list_state(&mut self) -> &mut ForeignToplevelListState {
        &mut self.foreign_toplevel_list
    }
}

impl XdgActivationHandler for PoiseState {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.xdg_activation_state
    }

    fn request_activation(
        &mut self,
        _token: XdgActivationToken,
        token_data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        if token_data.timestamp.elapsed().as_secs() >= 10 {
            return;
        }
        let Some(&win) = self.surface_to_window.get(&surface.id()) else {
            return;
        };
        self.deliver(&poise_shell::Event::Request {
            window: win,
            request: poise_shell::Request::Activate,
        });
    }
}

impl XdgDecorationHandler for PoiseState {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(DecorationMode::ServerSide);
        });
        if toplevel.is_initial_configure_sent() {
            toplevel.send_configure();
        }
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, mode: DecorationMode) {
        let wish = match mode {
            DecorationMode::ClientSide => poise_shell::Decoration::Client,
            _ => poise_shell::Decoration::Server,
        };
        self.wished_decoration(&toplevel, Some(wish));
        // Poise tiles with server-side Oklch squircle borders.
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(DecorationMode::ServerSide);
        });
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        self.wished_decoration(&toplevel, None);
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(DecorationMode::ServerSide);
        });
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
    }
}

impl XdgShellHandler for PoiseState {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn client_pong(&mut self, client: smithay::wayland::shell::xdg::ShellClient) {
        self.xdg_client_pong(&client);
    }

    fn ack_configure(
        &mut self,
        surface: WlSurface,
        configure: smithay::wayland::shell::xdg::Configure,
    ) {
        if let smithay::wayland::shell::xdg::Configure::Toplevel(c) = configure
            && let Some(&window) = self.surface_to_window.get(&surface.id())
        {
            self.transactions.ack(window, c.serial);
        }
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let wl_surface = surface.wl_surface().clone();
        let _sid = self.ensure_surface_id(&wl_surface);
        self.pending_toplevels.insert(wl_surface.id(), surface);
        self.update_surface_output(&wl_surface);
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        let key = surface.wl_surface().id();
        self.pending_toplevels.remove(&key);
        self.toplevel_policy.forget_surface(&key);
        if let Some(&window_id) = self.surface_to_window.get(&key) {
            let _ = self.unmap_toplevel(window_id, surface.wl_surface());
        }
        if let Some(sid) = self.surface_to_id.remove(&key) {
            self.surface_id_to_wl.remove(&sid);
            self.surface_latest_buffer.remove(&sid);
            self.scene.surfaces.remove(sid);
        }
        self.prune_unused_textures();
    }

    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        self.track_new_popup(surface, positioner);
    }

    fn grab(&mut self, surface: PopupSurface, _seat: WlSeat, _serial: smithay::utils::Serial) {
        self.grab_popup(&surface);
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        self.reposition_popup(&surface, positioner, token);
    }

    fn popup_destroyed(&mut self, surface: PopupSurface) {
        self.untrack_popup(&surface);
    }

    fn parent_changed(&mut self, surface: ToplevelSurface) {
        if let Some(&window) = self.surface_to_window.get(&surface.wl_surface().id()) {
            self.toplevel_parent_changed(window, &surface);
        }
    }

    fn fullscreen_request(&mut self, surface: ToplevelSurface, output: Option<WlOutput>) {
        self.toplevel_fullscreen_requested(&surface, true, output.as_ref());
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        self.toplevel_fullscreen_requested(&surface, false, None);
    }

    fn move_request(
        &mut self,
        surface: ToplevelSurface,
        _seat: WlSeat,
        _serial: smithay::utils::Serial,
    ) {
        // A drag ends when the button comes up, which a finger or a pen in the app has not.
        if self.is_session_locked() || self.pressed_without_button() {
            return;
        }
        let Some(&window) = self.surface_to_window.get(&surface.wl_surface().id()) else {
            return;
        };
        self.deliver(&poise_shell::Event::Request {
            window,
            request: poise_shell::Request::Move,
        });
    }

    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        _seat: WlSeat,
        _serial: smithay::utils::Serial,
        edges: xdg_toplevel::ResizeEdge,
    ) {
        // A drag ends when the button comes up, which a finger or a pen in the app has not.
        if self.is_session_locked() || self.pressed_without_button() {
            return;
        }
        let Some(edges) = xdg_resize_edges(edges) else {
            return;
        };
        let Some(&window) = self.surface_to_window.get(&surface.wl_surface().id()) else {
            return;
        };
        self.deliver(&poise_shell::Event::Request {
            window,
            request: poise_shell::Request::Resize { edges },
        });
    }

    // As in sway, windows are never maximized or minimized: the answer is what they have now.
    fn maximize_request(&mut self, surface: ToplevelSurface) {
        self.toplevel_requested(&surface, poise_shell::Request::Maximise);
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        self.toplevel_requested(&surface, poise_shell::Request::Unmaximise);
    }

    fn minimize_request(&mut self, surface: ToplevelSurface) {
        self.toplevel_requested(&surface, poise_shell::Request::Minimise);
    }
}

delegate_xdg_activation!(PoiseState);
delegate_xdg_shell!(PoiseState);
delegate_xdg_decoration!(PoiseState);
delegate_foreign_toplevel_list!(PoiseState);
/// The content size a window plan gives a client: exact, or 0 x 0 (the client picks).
pub(super) fn plan_size(wp: &WindowPlan) -> (i32, i32) {
    match wp.size {
        SizeRule::Exact(size) => (size.w as i32, size.h as i32),
        SizeRule::ClientChooses { .. } => (0, 0),
    }
}

/// The four tiled states of xdg-shell, and whether `edges` sets each.
pub(super) const fn tiled_states(edges: Edges) -> [(xdg_toplevel::State, bool); 4] {
    [
        (xdg_toplevel::State::TiledLeft, edges.left),
        (xdg_toplevel::State::TiledRight, edges.right),
        (xdg_toplevel::State::TiledTop, edges.top),
        (xdg_toplevel::State::TiledBottom, edges.bottom),
    ]
}
