//! What a key, switch or gesture binding does in the i3 shell, and the bindings Poise has
//! without a config. The matching itself is `poise-input`'s, generic over the action; these are
//! the shell's types, so `poise-input` names no WM command (v0.8 step 6a).

use poise_input::{BindingAction, Modifiers};
use poise_wm::{Direction, LayoutMode, LayoutToggle, SplitOrientation, WindowId, WmCommand};
use serde::{Deserialize, Serialize};

pub use crate::peek::AgentPeekStyle;

/// A key binding of the i3 shell.
pub type Keybinding = poise_input::Keybinding<InputAction>;
/// A `bindswitch` binding: its commands run in order.
pub type SwitchBinding = poise_input::SwitchBinding<WmCommand>;
/// The i3 shell's key and switch bindings.
pub type Keymap = poise_input::Keymap<InputAction, WmCommand>;
/// A `bindgesture` binding.
pub type GestureBinding = poise_input::GestureBinding<InputAction>;
/// What the gesture tracker made of a gesture, with the i3 shell's actions.
pub type GestureOutcome = poise_input::GestureOutcome<InputAction>;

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
    /// Commit a natural-language intent typed or selected inside the shell's command palette.
    SubmitPaletteIntent {
        query: String,
    },
    /// Approve a pending human-in-the-loop agent request from the shell's agent HUD (`a`).
    ApprovePendingRequest {
        workspace: Option<String>,
        window: Option<WindowId>,
    },
    /// Reject a pending human-in-the-loop agent request from the shell's agent HUD (`x`).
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

impl BindingAction for InputAction {
    fn switch_vt(&self) -> Option<i32> {
        match self {
            Self::SwitchVt(vt) => Some(*vt),
            _ => None,
        }
    }
}

/// Default Sway/i3-inspired keybindings using Super (Logo) as modifier.
#[must_use]
pub fn default_keymap(terminal: impl Into<String>) -> Keymap {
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

    Keymap {
        bindings,
        switch_bindings: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_keymap_binds_ctrl_alt_fn_to_vt_switch() {
        let km = default_keymap("foot");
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
