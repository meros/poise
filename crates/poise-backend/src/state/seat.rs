//! Keyboard focus, the seat and idle protocols.

use poise_shell::Focus;
use poise_types::{LayerKeyboardInteractivity, LayerPlane};
use poise_wayland::{ClientId, CursorLook, CursorOf, CursorWish, Serial};
use smithay::input::pointer::{CursorImageAttributes, CursorImageStatus, CursorImageSurfaceData};
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::SERIAL_COUNTER;
use smithay::wayland::compositor::with_states;

use super::PoiseState;
use super::screen_input::is_client;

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
            .map(|l| l.surface.clone());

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
            .map(|l| l.surface.clone());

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

        for (&win, &surface) in &self.window_toplevels {
            let active = focused_window == Some(win);
            (self.clients).plan_toplevel(surface, |state| state.activated = active);
            if self.clients.toplevel_started(surface) {
                self.clients.tell_toplevel(surface);
            }
        }

        let target_surface =
            layer_target.or_else(|| focused_window.and_then(|w| self.window_object(w)).cloned());
        let target_surface = target_surface.map(|s| self.keys_go_to(s));

        let serial = SERIAL_COUNTER.next_serial();
        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.set_focus(self, target_surface.clone(), serial);
        }
        self.keyboard_went_to(target_surface.as_ref(), serial);
    }

    /// Who has the keyboard may copy and write, and hears what is copied. `serial`: what it heard with the
    /// keyboard.
    pub(super) fn keyboard_went_to(
        &mut self,
        surface: Option<&WlSurface>,
        serial: smithay::utils::Serial,
    ) {
        if let Some(serial) = Serial::new(serial.into()) {
            let surface = surface.map(|s| self.clients.surfaces.name(s));
            self.clients.focus_keyboard(surface, serial, self.now_ms());
            self.place_choosers();
        }
    }

    /// An app says how the cursor looks over it.
    pub(crate) fn cursor_wished(&mut self, CursorWish { of, look }: CursorWish) {
        // Of a pen `poise-wayland` knows who has it.
        if let CursorOf::Pointer { app, serial } = of
            && !self.sets_pointer_cursor(&app, serial)
        {
            return;
        }
        let image = match look {
            CursorLook::Hidden => CursorImageStatus::Hidden,
            CursorLook::Named(icon) => CursorImageStatus::Named(icon),
            CursorLook::Surface { surface, hotspot } => {
                let Some(surface) = self.clients.surfaces.object(surface).cloned() else {
                    return;
                };
                with_states(&surface, |states| {
                    let data = states.data_map.get_or_insert_threadsafe(|| {
                        let hotspot = (0, 0).into();
                        CursorImageSurfaceData::new(CursorImageAttributes { hotspot })
                    });
                    data.lock().expect("one thread").hotspot = hotspot.into();
                });
                CursorImageStatus::Surface(surface)
            }
        };
        self.app_sets_cursor(image);
    }

    /// Whether `app` has the pointer since the event with `serial`. While it drags something, it may change
    /// the look at any time.
    fn sets_pointer_cursor(&self, app: &ClientId, serial: u32) -> bool {
        let Some(pointer) = self.seat.get_pointer() else {
            return false;
        };
        let pressed = pointer.grab_start_data().and_then(|d| d.focus);
        pressed.is_some_and(|(surface, _)| is_client(&surface, app))
            || (pointer.last_enter() == Some(serial.into())
                && (pointer.current_focus()).is_some_and(|surface| is_client(&surface, app)))
    }

    fn app_sets_cursor(&mut self, image: CursorImageStatus) {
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
}

impl SeatHandler for PoiseState {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }

    fn focus_changed(&mut self, _seat: &Seat<Self>, focused: Option<&WlSurface>) {
        self.on_keyboard_focus_changed(focused);
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        self.app_sets_cursor(image);
    }

    fn led_state_changed(
        &mut self,
        _seat: &Seat<Self>,
        led_state: smithay::input::keyboard::LedState,
    ) {
        self.on_led_state_changed(led_state);
    }
}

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
