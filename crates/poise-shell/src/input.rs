//! Keys and the pointer as the engine reads them (contract 1). `poise-input` re-exports the key
//! reading types; the matching against bindings stays there.

use poise_types::WindowId;
use serde::{Deserialize, Serialize};

/// Keyboard modifier bitflags.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Modifiers {
    pub super_key: bool,
    pub alt: bool,
    pub ctrl: bool,
    pub shift: bool,
    /// AltGr (`Mod5`).
    #[serde(default)]
    pub mod5: bool,
}

impl Modifiers {
    /// Add the modifier that a Sway config calls `name`; `false` if it is not a modifier.
    pub fn add_named(&mut self, name: &str) -> bool {
        match name.to_ascii_lowercase().as_str() {
            "mod4" | "super" | "logo" => self.super_key = true,
            "mod1" | "alt" => self.alt = true,
            "ctrl" | "control" => self.ctrl = true,
            "shift" => self.shift = true,
            "mod5" => self.mod5 = true,
            _ => return false,
        }
        true
    }

    /// Whether all of `these` are held. Others may be too.
    #[must_use]
    pub const fn has(self, these: Self) -> bool {
        (self.super_key || !these.super_key)
            && (self.alt || !these.alt)
            && (self.ctrl || !these.ctrl)
            && (self.shift || !these.shift)
            && (self.mod5 || !these.mod5)
    }

    pub const NONE: Self = Self {
        super_key: false,
        alt: false,
        ctrl: false,
        shift: false,
        mod5: false,
    };
    pub const SUPER: Self = Self {
        super_key: true,
        alt: false,
        ctrl: false,
        shift: false,
        mod5: false,
    };
    pub const SUPER_SHIFT: Self = Self {
        super_key: true,
        alt: false,
        ctrl: false,
        shift: true,
        mod5: false,
    };
    pub const CTRL_ALT: Self = Self {
        super_key: false,
        alt: true,
        ctrl: true,
        shift: false,
        mod5: false,
    };
}

/// One way to read a key press: a key name and the modifiers that count for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyReading {
    pub modifiers: Modifiers,
    pub key: String,
}

/// Every way to read one key press.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyReadings {
    /// Readings that can match a binding, in order of precedence.
    pub binding: Vec<KeyReading>,
    /// The reading for overlays, which take text and navigation keys.
    pub text: KeyReading,
}

impl KeyReadings {
    /// Whether one of the binding readings is `modifiers` + `key`.
    #[must_use]
    pub fn matches(&self, modifiers: Modifiers, key: &str) -> bool {
        self.binding
            .iter()
            .any(|r| r.modifiers == modifiers && r.key == key)
    }
}

/// Where key presses come from: [`KeyId::SEAT`] is the seat keyboard, other sources are numbers
/// the engine gives its virtual keyboards.
pub type KeySource = u32;

/// The shortcuts inhibitor (`zwp_keyboard_shortcuts_inhibit_v1`) of the surface with keyboard
/// focus, as far as the engine's policy lets it count.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Inhibitor {
    /// The surface has one, active or suspended by the user.
    pub present: bool,
    /// It is active: keys go to the client.
    pub active: bool,
}

/// One key on one keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyId {
    pub source: KeySource,
    /// The XKB keycode.
    pub code: u32,
}

impl KeyId {
    /// The source number of the seat keyboard.
    pub const SEAT: KeySource = 0;

    #[must_use]
    pub const fn seat(code: u32) -> Self {
        Self {
            source: Self::SEAT,
            code,
        }
    }
}

/// What is under the pointer in the scene as last drawn, as the shell may know it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitTarget {
    /// A window's content (or a popup of it).
    Window(WindowId),
    /// A layer-shell surface: a panel, a launcher, a notification.
    Layer,
    /// A node the shell tagged ([`poise_scene::HitTag::Shell`]).
    Shell(u64),
}

/// One axis event, in logical pixels and wheel steps.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Axis {
    pub horizontal: f64,
    pub vertical: f64,
    /// Wheel clicks (120 per detent, as `wl_pointer.axis_value120`).
    pub horizontal_v120: i32,
    pub vertical_v120: i32,
    pub source: AxisSource,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AxisSource {
    #[default]
    Wheel,
    Finger,
    Continuous,
    WheelTilt,
}

/// A hardware switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Switch {
    Lid,
    Tablet,
}

impl Switch {
    /// The trigger name sway's `bindswitch` uses: `lid:on`, `tablet:off`.
    #[must_use]
    pub const fn trigger(self, on: bool) -> &'static str {
        match (self, on) {
            (Self::Lid, true) => "lid:on",
            (Self::Lid, false) => "lid:off",
            (Self::Tablet, true) => "tablet:on",
            (Self::Tablet, false) => "tablet:off",
        }
    }
}
