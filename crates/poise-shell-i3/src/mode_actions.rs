//! What the shell does with the mode bindings and the WM's mode requests: overview and clone
//! preview. Each returns what the engine should do, in order: draw again, then tell the AI
//! clients that the mode changed.

use poise_config::InputAction;
use poise_types::WindowId;
use poise_wm::WmEvent;
use serde_json::json;

use crate::ShellI3;
use crate::pointer::{Notice, ShellAction};

impl ShellI3 {
    /// A mode binding: overview, clone preview. `None` for any other action.
    pub fn mode_action(&mut self, action: &InputAction) -> Option<Vec<ShellAction>> {
        let mut opened = false;
        match action {
            InputAction::ToggleOverview => {
                self.stage.toggle_overview();
                opened = self.stage.overview().is_some();
            }
            InputAction::ToggleClonePreview => {
                self.mode.toggle_clone_preview(self.wm.focused_window());
            }
            _ => return None,
        }
        let payload = json!({
            "composition_mode": self.stage.mode_name(),
            "overview_active": self.stage.overview().is_some(),
            "pip_window": self.mode.clone_preview_window.map(WindowId::raw),
        });
        let mut actions = vec![ShellAction::Redraw];
        if opened {
            actions.push(ShellAction::DismissPopups);
        }
        actions.push(ShellAction::Notify(Notice::mode(payload)));
        Some(actions)
    }

    /// What the WM asked of the modes (the `overview` command). Returns whether it was one of those.
    pub fn wm_event(&mut self, event: &WmEvent) -> bool {
        match event {
            WmEvent::OverviewRequested(open) => {
                let is_open = self.stage.overview().is_some();
                if open.is_none_or(|open| open != is_open) {
                    self.stage.toggle_overview();
                }
            }
            _ => return false,
        }
        true
    }
}
