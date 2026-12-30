//! Windows (`xdg_toplevel`): configures, requests and decoration.

use poise_shell::{DecorationWish, Edges, SizeRule, WindowPlan, WindowStates};
use poise_types::WindowId;
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::{self, WmCapabilities};
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_seat::WlSeat;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{DisplayHandle, Resource};
use smithay::utils::{Serial, Size as SmithaySize};
use smithay::wayland::compositor::{Cacheable, with_states};
use smithay::wayland::shell::xdg::decoration::XdgDecorationHandler;
use smithay::wayland::shell::xdg::{PopupSurface, PositionerState, ToplevelState, ToplevelSurface, XdgShellHandler, XdgShellState, XdgToplevelSurfaceData};
use smithay::{delegate_xdg_decoration, delegate_xdg_shell};

use super::PoiseState;
use crate::desktop_compat::monotonic_now;

/// The configure that was acked before a commit. It takes effect with that commit, which may wait
/// for the GPU while the client acks the next one.
#[derive(Debug, Default)]
struct Acked(Option<Serial>);

impl Cacheable for Acked {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        Self(self.0.take())
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        if self.0.is_some() {
            *into = self;
        }
    }
}

/// The configure that the commits of `surface` since the last call answer, if any.
pub(super) fn take_acked(surface: &WlSurface) -> Option<Serial> {
    with_states(surface, |states| {
        states.cached_state.get::<Acked>().current().0.take()
    })
}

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
            self.transactions.send_size(window, serial);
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
            set_layout_states(state, states);
            set_state(state, xdg_toplevel::State::Activated, states.activated);
            set_state(state, xdg_toplevel::State::Resizing, states.resizing);
        });
        let changed = toplevel.has_pending_changes();
        let serial = toplevel.send_configure();
        changed.then_some(serial)
    }
}

/// Turn `state` on or off. Returns whether that changed something.
pub(super) fn set_state(state: &mut ToplevelState, which: xdg_toplevel::State, on: bool) -> bool {
    if on {
        state.states.set(which)
    } else {
        state.states.unset(which)
    }
}

/// The states and the capabilities of a toplevel that say how it is laid out. Returns whether that
/// changed something.
pub(super) fn set_layout_states(state: &mut ToplevelState, states: &WindowStates) -> bool {
    let mut changed = set_state(state, xdg_toplevel::State::Fullscreen, states.fullscreen);
    changed |= set_state(state, xdg_toplevel::State::Maximized, states.maximised);
    for (edge, on) in tiled_states(states.tiled) {
        changed |= set_state(state, edge, on);
    }
    for (capability, on) in [
        (WmCapabilities::Maximize, states.can_maximise),
        (WmCapabilities::Minimize, states.can_minimise),
    ] {
        changed |= if on {
            state.capabilities.set(capability)
        } else {
            state.capabilities.unset(capability)
        };
    }
    changed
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

impl XdgDecorationHandler for PoiseState {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        self.decoration_asked(&toplevel, DecorationWish::Open);
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, mode: DecorationMode) {
        let wish = match mode {
            DecorationMode::ClientSide => DecorationWish::Client,
            _ => DecorationWish::Server,
        };
        self.decoration_asked(&toplevel, wish);
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        self.decoration_asked(&toplevel, DecorationWish::Open);
    }
}

impl XdgShellHandler for PoiseState {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn title_changed(&mut self, surface: ToplevelSurface) {
        if let Some(deadly) = crate::host::CRASH_ON_TITLE.get() {
            let title = with_states(surface.wl_surface(), |states| {
                let data = states.data_map.get::<XdgToplevelSurfaceData>()?;
                data.lock().ok()?.title.clone()
            });
            assert!(title.as_ref() != Some(deadly), "asked to crash on {deadly}");
        }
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
            with_states(&surface, |states| {
                states.cached_state.get::<Acked>().pending().0 = Some(c.serial);
            });
            let mut times = self.resize_times.borrow_mut();
            if !times.is_idle() {
                times.acked(window, c.serial, monotonic_now());
            }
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
        self.forget_ready_window(&key);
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

    // The shell does it for some windows. The answer is what the window has then.
    fn maximize_request(&mut self, surface: ToplevelSurface) {
        self.toplevel_maximise_requested(&surface, true);
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        self.toplevel_maximise_requested(&surface, false);
    }

    fn minimize_request(&mut self, surface: ToplevelSurface) {
        self.toplevel_minimise_requested(&surface);
    }
}

delegate_xdg_shell!(PoiseState);
delegate_xdg_decoration!(PoiseState);
/// The content size a window plan gives a client: exact, or 0 x 0 (the client picks).
pub(super) fn plan_size(wp: &WindowPlan) -> (i32, i32) {
    match wp.size {
        SizeRule::Exact(size) => (size.w as i32, size.h as i32),
        SizeRule::ClientChooses { .. } => (0, 0),
    }
}

/// The four tiled states of xdg-shell, and whether `edges` sets each.
const fn tiled_states(edges: Edges) -> [(xdg_toplevel::State, bool); 4] {
    [
        (xdg_toplevel::State::TiledLeft, edges.left),
        (xdg_toplevel::State::TiledRight, edges.right),
        (xdg_toplevel::State::TiledTop, edges.top),
        (xdg_toplevel::State::TiledBottom, edges.bottom),
    ]
}
