//! Abstract compositor control-plane backend trait implemented by `poise-backend` and mocks.

use std::collections::BTreeMap;

use poise_wm::{AgentAnnotation, LayoutDiff, WindowId, WmCommand, WmRollbackToken, WmState};
use thiserror::Error;

use super::dto::{
    AgentHudResult, ConfigImportResult, ERR_CAPTURE_UNAVAILABLE, ERR_INTERNAL, ERR_INVALID_PARAMS,
    ERR_NOT_FOUND, ERR_SESSION_LOCKED, HistoryStepResult, LayoutPreviewResult, ModeToggleResult,
    PeekWorkspaceResult, PreviewCancelResult, PreviewCommitResult, TransactionResult,
    WindowCaptureDiffResult, WindowCaptureResult,
};
use crate::approval::{ApprovalQueue, ApprovalRequest, SetFocusGuardParams};
use crate::audit::AuditJournal;
use crate::config_bundle::AiStateBundle;
use crate::focus_guard::{FocusGuard, FocusGuardStatus};
use crate::handoff::{AgentHandoffStore, HandoffPacket};
use crate::intent::CommandPaletteResult;
use crate::overlay::{
    ClearCalloutsResult, OverlaySnapshot, OverlayState, SetCalloutsResult, SetSpotlightResult,
    SpatialCallout, SpotlightConfig, WalkthroughDirection, WalkthroughGuide, WalkthroughResult,
};
use crate::profile::{DesktopProfile, ProfileStore};
use crate::rules::{SemanticRule, SemanticRuleEngine};
use crate::session::AgentSessionRegistry;
use crate::snapshot::SemanticDesktopSnapshot;
use crate::telemetry::TelemetryCollector;
use crate::timeline::{TimelineRecorder, TimelineRestoreResult, TimelineScrubResult};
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

    fn timeline(&self) -> &TimelineRecorder;

    fn timeline_mut(&mut self) -> &mut TimelineRecorder;

    fn telemetry(&self) -> &TelemetryCollector;

    fn telemetry_mut(&mut self) -> &mut TelemetryCollector;

    fn profiles(&self) -> &ProfileStore;

    fn semantic_rules(&self) -> &SemanticRuleEngine;

    fn focus_guard(&self) -> &FocusGuard;

    /// Optional hook letting the backend attribute downstream WM/timeline transitions to the
    /// currently executing AI session's `agent_id`.
    fn set_active_actor(&mut self, _actor: Option<String>) {}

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

    fn toggle_overview(&mut self, enabled: Option<bool>) -> ModeToggleResult;

    fn toggle_pip(
        &mut self,
        window_id: Option<WindowId>,
    ) -> Result<ModeToggleResult, AiBackendError>;

    fn peek_workspace(
        &mut self,
        workspace: Option<String>,
        style: Option<String>,
    ) -> Result<PeekWorkspaceResult, AiBackendError>;

    fn preview_layout(
        &mut self,
        label: String,
        commands: Vec<WmCommand>,
        diff: LayoutDiff,
    ) -> Result<LayoutPreviewResult, AiBackendError>;

    fn commit_preview(&mut self) -> Result<PreviewCommitResult, AiBackendError>;

    fn cancel_preview(&mut self) -> PreviewCancelResult;

    fn inject_virtual_input(
        &mut self,
        window_id: WindowId,
        command: VirtualInputCommand,
    ) -> Result<VirtualInputResult, AiBackendError>;

    fn capture_rollback_token(&self) -> WmRollbackToken {
        self.wm().capture_rollback_token()
    }

    fn restore_rollback_token(&mut self, token: WmRollbackToken, label: String);

    fn save_profile(
        &mut self,
        name: String,
        description: Option<String>,
        workspace: Option<String>,
    ) -> Result<DesktopProfile, AiBackendError>;

    fn delete_profile(&mut self, name: String) -> Result<DesktopProfile, AiBackendError>;

    fn toggle_agent_hud(&mut self, enabled: Option<bool>) -> AgentHudResult;

    fn next_rule_id(&mut self) -> String;

    fn add_rule(&mut self, rule: SemanticRule) -> Result<SemanticRule, AiBackendError>;

    fn remove_rule(&mut self, id: String) -> Result<SemanticRule, AiBackendError>;

    fn import_config(
        &mut self,
        bundle: AiStateBundle,
        replace: bool,
    ) -> Result<ConfigImportResult, AiBackendError>;

    /// Restore a historical timeline keyframe by `seq` (supporting `dry_run` and non-destructive
    /// Ghost Layout Preview Mode via `preview: true`, or atomic undoable restore).
    fn restore_timeline_keyframe(
        &mut self,
        seq: u64,
        actor: &str,
        dry_run: bool,
        preview: bool,
    ) -> Result<TimelineRestoreResult, AiBackendError>;

    /// Toggle or enter/exit non-destructive Interactive Timeline Scrubbing Mode (`TimelineScrubMode`).
    fn scrub_timeline(
        &mut self,
        enabled: Option<bool>,
        seq: Option<u64>,
    ) -> Result<TimelineScrubResult, AiBackendError>;

    /// Toggle or enter/exit non-destructive Liquid Glass Command Palette Mode (`CommandPaletteMode`).
    fn toggle_command_palette(
        &mut self,
        enabled: Option<bool>,
        initial_query: Option<String>,
    ) -> CommandPaletteResult;

    /// Read-only access to the active spatial overlay state (callouts, spotlight, walkthrough).
    fn overlay_state(&self) -> &OverlayState;

    /// Upsert or replace active spatial visual callouts (`ai.set_callouts`).
    fn set_callouts(
        &mut self,
        callouts: Vec<SpatialCallout>,
        replace: bool,
    ) -> Result<SetCalloutsResult, AiBackendError>;

    /// Clear active spatial callouts globally or filtered by window/ids (`ai.clear_callouts`).
    fn clear_callouts(
        &mut self,
        window_id: Option<WindowId>,
        ids: Option<Vec<String>>,
    ) -> Result<ClearCalloutsResult, AiBackendError>;

    /// Return the current projected overlay snapshot (`ai.list_overlays`).
    fn list_overlays(&mut self) -> OverlaySnapshot;

    /// Configure Spotlight Focus Dimming (`ai.set_spotlight`).
    fn set_spotlight(
        &mut self,
        spotlight: SpotlightConfig,
    ) -> Result<SetSpotlightResult, AiBackendError>;

    /// Start a multi-step guided walkthrough (`ai.start_walkthrough`).
    fn start_walkthrough(
        &mut self,
        guide: WalkthroughGuide,
    ) -> Result<WalkthroughResult, AiBackendError>;

    /// Step the active guided walkthrough (`ai.step_walkthrough`).
    fn step_walkthrough(
        &mut self,
        direction: WalkthroughDirection,
        index: Option<usize>,
    ) -> Result<WalkthroughResult, AiBackendError>;

    /// Stop the active guided walkthrough and clear its overlays (`ai.stop_walkthrough`).
    fn stop_walkthrough(&mut self) -> WalkthroughResult;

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

    /// Read-only access to the bounded multi-agent [`AgentHandoffStore`].
    fn handoff_store(&self) -> &AgentHandoffStore;

    /// Mutable access to the bounded multi-agent [`AgentHandoffStore`].
    fn handoff_store_mut(&mut self) -> &mut AgentHandoffStore;

    /// Emit a structured `handoff.created`, `handoff.claimed`, `handoff.completed`, or
    /// `handoff.cancelled` event on `POISE_AI_SOCK`.
    fn emit_handoff_event(&mut self, kind: &str, packet: &HandoffPacket);
}
