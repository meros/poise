//! The menu of a window: an overlay of the shell. The shell keeps which window it is open on, its
//! entries, the highlight and what each entry does; the retro look draws it in its own style and
//! hits its entries.
//!
//! It opens from the box in the title bar, with the right button on a title or a tab, and with
//! `poise_window_menu`. A double click on the box closes the window. An entry acts when the button
//! is released on it. A click anywhere else closes the menu and does nothing more. It has only
//! what can be done to the window when it opens.

use poise_config::InputAction;
use poise_desktop::ResizeEdge;
use poise_look_retro::{MenuEntry, SystemMenu};
use poise_types::WindowId;
use poise_wm::{WmCommand, WmState};

use crate::pointer::ShellAction;

/// What an entry of the menu does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuCommand {
    Restore,
    Move,
    Size,
    Minimise,
    Maximise,
    Close,
}

impl MenuCommand {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Restore => "Restore",
            Self::Move => "Move",
            Self::Size => "Size",
            Self::Minimise => "Minimize",
            Self::Maximise => "Maximize",
            Self::Close => "Close",
        }
    }

    /// The command that does the same to the window with the focus, whose key the menu shows.
    pub(crate) const fn bound_as(self) -> Option<InputAction> {
        match self {
            Self::Minimise => Some(InputAction::Wm(WmCommand::MoveToScratchpad)),
            Self::Close => Some(InputAction::Wm(WmCommand::KillFocused)),
            Self::Restore | Self::Move | Self::Size | Self::Maximise => None,
        }
    }

    /// What choosing this entry on `window` does.
    #[must_use]
    pub fn actions(self, wm: &WmState, window: WindowId) -> Vec<ShellAction> {
        let fill = |fill: bool| {
            // A floating window fills the room between the panels, a tile the screen.
            if wm.is_window_fullscreen(window) || !wm.can_fill(window) {
                WmCommand::SetFullscreen {
                    enable: Some(fill),
                    global: false,
                }
            } else {
                WmCommand::SetMaximised(Some(fill))
            }
        };
        let command = match self {
            Self::Restore => fill(false),
            Self::Maximise => fill(true),
            // `scratchpad show` brings it back.
            Self::Minimise => WmCommand::MoveToScratchpad,
            Self::Close => WmCommand::CloseWindow(window),
            // The window follows the pointer until the next click.
            Self::Move => return vec![ShellAction::FocusAndDrag { window, edge: None }],
            Self::Size => {
                return vec![ShellAction::FocusAndDrag {
                    window,
                    edge: Some(ResizeEdge::BottomRight.into()),
                }];
            }
        };
        vec![
            ShellAction::Wm(WmCommand::FocusWindow(window)),
            ShellAction::Wm(command),
        ]
    }
}

/// An open menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenMenu {
    pub window: WindowId,
    /// `None` is a separator.
    pub entries: Vec<Option<MenuCommand>>,
    /// The entry under the pointer.
    pub highlighted: Option<usize>,
}

impl OpenMenu {
    /// The menu of `window`, with what can be done to it now.
    #[must_use]
    pub fn new(wm: &WmState, window: WindowId) -> Self {
        use MenuCommand as C;
        let sizes: &[C] = if wm.is_window_fullscreen(window) {
            &[C::Restore]
        } else if wm.is_filling(window) {
            &[C::Restore, C::Minimise]
        } else if wm.can_fill(window) {
            &[C::Move, C::Size, C::Minimise, C::Maximise]
        } else if wm.floating_rect(window).is_some() {
            // A dialog stays one.
            &[C::Move, C::Size, C::Minimise]
        } else {
            &[C::Minimise, C::Maximise]
        };
        let entries = sizes.iter().copied().map(Some);
        Self {
            window,
            entries: entries.chain([None, Some(C::Close)]).collect(),
            highlighted: None,
        }
    }

    /// The entry at `index`, unless it is a separator.
    #[must_use]
    pub fn command(&self, index: usize) -> Option<MenuCommand> {
        self.entries.get(index).copied().flatten()
    }

    /// The menu as the look draws it; `key` is the one bound to an action.
    #[must_use]
    pub fn drawn(&self, key: impl Fn(&InputAction) -> Option<String>) -> SystemMenu {
        let entry = |entry: &Option<MenuCommand>| match entry {
            Some(c) => MenuEntry::Command {
                label: c.label().to_string(),
                shortcut: c.bound_as().and_then(|action| key(&action)),
            },
            None => MenuEntry::Separator,
        };
        SystemMenu {
            window: self.window,
            entries: self.entries.iter().map(entry).collect(),
            highlighted: self.highlighted,
        }
    }
}

#[cfg(test)]
mod tests {
    use poise_math::Rect;

    use super::*;

    #[test]
    fn the_menu_has_what_can_be_done_to_the_window() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (window, _) = wm.open_window("notes", "app");
        let labels = |wm: &WmState| {
            let menu = OpenMenu::new(wm, window);
            let label = |e: &Option<MenuCommand>| e.map_or("-", MenuCommand::label);
            menu.entries.iter().map(label).collect::<Vec<_>>()
        };
        let choose = |wm: &mut WmState, command: MenuCommand| {
            for action in command.actions(wm, window) {
                let ShellAction::Wm(command) = action else {
                    panic!("{action:?}");
                };
                wm.apply(command);
            }
        };
        let tile = ["Minimize", "Maximize", "-", "Close"];
        assert_eq!(labels(&wm), tile);
        choose(&mut wm, MenuCommand::Maximise);
        assert!(wm.is_window_fullscreen(window));
        assert_eq!(labels(&wm), ["Restore", "-", "Close"]);
        choose(&mut wm, MenuCommand::Restore);
        assert_eq!(labels(&wm), tile);

        wm.apply(WmCommand::SetFloating(true));
        let floating = ["Move", "Size", "Minimize", "Maximize", "-", "Close"];
        assert_eq!(labels(&wm), floating);
        choose(&mut wm, MenuCommand::Maximise);
        assert!(wm.is_filling(window) && !wm.is_window_fullscreen(window));
        assert_eq!(labels(&wm), ["Restore", "Minimize", "-", "Close"]);
        choose(&mut wm, MenuCommand::Restore);
        assert_eq!(labels(&wm), floating);

        choose(&mut wm, MenuCommand::Minimise);
        assert!(!wm.is_window_visible(window));
        wm.apply(WmCommand::ToggleScratchpad);
        assert!(wm.is_window_visible(window));
        assert_eq!(wm.focused_window(), Some(window));
    }

    #[test]
    fn the_menu_shows_the_keys_that_do_the_same() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (window, _) = wm.open_window("notes", "app");
        let kill = InputAction::Wm(WmCommand::KillFocused);
        let menu = OpenMenu::new(&wm, window);
        let drawn = menu.drawn(|action| (*action == kill).then(|| "Super+q".to_string()));
        let shortcuts = drawn.entries.iter().map(|e| match e {
            MenuEntry::Command { shortcut, .. } => shortcut.as_deref(),
            MenuEntry::Separator => None,
        });
        let shortcuts: Vec<_> = shortcuts.collect();
        assert_eq!(shortcuts, [None, None, None, Some("Super+q")]);
        assert_eq!(menu.command(2), None, "a separator does nothing");
    }
}
