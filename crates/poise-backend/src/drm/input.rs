//! What libinput reports: devices that come and go, and their events for the state.

use std::time::Instant;

use poise_math::Point;
use smithay::backend::input::{
    AbsolutePositionEvent, Axis, ButtonState, Event as InputEventTrait, GestureBeginEvent,
    GestureEndEvent, GesturePinchUpdateEvent, GestureSwipeUpdateEvent,
    InputEvent as SmithayInputEvent, KeyState, KeyboardKeyEvent, PointerAxisEvent,
    PointerButtonEvent, PointerMotionEvent, ProximityState, Switch, SwitchState, SwitchToggleEvent,
    TabletToolButtonEvent, TabletToolEvent, TabletToolProximityEvent, TabletToolTipEvent,
    TabletToolTipState, TouchEvent,
};
use smithay::backend::libinput::LibinputInputBackend;
use smithay::backend::session::Session;
use smithay::reexports::input::{self as libinput_rs, DeviceCapability};
use tracing::{debug, error, info, warn};

use super::{DrmRuntime, libinput_config, untold};
use crate::input_devices::{NewDevice, Scroll};
use crate::keys::PhysicalKey;
use crate::safety;
use crate::state::{PenAxes, PenEvent, PoiseState, ScreenDevice, ScreenInputKind};

impl DrmRuntime {
    pub(super) fn handle_libinput_event(
        &mut self,
        state: &mut PoiseState,
        event: SmithayInputEvent<LibinputInputBackend>,
    ) {
        // Suspending libinput removes every device.
        if !self.session_active && !matches!(event, SmithayInputEvent::DeviceRemoved { .. }) {
            return;
        }
        // While nothing is drawn, only keys (VT switch, emergency exit) and buttons (to drop
        // their releases too) are looked at; motion, scrolling and gestures would go blind.
        if state.input_held
            && !matches!(
                event,
                SmithayInputEvent::Keyboard { .. }
                    | SmithayInputEvent::PointerButton { .. }
                    | SmithayInputEvent::SwitchToggle { .. }
                    | SmithayInputEvent::DeviceAdded { .. }
                    | SmithayInputEvent::DeviceRemoved { .. }
            )
        {
            return;
        }
        match event {
            SmithayInputEvent::Keyboard { event } => {
                if event.state() == KeyState::Pressed
                    && let Some(id) = self.input_device_id(&event.device())
                {
                    state.typed_on(id);
                }
                match state.physical_key(
                    &mut self.emergency,
                    event.key_code(),
                    event.state(),
                    event.time_msec(),
                ) {
                    PhysicalKey::Done => {}
                    PhysicalKey::EmergencyExit => {
                        error!("emergency exit chord (Ctrl+Alt+Shift+Escape) pressed; exiting");
                        safety::request_shutdown();
                        state.running = false;
                    }
                    PhysicalKey::SwitchVt(vt) => {
                        self.leave_hdr();
                        if let Err(err) = self.session.change_vt(vt) {
                            warn!(vt, "libseat change_vt failed: {err}");
                        }
                    }
                }
            }
            SmithayInputEvent::PointerMotion { event } => {
                let before = state.pointer_pos;
                state.forward_relative_pointer_motion(
                    event.delta_x(),
                    event.delta_y(),
                    event.delta_x_unaccel(),
                    event.delta_y_unaccel(),
                    event.time(),
                );
                // Locked pointer does not move; when it DOES move, mark ONLY cursor_dirty on the
                // affected output(s) — never full primary-plane redraw across all monitors.
                if state.pointer_pos != before {
                    self.mark_cursor_dirty_for_motion(state, before, state.pointer_pos);
                }
            }
            SmithayInputEvent::GestureSwipeBegin { event } => {
                state.gesture_swipe_begin(event.fingers(), event.time_msec());
            }
            SmithayInputEvent::GestureSwipeUpdate { event } => {
                state.gesture_swipe_update(event.delta_x(), event.delta_y(), event.time_msec());
            }
            SmithayInputEvent::GestureSwipeEnd { event } => {
                state.gesture_swipe_end(event.cancelled(), event.time_msec());
            }
            SmithayInputEvent::GesturePinchBegin { event } => {
                state.gesture_pinch_begin(event.fingers(), event.time_msec());
            }
            SmithayInputEvent::GesturePinchUpdate { event } => {
                state.gesture_pinch_update(
                    event.delta_x(),
                    event.delta_y(),
                    event.scale(),
                    event.rotation(),
                    event.time_msec(),
                );
            }
            SmithayInputEvent::GesturePinchEnd { event } => {
                state.gesture_pinch_end(event.cancelled(), event.time_msec());
            }
            SmithayInputEvent::GestureHoldBegin { event } => {
                state.gesture_hold_begin(event.fingers(), event.time_msec());
            }
            SmithayInputEvent::GestureHoldEnd { event } => {
                state.gesture_hold_end(event.cancelled(), event.time_msec());
            }
            SmithayInputEvent::PointerMotionAbsolute { event } => {
                let before = state.pointer_pos;
                let bounds = state
                    .total_output_bounds()
                    .unwrap_or_else(|| state.output_rect());
                let x = bounds.x + event.x_transformed(bounds.w.round().max(1.0) as i32) as f32;
                let y = bounds.y + event.y_transformed(bounds.h.round().max(1.0) as i32) as f32;
                state.forward_pointer_motion(Point::new(x, y), event.time_msec());
                if state.pointer_pos != before {
                    self.mark_cursor_dirty_for_motion(state, before, state.pointer_pos);
                }
            }
            SmithayInputEvent::PointerButton { event } => {
                state.physical_button(
                    event.button_code(),
                    event.state() == ButtonState::Pressed,
                    event.time_msec(),
                );
            }
            SmithayInputEvent::PointerAxis { event } => {
                let mut scroll = Scroll::new(event.time_msec(), event.source());
                for axis in [Axis::Horizontal, Axis::Vertical] {
                    scroll.add(axis, event.amount(axis), event.amount_v120(axis));
                }
                if let Some(id) = self.input_device_id(&event.device()) {
                    state.scroll_by(id, scroll);
                }
            }
            SmithayInputEvent::SwitchToggle { event } => {
                if let Some(Switch::Lid) = SwitchToggleEvent::switch(&event) {
                    let trigger = match SwitchToggleEvent::state(&event) {
                        SwitchState::On => "lid:on",
                        SwitchState::Off => "lid:off",
                    };
                    info!(trigger, "lid switch toggled");
                    state.handle_switch_trigger(trigger);
                }
            }
            SmithayInputEvent::DeviceAdded { mut device } => {
                debug!(device = %device.name(), "libinput device added");
                let id = state.input_device_added(NewDevice {
                    name: device.name().to_owned(),
                    vendor: device.id_vendor(),
                    product: device.id_product(),
                    types: libinput_config::types_of(&device),
                    hardware: true,
                });
                let in_force = libinput_config::configure(&mut device, &state.input_settings(id));
                state.input_device_set(id, in_force);
                state.world_device_added(&device);
                crate::keyboard_leds::update_device_leds(
                    std::slice::from_mut(&mut device),
                    state.keyboard_leds.state(),
                );
                self.add_screen_device(state, &device);
                self.untold
                    .added(device.sysname(), untold::place_of(device.sysname()));
                self.input_devices.push((device, id));
            }
            SmithayInputEvent::DeviceRemoved { device } => {
                debug!(device = %device.name(), "libinput device removed");
                self.untold
                    .removed(device.sysname(), self.session_active, Instant::now());
                state.world_device_removed(&device);
                if let Some(id) = self.input_device_id(&device) {
                    state.input_device_removed(id);
                }
                self.input_devices.retain(|(d, _)| *d != device);
                self.remove_screen_device(state, &device);
            }
            SmithayInputEvent::TouchDown { event } => {
                if let Some(id) = self.screen_device(&event.device(), ScreenInputKind::Touch) {
                    let (x, y) = (event.x_transformed(1), event.y_transformed(1));
                    state.touch_down(id, event.slot().into(), x, y, event.time_msec());
                }
            }
            SmithayInputEvent::TouchMotion { event } => {
                if let Some(id) = self.screen_device(&event.device(), ScreenInputKind::Touch) {
                    let (x, y) = (event.x_transformed(1), event.y_transformed(1));
                    state.touch_motion(id, event.slot().into(), x, y, event.time_msec());
                }
            }
            SmithayInputEvent::TouchUp { event } => {
                if let Some(id) = self.screen_device(&event.device(), ScreenInputKind::Touch) {
                    state.touch_up(id, event.slot().into(), event.time_msec());
                }
            }
            // Also a palm, and a finger while a pen of the same screen is near it.
            SmithayInputEvent::TouchCancel { event } => {
                if let Some(id) = self.screen_device(&event.device(), ScreenInputKind::Touch) {
                    state.touch_cancel(id, event.slot().into(), event.time_msec());
                }
            }
            SmithayInputEvent::TouchFrame { .. } => state.touch_frame(),
            SmithayInputEvent::TabletToolProximity { event } => {
                let near = event.state() == ProximityState::In;
                self.pen(state, &event, |state, pen| state.pen_near(pen, near));
            }
            SmithayInputEvent::TabletToolAxis { event } => {
                self.pen(state, &event, |state, pen| state.pen_moved(pen));
            }
            SmithayInputEvent::TabletToolTip { event } => {
                let down = TabletToolTipEvent::tip_state(&event) == TabletToolTipState::Down;
                self.pen(state, &event, |state, pen| state.pen_tip(pen, down));
            }
            SmithayInputEvent::TabletToolButton { event } => {
                let pressed = TabletToolButtonEvent::button_state(&event) == ButtonState::Pressed;
                self.pen(state, &event, |state, pen| {
                    state.pen_button(pen, event.button(), pressed);
                });
            }
            _ => {}
        }
    }

    fn input_device_id(&self, device: &libinput_rs::Device) -> Option<u32> {
        let mut all = self.input_devices.iter();
        all.find(|(d, _)| d == device).map(|(_, id)| *id)
    }

    fn add_screen_device(&mut self, state: &mut PoiseState, device: &libinput_rs::Device) {
        for (capability, kind) in [
            (DeviceCapability::Touch, ScreenInputKind::Touch),
            (DeviceCapability::TabletTool, ScreenInputKind::Pen),
        ] {
            if !device.has_capability(capability) {
                continue;
            }
            let path = std::fs::canonicalize(format!("/sys/class/input/{}", device.sysname()));
            let id = state.screen_device_added(ScreenDevice {
                kind,
                name: device.name().to_owned(),
                vendor: device.id_vendor(),
                product: device.id_product(),
                builtin: path.is_ok_and(|p| ScreenDevice::is_builtin(&p)),
                size_mm: device.size(),
            });
            self.screen_devices.push((device.clone(), kind, id));
        }
    }

    fn remove_screen_device(&mut self, state: &mut PoiseState, device: &libinput_rs::Device) {
        let (gone, left): (Vec<_>, Vec<_>) = std::mem::take(&mut self.screen_devices)
            .into_iter()
            .partition(|(d, ..)| d == device);
        self.screen_devices = left;
        for (_, _, id) in gone {
            // Two of the same model share a number.
            if !self.screen_devices.iter().any(|(.., other)| *other == id) {
                state.screen_device_removed(id);
            }
        }
    }

    fn screen_device(&self, device: &libinput_rs::Device, kind: ScreenInputKind) -> Option<u32> {
        let mut all = self.screen_devices.iter();
        all.find(|(d, k, _)| d == device && *k == kind)
            .map(|(.., id)| *id)
    }

    /// Hand a pen's event to the state, and redraw the cursor, which follows the pen.
    fn pen<E: TabletToolEvent<LibinputInputBackend>>(
        &mut self,
        state: &mut PoiseState,
        event: &E,
        handle: impl FnOnce(&mut PoiseState, &PenEvent),
    ) {
        let Some(device) = self.screen_device(&event.device(), ScreenInputKind::Pen) else {
            return;
        };
        let tilted = event.tilt_x_has_changed() || event.tilt_y_has_changed();
        let axes = PenAxes {
            pressure: event.pressure_has_changed().then(|| event.pressure()),
            distance: event.distance_has_changed().then(|| event.distance()),
            tilt: tilted.then(|| event.tilt()),
            rotation: event.rotation_has_changed().then(|| event.rotation()),
            slider: event.slider_has_changed().then(|| event.slider_position()),
            wheel: event
                .wheel_has_changed()
                .then(|| (event.wheel_delta(), event.wheel_delta_discrete())),
        };
        let pen = PenEvent {
            device,
            tool: event.tool(),
            at: (event.x_transformed(1), event.y_transformed(1)),
            delta: (event.delta_x(), event.delta_y()),
            axes,
            time: event.time_msec(),
        };
        let before = state.pointer_pos;
        handle(state, &pen);
        if state.pointer_pos != before {
            self.mark_cursor_dirty_for_motion(state, before, state.pointer_pos);
        }
    }
}
