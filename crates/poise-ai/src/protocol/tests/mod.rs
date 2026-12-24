mod advanced;
mod core;

use std::collections::BTreeMap;

use poise_math::Rect;
use poise_wm::{AgentAnnotation, WindowId, WmCommand, WmState};

use super::dispatch::window_workspace_name;
use super::*;
use crate::approval::{ApprovalQueue, ApprovalRequest, SetFocusGuardParams};
use crate::audit::AuditJournal;
use crate::focus_guard::{FocusGuard, FocusGuardStatus};
use crate::session::AgentSessionRegistry;
use crate::snapshot::{RuntimeDesktopInfo, SemanticDesktopSnapshot, build_semantic_snapshot};
use crate::virtual_input::{VirtualInputCommand, VirtualInputResult};
use crate::vision::format_dhash64;

pub(super) struct MockBackend {
    pub(super) wm: WmState,
    pub(super) clock_ms: u64,
    pub(super) sessions: AgentSessionRegistry,
    pub(super) audit: AuditJournal,
    pub(super) focus_guard: FocusGuard,
    pub(super) injected_inputs: Vec<(WindowId, VirtualInputCommand)>,
    pub(super) approvals: ApprovalQueue,
    pub(super) approval_events: Vec<(String, ApprovalRequest)>,
}

impl MockBackend {
    pub(super) fn new() -> Self {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let _ = wm.open_window("editor", "nvim");
        let _ = wm.open_window("terminal", "foot");
        Self {
            wm,
            clock_ms: 1_000,
            sessions: AgentSessionRegistry::new(),
            audit: AuditJournal::default(),
            focus_guard: FocusGuard::default(),
            injected_inputs: Vec::new(),
            approvals: ApprovalQueue::default(),
            approval_events: Vec::new(),
        }
    }
}

impl AiControlBackend for MockBackend {
    fn wm(&self) -> &WmState {
        &self.wm
    }

    fn now_ms(&self) -> u64 {
        self.clock_ms
    }

    fn session_registry(&self) -> &AgentSessionRegistry {
        &self.sessions
    }

    fn session_registry_mut(&mut self) -> &mut AgentSessionRegistry {
        &mut self.sessions
    }

    fn audit_journal(&self) -> &AuditJournal {
        &self.audit
    }

    fn audit_journal_mut(&mut self) -> &mut AuditJournal {
        &mut self.audit
    }

    fn focus_guard(&self) -> &FocusGuard {
        &self.focus_guard
    }

    fn snapshot(&mut self) -> SemanticDesktopSnapshot {
        let info = RuntimeDesktopInfo {
            composition_mode: "normal".to_string(),
            now_ms: self.clock_ms,
            pending_approvals: self.approvals.pending_count(),
            focus_guard: self.focus_guard.status(self.clock_ms),
            ..RuntimeDesktopInfo::default()
        };
        build_semantic_snapshot(&self.wm, &info)
    }

    fn capture_window(
        &mut self,
        window_id: WindowId,
        _max_width: Option<u32>,
    ) -> Result<WindowCaptureResult, AiBackendError> {
        if !self.wm.window_to_node.contains_key(&window_id) {
            return Err(AiBackendError::NotFound(format!(
                "window {} not found",
                window_id.raw()
            )));
        }
        Ok(WindowCaptureResult {
            window_id: window_id.raw(),
            width: 4,
            height: 4,
            original_width: 4,
            original_height: 4,
            mime_type: "image/png".to_string(),
            png_base64: crate::base64::encode(b"fake-png"),
            from_frozen_snapshot: false,
            dhash64: format_dhash64(0x0123_4567_89ab_cdef ^ window_id.raw()),
            unchanged: false,
        })
    }

    fn apply_transaction(
        &mut self,
        label: String,
        commands: Vec<WmCommand>,
    ) -> Result<TransactionResult, AiBackendError> {
        let out = self.wm.apply_transaction(label, commands);
        Ok(TransactionResult {
            label: out.label,
            dry_run: false,
            applied_commands: out.applied_commands,
            checkpoint_id: out.checkpoint_id,
            diff: out.diff,
            failures: out.failures.into_iter().map(Into::into).collect(),
        })
    }

    fn undo(&mut self) -> HistoryStepResult {
        match self.wm.undo() {
            Some(step) => HistoryStepResult {
                applied: true,
                action: "undo".to_string(),
                entry: Some(step.entry),
                diff: Some(step.diff),
                undo_depth: self.wm.history.undo_depth(),
                redo_depth: self.wm.history.redo_depth(),
            },
            None => HistoryStepResult {
                applied: false,
                action: "undo".to_string(),
                entry: None,
                diff: None,
                undo_depth: self.wm.history.undo_depth(),
                redo_depth: self.wm.history.redo_depth(),
            },
        }
    }

    fn redo(&mut self) -> HistoryStepResult {
        match self.wm.redo() {
            Some(step) => HistoryStepResult {
                applied: true,
                action: "redo".to_string(),
                entry: Some(step.entry),
                diff: Some(step.diff),
                undo_depth: self.wm.history.undo_depth(),
                redo_depth: self.wm.history.redo_depth(),
            },
            None => HistoryStepResult {
                applied: false,
                action: "redo".to_string(),
                entry: None,
                diff: None,
                undo_depth: self.wm.history.undo_depth(),
                redo_depth: self.wm.history.redo_depth(),
            },
        }
    }

    fn inject_virtual_input(
        &mut self,
        window_id: WindowId,
        command: VirtualInputCommand,
    ) -> Result<VirtualInputResult, AiBackendError> {
        let ws = window_workspace_name(&self.wm, window_id);
        let method = command.method_name().to_string();
        let delivered_events = match &command {
            VirtualInputCommand::SendKey { .. } => 1,
            VirtualInputCommand::TypeText { strokes, .. } => strokes.len(),
            VirtualInputCommand::ClickWindow { .. } => 1,
            VirtualInputCommand::ScrollWindow { .. } => 1,
        };
        self.injected_inputs.push((window_id, command));
        Ok(VirtualInputResult {
            window_id: window_id.raw(),
            workspace: ws,
            method,
            delivered_events,
            target_resources: 1,
            focus_stolen: false,
        })
    }

    fn approval_queue(&self) -> &ApprovalQueue {
        &self.approvals
    }

    fn approval_queue_mut(&mut self) -> &mut ApprovalQueue {
        &mut self.approvals
    }

    fn set_focus_guard(&mut self, params: SetFocusGuardParams) -> FocusGuardStatus {
        self.focus_guard.enabled = params.enabled;
        if let Some(cd) = params.cooldown_ms {
            self.focus_guard.cooldown_ms = cd;
        }
        if let Some(pfw) = params.protect_focused_window {
            self.focus_guard.protect_focused_window = pfw;
        }
        if let Some(ws) = params.protected_workspaces {
            self.focus_guard.set_protected_workspaces(ws);
        }
        self.focus_guard.status(self.clock_ms)
    }

    fn apply_approval_annotations(
        &mut self,
        windows: &[WindowId],
        agent_id: &str,
    ) -> BTreeMap<u64, AgentAnnotation> {
        let mut prev = BTreeMap::new();
        for &win in windows {
            if let Some(existing) = self.wm.window_annotation(win).cloned() {
                let mut next = existing.clone();
                next.badge = Some("APPROVE".to_string());
                next.status = Some("needs_approval".to_string());
                next.owner = Some(agent_id.to_string());
                self.wm.annotate_window(win, next);
                prev.insert(win.raw(), existing);
            }
        }
        prev
    }

    fn restore_approval_annotations(
        &mut self,
        previous: &BTreeMap<u64, AgentAnnotation>,
        exclude_id: &str,
    ) {
        for (&wid, ann) in previous {
            if !self.approvals.has_other_pending_for_window(wid, exclude_id)
                && self.wm.window_to_node.contains_key(&WindowId(wid))
            {
                self.wm.annotate_window(WindowId(wid), ann.clone());
            }
        }
    }

    fn emit_approval_event(&mut self, kind: &str, req: &ApprovalRequest) {
        self.approval_events.push((kind.to_string(), req.clone()));
    }
}
