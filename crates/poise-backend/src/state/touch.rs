//! Fingers on a touchscreen (`wl_touch`).
//!
//! Each finger belongs to the surface it went down on until it comes up. A finger on something
//! that knows no touch (an app without `wl_touch`, the shell's own parts) is the left button of the
//! pointer, one finger at a time, as in sway.
//!
//! Poise sends the events itself. Smithay's `TouchHandle` drops a cancel for fingers whose last
//! event was already followed by a frame, which is nearly always, so they would stay down for the app.

use poise_input::Modifiers;
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::protocol::wl_touch::{self, WlTouch};
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, New, Resource,
};
use smithay::utils::SERIAL_COUNTER;

use super::PoiseState;
use super::screen_input::{BTN_LEFT, Hold, Place, ScreenInputKind, is_client};

pub(super) struct Finger {
    device: u32,
    slot: i32,
    to: Target,
}

enum Target {
    Client {
        client: ClientId,
        id: i32,
        hold: Hold,
    },
    /// It moves the pointer and holds the left button.
    Pointer,
}

impl Finger {
    pub(super) fn on_client(&self) -> bool {
        matches!(self.to, Target::Client { .. })
    }
}

/// The data of Poise's own `wl_touch` objects.
pub struct TouchData;

impl PoiseState {
    pub(crate) fn create_touch(&mut self, id: New<WlTouch>, init: &mut DataInit<'_, Self>) {
        let touch = init.init(id, TouchData);
        self.screen_input.touches.push((touch, false));
    }

    fn takes_touch(&self, client: &ClientId) -> bool {
        let mut touches = self.screen_input.touches.iter();
        touches.any(|(t, _)| is_client(t, client))
    }

    /// Call `send` with each `wl_touch` of `client`; `frame`: a frame has to follow.
    fn send_touch(&mut self, client: &ClientId, frame: bool, send: impl Fn(&WlTouch)) {
        for (touch, due) in &mut self.screen_input.touches {
            if is_client(touch, client) {
                send(touch);
                *due = frame;
            }
        }
    }

    /// Pointer events that come from a finger: the cursor stays hidden.
    fn drive_pointer(&mut self, drive: impl FnOnce(&mut Self)) {
        self.screen_input.finger_drives = true;
        drive(self);
        self.screen_input.finger_drives = false;
    }

    fn take_finger(&mut self, device: u32, slot: i32) -> Option<Finger> {
        let fingers = &mut self.screen_input.fingers;
        let i = fingers
            .iter()
            .position(|f| (f.device, f.slot) == (device, slot))?;
        Some(fingers.remove(i))
    }

    /// A finger went down at `(x, y)` on the device, each from 0 to 1.
    pub fn touch_down(&mut self, device: u32, slot: i32, x: f64, y: f64, time: u32) {
        if self.input_held {
            return;
        }
        // One whose end never came.
        self.touch_cancel(device, slot, time);
        let at = match self.place_of(device, x, y) {
            Place::At(at) => at,
            Place::Dark => {
                // It wakes the screen. Nobody sees what is there, so nothing gets the finger,
                // also not once the screen is lit.
                self.idle_notifier_state.notify_activity(&self.seat);
                return;
            }
            Place::Nowhere => return,
        };
        self.idle_notifier_state.notify_activity(&self.seat);
        self.hide_pointer();
        if self.shell_pointer_capture {
            return;
        }
        let under = self.surface_under(at).and_then(|(surface, hold)| {
            let client = surface.client()?.id();
            self.takes_touch(&client).then_some((surface, client, hold))
        });
        let Some((surface, client, hold)) = under else {
            // One finger at a time is the button, and not while the mouse has one down.
            if self.buttons_down.is_empty() {
                self.drive_pointer(|me| {
                    me.forward_pointer_motion(at, time);
                    me.forward_pointer_button(BTN_LEFT, true, time);
                });
                self.screen_input.fingers.push(Finger {
                    device,
                    slot,
                    to: Target::Pointer,
                });
            }
            return;
        };
        if !self.is_session_locked()
            && self.buttons_down.is_empty()
            && self.press_at(at, Modifiers::NONE, time)
        {
            self.screen_input.fingers.push(Finger {
                device,
                slot,
                to: Target::Pointer,
            });
            return;
        }
        if surface.is_alive() {
            self.finger_on_client(device, slot, &surface, client, hold, time);
        }
    }

    fn finger_on_client(
        &mut self,
        device: u32,
        slot: i32,
        surface: &WlSurface,
        client: ClientId,
        hold: Hold,
        time: u32,
    ) {
        // Two touchscreens may both have a slot 0.
        let id = (0..)
            .find(|id| {
                !self
                    .screen_input
                    .fingers
                    .iter()
                    .any(|f| matches!(f.to, Target::Client { id: used, .. } if used == *id))
            })
            .unwrap_or_default();
        let local = hold.start();
        // After the press: it may have given the client the keyboard, which it needs to copy
        // with this serial.
        let serial = SERIAL_COUNTER.next_serial();
        self.user_acted_on(Some(surface), serial);
        let serial = serial.into();
        self.send_touch(&client, true, |t| {
            t.down(serial, time, surface, id, local.x.into(), local.y.into());
        });
        self.screen_input.fingers.push(Finger {
            device,
            slot,
            to: Target::Client { client, id, hold },
        });
    }

    pub fn touch_motion(&mut self, device: u32, slot: i32, x: f64, y: f64, time: u32) {
        let finger = self
            .screen_input
            .fingers
            .iter()
            .position(|f| (f.device, f.slot) == (device, slot));
        let Some(finger) = finger else { return };
        let Place::At(at) = self.place_of(device, x, y) else {
            return;
        };
        self.idle_notifier_state.notify_activity(&self.seat);
        match &self.screen_input.fingers[finger].to {
            Target::Pointer => {
                self.drive_pointer(|me| me.forward_pointer_motion(at, time));
            }
            Target::Client { client, id, hold } => {
                let (client, id, local) = (client.clone(), *id, hold.local(at));
                self.send_touch(&client, true, |t| {
                    t.motion(time, id, local.x.into(), local.y.into());
                });
            }
        }
    }

    pub fn touch_up(&mut self, device: u32, slot: i32, time: u32) {
        let Some(finger) = self.take_finger(device, slot) else {
            return;
        };
        self.idle_notifier_state.notify_activity(&self.seat);
        match finger.to {
            Target::Pointer => self.release_finger_button(time),
            Target::Client { client, id, .. } => {
                let serial = SERIAL_COUNTER.next_serial().into();
                self.send_touch(&client, true, |t| t.up(serial, time, id));
            }
        }
    }

    fn release_finger_button(&mut self, time: u32) {
        self.drive_pointer(|me| me.forward_pointer_button(BTN_LEFT, false, time));
    }

    /// The device says that a finger was none: a palm.
    pub fn touch_cancel(&mut self, device: u32, slot: i32, time: u32) {
        let Some(finger) = self.take_finger(device, slot) else {
            return;
        };
        self.cancel(finger, time);
    }

    fn cancel(&mut self, finger: Finger, time: u32) {
        match finger.to {
            Target::Pointer => self.release_finger_button(time),
            Target::Client { client, .. } => {
                // It ends every finger the client has.
                self.screen_input
                    .fingers
                    .retain(|f| !matches!(&f.to, Target::Client { client: c, .. } if *c == client));
                self.send_touch(&client, false, WlTouch::cancel);
            }
        }
    }

    /// Cancel the fingers on `device`, or all.
    pub(super) fn cancel_fingers(&mut self, device: Option<u32>, time: u32) {
        while let Some(i) = self
            .screen_input
            .fingers
            .iter()
            .position(|f| device.is_none_or(|d| d == f.device))
        {
            let finger = self.screen_input.fingers.remove(i);
            self.cancel(finger, time);
        }
    }

    /// The events since the last frame belong together.
    pub fn touch_frame(&mut self) {
        for (touch, due) in &mut self.screen_input.touches {
            if std::mem::take(due) {
                touch.frame();
            }
        }
    }

    pub(super) fn test_touch(&mut self, words: &[&str], time: u32) -> Option<()> {
        let [device, what, rest @ ..] = words else {
            return None;
        };
        let device = self.screen_device_named(ScreenInputKind::Touch, device)?;
        if *what == "frame" {
            self.touch_frame();
            return Some(());
        }
        let slot: i32 = rest.first()?.parse().ok()?;
        let place = |i: usize| rest.get(i)?.parse::<f64>().ok();
        match *what {
            "down" => self.touch_down(device, slot, place(1)?, place(2)?, time),
            "motion" => self.touch_motion(device, slot, place(1)?, place(2)?, time),
            "up" => self.touch_up(device, slot, time),
            "cancel" => self.touch_cancel(device, slot, time),
            _ => return None,
        }
        Some(())
    }
}

impl Dispatch<WlTouch, TouchData> for PoiseState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &WlTouch,
        _: wl_touch::Request,
        _: &TouchData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        // Only `release`, a destructor.
    }

    fn destroyed(state: &mut Self, _: ClientId, touch: &WlTouch, _: &TouchData) {
        state.screen_input.touches.retain(|(t, _)| t != touch);
    }
}
