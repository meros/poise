//! Keyboard focus, the seat and idle protocols.

use std::time::Instant;

use poise_shell::Focus;
use poise_types::{LayerKeyboardInteractivity, LayerPlane};
use smithay::input::pointer::CursorImageStatus;
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::SERIAL_COUNTER;
use smithay::wayland::idle_inhibit::IdleInhibitHandler;
use smithay::wayland::idle_notify::{IdleNotifierHandler, IdleNotifierState};
use smithay::wayland::selection::data_device::set_data_device_focus;
use smithay::wayland::selection::primary_selection::set_primary_focus;
use smithay::{delegate_cursor_shape, delegate_idle_inhibit, delegate_idle_notify};

use super::PoiseState;

impl PoiseState {
    /// Resolve keyboard focus priority:
    /// 1. Session lock surface (handled separately while locked)
    /// 2. Topmost mapped `Overlay` or `Top` layer surface with `KeyboardInteractivity::Exclusive`
    /// 3. Explicitly clicked `OnDemand` layer surface (`focused_layer_surface`)
    /// 4. Focused `poise-wm` window
    ///
    /// A menu of the one it is gets the keys itself ([`Self::keys_go_to`]).
    pub fn refresh_keyboard_focus(&mut self) {
        if self.is_session_locked() {
            return;
        }

        let exclusive_layer = self
            .layer_surfaces
            .values()
            .filter(|l| {
                l.mapped
                    && matches!(l.layer, LayerPlane::Overlay | LayerPlane::Top)
                    && l.keyboard_interactivity == LayerKeyboardInteractivity::Exclusive
            })
            .max_by_key(|l| (l.layer.base_z_index(), l.id))
            .map(|l| l.layer_surface.wl_surface().clone());

        let on_demand_layer = self
            .focused_layer_surface
            .as_ref()
            .and_then(|k| self.layer_surfaces.get(k))
            .filter(|l| {
                l.mapped
                    && !self.is_layer_under_fullscreen(l)
                    && matches!(
                        l.keyboard_interactivity,
                        LayerKeyboardInteractivity::OnDemand
                            | LayerKeyboardInteractivity::Exclusive
                    )
            })
            .map(|l| l.layer_surface.wl_surface().clone());

        if on_demand_layer.is_none() {
            self.focused_layer_surface = None;
        }

        let layer_target = exclusive_layer.or(on_demand_layer);
        // Inside a call (from `apply_plan_with`) the shell is out of its box, and the plan the
        // call stored is its word.
        let focus = if self.shell.is_out() {
            self.plan.focus
        } else {
            let now = self.now_ms();
            self.shell.get_mut().plan(&self.world, now).focus
        };
        self.applied_focus = focus;
        let focused_window = match focus {
            Focus::Window(window) if layer_target.is_none() => Some(window),
            _ => None,
        };

        for (&win, toplevel) in &self.window_toplevels {
            let active = focused_window == Some(win);
            toplevel.with_pending_state(|state| {
                if active {
                    state.states.set(xdg_toplevel::State::Activated);
                } else {
                    state.states.unset(xdg_toplevel::State::Activated);
                }
            });
            if toplevel.is_initial_configure_sent() {
                toplevel.send_pending_configure();
            }
        }

        let target_surface = layer_target.or_else(|| {
            focused_window
                .and_then(|w| self.window_toplevels.get(&w))
                .map(|t| t.wl_surface().clone())
        });
        let target_surface = target_surface.map(|s| self.keys_go_to(s));

        let serial = SERIAL_COUNTER.next_serial();
        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.set_focus(self, target_surface.clone(), serial);
        }
        let client = target_surface
            .as_ref()
            .and_then(|s| self.display_handle.get_client(s.id()).ok());
        set_data_device_focus(&self.display_handle, &self.seat, client.clone());
        set_primary_focus(&self.display_handle, &self.seat, client);
    }
}

impl IdleNotifierHandler for PoiseState {
    fn idle_notifier_state(&mut self) -> &mut IdleNotifierState<Self> {
        &mut self.idle_notifier_state
    }
}

impl IdleInhibitHandler for PoiseState {
    fn inhibit(&mut self, surface: WlSurface) {
        self.idle_inhibitor_added(&surface);
    }

    fn uninhibit(&mut self, surface: WlSurface) {
        self.idle_inhibitor_removed(&surface);
    }
}

impl SeatHandler for PoiseState {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }

    fn focus_changed(&mut self, _seat: &Seat<Self>, focused: Option<&WlSurface>) {
        let client = focused.and_then(|s| self.display_handle.get_client(s.id()).ok());
        let next = || SERIAL_COUNTER.next_serial();
        self.focus_log
            .focus(client.map(|c| c.id()), next, Instant::now());
        self.on_keyboard_focus_changed(focused);
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        let surface = match &image {
            CursorImageStatus::Surface(surface) => Some(surface.clone()),
            _ => None,
        };
        self.set_cursor_image(image);
        // Only the cursor in use has an output.
        if let Some(surface) = surface {
            self.update_surface_output(&surface);
        }
    }

    fn led_state_changed(
        &mut self,
        _seat: &Seat<Self>,
        led_state: smithay::input::keyboard::LedState,
    ) {
        self.on_led_state_changed(led_state);
    }
}

delegate_cursor_shape!(PoiseState);
delegate_idle_notify!(PoiseState);
delegate_idle_inhibit!(PoiseState);
// `delegate_seat!`, but `wl_seat` requests go through `crate::seat_requests` first.
smithay::reexports::wayland_server::delegate_global_dispatch!(PoiseState: [
    smithay::reexports::wayland_server::protocol::wl_seat::WlSeat: smithay::wayland::seat::SeatGlobalData<PoiseState>
] => smithay::input::SeatState<PoiseState>);

smithay::reexports::wayland_server::delegate_dispatch!(PoiseState: [
    smithay::reexports::wayland_server::protocol::wl_seat::WlSeat: smithay::wayland::seat::SeatUserData<PoiseState>
] => crate::seat_requests::SeatRequests);

smithay::reexports::wayland_server::delegate_dispatch!(PoiseState: [
    smithay::reexports::wayland_server::protocol::wl_pointer::WlPointer: smithay::wayland::seat::PointerUserData<PoiseState>
] => smithay::input::SeatState<PoiseState>);

smithay::reexports::wayland_server::delegate_dispatch!(PoiseState: [
    smithay::reexports::wayland_server::protocol::wl_keyboard::WlKeyboard: smithay::wayland::seat::KeyboardUserData<PoiseState>
] => smithay::input::SeatState<PoiseState>);

smithay::reexports::wayland_server::delegate_dispatch!(PoiseState: [
    smithay::reexports::wayland_server::protocol::wl_touch::WlTouch: smithay::wayland::seat::TouchUserData<PoiseState>
] => smithay::input::SeatState<PoiseState>);
