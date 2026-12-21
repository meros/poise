//! Keyboard-shortcuts-inhibit routing (`zwp_keyboard_shortcuts_inhibit_manager_v1`).
//!
//! While the focused client (a VM viewer, remote desktop, or game) holds an *active* inhibitor,
//! compositor keybindings are passed through to it instead of being executed — except:
//! - bindings declared with Sway's `bindsym --inhibited`,
//! - VT switching (`Ctrl+Alt+F1..F12`), and
//! - the compositor escape combo (default `Super+Escape`), which is never inhibited and toggles
//!   the focused surface's inhibitor so the user can always get their shortcuts back.
//!
//! Sway's `seat <name> shortcuts_inhibitor enable|disable` decides whether inhibitors are ever
//! honored ([`ShortcutsInhibitorPolicy`]).

use serde::{Deserialize, Serialize};

use crate::keymap::{BindingAction, Keymap, Modifiers};

/// Sway `seat * shortcuts_inhibitor <enable|disable>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShortcutsInhibitorPolicy {
    /// Honor inhibitor requests from focused clients (Sway default).
    #[default]
    Enable,
    /// Ignore every inhibitor request; compositor shortcuts always work.
    Disable,
}

impl ShortcutsInhibitorPolicy {
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "enable" | "enabled" | "yes" | "true" => Some(Self::Enable),
            "disable" | "disabled" | "no" | "false" => Some(Self::Disable),
            _ => None,
        }
    }
}

/// A modifier + keysym combo (keysym names lowercased like [`crate::Keybinding::key`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyCombo {
    pub modifiers: Modifiers,
    pub key: String,
}

impl KeyCombo {
    /// Parse a Sway-style combo such as `Mod4+Escape` or `Ctrl+Alt+Shift+k`.
    #[must_use]
    pub fn parse(combo: &str) -> Option<Self> {
        let mut modifiers = Modifiers::NONE;
        let mut key = None;
        for part in combo.split('+').filter(|p| !p.is_empty()) {
            if modifiers.add_named(part) {
                continue;
            }
            if key.is_some() {
                return None;
            }
            key = Some(part.to_ascii_lowercase());
        }
        Some(Self {
            modifiers,
            key: key?,
        })
    }

    #[must_use]
    pub fn matches(&self, modifiers: Modifiers, key: &str) -> bool {
        self.modifiers == modifiers && self.key.eq_ignore_ascii_case(key)
    }

    /// The compositor escape combo used when the config does not override it.
    #[must_use]
    pub fn default_inhibit_escape() -> Self {
        Self {
            modifiers: Modifiers::SUPER,
            key: "escape".to_string(),
        }
    }
}

/// Shortcuts-inhibitor state of the keyboard-focused surface.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InhibitorState {
    /// The focused surface created an inhibitor (active or suspended by the user).
    pub present: bool,
    /// The inhibitor is currently active.
    pub active: bool,
}

/// Where a key event goes with respect to the shortcuts inhibitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InhibitRoute {
    /// No inhibitor in effect for this key: run normal compositor binding processing.
    Normal,
    /// Inhibited: send the key to the focused client untouched.
    ForwardToClient,
    /// Escape combo pressed: toggle the focused surface's inhibitor, swallow the key.
    ToggleInhibitor,
    /// Escape combo released: swallow the key (its press never reached the client).
    Swallow,
}

/// Decide how a key event is routed given the focused surface's inhibitor state.
#[must_use]
pub fn route_key_for_inhibitor<A: BindingAction, C>(
    keymap: &Keymap<A, C>,
    mode: &str,
    escape: &KeyCombo,
    inhibitor: InhibitorState,
    modifiers: Modifiers,
    key: &str,
    pressed: bool,
) -> InhibitRoute {
    if inhibitor.present && escape.matches(modifiers, key) {
        return if pressed {
            InhibitRoute::ToggleInhibitor
        } else {
            InhibitRoute::Swallow
        };
    }
    if !inhibitor.active {
        return InhibitRoute::Normal;
    }
    match keymap.lookup_full(mode, modifiers, key, pressed, false, false) {
        Some(b) if b.inhibited || b.action.switch_vt().is_some() => InhibitRoute::Normal,
        _ => InhibitRoute::ForwardToClient,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::Keybinding;

    /// A binding's action as the shell's would be: a command, or a VT switch.
    #[derive(Debug, Clone, PartialEq)]
    enum Act {
        Run(&'static str),
        Vt(i32),
    }

    impl BindingAction for Act {
        fn switch_vt(&self) -> Option<i32> {
            match self {
                Self::Vt(vt) => Some(*vt),
                Self::Run(_) => None,
            }
        }
    }

    fn keymap() -> Keymap<Act, ()> {
        let mut lock = Keybinding::simple(Modifiers::SUPER, "l", Act::Run("swaylock"));
        lock.inhibited = true;
        let mut vt = Keybinding::simple(Modifiers::CTRL_ALT, "f2", Act::Vt(2));
        vt.locked = true;
        Keymap {
            bindings: vec![
                lock,
                Keybinding::simple(Modifiers::SUPER, "q", Act::Run("kill")),
                Keybinding::simple(Modifiers::SUPER, "return", Act::Run("foot")),
                vt,
            ],
            switch_bindings: Vec::new(),
        }
    }

    const ACTIVE: InhibitorState = InhibitorState {
        present: true,
        active: true,
    };
    const SUSPENDED: InhibitorState = InhibitorState {
        present: true,
        active: false,
    };

    #[test]
    fn parses_combos_and_policy() {
        assert_eq!(
            KeyCombo::parse("Mod4+Escape"),
            Some(KeyCombo::default_inhibit_escape())
        );
        assert_eq!(KeyCombo::parse("Mod4+Shift"), None);
        assert_eq!(KeyCombo::parse("a+b"), None);
        assert_eq!(
            ShortcutsInhibitorPolicy::parse("disable"),
            Some(ShortcutsInhibitorPolicy::Disable)
        );
        assert_eq!(ShortcutsInhibitorPolicy::parse("toggle"), None);
    }

    #[test]
    fn without_inhibitor_everything_is_normal() {
        let km = keymap();
        let esc = KeyCombo::default_inhibit_escape();
        let none = InhibitorState::default();
        assert_eq!(
            route_key_for_inhibitor(&km, "default", &esc, none, Modifiers::SUPER, "return", true),
            InhibitRoute::Normal
        );
        // The escape combo is an ordinary key when no inhibitor exists.
        assert_eq!(
            route_key_for_inhibitor(&km, "default", &esc, none, Modifiers::SUPER, "escape", true),
            InhibitRoute::Normal
        );
    }

    #[test]
    fn active_inhibitor_passes_bindings_to_client() {
        let km = keymap();
        let esc = KeyCombo::default_inhibit_escape();
        assert_eq!(km.lookup(Modifiers::SUPER, "q"), Some(&Act::Run("kill")));
        for (mods, key) in [
            (Modifiers::SUPER, "q"),
            (Modifiers::SUPER, "return"),
            (Modifiers::NONE, "a"),
        ] {
            assert_eq!(
                route_key_for_inhibitor(&km, "default", &esc, ACTIVE, mods, key, true),
                InhibitRoute::ForwardToClient,
                "{mods:?}+{key}"
            );
        }
    }

    #[test]
    fn inhibited_flag_vt_switch_and_escape_are_never_inhibited() {
        let km = keymap();
        let esc = KeyCombo::default_inhibit_escape();
        assert_eq!(
            route_key_for_inhibitor(&km, "default", &esc, ACTIVE, Modifiers::SUPER, "l", true),
            InhibitRoute::Normal
        );
        assert_eq!(
            route_key_for_inhibitor(
                &km,
                "default",
                &esc,
                ACTIVE,
                Modifiers::CTRL_ALT,
                "f2",
                true
            ),
            InhibitRoute::Normal
        );
        assert_eq!(
            route_key_for_inhibitor(
                &km,
                "default",
                &esc,
                ACTIVE,
                Modifiers::SUPER,
                "escape",
                true
            ),
            InhibitRoute::ToggleInhibitor
        );
        assert_eq!(
            route_key_for_inhibitor(
                &km,
                "default",
                &esc,
                ACTIVE,
                Modifiers::SUPER,
                "escape",
                false
            ),
            InhibitRoute::Swallow
        );
    }

    #[test]
    fn suspended_inhibitor_restores_shortcuts_until_toggled_back() {
        let km = keymap();
        let esc = KeyCombo::default_inhibit_escape();
        assert_eq!(
            route_key_for_inhibitor(&km, "default", &esc, SUSPENDED, Modifiers::SUPER, "q", true),
            InhibitRoute::Normal
        );
        assert_eq!(
            route_key_for_inhibitor(
                &km,
                "default",
                &esc,
                SUSPENDED,
                Modifiers::SUPER,
                "escape",
                true
            ),
            InhibitRoute::ToggleInhibitor
        );
    }

    #[test]
    fn custom_escape_combo() {
        let km = keymap();
        let esc = KeyCombo::parse("Ctrl+Alt+Shift+Pause").unwrap();
        let mods = Modifiers {
            ctrl: true,
            alt: true,
            shift: true,
            super_key: false,
            mod5: false,
        };
        assert_eq!(
            route_key_for_inhibitor(&km, "default", &esc, ACTIVE, mods, "pause", true),
            InhibitRoute::ToggleInhibitor
        );
        assert_eq!(
            route_key_for_inhibitor(
                &km,
                "default",
                &esc,
                ACTIVE,
                Modifiers::SUPER,
                "escape",
                true
            ),
            InhibitRoute::ForwardToClient
        );
    }
}
