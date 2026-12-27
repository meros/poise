//! The emergency exit, Ctrl+Alt+Shift+Escape, which works whatever else is stuck.

// evdev key codes (linux/input-event-codes.h).
const KEY_ESC: u32 = 1;
const KEY_LEFTCTRL: u32 = 29;
const KEY_LEFTSHIFT: u32 = 42;
const KEY_RIGHTSHIFT: u32 = 54;
const KEY_LEFTALT: u32 = 56;
const KEY_RIGHTCTRL: u32 = 97;
const KEY_RIGHTALT: u32 = 100;

/// Tracks raw modifier state to detect the hard-wired emergency exit chord
/// **Ctrl+Alt+Shift+Escape**, independent of the keymap, config, client grabs or a wedged
/// window manager.
#[derive(Debug, Clone, Copy, Default)]
pub struct EmergencyChord {
    ctrl: u8,
    alt: u8,
    shift: u8,
}

impl EmergencyChord {
    /// Feed one evdev key event. Returns `true` when Escape is pressed with Ctrl+Alt+Shift held.
    pub fn feed(&mut self, evdev_code: u32, pressed: bool) -> bool {
        let slot = match evdev_code {
            KEY_LEFTCTRL | KEY_RIGHTCTRL => Some(&mut self.ctrl),
            KEY_LEFTALT | KEY_RIGHTALT => Some(&mut self.alt),
            KEY_LEFTSHIFT | KEY_RIGHTSHIFT => Some(&mut self.shift),
            _ => None,
        };
        if let Some(count) = slot {
            *count = if pressed {
                count.saturating_add(1).min(2)
            } else {
                count.saturating_sub(1)
            };
            return false;
        }
        pressed && evdev_code == KEY_ESC && self.ctrl > 0 && self.alt > 0 && self.shift > 0
    }

    /// Forget held modifiers (keys released while the session was paused never arrive).
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emergency_chord_requires_all_modifiers() {
        let mut c = EmergencyChord::default();
        assert!(!c.feed(KEY_ESC, true));
        c.feed(KEY_LEFTCTRL, true);
        c.feed(KEY_LEFTALT, true);
        assert!(!c.feed(KEY_ESC, true));
        c.feed(KEY_RIGHTSHIFT, true);
        assert!(c.feed(KEY_ESC, true));
        assert!(!c.feed(KEY_ESC, false));
        c.feed(KEY_RIGHTSHIFT, false);
        assert!(!c.feed(KEY_ESC, true));
    }

    #[test]
    fn emergency_chord_reset_forgets_modifiers() {
        let mut c = EmergencyChord::default();
        for k in [KEY_RIGHTCTRL, KEY_RIGHTALT, KEY_LEFTSHIFT] {
            c.feed(k, true);
        }
        c.reset();
        assert!(!c.feed(KEY_ESC, true));
    }
}
