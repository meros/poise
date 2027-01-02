//! Keyboard lights (Caps Lock, Num Lock, Scroll Lock) and `xkb_numlock`.
//!
//! Poise has one xkb state for the seat, shared by every physical keyboard. When its locked
//! modifiers change, smithay calls `SeatHandler::led_state_changed`; the new state is kept here
//! with a generation counter, and the DRM backend tells `poise-devices` when the
//! generation moves on, which sets them on every keyboard, also on one that is plugged in later, as sway does.
//! Headless and nested backends have no lights: for them this is only state, shown in
//! `poisectl debug dump`.
//!
//! `xkb_numlock enabled` turns Num Lock on when the seat keyboard is made and whenever its keymap
//! is built again (a reload that changes the layout resets the xkb state). sway does it for each
//! new keyboard because each has its own state; here a keyboard plugged in later shares the seat's
//! state, so it gets the current lights instead, and a Num Lock the user turned off stays off.

use poise_devices::Lights;
use serde_json::{Value, json};
use smithay::input::keyboard::{KeyboardHandle, LedState};
use tracing::debug;

use crate::state::PoiseState;

/// The seat's keyboard lights.
#[derive(Debug, Default)]
pub struct KeyboardLeds {
    state: LedState,
    /// Moves on with every change, so backends know when to set the lights again.
    generation: u64,
}

impl KeyboardLeds {
    /// The lights of a new seat keyboard, with the locks turned on first that are set.
    pub(crate) fn new(
        keyboard: Option<&KeyboardHandle<PoiseState>>,
        numlock: bool,
        capslock: bool,
    ) -> Self {
        let Some(keyboard) = keyboard else {
            return Self::default();
        };
        let mut mods = keyboard.modifier_state();
        mods.num_lock |= numlock;
        mods.caps_lock |= capslock;
        keyboard.set_modifier_state(mods);
        Self {
            state: keyboard.led_state(),
            // Not 0, so a backend that starts at 0 sets the lights once at start.
            generation: 1,
        }
    }

    #[must_use]
    pub fn state(&self) -> LedState {
        self.state
    }

    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    fn set(&mut self, state: LedState) {
        if state != self.state {
            debug!(?state, "keyboard lights changed");
            self.state = state;
            self.generation += 1;
        }
    }
}

/// A light the keymap does not have stays off.
#[must_use]
pub fn lights(state: LedState) -> Lights {
    Lights {
        num_lock: state.num == Some(true),
        caps_lock: state.caps == Some(true),
        scroll_lock: state.scroll == Some(true),
    }
}

impl PoiseState {
    /// Hook for `SeatHandler::led_state_changed`.
    pub(crate) fn on_led_state_changed(&mut self, state: LedState) {
        self.keyboard_leds.set(state);
    }

    pub(crate) fn note_keyboard_leds(&mut self, state: LedState) {
        self.keyboard_leds.set(state);
    }

    /// Hook for new settings, after the keymap was applied: turn on the locks that the settings
    /// want if the keymap was built again or the setting is new. `had` is what was wanted before.
    pub(crate) fn reapply_xkb_locks(&mut self, keymap_rebuilt: bool, had: (bool, bool)) {
        let (num, caps) = self.wanted_locks();
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let mut mods = keyboard.modifier_state();
        mods.num_lock |= num && (keymap_rebuilt || !had.0);
        mods.caps_lock |= caps && !had.1;
        self.set_keyboard_locks(&keyboard, mods);
    }

    /// Num Lock and Caps Lock, as `xkb_numlock` and `xkb_capslock` say.
    pub(crate) fn wanted_locks(&self) -> (bool, bool) {
        let set = self
            .input_protocols
            .applied_input
            .for_device("", "keyboard");
        (
            set.xkb_numlock.unwrap_or_default(),
            set.xkb_capslock.unwrap_or_default(),
        )
    }

    /// Turn on the locks that the last Poise under `poise-host` had. `num` is `None` when it was
    /// as the config says.
    pub(crate) fn restore_keyboard_locks(&mut self, caps: bool, num: Option<bool>) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let mut mods = keyboard.modifier_state();
        mods.caps_lock = caps;
        mods.num_lock = num.unwrap_or(mods.num_lock);
        if keyboard.set_modifier_state(mods) != 0 {
            self.keyboard_leds.set(keyboard.led_state());
            self.tell_modifiers();
        }
    }

    /// The lights for `poisectl debug dump`.
    pub(crate) fn keyboard_leds_json(&self) -> Value {
        let s = self.keyboard_leds.state;
        json!({
            "num_lock": s.num,
            "caps_lock": s.caps,
            "scroll_lock": s.scroll,
            "generation": self.keyboard_leds.generation,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_light_that_the_keymap_does_not_have_stays_off() {
        assert_eq!(lights(LedState::default()), Lights::default());
        let caps = LedState {
            num: Some(false),
            caps: Some(true),
            scroll: None,
        };
        let only = Lights {
            caps_lock: true,
            ..Lights::default()
        };
        assert_eq!(lights(caps), only);
    }

    #[test]
    fn generation_moves_only_on_a_change() {
        let mut leds = KeyboardLeds::default();
        leds.set(LedState::default());
        assert_eq!(leds.generation(), 0);
        let caps = LedState {
            caps: Some(true),
            ..LedState::default()
        };
        leds.set(caps);
        leds.set(caps);
        assert_eq!(leds.generation(), 1);
        assert_eq!(leds.state(), caps);
    }
}
