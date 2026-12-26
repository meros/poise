//! Apps that ask for all keys, and the key that takes them back.

use poise_input::{InhibitorState, ShortcutsInhibitorPolicy};
use smithay::wayland::keyboard_shortcuts_inhibit::{
    KeyboardShortcutsInhibitHandler, KeyboardShortcutsInhibitState, KeyboardShortcutsInhibitor,
};
use tracing::{debug, info};
use wayland_server::Resource;

use crate::state::PoiseState;

impl PoiseState {
    /// (De)activate inhibitors so only the keyboard-focused, non-suspended surface's inhibitor is
    /// active, and none at all under `shortcuts_inhibitor disable`.
    pub fn refresh_shortcuts_inhibitors(&mut self) {
        self.input_protocols
            .inhibitors
            .retain(|i| i.wl_surface().is_alive());
        let enabled = self.input_protocols.applied_input.shortcuts_inhibitor
            == ShortcutsInhibitorPolicy::Enable;
        let focus = self.input_protocols.keyboard_focus.clone();
        for inhibitor in &self.input_protocols.inhibitors {
            let surface = inhibitor.wl_surface();
            let want = enabled
                && focus.as_ref() == Some(surface)
                && !self
                    .input_protocols
                    .suspended_inhibitors
                    .contains(&surface.id());
            if want && !inhibitor.is_active() {
                inhibitor.activate();
            } else if !want && inhibitor.is_active() {
                inhibitor.inactivate();
            }
        }
    }

    /// Inhibitor state of the keyboard-focused surface.
    #[must_use]
    pub fn focused_inhibitor_state(&self) -> InhibitorState {
        if self.input_protocols.applied_input.shortcuts_inhibitor
            == ShortcutsInhibitorPolicy::Disable
        {
            return InhibitorState::default();
        }
        let Some(focus) = self.input_protocols.keyboard_focus.as_ref() else {
            return InhibitorState::default();
        };
        self.input_protocols
            .inhibitors
            .iter()
            .find(|i| i.wl_surface() == focus)
            .map_or_else(InhibitorState::default, |i| InhibitorState {
                present: true,
                active: i.is_active(),
            })
    }

    /// The escape combo of a shortcuts inhibitor was pressed: suspend the focused surface's
    /// inhibitor, or resume it. Called from the `forward_key` filter (the keyboard handle is
    /// locked there).
    pub fn toggle_focused_inhibitor(&mut self) {
        let Some(focus) = self.input_protocols.keyboard_focus.clone() else {
            return;
        };
        let suspended = &mut self.input_protocols.suspended_inhibitors;
        if !suspended.remove(&focus.id()) {
            suspended.insert(focus.id());
        }
        info!(
            suspended = suspended.contains(&focus.id()),
            "keyboard shortcuts inhibitor toggled by escape combo"
        );
        self.refresh_shortcuts_inhibitors();
    }
}

impl KeyboardShortcutsInhibitHandler for PoiseState {
    fn keyboard_shortcuts_inhibit_state(&mut self) -> &mut KeyboardShortcutsInhibitState {
        &mut self.input_protocols.shortcuts_inhibit
    }

    fn new_inhibitor(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        debug!("keyboard shortcuts inhibitor requested");
        self.input_protocols.inhibitors.push(inhibitor);
        self.refresh_shortcuts_inhibitors();
    }

    fn inhibitor_destroyed(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        let surface = inhibitor.wl_surface().clone();
        self.input_protocols
            .inhibitors
            .retain(|i| i.wl_surface() != &surface);
        self.input_protocols
            .suspended_inhibitors
            .remove(&surface.id());
    }
}
