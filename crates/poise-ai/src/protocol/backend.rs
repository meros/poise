//! Abstract compositor control-plane backend trait implemented by `poise-backend` and mocks.

use std::collections::BTreeMap;

use poise_wm::{AgentAnnotation, WindowId, WmCommand, WmState};
use thiserror::Error;

use super::dto::{
    ERR_CAPTURE_UNAVAILABLE, ERR_INTERNAL, ERR_INVALID_PARAMS, ERR_NOT_FOUND, ERR_SESSION_LOCKED,
    HistoryStepResult, TransactionResult, WindowCaptureDiffResult, WindowCaptureResult,
};
use crate::approval::{ApprovalQueue, ApprovalRequest, SetFocusGuardParams};
use crate::audit::AuditJournal;
use crate::focus_guard::{FocusGuard, FocusGuardStatus};
use crate::session::AgentSessionRegistry;
use crate::snapshot::SemanticDesktopSnapshot;
use crate::virtual_input::{VirtualInputCommand, VirtualInputResult};
use crate::vision::parse_dhash64;

#[derive(Debug, Error)]
pub enum AiBackendError {
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    CaptureUnavailable(String),
    #[error("{0}")]
    InvalidParams(String),
    #[error("{0}")]
    SessionLocked(String),
    #[error("{0}")]
    Internal(String),
}

impl AiBackendError {
    #[must_use]
    pub const fn rpc_code(&self) -> i32 {
        match self {
            Self::NotFound(_) => ERR_NOT_FOUND,
            Self::CaptureUnavailable(_) => ERR_CAPTURE_UNAVAILABLE,
            Self::InvalidParams(_) => ERR_INVALID_PARAMS,
            Self::SessionLocked(_) => ERR_SESSION_LOCKED,
            Self::Internal(_) => ERR_INTERNAL,
        }
    }
}

/// Live compositor adapter implemented by `poise-backend` (and mocked in pure unit tests).
pub trait AiControlBackend {
    fn wm(&self) -> &WmState;

    fn now_ms(&self) -> u64 {
        0
    }

    fn session_registry(&self) -> &AgentSessionRegistry;

    fn session_registry_mut(&mut self) -> &mut AgentSessionRegistry;

    fn audit_journal(&self) -> &AuditJournal;

    fn audit_journal_mut(&mut self) -> &mut AuditJournal;

    fn focus_guard(&self) -> &FocusGuard;

    fn snapshot(&mut self) -> SemanticDesktopSnapshot;

    fn capture_window(
        &mut self,
        window_id: WindowId,
        max_width: Option<u32>,
    ) -> Result<WindowCaptureResult, AiBackendError>;

    /// Session-aware per-window capture supporting `if_changed_since_hash` short-circuiting and
    /// caching the session's last frame for subsequent `capture_window_diff` calls.
    fn capture_window_with_options(
        &mut self,
        _session_id: u64,
        window_id: WindowId,
        max_width: Option<u32>,
        if_changed_since_hash: Option<u64>,
    ) -> Result<WindowCaptureResult, AiBackendError> {
        let mut cap = self.capture_window(window_id, max_width)?;
        if let Some(expected) = if_changed_since_hash
            && let Ok(live) = parse_dhash64(&cap.dhash64)
            && live == expected
        {
            cap.png_base64.clear();
            cap.unchanged = true;
        }
        Ok(cap)
    }

    /// Compare the live buffer of `window_id` against this session's previous capture and return
    /// a structured [`VisualDiff`] plus optional base64 PNG.
    fn capture_window_diff(
        &mut self,
        _session_id: u64,
        window_id: WindowId,
        _max_width: Option<u32>,
        _include_png: bool,
        _tile_size: u32,
    ) -> Result<WindowCaptureDiffResult, AiBackendError> {
        Err(AiBackendError::CaptureUnavailable(format!(
            "visual diff capture unavailable for window {}",
            window_id.raw()
        )))
    }

    /// Return the current live `dhash64` and dimensions `(hash, width, height)` for `window_id` if
    /// readable, allowing `ai.wait_for_visual_change` to short-circuit when `since_hash` already
    /// differs.
    fn current_window_dhash64(&self, _window_id: WindowId) -> Option<(u64, u32, u32)> {
        None
    }

    fn apply_transaction(
        &mut self,
        label: String,
        commands: Vec<WmCommand>,
    ) -> Result<TransactionResult, AiBackendError>;

    fn undo(&mut self) -> HistoryStepResult;

    fn redo(&mut self) -> HistoryStepResult;

    fn inject_virtual_input(
        &mut self,
        window_id: WindowId,
        command: VirtualInputCommand,
    ) -> Result<VirtualInputResult, AiBackendError>;

    /// Read-only access to the compositor-native human-in-the-loop [`ApprovalQueue`].
    fn approval_queue(&self) -> &ApprovalQueue;

    /// Mutable access to the compositor-native human-in-the-loop [`ApprovalQueue`].
    fn approval_queue_mut(&mut self) -> &mut ApprovalQueue;

    /// Configure the Human-Priority Focus Guard (`ai.set_focus_guard`).
    fn set_focus_guard(&mut self, params: SetFocusGuardParams) -> FocusGuardStatus;

    /// Apply a temporary `needs_approval` annotation onto `windows` (activating the warm amber
    /// Oklch halo) and return their previous annotations for restoration upon resolution.
    fn apply_approval_annotations(
        &mut self,
        windows: &[WindowId],
        agent_id: &str,
    ) -> BTreeMap<u64, AgentAnnotation>;

    /// Restore previous annotations saved when an approval request was enqueued (unless another
    /// pending approval request still targets the same window).
    fn restore_approval_annotations(
        &mut self,
        previous: &BTreeMap<u64, AgentAnnotation>,
        exclude_id: &str,
    );

    /// Emit a structured `approval.requested` or `approval.resolved` event on `POISE_AI_SOCK`.
    fn emit_approval_event(&mut self, kind: &str, req: &ApprovalRequest);
}
