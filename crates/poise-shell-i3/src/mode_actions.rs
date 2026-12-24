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
        let wm = &self.wm;
        let modes = &mut self.mode_stack;
        let mut opened = false;
        let payload = match action {
            InputAction::ToggleOverview => {
                modes.toggle_overview();
                opened = modes.is_overview_active();
                json!({
                    "composition_mode": modes.active_mode_name(),
                    "overview_active": modes.is_overview_active(),
                    "pip_window": modes.clone_preview_window().map(WindowId::raw),
                })
            }
            InputAction::ToggleClonePreview => {
                modes.toggle_clone_preview(wm.focused_window());
                json!({
                    "composition_mode": modes.active_mode_name(),
                    "overview_active": modes.is_overview_active(),
                    "pip_window": modes.clone_preview_window().map(WindowId::raw),
                })
            }
            _ => return None,
        };
        let mut actions = vec![ShellAction::Redraw];
        if opened {
            actions.push(ShellAction::DismissPopups);
        }
        actions.push(ShellAction::Notify(Notice::mode(payload)));
        Some(actions)
    }

    /// What the WM asked of the modes (the `overview` command). Returns whether it was one of those.
    pub fn wm_event(&mut self, event: &WmEvent) -> bool {
        let modes = &mut self.mode_stack;
        match event {
            WmEvent::OverviewToggled => modes.toggle_overview(),
            _ => return false,
        }
        true
    }
}
