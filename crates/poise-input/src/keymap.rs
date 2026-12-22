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

/// What a binding does, as far as matching needs to know: the shell's own action type implements it.
pub trait BindingAction {
    /// The VT this action switches to. Ctrl+Alt+F1..F12 find such a binding in every mode, and
    /// it fires also while a client inhibits shortcuts.
    fn switch_vt(&self) -> Option<i32> {
        None
    }
}

impl BindingAction for String {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Keybinding<A> {
    pub mode: String,
    pub modifiers: Modifiers,
    /// Lowercase XKB keysym name (e.g. `"return"`, `"h"`, `"1"`, `"tab"`, `"space"`, `"xf86audioraisevolume"`),
    /// or [`keycode_key`] for a binding to a physical key.
    pub key: String,
    pub on_release: bool,
    pub no_repeat: bool,
    pub locked: bool,
    /// Sway `bindsym --inhibited`: still fires while a client holds an active
    /// keyboard-shortcuts inhibitor (e.g. a VM viewer or a remote desktop).
    #[serde(default)]
    pub inhibited: bool,
    /// Sway `bindsym --to-code`: bind the physical key that has this keysym in the first layout.
    #[serde(default)]
    pub to_code: bool,
    pub raw_command: String,
    pub action: A,
}

impl<A> Keybinding<A> {
    #[must_use]
    pub fn simple(modifiers: Modifiers, key: impl Into<String>, action: A) -> Self {
        Self {
            mode: "default".to_string(),
            modifiers,
            key: key.into(),
            on_release: false,
            no_repeat: false,
            locked: false,
            inhibited: false,
            to_code: false,
            raw_command: String::new(),
            action,
        }
    }
}

/// The [`Keybinding::key`] of a physical key (XKB keycode), as bound by `bindcode`.
#[must_use]
pub fn keycode_key(keycode: u32) -> String {
    format!("code:{keycode}")
}

/// One way to read a key press: a key name and the modifiers that count for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyReading {
    pub modifiers: Modifiers,
    pub key: String,
}

/// Hardware switch binding (e.g. `bindswitch --locked lid:on ...`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SwitchBinding<C> {
    /// Switch name and state: `"lid:on"`, `"lid:off"`, `"tablet:on"`, `"tablet:off"`.
    pub trigger: String,
    pub locked: bool,
    pub commands: Vec<C>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Keymap<A, C> {
    pub bindings: Vec<Keybinding<A>>,
    pub switch_bindings: Vec<SwitchBinding<C>>,
}

impl<A: BindingAction, C> Keymap<A, C> {
    #[must_use]
    pub fn lookup(&self, modifiers: Modifiers, key: &str) -> Option<&A> {
        self.lookup_full("default", modifiers, key, true, false, false)
            .map(|b| &b.action)
    }

    #[must_use]
    pub fn lookup_full(
        &self,
        mode: &str,
        modifiers: Modifiers,
        key: &str,
        pressed: bool,
        is_repeat: bool,
        is_locked: bool,
    ) -> Option<&Keybinding<A>> {
        let normalized = key.to_ascii_lowercase();
        // Always check Ctrl+Alt+F1..F12 and XF86Switch_VT_1..12 VT switch regardless of binding mode.
        // The XKB keymap already needs Ctrl+Alt to produce the latter, and may consume them.
        if pressed {
            let function_key = normalized
                .strip_prefix('f')
                .filter(|_| modifiers == Modifiers::CTRL_ALT);
            let vt_num = function_key
                .or_else(|| normalized.strip_prefix("xf86switch_vt_"))
                .and_then(|n| n.parse::<i32>().ok())
                .filter(|vt| (1..=12).contains(vt));
            if let Some(vt) = vt_num
                && let Some(vt_bind) = self
                    .bindings
                    .iter()
                    .find(|b| b.action.switch_vt() == Some(vt))
            {
                return Some(vt_bind);
            }
        }

        self.bindings.iter().find(|b| {
            b.mode == mode
                && b.modifiers == modifiers
                && b.key == normalized
                && b.on_release == !pressed
                && (!is_repeat || !b.no_repeat)
                && (!is_locked || b.locked)
        })
    }

    /// The first reading of a key press that has a binding.
    #[must_use]
    pub fn bound_reading<'r>(
        &self,
        mode: &str,
        readings: &'r [KeyReading],
        pressed: bool,
        is_locked: bool,
    ) -> Option<(&'r KeyReading, &Keybinding<A>)> {
        readings.iter().find_map(|r| {
            self.lookup_full(mode, r.modifiers, &r.key, pressed, false, is_locked)
                .map(|b| (r, b))
        })
    }

    #[must_use]
    pub fn lookup_switch(&self, trigger: &str, is_locked: bool) -> Vec<&SwitchBinding<C>> {
        self.switch_bindings
            .iter()
            .filter(|b| b.trigger.eq_ignore_ascii_case(trigger) && (!is_locked || b.locked))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, PartialEq)]
    struct Vt(i32);

    impl BindingAction for Vt {
        fn switch_vt(&self) -> Option<i32> {
            Some(self.0)
        }
    }

    #[test]
    fn ctrl_alt_fn_finds_the_vt_binding_in_every_mode() {
        let km: Keymap<Vt, ()> = Keymap {
            bindings: vec![Keybinding {
                mode: "default".into(),
                ..Keybinding::simple(Modifiers::CTRL_ALT, "f3", Vt(3))
            }],
            switch_bindings: Vec::new(),
        };
        let found = km.lookup_full("resize", Modifiers::CTRL_ALT, "F3", true, false, true);
        assert_eq!(found.map(|b| &b.action), Some(&Vt(3)));
        assert!(
            km.lookup_full("resize", Modifiers::SUPER, "f3", true, false, false)
                .is_none()
        );
    }
}
