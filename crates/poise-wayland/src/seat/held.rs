//! Pure: names no Wayland type.
//!
//! Which keys are down for the app that has the keyboard, and on which keyboard.
//!
//! An app hears a key come up only if it knows that it is down, and it knows each key once, also when two
//! keyboards hold it. What the seat's own keyboard holds goes along to the next app. What a virtual one holds
//! stays behind: its numbers mean something else there.

use super::keyboard::KeyboardId;

#[derive(Debug, Default)]
pub(super) struct Held {
    /// In the order in which they went down.
    down: Vec<(KeyboardId, u32)>,
}

impl Held {
    /// `key` went down. Returns whether the app is to hear it. `false`: another keyboard holds it already.
    pub(super) fn press(&mut self, keyboard: KeyboardId, key: u32) -> bool {
        if self.down.contains(&(keyboard, key)) {
            // Who types says so again, as an input method does for a key that repeats.
            return true;
        }
        let known = self.is_down(key);
        self.down.push((keyboard, key));
        !known
    }

    /// `key` came up. Returns whether the app is to hear it.
    pub(super) fn release(&mut self, keyboard: KeyboardId, key: u32) -> bool {
        let Some(at) = self.down.iter().position(|d| *d == (keyboard, key)) else {
            return false;
        };
        self.down.remove(at);
        !self.is_down(key)
    }

    /// `keyboard` is gone. Returns the keys that come up with it.
    pub(super) fn drop_keyboard(&mut self, keyboard: KeyboardId) -> Vec<u32> {
        let its = self.down.iter().filter(|(of, _)| *of == keyboard);
        let its: Vec<u32> = its.map(|(_, key)| *key).collect();
        let come_up = its.into_iter().filter(|key| self.release(keyboard, *key));
        come_up.collect()
    }

    /// Another app gets the keyboard, or nobody.
    pub(super) fn go_on(&mut self) {
        self.down.retain(|(of, _)| *of == KeyboardId::SEAT);
    }

    /// Each key that is down, once.
    pub(super) fn keys(&self) -> Vec<u32> {
        let mut keys = Vec::new();
        for (_, key) in &self.down {
            if !keys.contains(key) {
                keys.push(*key);
            }
        }
        keys
    }

    fn is_down(&self, key: u32) -> bool {
        self.down.iter().any(|(_, k)| *k == key)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use proptest::prelude::*;

    use super::*;

    const SEAT: KeyboardId = KeyboardId::SEAT;
    const OTHER: KeyboardId = KeyboardId(1);

    #[test]
    fn a_key_that_two_keyboards_hold_is_one_key() {
        let mut held = Held::default();
        assert!(held.press(SEAT, 30));
        assert!(!held.press(OTHER, 30));
        assert_eq!(held.keys(), [30]);
        assert!(!held.release(SEAT, 30));
        assert!(held.release(OTHER, 30));
    }

    #[test]
    fn nobody_hears_a_release_without_a_press() {
        let mut held = Held::default();
        assert!(!held.release(SEAT, 30));
        held.press(OTHER, 30);
        held.go_on();
        assert!(!held.release(OTHER, 30));
    }

    #[test]
    fn a_keyboard_that_goes_lets_go() {
        let mut held = Held::default();
        held.press(OTHER, 30);
        held.press(OTHER, 31);
        held.press(SEAT, 31);
        assert_eq!(held.drop_keyboard(OTHER), [30]);
        assert_eq!(held.keys(), [31]);
    }

    #[derive(Debug, Clone)]
    enum Act {
        Press(KeyboardId, u32),
        Release(KeyboardId, u32),
        Gone(KeyboardId),
        Focus,
    }

    fn act() -> impl Strategy<Value = Act> {
        let (keyboard, key) = (|| (0..3u32).prop_map(KeyboardId), || 0..4u32);
        prop_oneof![
            4 => (keyboard(), key()).prop_map(|(on, key)| Act::Press(on, key)),
            4 => (keyboard(), key()).prop_map(|(on, key)| Act::Release(on, key)),
            1 => (1..3u32).prop_map(|on| Act::Gone(KeyboardId(on))),
            1 => Just(Act::Focus),
        ]
    }

    proptest! {
        /// An app counts what it heard: that is what is down, it hears no release of what is not, and with
        /// every keyboard let go nothing stays.
        #[test]
        fn what_an_app_heard_is_what_is_down(acts in prop::collection::vec(act(), 0..60)) {
            let mut held = Held::default();
            let mut app = BTreeSet::new();
            for act in acts {
                match act {
                    Act::Press(on, key) => {
                        if held.press(on, key) {
                            app.insert(key);
                        }
                    }
                    Act::Release(on, key) => {
                        if held.release(on, key) {
                            prop_assert!(app.remove(&key));
                        }
                    }
                    Act::Gone(on) => {
                        for key in held.drop_keyboard(on) {
                            prop_assert!(app.remove(&key));
                        }
                    }
                    Act::Focus => {
                        held.go_on();
                        app = held.keys().into_iter().collect();
                    }
                }
                let down: BTreeSet<u32> = held.keys().into_iter().collect();
                prop_assert_eq!(&app, &down);
            }
            for on in 0..3 {
                for key in held.drop_keyboard(KeyboardId(on)) {
                    prop_assert!(app.remove(&key));
                }
            }
            prop_assert!(app.is_empty());
        }
    }
}
