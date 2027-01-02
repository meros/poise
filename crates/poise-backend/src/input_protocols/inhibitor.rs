//! Apps that ask for all keys, and the key that takes them back.

use poise_input::{InhibitorState, ShortcutsInhibitorPolicy};
use poise_types::SurfaceId;
use tracing::info;

use crate::state::PoiseState;

impl PoiseState {
    /// What has the keyboard has the shortcuts, if it asks for them and neither the user nor
    /// `shortcuts_inhibitor disable` says no.
    pub fn refresh_shortcuts_inhibitors(&mut self) {
        let allowed = self.keyboard_surface().filter(|surface| {
            self.shortcuts_may_go() && !self.input_protocols.suspended_inhibitors.contains(surface)
        });
        self.clients.give_shortcuts(allowed);
    }

    fn shortcuts_may_go(&self) -> bool {
        self.input_protocols.applied_input.shortcuts_inhibitor == ShortcutsInhibitorPolicy::Enable
    }

    fn keyboard_surface(&self) -> Option<SurfaceId> {
        let surface = self.input_protocols.keyboard_focus.as_ref()?;
        self.clients.surfaces.id(surface)
    }

    /// Inhibitor state of the keyboard-focused surface.
    #[must_use]
    pub fn focused_inhibitor_state(&self) -> InhibitorState {
        let asks = (self.keyboard_surface())
            .filter(|_| self.shortcuts_may_go())
            .and_then(|surface| self.clients.asks_for_shortcuts(surface));
        InhibitorState {
            present: asks.is_some(),
            active: asks.unwrap_or(false),
        }
    }

    /// The escape combo of a shortcuts inhibitor was pressed: suspend the focused surface's
    /// inhibitor, or resume it. Called from the `forward_key` filter (the keyboard handle is
    /// locked there).
    pub fn toggle_focused_inhibitor(&mut self) {
        let Some(focus) = self.keyboard_surface() else {
            return;
        };
        let suspended = &mut self.input_protocols.suspended_inhibitors;
        if !suspended.remove(&focus) {
            suspended.insert(focus);
        }
        info!(
            suspended = suspended.contains(&focus),
            "keyboard shortcuts inhibitor toggled by escape combo"
        );
        self.refresh_shortcuts_inhibitors();
    }
}
