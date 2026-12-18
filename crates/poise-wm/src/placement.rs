//! Initial placement policy: does a new window tile, float, or stay out of the tree?
//!
//! Pure and shared by every shell. Wayland-native `xdg_toplevel`s and X11 windows (through
//! xwayland-satellite) both feed [`WindowHints`]; satellite turns most X11 hints into xdg
//! semantics before Poise sees them (override-redirect and menu types become `xdg_popup`,
//! `WM_TRANSIENT_FOR` becomes `xdg_toplevel.set_parent`, `WM_NORMAL_HINTS` become min/max size),
//! but the X11 fields are kept so the policy is complete and testable on its own and stays
//! correct if Poise ever manages X11 windows directly (Smithay `X11Wm`).
//!
//! The rules follow Sway / wlroots `xwayland` defaults:
//!
//! | Hint | Placement |
//! | --- | --- |
//! | override-redirect | [`Placement::Unmanaged`] |
//! | `_NET_WM_WINDOW_TYPE` menu, dropdown, popup menu, tooltip, combo, DnD, notification | [`Placement::Unmanaged`] |
//! | `_NET_WM_WINDOW_TYPE` dialog, utility, toolbar, splash | [`Placement::Floating`] |
//! | `_NET_WM_STATE_MODAL` | [`Placement::Floating`] |
//! | has a parent (`WM_TRANSIENT_FOR` / `xdg_toplevel.set_parent`) | [`Placement::Floating`] |
//! | fixed size (`min == max`, both non-zero) | [`Placement::Floating`] |
//! | everything else (incl. `_NET_WM_WINDOW_TYPE_NORMAL`) | [`Placement::Tiled`] |
//!
//! `for_window` rules run after this and may override it (e.g. `floating disable`).

use serde::{Deserialize, Serialize};

use crate::tree::WindowShell;

/// EWMH `_NET_WM_WINDOW_TYPE` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum X11WindowType {
    Normal,
    Dialog,
    Utility,
    Toolbar,
    Splash,
    Menu,
    DropdownMenu,
    PopupMenu,
    Tooltip,
    Notification,
    Combo,
    Dnd,
    Dock,
    Desktop,
}

impl X11WindowType {
    /// Parse an atom name such as `_NET_WM_WINDOW_TYPE_DIALOG` (prefix optional, any case).
    #[must_use]
    pub fn from_atom_name(name: &str) -> Option<Self> {
        let upper = name.to_ascii_uppercase();
        let short = upper.strip_prefix("_NET_WM_WINDOW_TYPE_").unwrap_or(&upper);
        Some(match short {
            "NORMAL" => Self::Normal,
            "DIALOG" => Self::Dialog,
            "UTILITY" => Self::Utility,
            "TOOLBAR" => Self::Toolbar,
            "SPLASH" => Self::Splash,
            "MENU" => Self::Menu,
            "DROPDOWN_MENU" => Self::DropdownMenu,
            "POPUP_MENU" => Self::PopupMenu,
            "TOOLTIP" => Self::Tooltip,
            "NOTIFICATION" => Self::Notification,
            "COMBO" => Self::Combo,
            "DND" => Self::Dnd,
            "DOCK" => Self::Dock,
            "DESKTOP" => Self::Desktop,
            _ => return None,
        })
    }

    const fn placement(self) -> Option<Placement> {
        match self {
            Self::Menu
            | Self::DropdownMenu
            | Self::PopupMenu
            | Self::Tooltip
            | Self::Notification
            | Self::Combo
            | Self::Dnd => Some(Placement::Unmanaged),
            Self::Dialog | Self::Utility | Self::Toolbar | Self::Splash => {
                Some(Placement::Floating)
            }
            Self::Normal => Some(Placement::Tiled),
            // Docks and desktops have no layer-shell equivalent in X11; tile nothing special.
            Self::Dock | Self::Desktop => None,
        }
    }
}

/// Where a new window goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Placement {
    /// Joins the i3 tree.
    Tiled,
    /// Floats above the workspace.
    Floating,
    /// Not a managed window at all: drawn at its own position above windows, never focused by
    /// the tree (X11 override-redirect windows and menus; Wayland `xdg_popup`s).
    Unmanaged,
}

/// What Poise knows about a new window when it first commits.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowHints {
    pub shell: WindowShell,
    /// `WM_TRANSIENT_FOR` or `xdg_toplevel.set_parent`.
    pub has_parent: bool,
    /// Minimum size in logical pixels (0 means unset, as in `xdg_toplevel.set_min_size`).
    pub min_size: Option<(i32, i32)>,
    /// Maximum size in logical pixels (0 means unset).
    pub max_size: Option<(i32, i32)>,
    /// `_NET_WM_WINDOW_TYPE`, most preferred first.
    pub x11_window_types: Vec<X11WindowType>,
    pub x11_override_redirect: bool,
    /// `_NET_WM_STATE_MODAL`.
    pub x11_modal: bool,
}

impl WindowHints {
    /// The client asked for one exact size (`min == max`, both dimensions set).
    #[must_use]
    pub fn fixed_size(&self) -> Option<(i32, i32)> {
        match (self.min_size, self.max_size) {
            (Some(min), Some(max)) if min == max && min.0 > 0 && min.1 > 0 => Some(min),
            _ => None,
        }
    }
}

/// Decide the initial placement of a new window. See the module docs for the table.
#[must_use]
pub fn initial_placement(hints: &WindowHints) -> Placement {
    if hints.x11_override_redirect {
        return Placement::Unmanaged;
    }
    // EWMH: the first type the window manager understands wins.
    if let Some(p) = hints.x11_window_types.iter().find_map(|t| t.placement()) {
        if p != Placement::Tiled {
            return p;
        }
    } else if hints.x11_window_types.is_empty() && hints.shell == WindowShell::Xwayland {
        // No type: EWMH says transient windows are dialogs, others are normal.
        // (Handled by `has_parent` below.)
    }
    if hints.x11_modal || hints.has_parent || hints.fixed_size().is_some() {
        return Placement::Floating;
    }
    Placement::Tiled
}

#[cfg(test)]
mod tests {
    use super::*;

    fn x11(types: &[X11WindowType]) -> WindowHints {
        WindowHints {
            shell: WindowShell::Xwayland,
            x11_window_types: types.to_vec(),
            ..WindowHints::default()
        }
    }

    #[test]
    fn plain_windows_tile() {
        assert_eq!(initial_placement(&WindowHints::default()), Placement::Tiled);
        assert_eq!(initial_placement(&x11(&[])), Placement::Tiled);
        assert_eq!(
            initial_placement(&x11(&[X11WindowType::Normal])),
            Placement::Tiled
        );
    }

    #[test]
    fn override_redirect_is_unmanaged_whatever_the_type() {
        let mut h = x11(&[X11WindowType::Normal]);
        h.x11_override_redirect = true;
        assert_eq!(initial_placement(&h), Placement::Unmanaged);
    }

    #[test]
    fn menus_and_tooltips_are_unmanaged() {
        for t in [
            X11WindowType::Menu,
            X11WindowType::DropdownMenu,
            X11WindowType::PopupMenu,
            X11WindowType::Tooltip,
            X11WindowType::Notification,
            X11WindowType::Combo,
            X11WindowType::Dnd,
        ] {
            assert_eq!(initial_placement(&x11(&[t])), Placement::Unmanaged, "{t:?}");
        }
    }

    #[test]
    fn dialogs_utilities_toolbars_splashes_float() {
        for t in [
            X11WindowType::Dialog,
            X11WindowType::Utility,
            X11WindowType::Toolbar,
            X11WindowType::Splash,
        ] {
            assert_eq!(initial_placement(&x11(&[t])), Placement::Floating, "{t:?}");
        }
    }

    #[test]
    fn first_known_type_wins() {
        // KDE-style override type listed first, then a fallback.
        assert_eq!(
            initial_placement(&x11(&[X11WindowType::Dock, X11WindowType::Dialog])),
            Placement::Floating
        );
        assert_eq!(
            initial_placement(&x11(&[X11WindowType::Normal, X11WindowType::Dialog])),
            Placement::Tiled
        );
    }

    #[test]
    fn transient_for_and_parent_float() {
        let mut h = x11(&[]);
        h.has_parent = true;
        assert_eq!(initial_placement(&h), Placement::Floating);
        let wl = WindowHints {
            has_parent: true,
            ..WindowHints::default()
        };
        assert_eq!(initial_placement(&wl), Placement::Floating);
    }

    #[test]
    fn modal_floats() {
        let mut h = x11(&[X11WindowType::Normal]);
        h.x11_modal = true;
        assert_eq!(initial_placement(&h), Placement::Floating);
    }

    #[test]
    fn fixed_size_floats_but_bounded_ranges_tile() {
        let fixed = WindowHints {
            min_size: Some((400, 300)),
            max_size: Some((400, 300)),
            ..WindowHints::default()
        };
        assert_eq!(fixed.fixed_size(), Some((400, 300)));
        assert_eq!(initial_placement(&fixed), Placement::Floating);

        let range = WindowHints {
            min_size: Some((200, 100)),
            max_size: Some((800, 600)),
            ..WindowHints::default()
        };
        assert_eq!(initial_placement(&range), Placement::Tiled);

        let unset = WindowHints {
            min_size: Some((0, 0)),
            max_size: Some((0, 0)),
            ..WindowHints::default()
        };
        assert_eq!(unset.fixed_size(), None);
        assert_eq!(initial_placement(&unset), Placement::Tiled);
    }

    #[test]
    fn atom_names_parse() {
        assert_eq!(
            X11WindowType::from_atom_name("_NET_WM_WINDOW_TYPE_DIALOG"),
            Some(X11WindowType::Dialog)
        );
        assert_eq!(
            X11WindowType::from_atom_name("dropdown_menu"),
            Some(X11WindowType::DropdownMenu)
        );
        assert_eq!(
            X11WindowType::from_atom_name("_KDE_NET_WM_WINDOW_TYPE_OVERRIDE"),
            None
        );
    }
}
