//! Initial placement policy: does a new window tile or float?
//!
//! Pure and shared by every shell. Wayland's own `xdg_toplevel`s and X11 windows both feed
//! [`WindowHints`]. xwayland-satellite turns X11's hints into those of xdg before Poise sees them:
//! override-redirect windows and menus become `xdg_popup`s, `WM_TRANSIENT_FOR` becomes
//! `xdg_toplevel.set_parent`, and `WM_NORMAL_HINTS` become the smallest and largest size.
//!
//! As in sway, a window floats when it is modal, has a parent, or asks for one exact size.
//! `for_window` rules run after this and may override it (e.g. `floating disable`).

use crate::tree::WindowShell;

/// Where a new window goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// Joins the i3 tree.
    Tiled,
    /// Floats above the workspace.
    Floating,
}

/// What Poise knows about a new window when it first commits.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WindowHints {
    pub shell: WindowShell,
    /// `xdg_toplevel.set_parent`.
    pub has_parent: bool,
    /// Minimum size in logical pixels (0 means unset, as in `xdg_toplevel.set_min_size`).
    pub min_size: Option<(i32, i32)>,
    /// Maximum size in logical pixels (0 means unset).
    pub max_size: Option<(i32, i32)>,
    pub modal: bool,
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

/// Decide the initial placement of a new window. See the module docs for the rules.
#[must_use]
pub fn initial_placement(hints: &WindowHints) -> Placement {
    if hints.modal || hints.has_parent || hints.fixed_size().is_some() {
        Placement::Floating
    } else {
        Placement::Tiled
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_windows_tile_and_dialogs_float() {
        for shell in [WindowShell::XdgShell, WindowShell::Xwayland] {
            let plain = WindowHints {
                shell,
                ..WindowHints::default()
            };
            assert_eq!(initial_placement(&plain), Placement::Tiled);
            let mut child = plain.clone();
            child.has_parent = true;
            assert_eq!(initial_placement(&child), Placement::Floating);
            let mut modal = plain;
            modal.modal = true;
            assert_eq!(initial_placement(&modal), Placement::Floating);
        }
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
}
