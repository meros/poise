//! Input that the shell asks the engine to deliver to one window, without moving the seat's
//! pointer, focus or keyboard (the AI tools' `ai.click_window`, `ai.send_key` and the like).
//!
//! The engine refuses it while the session is locked, whoever asks.

use std::fmt;

/// What to deliver. Positions are window-local, in logical pixels.
#[derive(Debug, Clone, PartialEq)]
pub enum Injection {
    /// Enter the window at `(x, y)` when it does not have the pointer, move there, do `action`,
    /// and leave again.
    Pointer {
        x: f64,
        y: f64,
        action: PointerInjection,
    },
    /// Enter the window when it does not have the keyboard, send the keys, and leave again (or
    /// put back the modifiers when it had the keyboard).
    Keys(Vec<KeyInjection>),
}

/// One pointer action. Buttons are Linux evdev codes (`BTN_LEFT` is `0x110`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PointerInjection {
    /// Only the motion.
    Move,
    Press(u32),
    Release(u32),
    Click(u32),
    DoubleClick(u32),
    /// Wheel scroll, in the units of `wl_pointer.axis`.
    Scroll {
        dx: f64,
        dy: f64,
    },
}

/// One key. `evdev_code` is a Linux evdev code; `depressed_mods` the xkb modifier mask to hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyInjection {
    pub evdev_code: u32,
    pub depressed_mods: u32,
    pub motion: KeyMotion,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyMotion {
    Press,
    Release,
    /// Press, then release.
    Tap,
}

/// What the engine delivered: events in all, and to how many pointer or keyboard objects of the
/// window's client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Delivered {
    pub events: usize,
    pub resources: usize,
}

/// Why the engine delivered nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InjectRefused {
    /// The session is locked. The text says what was refused.
    Locked(String),
    /// The window has no surface, or its client is gone. The text says which.
    NoTarget(String),
}

impl fmt::Display for InjectRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Locked(why) | Self::NoTarget(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for InjectRefused {}
