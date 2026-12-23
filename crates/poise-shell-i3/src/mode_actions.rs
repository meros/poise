//! What the shell does with the mode bindings and the WM's mode requests: overview, agent HUD,
//! peek, clone preview and the layout preview. Each returns what the engine should do, in
//! order: draw again, then tell the AI clients that the mode changed.

use poise_config::{AgentPeekStyle, InputAction};
use poise_types::WindowId;
use poise_wm::WmEvent;
use serde_json::json;

use crate::ShellI3;
use crate::mode::LayoutPreviewMode;
use crate::pointer::{Notice, ShellAction};

impl ShellI3 {
    /// A mode binding: overview, agent HUD, peek, clone preview. `None` for any other action.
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
                    "agent_hud_active": modes.is_agent_hud_active(),
                    "pip_window": modes.clone_preview_window().map(WindowId::raw),
                    "peek_workspace": modes.peek_workspace(),
                })
            }
            InputAction::ToggleAgentHud => {
                modes.toggle_agent_hud();
                self.sync_agent_hud();
                let modes = &self.mode_stack;
                json!({
                    "composition_mode": modes.active_mode_name(),
                    "overview_active": modes.is_overview_active(),
                    "agent_hud_active": modes.is_agent_hud_active(),
                    "pip_window": modes.clone_preview_window().map(WindowId::raw),
                    "peek_workspace": modes.peek_workspace(),
                    "pending_approvals": self.ai.pending_approvals(),
                    "focus_guard_active": self.ai.focus_guard_enabled(),
                })
            }
            InputAction::PeekWorkspace { workspace, style } => {
                if let Some(ws) = workspace {
                    if wm.find_workspace_by_name(ws).is_some() {
                        modes.set_agent_peek(Some(ws.clone()), *style);
                    }
                } else {
                    modes.clear_agent_peek();
                }
                json!({
                    "composition_mode": modes.active_mode_name(),
                    "peek_workspace": modes.peek_workspace(),
                    "peek_style": modes.peek_style().map(|s| s.as_str()),
                    "peek_active": modes.peek_workspace().is_some(),
                })
            }
            InputAction::ToggleClonePreview => {
                modes.toggle_clone_preview(wm.focused_window());
                json!({
                    "composition_mode": modes.active_mode_name(),
                    "overview_active": modes.is_overview_active(),
                    "pip_window": modes.clone_preview_window().map(WindowId::raw),
                    "peek_workspace": modes.peek_workspace(),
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

    /// Keep an open agent HUD in step with the live approvals and the focus guard.
    pub fn sync_agent_hud(&mut self) {
        let pending = self.ai.pending_approvals();
        let guard = self.ai.focus_guard_enabled();
        if let Some(hud) = self.mode_stack.active_agent_hud_mut() {
            hud.pending_approvals = pending;
            hud.focus_guard_active = guard;
        }
    }

    /// What the WM asked of the modes (`overview`, `hud`, `peek` commands) or ended for them (a
    /// workspace that a peek shows is gone). Returns whether it was one of those.
    pub fn wm_event(&mut self, event: &WmEvent) -> bool {
        let modes = &mut self.mode_stack;
        match event {
            WmEvent::OverviewToggled => modes.toggle_overview(),
            WmEvent::AgentHudToggled => modes.toggle_agent_hud(),
            WmEvent::AgentPeekRequested { workspace } => {
                modes.set_agent_peek(Some(workspace.clone()), AgentPeekStyle::Pip);
            }
            WmEvent::WorkspaceDestroyed { name, .. } => {
                if modes.peek_workspace() == Some(name.as_str()) {
                    modes.clear_agent_peek();
                }
            }
            _ => return false,
        }
        true
    }

    /// Show `preview` as a ghost layout, without changing the WM.
    pub fn enter_layout_preview(&mut self, preview: LayoutPreviewMode) -> Vec<ShellAction> {
        let label = preview.label.clone();
        let restore_seq = preview.restore_seq;
        self.mode_stack.enter_layout_preview(preview);
        let mut payload = json!({
            "action": "enter_preview",
            "composition_mode": self.mode_stack.active_mode_name(),
            "preview_active": true,
            "preview_label": label,
        });
        if let Some(seq) = restore_seq {
            payload["restore_seq"] = json!(seq);
        }
        vec![
            ShellAction::Redraw,
            ShellAction::Notify(Notice::mode(payload)),
        ]
    }

    /// Drop the layout preview, with no change to the WM. Its label, and what the engine does.
    pub fn cancel_layout_preview(&mut self) -> Option<(String, Vec<ShellAction>)> {
        let preview = self.mode_stack.cancel_layout_preview()?;
        let payload = json!({
            "action": "cancel_preview",
            "composition_mode": self.mode_stack.active_mode_name(),
            "preview_active": false,
            "preview_label": preview.label,
        });
        Some((
            preview.label,
            vec![
                ShellAction::Redraw,
                ShellAction::Notify(Notice::mode(payload)),
            ],
        ))
    }
}
