use poise_wm::{Direction, LayoutMode, SplitOrientation, WmCommand};
use serde::{Deserialize, Serialize};

/// Keyboard modifier bitflags.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Modifiers {
    pub super_key: bool,
    pub alt: bool,
    pub ctrl: bool,
    pub shift: bool,
}

impl Modifiers {
    pub const NONE: Self = Self {
        super_key: false,
        alt: false,
        ctrl: false,
        shift: false,
    };
    pub const SUPER: Self = Self {
        super_key: true,
        alt: false,
        ctrl: false,
        shift: false,
    };
    pub const SUPER_SHIFT: Self = Self {
        super_key: true,
        alt: false,
        ctrl: false,
        shift: true,
    };
}

/// High-level action triggered by a keybinding.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum InputAction {
    Wm(WmCommand),
    Spawn(String),
    ToggleOverview,
    ToggleClonePreview,
    Quit,
    ReloadConfig,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Keybinding {
    pub modifiers: Modifiers,
    /// Lowercase XKB keysym name (e.g. `"return"`, `"h"`, `"1"`, `"tab"`, `"space"`).
    pub key: String,
    pub action: InputAction,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Keymap {
    pub bindings: Vec<Keybinding>,
}

impl Keymap {
    /// Default Sway/i3-inspired keybindings using Super (Logo) as modifier.
    #[must_use]
    pub fn default_sway_like(terminal: impl Into<String>) -> Self {
        let terminal = terminal.into();
        let mut bindings = vec![
            Keybinding {
                modifiers: Modifiers::SUPER,
                key: "return".to_string(),
                action: InputAction::Spawn(terminal),
            },
            Keybinding {
                modifiers: Modifiers::SUPER,
                key: "q".to_string(),
                action: InputAction::Wm(WmCommand::KillFocused),
            },
            Keybinding {
                modifiers: Modifiers::SUPER_SHIFT,
                key: "q".to_string(),
                action: InputAction::Wm(WmCommand::KillFocused),
            },
            Keybinding {
                modifiers: Modifiers::SUPER,
                key: "b".to_string(),
                action: InputAction::Wm(WmCommand::Split(SplitOrientation::Horizontal)),
            },
            Keybinding {
                modifiers: Modifiers::SUPER,
                key: "v".to_string(),
                action: InputAction::Wm(WmCommand::Split(SplitOrientation::Vertical)),
            },
            Keybinding {
                modifiers: Modifiers::SUPER,
                key: "h".to_string(),
                action: InputAction::Wm(WmCommand::FocusDirection(Direction::Left)),
            },
            Keybinding {
                modifiers: Modifiers::SUPER,
                key: "j".to_string(),
                action: InputAction::Wm(WmCommand::FocusDirection(Direction::Down)),
            },
            Keybinding {
                modifiers: Modifiers::SUPER,
                key: "k".to_string(),
                action: InputAction::Wm(WmCommand::FocusDirection(Direction::Up)),
            },
            Keybinding {
                modifiers: Modifiers::SUPER,
                key: "l".to_string(),
                action: InputAction::Wm(WmCommand::FocusDirection(Direction::Right)),
            },
            Keybinding {
                modifiers: Modifiers::SUPER_SHIFT,
                key: "h".to_string(),
                action: InputAction::Wm(WmCommand::MoveDirection(Direction::Left)),
            },
            Keybinding {
                modifiers: Modifiers::SUPER_SHIFT,
                key: "j".to_string(),
                action: InputAction::Wm(WmCommand::MoveDirection(Direction::Down)),
            },
            Keybinding {
                modifiers: Modifiers::SUPER_SHIFT,
                key: "k".to_string(),
                action: InputAction::Wm(WmCommand::MoveDirection(Direction::Up)),
            },
            Keybinding {
                modifiers: Modifiers::SUPER_SHIFT,
                key: "l".to_string(),
                action: InputAction::Wm(WmCommand::MoveDirection(Direction::Right)),
            },
            Keybinding {
                modifiers: Modifiers::SUPER,
                key: "w".to_string(),
                action: InputAction::Wm(WmCommand::SetLayout(LayoutMode::Tabbed)),
            },
            Keybinding {
                modifiers: Modifiers::SUPER,
                key: "s".to_string(),
                action: InputAction::Wm(WmCommand::SetLayout(LayoutMode::Stacked)),
            },
            Keybinding {
                modifiers: Modifiers::SUPER,
                key: "e".to_string(),
                action: InputAction::Wm(WmCommand::ToggleSplitLayout),
            },
            Keybinding {
                modifiers: Modifiers::SUPER,
                key: "f".to_string(),
                action: InputAction::Wm(WmCommand::ToggleFullscreen),
            },
            Keybinding {
                modifiers: Modifiers::SUPER_SHIFT,
                key: "space".to_string(),
                action: InputAction::Wm(WmCommand::ToggleFloating),
            },
            Keybinding {
                modifiers: Modifiers::SUPER,
                key: "tab".to_string(),
                action: InputAction::ToggleOverview,
            },
            Keybinding {
                modifiers: Modifiers::SUPER,
                key: "o".to_string(),
                action: InputAction::ToggleClonePreview,
            },
            Keybinding {
                modifiers: Modifiers::SUPER_SHIFT,
                key: "c".to_string(),
                action: InputAction::ReloadConfig,
            },
            Keybinding {
                modifiers: Modifiers::SUPER_SHIFT,
                key: "e".to_string(),
                action: InputAction::Quit,
            },
        ];

        for n in 1..=9 {
            let key = n.to_string();
            bindings.push(Keybinding {
                modifiers: Modifiers::SUPER,
                key: key.clone(),
                action: InputAction::Wm(WmCommand::FocusWorkspace(key.clone())),
            });
            bindings.push(Keybinding {
                modifiers: Modifiers::SUPER_SHIFT,
                key: key.clone(),
                action: InputAction::Wm(WmCommand::MoveToWorkspace(key)),
            });
        }

        Self { bindings }
    }

    #[must_use]
    pub fn lookup(&self, modifiers: Modifiers, key: &str) -> Option<&InputAction> {
        let normalized = key.to_ascii_lowercase();
        self.bindings
            .iter()
            .find(|b| b.modifiers == modifiers && b.key == normalized)
            .map(|b| &b.action)
    }
}
