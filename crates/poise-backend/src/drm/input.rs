//! What libinput reports, as [`InputEvent`]s for the state. Keys may also end the session or switch
//! the VT, and a device that came gets its settings.

use std::path::Path;
use std::time::{Duration, Instant};

use poise_math::Point;
use poise_types::input::{
    Device, DeviceId, GestureKind, GesturePhase, Input, InputEvent, Pen, PenAction, PenAxes,
    PenKind, PenTool, Scroll, ScrollBy, ScrollSource, Switch, Touch,
};
use smithay::backend::input::{
    AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event as InputEventTrait,
    GestureBeginEvent, GestureEndEvent, GesturePinchUpdateEvent, GestureSwipeUpdateEvent,
    InputEvent as LibinputEvent, KeyState, KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent,
    PointerMotionEvent, ProximityState, Switch as LibinputSwitch, SwitchState, SwitchToggleEvent,
    TabletToolButtonEvent, TabletToolCapabilities as Can, TabletToolEvent,
    TabletToolProximityEvent, TabletToolTipEvent, TabletToolTipState, TabletToolType, TouchEvent,
};
use smithay::backend::libinput::LibinputInputBackend as Libinput;
use smithay::backend::session::Session;
use smithay::reexports::input::Device as LibinputDevice;
use tracing::{debug, error, info, warn};

use super::{DrmRuntime, libinput_config, untold};
use crate::keys::PhysicalKey;
use crate::safety;
use crate::state::PoiseState;

impl DrmRuntime {
    pub(super) fn handle_libinput_event(
        &mut self,
        state: &mut PoiseState,
        event: LibinputEvent<Libinput>,
    ) {
        match event {
            LibinputEvent::DeviceAdded { device } => {
                if self.session_active {
                    self.input_device_added(state, device);
                }
            }
            // Suspending libinput removes every device.
            LibinputEvent::DeviceRemoved { device } => self.input_device_removed(state, &device),
            event => {
                if self.session_active
                    && let Some((device, time, input)) = translate(&event)
                    && let Some(device) = self.input_device_id(&device)
                {
                    let event = InputEvent {
                        device,
                        time,
                        input,
                    };
                    self.take_input(state, &event);
                }
            }
        }
    }

    /// Write down what a device did, before anything is made of it.
    fn record_input(&mut self, event: &InputEvent) {
        if let Some(recorder) = &mut self.input_recorder
            && let Err(err) = recorder.write(event)
        {
            warn!("the input is no longer recorded: {err}");
            self.input_recorder = None;
        }
    }

    fn take_input(&mut self, state: &mut PoiseState, event: &InputEvent) {
        self.record_input(event);
        match &event.input {
            Input::Key { code, pressed } => {
                let (keyboard, time) = (event.device, event.time_ms());
                self.key(state, keyboard, *code, *pressed, time);
                return;
            }
            Input::Switch { switch, on } => info!(trigger = switch.trigger(*on), "switch moved"),
            // While nothing is drawn, only keys (VT switch, emergency exit) and buttons (to drop
            // their releases too) are looked at; motion, scrolling and gestures would go blind.
            Input::Button { .. } => {}
            _ if state.input_held => return,
            _ => {}
        }
        let before = state.pointer_pos;
        state.take_input(event);
        // A locked pointer does not move. When it does, only the cursor of its outputs is drawn
        // again and not the screens.
        if state.pointer_pos != before {
            self.mark_cursor_dirty_for_motion(state, before, state.pointer_pos);
        }
    }

    fn key(
        &mut self,
        state: &mut PoiseState,
        keyboard: DeviceId,
        code: u32,
        pressed: bool,
        time: u32,
    ) {
        match state.physical_key(&mut self.emergency, keyboard, code, pressed, time) {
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

    fn input_device_added(&mut self, state: &mut PoiseState, mut device: LibinputDevice) {
        debug!(device = %device.name(), "libinput device added");
        let path = std::fs::canonicalize(format!("/sys/class/input/{}", device.sysname()));
        let id = DeviceId::unique();
        let added = InputEvent {
            device: id,
            time: Duration::ZERO,
            input: Input::Added(Box::new(Device {
                name: device.name().to_owned(),
                vendor: device.id_vendor(),
                product: device.id_product(),
                types: libinput_config::types_of(&device),
                builtin: path.is_ok_and(|p| is_builtin(&p)),
                size_mm: device.size(),
                configurable: true,
            })),
        };
        self.record_input(&added);
        state.take_input(&added);
        let in_force = libinput_config::configure(&mut device, &state.input_settings(id));
        state.input_device_set(id, in_force);
        crate::keyboard_leds::update_device_leds(
            std::slice::from_mut(&mut device),
            state.keyboard_leds.state(),
        );
        self.untold
            .added(device.sysname(), untold::place_of(device.sysname()));
        self.input_devices.push((device, id));
    }

    fn input_device_removed(&mut self, state: &mut PoiseState, device: &LibinputDevice) {
        debug!(device = %device.name(), "libinput device removed");
        self.untold
            .removed(device.sysname(), self.session_active, Instant::now());
        if let Some(id) = self.input_device_id(device) {
            let removed = InputEvent {
                device: id,
                time: Duration::ZERO,
                input: Input::Removed,
            };
            self.record_input(&removed);
            state.take_input(&removed);
        }
        self.input_devices.retain(|(d, _)| d != device);
    }

    fn input_device_id(&self, device: &LibinputDevice) -> Option<DeviceId> {
        let mut all = self.input_devices.iter();
        all.find(|(d, _)| d == device).map(|(_, id)| *id)
    }
}

/// Whether the device at `sys_path` (in `/sys/devices`) is part of the computer. Sway tells them
/// apart the same way.
fn is_builtin(sys_path: &Path) -> bool {
    !sys_path.to_string_lossy().contains("/usb")
}

/// Which device did what, and when. `None` for what Poise has no use for.
fn translate(event: &LibinputEvent<Libinput>) -> Option<(LibinputDevice, Duration, Input)> {
    use GestureKind::{Hold, Pinch, Swipe};
    Some(match event {
        LibinputEvent::Keyboard { event } => of(
            event,
            Input::Key {
                code: event.key_code().raw().saturating_sub(8),
                pressed: event.state() == KeyState::Pressed,
            },
        ),
        LibinputEvent::PointerMotion { event } => of(
            event,
            Input::Motion {
                by: (event.delta_x(), event.delta_y()),
                unaccelerated: (event.delta_x_unaccel(), event.delta_y_unaccel()),
            },
        ),
        LibinputEvent::PointerMotionAbsolute { event } => {
            of(event, Input::MotionAbsolute { at: place(event) })
        }
        LibinputEvent::PointerButton { event } => of(
            event,
            Input::Button {
                code: event.button_code(),
                pressed: event.state() == ButtonState::Pressed,
            },
        ),
        LibinputEvent::PointerAxis { event } => {
            let along = |axis| {
                Some(ScrollBy {
                    distance: event.amount(axis)?,
                    v120: event.amount_v120(axis),
                })
            };
            of(
                event,
                Input::Scroll(Scroll {
                    source: match event.source() {
                        AxisSource::Wheel => ScrollSource::Wheel,
                        AxisSource::Finger => ScrollSource::Finger,
                        AxisSource::Continuous => ScrollSource::Continuous,
                        AxisSource::WheelTilt => ScrollSource::WheelTilt,
                    },
                    horizontal: along(Axis::Horizontal),
                    vertical: along(Axis::Vertical),
                }),
            )
        }
        LibinputEvent::GestureSwipeBegin { event } => begin(Swipe, event),
        LibinputEvent::GestureSwipeUpdate { event } => {
            let by = (event.delta_x(), event.delta_y());
            of(event, update(Swipe, by, 1.0, 0.0))
        }
        LibinputEvent::GestureSwipeEnd { event } => end(Swipe, event),
        LibinputEvent::GesturePinchBegin { event } => begin(Pinch, event),
        LibinputEvent::GesturePinchUpdate { event } => {
            let by = (event.delta_x(), event.delta_y());
            of(event, update(Pinch, by, event.scale(), event.rotation()))
        }
        LibinputEvent::GesturePinchEnd { event } => end(Pinch, event),
        LibinputEvent::GestureHoldBegin { event } => begin(Hold, event),
        LibinputEvent::GestureHoldEnd { event } => end(Hold, event),
        LibinputEvent::SwitchToggle { event } => of(
            event,
            Input::Switch {
                switch: match SwitchToggleEvent::switch(event)? {
                    LibinputSwitch::Lid => Switch::Lid,
                    LibinputSwitch::TabletMode => Switch::Tablet,
                    _ => return None,
                },
                on: SwitchToggleEvent::state(event) == SwitchState::On,
            },
        ),
        LibinputEvent::TouchDown { event } => of(
            event,
            Input::Touch(Touch::Down {
                slot: event.slot().into(),
                at: place(event),
            }),
        ),
        LibinputEvent::TouchMotion { event } => of(
            event,
            Input::Touch(Touch::Motion {
                slot: event.slot().into(),
                at: place(event),
            }),
        ),
        LibinputEvent::TouchUp { event } => {
            let slot = event.slot().into();
            of(event, Input::Touch(Touch::Up { slot }))
        }
        LibinputEvent::TouchCancel { event } => {
            let slot = event.slot().into();
            of(event, Input::Touch(Touch::Cancel { slot }))
        }
        LibinputEvent::TouchFrame { event } => of(event, Input::Touch(Touch::Frame)),
        LibinputEvent::TabletToolProximity { event } => {
            let near = event.state() == ProximityState::In;
            pen(
                event,
                if near {
                    PenAction::Near
                } else {
                    PenAction::Away
                },
            )
        }
        LibinputEvent::TabletToolAxis { event } => pen(event, PenAction::Move),
        LibinputEvent::TabletToolTip { event } => {
            let down = TabletToolTipEvent::tip_state(event) == TabletToolTipState::Down;
            pen(
                event,
                if down {
                    PenAction::TipDown
                } else {
                    PenAction::TipUp
                },
            )
        }
        LibinputEvent::TabletToolButton { event } => pen(
            event,
            PenAction::Button {
                code: event.button(),
                pressed: TabletToolButtonEvent::button_state(event) == ButtonState::Pressed,
            },
        ),
        LibinputEvent::DeviceAdded { .. }
        | LibinputEvent::DeviceRemoved { .. }
        | LibinputEvent::Special(_) => return None,
    })
}

fn of<E: InputEventTrait<Libinput>>(event: &E, input: Input) -> (LibinputDevice, Duration, Input) {
    (event.device(), Duration::from_micros(event.time()), input)
}

fn place<E: AbsolutePositionEvent<Libinput>>(event: &E) -> (f64, f64) {
    (event.x_transformed(1), event.y_transformed(1))
}

fn begin<E: GestureBeginEvent<Libinput>>(
    kind: GestureKind,
    event: &E,
) -> (LibinputDevice, Duration, Input) {
    let fingers = event.fingers();
    of(event, Input::Gesture(kind, GesturePhase::Begin { fingers }))
}

fn update(kind: GestureKind, by: (f64, f64), scale: f64, rotation: f64) -> Input {
    let phase = GesturePhase::Update {
        delta: Point::new(by.0 as f32, by.1 as f32),
        scale,
        rotation,
    };
    Input::Gesture(kind, phase)
}

fn end<E: GestureEndEvent<Libinput>>(
    kind: GestureKind,
    event: &E,
) -> (LibinputDevice, Duration, Input) {
    let cancelled = event.cancelled();
    of(event, Input::Gesture(kind, GesturePhase::End { cancelled }))
}

fn pen<E: TabletToolEvent<Libinput>>(
    event: &E,
    action: PenAction,
) -> (LibinputDevice, Duration, Input) {
    let tool = event.tool();
    let has = |can| tool.capabilities.contains(can);
    let tilted = event.tilt_x_has_changed() || event.tilt_y_has_changed();
    let input = Input::Pen(Pen {
        tool: PenTool {
            kind: match tool.tool_type {
                TabletToolType::Pen => PenKind::Pen,
                TabletToolType::Eraser => PenKind::Eraser,
                TabletToolType::Brush => PenKind::Brush,
                TabletToolType::Pencil => PenKind::Pencil,
                TabletToolType::Airbrush => PenKind::Airbrush,
                TabletToolType::Mouse => PenKind::Mouse,
                TabletToolType::Lens => PenKind::Lens,
                TabletToolType::Totem => PenKind::Totem,
                TabletToolType::Unknown => PenKind::Unknown,
            },
            serial: tool.hardware_serial,
            wacom_id: tool.hardware_id_wacom,
            pressure: has(Can::PRESSURE),
            distance: has(Can::DISTANCE),
            tilt: has(Can::TILT),
            rotation: has(Can::ROTATION),
            slider: has(Can::SLIDER),
            wheel: has(Can::WHEEL),
        },
        action,
        at: place(event),
        by: (event.delta_x(), event.delta_y()),
        axes: PenAxes {
            pressure: event.pressure_has_changed().then(|| event.pressure()),
            distance: event.distance_has_changed().then(|| event.distance()),
            tilt: tilted.then(|| event.tilt()),
            rotation: event.rotation_has_changed().then(|| event.rotation()),
            slider: event.slider_has_changed().then(|| event.slider_position()),
            wheel: event
                .wheel_has_changed()
                .then(|| (event.wheel_delta(), event.wheel_delta_discrete())),
        },
    });
    of(event, input)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_device_on_usb_is_not_builtin() {
        let builtin = |path: &str| super::is_builtin(path.as_ref());
        assert!(builtin(
            "/sys/devices/pci0000:00/0000:00:10.0/0018:056A:53E1.0001/input/input6/event6"
        ));
        assert!(!builtin(
            "/sys/devices/pci0000:00/0000:00:14.0/usb3/3-1/3-1:1.0/0003:0001:0002.0004/input/input20/event20"
        ));
    }
}
