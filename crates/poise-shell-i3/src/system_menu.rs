//! The Windows 3.1 system menu: an overlay of the shell (see `docs/ENGINE_AND_SHELL.md`, step 6,
//! (d)). The shell keeps which window it is open on, its entries, the highlight and what each
//! entry does; the 3.1 look draws it in its own style and hits its entries.
//!
//! A single click on a window's box opens the menu, a double click closes the window, as in 3.1.
//! An entry acts when the button is released on it. A click anywhere else closes the menu and
//! does nothing more.

use poise_desktop::ResizeEdge;
use poise_look_win31::{MenuEntry, SystemMenu};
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
    /// The entries of the menu, in the order 3.1 shows them; `None` is a separator.
    pub const ENTRIES: [Option<Self>; 7] = [
        Some(Self::Restore),
        Some(Self::Move),
        Some(Self::Size),
        Some(Self::Minimise),
        Some(Self::Maximise),
        None,
        Some(Self::Close),
    ];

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

    /// Whether the i3 WM can do this to `window` now. i3 has no minimised windows; its
    /// maximised window is a fullscreen one; only a floating window moves and resizes freely.
    #[must_use]
    pub fn enabled(self, wm: &WmState, window: WindowId) -> bool {
        let fullscreen = wm.is_window_fullscreen(window);
        let floating = wm
            .window_to_node
            .get(&window)
            .is_some_and(|&node| wm.is_floating(node));
        match self {
            Self::Restore => fullscreen,
            Self::Move | Self::Size => floating && !fullscreen,
            Self::Minimise => false,
            Self::Maximise => !fullscreen,
            Self::Close => true,
        }
    }

    /// What choosing this entry on `window` does.
    #[must_use]
    pub fn actions(self, window: WindowId) -> Vec<ShellAction> {
        let focus = ShellAction::Wm(WmCommand::FocusWindow(window));
        match self {
            Self::Restore => vec![
                focus,
                ShellAction::Wm(WmCommand::SetFullscreen {
                    enable: Some(false),
                    global: false,
                }),
            ],
            Self::Maximise => vec![
                focus,
                ShellAction::Wm(WmCommand::SetFullscreen {
                    enable: Some(true),
                    global: false,
                }),
            ],
            // The window follows the pointer until the next click, as in 3.1.
            Self::Move => vec![ShellAction::FocusAndDrag { window, edge: None }],
            Self::Size => vec![ShellAction::FocusAndDrag {
                window,
                edge: Some(ResizeEdge::BottomRight.into()),
            }],
            Self::Minimise => Vec::new(),
            Self::Close => vec![ShellAction::Wm(WmCommand::CloseWindow(window))],
        }
    }
}

/// An open system menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenMenu {
    pub window: WindowId,
    /// Which entries could act when the menu opened, by index into [`MenuCommand::ENTRIES`].
    pub enabled: [bool; MenuCommand::ENTRIES.len()],
    /// The entry under the pointer.
    pub highlighted: Option<usize>,
    /// The entry the button went down on; it acts if the button comes up on it too.
    pub pressed: Option<usize>,
}

impl OpenMenu {
    #[must_use]
    pub fn new(wm: &WmState, window: WindowId) -> Self {
        let enabled = MenuCommand::ENTRIES.map(|e| e.is_some_and(|c| c.enabled(wm, window)));
        Self {
            window,
            enabled,
            highlighted: None,
            pressed: None,
        }
    }

    /// The entry at `index`, when it can act.
    #[must_use]
    pub fn command(&self, index: usize) -> Option<MenuCommand> {
        MenuCommand::ENTRIES
            .get(index)
            .copied()
            .flatten()
            .filter(|_| self.enabled[index])
    }

    /// The menu as the look draws it.
    #[must_use]
    pub fn drawn(&self) -> SystemMenu {
        SystemMenu {
            window: self.window,
            entries: MenuCommand::ENTRIES
                .iter()
                .zip(self.enabled)
                .map(|(entry, enabled)| match entry {
                    Some(c) => MenuEntry::Command {
                        label: c.label().to_string(),
                        shortcut: None,
                        enabled,
                    },
                    None => MenuEntry::Separator,
                })
                .collect(),
            highlighted: self.highlighted,
        }
    }
}

#[cfg(test)]
mod tests {
    use poise_math::Rect;

    use super::*;

    #[test]
    fn entries_follow_what_i3_can_do() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (tile, _) = wm.open_window("tile", "app");
        let menu = OpenMenu::new(&wm, tile);
        let enabled: Vec<&str> = MenuCommand::ENTRIES
            .iter()
            .enumerate()
            .filter_map(|(i, e)| e.filter(|_| menu.enabled[i]).map(MenuCommand::label))
            .collect();
        assert_eq!(enabled, ["Maximize", "Close"]);

        wm.apply(WmCommand::SetFloating(true));
        let menu = OpenMenu::new(&wm, tile);
        assert!(menu.command(1) == Some(MenuCommand::Move));
        assert!(menu.command(2) == Some(MenuCommand::Size));
        assert_eq!(menu.command(3), None, "i3 cannot minimise");
        assert_eq!(menu.command(5), None, "a separator does nothing");

        wm.apply(WmCommand::SetFullscreen {
            enable: Some(true),
            global: false,
        });
        let menu = OpenMenu::new(&wm, tile);
        assert_eq!(menu.command(0), Some(MenuCommand::Restore));
        assert_eq!(menu.command(4), None);
        let drawn = menu.drawn();
        assert_eq!(drawn.entries.len(), 7);
        assert_eq!(drawn.entries[5], MenuEntry::Separator);
    }
}
