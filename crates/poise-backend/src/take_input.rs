//! What a device did, to the part of the engine that it is for. Where the event comes from makes no
//! difference here: libinput, the nested window or a test.

use poise_math::Point;
use poise_types::input::{DeviceId, DeviceType, Input, InputEvent};
use smithay::backend::input::KeyState;

use crate::state::PoiseState;

impl PoiseState {
    /// Where input comes in. The keys of a real keyboard go through [`Self::physical_key`], which
    /// also answers what the session has to do.
    pub fn take_input(&mut self, event: &InputEvent) {
        let (device, time) = (event.device, event.time_ms());
        match &event.input {
            Input::Added(new) => {
                self.input_device_added(device, new);
                self.world_device_added(new);
                self.screen_device_added(device, new);
            }
            Input::Removed => {
                if let Some(old) = self.input_device_removed(device) {
                    self.world_device_removed(&old);
                }
                self.screen_device_removed(device);
            }
            Input::Key { code, pressed } => {
                if *pressed {
                    self.typed_on(device);
                }
                self.forward_key((code + 8).into(), key_state(*pressed), time);
            }
            Input::Motion { by, unaccelerated } => {
                let us = event.time.as_micros() as u64;
                self.forward_relative_pointer_motion(
                    by.0,
                    by.1,
                    unaccelerated.0,
                    unaccelerated.1,
                    us,
                );
            }
            Input::MotionAbsolute { at } => {
                let all = self
                    .total_output_bounds()
                    .unwrap_or_else(|| self.output_rect());
                let along = |from: f32, len: f32, part: f64| {
                    from + (f64::from(len.round().max(1.0)) * part) as f32
                };
                let at = Point::new(along(all.x, all.w, at.0), along(all.y, all.h, at.1));
                self.forward_pointer_motion(at, time);
            }
            Input::Button { code, pressed } => self.physical_button(*code, *pressed, time),
            Input::Scroll(scroll) => self.scroll_by(device, *scroll, time),
            Input::Gesture(kind, phase) => self.gesture_phase(*kind, *phase, time),
            Input::Touch(touch) => {
                if let Some(screen) = self.screen_device_of(device, DeviceType::Touch) {
                    self.touch(screen, *touch, time);
                }
            }
            Input::Pen(pen) => {
                if let Some(screen) = self.screen_device_of(device, DeviceType::TabletTool) {
                    self.pen(screen, pen, time);
                }
            }
            Input::Switch { switch, on } => self.handle_switch(*switch, *on),
        }
    }

    /// The mouse or keyboard that stands for the host's.
    pub(crate) fn virtual_input_device(&self, ty: DeviceType) -> Option<DeviceId> {
        self.input_devices.stand_in(ty)
    }
}

/// As Smithay's keyboard takes it.
pub(crate) const fn key_state(pressed: bool) -> KeyState {
    if pressed {
        KeyState::Pressed
    } else {
        KeyState::Released
    }
}
