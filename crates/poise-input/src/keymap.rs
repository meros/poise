use poise_wm::{Direction, LayoutMode, LayoutToggle, SplitOrientation, WindowId, WmCommand};
use serde::{Deserialize, Serialize};

use crate::mode::AgentPeekStyle;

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

/// High-level action triggered by a keybinding or switch binding.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum InputAction {
    Wm(WmCommand),
    /// Execute a sequence of WM commands (e.g. `mode default; exec swaypplet-jump cancel`).
    WmSequence {
        commands: Vec<WmCommand>,
        raw_command: String,
    },
    /// Atomically commit a labeled multi-command transaction (recording one undo checkpoint).
    CommitTransaction {
        label: String,
        commands: Vec<WmCommand>,
    },
    /// Atomically restore a historical timeline keyframe by sequence number (recording one undo checkpoint).
    RestoreTimelineKeyframe {
        seq: u64,
        label: String,
    },
    Spawn(String),
    ToggleOverview,
    ToggleAgentHud,
    ToggleTimelineScrub,
    ToggleCommandPalette,
    /// Commit a natural-language intent typed or selected inside [`crate::mode::CommandPaletteMode`].
    SubmitPaletteIntent {
        query: String,
    },
    /// Approve a pending human-in-the-loop agent request from [`crate::mode::AgentHudMode`] (`a`).
    ApprovePendingRequest {
        workspace: Option<String>,
        window: Option<WindowId>,
    },
    /// Reject a pending human-in-the-loop agent request from [`crate::mode::AgentHudMode`] (`x`).
    RejectPendingRequest {
        workspace: Option<String>,
        window: Option<WindowId>,
    },
    ToggleClonePreview,
    PeekWorkspace {
        workspace: Option<String>,
        style: AgentPeekStyle,
    },
    SwitchVt(i32),
    Quit,
    ReloadConfig,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Keybinding {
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
    pub action: InputAction,
}

impl Keybinding {
    #[must_use]
    pub fn simple(modifiers: Modifiers, key: impl Into<String>, action: InputAction) -> Self {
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
pub struct SwitchBinding {
    /// Switch name and state: `"lid:on"`, `"lid:off"`, `"tablet:on"`, `"tablet:off"`.
    pub trigger: String,
    pub locked: bool,
    pub commands: Vec<WmCommand>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Keymap {
    pub bindings: Vec<Keybinding>,
    pub switch_bindings: Vec<SwitchBinding>,
}

impl Keymap {
    /// Default Sway/i3-inspired keybindings using Super (Logo) as modifier.
    #[must_use]
    pub fn default_sway_like(terminal: impl Into<String>) -> Self {
        let terminal = terminal.into();
        let mut bindings = vec![
            Keybinding::simple(Modifiers::SUPER, "return", InputAction::Spawn(terminal)),
            Keybinding::simple(
                Modifiers::SUPER,
                "q",
                InputAction::Wm(WmCommand::KillFocused),
            ),
            Keybinding::simple(
                Modifiers::SUPER_SHIFT,
                "q",
                InputAction::Wm(WmCommand::KillFocused),
            ),
            Keybinding::simple(
                Modifiers::SUPER,
                "b",
                InputAction::Wm(WmCommand::Split(SplitOrientation::Horizontal)),
            ),
            Keybinding::simple(
                Modifiers::SUPER,
                "v",
                InputAction::Wm(WmCommand::Split(SplitOrientation::Vertical)),
            ),
            Keybinding::simple(
                Modifiers::SUPER,
                "h",
                InputAction::Wm(WmCommand::FocusDirection(Direction::Left)),
            ),
            Keybinding::simple(
                Modifiers::SUPER,
                "j",
                InputAction::Wm(WmCommand::FocusDirection(Direction::Down)),
            ),
            Keybinding::simple(
                Modifiers::SUPER,
                "k",
                InputAction::Wm(WmCommand::FocusDirection(Direction::Up)),
            ),
            Keybinding::simple(
                Modifiers::SUPER,
                "l",
                InputAction::Wm(WmCommand::FocusDirection(Direction::Right)),
            ),
            Keybinding::simple(
                Modifiers::SUPER_SHIFT,
                "h",
                InputAction::Wm(WmCommand::MoveDirection(Direction::Left)),
            ),
            Keybinding::simple(
                Modifiers::SUPER_SHIFT,
                "j",
                InputAction::Wm(WmCommand::MoveDirection(Direction::Down)),
            ),
            Keybinding::simple(
                Modifiers::SUPER_SHIFT,
                "k",
                InputAction::Wm(WmCommand::MoveDirection(Direction::Up)),
            ),
            Keybinding::simple(
                Modifiers::SUPER_SHIFT,
                "l",
                InputAction::Wm(WmCommand::MoveDirection(Direction::Right)),
            ),
            Keybinding::simple(
                Modifiers::SUPER,
                "w",
                InputAction::Wm(WmCommand::SetLayout(LayoutMode::Tabbed)),
            ),
            Keybinding::simple(
                Modifiers::SUPER,
                "s",
                InputAction::Wm(WmCommand::SetLayout(LayoutMode::Stacked)),
            ),
            Keybinding::simple(
                Modifiers::SUPER,
                "e",
                InputAction::Wm(WmCommand::LayoutToggle(LayoutToggle::Split)),
            ),
            Keybinding::simple(
                Modifiers::SUPER,
                "f",
                InputAction::Wm(WmCommand::SetFullscreen {
                    enable: None,
                    global: false,
                }),
            ),
            Keybinding::simple(
                Modifiers::SUPER_SHIFT,
                "space",
                InputAction::Wm(WmCommand::ToggleFloating),
            ),
            Keybinding::simple(Modifiers::SUPER, "tab", InputAction::ToggleOverview),
            Keybinding::simple(Modifiers::SUPER_SHIFT, "a", InputAction::ToggleAgentHud),
            Keybinding::simple(
                Modifiers::SUPER_SHIFT,
                "t",
                InputAction::ToggleTimelineScrub,
            ),
            Keybinding::simple(Modifiers::SUPER, "p", InputAction::ToggleCommandPalette),
            Keybinding::simple(Modifiers::SUPER, "o", InputAction::ToggleClonePreview),
            Keybinding::simple(Modifiers::SUPER_SHIFT, "c", InputAction::ReloadConfig),
            Keybinding::simple(Modifiers::SUPER_SHIFT, "e", InputAction::Quit),
        ];

        for n in 1..=9 {
            let key = n.to_string();
            bindings.push(Keybinding::simple(
                Modifiers::SUPER,
                key.clone(),
                InputAction::Wm(WmCommand::FocusWorkspace(key.clone())),
            ));
            bindings.push(Keybinding::simple(
                Modifiers::SUPER_SHIFT,
                key.clone(),
                InputAction::Wm(WmCommand::MoveToWorkspace(key)),
            ));
        }

        // Standard Linux VT switching (Ctrl+Alt+F1..F12 + XF86Switch_VT_1..12), always active even when locked.
        for vt in 1..=12 {
            bindings.push(Keybinding {
                mode: "default".to_string(),
                modifiers: Modifiers::CTRL_ALT,
                key: format!("f{vt}"),
                on_release: false,
                no_repeat: true,
                locked: true,
                inhibited: true,
                to_code: false,
                raw_command: format!("vt {vt}"),
                action: InputAction::SwitchVt(vt),
            });
            bindings.push(Keybinding {
                mode: "default".to_string(),
                modifiers: Modifiers::CTRL_ALT,
                key: format!("xf86switch_vt_{vt}"),
                on_release: false,
                no_repeat: true,
                locked: true,
                inhibited: true,
                to_code: false,
                raw_command: format!("vt {vt}"),
                action: InputAction::SwitchVt(vt),
            });
        }

        Self {
            bindings,
            switch_bindings: Vec::new(),
        }
    }

    #[must_use]
    pub fn lookup(&self, modifiers: Modifiers, key: &str) -> Option<&InputAction> {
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
    ) -> Option<&Keybinding> {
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
                    .find(|b| matches!(b.action, InputAction::SwitchVt(n) if n == vt))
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
    ) -> Option<(&'r KeyReading, &Keybinding)> {
        readings.iter().find_map(|r| {
            self.lookup_full(mode, r.modifiers, &r.key, pressed, false, is_locked)
                .map(|b| (r, b))
        })
    }

    #[must_use]
    pub fn lookup_switch(&self, trigger: &str, is_locked: bool) -> Vec<&SwitchBinding> {
        self.switch_bindings
            .iter()
            .filter(|b| b.trigger.eq_ignore_ascii_case(trigger) && (!is_locked || b.locked))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_keymap_binds_ctrl_alt_fn_to_vt_switch() {
        let km = Keymap::default_sway_like("foot");
        for vt in 1..=12 {
            assert_eq!(
                km.lookup(Modifiers::CTRL_ALT, &format!("f{vt}")),
                Some(&InputAction::SwitchVt(vt))
            );
            assert_eq!(
                km.lookup(Modifiers::CTRL_ALT, &format!("XF86Switch_VT_{vt}")),
                Some(&InputAction::SwitchVt(vt))
            );
        }
    }
}
