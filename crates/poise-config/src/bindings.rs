//! What a key, switch or gesture binding does in the i3 shell, and the bindings Poise has
//! without a config. The matching itself is `poise-input`'s, generic over the action; these are
//! the shell's types, so `poise-input` names no WM command.

use poise_input::{BindingAction, Modifiers};
use poise_wm::{Direction, LayoutMode, LayoutToggle, SplitOrientation, WmCommand};
use serde::{Deserialize, Serialize};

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

/// A `bindsym` or `bindcode` to a mouse button, or to one direction of the wheel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MouseBinding {
    pub mode: String,
    pub modifiers: Modifiers,
    /// The evdev code of the button, or one of [`SCROLL_UP`] and the three after it.
    pub button: u32,
    pub on_release: bool,
    pub on: MouseRegion,
    pub raw_command: String,
    pub action: InputAction,
}

/// Where on a window a mouse binding works. An empty workspace counts as all three at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MouseRegion {
    pub title: bool,
    pub border: bool,
    pub contents: bool,
}

/// The wheel has no evdev codes for its directions. These are after the last one, as in sway.
pub const SCROLL_UP: u32 = 0x300;
pub const SCROLL_DOWN: u32 = 0x301;
pub const SCROLL_LEFT: u32 = 0x302;
pub const SCROLL_RIGHT: u32 = 0x303;

/// The names of the buttons. The first nine are X11's numbers.
const MOUSE_BUTTONS: [(&str, u32); 17] = [
    ("button1", 0x110),
    ("button2", 0x112),
    ("button3", 0x111),
    ("button4", SCROLL_UP),
    ("button5", SCROLL_DOWN),
    ("button6", SCROLL_LEFT),
    ("button7", SCROLL_RIGHT),
    ("button8", 0x113),
    ("button9", 0x114),
    ("btn_left", 0x110),
    ("btn_right", 0x111),
    ("btn_middle", 0x112),
    ("btn_side", 0x113),
    ("btn_extra", 0x114),
    ("btn_forward", 0x115),
    ("btn_back", 0x116),
    ("btn_task", 0x117),
];

/// The button with this name, in lower case.
#[must_use]
pub fn mouse_button(name: &str) -> Option<u32> {
    let found = MOUSE_BUTTONS.iter().find(|(n, _)| *n == name);
    found.map(|(_, button)| *button)
}

/// The name of a button: X11's number if it has one.
#[must_use]
pub fn mouse_button_name(button: u32) -> Option<&'static str> {
    let found = MOUSE_BUTTONS.iter().find(|(_, b)| *b == button);
    found.map(|(name, _)| *name)
}

/// High-level action triggered by a keybinding or switch binding.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum InputAction {
    Wm(WmCommand),
    /// Execute a sequence of WM commands (e.g. `mode default; exec posture-jump cancel`).
    WmSequence {
        commands: Vec<WmCommand>,
        raw_command: String,
    },
    Spawn(String),
    ToggleOverview,
    /// Approve the agent's request that is on the screen (`poise_approve`). Only a key does it.
    ApproveRequest,
    /// Reject the agent's request that is on the screen (`poise_reject`). Only a key does it.
    RejectRequest,
    ToggleClonePreview,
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
            on_tap: false,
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
            on_tap: false,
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
