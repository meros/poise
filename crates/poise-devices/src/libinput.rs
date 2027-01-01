//! Input devices through libinput, as plain events.

mod plugins;
mod settings;

use std::cell::RefCell;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use ::input::event::gesture::{
    GestureEndEvent, GestureEventCoordinates, GestureEventTrait, GestureHoldEvent,
    GesturePinchEvent, GesturePinchEventTrait, GestureSwipeEvent,
};
use ::input::event::keyboard::{KeyState, KeyboardEventTrait};
use ::input::event::pointer::{Axis, ButtonState, PointerEventTrait, PointerScrollEvent};
use ::input::event::switch::{Switch as Moved, SwitchEventTrait, SwitchState};
use ::input::event::tablet_tool::{ProximityState, TabletToolEventTrait, TabletToolType, TipState};
use ::input::event::touch::{TouchEventPosition, TouchEventSlot, TouchEventTrait};
use ::input::event::{
    DeviceEvent, EventTrait, GestureEvent, KeyboardEvent, PointerEvent, SwitchEvent,
    TabletToolEvent, TouchEvent,
};
use ::input::{Device as Handle, DeviceCapability, Event, Led, Libinput, LibinputInterface};
use poise_math::Point;
use poise_types::input::{
    Device, DeviceId, DeviceSettings, GestureKind, GesturePhase, Input, InputEvent, Pen, PenAction,
    PenAxes, PenKind, PenTool, Scroll, ScrollBy, ScrollSource, Switch, Touch,
};
use tracing::{debug, warn};

use crate::devices::{Lights, Reader};
use crate::opener::Opener;

/// Readable ([`AsFd`]) when a device has something to say.
pub struct LibinputReader {
    context: Libinput,
    /// Those that libinput has told of.
    devices: Vec<(Handle, DeviceId)>,
    lights: Led,
}

struct Interface(Rc<RefCell<Opener>>);

impl LibinputInterface for Interface {
    fn open_restricted(&mut self, path: &Path, _flags: i32) -> Result<OwnedFd, i32> {
        let opened = self.0.borrow_mut().open(path);
        opened.map_err(|err| err.raw_os_error().unwrap_or(libc::EPERM))
    }

    fn close_restricted(&mut self, fd: OwnedFd) {
        self.0.borrow_mut().close(fd);
    }
}

impl LibinputReader {
    /// Opens all devices of a udev seat.
    pub fn new(opener: Rc<RefCell<Opener>>, seat: &str) -> Result<Self, String> {
        let mut context = Libinput::new_with_udev(Interface(opener));
        plugins::load(&context);
        context
            .udev_assign_seat(seat)
            .map_err(|()| format!("libinput cannot look for the devices of the seat '{seat}'"))?;
        Ok(Self {
            context,
            devices: Vec::new(),
            lights: Led::empty(),
        })
    }

    fn id_of(&self, device: &Handle) -> Option<DeviceId> {
        let mut all = self.devices.iter();
        all.find(|(d, _)| d == device).map(|(_, id)| *id)
    }

    fn added(&mut self, mut device: Handle) -> InputEvent {
        let id = DeviceId::unique();
        debug!(device = %device.name(), ?id, "a device came");
        let place = std::fs::canonicalize(format!("/sys/class/input/{}", device.sysname()));
        let added = InputEvent {
            device: id,
            time: Duration::ZERO,
            input: Input::Added(Box::new(Device {
                name: device.name().to_owned(),
                vendor: device.id_vendor(),
                product: device.id_product(),
                types: settings::types_of(&device),
                builtin: place.is_ok_and(|p| is_builtin(&p)),
                size_mm: device.size(),
                configurable: true,
            })),
        };
        light(&mut device, self.lights);
        self.devices.push((device, id));
        added
    }

    fn removed(&mut self, device: &Handle) -> Option<InputEvent> {
        debug!(device = %device.name(), "a device went");
        let at = self.devices.iter().position(|(d, _)| d == device)?;
        Some(InputEvent {
            device: self.devices.swap_remove(at).1,
            time: Duration::ZERO,
            input: Input::Removed,
        })
    }
}

impl AsFd for LibinputReader {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.context.as_fd()
    }
}

impl Reader for LibinputReader {
    fn dispatch(&mut self) {
        if let Err(err) = self.context.dispatch() {
            warn!("the input devices cannot be read: {err}");
        }
    }

    fn next(&mut self) -> Option<InputEvent> {
        loop {
            let event = self.context.next()?;
            let found = match &event {
                Event::Device(DeviceEvent::Added(e)) => Some(self.added(e.device())),
                Event::Device(DeviceEvent::Removed(e)) => self.removed(&e.device()),
                event => translate(event).and_then(|(time, input)| {
                    Some(InputEvent {
                        device: self.id_of(&event.device())?,
                        time: Duration::from_micros(time),
                        input,
                    })
                }),
            };
            if found.is_some() {
                return found;
            }
        }
    }

    fn close_all(&mut self) {
        self.context.suspend();
    }

    fn open_all(&mut self) -> bool {
        let found = self.context.resume().is_ok();
        if !found {
            warn!("libinput cannot look for the devices");
        }
        found
    }

    fn set(&mut self, device: DeviceId, set: &DeviceSettings) -> Option<DeviceSettings> {
        let mut all = self.devices.iter_mut();
        let (device, _) = all.find(|(_, id)| *id == device)?;
        Some(settings::configure(device, set))
    }

    fn set_lights(&mut self, lights: Lights) {
        self.lights = led(lights);
        for (device, _) in &mut self.devices {
            light(device, self.lights);
        }
    }
}

fn led(lights: Lights) -> Led {
    let mut led = Led::empty();
    led.set(Led::NUMLOCK, lights.num_lock);
    led.set(Led::CAPSLOCK, lights.caps_lock);
    led.set(Led::SCROLLLOCK, lights.scroll_lock);
    led
}

fn light(device: &mut Handle, led: Led) {
    if device.has_capability(DeviceCapability::Keyboard) {
        device.led_update(led);
    }
}

/// Whether the device at `place` (in `/sys/devices`) is part of the computer. Sway tells them apart
/// the same way.
fn is_builtin(place: &Path) -> bool {
    !place.to_string_lossy().contains("/usb")
}

/// When, in microseconds, and what. `None` for what Poise has no use for.
fn translate(event: &Event) -> Option<(u64, Input)> {
    Some(match event {
        Event::Keyboard(KeyboardEvent::Key(e)) => {
            let pressed = e.key_state() == KeyState::Pressed;
            let code = e.key();
            (e.time_usec(), Input::Key { code, pressed })
        }
        Event::Pointer(e) => return pointer(e),
        Event::Gesture(e) => return gesture(e),
        Event::Touch(e) => return touch(e),
        Event::Tablet(e) => return pen_event(e),
        Event::Switch(SwitchEvent::Toggle(e)) => {
            let switch = match e.switch()? {
                Moved::Lid => Switch::Lid,
                Moved::TabletMode => Switch::Tablet,
                _ => return None,
            };
            let on = e.switch_state() == SwitchState::On;
            (e.time_usec(), Input::Switch { switch, on })
        }
        _ => return None,
    })
}

fn pointer(event: &PointerEvent) -> Option<(u64, Input)> {
    let input = match event {
        PointerEvent::Motion(e) => Input::Motion {
            by: (e.dx(), e.dy()),
            unaccelerated: (e.dx_unaccelerated(), e.dy_unaccelerated()),
        },
        PointerEvent::MotionAbsolute(e) => Input::MotionAbsolute {
            at: (e.absolute_x_transformed(1), e.absolute_y_transformed(1)),
        },
        PointerEvent::Button(e) => Input::Button {
            code: e.button(),
            pressed: e.button_state() == ButtonState::Pressed,
        },
        PointerEvent::ScrollWheel(e) => scroll(ScrollSource::Wheel, e, |axis| {
            Some(e.scroll_value_v120(axis))
        }),
        PointerEvent::ScrollFinger(e) => scroll(ScrollSource::Finger, e, |_| None),
        PointerEvent::ScrollContinuous(e) => scroll(ScrollSource::Continuous, e, |_| None),
        // `Axis`, the older form of the three above, comes beside them.
        _ => return None,
    };
    Some((event.time_usec(), input))
}

fn scroll(
    source: ScrollSource,
    event: &impl PointerScrollEvent,
    v120: impl Fn(Axis) -> Option<f64>,
) -> Input {
    let along = |axis| {
        event.has_axis(axis).then(|| ScrollBy {
            distance: event.scroll_value(axis),
            v120: v120(axis),
        })
    };
    Input::Scroll(Scroll {
        source,
        horizontal: along(Axis::Horizontal),
        vertical: along(Axis::Vertical),
    })
}

fn gesture(event: &GestureEvent) -> Option<(u64, Input)> {
    let begin = || GesturePhase::Begin {
        fingers: event.finger_count() as u32,
    };
    let update = |by: &dyn GestureEventCoordinates, scale, rotation| GesturePhase::Update {
        delta: Point::new(by.dx() as f32, by.dy() as f32),
        scale,
        rotation,
    };
    let end = |e: &dyn GestureEndEvent| GesturePhase::End {
        cancelled: e.cancelled(),
    };
    let (kind, phase) = match event {
        GestureEvent::Swipe(e) => (
            GestureKind::Swipe,
            match e {
                GestureSwipeEvent::Begin(_) => begin(),
                GestureSwipeEvent::Update(e) => update(e, 1.0, 0.0),
                GestureSwipeEvent::End(e) => end(e),
                _ => return None,
            },
        ),
        GestureEvent::Pinch(e) => (
            GestureKind::Pinch,
            match e {
                GesturePinchEvent::Begin(_) => begin(),
                GesturePinchEvent::Update(e) => update(e, e.scale(), e.angle_delta()),
                GesturePinchEvent::End(e) => end(e),
                _ => return None,
            },
        ),
        GestureEvent::Hold(e) => (
            GestureKind::Hold,
            match e {
                GestureHoldEvent::Begin(_) => begin(),
                GestureHoldEvent::End(e) => end(e),
                _ => return None,
            },
        ),
        _ => return None,
    };
    Some((event.time_usec(), Input::Gesture(kind, phase)))
}

fn touch(event: &TouchEvent) -> Option<(u64, Input)> {
    // A screen for one finger has no slots.
    let slot = |e: &dyn TouchEventSlot| e.slot().map_or(-1, |slot| slot as i32);
    let at = |e: &dyn TouchEventPosition| (e.x_transformed(1), e.y_transformed(1));
    let touch = match event {
        TouchEvent::Down(e) => Touch::Down {
            slot: slot(e),
            at: at(e),
        },
        TouchEvent::Motion(e) => Touch::Motion {
            slot: slot(e),
            at: at(e),
        },
        TouchEvent::Up(e) => Touch::Up { slot: slot(e) },
        TouchEvent::Cancel(e) => Touch::Cancel { slot: slot(e) },
        TouchEvent::Frame(_) => Touch::Frame,
        _ => return None,
    };
    Some((event.time_usec(), Input::Touch(touch)))
}

fn pen_event(event: &TabletToolEvent) -> Option<(u64, Input)> {
    let action = match event {
        TabletToolEvent::Axis(_) => PenAction::Move,
        TabletToolEvent::Proximity(e) => match e.proximity_state() {
            ProximityState::In => PenAction::Near,
            ProximityState::Out => PenAction::Away,
        },
        TabletToolEvent::Tip(e) => match e.tip_state() {
            TipState::Down => PenAction::TipDown,
            TipState::Up => PenAction::TipUp,
        },
        TabletToolEvent::Button(e) => PenAction::Button {
            code: e.button(),
            pressed: e.button_state() == ButtonState::Pressed,
        },
        _ => return None,
    };
    let tool = event.tool();
    let tilted = event.tilt_x_has_changed() || event.tilt_y_has_changed();
    let pen = Pen {
        tool: PenTool {
            kind: match tool.tool_type() {
                Some(TabletToolType::Pen) => PenKind::Pen,
                Some(TabletToolType::Eraser) => PenKind::Eraser,
                Some(TabletToolType::Brush) => PenKind::Brush,
                Some(TabletToolType::Pencil) => PenKind::Pencil,
                Some(TabletToolType::Airbrush) => PenKind::Airbrush,
                Some(TabletToolType::Mouse) => PenKind::Mouse,
                Some(TabletToolType::Lens) => PenKind::Lens,
                Some(TabletToolType::Totem) => PenKind::Totem,
                _ => PenKind::Unknown,
            },
            serial: tool.serial(),
            wacom_id: tool.tool_id(),
            pressure: tool.has_pressure(),
            distance: tool.has_distance(),
            tilt: tool.has_tilt(),
            rotation: tool.has_rotation(),
            slider: tool.has_slider(),
            wheel: tool.has_wheel(),
        },
        action,
        at: (event.x_transformed(1), event.y_transformed(1)),
        by: (event.dx(), event.dy()),
        axes: PenAxes {
            pressure: event.pressure_has_changed().then(|| event.pressure()),
            distance: event.distance_has_changed().then(|| event.distance()),
            tilt: tilted.then(|| (event.tilt_x(), event.tilt_y())),
            rotation: event.rotation_has_changed().then(|| event.rotation()),
            slider: event.slider_has_changed().then(|| event.slider_position()),
            wheel: event
                .wheel_has_changed()
                .then(|| (event.wheel_delta(), event.wheel_delta_discrete() as i32)),
        },
    };
    Some((event.time_usec(), Input::Pen(pen)))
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
