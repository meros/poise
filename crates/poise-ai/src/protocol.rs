//! Typed newline-delimited JSON-RPC 2.0 control protocol for `POISE_AI_SOCK`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use poise_math::{Rect, Size};
use poise_wm::{
    AgentAnnotation, DesktopProfile, FocusGuardStatus, FocusGuardVerdict, FocusPolicy,
    HistoryEntrySummary, LayoutDiff, PaneConstraint, PaneRole, ProfileError, RuleAction,
    RuleMatcher, SemanticRule, SolvedLayout, WindowId, WmCommand, WmRollbackToken, WmState,
    parse_sway_commands, solve_spatial_constraints,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;

use crate::approval::{
    ApprovalListResult, ApprovalQueue, ApprovalQueuedResult, ApprovalRequest,
    ApprovalResolveResult, ApprovalStatus, ApproveRequestParams, ListApprovalsParams,
    RejectRequestParams, SetFocusGuardParams,
};
use crate::audit::{AuditJournal, AuditLogResult, AuditOutcome, AuditQueryParams};
use crate::capabilities::{AgentCapabilities, Capability};
use crate::config_bundle::{AiStateBundle, ConfigFormat};
use crate::events::{
    AI_EVENT_NOTIFICATION_METHOD, AiEvent, EventFilter, EventTopic, JsonRpcNotification,
    SubscribeParams, SubscribeResult, WaitForEventParams, WaitForWindowParams, WaitResult,
};
use crate::handoff::{
    AgentHandoffStore, ClaimHandoffParams, CompleteHandoffParams, CreateHandoffParams,
    HandoffError, HandoffListResult, HandoffPacket, HandoffState, ListHandoffsParams,
};
use crate::intent::{
    CommandPaletteResult, CompileIntentParams, CompileIntentResult, IntentAction,
    IntentCompileError, compile_intent_with_profiles,
};
use crate::overlay::{
    ClearCalloutsParams, ClearCalloutsResult, OverlaySnapshot, OverlayState, SetCalloutsParams,
    SetCalloutsResult, SetSpotlightParams, SetSpotlightResult, SpatialCallout, SpotlightConfig,
    StartWalkthroughParams, StepWalkthroughParams, WalkthroughDirection, WalkthroughGuide,
    WalkthroughResult,
};
use crate::recipe::{
    ArrangeWorkspaceSpec, RecipeError, RecipeParams, WorkspaceRecipe, compile_arrange_workspace,
    compile_recipe,
};
use crate::session::{
    AgentRolePreset, AgentSessionRegistry, AuthenticateResult, ListSessionsResult,
    MintedTokenResult, RevokeTokenResult, RolePresetSummary, SessionIdentity,
};
use crate::snapshot::{
    HistorySummary, SemanticDesktopSnapshot, SemanticWindow, build_history_summary,
};
use crate::telemetry::{DesktopTelemetrySnapshot, TelemetryCollector};
use crate::timeline::{
    TimelineDiffParams, TimelineDiffResult, TimelineError, TimelineListParams, TimelineListResult,
    TimelineMarkParams, TimelineMarkResult, TimelineRecorder, TimelineRestoreParams,
    TimelineRestoreResult, TimelineScrubParams, TimelineScrubResult,
};
use crate::virtual_input::{
    ClickWindowParams, KeyAction, KeyStroke, PointerAction, ScrollWindowParams, SendKeyParams,
    TypeTextParams, VirtualInputCommand, VirtualInputResult, VirtualModifiers,
    VirtualPointerButton, encode_text_to_keystrokes, parse_key_name,
};
use crate::vision::{
    DEFAULT_DIFF_TILE_SIZE, VisualDiff, dhash_hamming_distance, format_dhash64, parse_dhash64,
};
use crate::workflow::{
    WorkflowPlan, WorkflowPreflightError, WorkflowRunReport, execute_workflow,
    validate_workflow_preflight,
};

pub const JSONRPC_VERSION: &str = "2.0";

/// Live `POISE_AI_SOCK` protocol version reported by `poise.hello` and `ai.describe_capabilities`.
pub const AI_PROTOCOL_VERSION: &str = "0.5.0";

pub const ERR_PARSE: i32 = -32700;
pub const ERR_INVALID_REQUEST: i32 = -32600;
pub const ERR_METHOD_NOT_FOUND: i32 = -32601;
pub const ERR_INVALID_PARAMS: i32 = -32602;
pub const ERR_INTERNAL: i32 = -32603;
pub const ERR_PERMISSION_DENIED: i32 = -32001;
pub const ERR_NOT_FOUND: i32 = -32002;
pub const ERR_CAPTURE_UNAVAILABLE: i32 = -32003;

/// JSON-RPC 2.0 request envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcRequest {
    pub jsonrpc: String,
    #[serde(default)]
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

/// JSON-RPC 2.0 error object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcError {
    pub code: i32,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// JSON-RPC 2.0 response envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: String,
    pub id: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

impl JsonRpcResponse {
    #[must_use]
    pub fn ok(id: Value, result: Value) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id,
            result: Some(result),
            error: None,
        }
    }

    #[must_use]
    pub fn err(id: Value, code: i32, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id,
            result: None,
            error: Some(JsonRpcError {
                code,
                message: message.into(),
                data: None,
            }),
        }
    }
}

/// Captured per-window PNG payload (and perceptual `dhash64`) returned by `poise.capture_window`
/// / `ai.capture_window`.
///
/// When `if_changed_since_hash` matches the live buffer's `dhash64`, `unchanged` is `true` and
/// `png_base64` is omitted (`""`) to save bandwidth and Vision-LLM tokens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowCaptureResult {
    pub window_id: u64,
    pub width: u32,
    pub height: u32,
    pub original_width: u32,
    pub original_height: u32,
    pub mime_type: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub png_base64: String,
    pub from_frozen_snapshot: bool,
    #[serde(default)]
    pub dhash64: String,
    #[serde(default)]
    pub unchanged: bool,
}

/// Result of `ai.capture_window_diff`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowCaptureDiffResult {
    pub window_id: u64,
    pub width: u32,
    pub height: u32,
    pub original_width: u32,
    pub original_height: u32,
    pub from_frozen_snapshot: bool,
    pub has_previous: bool,
    pub unchanged: bool,
    pub dhash64: String,
    pub diff: VisualDiff,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub png_base64: Option<String>,
}

/// Result of `ai.wait_for_visual_change`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VisualChangeWaitResult {
    pub window_id: u64,
    pub changed: bool,
    pub timed_out: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dhash64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<VisualDiff>,
}

/// Result of `ai.add_rule`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleAddResult {
    pub rule: SemanticRule,
}

/// Result of `ai.remove_rule`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleRemoveResult {
    pub id: String,
    pub removed: bool,
}

/// Result of `ai.list_rules` and `poise://desktop/rules`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleListResult {
    pub count: usize,
    pub rules: Vec<SemanticRule>,
}

/// Result of `ai.export_config`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigExportResult {
    pub format: ConfigFormat,
    pub profile_count: usize,
    pub rule_count: usize,
    pub bundle: AiStateBundle,
    pub encoded: String,
}

/// Result of `ai.import_config`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigImportResult {
    pub replaced: bool,
    pub imported_profiles: usize,
    pub imported_rules: usize,
    pub total_profiles: usize,
    pub total_rules: usize,
}

/// Result of a transactional command execution or dry-run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransactionResult {
    pub label: String,
    pub dry_run: bool,
    pub applied_commands: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_id: Option<u64>,
    pub diff: LayoutDiff,
    /// Commands that had no effect, and why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<CommandFailure>,
}

/// A command of a transaction that could not be carried out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandFailure {
    /// Place in the list of commands, from 0.
    pub index: usize,
    pub error: String,
}

impl From<(usize, String)> for CommandFailure {
    fn from((index, error): (usize, String)) -> Self {
        Self { index, error }
    }
}

/// Result of `poise.apply_recipe`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecipeApplyResult {
    pub recipe: String,
    pub summary: String,
    pub dry_run: bool,
    pub applied_commands: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pip_window: Option<u64>,
    pub diff: LayoutDiff,
}

/// Result of `poise.undo` or `poise.redo`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryStepResult {
    pub applied: bool,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<HistoryEntrySummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<LayoutDiff>,
    pub undo_depth: usize,
    pub redo_depth: usize,
}

/// Result of `poise.annotate_window`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnnotateResult {
    pub window_id: u64,
    pub annotations: AgentAnnotation,
}

/// Result of `poise.toggle_overview` / `poise.toggle_pip`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModeToggleResult {
    pub composition_mode: String,
    pub overview_active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pip_window: Option<u64>,
}

/// Result of `poise.hello`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloResult {
    pub protocol_version: String,
    pub capabilities: AgentCapabilities,
}

/// Result of `ai.describe_capabilities` for live agent self-discovery and diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DescribeCapabilitiesResult {
    pub protocol_version: String,
    pub mcp_protocol_version: String,
    pub server_version: String,
    pub agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<AgentRolePreset>,
    pub is_admin: bool,
    pub capabilities: AgentCapabilities,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_workspaces: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub require_approval_for: Vec<Capability>,
    pub focus_guard: FocusGuardStatus,
    pub pending_approvals: usize,
    pub open_handoffs: usize,
    pub claimed_handoffs: usize,
    pub role_presets: Vec<RolePresetSummary>,
    pub profiles: Vec<String>,
    pub recipes: Vec<String>,
    pub mcp_tool_count: usize,
    pub mcp_resource_count: usize,
}

/// Result of `ai.create_agent_workspace`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentWorkspaceResult {
    pub workspace_id: u64,
    pub name: String,
    pub owner: String,
    pub logical_size: Size,
    pub kind: String,
}

/// Result of `ai.destroy_agent_workspace`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DestroyWorkspaceResult {
    pub name: String,
    pub destroyed: bool,
}

/// Result of `ai.peek_workspace`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeekWorkspaceResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<String>,
    pub active: bool,
    pub composition_mode: String,
}

/// Result of `ai.preview_layout` entering non-destructive Ghost Layout Preview Mode.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayoutPreviewResult {
    pub active: bool,
    pub label: String,
    pub composition_mode: String,
    pub command_count: usize,
    pub diff: LayoutDiff,
}

/// Result of `ai.commit_preview` atomically applying the active ghost layout preview.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PreviewCommitResult {
    pub committed: bool,
    pub composition_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub applied_commands: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<LayoutDiff>,
}

/// Result of `ai.cancel_preview` dismissing the active ghost layout preview without mutation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewCancelResult {
    pub cancelled: bool,
    pub composition_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// Request parameters for `ai.solve_layout`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SolveLayoutParams {
    #[serde(default)]
    pub workspace: Option<String>,
    #[serde(default)]
    pub constraints: Vec<PaneConstraint>,
    #[serde(default)]
    pub gap: Option<f32>,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub preview: bool,
    #[serde(default)]
    pub label: Option<String>,
}

/// Result of `ai.solve_layout`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SolveLayoutResult {
    pub workspace: String,
    pub label: String,
    pub dry_run: bool,
    pub preview: bool,
    pub solved: SolvedLayout,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_id: Option<u64>,
    pub diff: LayoutDiff,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub composition_mode: Option<String>,
}

/// Result of `ai.list_profiles` and `poise://desktop/profiles`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProfileListResult {
    pub count: usize,
    pub profiles: Vec<DesktopProfile>,
}

/// Result of `ai.save_profile`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProfileSaveResult {
    pub profile: DesktopProfile,
}

/// Result of `ai.delete_profile`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileDeleteResult {
    pub name: String,
    pub deleted: bool,
}

/// Result of `ai.apply_profile`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProfileApplyResult {
    pub profile: String,
    pub workspace: String,
    pub summary: String,
    pub dry_run: bool,
    pub preview: bool,
    pub applied_commands: usize,
    pub matched_windows: Vec<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peek_workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub composition_mode: Option<String>,
    pub diff: LayoutDiff,
}

/// Summary of one live agent card displayed inside the Liquid Glass Agent Command Deck HUD.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentHudCardSummary {
    pub workspace: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    pub kind: String,
    pub status: String,
    pub window_ids: Vec<u64>,
    pub selected: bool,
}

/// Result of `ai.toggle_agent_hud`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentHudResult {
    pub active: bool,
    pub composition_mode: String,
    pub card_count: usize,
    pub selected_index: usize,
    pub cards: Vec<AgentHudCardSummary>,
    #[serde(default)]
    pub pending_approvals: usize,
    #[serde(default)]
    pub focus_guard_active: bool,
}

/// Session-aware dispatch outcome returned by [`dispatch_session_rpc_line`].
#[derive(Debug, Clone, PartialEq)]
pub enum SessionRpcOutcome {
    /// Immediate JSON-RPC response ready to transmit.
    Reply(JsonRpcResponse),
    /// Notification with no response.
    NoReply,
    /// Client updated active event topic subscriptions.
    Subscribed {
        topics: BTreeSet<EventTopic>,
        reply: JsonRpcResponse,
    },
    /// Client removed some or all (`None`) topic subscriptions.
    Unsubscribed {
        topics: Option<BTreeSet<EventTopic>>,
        reply: JsonRpcResponse,
    },
    /// Client armed a bounded server-side wait trigger (reply once matched or timed out).
    ArmWait {
        id: Value,
        is_window_wait: bool,
        filter: EventFilter,
        timeout_ms: u64,
    },
    /// Client armed a zero-polling visual-change trigger inside the compositor commit loop.
    ArmVisualWait {
        id: Value,
        window_id: WindowId,
        since_hash: Option<u64>,
        min_change_ratio: Option<f32>,
        tile_size: u32,
        timeout_ms: u64,
    },
}

#[derive(Debug, Error)]
pub enum AiBackendError {
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    CaptureUnavailable(String),
    #[error("{0}")]
    InvalidParams(String),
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

#[derive(Debug, Deserialize)]
struct HelloParams {
    #[serde(default)]
    capabilities: Option<AgentCapabilities>,
}

#[derive(Debug, Default, Deserialize)]
struct ListWindowsParams {
    #[serde(default)]
    workspace: Option<String>,
    #[serde(default)]
    app_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CaptureWindowParams {
    window_id: u64,
    #[serde(default)]
    max_width: Option<u32>,
    #[serde(default)]
    if_changed_since_hash: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CaptureWindowDiffParams {
    window_id: u64,
    #[serde(default)]
    max_width: Option<u32>,
    #[serde(default)]
    include_png: Option<bool>,
    #[serde(default)]
    tile_size: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct WaitForVisualChangeParams {
    window_id: u64,
    #[serde(default)]
    since_hash: Option<String>,
    #[serde(default)]
    min_change_ratio: Option<f32>,
    #[serde(default)]
    tile_size: Option<u32>,
    #[serde(default)]
    timeout_ms: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
struct AddRuleParams {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    matcher: Option<RuleMatcher>,
    #[serde(default)]
    action: Option<RuleAction>,
    #[serde(default)]
    priority: i32,
    // Optional ergonomic top-level aliases when `matcher` / `action` are omitted.
    #[serde(default)]
    app_id_glob: Option<String>,
    #[serde(default)]
    title_contains: Option<String>,
    #[serde(default)]
    initial_only: bool,
    #[serde(default)]
    assign_workspace: Option<String>,
    #[serde(default)]
    auto_create_agent_workspace: bool,
    #[serde(default)]
    floating: Option<bool>,
    #[serde(default)]
    mark: Option<String>,
    #[serde(default)]
    annotation: Option<AgentAnnotation>,
    #[serde(default)]
    focus_policy: Option<FocusPolicy>,
}

impl AddRuleParams {
    fn into_rule(self, fallback_id: impl FnOnce() -> String) -> SemanticRule {
        let id = self
            .id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(fallback_id);
        let matcher = self.matcher.unwrap_or(RuleMatcher {
            app_id_glob: self.app_id_glob,
            title_contains: self.title_contains,
            initial_only: self.initial_only,
        });
        let action = self.action.unwrap_or(RuleAction {
            assign_workspace: self.assign_workspace,
            auto_create_agent_workspace: self.auto_create_agent_workspace,
            floating: self.floating,
            mark: self.mark,
            annotation: self.annotation,
            focus_policy: self.focus_policy.unwrap_or_default(),
        });
        SemanticRule {
            id,
            description: self.description,
            matcher,
            action,
            priority: self.priority,
        }
    }
}

#[derive(Debug, Deserialize)]
struct RemoveRuleParams {
    id: String,
}

#[derive(Debug, Default, Deserialize)]
struct ExportConfigParams {
    #[serde(default)]
    format: Option<String>,
    #[serde(default)]
    include_builtin_profiles: bool,
}

#[derive(Debug, Default, Deserialize)]
struct ImportConfigParams {
    #[serde(default)]
    bundle: Option<AiStateBundle>,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    format: Option<String>,
    #[serde(default)]
    replace: bool,
}

#[derive(Debug, Deserialize)]
struct FocusWindowParams {
    window_id: u64,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum CommandInput {
    Single(String),
    List(Vec<String>),
}

#[derive(Debug, Deserialize)]
struct RunCommandsParams {
    commands: CommandInput,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    dry_run: bool,
}

#[derive(Debug, Deserialize)]
struct AnnotateWindowParams {
    window_id: u64,
    #[serde(default)]
    badge: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    owner: Option<String>,
    #[serde(default)]
    tags: Option<BTreeMap<String, String>>,
    #[serde(default)]
    clear: bool,
}

#[derive(Debug, Default, Deserialize)]
struct ToggleOverviewParams {
    #[serde(default)]
    enabled: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
struct TogglePipParams {
    #[serde(default)]
    window_id: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct CreateAgentWorkspaceParams {
    name: String,
    #[serde(default = "default_agent_owner")]
    owner: String,
    #[serde(default = "default_agent_width")]
    width: f32,
    #[serde(default = "default_agent_height")]
    height: f32,
}

fn default_agent_owner() -> String {
    "agent".to_string()
}

const fn default_agent_width() -> f32 {
    1280.0
}

const fn default_agent_height() -> f32 {
    720.0
}

#[derive(Debug, Deserialize)]
struct DestroyAgentWorkspaceParams {
    name: String,
}

#[derive(Debug, Deserialize)]
struct MoveWindowToWorkspaceParams {
    window_id: u64,
    workspace: String,
}

#[derive(Debug, Default, Deserialize)]
struct PeekWorkspaceParams {
    #[serde(default)]
    workspace: Option<String>,
    #[serde(default)]
    style: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct PreviewLayoutParams {
    #[serde(default)]
    commands: Option<CommandInput>,
    #[serde(default)]
    recipe: Option<String>,
    #[serde(default)]
    target_window: Option<u64>,
    #[serde(default)]
    arrange: Option<ArrangeWorkspaceSpec>,
    #[serde(default)]
    workspace: Option<String>,
    #[serde(default)]
    layout: Option<String>,
    #[serde(default)]
    engine: Option<String>,
    #[serde(default)]
    windows: Vec<u64>,
    #[serde(default)]
    focus_window: Option<u64>,
    #[serde(default)]
    inner_gap: Option<f32>,
    #[serde(default)]
    outer_gap: Option<f32>,
    #[serde(default)]
    label: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MintTokenParams {
    agent_id: String,
    #[serde(default)]
    preset: Option<String>,
    #[serde(default)]
    capabilities: Option<AgentCapabilities>,
    #[serde(default)]
    allowed_workspaces: Option<Vec<String>>,
    #[serde(default)]
    ttl_ms: Option<u64>,
    #[serde(default)]
    inject_input: Option<bool>,
    #[serde(default)]
    require_approval_for: Option<Vec<Capability>>,
}

#[derive(Debug, Deserialize)]
struct AuthenticateParams {
    token: String,
}

#[derive(Debug, Deserialize)]
struct RevokeTokenParams {
    token_id: String,
}

#[derive(Debug, Deserialize)]
struct SaveProfileParams {
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    workspace: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ApplyProfileParams {
    name: String,
    #[serde(default)]
    workspace: Option<String>,
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    preview: bool,
}

#[derive(Debug, Deserialize)]
struct DeleteProfileParams {
    name: String,
}

#[derive(Debug, Default, Deserialize)]
struct ToggleAgentHudParams {
    #[serde(default)]
    enabled: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
struct ToggleCommandPaletteParams {
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    initial_query: Option<String>,
}

fn require_cap(
    id: &Value,
    caps: &AgentCapabilities,
    cap: Capability,
) -> Result<(), Box<JsonRpcResponse>> {
    caps.require(cap)
        .map_err(|msg| Box::new(JsonRpcResponse::err(id.clone(), ERR_PERMISSION_DENIED, msg)))
}

fn require_workspace_scope(
    id: &Value,
    caps: &AgentCapabilities,
    workspace: &str,
) -> Result<(), Box<JsonRpcResponse>> {
    caps.require_workspace(workspace)
        .map_err(|msg| Box::new(JsonRpcResponse::err(id.clone(), ERR_PERMISSION_DENIED, msg)))
}

fn window_workspace_name(wm: &WmState, win: WindowId) -> Option<String> {
    let ws_id = wm.window_workspace(win)?;
    wm.workspaces.get(&ws_id).map(|w| w.name.clone())
}

fn require_window_in_scope(
    id: &Value,
    caps: &AgentCapabilities,
    wm: &WmState,
    win: WindowId,
) -> Result<(), Box<JsonRpcResponse>> {
    if caps.allowed_workspaces.is_none() {
        return Ok(());
    }
    if let Some(ws_name) = window_workspace_name(wm, win) {
        require_workspace_scope(id, caps, &ws_name)?;
    }
    Ok(())
}

fn check_commands_workspace_scope(
    id: &Value,
    caps: &AgentCapabilities,
    wm: &WmState,
    commands: &[WmCommand],
) -> Result<(), Box<JsonRpcResponse>> {
    if caps.allowed_workspaces.is_none() {
        return Ok(());
    }
    for mut cmd in commands {
        let mut selected = false;
        while let WmCommand::WithCriteria { inner, .. } = cmd {
            (cmd, selected) = (inner.as_ref(), true);
        }
        match cmd {
            WmCommand::FocusWorkspace(ws)
            | WmCommand::FocusWorkspaceNumber(ws)
            | WmCommand::MoveToWorkspace(ws)
            | WmCommand::MoveToWorkspaceNumber(ws)
            | WmCommand::CreateAgentWorkspace { name: ws, .. }
            | WmCommand::DestroyAgentWorkspace { name: ws } => {
                require_workspace_scope(id, caps, ws)?;
            }
            WmCommand::AssignWindowToWorkspace { window, workspace } => {
                require_window_in_scope(id, caps, wm, *window)?;
                require_workspace_scope(id, caps, workspace)?;
            }
            WmCommand::ApplySolvedLayout { workspace, layout } => {
                require_workspace_scope(id, caps, workspace)?;
                for pane in &layout.placements {
                    require_window_in_scope(id, caps, wm, pane.window_id)?;
                }
            }
            WmCommand::FocusWindow(win)
            | WmCommand::CloseWindow(win)
            | WmCommand::AnnotateWindow { window: win, .. } => {
                require_window_in_scope(id, caps, wm, *win)?;
            }
            WmCommand::RenameWorkspace {
                old,
                old_is_number,
                new,
            } => {
                let numbered = old
                    .as_deref()
                    .filter(|_| *old_is_number)
                    .and_then(poise_wm::parse_workspace_num)
                    .and_then(|n| wm.workspaces.values().find(|w| w.num == Some(n)))
                    .map(|w| &w.name);
                if let Some(old_name) = numbered.or(old.as_ref()) {
                    require_workspace_scope(id, caps, old_name)?;
                } else if let Some(active) = wm
                    .active_workspace_id()
                    .and_then(|wid| wm.workspaces.get(&wid))
                {
                    require_workspace_scope(id, caps, &active.name)?;
                }
                require_workspace_scope(id, caps, new)?;
            }
            WmCommand::WithCriteria { .. } | WmCommand::Nop(_) | WmCommand::Exec(_) => {}
            // Ends the whole session, so it is never inside a workspace scope.
            WmCommand::Exit => {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_PERMISSION_DENIED,
                    "`exit` ends the session and is not allowed for a workspace-scoped agent",
                )));
            }
            // Criteria say what this acts on; the preview below shows which workspaces that is.
            _ if selected => {}
            _ => {
                // Commands operating on the currently focused window/workspace must stay in scope.
                if let Some(focused) = wm.focused_window() {
                    require_window_in_scope(id, caps, wm, focused)?;
                } else if let Some(active) = wm
                    .active_workspace_id()
                    .and_then(|wid| wm.workspaces.get(&wid))
                {
                    require_workspace_scope(id, caps, &active.name)?;
                }
            }
        }
    }

    // What the commands really do decides: any container can be selected with criteria, marks,
    // directions or swaps, whatever is focused.
    for workspace in &wm.preview_commands(commands).touched_workspaces {
        require_workspace_scope(id, caps, workspace)?;
    }
    Ok(())
}

fn parse_params<T: for<'de> Deserialize<'de>>(
    id: &Value,
    params: &Value,
) -> Result<T, Box<JsonRpcResponse>> {
    let value = if params.is_null() {
        json!({})
    } else {
        params.clone()
    };
    serde_json::from_value(value).map_err(|err| {
        Box::new(JsonRpcResponse::err(
            id.clone(),
            ERR_INVALID_PARAMS,
            format!("invalid params: {err}"),
        ))
    })
}

fn check_commands_capabilities(
    id: &Value,
    caps: &AgentCapabilities,
    commands: &[WmCommand],
) -> Result<(), Box<JsonRpcResponse>> {
    require_cap(id, caps, Capability::ArrangeWindows)?;
    for cmd in commands {
        match cmd {
            WmCommand::Exec(_) => require_cap(id, caps, Capability::Spawn)?,
            WmCommand::AnnotateWindow { .. } => require_cap(id, caps, Capability::Annotate)?,
            WmCommand::WithCriteria { inner, .. } => {
                check_commands_capabilities(id, caps, std::slice::from_ref(inner.as_ref()))?;
            }
            _ => {}
        }
    }
    Ok(())
}

fn extract_audit_context(
    method: &str,
    params: &Value,
    wm: &WmState,
) -> (Option<String>, Vec<u64>, bool) {
    let mut windows = Vec::new();
    if let Some(wid) = params.get("window_id").and_then(Value::as_u64) {
        windows.push(wid);
    }
    if let Some(tw) = params.get("target_window").and_then(Value::as_u64) {
        windows.push(tw);
    }
    if let Some(fw) = params.get("focus_window").and_then(Value::as_u64) {
        windows.push(fw);
    }
    if let Some(arr) = params.get("windows").and_then(Value::as_array) {
        for item in arr {
            if let Some(w) = item.as_u64() {
                windows.push(w);
            }
        }
    }
    if let Some(arr) = params.get("constraints").and_then(Value::as_array) {
        for item in arr {
            if let Some(w) = item.get("window_id").and_then(Value::as_u64) {
                windows.push(w);
            }
        }
    }
    if let Some(steps) = params.get("steps").and_then(Value::as_array) {
        for step in steps {
            if let Some(w) = step.get("window_id").and_then(Value::as_u64) {
                windows.push(w);
            }
            if let Some(tw) = step.get("target_window").and_then(Value::as_u64) {
                windows.push(tw);
            }
            if let Some(callouts) = step.get("callouts").and_then(Value::as_array) {
                for c in callouts {
                    if let Some(w) = c.get("window_id").and_then(Value::as_u64) {
                        windows.push(w);
                    }
                }
            }
            if let Some(spot) = step.get("spotlight") {
                if let Some(fws) = spot.get("focus_windows").and_then(Value::as_array) {
                    for w in fws {
                        if let Some(id) = w.as_u64() {
                            windows.push(id);
                        }
                    }
                }
                if let Some(frs) = spot.get("focus_regions").and_then(Value::as_array) {
                    for pair in frs {
                        if let Some(id) = pair.get(0).and_then(Value::as_u64) {
                            windows.push(id);
                        }
                    }
                }
            }
        }
    }
    if let Some(callouts) = params.get("callouts").and_then(Value::as_array) {
        for c in callouts {
            if let Some(w) = c.get("window_id").and_then(Value::as_u64) {
                windows.push(w);
            }
        }
    }
    if let Some(fws) = params.get("focus_windows").and_then(Value::as_array) {
        for w in fws {
            if let Some(id) = w.as_u64() {
                windows.push(id);
            }
        }
    }
    if let Some(frs) = params.get("focus_regions").and_then(Value::as_array) {
        for pair in frs {
            if let Some(id) = pair.get(0).and_then(Value::as_u64) {
                windows.push(id);
            }
        }
    }

    let workspace = params
        .get("workspace")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .or_else(|| {
            if matches!(
                method,
                "ai.create_agent_workspace"
                    | "poise.create_agent_workspace"
                    | "ai.destroy_agent_workspace"
                    | "poise.destroy_agent_workspace"
            ) {
                params
                    .get("name")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
            } else {
                None
            }
        })
        .or_else(|| {
            params
                .get("filter")
                .and_then(|f| f.get("workspace"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        })
        .or_else(|| {
            params
                .get("action")
                .and_then(|a| a.get("assign_workspace"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        })
        .or_else(|| {
            params
                .get("assign_workspace")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        })
        .or_else(|| {
            windows
                .first()
                .and_then(|&w| window_workspace_name(wm, WindowId(w)))
        });

    let dry_run = params
        .get("dry_run")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || (matches!(method, "ai.compile_intent" | "poise.compile_intent")
            && params.get("execute").and_then(Value::as_bool) == Some(false)
            && !params
                .get("preview")
                .and_then(Value::as_bool)
                .unwrap_or(false));

    (workspace, windows, dry_run)
}

/// Dispatch one JSON-RPC 2.0 request line with full [`SessionIdentity`] enforcement, live token
/// revocation checks, and structured [`AuditJournal`] recording.
#[must_use]
pub fn dispatch_session_rpc_with_identity_line<B: AiControlBackend>(
    line: &str,
    session: &mut SessionIdentity,
    backend: &mut B,
) -> SessionRpcOutcome {
    let req: JsonRpcRequest = match serde_json::from_str(line) {
        Ok(r) => r,
        Err(err) => {
            let msg = format!("JSON parse error: {err}");
            let now = backend.now_ms();
            backend.audit_journal_mut().record(
                now,
                session.agent_id.clone(),
                session.token_id.clone(),
                "<parse_error>",
                None,
                Vec::new(),
                AuditOutcome::Failed,
                Some(msg.clone()),
            );
            backend
                .telemetry_mut()
                .record_rpc("<parse_error>", AuditOutcome::Failed);
            return SessionRpcOutcome::Reply(JsonRpcResponse::err(Value::Null, ERR_PARSE, msg));
        }
    };
    dispatch_session_rpc_with_identity(&req, session, backend)
}

/// Dispatch one parsed [`JsonRpcRequest`] with full [`SessionIdentity`] enforcement, live token
/// revocation checks, and structured [`AuditJournal`] recording.
#[must_use]
pub fn dispatch_session_rpc_with_identity<B: AiControlBackend>(
    req: &JsonRpcRequest,
    session: &mut SessionIdentity,
    backend: &mut B,
) -> SessionRpcOutcome {
    let Some(id) = req.id.clone() else {
        return SessionRpcOutcome::NoReply;
    };
    if req.jsonrpc != JSONRPC_VERSION {
        return SessionRpcOutcome::Reply(JsonRpcResponse::err(
            id,
            ERR_INVALID_REQUEST,
            "jsonrpc must be \"2.0\"",
        ));
    }

    let now_ms = backend.now_ms();
    let (mut workspace, mut windows, is_dry_run) =
        extract_audit_context(&req.method, &req.params, backend.wm());

    // Live token revocation / expiry check on every RPC for authenticated sessions.
    let is_auth_call = matches!(
        req.method.as_str(),
        "ai.authenticate" | "poise.authenticate"
    );
    if !is_auth_call
        && let Some(token_id) = session.token_id.as_deref()
        && let Err(msg) = backend
            .session_registry()
            .check_token_active(token_id, now_ms)
    {
        backend.audit_journal_mut().record(
            now_ms,
            session.agent_id.clone(),
            session.token_id.clone(),
            req.method.clone(),
            workspace,
            windows,
            AuditOutcome::Denied,
            Some(msg.clone()),
        );
        backend
            .telemetry_mut()
            .record_rpc(&req.method, AuditOutcome::Denied);
        return SessionRpcOutcome::Reply(JsonRpcResponse::err(id, ERR_PERMISSION_DENIED, msg));
    }

    backend.set_active_actor(Some(session.agent_id.clone()));

    let outcome = match req.method.as_str() {
        "ai.subscribe" | "poise.subscribe" => {
            if let Err(err) = require_cap(&id, &session.capabilities, Capability::ReadTree) {
                SessionRpcOutcome::Reply(*err)
            } else {
                match parse_params::<SubscribeParams>(&id, &req.params) {
                    Err(err) => SessionRpcOutcome::Reply(*err),
                    Ok(params) => match EventTopic::parse_list(&params.topics) {
                        Err(msg) => SessionRpcOutcome::Reply(JsonRpcResponse::err(
                            id,
                            ERR_INVALID_PARAMS,
                            msg,
                        )),
                        Ok(topics) => {
                            let list: Vec<EventTopic> = topics.iter().copied().collect();
                            let reply =
                                JsonRpcResponse::ok(id, json!(SubscribeResult { topics: list }));
                            SessionRpcOutcome::Subscribed { topics, reply }
                        }
                    },
                }
            }
        }
        "ai.unsubscribe" | "poise.unsubscribe" => {
            if let Err(err) = require_cap(&id, &session.capabilities, Capability::ReadTree) {
                SessionRpcOutcome::Reply(*err)
            } else {
                match parse_params::<SubscribeParams>(&id, &req.params) {
                    Err(err) => SessionRpcOutcome::Reply(*err),
                    Ok(params) if params.topics.is_empty() => {
                        let reply =
                            JsonRpcResponse::ok(id, json!(SubscribeResult { topics: Vec::new() }));
                        SessionRpcOutcome::Unsubscribed {
                            topics: None,
                            reply,
                        }
                    }
                    Ok(params) => match EventTopic::parse_list(&params.topics) {
                        Err(msg) => SessionRpcOutcome::Reply(JsonRpcResponse::err(
                            id,
                            ERR_INVALID_PARAMS,
                            msg,
                        )),
                        Ok(topics) => {
                            let list: Vec<EventTopic> = topics.iter().copied().collect();
                            let reply =
                                JsonRpcResponse::ok(id, json!(SubscribeResult { topics: list }));
                            SessionRpcOutcome::Unsubscribed {
                                topics: Some(topics),
                                reply,
                            }
                        }
                    },
                }
            }
        }
        "ai.wait_for_event" | "poise.wait_for_event" => {
            if let Err(err) = require_cap(&id, &session.capabilities, Capability::ReadTree) {
                SessionRpcOutcome::Reply(*err)
            } else {
                match parse_params::<WaitForEventParams>(&id, &req.params) {
                    Err(err) => SessionRpcOutcome::Reply(*err),
                    Ok(params) => {
                        if let Some(ws) = params.filter.workspace.as_deref()
                            && let Err(err) =
                                require_workspace_scope(&id, &session.capabilities, ws)
                        {
                            SessionRpcOutcome::Reply(*err)
                        } else if params.include_existing {
                            let snap = backend.snapshot();
                            if let Some(win) = snap
                                .windows
                                .into_iter()
                                .filter(|w| session.capabilities.allows_workspace(&w.workspace))
                                .find(|w| params.filter.matches_window(w))
                            {
                                SessionRpcOutcome::Reply(JsonRpcResponse::ok(
                                    id,
                                    json!(WaitResult {
                                        matched: true,
                                        timed_out: false,
                                        from_existing: true,
                                        event: None,
                                        window: Some(win),
                                    }),
                                ))
                            } else {
                                let timeout_ms =
                                    params.timeout_ms.unwrap_or(5_000).clamp(1, 300_000);
                                SessionRpcOutcome::ArmWait {
                                    id,
                                    is_window_wait: false,
                                    filter: params.filter,
                                    timeout_ms,
                                }
                            }
                        } else {
                            let timeout_ms = params.timeout_ms.unwrap_or(5_000).clamp(1, 300_000);
                            SessionRpcOutcome::ArmWait {
                                id,
                                is_window_wait: false,
                                filter: params.filter,
                                timeout_ms,
                            }
                        }
                    }
                }
            }
        }
        "ai.wait_for_window" | "poise.wait_for_window" => {
            if let Err(err) = require_cap(&id, &session.capabilities, Capability::ReadTree) {
                SessionRpcOutcome::Reply(*err)
            } else {
                match parse_params::<WaitForWindowParams>(&id, &req.params) {
                    Err(err) => SessionRpcOutcome::Reply(*err),
                    Ok(params) => {
                        if let Some(ws) = params.workspace.as_deref()
                            && let Err(err) =
                                require_workspace_scope(&id, &session.capabilities, ws)
                        {
                            SessionRpcOutcome::Reply(*err)
                        } else {
                            let filter = params.to_filter();
                            if params.include_existing {
                                let snap = backend.snapshot();
                                if let Some(win) = snap
                                    .windows
                                    .into_iter()
                                    .filter(|w| session.capabilities.allows_workspace(&w.workspace))
                                    .find(|w| filter.matches_window(w))
                                {
                                    SessionRpcOutcome::Reply(JsonRpcResponse::ok(
                                        id,
                                        json!(WaitResult {
                                            matched: true,
                                            timed_out: false,
                                            from_existing: true,
                                            event: None,
                                            window: Some(win),
                                        }),
                                    ))
                                } else {
                                    let timeout_ms =
                                        params.timeout_ms.unwrap_or(5_000).clamp(1, 300_000);
                                    SessionRpcOutcome::ArmWait {
                                        id,
                                        is_window_wait: true,
                                        filter,
                                        timeout_ms,
                                    }
                                }
                            } else {
                                let timeout_ms =
                                    params.timeout_ms.unwrap_or(5_000).clamp(1, 300_000);
                                SessionRpcOutcome::ArmWait {
                                    id,
                                    is_window_wait: true,
                                    filter,
                                    timeout_ms,
                                }
                            }
                        }
                    }
                }
            }
        }
        "ai.wait_for_visual_change" | "poise.wait_for_visual_change" => {
            if let Err(err) = require_cap(&id, &session.capabilities, Capability::CaptureWindow) {
                SessionRpcOutcome::Reply(*err)
            } else {
                match parse_params::<WaitForVisualChangeParams>(&id, &req.params) {
                    Err(err) => SessionRpcOutcome::Reply(*err),
                    Ok(params) => {
                        let win = WindowId(params.window_id);
                        if !backend.wm().window_to_node.contains_key(&win) {
                            SessionRpcOutcome::Reply(JsonRpcResponse::err(
                                id,
                                ERR_NOT_FOUND,
                                format!("window {} not found", params.window_id),
                            ))
                        } else if let Err(err) =
                            require_window_in_scope(&id, &session.capabilities, backend.wm(), win)
                        {
                            SessionRpcOutcome::Reply(*err)
                        } else {
                            let parsed_hash = match params.since_hash.as_deref() {
                                None => Ok(None),
                                Some(raw) => parse_dhash64(raw).map(Some),
                            };
                            match parsed_hash {
                                Err(msg) => SessionRpcOutcome::Reply(JsonRpcResponse::err(
                                    id,
                                    ERR_INVALID_PARAMS,
                                    msg,
                                )),
                                Ok(since_hash) => {
                                    let min_change_ratio =
                                        params.min_change_ratio.map(|r| r.clamp(0.0, 1.0));
                                    let tile_size =
                                        params.tile_size.unwrap_or(DEFAULT_DIFF_TILE_SIZE).max(1);
                                    let timeout_ms =
                                        params.timeout_ms.unwrap_or(5_000).clamp(1, 300_000);

                                    // Short-circuit immediately if `since_hash` already differs
                                    // from the window's live buffer!
                                    if let Some(expected_hash) = since_hash
                                        && let Some((live_hash, w, h)) =
                                            backend.current_window_dhash64(win)
                                        && live_hash != expected_hash
                                    {
                                        let diff = match backend.capture_window_diff(
                                            session.session_id,
                                            win,
                                            None,
                                            false,
                                            tile_size,
                                        ) {
                                            Ok(cap_diff) if cap_diff.has_previous => cap_diff.diff,
                                            _ => VisualDiff {
                                                prev_hash: format_dhash64(expected_hash),
                                                next_hash: format_dhash64(live_hash),
                                                hamming_distance: dhash_hamming_distance(
                                                    expected_hash,
                                                    live_hash,
                                                ),
                                                changed_pixel_ratio: 1.0,
                                                dirty_regions: vec![Rect::new(
                                                    0.0, 0.0, w as f32, h as f32,
                                                )],
                                                prev_width: w,
                                                prev_height: h,
                                                next_width: w,
                                                next_height: h,
                                            },
                                        };
                                        backend.telemetry_mut().record_visual_diff_wakeup();
                                        SessionRpcOutcome::Reply(JsonRpcResponse::ok(
                                            id,
                                            json!(VisualChangeWaitResult {
                                                window_id: params.window_id,
                                                changed: true,
                                                timed_out: false,
                                                dhash64: Some(format_dhash64(live_hash)),
                                                diff: Some(diff),
                                            }),
                                        ))
                                    } else {
                                        SessionRpcOutcome::ArmVisualWait {
                                            id,
                                            window_id: win,
                                            since_hash,
                                            min_change_ratio,
                                            tile_size,
                                            timeout_ms,
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        _ => match dispatch_rpc_inner(&id, req, session, backend, false) {
            Ok(val) => SessionRpcOutcome::Reply(JsonRpcResponse::ok(id, val)),
            Err(err_resp) => SessionRpcOutcome::Reply(*err_resp),
        },
    };

    backend.set_active_actor(None);

    // Record structured audit journal entry for every dispatched RPC.
    let (audit_outcome, detail) = match &outcome {
        SessionRpcOutcome::Reply(resp) => match &resp.error {
            Some(err) if err.code == ERR_PERMISSION_DENIED => {
                (AuditOutcome::Denied, Some(err.message.clone()))
            }
            Some(err) => (AuditOutcome::Failed, Some(err.message.clone())),
            None if is_dry_run => (AuditOutcome::DryRun, None),
            None if resp
                .result
                .as_ref()
                .and_then(|v| v.get("queued"))
                .and_then(Value::as_bool)
                == Some(true) =>
            {
                let summary = resp
                    .result
                    .as_ref()
                    .and_then(|v| v.get("summary"))
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                (AuditOutcome::PendingApproval, summary)
            }
            None => {
                if matches!(
                    req.method.as_str(),
                    "ai.run_workflow" | "poise.run_workflow"
                ) && resp
                    .result
                    .as_ref()
                    .and_then(|v| v.get("succeeded"))
                    .and_then(Value::as_bool)
                    == Some(false)
                {
                    (
                        AuditOutcome::Failed,
                        Some("workflow failed during execution".to_string()),
                    )
                } else {
                    (AuditOutcome::Allowed, None)
                }
            }
        },
        SessionRpcOutcome::Subscribed { .. }
        | SessionRpcOutcome::Unsubscribed { .. }
        | SessionRpcOutcome::ArmWait { .. }
        | SessionRpcOutcome::ArmVisualWait { .. } => (AuditOutcome::Allowed, None),
        SessionRpcOutcome::NoReply => return outcome,
    };

    // Enrich audit window list with windows resolved by `ai.compile_intent` or handoff RPCs.
    if let SessionRpcOutcome::Reply(resp) = &outcome
        && let Some(result) = resp.result.as_ref()
    {
        if windows.is_empty()
            && let Some(arr) = result
                .get("compiled")
                .and_then(|c| c.get("matched_windows"))
                .and_then(Value::as_array)
        {
            for item in arr {
                if let Some(w) = item.as_u64() {
                    windows.push(w);
                }
            }
        }
        if matches!(
            req.method.as_str(),
            "ai.claim_handoff"
                | "poise.claim_handoff"
                | "ai.complete_handoff"
                | "poise.complete_handoff"
        ) {
            if workspace.is_none() {
                workspace = result
                    .get("workspace")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
            }
            if windows.is_empty()
                && let Some(arr) = result.get("windows").and_then(Value::as_array)
            {
                for item in arr {
                    if let Some(w) = item.as_u64() {
                        windows.push(w);
                    }
                }
            }
        }
    }

    backend.audit_journal_mut().record(
        now_ms,
        session.agent_id.clone(),
        session.token_id.clone(),
        req.method.clone(),
        workspace,
        windows,
        audit_outcome,
        detail,
    );
    backend
        .telemetry_mut()
        .record_rpc(&req.method, audit_outcome);

    outcome
}

/// Dispatch one JSON-RPC 2.0 request line with session-level support for `ai.subscribe`,
/// `ai.unsubscribe`, `ai.wait_for_event`, and `ai.wait_for_window`.
#[must_use]
pub fn dispatch_session_rpc_line<B: AiControlBackend>(
    line: &str,
    caps: &mut AgentCapabilities,
    backend: &mut B,
) -> SessionRpcOutcome {
    let mut session = SessionIdentity::local_admin(0, backend.now_ms());
    session.capabilities = caps.clone();
    let outcome = dispatch_session_rpc_with_identity_line(line, &mut session, backend);
    *caps = session.capabilities;
    outcome
}

/// Dispatch one parsed [`JsonRpcRequest`] with session-level support for subscriptions and waits.
#[must_use]
pub fn dispatch_session_rpc<B: AiControlBackend>(
    req: &JsonRpcRequest,
    caps: &mut AgentCapabilities,
    backend: &mut B,
) -> SessionRpcOutcome {
    let mut session = SessionIdentity::local_admin(0, backend.now_ms());
    session.capabilities = caps.clone();
    let outcome = dispatch_session_rpc_with_identity(req, &mut session, backend);
    *caps = session.capabilities;
    outcome
}

/// Dispatch one JSON-RPC 2.0 request line against `backend` with per-session `caps` enforcement.
///
/// Returns `None` for JSON-RPC notifications (requests with `id: None`).
#[must_use]
pub fn dispatch_rpc_line<B: AiControlBackend>(
    line: &str,
    caps: &mut AgentCapabilities,
    backend: &mut B,
) -> Option<JsonRpcResponse> {
    match dispatch_session_rpc_line(line, caps, backend) {
        SessionRpcOutcome::Reply(resp)
        | SessionRpcOutcome::Subscribed { reply: resp, .. }
        | SessionRpcOutcome::Unsubscribed { reply: resp, .. } => Some(resp),
        SessionRpcOutcome::NoReply
        | SessionRpcOutcome::ArmWait { .. }
        | SessionRpcOutcome::ArmVisualWait { .. } => None,
    }
}

/// Dispatch one parsed [`JsonRpcRequest`] against `backend` enforcing `caps`.
#[must_use]
pub fn dispatch_rpc<B: AiControlBackend>(
    req: &JsonRpcRequest,
    caps: &mut AgentCapabilities,
    backend: &mut B,
) -> Option<JsonRpcResponse> {
    match dispatch_session_rpc(req, caps, backend) {
        SessionRpcOutcome::Reply(resp)
        | SessionRpcOutcome::Subscribed { reply: resp, .. }
        | SessionRpcOutcome::Unsubscribed { reply: resp, .. } => Some(resp),
        SessionRpcOutcome::NoReply
        | SessionRpcOutcome::ArmWait { .. }
        | SessionRpcOutcome::ArmVisualWait { .. } => None,
    }
}

enum GateDecision {
    Proceed,
    Queued(ApprovalQueuedResult),
}

fn expire_stale_approvals<B: AiControlBackend>(backend: &mut B) {
    let now_ms = backend.now_ms();
    let expired = backend.approval_queue_mut().expire_stale(now_ms);
    for req in expired {
        backend.restore_approval_annotations(&req.previous_annotations, &req.id);
        backend.emit_approval_event("approval.resolved", &req);
    }
}

#[allow(clippy::too_many_arguments)]
fn enqueue_approval_request<B: AiControlBackend>(
    req: &JsonRpcRequest,
    session: &SessionIdentity,
    backend: &mut B,
    summary: String,
    target_workspace: Option<String>,
    annotate_windows: Vec<WindowId>,
    reason: Option<String>,
) -> ApprovalQueuedResult {
    let now_ms = backend.now_ms();
    let previous_annotations =
        backend.apply_approval_annotations(&annotate_windows, &session.agent_id);
    let target_windows: Vec<u64> = annotate_windows.iter().map(|w| w.raw()).collect();
    let params_json = serde_json::to_string(&req.params).unwrap_or_else(|_| "{}".to_string());
    let queued_req = backend.approval_queue_mut().enqueue(
        session.agent_id.clone(),
        session.token_id.clone(),
        req.method.clone(),
        params_json,
        summary.clone(),
        target_workspace,
        target_windows,
        now_ms,
        None,
        reason.clone(),
        previous_annotations,
        Some(session.capabilities.clone()),
    );
    backend.emit_approval_event("approval.requested", &queued_req);
    ApprovalQueuedResult {
        queued: true,
        approval_id: queued_req.id,
        status: ApprovalStatus::Pending.as_str().to_string(),
        summary,
        reason,
    }
}

#[allow(clippy::too_many_arguments)]
fn check_action_gates<B: AiControlBackend>(
    id: &Value,
    req: &JsonRpcRequest,
    session: &SessionIdentity,
    backend: &mut B,
    bypass_gates: bool,
    required_caps: &[Capability],
    target_workspace: Option<String>,
    guard_windows: &[WindowId],
    annotate_windows: Vec<WindowId>,
    summary: String,
) -> Result<GateDecision, Box<JsonRpcResponse>> {
    if bypass_gates {
        return Ok(GateDecision::Proceed);
    }

    // 1. Human-Priority Focus Guard check.
    let now_ms = backend.now_ms();
    let focused_window = backend.wm().focused_window();
    match backend.wm().focus_guard.check_agent_action(
        now_ms,
        focused_window,
        target_workspace.as_deref(),
        guard_windows,
    ) {
        FocusGuardVerdict::Block(reason) => {
            backend.telemetry_mut().record_focus_guard_block();
            return Err(Box::new(JsonRpcResponse::err(
                id.clone(),
                ERR_PERMISSION_DENIED,
                reason,
            )));
        }
        FocusGuardVerdict::DeferToApproval(reason) => {
            backend.telemetry_mut().record_focus_guard_deferral();
            let queued = enqueue_approval_request(
                req,
                session,
                backend,
                summary,
                target_workspace,
                annotate_windows,
                Some(reason),
            );
            return Ok(GateDecision::Queued(queued));
        }
        FocusGuardVerdict::Allow => {}
    }

    // 2. Per-capability human-in-the-loop approval gate (`require_approval_for`).
    if let Some(gated_cap) = required_caps
        .iter()
        .copied()
        .find(|cap| session.capabilities.requires_approval(*cap))
    {
        let reason = format!(
            "capability `{}` requires human-in-the-loop approval",
            gated_cap.as_str()
        );
        let queued = enqueue_approval_request(
            req,
            session,
            backend,
            summary,
            target_workspace,
            annotate_windows,
            Some(reason),
        );
        return Ok(GateDecision::Queued(queued));
    }

    Ok(GateDecision::Proceed)
}

fn collect_diff_target_windows(
    wm: &WmState,
    commands: &[WmCommand],
) -> (Option<String>, Vec<WindowId>) {
    let diff = wm.dry_run_transaction(commands);
    let mut windows = Vec::new();
    for wc in &diff.window_changes {
        if !windows.contains(&wc.window) {
            windows.push(wc.window);
        }
    }
    if diff.focus_before != diff.focus_after {
        if let Some(fw) = diff.focus_before
            && !windows.contains(&fw)
        {
            windows.push(fw);
        }
        if let Some(fw) = diff.focus_after
            && !windows.contains(&fw)
        {
            windows.push(fw);
        }
    }
    if windows.is_empty()
        && let Some(fw) = wm.focused_window()
    {
        windows.push(fw);
    }
    let workspace = diff
        .workspace_changes
        .first()
        .and_then(|wsc| wsc.after.clone().or_else(|| wsc.before.clone()))
        .or_else(|| windows.first().and_then(|&w| window_workspace_name(wm, w)))
        .or_else(|| {
            wm.active_workspace_id()
                .and_then(|wid| wm.workspaces.get(&wid))
                .map(|w| w.name.clone())
        });
    (workspace, windows)
}

fn collect_command_capabilities(commands: &[WmCommand]) -> Vec<Capability> {
    let mut caps = vec![Capability::ArrangeWindows];
    for cmd in commands {
        match cmd {
            WmCommand::Exec(_) => {
                if !caps.contains(&Capability::Spawn) {
                    caps.push(Capability::Spawn);
                }
            }
            WmCommand::AnnotateWindow { .. } => {
                if !caps.contains(&Capability::Annotate) {
                    caps.push(Capability::Annotate);
                }
            }
            WmCommand::WithCriteria { inner, .. } => {
                for sub in collect_command_capabilities(std::slice::from_ref(inner.as_ref())) {
                    if !caps.contains(&sub) {
                        caps.push(sub);
                    }
                }
            }
            _ => {}
        }
    }
    caps
}

fn dispatch_rpc_inner<B: AiControlBackend>(
    id: &Value,
    req: &JsonRpcRequest,
    session: &mut SessionIdentity,
    backend: &mut B,
    bypass_gates: bool,
) -> Result<Value, Box<JsonRpcResponse>> {
    let caps = session.capabilities.clone();
    let caps = &caps;
    match req.method.as_str() {
        "poise.hello" | "ai.hello" => {
            let params: HelloParams = parse_params(id, &req.params)?;
            if let Some(requested) = params.capabilities {
                session.capabilities = session.capabilities.attenuate(requested);
            }
            let updated_caps = session.capabilities.clone();
            backend.session_registry_mut().update_session(session);
            Ok(json!(HelloResult {
                protocol_version: AI_PROTOCOL_VERSION.to_string(),
                capabilities: updated_caps,
            }))
        }
        "ai.mint_token" | "poise.mint_token" => {
            if !session.can_administer_tokens() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_PERMISSION_DENIED,
                    "only unrestricted local admin sessions may mint agent tokens",
                )));
            }
            let params: MintTokenParams = parse_params(id, &req.params)?;
            let now_ms = backend.now_ms();
            let parsed_preset = match params.preset.as_deref() {
                None => None,
                Some(raw) => Some(AgentRolePreset::parse(raw).ok_or_else(|| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_INVALID_PARAMS,
                        format!(
                            "unknown role preset `{raw}` (expected one of: observer, layout_copilot, sandboxed_runner, supervised_operator, admin)"
                        ),
                    ))
                })?),
            };
            let mut base_caps = match (parsed_preset, params.capabilities) {
                (Some(preset), Some(explicit)) => preset.capabilities().attenuate(explicit),
                (Some(preset), None) => preset.capabilities(),
                (None, Some(explicit)) => explicit,
                (None, None) => AgentCapabilities::scoped_default(),
            };
            if let Some(inject_input) = params.inject_input {
                if parsed_preset.is_some() {
                    if !inject_input {
                        base_caps.inject_input = false;
                    }
                } else {
                    base_caps.inject_input = inject_input;
                }
            }
            if let Some(require_approval_for) = params.require_approval_for {
                base_caps = base_caps.with_require_approval_for(require_approval_for);
            }
            let minted = backend
                .session_registry_mut()
                .mint_token_with_preset(
                    params.agent_id,
                    parsed_preset,
                    base_caps,
                    params.allowed_workspaces,
                    params.ttl_ms,
                    now_ms,
                )
                .map_err(|msg| {
                    Box::new(JsonRpcResponse::err(id.clone(), ERR_INVALID_PARAMS, msg))
                })?;
            Ok(json!(minted))
        }
        "ai.authenticate" | "poise.authenticate" => {
            let params: AuthenticateParams = parse_params(id, &req.params)?;
            let now_ms = backend.now_ms();
            let (agent_id, token_id, preset, tok_caps, expires_at_ms) = {
                let tok = backend
                    .session_registry()
                    .authenticate(&params.token, now_ms)
                    .map_err(|msg| {
                        Box::new(JsonRpcResponse::err(id.clone(), ERR_PERMISSION_DENIED, msg))
                    })?;
                (
                    tok.agent_id.clone(),
                    tok.token_id.clone(),
                    tok.preset,
                    tok.capabilities.clone(),
                    tok.expires_at_ms,
                )
            };
            session.agent_id = agent_id.clone();
            session.token_id = Some(token_id.clone());
            session.preset = preset;
            session.is_admin =
                preset == Some(AgentRolePreset::Admin) && tok_caps.allowed_workspaces.is_none();
            session.capabilities = tok_caps.clone();
            backend.session_registry_mut().update_session(session);
            Ok(json!(AuthenticateResult {
                authenticated: true,
                agent_id,
                token_id,
                preset,
                capabilities: tok_caps,
                expires_at_ms,
            }))
        }
        "ai.revoke_token" | "poise.revoke_token" => {
            if !session.can_administer_tokens() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_PERMISSION_DENIED,
                    "only unrestricted local admin sessions may revoke agent tokens",
                )));
            }
            let params: RevokeTokenParams = parse_params(id, &req.params)?;
            let now_ms = backend.now_ms();
            let res = backend
                .session_registry_mut()
                .revoke_token(&params.token_id, now_ms);
            Ok(json!(res))
        }
        "ai.list_sessions" | "poise.list_sessions" => {
            require_cap(id, &session.capabilities, Capability::ReadTree)?;
            let now_ms = backend.now_ms();
            let res = backend.session_registry().list_sessions(session, now_ms);
            Ok(json!(res))
        }
        "ai.audit_log" | "poise.audit_log" => {
            require_cap(id, &session.capabilities, Capability::ReadTree)?;
            let params: AuditQueryParams = parse_params(id, &req.params)?;
            let restrict = if session.can_administer_tokens() {
                None
            } else {
                Some(session.agent_id.as_str())
            };
            let res = backend.audit_journal().query(&params, restrict);
            Ok(json!(res))
        }
        "poise.get_desktop" => {
            require_cap(id, caps, Capability::ReadTree)?;
            let mut snap = backend.snapshot();
            if caps.allowed_workspaces.is_some() {
                snap.workspaces.retain(|w| caps.allows_workspace(&w.name));
                snap.windows.retain(|w| caps.allows_workspace(&w.workspace));
                if let Some(active) = &snap.active_workspace
                    && !caps.allows_workspace(active)
                {
                    snap.active_workspace = None;
                }
                if let Some(fw) = snap.focused_window
                    && !snap.windows.iter().any(|w| w.id == fw)
                {
                    snap.focused_window = None;
                }
            }
            Ok(json!(snap))
        }
        "poise.list_windows" => {
            require_cap(id, caps, Capability::ReadTree)?;
            let params: ListWindowsParams = parse_params(id, &req.params)?;
            if let Some(ws) = params.workspace.as_deref() {
                require_workspace_scope(id, caps, ws)?;
            }
            let snap = backend.snapshot();
            let filtered: Vec<SemanticWindow> = snap
                .windows
                .into_iter()
                .filter(|w| caps.allows_workspace(&w.workspace))
                .filter(|w| {
                    params
                        .workspace
                        .as_deref()
                        .is_none_or(|ws| w.workspace == ws)
                })
                .filter(|w| {
                    params
                        .app_id
                        .as_deref()
                        .is_none_or(|a| w.app_id == a || w.app_id.contains(a))
                })
                .collect();
            Ok(json!(filtered))
        }
        "poise.get_history" => {
            require_cap(id, caps, Capability::ReadTree)?;
            let summary: HistorySummary = build_history_summary(backend.wm());
            Ok(json!(summary))
        }
        "poise.capture_window" | "ai.capture_window" => {
            require_cap(id, caps, Capability::CaptureWindow)?;
            let params: CaptureWindowParams = parse_params(id, &req.params)?;
            require_window_in_scope(id, caps, backend.wm(), WindowId(params.window_id))?;
            let if_changed_hash = match params.if_changed_since_hash.as_deref() {
                None => None,
                Some(raw) => Some(parse_dhash64(raw).map_err(|msg| {
                    Box::new(JsonRpcResponse::err(id.clone(), ERR_INVALID_PARAMS, msg))
                })?),
            };
            let cap = backend
                .capture_window_with_options(
                    session.session_id,
                    WindowId(params.window_id),
                    params.max_width,
                    if_changed_hash,
                )
                .map_err(|e| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        e.rpc_code(),
                        e.to_string(),
                    ))
                })?;
            backend.telemetry_mut().record_capture_window(cap.unchanged);
            Ok(json!(cap))
        }
        "ai.capture_window_diff" | "poise.capture_window_diff" => {
            require_cap(id, caps, Capability::CaptureWindow)?;
            let params: CaptureWindowDiffParams = parse_params(id, &req.params)?;
            require_window_in_scope(id, caps, backend.wm(), WindowId(params.window_id))?;
            let include_png = params.include_png.unwrap_or(true);
            let tile_size = params.tile_size.unwrap_or(DEFAULT_DIFF_TILE_SIZE).max(1);
            let res = backend
                .capture_window_diff(
                    session.session_id,
                    WindowId(params.window_id),
                    params.max_width,
                    include_png,
                    tile_size,
                )
                .map_err(|e| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        e.rpc_code(),
                        e.to_string(),
                    ))
                })?;
            Ok(json!(res))
        }
        "poise.focus_window" | "ai.focus_window" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let params: FocusWindowParams = parse_params(id, &req.params)?;
            let win = WindowId(params.window_id);
            if !backend.wm().window_to_node.contains_key(&win) {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_NOT_FOUND,
                    format!("window {} not found", params.window_id),
                )));
            }
            require_window_in_scope(id, caps, backend.wm(), win)?;
            let ws_name = window_workspace_name(backend.wm(), win);
            let mut guard_windows = vec![win];
            if let Some(fw) = backend.wm().focused_window()
                && fw != win
            {
                guard_windows.push(fw);
            }
            if let GateDecision::Queued(queued) = check_action_gates(
                id,
                req,
                session,
                backend,
                bypass_gates,
                &[Capability::ArrangeWindows],
                ws_name,
                &guard_windows,
                vec![win],
                format!("Focus window #{}", params.window_id),
            )? {
                return Ok(json!(queued));
            }
            let res = backend
                .apply_transaction(
                    format!("focus_window:{}", params.window_id),
                    vec![WmCommand::FocusWindow(win)],
                )
                .map_err(|e| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        e.rpc_code(),
                        e.to_string(),
                    ))
                })?;
            Ok(json!(res))
        }
        "poise.run_commands" | "ai.run_commands" => {
            let params: RunCommandsParams = parse_params(id, &req.params)?;
            let joined = match params.commands {
                CommandInput::Single(s) => s,
                CommandInput::List(list) => list.join("; "),
            };
            let cmds = parse_sway_commands(&joined).map_err(|e| {
                Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_INVALID_PARAMS,
                    format!("command parse error: {e}"),
                ))
            })?;
            check_commands_capabilities(id, caps, &cmds)?;
            check_commands_workspace_scope(id, caps, backend.wm(), &cmds)?;
            let label = params
                .label
                .unwrap_or_else(|| format!("run_commands:{}", cmds.len()));
            if params.dry_run {
                let preview = backend.wm().preview_commands(&cmds);
                Ok(json!(TransactionResult {
                    label,
                    dry_run: true,
                    applied_commands: cmds.len() - preview.failures.len(),
                    checkpoint_id: None,
                    diff: preview.diff,
                    failures: preview.failures.into_iter().map(Into::into).collect(),
                }))
            } else {
                let (target_ws, target_wins) = collect_diff_target_windows(backend.wm(), &cmds);
                let req_caps = collect_command_capabilities(&cmds);
                if let GateDecision::Queued(queued) = check_action_gates(
                    id,
                    req,
                    session,
                    backend,
                    bypass_gates,
                    &req_caps,
                    target_ws,
                    &target_wins,
                    target_wins.clone(),
                    format!("Run commands: {joined}"),
                )? {
                    return Ok(json!(queued));
                }
                let res = backend.apply_transaction(label, cmds).map_err(|e| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        e.rpc_code(),
                        e.to_string(),
                    ))
                })?;
                Ok(json!(res))
            }
        }
        "poise.arrange_workspace" | "ai.arrange_workspace" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let spec: ArrangeWorkspaceSpec = parse_params(id, &req.params)?;
            if let Some(ws) = spec.workspace.as_deref() {
                require_workspace_scope(id, caps, ws)?;
            }
            for &wid in &spec.windows {
                require_window_in_scope(id, caps, backend.wm(), WindowId(wid))?;
            }
            if let Some(fw) = spec.focus_window {
                require_window_in_scope(id, caps, backend.wm(), WindowId(fw))?;
            }
            let plan = compile_arrange_workspace(backend.wm(), &spec).map_err(|e| {
                let code = match e {
                    RecipeError::WindowNotFound(_) => ERR_NOT_FOUND,
                    _ => ERR_INVALID_PARAMS,
                };
                Box::new(JsonRpcResponse::err(id.clone(), code, e.to_string()))
            })?;
            check_commands_workspace_scope(id, caps, backend.wm(), &plan.commands)?;
            if spec.dry_run {
                let diff = backend.wm().dry_run_transaction(&plan.commands);
                Ok(json!(TransactionResult {
                    label: plan.label,
                    dry_run: true,
                    applied_commands: plan.commands.len(),
                    checkpoint_id: None,
                    diff,
                    failures: Vec::new(),
                }))
            } else {
                let (target_ws, target_wins) =
                    collect_diff_target_windows(backend.wm(), &plan.commands);
                let target_ws = spec.workspace.clone().or(target_ws);
                if let GateDecision::Queued(queued) = check_action_gates(
                    id,
                    req,
                    session,
                    backend,
                    bypass_gates,
                    &[Capability::ArrangeWindows],
                    target_ws,
                    &target_wins,
                    target_wins.clone(),
                    format!("Arrange workspace ({})", plan.label),
                )? {
                    return Ok(json!(queued));
                }
                let res = backend
                    .apply_transaction(plan.label, plan.commands)
                    .map_err(|e| {
                        Box::new(JsonRpcResponse::err(
                            id.clone(),
                            e.rpc_code(),
                            e.to_string(),
                        ))
                    })?;
                Ok(json!(res))
            }
        }
        "poise.apply_recipe" | "ai.apply_recipe" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let params: RecipeParams = parse_params(id, &req.params)?;
            if let Some(ws) = params.workspace.as_deref() {
                require_workspace_scope(id, caps, ws)?;
            }
            if let Some(tw) = params.target_window {
                require_window_in_scope(id, caps, backend.wm(), WindowId(tw))?;
            }
            let recipe = WorkspaceRecipe::parse(&params.recipe).map_err(|e| {
                Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_INVALID_PARAMS,
                    e.to_string(),
                ))
            })?;
            let plan = compile_recipe(
                backend.wm(),
                recipe,
                params.workspace.as_deref(),
                params.target_window.map(WindowId),
            )
            .map_err(|e| {
                let code = match e {
                    RecipeError::WindowNotFound(_) | RecipeError::NoCandidateWindows(_) => {
                        ERR_NOT_FOUND
                    }
                    _ => ERR_INVALID_PARAMS,
                };
                Box::new(JsonRpcResponse::err(id.clone(), code, e.to_string()))
            })?;

            // Strip annotation commands if session lacks `annotate` capability rather than failing
            // a layout recipe needlessly, or enforce? Keep layout recipes smooth while respecting
            // `annotate` strictly: only include AnnotateWindow when `caps.annotate` is granted.
            let commands: Vec<WmCommand> = if caps.annotate {
                plan.commands
            } else {
                plan.commands
                    .into_iter()
                    .filter(|c| !matches!(c, WmCommand::AnnotateWindow { .. }))
                    .collect()
            };
            check_commands_workspace_scope(id, caps, backend.wm(), &commands)?;

            if params.dry_run {
                let diff = backend.wm().dry_run_transaction(&commands);
                Ok(json!(RecipeApplyResult {
                    recipe: recipe.name().to_string(),
                    summary: plan.summary,
                    dry_run: true,
                    applied_commands: commands.len(),
                    checkpoint_id: None,
                    pip_window: plan.pip_window.map(WindowId::raw),
                    diff,
                }))
            } else {
                let (target_ws, target_wins) = collect_diff_target_windows(backend.wm(), &commands);
                let target_ws = params.workspace.clone().or(target_ws);
                if let GateDecision::Queued(queued) = check_action_gates(
                    id,
                    req,
                    session,
                    backend,
                    bypass_gates,
                    &[Capability::ArrangeWindows],
                    target_ws,
                    &target_wins,
                    target_wins.clone(),
                    format!("Apply recipe `{}`: {}", recipe.name(), plan.summary),
                )? {
                    return Ok(json!(queued));
                }
                let tx = backend
                    .apply_transaction(plan.label, commands)
                    .map_err(|e| {
                        Box::new(JsonRpcResponse::err(
                            id.clone(),
                            e.rpc_code(),
                            e.to_string(),
                        ))
                    })?;
                if let Some(pip_win) = plan.pip_window {
                    let _ = backend.toggle_pip(Some(pip_win));
                }
                Ok(json!(RecipeApplyResult {
                    recipe: recipe.name().to_string(),
                    summary: plan.summary,
                    dry_run: false,
                    applied_commands: tx.applied_commands,
                    checkpoint_id: tx.checkpoint_id,
                    pip_window: plan.pip_window.map(WindowId::raw),
                    diff: tx.diff,
                }))
            }
        }
        "poise.undo" | "ai.undo" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            if caps.allowed_workspaces.is_some() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_PERMISSION_DENIED,
                    "global undo is disabled for workspace-scoped sessions",
                )));
            }
            Ok(json!(backend.undo()))
        }
        "poise.redo" | "ai.redo" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            if caps.allowed_workspaces.is_some() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_PERMISSION_DENIED,
                    "global redo is disabled for workspace-scoped sessions",
                )));
            }
            Ok(json!(backend.redo()))
        }
        "poise.annotate_window" | "ai.annotate_window" => {
            require_cap(id, caps, Capability::Annotate)?;
            let params: AnnotateWindowParams = parse_params(id, &req.params)?;
            let win = WindowId(params.window_id);
            let Some(existing) = backend.wm().window_annotation(win).cloned() else {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_NOT_FOUND,
                    format!("window {} not found", params.window_id),
                )));
            };
            require_window_in_scope(id, caps, backend.wm(), win)?;
            let next = if params.clear {
                AgentAnnotation::default()
            } else {
                let mut merged = existing;
                if params.badge.is_some() {
                    merged.badge = params.badge;
                }
                if params.status.is_some() {
                    merged.status = params.status;
                }
                if params.owner.is_some() {
                    merged.owner = params.owner;
                }
                if let Some(tags) = params.tags {
                    for (k, v) in tags {
                        merged.tags.insert(k, v);
                    }
                }
                merged
            };
            let _ = backend
                .apply_transaction(
                    format!("annotate_window:{}", params.window_id),
                    vec![WmCommand::AnnotateWindow {
                        window: win,
                        annotation: next.clone(),
                    }],
                )
                .map_err(|e| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        e.rpc_code(),
                        e.to_string(),
                    ))
                })?;
            Ok(json!(AnnotateResult {
                window_id: params.window_id,
                annotations: next,
            }))
        }
        "poise.toggle_overview" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            if caps.allowed_workspaces.is_some() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_PERMISSION_DENIED,
                    "global overview is disabled for workspace-scoped sessions",
                )));
            }
            let params: ToggleOverviewParams = parse_params(id, &req.params)?;
            Ok(json!(backend.toggle_overview(params.enabled)))
        }
        "poise.toggle_pip" | "ai.toggle_pip" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let params: TogglePipParams = parse_params(id, &req.params)?;
            if caps.allowed_workspaces.is_some() {
                match params.window_id {
                    Some(wid) => require_window_in_scope(id, caps, backend.wm(), WindowId(wid))?,
                    None => {
                        return Err(Box::new(JsonRpcResponse::err(
                            id.clone(),
                            ERR_PERMISSION_DENIED,
                            "global PiP toggle requires an in-scope window_id for workspace-scoped sessions",
                        )));
                    }
                }
            }
            let res = backend
                .toggle_pip(params.window_id.map(WindowId))
                .map_err(|e| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        e.rpc_code(),
                        e.to_string(),
                    ))
                })?;
            Ok(json!(res))
        }
        "ai.create_agent_workspace" | "poise.create_agent_workspace" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let params: CreateAgentWorkspaceParams = parse_params(id, &req.params)?;
            if params.name.trim().is_empty() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_INVALID_PARAMS,
                    "workspace name must not be empty",
                )));
            }
            require_workspace_scope(id, caps, &params.name)?;
            if let Some(existing_id) = backend.wm().find_workspace_by_name(&params.name)
                && !backend.wm().workspaces[&existing_id].kind.is_agent()
            {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_INVALID_PARAMS,
                    format!(
                        "workspace `{}` already exists as a user workspace",
                        params.name
                    ),
                )));
            }
            let width = params.width.max(64.0);
            let height = params.height.max(64.0);
            let _ = backend
                .apply_transaction(
                    format!("create_agent_workspace:{}", params.name),
                    vec![WmCommand::CreateAgentWorkspace {
                        name: params.name.clone(),
                        owner: params.owner.clone(),
                        width,
                        height,
                    }],
                )
                .map_err(|e| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        e.rpc_code(),
                        e.to_string(),
                    ))
                })?;
            let ws_id = backend
                .wm()
                .find_workspace_by_name(&params.name)
                .map_or(0, |w| w.0);
            Ok(json!(AgentWorkspaceResult {
                workspace_id: ws_id,
                name: params.name,
                owner: params.owner,
                logical_size: Size::new(width, height),
                kind: "agent".to_string(),
            }))
        }
        "ai.destroy_agent_workspace" | "poise.destroy_agent_workspace" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let params: DestroyAgentWorkspaceParams = parse_params(id, &req.params)?;
            require_workspace_scope(id, caps, &params.name)?;
            let Some(ws_id) = backend.wm().find_workspace_by_name(&params.name) else {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_NOT_FOUND,
                    format!("agent workspace `{}` not found", params.name),
                )));
            };
            if !backend.wm().workspaces[&ws_id].kind.is_agent() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_INVALID_PARAMS,
                    format!(
                        "workspace `{}` is a user workspace and cannot be destroyed as an agent workspace",
                        params.name
                    ),
                )));
            }
            let _ = backend
                .apply_transaction(
                    format!("destroy_agent_workspace:{}", params.name),
                    vec![WmCommand::DestroyAgentWorkspace {
                        name: params.name.clone(),
                    }],
                )
                .map_err(|e| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        e.rpc_code(),
                        e.to_string(),
                    ))
                })?;
            Ok(json!(DestroyWorkspaceResult {
                name: params.name,
                destroyed: true,
            }))
        }
        "ai.move_window_to_workspace" | "poise.move_window_to_workspace" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let params: MoveWindowToWorkspaceParams = parse_params(id, &req.params)?;
            let win = WindowId(params.window_id);
            if !backend.wm().window_to_node.contains_key(&win) {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_NOT_FOUND,
                    format!("window {} not found", params.window_id),
                )));
            }
            require_window_in_scope(id, caps, backend.wm(), win)?;
            require_workspace_scope(id, caps, &params.workspace)?;
            let src_ws = window_workspace_name(backend.wm(), win);
            if let GateDecision::Queued(queued) = check_action_gates(
                id,
                req,
                session,
                backend,
                bypass_gates,
                &[Capability::ArrangeWindows],
                src_ws.or_else(|| Some(params.workspace.clone())),
                &[win],
                vec![win],
                format!(
                    "Move window #{} to workspace `{}`",
                    params.window_id, params.workspace
                ),
            )? {
                return Ok(json!(queued));
            }
            let res = backend
                .apply_transaction(
                    format!("move_window:{}:{}", params.window_id, params.workspace),
                    vec![WmCommand::AssignWindowToWorkspace {
                        window: win,
                        workspace: params.workspace,
                    }],
                )
                .map_err(|e| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        e.rpc_code(),
                        e.to_string(),
                    ))
                })?;
            Ok(json!(res))
        }
        "ai.peek_workspace" | "poise.peek_workspace" => {
            require_cap(id, caps, Capability::ReadTree)?;
            let params: PeekWorkspaceParams = parse_params(id, &req.params)?;
            if let Some(ws) = params.workspace.as_deref() {
                require_workspace_scope(id, caps, ws)?;
            }
            let res = backend
                .peek_workspace(params.workspace, params.style)
                .map_err(|e| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        e.rpc_code(),
                        e.to_string(),
                    ))
                })?;
            Ok(json!(res))
        }
        "ai.preview_layout" | "poise.preview_layout" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let params: PreviewLayoutParams = parse_params(id, &req.params)?;
            let (label, commands) = if let Some(cmd_input) = params.commands {
                let joined = match cmd_input {
                    CommandInput::Single(s) => s,
                    CommandInput::List(list) => list.join("; "),
                };
                let cmds = parse_sway_commands(&joined).map_err(|e| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_INVALID_PARAMS,
                        format!("command parse error: {e}"),
                    ))
                })?;
                check_commands_capabilities(id, caps, &cmds)?;
                check_commands_workspace_scope(id, caps, backend.wm(), &cmds)?;
                let lbl = params
                    .label
                    .unwrap_or_else(|| format!("preview:commands:{}", cmds.len()));
                (lbl, cmds)
            } else if let Some(recipe_name) = params.recipe {
                if let Some(ws) = params.workspace.as_deref() {
                    require_workspace_scope(id, caps, ws)?;
                }
                if let Some(tw) = params.target_window {
                    require_window_in_scope(id, caps, backend.wm(), WindowId(tw))?;
                }
                let recipe = WorkspaceRecipe::parse(&recipe_name).map_err(|e| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_INVALID_PARAMS,
                        e.to_string(),
                    ))
                })?;
                let plan = compile_recipe(
                    backend.wm(),
                    recipe,
                    params.workspace.as_deref(),
                    params.target_window.map(WindowId),
                )
                .map_err(|e| {
                    let code = match e {
                        RecipeError::WindowNotFound(_) | RecipeError::NoCandidateWindows(_) => {
                            ERR_NOT_FOUND
                        }
                        _ => ERR_INVALID_PARAMS,
                    };
                    Box::new(JsonRpcResponse::err(id.clone(), code, e.to_string()))
                })?;
                let cmds: Vec<WmCommand> = if caps.annotate {
                    plan.commands
                } else {
                    plan.commands
                        .into_iter()
                        .filter(|c| !matches!(c, WmCommand::AnnotateWindow { .. }))
                        .collect()
                };
                check_commands_workspace_scope(id, caps, backend.wm(), &cmds)?;
                let lbl = params.label.unwrap_or(plan.label);
                (lbl, cmds)
            } else {
                let has_inline_arrange = params.workspace.is_some()
                    || params.layout.is_some()
                    || params.engine.is_some()
                    || !params.windows.is_empty()
                    || params.focus_window.is_some()
                    || params.inner_gap.is_some()
                    || params.outer_gap.is_some();
                let spec = if let Some(spec) = params.arrange {
                    spec
                } else if has_inline_arrange {
                    ArrangeWorkspaceSpec {
                        workspace: params.workspace,
                        layout: params.layout,
                        engine: params.engine,
                        windows: params.windows,
                        focus_window: params.focus_window,
                        inner_gap: params.inner_gap,
                        outer_gap: params.outer_gap,
                        dry_run: true,
                    }
                } else {
                    return Err(Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_INVALID_PARAMS,
                        "preview_layout requires `commands`, `recipe`, or an `arrange` / `arrange_workspace` specification",
                    )));
                };
                if let Some(ws) = spec.workspace.as_deref() {
                    require_workspace_scope(id, caps, ws)?;
                }
                for &wid in &spec.windows {
                    require_window_in_scope(id, caps, backend.wm(), WindowId(wid))?;
                }
                if let Some(fw) = spec.focus_window {
                    require_window_in_scope(id, caps, backend.wm(), WindowId(fw))?;
                }
                let plan = compile_arrange_workspace(backend.wm(), &spec).map_err(|e| {
                    let code = match e {
                        RecipeError::WindowNotFound(_) => ERR_NOT_FOUND,
                        _ => ERR_INVALID_PARAMS,
                    };
                    Box::new(JsonRpcResponse::err(id.clone(), code, e.to_string()))
                })?;
                check_commands_workspace_scope(id, caps, backend.wm(), &plan.commands)?;
                let lbl = params.label.unwrap_or(plan.label);
                (lbl, plan.commands)
            };

            let diff = backend.wm().dry_run_transaction(&commands);
            let res = backend.preview_layout(label, commands, diff).map_err(|e| {
                Box::new(JsonRpcResponse::err(
                    id.clone(),
                    e.rpc_code(),
                    e.to_string(),
                ))
            })?;
            Ok(json!(res))
        }
        "ai.commit_preview" | "poise.commit_preview" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let res = backend.commit_preview().map_err(|e| {
                Box::new(JsonRpcResponse::err(
                    id.clone(),
                    e.rpc_code(),
                    e.to_string(),
                ))
            })?;
            Ok(json!(res))
        }
        "ai.cancel_preview" | "poise.cancel_preview" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            Ok(json!(backend.cancel_preview()))
        }
        "ai.solve_layout" | "poise.solve_layout" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let params: SolveLayoutParams = parse_params(id, &req.params)?;

            // Resolve target workspace name: explicit > first constraint window's workspace >
            // single allowed workspace > active workspace.
            let ws_name = if let Some(explicit) = params.workspace.clone() {
                explicit
            } else if let Some(first) = params.constraints.first()
                && let Some(ws) = window_workspace_name(backend.wm(), first.window_id)
            {
                ws
            } else if let Some(allowed) = caps.allowed_workspaces.as_ref()
                && allowed.len() == 1
            {
                allowed[0].clone()
            } else if let Some(active_id) = backend.wm().active_workspace_id()
                && let Some(ws) = backend.wm().workspaces.get(&active_id)
            {
                ws.name.clone()
            } else {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_NOT_FOUND,
                    "no active workspace found for solve_layout",
                )));
            };

            require_workspace_scope(id, caps, &ws_name)?;
            let Some(ws_id) = backend.wm().find_workspace_by_name(&ws_name) else {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_NOT_FOUND,
                    format!("workspace `{ws_name}` not found"),
                )));
            };

            // Verify every explicit constraint window exists and lies within workspace scope.
            for c in &params.constraints {
                if !backend.wm().window_to_node.contains_key(&c.window_id) {
                    return Err(Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_NOT_FOUND,
                        format!("window {} not found", c.window_id.raw()),
                    )));
                }
                require_window_in_scope(id, caps, backend.wm(), c.window_id)?;
            }

            // Collect existing tiled windows on `ws_id` so auto-constraints and subset solves
            // cover every tiled window cleanly without leaving orphans.
            let mut ws_tiled_windows: Vec<WindowId> = backend
                .wm()
                .window_to_node
                .iter()
                .filter_map(|(&win, &nid)| {
                    let c = backend.wm().containers.get(&nid)?;
                    if c.workspace != ws_id || backend.wm().is_scratchpad_hidden(nid) {
                        return None;
                    }
                    if backend.wm().is_floating(nid) {
                        return None;
                    }
                    Some(win)
                })
                .collect();
            ws_tiled_windows.sort_by_key(|w| w.raw());

            let mut effective_constraints = params.constraints.clone();
            if effective_constraints.is_empty() {
                for (idx, win) in ws_tiled_windows.into_iter().enumerate() {
                    let role = if idx == 0 {
                        PaneRole::Primary
                    } else {
                        PaneRole::Secondary
                    };
                    effective_constraints.push(PaneConstraint::new(win, role));
                }
            } else {
                let explicit_ids: BTreeSet<WindowId> =
                    effective_constraints.iter().map(|c| c.window_id).collect();
                for win in ws_tiled_windows {
                    if !explicit_ids.contains(&win) {
                        effective_constraints.push(PaneConstraint::new(win, PaneRole::Utility));
                    }
                }
            }

            if effective_constraints.is_empty() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_INVALID_PARAMS,
                    format!("workspace `{ws_name}` has no windows to solve"),
                )));
            }

            let bounds = backend.wm().workspace_area(ws_id);
            let gap = params.gap.unwrap_or(backend.wm().inner_gap);
            let solved = solve_spatial_constraints(bounds, gap, &effective_constraints);
            let label = params
                .label
                .unwrap_or_else(|| format!("solve_layout:{ws_name}"));
            let cmd = WmCommand::ApplySolvedLayout {
                workspace: ws_name.clone(),
                layout: solved.clone(),
            };

            if params.preview {
                let diff = backend.wm().dry_run_solved_layout(&ws_name, &solved);
                let prev = backend
                    .preview_layout(label.clone(), vec![cmd], diff.clone())
                    .map_err(|e| {
                        Box::new(JsonRpcResponse::err(
                            id.clone(),
                            e.rpc_code(),
                            e.to_string(),
                        ))
                    })?;
                Ok(json!(SolveLayoutResult {
                    workspace: ws_name,
                    label,
                    dry_run: false,
                    preview: true,
                    solved,
                    checkpoint_id: None,
                    diff,
                    composition_mode: Some(prev.composition_mode),
                }))
            } else if params.dry_run {
                let diff = backend.wm().dry_run_solved_layout(&ws_name, &solved);
                Ok(json!(SolveLayoutResult {
                    workspace: ws_name,
                    label,
                    dry_run: true,
                    preview: false,
                    solved,
                    checkpoint_id: None,
                    diff,
                    composition_mode: None,
                }))
            } else {
                let target_wins: Vec<WindowId> =
                    effective_constraints.iter().map(|c| c.window_id).collect();
                if let GateDecision::Queued(queued) = check_action_gates(
                    id,
                    req,
                    session,
                    backend,
                    bypass_gates,
                    &[Capability::ArrangeWindows],
                    Some(ws_name.clone()),
                    &target_wins,
                    target_wins.clone(),
                    format!(
                        "Solve spatial layout on workspace `{ws_name}` ({} panes)",
                        target_wins.len()
                    ),
                )? {
                    return Ok(json!(queued));
                }
                let tx = backend
                    .apply_transaction(label.clone(), vec![cmd])
                    .map_err(|e| {
                        Box::new(JsonRpcResponse::err(
                            id.clone(),
                            e.rpc_code(),
                            e.to_string(),
                        ))
                    })?;
                Ok(json!(SolveLayoutResult {
                    workspace: ws_name,
                    label,
                    dry_run: false,
                    preview: false,
                    solved,
                    checkpoint_id: tx.checkpoint_id,
                    diff: tx.diff,
                    composition_mode: None,
                }))
            }
        }
        "ai.send_key" | "poise.send_key" => {
            require_cap(id, caps, Capability::InjectInput)?;
            let params: SendKeyParams = parse_params(id, &req.params)?;
            let evdev_code = parse_key_name(&params.key).map_err(|msg| {
                Box::new(JsonRpcResponse::err(id.clone(), ERR_INVALID_PARAMS, msg))
            })?;
            let modifiers = VirtualModifiers::from_names(&params.modifiers).map_err(|msg| {
                Box::new(JsonRpcResponse::err(id.clone(), ERR_INVALID_PARAMS, msg))
            })?;
            let win = WindowId(params.window_id);
            if !backend.wm().window_to_node.contains_key(&win) {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_NOT_FOUND,
                    format!("window {} not found", params.window_id),
                )));
            }
            require_window_in_scope(id, caps, backend.wm(), win)?;
            let ws_name = window_workspace_name(backend.wm(), win);
            if let GateDecision::Queued(queued) = check_action_gates(
                id,
                req,
                session,
                backend,
                bypass_gates,
                &[Capability::InjectInput],
                ws_name,
                &[win],
                vec![win],
                format!("Send key `{}` to window #{}", params.key, params.window_id),
            )? {
                return Ok(json!(queued));
            }
            let res = backend
                .inject_virtual_input(
                    win,
                    VirtualInputCommand::SendKey {
                        key: params.key,
                        stroke: KeyStroke {
                            evdev_code,
                            modifiers,
                            action: params.action,
                        },
                    },
                )
                .map_err(|e| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        e.rpc_code(),
                        e.to_string(),
                    ))
                })?;
            Ok(json!(res))
        }
        "ai.type_text" | "poise.type_text" => {
            require_cap(id, caps, Capability::InjectInput)?;
            let params: TypeTextParams = parse_params(id, &req.params)?;
            let strokes = encode_text_to_keystrokes(&params.text).map_err(|msg| {
                Box::new(JsonRpcResponse::err(id.clone(), ERR_INVALID_PARAMS, msg))
            })?;
            let win = WindowId(params.window_id);
            if !backend.wm().window_to_node.contains_key(&win) {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_NOT_FOUND,
                    format!("window {} not found", params.window_id),
                )));
            }
            require_window_in_scope(id, caps, backend.wm(), win)?;
            let ws_name = window_workspace_name(backend.wm(), win);
            if let GateDecision::Queued(queued) = check_action_gates(
                id,
                req,
                session,
                backend,
                bypass_gates,
                &[Capability::InjectInput],
                ws_name,
                &[win],
                vec![win],
                format!(
                    "Type {} chars into window #{}",
                    params.text.chars().count(),
                    params.window_id
                ),
            )? {
                return Ok(json!(queued));
            }
            let res = backend
                .inject_virtual_input(
                    win,
                    VirtualInputCommand::TypeText {
                        text: params.text,
                        strokes,
                    },
                )
                .map_err(|e| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        e.rpc_code(),
                        e.to_string(),
                    ))
                })?;
            Ok(json!(res))
        }
        "ai.click_window" | "poise.click_window" => {
            require_cap(id, caps, Capability::InjectInput)?;
            let params: ClickWindowParams = parse_params(id, &req.params)?;
            if !params.x.is_finite() || !params.y.is_finite() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_INVALID_PARAMS,
                    "click coordinates x and y must be finite numbers",
                )));
            }
            let win = WindowId(params.window_id);
            if !backend.wm().window_to_node.contains_key(&win) {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_NOT_FOUND,
                    format!("window {} not found", params.window_id),
                )));
            }
            require_window_in_scope(id, caps, backend.wm(), win)?;
            let ws_name = window_workspace_name(backend.wm(), win);
            if let GateDecision::Queued(queued) = check_action_gates(
                id,
                req,
                session,
                backend,
                bypass_gates,
                &[Capability::InjectInput],
                ws_name,
                &[win],
                vec![win],
                format!(
                    "Click window #{} at ({:.0}, {:.0})",
                    params.window_id, params.x, params.y
                ),
            )? {
                return Ok(json!(queued));
            }
            let res = backend
                .inject_virtual_input(
                    win,
                    VirtualInputCommand::ClickWindow {
                        x: params.x,
                        y: params.y,
                        button: params.button,
                        action: params.action,
                    },
                )
                .map_err(|e| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        e.rpc_code(),
                        e.to_string(),
                    ))
                })?;
            Ok(json!(res))
        }
        "ai.scroll_window" | "poise.scroll_window" => {
            require_cap(id, caps, Capability::InjectInput)?;
            let params: ScrollWindowParams = parse_params(id, &req.params)?;
            if !params.x.is_finite()
                || !params.y.is_finite()
                || !params.dx.is_finite()
                || !params.dy.is_finite()
            {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_INVALID_PARAMS,
                    "scroll coordinates and deltas must be finite numbers",
                )));
            }
            let win = WindowId(params.window_id);
            if !backend.wm().window_to_node.contains_key(&win) {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_NOT_FOUND,
                    format!("window {} not found", params.window_id),
                )));
            }
            require_window_in_scope(id, caps, backend.wm(), win)?;
            let ws_name = window_workspace_name(backend.wm(), win);
            if let GateDecision::Queued(queued) = check_action_gates(
                id,
                req,
                session,
                backend,
                bypass_gates,
                &[Capability::InjectInput],
                ws_name,
                &[win],
                vec![win],
                format!(
                    "Scroll window #{} by ({:.1}, {:.1})",
                    params.window_id, params.dx, params.dy
                ),
            )? {
                return Ok(json!(queued));
            }
            let res = backend
                .inject_virtual_input(
                    win,
                    VirtualInputCommand::ScrollWindow {
                        x: params.x,
                        y: params.y,
                        dx: params.dx,
                        dy: params.dy,
                    },
                )
                .map_err(|e| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        e.rpc_code(),
                        e.to_string(),
                    ))
                })?;
            Ok(json!(res))
        }
        "ai.run_workflow" | "poise.run_workflow" => {
            let plan: WorkflowPlan = parse_params(id, &req.params)?;
            validate_workflow_preflight(&plan, caps, backend.wm()).map_err(|err| {
                let code = match err {
                    WorkflowPreflightError::PermissionDenied { .. } => ERR_PERMISSION_DENIED,
                    WorkflowPreflightError::InvalidParams { .. } => ERR_INVALID_PARAMS,
                };
                Box::new(JsonRpcResponse::err(id.clone(), code, err.to_string()))
            })?;
            let mut wf_caps = Vec::new();
            let mut wf_windows = Vec::new();
            let mut wf_workspace = None;
            for step in &plan.steps {
                let cap = step.required_capability();
                if !wf_caps.contains(&cap) {
                    wf_caps.push(cap);
                }
                if let Some(wid) = step.primary_window_id() {
                    let w = WindowId(wid);
                    if !wf_windows.contains(&w) {
                        wf_windows.push(w);
                    }
                    if wf_workspace.is_none() {
                        wf_workspace = window_workspace_name(backend.wm(), w);
                    }
                }
                if wf_workspace.is_none()
                    && let Some(ws) = step.primary_workspace()
                {
                    wf_workspace = Some(ws.to_string());
                }
            }
            if let GateDecision::Queued(queued) = check_action_gates(
                id,
                req,
                session,
                backend,
                bypass_gates,
                &wf_caps,
                wf_workspace,
                &wf_windows,
                wf_windows.clone(),
                format!(
                    "Run workflow `{}` ({} steps)",
                    plan.name.as_deref().unwrap_or("unnamed"),
                    plan.steps.len()
                ),
            )? {
                return Ok(json!(queued));
            }
            let report = execute_workflow(&plan, caps, backend).map_err(|err| {
                let code = match err {
                    WorkflowPreflightError::PermissionDenied { .. } => ERR_PERMISSION_DENIED,
                    WorkflowPreflightError::InvalidParams { .. } => ERR_INVALID_PARAMS,
                };
                Box::new(JsonRpcResponse::err(id.clone(), code, err.to_string()))
            })?;
            backend
                .telemetry_mut()
                .record_workflow_run(report.rolled_back);
            if report.succeeded {
                let now = backend.now_ms();
                let snap = poise_wm::WmSnapshot::capture(backend.wm());
                backend.timeline_mut().record_snapshot(
                    now,
                    format!("workflow:{}", report.name),
                    session.agent_id.clone(),
                    snap,
                );
            }
            Ok(json!(report))
        }
        "ai.list_profiles" | "poise.list_profiles" => {
            require_cap(id, caps, Capability::ReadTree)?;
            let profiles = backend.wm().list_profiles();
            Ok(json!(ProfileListResult {
                count: profiles.len(),
                profiles,
            }))
        }
        "ai.save_profile" | "poise.save_profile" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let params: SaveProfileParams = parse_params(id, &req.params)?;
            if let Some(ws) = params.workspace.as_deref() {
                require_workspace_scope(id, caps, ws)?;
            } else if caps.allowed_workspaces.is_some()
                && let Some(active) = backend
                    .wm()
                    .active_workspace_id()
                    .and_then(|wid| backend.wm().workspaces.get(&wid))
            {
                require_workspace_scope(id, caps, &active.name)?;
            }
            let profile = backend
                .save_profile(params.name, params.description, params.workspace)
                .map_err(|e| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        e.rpc_code(),
                        e.to_string(),
                    ))
                })?;
            Ok(json!(ProfileSaveResult { profile }))
        }
        "ai.delete_profile" | "poise.delete_profile" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let params: DeleteProfileParams = parse_params(id, &req.params)?;
            let deleted = backend.delete_profile(params.name).map_err(|e| {
                Box::new(JsonRpcResponse::err(
                    id.clone(),
                    e.rpc_code(),
                    e.to_string(),
                ))
            })?;
            Ok(json!(ProfileDeleteResult {
                name: deleted.name,
                deleted: true,
            }))
        }
        "ai.apply_profile" | "poise.apply_profile" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let params: ApplyProfileParams = parse_params(id, &req.params)?;
            if let Some(ws) = params.workspace.as_deref() {
                require_workspace_scope(id, caps, ws)?;
            }
            let plan = backend
                .wm()
                .compile_profile(&params.name, params.workspace.as_deref())
                .map_err(|e| {
                    let code = match e {
                        ProfileError::NotFound(_) | ProfileError::NoCandidateWindows(_) => {
                            ERR_NOT_FOUND
                        }
                        ProfileError::InvalidName(_) | ProfileError::CannotDeleteBuiltin(_) => {
                            ERR_INVALID_PARAMS
                        }
                    };
                    Box::new(JsonRpcResponse::err(id.clone(), code, e.to_string()))
                })?;
            let commands: Vec<WmCommand> = if caps.annotate {
                plan.commands
            } else {
                plan.commands
                    .into_iter()
                    .filter(|c| !matches!(c, WmCommand::AnnotateWindow { .. }))
                    .collect()
            };
            check_commands_workspace_scope(id, caps, backend.wm(), &commands)?;
            let matched_windows: Vec<u64> = plan.matched_windows.iter().map(|w| w.raw()).collect();

            if params.preview {
                let diff = backend.wm().dry_run_transaction(&commands);
                let prev = backend
                    .preview_layout(plan.label, commands, diff.clone())
                    .map_err(|e| {
                        Box::new(JsonRpcResponse::err(
                            id.clone(),
                            e.rpc_code(),
                            e.to_string(),
                        ))
                    })?;
                Ok(json!(ProfileApplyResult {
                    profile: plan.profile_name,
                    workspace: plan.workspace,
                    summary: plan.summary,
                    dry_run: false,
                    preview: true,
                    applied_commands: prev.command_count,
                    matched_windows,
                    checkpoint_id: None,
                    peek_workspace: plan.peek_workspace,
                    composition_mode: Some(prev.composition_mode),
                    diff,
                }))
            } else if params.dry_run {
                let diff = backend.wm().dry_run_transaction(&commands);
                Ok(json!(ProfileApplyResult {
                    profile: plan.profile_name,
                    workspace: plan.workspace,
                    summary: plan.summary,
                    dry_run: true,
                    preview: false,
                    applied_commands: commands.len(),
                    matched_windows,
                    checkpoint_id: None,
                    peek_workspace: plan.peek_workspace,
                    composition_mode: None,
                    diff,
                }))
            } else {
                let (target_ws, target_wins) = collect_diff_target_windows(backend.wm(), &commands);
                let target_ws = Some(plan.workspace.clone()).or(target_ws);
                if let GateDecision::Queued(queued) = check_action_gates(
                    id,
                    req,
                    session,
                    backend,
                    bypass_gates,
                    &[Capability::ArrangeWindows],
                    target_ws,
                    &target_wins,
                    target_wins.clone(),
                    format!(
                        "Apply profile `{}` on `{}`",
                        plan.profile_name, plan.workspace
                    ),
                )? {
                    return Ok(json!(queued));
                }
                let tx = backend
                    .apply_transaction(plan.label, commands)
                    .map_err(|e| {
                        Box::new(JsonRpcResponse::err(
                            id.clone(),
                            e.rpc_code(),
                            e.to_string(),
                        ))
                    })?;
                if let Some(ref peek_ws) = plan.peek_workspace {
                    let _ = backend.peek_workspace(Some(peek_ws.clone()), Some("pip".to_string()));
                }
                Ok(json!(ProfileApplyResult {
                    profile: plan.profile_name,
                    workspace: plan.workspace,
                    summary: plan.summary,
                    dry_run: false,
                    preview: false,
                    applied_commands: tx.applied_commands,
                    matched_windows,
                    checkpoint_id: tx.checkpoint_id,
                    peek_workspace: plan.peek_workspace,
                    composition_mode: None,
                    diff: tx.diff,
                }))
            }
        }
        "ai.toggle_agent_hud" | "poise.toggle_agent_hud" => {
            require_cap(id, caps, Capability::ReadTree)?;
            let params: ToggleAgentHudParams = parse_params(id, &req.params)?;
            Ok(json!(backend.toggle_agent_hud(params.enabled)))
        }
        "ai.add_rule" | "poise.add_rule" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let params: AddRuleParams = parse_params(id, &req.params)?;
            let rule = params.into_rule(|| backend.next_rule_id());
            if rule.action.annotation.is_some() {
                require_cap(id, caps, Capability::Annotate)?;
            }
            if let Some(ws) = rule.action.assign_workspace.as_deref() {
                require_workspace_scope(id, caps, ws)?;
            } else if caps.allowed_workspaces.is_some() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_PERMISSION_DENIED,
                    "workspace-scoped sessions must specify `assign_workspace` inside their allowed workspace scope when adding rules",
                )));
            }
            let added = backend.add_rule(rule).map_err(|e| {
                Box::new(JsonRpcResponse::err(
                    id.clone(),
                    e.rpc_code(),
                    e.to_string(),
                ))
            })?;
            Ok(json!(RuleAddResult { rule: added }))
        }
        "ai.remove_rule" | "poise.remove_rule" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let params: RemoveRuleParams = parse_params(id, &req.params)?;
            if caps.allowed_workspaces.is_some() {
                let Some(existing) = backend.wm().semantic_rules.get(&params.id) else {
                    return Err(Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_NOT_FOUND,
                        format!("semantic rule `{}` not found", params.id),
                    )));
                };
                match existing.action.assign_workspace.as_deref() {
                    Some(ws) => require_workspace_scope(id, caps, ws)?,
                    None => {
                        return Err(Box::new(JsonRpcResponse::err(
                            id.clone(),
                            ERR_PERMISSION_DENIED,
                            "workspace-scoped sessions cannot remove global rules",
                        )));
                    }
                }
            }
            let removed = backend.remove_rule(params.id).map_err(|e| {
                Box::new(JsonRpcResponse::err(
                    id.clone(),
                    e.rpc_code(),
                    e.to_string(),
                ))
            })?;
            Ok(json!(RuleRemoveResult {
                id: removed.id,
                removed: true,
            }))
        }
        "ai.list_rules" | "poise.list_rules" => {
            require_cap(id, caps, Capability::ReadTree)?;
            let mut rules = backend.wm().list_semantic_rules();
            if caps.allowed_workspaces.is_some() {
                rules.retain(|r| {
                    r.action
                        .assign_workspace
                        .as_deref()
                        .is_some_and(|ws| caps.allows_workspace(ws))
                });
            }
            Ok(json!(RuleListResult {
                count: rules.len(),
                rules,
            }))
        }
        "ai.export_config" | "poise.export_config" => {
            require_cap(id, caps, Capability::ReadTree)?;
            let params: ExportConfigParams = parse_params(id, &req.params)?;
            let format = match params.format.as_deref() {
                None => ConfigFormat::Json,
                Some(raw) => ConfigFormat::parse(raw).ok_or_else(|| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_INVALID_PARAMS,
                        format!("invalid config format `{raw}` (expected `json` or `toml`)"),
                    ))
                })?,
            };
            let mut profiles = if params.include_builtin_profiles {
                backend.wm().profiles.list()
            } else {
                backend.wm().profiles.list_custom()
            };
            let mut rules = backend.wm().list_semantic_rules();
            if caps.allowed_workspaces.is_some() {
                profiles.retain(|p| {
                    p.workspace
                        .as_deref()
                        .is_some_and(|ws| caps.allows_workspace(ws))
                });
                rules.retain(|r| {
                    r.action
                        .assign_workspace
                        .as_deref()
                        .is_some_and(|ws| caps.allows_workspace(ws))
                });
            }
            let bundle = AiStateBundle::new(profiles, rules);
            let encoded = bundle
                .encode(format)
                .map_err(|msg| Box::new(JsonRpcResponse::err(id.clone(), ERR_INTERNAL, msg)))?;
            Ok(json!(ConfigExportResult {
                format,
                profile_count: bundle.profiles.len(),
                rule_count: bundle.rules.len(),
                bundle,
                encoded,
            }))
        }
        "ai.import_config" | "poise.import_config" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let params: ImportConfigParams = parse_params(id, &req.params)?;
            let format = match params.format.as_deref() {
                None => None,
                Some(raw) => Some(ConfigFormat::parse(raw).ok_or_else(|| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_INVALID_PARAMS,
                        format!("invalid config format `{raw}` (expected `json` or `toml`)"),
                    ))
                })?),
            };
            let bundle = match (params.bundle, params.content) {
                (Some(b), _) => b,
                (None, Some(raw)) => AiStateBundle::decode(&raw, format).map_err(|msg| {
                    Box::new(JsonRpcResponse::err(id.clone(), ERR_INVALID_PARAMS, msg))
                })?,
                (None, None) => {
                    return Err(Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_INVALID_PARAMS,
                        "ai.import_config requires either `bundle` or `content`",
                    )));
                }
            };
            if bundle.rules.iter().any(|r| r.action.annotation.is_some()) {
                require_cap(id, caps, Capability::Annotate)?;
            }
            if caps.allowed_workspaces.is_some() {
                if params.replace {
                    return Err(Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_PERMISSION_DENIED,
                        "workspace-scoped sessions cannot run `ai.import_config` with `replace: true`",
                    )));
                }
                for rule in &bundle.rules {
                    match rule.action.assign_workspace.as_deref() {
                        Some(ws) => require_workspace_scope(id, caps, ws)?,
                        None => {
                            return Err(Box::new(JsonRpcResponse::err(
                                id.clone(),
                                ERR_PERMISSION_DENIED,
                                format!(
                                    "workspace-scoped session cannot import global rule `{}`",
                                    rule.id
                                ),
                            )));
                        }
                    }
                }
                for prof in &bundle.profiles {
                    if let Some(ws) = prof.workspace.as_deref() {
                        require_workspace_scope(id, caps, ws)?;
                    } else if !prof.builtin {
                        return Err(Box::new(JsonRpcResponse::err(
                            id.clone(),
                            ERR_PERMISSION_DENIED,
                            format!(
                                "workspace-scoped session cannot import unscoped profile `{}`",
                                prof.name
                            ),
                        )));
                    }
                }
            }
            let res = backend.import_config(bundle, params.replace).map_err(|e| {
                Box::new(JsonRpcResponse::err(
                    id.clone(),
                    e.rpc_code(),
                    e.to_string(),
                ))
            })?;
            Ok(json!(res))
        }
        "ai.timeline_list" | "poise.timeline_list" => {
            require_cap(id, caps, Capability::ReadTree)?;
            let params: TimelineListParams = parse_params(id, &req.params)?;
            Ok(json!(backend.timeline().list(&params)))
        }
        "ai.timeline_diff" | "poise.timeline_diff" => {
            require_cap(id, caps, Capability::ReadTree)?;
            let params: TimelineDiffParams = parse_params(id, &req.params)?;
            let res = backend
                .timeline()
                .diff_seqs(params.from_seq, params.to_seq)
                .map_err(|e| {
                    let code = match e {
                        TimelineError::NotFound(_) => ERR_NOT_FOUND,
                        TimelineError::EmptyLabel => ERR_INVALID_PARAMS,
                    };
                    Box::new(JsonRpcResponse::err(id.clone(), code, e.to_string()))
                })?;
            Ok(json!(res))
        }
        "ai.timeline_mark" | "poise.timeline_mark" => {
            require_cap(id, caps, Capability::Annotate)?;
            let params: TimelineMarkParams = parse_params(id, &req.params)?;
            let trimmed = params.label.trim();
            if trimmed.is_empty() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_INVALID_PARAMS,
                    TimelineError::EmptyLabel.to_string(),
                )));
            }
            let now = backend.now_ms();
            let snap = poise_wm::WmSnapshot::capture(backend.wm());
            let label = if trimmed.starts_with("mark:") {
                trimmed.to_string()
            } else {
                format!("mark:{trimmed}")
            };
            let keyframe = backend
                .timeline_mut()
                .record_snapshot(now, label, session.agent_id.clone(), snap)
                .clone();
            Ok(json!(TimelineMarkResult { keyframe }))
        }
        "ai.timeline_restore" | "poise.timeline_restore" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            if caps.allowed_workspaces.is_some() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_PERMISSION_DENIED,
                    "workspace-scoped sessions cannot execute global `ai.timeline_restore`",
                )));
            }
            let params: TimelineRestoreParams = parse_params(id, &req.params)?;
            let res = backend
                .restore_timeline_keyframe(
                    params.seq,
                    &session.agent_id,
                    params.dry_run,
                    params.preview,
                )
                .map_err(|e| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        e.rpc_code(),
                        e.to_string(),
                    ))
                })?;
            Ok(json!(res))
        }
        "ai.scrub_timeline" | "poise.scrub_timeline" => {
            require_cap(id, caps, Capability::ReadTree)?;
            let params: TimelineScrubParams = parse_params(id, &req.params)?;
            let res = backend
                .scrub_timeline(params.enabled, params.seq)
                .map_err(|e| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        e.rpc_code(),
                        e.to_string(),
                    ))
                })?;
            Ok(json!(res))
        }
        "ai.get_telemetry" | "poise.get_telemetry" => {
            require_cap(id, caps, Capability::ReadTree)?;
            expire_stale_approvals(backend);
            let now = backend.now_ms();
            let active_scoped = backend.session_registry().active_scoped_session_count(now);
            let pending_approvals = backend.approval_queue().pending_count();
            let open_handoffs = backend.handoff_store().open_count();
            let claimed_handoffs = backend.handoff_store().claimed_count();
            let snap = backend.telemetry().snapshot_full(
                now,
                backend.wm(),
                active_scoped,
                pending_approvals,
                open_handoffs,
                claimed_handoffs,
            );
            Ok(json!(snap))
        }
        "ai.toggle_command_palette" | "poise.toggle_command_palette" => {
            require_cap(id, caps, Capability::ReadTree)?;
            let params: ToggleCommandPaletteParams = parse_params(id, &req.params)?;
            Ok(json!(backend.toggle_command_palette(
                params.enabled,
                params.initial_query
            )))
        }
        "ai.compile_intent" | "poise.compile_intent" => {
            dispatch_compile_intent(id, req, session, backend)
        }
        "ai.set_callouts" | "poise.set_callouts" => {
            require_cap(id, caps, Capability::Annotate)?;
            let params: SetCalloutsParams = parse_params(id, &req.params)?;
            for c in &params.callouts {
                if c.id.trim().is_empty() {
                    return Err(Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_INVALID_PARAMS,
                        "callout `id` must not be empty",
                    )));
                }
                if !backend.wm().window_to_node.contains_key(&c.window_id) {
                    return Err(Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_NOT_FOUND,
                        format!("window {} not found", c.window_id.0),
                    )));
                }
                require_window_in_scope(id, caps, backend.wm(), c.window_id)?;
            }
            if params.replace && caps.allowed_workspaces.is_some() {
                for existing in &backend.overlay_state().callouts {
                    if backend
                        .wm()
                        .window_to_node
                        .contains_key(&existing.window_id)
                    {
                        require_window_in_scope(id, caps, backend.wm(), existing.window_id)?;
                    }
                }
            }
            match backend.set_callouts(params.callouts, params.replace) {
                Ok(res) => {
                    backend.telemetry_mut().record_overlay_update();
                    Ok(json!(res))
                }
                Err(err) => Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    err.rpc_code(),
                    err.to_string(),
                ))),
            }
        }
        "ai.clear_callouts" | "poise.clear_callouts" => {
            require_cap(id, caps, Capability::Annotate)?;
            let params: ClearCalloutsParams = parse_params(id, &req.params)?;
            if let Some(wid) = params.window_id {
                require_window_in_scope(id, caps, backend.wm(), wid)?;
            }
            if caps.allowed_workspaces.is_some() {
                for existing in &backend.overlay_state().callouts {
                    let match_win = params.window_id.is_none_or(|w| existing.window_id == w);
                    let match_id = params
                        .ids
                        .as_ref()
                        .is_none_or(|list| list.iter().any(|cid| cid == &existing.id));
                    if match_win
                        && match_id
                        && backend
                            .wm()
                            .window_to_node
                            .contains_key(&existing.window_id)
                    {
                        require_window_in_scope(id, caps, backend.wm(), existing.window_id)?;
                    }
                }
            }
            match backend.clear_callouts(params.window_id, params.ids) {
                Ok(res) => {
                    backend.telemetry_mut().record_overlay_update();
                    Ok(json!(res))
                }
                Err(err) => Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    err.rpc_code(),
                    err.to_string(),
                ))),
            }
        }
        "ai.list_overlays" | "poise.list_overlays" => {
            require_cap(id, caps, Capability::ReadTree)?;
            let mut snap = backend.list_overlays();
            if caps.allowed_workspaces.is_some() {
                let wm = backend.wm();
                snap.callouts.retain(|c| {
                    window_workspace_name(wm, c.callout.window_id)
                        .is_some_and(|ws| caps.allows_workspace(&ws))
                });
                snap.spotlight.focus_windows.retain(|&w| {
                    window_workspace_name(wm, w).is_some_and(|ws| caps.allows_workspace(&ws))
                });
                snap.spotlight.focus_regions.retain(|&(w, _)| {
                    window_workspace_name(wm, w).is_some_and(|ws| caps.allows_workspace(&ws))
                });
                snap.projected_focus_regions.retain(|r| {
                    window_workspace_name(wm, r.window_id)
                        .is_some_and(|ws| caps.allows_workspace(&ws))
                });
            }
            Ok(json!(snap))
        }
        "ai.set_spotlight" | "poise.set_spotlight" => {
            require_cap(id, caps, Capability::Annotate)?;
            let params: SetSpotlightParams = parse_params(id, &req.params)?;
            let cfg = params.into_config();
            for &wid in &cfg.focus_windows {
                if !backend.wm().window_to_node.contains_key(&wid) {
                    return Err(Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_NOT_FOUND,
                        format!("window {} not found", wid.0),
                    )));
                }
                require_window_in_scope(id, caps, backend.wm(), wid)?;
            }
            for &(wid, _) in &cfg.focus_regions {
                if !backend.wm().window_to_node.contains_key(&wid) {
                    return Err(Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_NOT_FOUND,
                        format!("window {} not found", wid.0),
                    )));
                }
                require_window_in_scope(id, caps, backend.wm(), wid)?;
            }
            if caps.allowed_workspaces.is_some()
                && cfg.focus_windows.is_empty()
                && cfg.focus_regions.is_empty()
            {
                if cfg.enabled {
                    let active_ws = backend
                        .wm()
                        .active_workspace_id()
                        .and_then(|wid| backend.wm().workspaces.get(&wid))
                        .map(|w| w.name.as_str())
                        .unwrap_or("1");
                    require_workspace_scope(id, caps, active_ws)?;
                } else {
                    // Clearing spotlight when active targets lie outside allowed workspaces is denied.
                    for wid in backend.overlay_state().spotlight.referenced_windows() {
                        if backend.wm().window_to_node.contains_key(&wid) {
                            require_window_in_scope(id, caps, backend.wm(), wid)?;
                        }
                    }
                }
            }
            match backend.set_spotlight(cfg) {
                Ok(res) => {
                    backend.telemetry_mut().record_overlay_update();
                    Ok(json!(res))
                }
                Err(err) => Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    err.rpc_code(),
                    err.to_string(),
                ))),
            }
        }
        "ai.start_walkthrough" | "poise.start_walkthrough" => {
            require_cap(id, caps, Capability::Annotate)?;
            let params: StartWalkthroughParams = parse_params(id, &req.params)?;
            let guide = WalkthroughGuide {
                id: params.id,
                title: params.title,
                steps: params.steps,
                active_step: params.active_step.unwrap_or(0),
            };
            if guide.id.trim().is_empty() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_INVALID_PARAMS,
                    "walkthrough `id` must not be empty",
                )));
            }
            if guide.steps.is_empty() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_INVALID_PARAMS,
                    "walkthrough `steps` must contain at least one step",
                )));
            }
            for step in &guide.steps {
                for c in &step.callouts {
                    if c.id.trim().is_empty() {
                        return Err(Box::new(JsonRpcResponse::err(
                            id.clone(),
                            ERR_INVALID_PARAMS,
                            "walkthrough step callout `id` must not be empty",
                        )));
                    }
                }
            }
            for wid in guide.referenced_windows() {
                if !backend.wm().window_to_node.contains_key(&wid) {
                    return Err(Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_NOT_FOUND,
                        format!("window {} not found", wid.0),
                    )));
                }
                require_window_in_scope(id, caps, backend.wm(), wid)?;
            }
            match backend.start_walkthrough(guide) {
                Ok(res) => {
                    backend.telemetry_mut().record_overlay_update();
                    backend.telemetry_mut().record_walkthrough_run();
                    Ok(json!(res))
                }
                Err(err) => Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    err.rpc_code(),
                    err.to_string(),
                ))),
            }
        }
        "ai.step_walkthrough" | "poise.step_walkthrough" => {
            require_cap(id, caps, Capability::Annotate)?;
            let params: StepWalkthroughParams = parse_params(id, &req.params)?;
            if caps.allowed_workspaces.is_some()
                && let Some(guide) = &backend.overlay_state().walkthrough
            {
                for wid in guide.referenced_windows() {
                    if backend.wm().window_to_node.contains_key(&wid) {
                        require_window_in_scope(id, caps, backend.wm(), wid)?;
                    }
                }
            }
            match backend.step_walkthrough(params.direction, params.index) {
                Ok(res) => {
                    backend.telemetry_mut().record_overlay_update();
                    Ok(json!(res))
                }
                Err(err) => Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    err.rpc_code(),
                    err.to_string(),
                ))),
            }
        }
        "ai.stop_walkthrough" | "poise.stop_walkthrough" => {
            require_cap(id, caps, Capability::Annotate)?;
            if caps.allowed_workspaces.is_some()
                && let Some(guide) = &backend.overlay_state().walkthrough
            {
                for wid in guide.referenced_windows() {
                    if backend.wm().window_to_node.contains_key(&wid) {
                        require_window_in_scope(id, caps, backend.wm(), wid)?;
                    }
                }
            }
            let res = backend.stop_walkthrough();
            backend.telemetry_mut().record_overlay_update();
            Ok(json!(res))
        }
        "ai.list_approvals" | "poise.list_approvals" => {
            require_cap(id, caps, Capability::ReadTree)?;
            expire_stale_approvals(backend);
            let params: ListApprovalsParams = parse_params(id, &req.params)?;
            let status_filter = match params.status.as_deref() {
                None => None,
                Some(raw) => Some(ApprovalStatus::parse(raw).ok_or_else(|| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_INVALID_PARAMS,
                        format!(
                            "invalid approval status `{raw}` (expected pending, approved, rejected, or expired)"
                        ),
                    ))
                })?),
            };
            let restrict = if session.can_administer_tokens() {
                None
            } else {
                Some(session.agent_id.as_str())
            };
            let res =
                backend
                    .approval_queue()
                    .list(status_filter, params.agent_id.as_deref(), restrict);
            Ok(json!(res))
        }
        "ai.approve_request" | "poise.approve_request" => {
            if !session.can_administer_tokens() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_PERMISSION_DENIED,
                    "only unrestricted local admin sessions may approve pending requests",
                )));
            }
            expire_stale_approvals(backend);
            let params: ApproveRequestParams = parse_params(id, &req.params)?;
            let pending_req = backend
                .approval_queue()
                .get(&params.id)
                .cloned()
                .ok_or_else(|| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_NOT_FOUND,
                        format!("approval request `{}` not found", params.id),
                    ))
                })?;
            if !pending_req.is_pending() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_INVALID_PARAMS,
                    format!(
                        "approval request `{}` is already {}",
                        pending_req.id,
                        pending_req.status.as_str()
                    ),
                )));
            }

            // Restore temporary NeedsApproval tags before replaying the queued action.
            backend
                .restore_approval_annotations(&pending_req.previous_annotations, &pending_req.id);

            // Replay the exact queued RPC atomically with bypass_gates=true.
            let replay_params: Value =
                serde_json::from_str(&pending_req.params_json).map_err(|err| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_INTERNAL,
                        format!("failed to parse queued approval params: {err}"),
                    ))
                })?;
            let replay_req = JsonRpcRequest {
                jsonrpc: JSONRPC_VERSION.to_string(),
                id: Some(id.clone()),
                method: pending_req.method.clone(),
                params: replay_params,
            };
            let mut replay_caps = pending_req
                .requester_capabilities
                .clone()
                .unwrap_or_else(AgentCapabilities::full);
            replay_caps.require_approval_for.clear();
            let mut replay_session = SessionIdentity {
                session_id: session.session_id,
                agent_id: pending_req.agent_id.clone(),
                token_id: pending_req.token_id.clone(),
                preset: None,
                is_admin: pending_req.token_id.is_none(),
                capabilities: replay_caps,
                connected_at_ms: session.connected_at_ms,
            };

            backend.set_active_actor(Some(pending_req.agent_id.clone()));
            let exec_result =
                dispatch_rpc_inner(id, &replay_req, &mut replay_session, backend, true);
            backend.set_active_actor(Some(session.agent_id.clone()));

            let exec_value = exec_result?;

            let now_ms = backend.now_ms();
            let resolved = backend
                .approval_queue_mut()
                .mark_approved(&pending_req.id, session.agent_id.clone(), now_ms)
                .map_err(|msg| Box::new(JsonRpcResponse::err(id.clone(), ERR_INTERNAL, msg)))?;
            backend.audit_journal_mut().record(
                now_ms,
                resolved.agent_id.clone(),
                resolved.token_id.clone(),
                resolved.method.clone(),
                resolved.target_workspace.clone(),
                resolved.target_windows.clone(),
                AuditOutcome::Allowed,
                Some(format!(
                    "approved via {} by {}",
                    resolved.id, session.agent_id
                )),
            );
            backend.telemetry_mut().record_approval_resolved(true);
            backend.emit_approval_event("approval.resolved", &resolved);

            Ok(json!(ApprovalResolveResult {
                id: resolved.id,
                status: resolved.status,
                method: resolved.method,
                agent_id: resolved.agent_id,
                summary: resolved.summary,
                reason: resolved.reason,
                execution_result: Some(exec_value),
            }))
        }
        "ai.reject_request" | "poise.reject_request" => {
            if !session.can_administer_tokens() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_PERMISSION_DENIED,
                    "only unrestricted local admin sessions may reject pending requests",
                )));
            }
            expire_stale_approvals(backend);
            let params: RejectRequestParams = parse_params(id, &req.params)?;
            let now_ms = backend.now_ms();
            let existing = backend.approval_queue().get(&params.id).cloned();
            let Some(existing) = existing else {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_NOT_FOUND,
                    format!("approval request `{}` not found", params.id),
                )));
            };
            if !existing.is_pending() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_INVALID_PARAMS,
                    format!(
                        "approval request `{}` is already {}",
                        existing.id,
                        existing.status.as_str()
                    ),
                )));
            }
            let resolved = backend
                .approval_queue_mut()
                .mark_rejected(
                    &params.id,
                    params.reason.clone(),
                    session.agent_id.clone(),
                    now_ms,
                )
                .map_err(|msg| Box::new(JsonRpcResponse::err(id.clone(), ERR_INTERNAL, msg)))?;
            backend.restore_approval_annotations(&resolved.previous_annotations, &resolved.id);
            let detail = match resolved.reason.as_deref() {
                Some(r) if !r.trim().is_empty() => {
                    format!(
                        "approval `{}` rejected by {}: {r}",
                        resolved.id, session.agent_id
                    )
                }
                _ => format!(
                    "approval `{}` rejected by {}",
                    resolved.id, session.agent_id
                ),
            };
            backend.audit_journal_mut().record(
                now_ms,
                resolved.agent_id.clone(),
                resolved.token_id.clone(),
                resolved.method.clone(),
                resolved.target_workspace.clone(),
                resolved.target_windows.clone(),
                AuditOutcome::Denied,
                Some(detail),
            );
            backend.telemetry_mut().record_approval_resolved(false);
            backend.emit_approval_event("approval.resolved", &resolved);

            Ok(json!(ApprovalResolveResult {
                id: resolved.id,
                status: resolved.status,
                method: resolved.method,
                agent_id: resolved.agent_id,
                summary: resolved.summary,
                reason: resolved.reason,
                execution_result: None,
            }))
        }
        "ai.set_focus_guard" | "poise.set_focus_guard" => {
            if !session.can_administer_tokens() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_PERMISSION_DENIED,
                    "only unrestricted local admin sessions may configure Focus Guard",
                )));
            }
            let params: SetFocusGuardParams = parse_params(id, &req.params)?;
            let status = backend.set_focus_guard(params);
            Ok(json!(status))
        }
        "ai.get_focus_guard" | "poise.get_focus_guard" => {
            require_cap(id, caps, Capability::ReadTree)?;
            let status = backend.wm().focus_guard.status(backend.now_ms());
            Ok(json!(status))
        }
        "ai.describe_capabilities" | "poise.describe_capabilities" => {
            expire_stale_approvals(backend);
            let now_ms = backend.now_ms();
            let focus_guard = backend.wm().focus_guard.status(now_ms);
            let pending_approvals = backend.approval_queue().pending_count();
            let open_handoffs = backend
                .handoff_store()
                .list(None, None, None, caps.allowed_workspaces.as_deref())
                .open_count;
            let claimed_handoffs = backend
                .handoff_store()
                .list(None, None, None, caps.allowed_workspaces.as_deref())
                .claimed_count;
            let profiles: Vec<String> = backend
                .wm()
                .list_profiles()
                .into_iter()
                .map(|p| p.name)
                .collect();
            let recipes: Vec<String> = WorkspaceRecipe::all()
                .iter()
                .map(|r| r.name().to_string())
                .collect();
            let role_presets: Vec<RolePresetSummary> = AgentRolePreset::ALL
                .into_iter()
                .map(AgentRolePreset::summary)
                .collect();
            let mcp_tool_count = crate::mcp::mcp_tool_definitions().len();
            let mcp_resource_count = crate::mcp::mcp_resource_definitions().len();
            Ok(json!(DescribeCapabilitiesResult {
                protocol_version: AI_PROTOCOL_VERSION.to_string(),
                mcp_protocol_version: crate::mcp::MCP_PROTOCOL_VERSION.to_string(),
                server_version: env!("CARGO_PKG_VERSION").to_string(),
                agent_id: session.agent_id.clone(),
                token_id: session.token_id.clone(),
                preset: session.preset,
                is_admin: session.is_admin,
                capabilities: session.capabilities.clone(),
                allowed_workspaces: session.capabilities.allowed_workspaces.clone(),
                require_approval_for: session.capabilities.require_approval_for.clone(),
                focus_guard,
                pending_approvals,
                open_handoffs,
                claimed_handoffs,
                role_presets,
                profiles,
                recipes,
                mcp_tool_count,
                mcp_resource_count,
            }))
        }
        "ai.create_handoff" | "poise.create_handoff" => {
            require_cap(id, caps, Capability::Annotate)?;
            let params: CreateHandoffParams = parse_params(id, &req.params)?;
            require_workspace_scope(id, caps, &params.workspace)?;
            for &win in &params.windows {
                require_window_in_scope(id, caps, backend.wm(), win)?;
            }
            let now_ms = backend.now_ms();
            let packet = backend
                .handoff_store_mut()
                .create(
                    session.agent_id.clone(),
                    params.to_agent,
                    params.workspace,
                    params.windows,
                    params.summary,
                    params.checklist,
                    now_ms,
                )
                .map_err(|err| handoff_err_to_rpc(id, err))?;
            backend.telemetry_mut().record_handoff_created();
            backend.emit_handoff_event("handoff.created", &packet);
            Ok(json!(packet))
        }
        "ai.list_handoffs" | "poise.list_handoffs" => {
            require_cap(id, caps, Capability::ReadTree)?;
            let params: ListHandoffsParams = parse_params(id, &req.params)?;
            if let Some(ws) = params.workspace.as_deref() {
                require_workspace_scope(id, caps, ws)?;
            }
            let state_filter = match params.state.as_deref() {
                None => None,
                Some(raw) => Some(HandoffState::parse(raw).ok_or_else(|| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_INVALID_PARAMS,
                        format!(
                            "invalid handoff state `{raw}` (expected open, claimed, completed, or cancelled)"
                        ),
                    ))
                })?),
            };
            let res = backend.handoff_store().list(
                params.to_agent.as_deref(),
                params.workspace.as_deref(),
                state_filter,
                caps.allowed_workspaces.as_deref(),
            );
            Ok(json!(res))
        }
        "ai.claim_handoff" | "poise.claim_handoff" => {
            require_cap(id, caps, Capability::Annotate)?;
            let params: ClaimHandoffParams = parse_params(id, &req.params)?;
            let workspace = backend
                .handoff_store()
                .get(&params.id)
                .map(|p| p.workspace.clone())
                .ok_or_else(|| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_NOT_FOUND,
                        format!("handoff packet `{}` not found", params.id),
                    ))
                })?;
            require_workspace_scope(id, caps, &workspace)?;
            let now_ms = backend.now_ms();
            let packet = backend
                .handoff_store_mut()
                .claim(&params.id, &session.agent_id, session.is_admin, now_ms)
                .map_err(|err| handoff_err_to_rpc(id, err))?;
            backend.telemetry_mut().record_handoff_claimed();
            backend.emit_handoff_event("handoff.claimed", &packet);
            Ok(json!(packet))
        }
        "ai.complete_handoff" | "poise.complete_handoff" => {
            require_cap(id, caps, Capability::Annotate)?;
            let params: CompleteHandoffParams = parse_params(id, &req.params)?;
            let workspace = backend
                .handoff_store()
                .get(&params.id)
                .map(|p| p.workspace.clone())
                .ok_or_else(|| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_NOT_FOUND,
                        format!("handoff packet `{}` not found", params.id),
                    ))
                })?;
            require_workspace_scope(id, caps, &workspace)?;
            let now_ms = backend.now_ms();
            let packet = backend
                .handoff_store_mut()
                .complete(
                    &params.id,
                    &session.agent_id,
                    session.is_admin,
                    params.resolution,
                    params.cancel,
                    now_ms,
                )
                .map_err(|err| handoff_err_to_rpc(id, err))?;
            backend.telemetry_mut().record_handoff_completed();
            let kind = if packet.state == HandoffState::Cancelled {
                "handoff.cancelled"
            } else {
                "handoff.completed"
            };
            backend.emit_handoff_event(kind, &packet);
            Ok(json!(packet))
        }
        other => Err(Box::new(JsonRpcResponse::err(
            id.clone(),
            ERR_METHOD_NOT_FOUND,
            format!("method not found: `{other}`"),
        ))),
    }
}

fn handoff_err_to_rpc(id: &Value, err: HandoffError) -> Box<JsonRpcResponse> {
    let code = match err {
        HandoffError::InvalidParams(_) => ERR_INVALID_PARAMS,
        HandoffError::NotFound(_) => ERR_NOT_FOUND,
        HandoffError::PermissionDenied(_) => ERR_PERMISSION_DENIED,
    };
    Box::new(JsonRpcResponse::err(id.clone(), code, err.to_string()))
}

fn dispatch_compile_intent<B: AiControlBackend>(
    id: &Value,
    req: &JsonRpcRequest,
    session: &mut SessionIdentity,
    backend: &mut B,
) -> Result<Value, Box<JsonRpcResponse>> {
    require_cap(id, &session.capabilities, Capability::ReadTree)?;
    let params: CompileIntentParams = parse_params(id, &req.params)?;

    // Build a workspace-scoped snapshot so scoped agents can only compile intents against
    // windows and workspaces inside their authorized sandbox.
    let mut snap = backend.snapshot();
    if session.capabilities.allowed_workspaces.is_some() {
        snap.workspaces
            .retain(|ws| session.capabilities.allows_workspace(&ws.name));
        snap.windows
            .retain(|w| session.capabilities.allows_workspace(&w.workspace));
        if let Some(fw) = snap.focused_window
            && !snap.windows.iter().any(|w| w.id == fw)
        {
            snap.focused_window = snap.windows.first().map(|w| w.id);
        }
        if let Some(active) = snap.active_workspace.as_deref()
            && !session.capabilities.allows_workspace(active)
        {
            snap.active_workspace = snap.workspaces.first().map(|ws| ws.name.clone());
        }
    }

    let known_profiles: Vec<String> = backend
        .wm()
        .profiles
        .list()
        .into_iter()
        .map(|p| p.name.clone())
        .collect();

    let compiled =
        compile_intent_with_profiles(&params.text, &snap, &known_profiles).map_err(|err| {
            let code = match err {
                IntentCompileError::WindowNotFound(_) => ERR_NOT_FOUND,
                IntentCompileError::EmptyInput
                | IntentCompileError::UnrecognizedIntent(_)
                | IntentCompileError::MissingArgument(_)
                | IntentCompileError::InvalidParameter(_) => ERR_INVALID_PARAMS,
            };
            Box::new(JsonRpcResponse::err(id.clone(), code, err.to_string()))
        })?;

    // Determine effective mode: dry_run > preview > execute (default true when neither dry_run nor preview).
    let effective_dry_run = params.dry_run || (!params.preview && params.execute == Some(false));
    let effective_preview = !effective_dry_run && params.preview;
    let effective_execute =
        !effective_dry_run && !effective_preview && params.execute.unwrap_or(true);

    // Enforce exact capability & workspace scope for the compiled action even during dry_run/preview.
    enforce_intent_action_policy(id, &session.capabilities, backend.wm(), &compiled.plan)?;

    let invoke_inner =
        |method: &str, inner_params: Value, session: &mut SessionIdentity, backend: &mut B| {
            let inner_req = JsonRpcRequest {
                jsonrpc: JSONRPC_VERSION.to_string(),
                id: Some(id.clone()),
                method: method.to_string(),
                params: inner_params,
            };
            dispatch_rpc_inner(id, &inner_req, session, backend, false)
        };

    let (diff, composition_mode, checkpoint_id, inner_result) = match &compiled.plan {
        IntentAction::SolveLayout(spec) => {
            let val = invoke_inner(
                "ai.solve_layout",
                json!({
                    "workspace": spec.workspace,
                    "constraints": spec.constraints,
                    "label": spec.label.clone().unwrap_or_else(|| format!("intent:{}", compiled.summary)),
                    "dry_run": effective_dry_run,
                    "preview": effective_preview,
                }),
                session,
                backend,
            )?;
            let diff = val
                .get("diff")
                .cloned()
                .and_then(|v| serde_json::from_value::<LayoutDiff>(v).ok());
            let mode = val
                .get("composition_mode")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let cp = val.get("checkpoint_id").and_then(Value::as_u64);
            (diff, mode, cp, Some(val))
        }
        IntentAction::ApplyProfile { name, workspace } => {
            let val = invoke_inner(
                "ai.apply_profile",
                json!({
                    "name": name,
                    "workspace": workspace,
                    "dry_run": effective_dry_run,
                    "preview": effective_preview,
                }),
                session,
                backend,
            )?;
            let diff = val
                .get("diff")
                .cloned()
                .and_then(|v| serde_json::from_value::<LayoutDiff>(v).ok());
            let mode = val
                .get("composition_mode")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let cp = val.get("checkpoint_id").and_then(Value::as_u64);
            (diff, mode, cp, Some(val))
        }
        IntentAction::ApplyRecipe {
            recipe,
            workspace,
            target_window,
        } => {
            if effective_preview {
                let val = invoke_inner(
                    "ai.preview_layout",
                    json!({
                        "recipe": recipe,
                        "workspace": workspace,
                        "target_window": target_window,
                        "label": format!("intent:recipe:{recipe}"),
                    }),
                    session,
                    backend,
                )?;
                let diff = val
                    .get("diff")
                    .cloned()
                    .and_then(|v| serde_json::from_value::<LayoutDiff>(v).ok());
                let mode = val
                    .get("composition_mode")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                (diff, mode, None, Some(val))
            } else {
                let val = invoke_inner(
                    "ai.apply_recipe",
                    json!({
                        "recipe": recipe,
                        "workspace": workspace,
                        "target_window": target_window,
                        "dry_run": effective_dry_run,
                    }),
                    session,
                    backend,
                )?;
                let diff = val
                    .get("diff")
                    .cloned()
                    .and_then(|v| serde_json::from_value::<LayoutDiff>(v).ok());
                let cp = val.get("checkpoint_id").and_then(Value::as_u64);
                (diff, None, cp, Some(val))
            }
        }
        _ if !effective_execute => (None, None, None, None),
        IntentAction::PeekWorkspace { workspace, style } => {
            let val = invoke_inner(
                "ai.peek_workspace",
                json!({
                    "workspace": workspace,
                    "style": style,
                }),
                session,
                backend,
            )?;
            let mode = val
                .get("composition_mode")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            (None, mode, None, Some(val))
        }
        IntentAction::AddRule { rule } => {
            let val = invoke_inner(
                "ai.add_rule",
                json!({
                    "id": rule.id,
                    "description": rule.description,
                    "matcher": rule.matcher,
                    "action": rule.action,
                    "priority": rule.priority,
                }),
                session,
                backend,
            )?;
            (None, None, None, Some(val))
        }
        IntentAction::Undo { steps } => {
            let mut last_val = None;
            let mut applied_steps = 0u32;
            for _ in 0..(*steps).max(1) {
                let val = invoke_inner("poise.undo", json!({}), session, backend)?;
                let applied = val.get("applied").and_then(Value::as_bool).unwrap_or(false);
                last_val = Some(val);
                if applied {
                    applied_steps += 1;
                } else {
                    break;
                }
            }
            let summary_val = json!({
                "requested_steps": steps,
                "applied_steps": applied_steps,
                "last": last_val,
            });
            (None, None, None, Some(summary_val))
        }
        IntentAction::Redo { steps } => {
            let mut last_val = None;
            let mut applied_steps = 0u32;
            for _ in 0..(*steps).max(1) {
                let val = invoke_inner("poise.redo", json!({}), session, backend)?;
                let applied = val.get("applied").and_then(Value::as_bool).unwrap_or(false);
                last_val = Some(val);
                if applied {
                    applied_steps += 1;
                } else {
                    break;
                }
            }
            let summary_val = json!({
                "requested_steps": steps,
                "applied_steps": applied_steps,
                "last": last_val,
            });
            (None, None, None, Some(summary_val))
        }
        IntentAction::ScrubTimeline { enabled, seq } => {
            let val = invoke_inner(
                "ai.scrub_timeline",
                json!({
                    "enabled": enabled,
                    "seq": seq,
                }),
                session,
                backend,
            )?;
            let mode = val
                .get("composition_mode")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            (None, mode, None, Some(val))
        }
        IntentAction::TimelineMark { label } => {
            let val = invoke_inner(
                "ai.timeline_mark",
                json!({ "label": label }),
                session,
                backend,
            )?;
            (None, None, None, Some(val))
        }
        IntentAction::AnnotateWindow {
            window_id,
            badge,
            status,
            owner,
            clear,
        } => {
            let val = invoke_inner(
                "poise.annotate_window",
                json!({
                    "window_id": window_id,
                    "badge": badge,
                    "status": status,
                    "owner": owner,
                    "clear": clear,
                }),
                session,
                backend,
            )?;
            (None, None, None, Some(val))
        }
        IntentAction::ToggleOverview { enabled } => {
            let val = invoke_inner(
                "poise.toggle_overview",
                json!({ "enabled": enabled }),
                session,
                backend,
            )?;
            let mode = val
                .get("composition_mode")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            (None, mode, None, Some(val))
        }
        IntentAction::ToggleAgentHud { enabled } => {
            let val = invoke_inner(
                "ai.toggle_agent_hud",
                json!({ "enabled": enabled }),
                session,
                backend,
            )?;
            let mode = val
                .get("composition_mode")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            (None, mode, None, Some(val))
        }
        IntentAction::CaptureWindow {
            window_id,
            max_width,
        } => {
            let val = invoke_inner(
                "poise.capture_window",
                json!({
                    "window_id": window_id,
                    "max_width": max_width,
                }),
                session,
                backend,
            )?;
            (None, None, None, Some(val))
        }
        IntentAction::FocusWindow { window_id } => {
            let val = invoke_inner(
                "poise.focus_window",
                json!({ "window_id": window_id }),
                session,
                backend,
            )?;
            (None, None, None, Some(val))
        }
        IntentAction::SetSpotlight {
            enabled,
            dim_opacity,
            focus_windows,
        } => {
            let val = invoke_inner(
                "ai.set_spotlight",
                json!({
                    "enabled": enabled,
                    "dim_opacity": dim_opacity,
                    "focus_windows": focus_windows,
                }),
                session,
                backend,
            )?;
            (None, None, None, Some(val))
        }
        IntentAction::ClearCallouts { window_id } => {
            let val = invoke_inner(
                "ai.clear_callouts",
                json!({ "window_id": window_id }),
                session,
                backend,
            )?;
            (None, None, None, Some(val))
        }
        IntentAction::AddCallout {
            window_id,
            callout_kind,
            accent,
            label,
        } => {
            let win_rect = backend
                .wm()
                .window_rect(WindowId(*window_id))
                .unwrap_or_else(|| poise_math::Rect::new(0.0, 0.0, 400.0, 300.0));
            let region = poise_math::Rect::new(
                (win_rect.w * 0.06).min(24.0),
                (win_rect.h * 0.08).min(24.0),
                (win_rect.w * 0.88).max(40.0).min(win_rect.w),
                (win_rect.h * 0.84).max(32.0).min(win_rect.h),
            );
            let callout = SpatialCallout {
                id: format!("intent-callout-{window_id}"),
                window_id: WindowId(*window_id),
                region,
                kind: *callout_kind,
                accent: *accent,
                label: label.clone(),
                step_index: None,
                expires_at_ms: None,
            };
            let val = invoke_inner(
                "ai.set_callouts",
                json!({
                    "callouts": [callout],
                    "replace": false,
                }),
                session,
                backend,
            )?;
            (None, None, None, Some(val))
        }
        IntentAction::StopWalkthrough => {
            let val = invoke_inner("ai.stop_walkthrough", json!({}), session, backend)?;
            (None, None, None, Some(val))
        }
        IntentAction::SetFocusGuard {
            enabled,
            cooldown_ms,
        } => {
            let val = invoke_inner(
                "ai.set_focus_guard",
                json!({
                    "enabled": enabled,
                    "cooldown_ms": cooldown_ms,
                }),
                session,
                backend,
            )?;
            (None, None, None, Some(val))
        }
        IntentAction::ListApprovals { status } => {
            let val = invoke_inner(
                "ai.list_approvals",
                json!({ "status": status }),
                session,
                backend,
            )?;
            (None, None, None, Some(val))
        }
        IntentAction::ApproveRequest { id: req_id } => {
            expire_stale_approvals(backend);
            let target_id = match req_id {
                Some(explicit) => explicit.clone(),
                None => backend
                    .approval_queue()
                    .latest_pending()
                    .map(|r| r.id.clone())
                    .ok_or_else(|| {
                        Box::new(JsonRpcResponse::err(
                            id.clone(),
                            ERR_NOT_FOUND,
                            "no pending approval requests found",
                        ))
                    })?,
            };
            let val = invoke_inner(
                "ai.approve_request",
                json!({ "id": target_id }),
                session,
                backend,
            )?;
            (None, None, None, Some(val))
        }
        IntentAction::RejectRequest { id: req_id, reason } => {
            expire_stale_approvals(backend);
            let target_id = match req_id {
                Some(explicit) => explicit.clone(),
                None => backend
                    .approval_queue()
                    .latest_pending()
                    .map(|r| r.id.clone())
                    .ok_or_else(|| {
                        Box::new(JsonRpcResponse::err(
                            id.clone(),
                            ERR_NOT_FOUND,
                            "no pending approval requests found",
                        ))
                    })?,
            };
            let val = invoke_inner(
                "ai.reject_request",
                json!({ "id": target_id, "reason": reason }),
                session,
                backend,
            )?;
            (None, None, None, Some(val))
        }
    };

    let executed = effective_execute && inner_result.is_some();
    backend.telemetry_mut().record_intent(executed);

    Ok(json!(CompileIntentResult {
        text: params.text,
        compiled,
        dry_run: effective_dry_run,
        preview: effective_preview,
        executed,
        diff,
        composition_mode,
        checkpoint_id,
        result: inner_result,
    }))
}

fn enforce_intent_action_policy(
    id: &Value,
    caps: &AgentCapabilities,
    wm: &WmState,
    action: &IntentAction,
) -> Result<(), Box<JsonRpcResponse>> {
    match action {
        IntentAction::SolveLayout(spec) => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            if let Some(ws) = spec.workspace.as_deref() {
                require_workspace_scope(id, caps, ws)?;
            }
            for c in &spec.constraints {
                require_window_in_scope(id, caps, wm, c.window_id)?;
            }
        }
        IntentAction::ApplyProfile { workspace, .. } => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            if let Some(ws) = workspace.as_deref() {
                require_workspace_scope(id, caps, ws)?;
            }
        }
        IntentAction::ApplyRecipe {
            workspace,
            target_window,
            ..
        } => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            if let Some(ws) = workspace.as_deref() {
                require_workspace_scope(id, caps, ws)?;
            }
            if let Some(tw) = target_window {
                require_window_in_scope(id, caps, wm, WindowId(*tw))?;
            }
        }
        IntentAction::PeekWorkspace { workspace, .. } => {
            require_cap(id, caps, Capability::ReadTree)?;
            if let Some(ws) = workspace.as_deref() {
                require_workspace_scope(id, caps, ws)?;
            }
        }
        IntentAction::AddRule { rule } => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            if let Some(ws) = rule.action.assign_workspace.as_deref() {
                require_workspace_scope(id, caps, ws)?;
            }
        }
        IntentAction::Undo { .. } | IntentAction::Redo { .. } => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            if caps.allowed_workspaces.is_some() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_PERMISSION_DENIED,
                    "workspace-scoped sessions cannot execute global undo/redo intents",
                )));
            }
        }
        IntentAction::ScrubTimeline { .. } => {
            require_cap(id, caps, Capability::ReadTree)?;
        }
        IntentAction::TimelineMark { .. } => {
            require_cap(id, caps, Capability::Annotate)?;
        }
        IntentAction::AnnotateWindow { window_id, .. } => {
            require_cap(id, caps, Capability::Annotate)?;
            require_window_in_scope(id, caps, wm, WindowId(*window_id))?;
        }
        IntentAction::ToggleOverview { .. } | IntentAction::ToggleAgentHud { .. } => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
        }
        IntentAction::CaptureWindow { window_id, .. } => {
            require_cap(id, caps, Capability::CaptureWindow)?;
            require_window_in_scope(id, caps, wm, WindowId(*window_id))?;
        }
        IntentAction::FocusWindow { window_id } => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            require_window_in_scope(id, caps, wm, WindowId(*window_id))?;
        }
        IntentAction::SetSpotlight { focus_windows, .. } => {
            require_cap(id, caps, Capability::Annotate)?;
            for &wid in focus_windows {
                require_window_in_scope(id, caps, wm, WindowId(wid))?;
            }
        }
        IntentAction::ClearCallouts { window_id } => {
            require_cap(id, caps, Capability::Annotate)?;
            if let Some(wid) = window_id {
                require_window_in_scope(id, caps, wm, WindowId(*wid))?;
            }
        }
        IntentAction::AddCallout { window_id, .. } => {
            require_cap(id, caps, Capability::Annotate)?;
            require_window_in_scope(id, caps, wm, WindowId(*window_id))?;
        }
        IntentAction::StopWalkthrough => {
            require_cap(id, caps, Capability::Annotate)?;
        }
        IntentAction::SetFocusGuard { .. }
        | IntentAction::ApproveRequest { .. }
        | IntentAction::RejectRequest { .. } => {
            if caps.allowed_workspaces.is_some() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_PERMISSION_DENIED,
                    "workspace-scoped sessions cannot execute admin approval or Focus Guard intents",
                )));
            }
        }
        IntentAction::ListApprovals { .. } => {
            require_cap(id, caps, Capability::ReadTree)?;
        }
    }
    Ok(())
}

#[derive(Debug, Error)]
pub enum AiClientError {
    #[error("POISE_AI_SOCK environment variable is not set")]
    MissingSocketEnv,
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("RPC error ({code}): {message}")]
    Rpc { code: i32, message: String },
    #[error("empty response from POISE_AI_SOCK")]
    EmptyResponse,
}

/// Synchronous newline-delimited JSON-RPC 2.0 client for `POISE_AI_SOCK` with streaming
/// notification support.
pub struct AiClient {
    reader: BufReader<UnixStream>,
    next_id: u64,
    pending_notifications: VecDeque<AiEvent>,
}

impl AiClient {
    pub fn connect(path: impl AsRef<Path>) -> Result<Self, AiClientError> {
        let stream = UnixStream::connect(path)?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        stream.set_write_timeout(Some(Duration::from_secs(10)))?;
        Ok(Self {
            reader: BufReader::new(stream),
            next_id: 1,
            pending_notifications: VecDeque::new(),
        })
    }

    pub fn connect_env() -> Result<Self, AiClientError> {
        let sock = std::env::var("POISE_AI_SOCK").map_err(|_| AiClientError::MissingSocketEnv)?;
        Self::connect(sock)
    }

    /// Connect to `path` and immediately authenticate with `token` when provided and non-empty.
    pub fn connect_with_token(
        path: impl AsRef<Path>,
        token: Option<&str>,
    ) -> Result<Self, AiClientError> {
        let mut client = Self::connect(path)?;
        if let Some(tok) = token.map(str::trim).filter(|t| !t.is_empty()) {
            client.authenticate(tok)?;
        }
        Ok(client)
    }

    /// Read the optional `POISE_AI_TOKEN` bearer token from the process environment.
    #[must_use]
    pub fn env_token() -> Option<String> {
        std::env::var("POISE_AI_TOKEN")
            .ok()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
    }

    /// Connect using `POISE_AI_SOCK` and automatically authenticate if `POISE_AI_TOKEN` is set.
    pub fn connect_env_with_token() -> Result<Self, AiClientError> {
        let sock = std::env::var("POISE_AI_SOCK").map_err(|_| AiClientError::MissingSocketEnv)?;
        let token = Self::env_token();
        Self::connect_with_token(sock, token.as_deref())
    }

    pub fn set_read_timeout(&mut self, timeout: Option<Duration>) -> std::io::Result<()> {
        self.reader.get_mut().set_read_timeout(timeout)
    }

    /// Drain any `poise.event` notifications buffered while awaiting synchronous RPC replies.
    pub fn drain_buffered_events(&mut self) -> Vec<AiEvent> {
        self.pending_notifications.drain(..).collect()
    }

    /// Block until the next `poise.event` notification arrives on this subscribed connection.
    pub fn next_event(&mut self) -> Result<AiEvent, AiClientError> {
        if let Some(ev) = self.pending_notifications.pop_front() {
            return Ok(ev);
        }
        let mut line = String::new();
        loop {
            line.clear();
            let n = self.reader.read_line(&mut line)?;
            if n == 0 {
                return Err(AiClientError::EmptyResponse);
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let notif: JsonRpcNotification = serde_json::from_str(trimmed)?;
            if notif.method == AI_EVENT_NOTIFICATION_METHOD {
                let ev: AiEvent = serde_json::from_value(notif.params)?;
                return Ok(ev);
            }
        }
    }

    pub fn call_raw(&mut self, method: &str, params: Value) -> Result<Value, AiClientError> {
        let id = self.next_id;
        self.next_id += 1;
        let req = JsonRpcRequest {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id: Some(json!(id)),
            method: method.to_string(),
            params,
        };
        let mut encoded = serde_json::to_string(&req)?;
        encoded.push('\n');
        self.reader.get_mut().write_all(encoded.as_bytes())?;
        self.reader.get_mut().flush()?;

        let mut line = String::new();
        loop {
            line.clear();
            let n = self.reader.read_line(&mut line)?;
            if n == 0 {
                return Err(AiClientError::EmptyResponse);
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let val: Value = serde_json::from_str(trimmed)?;
            // Server-pushed JSON-RPC 2.0 notifications carry `method` and no `id`.
            if val.get("id").is_none() && val.get("method").is_some() {
                if let Ok(notif) = serde_json::from_value::<JsonRpcNotification>(val)
                    && notif.method == AI_EVENT_NOTIFICATION_METHOD
                    && let Ok(ev) = serde_json::from_value::<AiEvent>(notif.params)
                {
                    self.pending_notifications.push_back(ev);
                }
                continue;
            }
            let resp: JsonRpcResponse = serde_json::from_value(val)?;
            if let Some(err) = resp.error {
                return Err(AiClientError::Rpc {
                    code: err.code,
                    message: err.message,
                });
            }
            return Ok(resp.result.unwrap_or(Value::Null));
        }
    }

    pub fn hello(
        &mut self,
        capabilities: Option<AgentCapabilities>,
    ) -> Result<HelloResult, AiClientError> {
        let val = self.call_raw("poise.hello", json!({ "capabilities": capabilities }))?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn get_desktop(&mut self) -> Result<SemanticDesktopSnapshot, AiClientError> {
        let val = self.call_raw("poise.get_desktop", json!({}))?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn list_windows(
        &mut self,
        workspace: Option<&str>,
        app_id: Option<&str>,
    ) -> Result<Vec<SemanticWindow>, AiClientError> {
        let val = self.call_raw(
            "poise.list_windows",
            json!({ "workspace": workspace, "app_id": app_id }),
        )?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn get_history(&mut self) -> Result<HistorySummary, AiClientError> {
        let val = self.call_raw("poise.get_history", json!({}))?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn capture_window(
        &mut self,
        window_id: u64,
        max_width: Option<u32>,
    ) -> Result<WindowCaptureResult, AiClientError> {
        let val = self.call_raw(
            "poise.capture_window",
            json!({ "window_id": window_id, "max_width": max_width }),
        )?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn focus_window(&mut self, window_id: u64) -> Result<TransactionResult, AiClientError> {
        let val = self.call_raw("poise.focus_window", json!({ "window_id": window_id }))?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn run_commands(
        &mut self,
        commands: &str,
        label: Option<&str>,
        dry_run: bool,
    ) -> Result<TransactionResult, AiClientError> {
        let val = self.call_raw(
            "poise.run_commands",
            json!({ "commands": commands, "label": label, "dry_run": dry_run }),
        )?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn arrange_workspace(
        &mut self,
        spec: &ArrangeWorkspaceSpec,
    ) -> Result<TransactionResult, AiClientError> {
        let val = self.call_raw("poise.arrange_workspace", serde_json::to_value(spec)?)?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn apply_recipe(
        &mut self,
        recipe: &str,
        workspace: Option<&str>,
        target_window: Option<u64>,
        dry_run: bool,
    ) -> Result<RecipeApplyResult, AiClientError> {
        let val = self.call_raw(
            "poise.apply_recipe",
            json!({
                "recipe": recipe,
                "workspace": workspace,
                "target_window": target_window,
                "dry_run": dry_run,
            }),
        )?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn undo(&mut self) -> Result<HistoryStepResult, AiClientError> {
        let val = self.call_raw("poise.undo", json!({}))?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn redo(&mut self) -> Result<HistoryStepResult, AiClientError> {
        let val = self.call_raw("poise.redo", json!({}))?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn annotate_window(
        &mut self,
        window_id: u64,
        badge: Option<&str>,
        status: Option<&str>,
        owner: Option<&str>,
        tags: Option<BTreeMap<String, String>>,
        clear: bool,
    ) -> Result<AnnotateResult, AiClientError> {
        let val = self.call_raw(
            "poise.annotate_window",
            json!({
                "window_id": window_id,
                "badge": badge,
                "status": status,
                "owner": owner,
                "tags": tags,
                "clear": clear,
            }),
        )?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn toggle_overview(
        &mut self,
        enabled: Option<bool>,
    ) -> Result<ModeToggleResult, AiClientError> {
        let val = self.call_raw("poise.toggle_overview", json!({ "enabled": enabled }))?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn toggle_pip(
        &mut self,
        window_id: Option<u64>,
    ) -> Result<ModeToggleResult, AiClientError> {
        let val = self.call_raw("poise.toggle_pip", json!({ "window_id": window_id }))?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn subscribe(&mut self, topics: &[&str]) -> Result<SubscribeResult, AiClientError> {
        let list: Vec<&str> = topics.to_vec();
        let val = self.call_raw("ai.subscribe", json!({ "topics": list }))?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn unsubscribe(&mut self, topics: &[&str]) -> Result<SubscribeResult, AiClientError> {
        let list: Vec<&str> = topics.to_vec();
        let val = self.call_raw("ai.unsubscribe", json!({ "topics": list }))?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn wait_for_event(
        &mut self,
        params: &WaitForEventParams,
    ) -> Result<WaitResult, AiClientError> {
        let timeout_ms = params.timeout_ms.unwrap_or(5_000);
        let prev_timeout = self.reader.get_ref().read_timeout().ok().flatten();
        let _ = self.set_read_timeout(Some(Duration::from_millis(timeout_ms + 3_000)));
        let res = self.call_raw("ai.wait_for_event", serde_json::to_value(params)?);
        let _ = self.set_read_timeout(prev_timeout);
        Ok(serde_json::from_value(res?)?)
    }

    pub fn wait_for_window(
        &mut self,
        params: &WaitForWindowParams,
    ) -> Result<WaitResult, AiClientError> {
        let timeout_ms = params.timeout_ms.unwrap_or(5_000);
        let prev_timeout = self.reader.get_ref().read_timeout().ok().flatten();
        let _ = self.set_read_timeout(Some(Duration::from_millis(timeout_ms + 3_000)));
        let res = self.call_raw("ai.wait_for_window", serde_json::to_value(params)?);
        let _ = self.set_read_timeout(prev_timeout);
        Ok(serde_json::from_value(res?)?)
    }

    pub fn create_agent_workspace(
        &mut self,
        name: &str,
        owner: &str,
        width: f32,
        height: f32,
    ) -> Result<AgentWorkspaceResult, AiClientError> {
        let val = self.call_raw(
            "ai.create_agent_workspace",
            json!({
                "name": name,
                "owner": owner,
                "width": width,
                "height": height,
            }),
        )?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn destroy_agent_workspace(
        &mut self,
        name: &str,
    ) -> Result<DestroyWorkspaceResult, AiClientError> {
        let val = self.call_raw("ai.destroy_agent_workspace", json!({ "name": name }))?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn move_window_to_workspace(
        &mut self,
        window_id: u64,
        workspace: &str,
    ) -> Result<TransactionResult, AiClientError> {
        let val = self.call_raw(
            "ai.move_window_to_workspace",
            json!({
                "window_id": window_id,
                "workspace": workspace,
            }),
        )?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn peek_workspace(
        &mut self,
        workspace: Option<&str>,
        style: Option<&str>,
    ) -> Result<PeekWorkspaceResult, AiClientError> {
        let val = self.call_raw(
            "ai.peek_workspace",
            json!({
                "workspace": workspace,
                "style": style,
            }),
        )?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn preview_layout_raw(
        &mut self,
        params: Value,
    ) -> Result<LayoutPreviewResult, AiClientError> {
        let val = self.call_raw("ai.preview_layout", params)?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn preview_layout_commands(
        &mut self,
        commands: &str,
        label: Option<&str>,
    ) -> Result<LayoutPreviewResult, AiClientError> {
        self.preview_layout_raw(json!({
            "commands": commands,
            "label": label,
        }))
    }

    pub fn preview_layout_recipe(
        &mut self,
        recipe: &str,
        workspace: Option<&str>,
        target_window: Option<u64>,
        label: Option<&str>,
    ) -> Result<LayoutPreviewResult, AiClientError> {
        self.preview_layout_raw(json!({
            "recipe": recipe,
            "workspace": workspace,
            "target_window": target_window,
            "label": label,
        }))
    }

    pub fn preview_layout_arrange(
        &mut self,
        spec: &ArrangeWorkspaceSpec,
        label: Option<&str>,
    ) -> Result<LayoutPreviewResult, AiClientError> {
        self.preview_layout_raw(json!({
            "arrange": spec,
            "label": label,
        }))
    }

    pub fn commit_preview(&mut self) -> Result<PreviewCommitResult, AiClientError> {
        let val = self.call_raw("ai.commit_preview", json!({}))?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn cancel_preview(&mut self) -> Result<PreviewCancelResult, AiClientError> {
        let val = self.call_raw("ai.cancel_preview", json!({}))?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn mint_token(
        &mut self,
        agent_id: &str,
        capabilities: Option<AgentCapabilities>,
        allowed_workspaces: Option<Vec<String>>,
        ttl_ms: Option<u64>,
    ) -> Result<MintedTokenResult, AiClientError> {
        let val = self.call_raw(
            "ai.mint_token",
            json!({
                "agent_id": agent_id,
                "capabilities": capabilities,
                "allowed_workspaces": allowed_workspaces,
                "ttl_ms": ttl_ms,
            }),
        )?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn authenticate(&mut self, token: &str) -> Result<AuthenticateResult, AiClientError> {
        let val = self.call_raw("ai.authenticate", json!({ "token": token }))?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn revoke_token(&mut self, token_id: &str) -> Result<RevokeTokenResult, AiClientError> {
        let val = self.call_raw("ai.revoke_token", json!({ "token_id": token_id }))?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn list_sessions(&mut self) -> Result<ListSessionsResult, AiClientError> {
        let val = self.call_raw("ai.list_sessions", json!({}))?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn audit_log(
        &mut self,
        params: &AuditQueryParams,
    ) -> Result<AuditLogResult, AiClientError> {
        let val = self.call_raw("ai.audit_log", serde_json::to_value(params)?)?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn solve_layout(
        &mut self,
        params: &SolveLayoutParams,
    ) -> Result<SolveLayoutResult, AiClientError> {
        let val = self.call_raw("ai.solve_layout", serde_json::to_value(params)?)?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn send_key(
        &mut self,
        window_id: u64,
        key: &str,
        modifiers: &[&str],
        action: KeyAction,
    ) -> Result<VirtualInputResult, AiClientError> {
        let mods: Vec<&str> = modifiers.to_vec();
        let val = self.call_raw(
            "ai.send_key",
            json!({
                "window_id": window_id,
                "key": key,
                "modifiers": mods,
                "action": action,
            }),
        )?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn type_text(
        &mut self,
        window_id: u64,
        text: &str,
    ) -> Result<VirtualInputResult, AiClientError> {
        let val = self.call_raw(
            "ai.type_text",
            json!({
                "window_id": window_id,
                "text": text,
            }),
        )?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn click_window(
        &mut self,
        window_id: u64,
        x: f64,
        y: f64,
        button: VirtualPointerButton,
        action: PointerAction,
    ) -> Result<VirtualInputResult, AiClientError> {
        let val = self.call_raw(
            "ai.click_window",
            json!({
                "window_id": window_id,
                "x": x,
                "y": y,
                "button": button,
                "action": action,
            }),
        )?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn scroll_window(
        &mut self,
        window_id: u64,
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
    ) -> Result<VirtualInputResult, AiClientError> {
        let val = self.call_raw(
            "ai.scroll_window",
            json!({
                "window_id": window_id,
                "x": x,
                "y": y,
                "dx": dx,
                "dy": dy,
            }),
        )?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn run_workflow(
        &mut self,
        plan: &WorkflowPlan,
    ) -> Result<WorkflowRunReport, AiClientError> {
        let val = self.call_raw("ai.run_workflow", serde_json::to_value(plan)?)?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn list_profiles(&mut self) -> Result<ProfileListResult, AiClientError> {
        let val = self.call_raw("ai.list_profiles", json!({}))?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn save_profile(
        &mut self,
        name: &str,
        description: Option<&str>,
        workspace: Option<&str>,
    ) -> Result<ProfileSaveResult, AiClientError> {
        let val = self.call_raw(
            "ai.save_profile",
            json!({
                "name": name,
                "description": description,
                "workspace": workspace,
            }),
        )?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn apply_profile(
        &mut self,
        name: &str,
        workspace: Option<&str>,
        dry_run: bool,
        preview: bool,
    ) -> Result<ProfileApplyResult, AiClientError> {
        let val = self.call_raw(
            "ai.apply_profile",
            json!({
                "name": name,
                "workspace": workspace,
                "dry_run": dry_run,
                "preview": preview,
            }),
        )?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn delete_profile(&mut self, name: &str) -> Result<ProfileDeleteResult, AiClientError> {
        let val = self.call_raw("ai.delete_profile", json!({ "name": name }))?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn toggle_agent_hud(
        &mut self,
        enabled: Option<bool>,
    ) -> Result<AgentHudResult, AiClientError> {
        let val = self.call_raw("ai.toggle_agent_hud", json!({ "enabled": enabled }))?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn capture_window_if_changed(
        &mut self,
        window_id: u64,
        max_width: Option<u32>,
        if_changed_since_hash: Option<&str>,
    ) -> Result<WindowCaptureResult, AiClientError> {
        let val = self.call_raw(
            "ai.capture_window",
            json!({
                "window_id": window_id,
                "max_width": max_width,
                "if_changed_since_hash": if_changed_since_hash,
            }),
        )?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn capture_window_diff(
        &mut self,
        window_id: u64,
        max_width: Option<u32>,
        include_png: Option<bool>,
        tile_size: Option<u32>,
    ) -> Result<WindowCaptureDiffResult, AiClientError> {
        let val = self.call_raw(
            "ai.capture_window_diff",
            json!({
                "window_id": window_id,
                "max_width": max_width,
                "include_png": include_png,
                "tile_size": tile_size,
            }),
        )?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn wait_for_visual_change(
        &mut self,
        window_id: u64,
        since_hash: Option<&str>,
        min_change_ratio: Option<f32>,
        timeout_ms: Option<u64>,
    ) -> Result<VisualChangeWaitResult, AiClientError> {
        let val = self.call_raw(
            "ai.wait_for_visual_change",
            json!({
                "window_id": window_id,
                "since_hash": since_hash,
                "min_change_ratio": min_change_ratio,
                "timeout_ms": timeout_ms,
            }),
        )?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn add_rule(&mut self, rule: &SemanticRule) -> Result<RuleAddResult, AiClientError> {
        let val = self.call_raw("ai.add_rule", serde_json::to_value(rule)?)?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn remove_rule(&mut self, id: &str) -> Result<RuleRemoveResult, AiClientError> {
        let val = self.call_raw("ai.remove_rule", json!({ "id": id }))?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn list_rules(&mut self) -> Result<RuleListResult, AiClientError> {
        let val = self.call_raw("ai.list_rules", json!({}))?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn export_config(
        &mut self,
        format: ConfigFormat,
        include_builtin_profiles: bool,
    ) -> Result<ConfigExportResult, AiClientError> {
        let val = self.call_raw(
            "ai.export_config",
            json!({
                "format": format.as_str(),
                "include_builtin_profiles": include_builtin_profiles,
            }),
        )?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn import_config_bundle(
        &mut self,
        bundle: &AiStateBundle,
        replace: bool,
    ) -> Result<ConfigImportResult, AiClientError> {
        let val = self.call_raw(
            "ai.import_config",
            json!({
                "bundle": bundle,
                "replace": replace,
            }),
        )?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn import_config_text(
        &mut self,
        content: &str,
        format: Option<ConfigFormat>,
        replace: bool,
    ) -> Result<ConfigImportResult, AiClientError> {
        let val = self.call_raw(
            "ai.import_config",
            json!({
                "content": content,
                "format": format.map(ConfigFormat::as_str),
                "replace": replace,
            }),
        )?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn timeline_list(
        &mut self,
        params: &TimelineListParams,
    ) -> Result<TimelineListResult, AiClientError> {
        let val = self.call_raw("ai.timeline_list", serde_json::to_value(params)?)?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn timeline_diff(
        &mut self,
        from_seq: u64,
        to_seq: u64,
    ) -> Result<TimelineDiffResult, AiClientError> {
        let val = self.call_raw(
            "ai.timeline_diff",
            json!({ "from_seq": from_seq, "to_seq": to_seq }),
        )?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn timeline_mark(&mut self, label: &str) -> Result<TimelineMarkResult, AiClientError> {
        let val = self.call_raw("ai.timeline_mark", json!({ "label": label }))?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn timeline_restore(
        &mut self,
        seq: u64,
        dry_run: bool,
        preview: bool,
    ) -> Result<TimelineRestoreResult, AiClientError> {
        let val = self.call_raw(
            "ai.timeline_restore",
            json!({
                "seq": seq,
                "dry_run": dry_run,
                "preview": preview,
            }),
        )?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn scrub_timeline(
        &mut self,
        enabled: Option<bool>,
        seq: Option<u64>,
    ) -> Result<TimelineScrubResult, AiClientError> {
        let val = self.call_raw(
            "ai.scrub_timeline",
            json!({
                "enabled": enabled,
                "seq": seq,
            }),
        )?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn get_telemetry(&mut self) -> Result<DesktopTelemetrySnapshot, AiClientError> {
        let val = self.call_raw("ai.get_telemetry", json!({}))?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn compile_intent(
        &mut self,
        params: &CompileIntentParams,
    ) -> Result<CompileIntentResult, AiClientError> {
        let val = self.call_raw("ai.compile_intent", serde_json::to_value(params)?)?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn toggle_command_palette(
        &mut self,
        enabled: Option<bool>,
        initial_query: Option<&str>,
    ) -> Result<CommandPaletteResult, AiClientError> {
        let val = self.call_raw(
            "ai.toggle_command_palette",
            json!({
                "enabled": enabled,
                "initial_query": initial_query,
            }),
        )?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn set_callouts(
        &mut self,
        params: &SetCalloutsParams,
    ) -> Result<SetCalloutsResult, AiClientError> {
        let val = self.call_raw("ai.set_callouts", serde_json::to_value(params)?)?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn clear_callouts(
        &mut self,
        params: &ClearCalloutsParams,
    ) -> Result<ClearCalloutsResult, AiClientError> {
        let val = self.call_raw("ai.clear_callouts", serde_json::to_value(params)?)?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn list_overlays(&mut self) -> Result<OverlaySnapshot, AiClientError> {
        let val = self.call_raw("ai.list_overlays", json!({}))?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn set_spotlight(
        &mut self,
        params: &SetSpotlightParams,
    ) -> Result<SetSpotlightResult, AiClientError> {
        let val = self.call_raw("ai.set_spotlight", serde_json::to_value(params)?)?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn start_walkthrough(
        &mut self,
        params: &StartWalkthroughParams,
    ) -> Result<WalkthroughResult, AiClientError> {
        let val = self.call_raw("ai.start_walkthrough", serde_json::to_value(params)?)?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn step_walkthrough(
        &mut self,
        params: &StepWalkthroughParams,
    ) -> Result<WalkthroughResult, AiClientError> {
        let val = self.call_raw("ai.step_walkthrough", serde_json::to_value(params)?)?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn stop_walkthrough(&mut self) -> Result<WalkthroughResult, AiClientError> {
        let val = self.call_raw("ai.stop_walkthrough", json!({}))?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn list_approvals(
        &mut self,
        status: Option<&str>,
        agent_id: Option<&str>,
    ) -> Result<ApprovalListResult, AiClientError> {
        let val = self.call_raw(
            "ai.list_approvals",
            json!({
                "status": status,
                "agent_id": agent_id,
            }),
        )?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn approve_request(&mut self, id: &str) -> Result<ApprovalResolveResult, AiClientError> {
        let val = self.call_raw("ai.approve_request", json!({ "id": id }))?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn reject_request(
        &mut self,
        id: &str,
        reason: Option<&str>,
    ) -> Result<ApprovalResolveResult, AiClientError> {
        let val = self.call_raw(
            "ai.reject_request",
            json!({
                "id": id,
                "reason": reason,
            }),
        )?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn set_focus_guard(
        &mut self,
        params: &SetFocusGuardParams,
    ) -> Result<FocusGuardStatus, AiClientError> {
        let val = self.call_raw("ai.set_focus_guard", serde_json::to_value(params)?)?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn get_focus_guard(&mut self) -> Result<FocusGuardStatus, AiClientError> {
        let val = self.call_raw("ai.get_focus_guard", json!({}))?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn mint_token_with_preset(
        &mut self,
        agent_id: &str,
        preset: AgentRolePreset,
        capabilities: Option<AgentCapabilities>,
        allowed_workspaces: Option<Vec<String>>,
        ttl_ms: Option<u64>,
    ) -> Result<MintedTokenResult, AiClientError> {
        let val = self.call_raw(
            "ai.mint_token",
            json!({
                "agent_id": agent_id,
                "preset": preset.as_str(),
                "capabilities": capabilities,
                "allowed_workspaces": allowed_workspaces,
                "ttl_ms": ttl_ms,
            }),
        )?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn describe_capabilities(&mut self) -> Result<DescribeCapabilitiesResult, AiClientError> {
        let val = self.call_raw("ai.describe_capabilities", json!({}))?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn create_handoff(
        &mut self,
        params: &CreateHandoffParams,
    ) -> Result<HandoffPacket, AiClientError> {
        let val = self.call_raw("ai.create_handoff", serde_json::to_value(params)?)?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn list_handoffs(
        &mut self,
        params: &ListHandoffsParams,
    ) -> Result<HandoffListResult, AiClientError> {
        let val = self.call_raw("ai.list_handoffs", serde_json::to_value(params)?)?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn claim_handoff(&mut self, id: &str) -> Result<HandoffPacket, AiClientError> {
        let val = self.call_raw("ai.claim_handoff", json!({ "id": id }))?;
        Ok(serde_json::from_value(val)?)
    }

    pub fn complete_handoff(
        &mut self,
        params: &CompleteHandoffParams,
    ) -> Result<HandoffPacket, AiClientError> {
        let val = self.call_raw("ai.complete_handoff", serde_json::to_value(params)?)?;
        Ok(serde_json::from_value(val)?)
    }
}

#[cfg(test)]
mod tests {
    use poise_math::Rect;
    use poise_wm::RuleError;

    use super::*;
    use crate::overlay::build_overlay_snapshot;
    use crate::snapshot::{RuntimeDesktopInfo, build_semantic_snapshot};

    struct MockBackend {
        wm: WmState,
        clock_ms: u64,
        sessions: AgentSessionRegistry,
        audit: AuditJournal,
        timeline: TimelineRecorder,
        telemetry: TelemetryCollector,
        overview: bool,
        agent_hud: bool,
        timeline_scrub: bool,
        timeline_scrub_index: usize,
        command_palette: bool,
        command_palette_query: String,
        pip: Option<WindowId>,
        peek_workspace: Option<String>,
        peek_style: Option<String>,
        preview: Option<(String, Vec<WmCommand>, LayoutDiff)>,
        preview_restore_seq: Option<u64>,
        injected_inputs: Vec<(WindowId, VirtualInputCommand)>,
        overlays: OverlayState,
        approvals: ApprovalQueue,
        approval_events: Vec<(String, ApprovalRequest)>,
        handoffs: AgentHandoffStore,
        handoff_events: Vec<(String, HandoffPacket)>,
    }

    impl MockBackend {
        fn new() -> Self {
            let mut wm = WmState::new();
            wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
            let _ = wm.open_window("editor", "nvim");
            let _ = wm.open_window("terminal", "foot");
            let mut timeline = TimelineRecorder::default();
            timeline.record(1_000, "session:init", "system", &wm);
            Self {
                wm,
                clock_ms: 1_000,
                sessions: AgentSessionRegistry::new(),
                audit: AuditJournal::default(),
                timeline,
                telemetry: TelemetryCollector::default(),
                overview: false,
                agent_hud: false,
                timeline_scrub: false,
                timeline_scrub_index: 0,
                command_palette: false,
                command_palette_query: String::new(),
                pip: None,
                peek_workspace: None,
                peek_style: None,
                preview: None,
                preview_restore_seq: None,
                injected_inputs: Vec::new(),
                overlays: OverlayState::default(),
                approvals: ApprovalQueue::default(),
                approval_events: Vec::new(),
                handoffs: AgentHandoffStore::default(),
                handoff_events: Vec::new(),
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

        fn timeline(&self) -> &TimelineRecorder {
            &self.timeline
        }

        fn timeline_mut(&mut self) -> &mut TimelineRecorder {
            &mut self.timeline
        }

        fn telemetry(&self) -> &TelemetryCollector {
            &self.telemetry
        }

        fn telemetry_mut(&mut self) -> &mut TelemetryCollector {
            &mut self.telemetry
        }

        fn snapshot(&mut self) -> SemanticDesktopSnapshot {
            let info = RuntimeDesktopInfo {
                composition_mode: if self.overview {
                    "overview".to_string()
                } else {
                    "normal".to_string()
                },
                pip_window: self.pip,
                now_ms: self.clock_ms,
                pending_approvals: self.approvals.pending_count(),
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

        fn toggle_overview(&mut self, enabled: Option<bool>) -> ModeToggleResult {
            self.overview = enabled.unwrap_or(!self.overview);
            ModeToggleResult {
                composition_mode: if self.overview {
                    "overview".to_string()
                } else {
                    "normal".to_string()
                },
                overview_active: self.overview,
                pip_window: self.pip.map(WindowId::raw),
            }
        }

        fn toggle_pip(
            &mut self,
            window_id: Option<WindowId>,
        ) -> Result<ModeToggleResult, AiBackendError> {
            self.pip = match window_id {
                Some(w) => Some(w),
                None => {
                    if self.pip.is_some() {
                        None
                    } else {
                        self.wm.focused_window()
                    }
                }
            };
            Ok(ModeToggleResult {
                composition_mode: if self.overview {
                    "overview".to_string()
                } else {
                    "normal".to_string()
                },
                overview_active: self.overview,
                pip_window: self.pip.map(WindowId::raw),
            })
        }

        fn peek_workspace(
            &mut self,
            workspace: Option<String>,
            style: Option<String>,
        ) -> Result<PeekWorkspaceResult, AiBackendError> {
            match workspace {
                Some(ws) => {
                    if self.wm.find_workspace_by_name(&ws).is_none() {
                        return Err(AiBackendError::NotFound(format!(
                            "workspace `{ws}` not found"
                        )));
                    }
                    let resolved_style = style.unwrap_or_else(|| "pip".to_string());
                    self.peek_workspace = Some(ws.clone());
                    self.peek_style = Some(resolved_style.clone());
                    Ok(PeekWorkspaceResult {
                        workspace: Some(ws),
                        style: Some(resolved_style),
                        active: true,
                        composition_mode: if self.overview {
                            "overview".to_string()
                        } else {
                            "normal".to_string()
                        },
                    })
                }
                None => {
                    self.peek_workspace = None;
                    self.peek_style = None;
                    Ok(PeekWorkspaceResult {
                        workspace: None,
                        style: None,
                        active: false,
                        composition_mode: if self.overview {
                            "overview".to_string()
                        } else {
                            "normal".to_string()
                        },
                    })
                }
            }
        }

        fn preview_layout(
            &mut self,
            label: String,
            commands: Vec<WmCommand>,
            diff: LayoutDiff,
        ) -> Result<LayoutPreviewResult, AiBackendError> {
            let command_count = commands.len();
            self.preview = Some((label.clone(), commands, diff.clone()));
            Ok(LayoutPreviewResult {
                active: true,
                label,
                composition_mode: "layout_preview".to_string(),
                command_count,
                diff,
            })
        }

        fn commit_preview(&mut self) -> Result<PreviewCommitResult, AiBackendError> {
            let Some((label, commands, _)) = self.preview.take() else {
                return Ok(PreviewCommitResult {
                    committed: false,
                    composition_mode: if self.overview {
                        "overview".to_string()
                    } else {
                        "normal".to_string()
                    },
                    label: None,
                    applied_commands: 0,
                    checkpoint_id: None,
                    diff: None,
                });
            };
            let out = self.wm.apply_transaction(label, commands);
            Ok(PreviewCommitResult {
                committed: true,
                composition_mode: if self.overview {
                    "overview".to_string()
                } else {
                    "normal".to_string()
                },
                label: Some(out.label),
                applied_commands: out.applied_commands,
                checkpoint_id: out.checkpoint_id,
                diff: Some(out.diff),
            })
        }

        fn cancel_preview(&mut self) -> PreviewCancelResult {
            let cancelled = self.preview.take();
            PreviewCancelResult {
                cancelled: cancelled.is_some(),
                composition_mode: if self.overview {
                    "overview".to_string()
                } else {
                    "normal".to_string()
                },
                label: cancelled.map(|(l, _, _)| l),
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

        fn restore_rollback_token(&mut self, token: WmRollbackToken, label: String) {
            let _ = self.wm.restore_rollback_token(token, &label);
        }

        fn save_profile(
            &mut self,
            name: String,
            description: Option<String>,
            workspace: Option<String>,
        ) -> Result<DesktopProfile, AiBackendError> {
            self.wm
                .save_profile(name, description, workspace.as_deref())
                .map_err(|e| AiBackendError::InvalidParams(e.to_string()))
        }

        fn delete_profile(&mut self, name: String) -> Result<DesktopProfile, AiBackendError> {
            self.wm.delete_profile(&name).map_err(|e| match e {
                ProfileError::NotFound(_) => AiBackendError::NotFound(e.to_string()),
                _ => AiBackendError::InvalidParams(e.to_string()),
            })
        }

        fn toggle_agent_hud(&mut self, enabled: Option<bool>) -> AgentHudResult {
            self.agent_hud = enabled.unwrap_or(!self.agent_hud);
            AgentHudResult {
                active: self.agent_hud,
                composition_mode: if self.agent_hud {
                    "agent_hud".to_string()
                } else {
                    "normal".to_string()
                },
                card_count: 0,
                selected_index: 0,
                cards: Vec::new(),
                pending_approvals: self.approvals.pending_count(),
                focus_guard_active: self.wm.focus_guard.enabled,
            }
        }

        fn next_rule_id(&mut self) -> String {
            self.wm.semantic_rules.next_rule_id()
        }

        fn add_rule(&mut self, rule: SemanticRule) -> Result<SemanticRule, AiBackendError> {
            self.wm
                .add_semantic_rule(rule)
                .map_err(|e| AiBackendError::InvalidParams(e.to_string()))
        }

        fn remove_rule(&mut self, id: String) -> Result<SemanticRule, AiBackendError> {
            self.wm.remove_semantic_rule(&id).map_err(|e| match e {
                RuleError::NotFound(_) => AiBackendError::NotFound(e.to_string()),
                _ => AiBackendError::InvalidParams(e.to_string()),
            })
        }

        fn import_config(
            &mut self,
            bundle: AiStateBundle,
            replace: bool,
        ) -> Result<ConfigImportResult, AiBackendError> {
            let imported_profiles = self
                .wm
                .profiles
                .import_profiles(bundle.profiles, replace)
                .map_err(|e| AiBackendError::InvalidParams(e.to_string()))?;
            let imported_rules = if replace {
                self.wm.semantic_rules.replace_all(bundle.rules)
            } else {
                self.wm.semantic_rules.merge_rules(bundle.rules)
            }
            .map_err(|e| AiBackendError::InvalidParams(e.to_string()))?;
            Ok(ConfigImportResult {
                replaced: replace,
                imported_profiles,
                imported_rules,
                total_profiles: self.wm.profiles.len(),
                total_rules: self.wm.semantic_rules.len(),
            })
        }

        fn restore_timeline_keyframe(
            &mut self,
            seq: u64,
            actor: &str,
            dry_run: bool,
            preview: bool,
        ) -> Result<TimelineRestoreResult, AiBackendError> {
            let entry = self
                .timeline
                .get(seq)
                .ok_or_else(|| AiBackendError::NotFound(TimelineError::NotFound(seq).to_string()))?
                .clone();
            if preview {
                let diff = self.wm.dry_run_restore_snapshot(&entry.snapshot);
                let label = format!("timeline:restore:{seq}");
                self.preview = Some((label, Vec::new(), diff.clone()));
                self.preview_restore_seq = Some(seq);
                return Ok(TimelineRestoreResult {
                    keyframe: entry.keyframe,
                    dry_run: false,
                    preview: true,
                    restored: false,
                    checkpoint_id: None,
                    composition_mode: Some("layout_preview".to_string()),
                    diff,
                });
            }
            if dry_run {
                let diff = self.wm.dry_run_restore_snapshot(&entry.snapshot);
                return Ok(TimelineRestoreResult {
                    keyframe: entry.keyframe,
                    dry_run: true,
                    preview: false,
                    restored: false,
                    checkpoint_id: None,
                    composition_mode: None,
                    diff,
                });
            }
            let out = self
                .wm
                .restore_snapshot_with_undo(entry.snapshot, format!("timeline:restore:{seq}"));
            let now = self.clock_ms;
            self.timeline
                .record(now, format!("timeline:restore:{seq}"), actor, &self.wm);
            Ok(TimelineRestoreResult {
                keyframe: entry.keyframe,
                dry_run: false,
                preview: false,
                restored: true,
                checkpoint_id: out.checkpoint_id,
                composition_mode: None,
                diff: out.diff,
            })
        }

        fn scrub_timeline(
            &mut self,
            enabled: Option<bool>,
            seq: Option<u64>,
        ) -> Result<TimelineScrubResult, AiBackendError> {
            let keyframes: Vec<_> = self.timeline.iter().map(|e| e.keyframe.clone()).collect();
            let active = match enabled {
                Some(on) => on,
                None => seq.is_some() || !self.timeline_scrub,
            };
            self.timeline_scrub = active;
            if let Some(target) = seq {
                let idx = keyframes
                    .iter()
                    .position(|k| k.seq == target)
                    .ok_or_else(|| {
                        AiBackendError::NotFound(TimelineError::NotFound(target).to_string())
                    })?;
                self.timeline_scrub_index = idx;
            } else if active {
                self.timeline_scrub_index = keyframes.len().saturating_sub(1);
            }
            let selected_index = self
                .timeline_scrub_index
                .min(keyframes.len().saturating_sub(1));
            let selected_keyframe = keyframes.get(selected_index).cloned();
            Ok(TimelineScrubResult {
                active,
                composition_mode: if active {
                    "timeline_scrub".to_string()
                } else {
                    "normal".to_string()
                },
                keyframe_count: keyframes.len(),
                selected_index,
                selected_keyframe,
                keyframes,
            })
        }

        fn toggle_command_palette(
            &mut self,
            enabled: Option<bool>,
            initial_query: Option<String>,
        ) -> CommandPaletteResult {
            let active = match enabled {
                Some(on) => on,
                None => initial_query.is_some() || !self.command_palette,
            };
            self.command_palette = active;
            if let Some(q) = initial_query {
                self.command_palette_query = q;
            } else if !active {
                self.command_palette_query.clear();
            }
            CommandPaletteResult {
                active,
                composition_mode: if active {
                    "command_palette".to_string()
                } else {
                    "normal".to_string()
                },
                query: self.command_palette_query.clone(),
                suggestion_count: 6,
                selected_index: 0,
                has_spatial_preview: false,
                preview_summary: None,
            }
        }

        fn overlay_state(&self) -> &OverlayState {
            &self.overlays
        }

        fn set_callouts(
            &mut self,
            callouts: Vec<SpatialCallout>,
            replace: bool,
        ) -> Result<SetCalloutsResult, AiBackendError> {
            self.overlays.set_callouts(callouts, replace);
            self.overlays.prune_expired(self.clock_ms);
            let snap = build_overlay_snapshot(
                &self.overlays,
                &self.wm,
                self.overlays.callouts.len() * 2,
                self.clock_ms,
            );
            Ok(SetCalloutsResult {
                active_count: snap.callouts.len(),
                callouts: snap.callouts,
                projected_scene_nodes: snap.projected_scene_nodes,
            })
        }

        fn clear_callouts(
            &mut self,
            window_id: Option<WindowId>,
            ids: Option<Vec<String>>,
        ) -> Result<ClearCalloutsResult, AiBackendError> {
            let removed = self.overlays.clear_callouts(window_id, ids.as_deref());
            let remaining = self.overlays.callouts.len();
            Ok(ClearCalloutsResult {
                removed,
                remaining,
                projected_scene_nodes: remaining * 2,
            })
        }

        fn list_overlays(&mut self) -> OverlaySnapshot {
            self.overlays.prune_expired(self.clock_ms);
            build_overlay_snapshot(
                &self.overlays,
                &self.wm,
                self.overlays.callouts.len() * 2 + usize::from(self.overlays.spotlight.is_active()),
                self.clock_ms,
            )
        }

        fn set_spotlight(
            &mut self,
            spotlight: SpotlightConfig,
        ) -> Result<SetSpotlightResult, AiBackendError> {
            self.overlays.set_spotlight(spotlight);
            let snap = self.list_overlays();
            Ok(SetSpotlightResult {
                spotlight: snap.spotlight,
                projected_focus_regions: snap.projected_focus_regions,
                projected_scene_nodes: snap.projected_scene_nodes,
            })
        }

        fn start_walkthrough(
            &mut self,
            guide: WalkthroughGuide,
        ) -> Result<WalkthroughResult, AiBackendError> {
            self.overlays
                .start_walkthrough(guide)
                .map_err(AiBackendError::InvalidParams)?;
            let overlay = self.list_overlays();
            Ok(WalkthroughResult {
                active: overlay.walkthrough.is_some(),
                changed: true,
                walkthrough: overlay.walkthrough.clone(),
                overlay,
            })
        }

        fn step_walkthrough(
            &mut self,
            direction: WalkthroughDirection,
            index: Option<usize>,
        ) -> Result<WalkthroughResult, AiBackendError> {
            let changed = match direction {
                WalkthroughDirection::Next => self
                    .overlays
                    .step_walkthrough_next()
                    .map_err(AiBackendError::NotFound)?,
                WalkthroughDirection::Prev => self
                    .overlays
                    .step_walkthrough_prev()
                    .map_err(AiBackendError::NotFound)?,
                WalkthroughDirection::Goto => {
                    let idx = index.ok_or_else(|| {
                        AiBackendError::InvalidParams(
                            "step_walkthrough with direction `goto` requires `index`".into(),
                        )
                    })?;
                    self.overlays
                        .step_walkthrough_goto(idx)
                        .map_err(AiBackendError::InvalidParams)?
                }
            };
            let overlay = self.list_overlays();
            Ok(WalkthroughResult {
                active: overlay.walkthrough.is_some(),
                changed,
                walkthrough: overlay.walkthrough.clone(),
                overlay,
            })
        }

        fn stop_walkthrough(&mut self) -> WalkthroughResult {
            let changed = self.overlays.stop_walkthrough().is_some();
            let overlay = self.list_overlays();
            WalkthroughResult {
                active: false,
                changed,
                walkthrough: None,
                overlay,
            }
        }

        fn approval_queue(&self) -> &ApprovalQueue {
            &self.approvals
        }

        fn approval_queue_mut(&mut self) -> &mut ApprovalQueue {
            &mut self.approvals
        }

        fn set_focus_guard(&mut self, params: SetFocusGuardParams) -> FocusGuardStatus {
            self.wm.focus_guard.enabled = params.enabled;
            if let Some(cd) = params.cooldown_ms {
                self.wm.focus_guard.cooldown_ms = cd;
            }
            if let Some(pfw) = params.protect_focused_window {
                self.wm.focus_guard.protect_focused_window = pfw;
            }
            if let Some(ws) = params.protected_workspaces {
                self.wm.focus_guard.set_protected_workspaces(ws);
            }
            self.wm.focus_guard.status(self.clock_ms)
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

        fn handoff_store(&self) -> &AgentHandoffStore {
            &self.handoffs
        }

        fn handoff_store_mut(&mut self) -> &mut AgentHandoffStore {
            &mut self.handoffs
        }

        fn emit_handoff_event(&mut self, kind: &str, packet: &HandoffPacket) {
            self.handoff_events.push((kind.to_string(), packet.clone()));
        }
    }

    #[test]
    fn enforces_capabilities_per_request() {
        let mut backend = MockBackend::new();
        let mut caps = AgentCapabilities::read_only();

        // Read succeeds.
        let r = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":1,"method":"poise.get_desktop","params":{}}"#,
            &mut caps,
            &mut backend,
        )
        .unwrap();
        assert!(r.error.is_none());

        // Arrange is rejected with ERR_PERMISSION_DENIED.
        let r = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":2,"method":"poise.run_commands","params":{"commands":"split v"}}"#,
            &mut caps,
            &mut backend,
        )
        .unwrap();
        assert_eq!(r.error.unwrap().code, ERR_PERMISSION_DENIED);

        // Full session without `spawn` rejects `exec`.
        let mut no_spawn = AgentCapabilities {
            spawn: false,
            ..AgentCapabilities::full()
        };
        let r = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":3,"method":"poise.run_commands","params":{"commands":"exec foot"}}"#,
            &mut no_spawn,
            &mut backend,
        )
        .unwrap();
        assert_eq!(r.error.unwrap().code, ERR_PERMISSION_DENIED);
    }

    #[test]
    fn dry_run_apply_undo_and_annotate_over_rpc() {
        let mut backend = MockBackend::new();
        let mut caps = AgentCapabilities::full();

        let r = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":1,"method":"poise.run_commands","params":{"commands":"move container to workspace 2; workspace 2","dry_run":true}}"#,
            &mut caps,
            &mut backend,
        )
        .unwrap();
        let tx: TransactionResult = serde_json::from_value(r.result.unwrap()).unwrap();
        assert!(tx.dry_run);
        assert!(tx.diff.changed);
        assert_eq!(backend.wm.history.undo_depth(), 0);

        let r = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":2,"method":"poise.annotate_window","params":{"window_id":1,"badge":"AI","status":"active"}}"#,
            &mut caps,
            &mut backend,
        )
        .unwrap();
        let ann: AnnotateResult = serde_json::from_value(r.result.unwrap()).unwrap();
        assert_eq!(ann.annotations.badge.as_deref(), Some("AI"));

        let r = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":3,"method":"poise.undo","params":{}}"#,
            &mut caps,
            &mut backend,
        )
        .unwrap();
        let step: HistoryStepResult = serde_json::from_value(r.result.unwrap()).unwrap();
        assert!(step.applied);
        assert!(
            backend
                .wm
                .window_annotation(WindowId(1))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn workspace_scoped_capabilities_enforce_sandbox_boundaries() {
        let mut backend = MockBackend::new();
        let mut scoped =
            AgentCapabilities::full().with_allowed_workspaces(vec!["agent-box".to_string()]);

        // Creating an agent workspace inside allowed_workspaces succeeds.
        let r = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":1,"method":"ai.create_agent_workspace","params":{"name":"agent-box","owner":"bot","width":800,"height":600}}"#,
            &mut scoped,
            &mut backend,
        )
        .unwrap();
        assert!(r.error.is_none(), "expected ok, got {:?}", r.error);

        // Open a window directly inside agent-box.
        let agent_ws = backend.wm.find_workspace_by_name("agent-box").unwrap();
        let (agent_win, _) = backend
            .wm
            .open_window_on_workspace(agent_ws, "sandbox-app", "chromium")
            .unwrap();

        // Annotating a window inside agent-box succeeds.
        let r = dispatch_rpc_line(
            &format!(
                r#"{{"jsonrpc":"2.0","id":2,"method":"poise.annotate_window","params":{{"window_id":{},"badge":"OK","status":"running"}}}}"#,
                agent_win.raw()
            ),
            &mut scoped,
            &mut backend,
        )
        .unwrap();
        assert!(r.error.is_none());

        // Attempting to annotate user window 1 (on workspace "1") is DENIED.
        let r = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":3,"method":"poise.annotate_window","params":{"window_id":1,"badge":"HACK"}}"#,
            &mut scoped,
            &mut backend,
        )
        .unwrap();
        assert_eq!(r.error.unwrap().code, ERR_PERMISSION_DENIED);

        // Attempting to focus user window 1 is DENIED.
        let r = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":4,"method":"poise.focus_window","params":{"window_id":1}}"#,
            &mut scoped,
            &mut backend,
        )
        .unwrap();
        assert_eq!(r.error.unwrap().code, ERR_PERMISSION_DENIED);

        // Attempting to move agent window out into user workspace "1" is DENIED.
        let r = dispatch_rpc_line(
            &format!(
                r#"{{"jsonrpc":"2.0","id":5,"method":"ai.move_window_to_workspace","params":{{"window_id":{},"workspace":"1"}}}}"#,
                agent_win.raw()
            ),
            &mut scoped,
            &mut backend,
        )
        .unwrap();
        assert_eq!(r.error.unwrap().code, ERR_PERMISSION_DENIED);

        // Attempting to create an unallowed workspace is DENIED.
        let r = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":6,"method":"ai.create_agent_workspace","params":{"name":"other-ws","owner":"bot"}}"#,
            &mut scoped,
            &mut backend,
        )
        .unwrap();
        assert_eq!(r.error.unwrap().code, ERR_PERMISSION_DENIED);

        // Attempting to destroy allowed agent-box succeeds.
        let r = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":7,"method":"ai.destroy_agent_workspace","params":{"name":"agent-box"}}"#,
            &mut scoped,
            &mut backend,
        )
        .unwrap();
        assert!(r.error.is_none());
    }

    #[test]
    fn session_dispatch_handles_subscribe_and_wait_for_window() {
        let mut backend = MockBackend::new();
        let mut caps = AgentCapabilities::full();

        // Subscribe to specific topics.
        match dispatch_session_rpc_line(
            r#"{"jsonrpc":"2.0","id":1,"method":"ai.subscribe","params":{"topics":["window","focus"]}}"#,
            &mut caps,
            &mut backend,
        ) {
            SessionRpcOutcome::Subscribed { topics, reply } => {
                assert!(reply.error.is_none());
                assert_eq!(topics.len(), 2);
                assert!(topics.contains(&EventTopic::Window));
                assert!(topics.contains(&EventTopic::Focus));
            }
            other => panic!("expected Subscribed, got {other:?}"),
        }

        // wait_for_window with include_existing: true immediately resolves against existing nvim.
        match dispatch_session_rpc_line(
            r#"{"jsonrpc":"2.0","id":2,"method":"ai.wait_for_window","params":{"app_id":"nvim","include_existing":true,"timeout_ms":500}}"#,
            &mut caps,
            &mut backend,
        ) {
            SessionRpcOutcome::Reply(resp) => {
                let res: WaitResult = serde_json::from_value(resp.result.unwrap()).unwrap();
                assert!(res.matched);
                assert!(res.from_existing);
                assert!(!res.timed_out);
                assert_eq!(res.window.unwrap().app_id, "nvim");
            }
            other => panic!("expected immediate Reply, got {other:?}"),
        }

        // wait_for_window with non-matching filter arms a server-side wait trigger.
        match dispatch_session_rpc_line(
            r#"{"jsonrpc":"2.0","id":3,"method":"ai.wait_for_window","params":{"app_id":"firefox","timeout_ms":250}}"#,
            &mut caps,
            &mut backend,
        ) {
            SessionRpcOutcome::ArmWait {
                is_window_wait,
                filter,
                timeout_ms,
                ..
            } => {
                assert!(is_window_wait);
                assert_eq!(filter.app_id.as_deref(), Some("firefox"));
                assert_eq!(timeout_ms, 250);
            }
            other => panic!("expected ArmWait, got {other:?}"),
        }
    }

    #[test]
    fn preview_layout_cancel_and_commit_over_rpc() {
        let mut backend = MockBackend::new();
        let mut caps = AgentCapabilities::full();
        let orig_r1 = backend.wm.window_rect(WindowId(1)).unwrap();

        // Preview via commands: non-destructive!
        let r = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":1,"method":"ai.preview_layout","params":{"commands":"layout splitv","label":"try-vertical"}}"#,
            &mut caps,
            &mut backend,
        )
        .unwrap();
        let prev: LayoutPreviewResult = serde_json::from_value(r.result.unwrap()).unwrap();
        assert!(prev.active);
        assert_eq!(prev.composition_mode, "layout_preview");
        assert_eq!(prev.label, "try-vertical");
        assert!(prev.diff.changed);
        assert_eq!(backend.wm.window_rect(WindowId(1)).unwrap(), orig_r1);
        assert_eq!(backend.wm.history.undo_depth(), 0);

        // Cancel preview leaves WM untouched.
        let r = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":2,"method":"ai.cancel_preview","params":{}}"#,
            &mut caps,
            &mut backend,
        )
        .unwrap();
        let cancel: PreviewCancelResult = serde_json::from_value(r.result.unwrap()).unwrap();
        assert!(cancel.cancelled);
        assert_eq!(cancel.composition_mode, "normal");
        assert_eq!(backend.wm.window_rect(WindowId(1)).unwrap(), orig_r1);

        // Preview via arrange_workspace spec and commit atomically.
        let r = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":3,"method":"ai.preview_layout","params":{"layout":"splitv","label":"commit-vertical"}}"#,
            &mut caps,
            &mut backend,
        )
        .unwrap();
        assert!(r.error.is_none());

        let r = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":4,"method":"ai.commit_preview","params":{}}"#,
            &mut caps,
            &mut backend,
        )
        .unwrap();
        let commit: PreviewCommitResult = serde_json::from_value(r.result.unwrap()).unwrap();
        assert!(commit.committed);
        assert_eq!(commit.composition_mode, "normal");
        assert!(commit.checkpoint_id.is_some());
        assert_ne!(backend.wm.window_rect(WindowId(1)).unwrap(), orig_r1);
        assert_eq!(backend.wm.history.undo_depth(), 1);
    }

    #[test]
    fn scoped_tokens_audit_journal_revocation_and_solve_layout_over_rpc() {
        let mut backend = MockBackend::new();
        let mut admin = backend.sessions.register_session(backend.clock_ms);

        // Create an agent workspace with 2 windows while human windows 1 & 2 stay on workspace "1".
        let (alpha_ws, _) = backend
            .wm
            .create_agent_workspace("agent:alpha", "alpha", Size::new(1000.0, 600.0))
            .unwrap();
        let (a1, _) = backend
            .wm
            .open_window_on_workspace(alpha_ws, "alpha-main", "code")
            .unwrap();
        let (a2, _) = backend
            .wm
            .open_window_on_workspace(alpha_ws, "alpha-ref", "docs")
            .unwrap();

        // Admin mints scoped token for alpha locked to `agent:alpha`.
        let mint_resp = match dispatch_session_rpc_with_identity_line(
            r#"{"jsonrpc":"2.0","id":1,"method":"ai.mint_token","params":{"agent_id":"alpha","allowed_workspaces":["agent:alpha"],"ttl_ms":60000}}"#,
            &mut admin,
            &mut backend,
        ) {
            SessionRpcOutcome::Reply(r) => r,
            other => panic!("expected reply, got {other:?}"),
        };
        let minted: MintedTokenResult = serde_json::from_value(mint_resp.result.unwrap()).unwrap();
        assert_eq!(minted.agent_id, "alpha");

        // Second connection authenticates with alpha's token.
        let mut alpha = backend.sessions.register_session(backend.clock_ms);
        let auth_line = format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"ai.authenticate","params":{{"token":"{}"}}}}"#,
            minted.token
        );
        let auth_resp =
            match dispatch_session_rpc_with_identity_line(&auth_line, &mut alpha, &mut backend) {
                SessionRpcOutcome::Reply(r) => r,
                other => panic!("expected reply, got {other:?}"),
            };
        assert!(auth_resp.error.is_none());
        assert_eq!(alpha.agent_id, "alpha");
        assert!(!alpha.is_admin);

        // Alpha can capture its own window a1, and get_desktop only reveals agent:alpha.
        let cap_ok = match dispatch_session_rpc_with_identity_line(
            &format!(
                r#"{{"jsonrpc":"2.0","id":3,"method":"poise.capture_window","params":{{"window_id":{}}}}}"#,
                a1.raw()
            ),
            &mut alpha,
            &mut backend,
        ) {
            SessionRpcOutcome::Reply(r) => r,
            other => panic!("expected reply, got {other:?}"),
        };
        assert!(cap_ok.error.is_none());

        let desk_alpha = match dispatch_session_rpc_with_identity_line(
            r#"{"jsonrpc":"2.0","id":4,"method":"poise.get_desktop","params":{}}"#,
            &mut alpha,
            &mut backend,
        ) {
            SessionRpcOutcome::Reply(r) => r,
            other => panic!("expected reply, got {other:?}"),
        };
        let snap: SemanticDesktopSnapshot =
            serde_json::from_value(desk_alpha.result.unwrap()).unwrap();
        assert!(snap.windows.iter().all(|w| w.workspace == "agent:alpha"));
        assert!(snap.workspaces.iter().all(|w| w.name == "agent:alpha"));

        // Alpha attempting to capture human window 1 (workspace "1") is DENIED!
        let cap_denied = match dispatch_session_rpc_with_identity_line(
            r#"{"jsonrpc":"2.0","id":5,"method":"poise.capture_window","params":{"window_id":1}}"#,
            &mut alpha,
            &mut backend,
        ) {
            SessionRpcOutcome::Reply(r) => r,
            other => panic!("expected reply, got {other:?}"),
        };
        assert_eq!(cap_denied.error.unwrap().code, ERR_PERMISSION_DENIED);

        // Alpha runs ai.solve_layout (dry_run then live) inside agent:alpha!
        let solve_dry_line = format!(
            r#"{{"jsonrpc":"2.0","id":6,"method":"ai.solve_layout","params":{{"workspace":"agent:alpha","dry_run":true,"constraints":[{{"window_id":{},"role":"primary","weight":2.0}},{{"window_id":{},"role":"reference","weight":0.7,"pinned_edge":"right"}}]}}}}"#,
            a1.raw(),
            a2.raw()
        );
        let dry_resp = match dispatch_session_rpc_with_identity_line(
            &solve_dry_line,
            &mut alpha,
            &mut backend,
        ) {
            SessionRpcOutcome::Reply(r) => r,
            other => panic!("expected reply, got {other:?}"),
        };
        let dry_res: SolveLayoutResult = serde_json::from_value(dry_resp.result.unwrap()).unwrap();
        assert!(dry_res.dry_run);
        assert_eq!(dry_res.solved.placements.len(), 2);

        let solve_live_line = format!(
            r#"{{"jsonrpc":"2.0","id":7,"method":"ai.solve_layout","params":{{"workspace":"agent:alpha","constraints":[{{"window_id":{},"role":"primary","weight":2.0}},{{"window_id":{},"role":"reference","weight":0.7,"pinned_edge":"right"}}]}}}}"#,
            a1.raw(),
            a2.raw()
        );
        let live_resp = match dispatch_session_rpc_with_identity_line(
            &solve_live_line,
            &mut alpha,
            &mut backend,
        ) {
            SessionRpcOutcome::Reply(r) => r,
            other => panic!("expected reply, got {other:?}"),
        };
        let live_res: SolveLayoutResult =
            serde_json::from_value(live_resp.result.unwrap()).unwrap();
        assert!(!live_res.dry_run);
        assert!(live_res.checkpoint_id.is_some());

        // Admin revokes alpha's token live -> alpha's very next RPC is rejected immediately!
        let rev_line = format!(
            r#"{{"jsonrpc":"2.0","id":8,"method":"ai.revoke_token","params":{{"token_id":"{}"}}}}"#,
            minted.token_id
        );
        let rev_resp =
            match dispatch_session_rpc_with_identity_line(&rev_line, &mut admin, &mut backend) {
                SessionRpcOutcome::Reply(r) => r,
                other => panic!("expected reply, got {other:?}"),
            };
        let rev_res: RevokeTokenResult = serde_json::from_value(rev_resp.result.unwrap()).unwrap();
        assert!(rev_res.revoked);

        let after_revoke = match dispatch_session_rpc_with_identity_line(
            r#"{"jsonrpc":"2.0","id":9,"method":"poise.get_desktop","params":{}}"#,
            &mut alpha,
            &mut backend,
        ) {
            SessionRpcOutcome::Reply(r) => r,
            other => panic!("expected reply, got {other:?}"),
        };
        assert_eq!(after_revoke.error.unwrap().code, ERR_PERMISSION_DENIED);

        // Admin inspects ai.audit_log and verifies Allowed, DryRun, and Denied entries!
        let audit_resp = match dispatch_session_rpc_with_identity_line(
            r#"{"jsonrpc":"2.0","id":10,"method":"ai.audit_log","params":{"agent_id":"alpha"}}"#,
            &mut admin,
            &mut backend,
        ) {
            SessionRpcOutcome::Reply(r) => r,
            other => panic!("expected reply, got {other:?}"),
        };
        let audit: AuditLogResult = serde_json::from_value(audit_resp.result.unwrap()).unwrap();
        assert!(
            audit
                .entries
                .iter()
                .any(|e| e.method == "poise.capture_window" && e.outcome == AuditOutcome::Denied),
            "expected denied capture_window in audit log: {:?}",
            audit.entries
        );
        assert!(
            audit
                .entries
                .iter()
                .any(|e| e.method == "ai.solve_layout" && e.outcome == AuditOutcome::DryRun),
            "expected dry_run solve_layout in audit log: {:?}",
            audit.entries
        );
        assert!(
            audit
                .entries
                .iter()
                .any(|e| e.method == "poise.get_desktop" && e.outcome == AuditOutcome::Denied),
            "expected post-revoke denied get_desktop in audit log: {:?}",
            audit.entries
        );
    }

    #[test]
    fn virtual_input_enforces_capability_workspace_scope_and_audit_log() {
        let mut backend = MockBackend::new();
        let mut admin = backend.sessions.register_session(backend.clock_ms);

        let (runner_ws, _) = backend
            .wm
            .create_agent_workspace("agent:runner", "runner", Size::new(1024.0, 768.0))
            .unwrap();
        let (agent_win, _) = backend
            .wm
            .open_window_on_workspace(runner_ws, "runner-app", "agent.app")
            .unwrap();

        // 1. Default minted token has inject_input = false!
        let default_mint = match dispatch_session_rpc_with_identity_line(
            r#"{"jsonrpc":"2.0","id":1,"method":"ai.mint_token","params":{"agent_id":"no-input","allowed_workspaces":["agent:runner"]}}"#,
            &mut admin,
            &mut backend,
        ) {
            SessionRpcOutcome::Reply(r) => r,
            other => panic!("expected reply, got {other:?}"),
        };
        let tok_no_input: MintedTokenResult =
            serde_json::from_value(default_mint.result.unwrap()).unwrap();
        assert!(!tok_no_input.capabilities.inject_input);

        // 2. Explicit opt-in token has inject_input = true scoped to agent:runner.
        let opt_in_mint = match dispatch_session_rpc_with_identity_line(
            r#"{"jsonrpc":"2.0","id":2,"method":"ai.mint_token","params":{"agent_id":"runner","allowed_workspaces":["agent:runner"],"inject_input":true}}"#,
            &mut admin,
            &mut backend,
        ) {
            SessionRpcOutcome::Reply(r) => r,
            other => panic!("expected reply, got {other:?}"),
        };
        let tok_runner: MintedTokenResult =
            serde_json::from_value(opt_in_mint.result.unwrap()).unwrap();
        assert!(tok_runner.capabilities.inject_input);

        // Authenticate both sessions.
        let mut s_no_input = backend.sessions.register_session(backend.clock_ms);
        let _ = dispatch_session_rpc_with_identity_line(
            &format!(
                r#"{{"jsonrpc":"2.0","id":3,"method":"ai.authenticate","params":{{"token":"{}"}}}}"#,
                tok_no_input.token
            ),
            &mut s_no_input,
            &mut backend,
        );
        let mut s_runner = backend.sessions.register_session(backend.clock_ms);
        let _ = dispatch_session_rpc_with_identity_line(
            &format!(
                r#"{{"jsonrpc":"2.0","id":4,"method":"ai.authenticate","params":{{"token":"{}"}}}}"#,
                tok_runner.token
            ),
            &mut s_runner,
            &mut backend,
        );

        // Token without inject_input is DENIED even on its own workspace.
        let denied_cap = match dispatch_session_rpc_with_identity_line(
            &format!(
                r#"{{"jsonrpc":"2.0","id":5,"method":"ai.click_window","params":{{"window_id":{},"x":10.0,"y":20.0}}}}"#,
                agent_win.raw()
            ),
            &mut s_no_input,
            &mut backend,
        ) {
            SessionRpcOutcome::Reply(r) => r,
            other => panic!("expected reply, got {other:?}"),
        };
        assert_eq!(denied_cap.error.unwrap().code, ERR_PERMISSION_DENIED);

        // Token with inject_input targeting human window 1 (workspace "1") is DENIED.
        let denied_scope = match dispatch_session_rpc_with_identity_line(
            r#"{"jsonrpc":"2.0","id":6,"method":"ai.click_window","params":{"window_id":1,"x":5.0,"y":5.0}}"#,
            &mut s_runner,
            &mut backend,
        ) {
            SessionRpcOutcome::Reply(r) => r,
            other => panic!("expected reply, got {other:?}"),
        };
        assert_eq!(denied_scope.error.unwrap().code, ERR_PERMISSION_DENIED);

        // Token with inject_input targeting agent_win on agent:runner SUCCEEDS for all 4 RPCs.
        for (req_id, line) in [
            (
                7,
                format!(
                    r#"{{"jsonrpc":"2.0","id":7,"method":"ai.click_window","params":{{"window_id":{},"x":42.5,"y":18.0,"button":"right","action":"click"}}}}"#,
                    agent_win.raw()
                ),
            ),
            (
                8,
                format!(
                    r#"{{"jsonrpc":"2.0","id":8,"method":"ai.scroll_window","params":{{"window_id":{},"x":42.5,"y":18.0,"dx":0.0,"dy":-15.0}}}}"#,
                    agent_win.raw()
                ),
            ),
            (
                9,
                format!(
                    r#"{{"jsonrpc":"2.0","id":9,"method":"ai.send_key","params":{{"window_id":{},"key":"Return","modifiers":["ctrl"],"action":"tap"}}}}"#,
                    agent_win.raw()
                ),
            ),
            (
                10,
                format!(
                    r#"{{"jsonrpc":"2.0","id":10,"method":"ai.type_text","params":{{"window_id":{},"text":"Ok!"}}}}"#,
                    agent_win.raw()
                ),
            ),
        ] {
            let resp =
                match dispatch_session_rpc_with_identity_line(&line, &mut s_runner, &mut backend) {
                    SessionRpcOutcome::Reply(r) => r,
                    other => panic!("expected reply for id {req_id}, got {other:?}"),
                };
            assert!(
                resp.error.is_none(),
                "req {req_id} failed: {:?}",
                resp.error
            );
            let res: VirtualInputResult = serde_json::from_value(resp.result.unwrap()).unwrap();
            assert_eq!(res.window_id, agent_win.raw());
            assert_eq!(res.workspace.as_deref(), Some("agent:runner"));
            assert!(!res.focus_stolen);
        }
        assert_eq!(backend.injected_inputs.len(), 4);

        // Audit journal recorded both Denied and Allowed entries with window_id + workspace + method.
        let denied = backend.audit.query(
            &AuditQueryParams {
                outcome: Some(AuditOutcome::Denied),
                ..AuditQueryParams::default()
            },
            None,
        );
        assert!(denied.entries.iter().any(|e| {
            e.agent_id == "no-input"
                && e.method == "ai.click_window"
                && e.workspace.as_deref() == Some("agent:runner")
                && e.windows == vec![agent_win.raw()]
        }));
        assert!(denied.entries.iter().any(|e| {
            e.agent_id == "runner"
                && e.method == "ai.click_window"
                && e.workspace.as_deref() == Some("1")
                && e.windows == vec![1]
        }));
    }

    #[test]
    fn workflow_preflight_atomic_denial_and_runtime_rollback() {
        use crate::workflow::{WorkflowStep, WorkflowStepStatus};

        let mut backend = MockBackend::new();
        let (w_agent, _) = backend.wm.open_window("agent-runner", "foot");
        let ws_id = backend
            .wm
            .create_agent_workspace("agent:wf", "wf-bot", Size::new(1000.0, 700.0))
            .unwrap()
            .0;
        let _ = backend
            .wm
            .open_window_on_workspace(ws_id, "existing-agent", "foot");

        // 1. Scoped session WITHOUT inject_input attempts an atomic workflow containing click_window:
        //    MUST reject in pre-flight with ZERO partial side effects (workspace agent:new NOT created)
        //    and record AuditOutcome::Denied in AuditJournal!
        let mut s_no_input = SessionIdentity {
            session_id: 42,
            agent_id: "limited-bot".to_string(),
            token_id: None,
            preset: None,
            is_admin: false,
            capabilities: AgentCapabilities::scoped_default()
                .with_allowed_workspaces(vec!["agent:wf".into(), "agent:new".into()]),
            connected_at_ms: 1000,
        };
        let bad_plan = WorkflowPlan {
            name: Some("unauthorized-wf".into()),
            atomic: true,
            rollback_on_error: true,
            steps: vec![
                WorkflowStep::CreateAgentWorkspace {
                    name: "agent:new".into(),
                    owner: Some("limited-bot".into()),
                    width: Some(800.0),
                    height: Some(600.0),
                },
                WorkflowStep::ClickWindow {
                    window_id: 4,
                    x: 10.0,
                    y: 10.0,
                    button: VirtualPointerButton::Left,
                    action: PointerAction::Click,
                },
            ],
        };
        let req_bad = JsonRpcRequest {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id: Some(json!(1)),
            method: "ai.run_workflow".to_string(),
            params: serde_json::to_value(&bad_plan).unwrap(),
        };
        let resp_bad =
            match dispatch_session_rpc_with_identity(&req_bad, &mut s_no_input, &mut backend) {
                SessionRpcOutcome::Reply(r) => r,
                other => panic!("expected reply, got {other:?}"),
            };
        assert_eq!(resp_bad.error.unwrap().code, ERR_PERMISSION_DENIED);
        assert!(
            backend.wm.find_workspace_by_name("agent:new").is_none(),
            "atomic pre-flight rejection must leave ZERO side effects"
        );
        let denied = backend.audit.query(
            &AuditQueryParams {
                agent_id: Some("limited-bot".into()),
                outcome: Some(AuditOutcome::Denied),
                ..AuditQueryParams::default()
            },
            None,
        );
        assert_eq!(denied.entries.len(), 1);
        assert_eq!(denied.entries[0].method, "ai.run_workflow");

        // 2. Runtime failure mid-workflow with rollback_on_error=true restores prior WmState cleanly!
        let mut admin = SessionIdentity::local_admin(1, 1000);
        let failing_plan = WorkflowPlan {
            name: Some("rollback-wf".into()),
            atomic: true,
            rollback_on_error: true,
            steps: vec![
                WorkflowStep::CreateAgentWorkspace {
                    name: "agent:temp-rollback".into(),
                    owner: Some("admin".into()),
                    width: Some(900.0),
                    height: Some(600.0),
                },
                WorkflowStep::AnnotateWindow {
                    window_id: w_agent.raw(),
                    badge: Some("TEMP".into()),
                    status: Some("working".into()),
                    owner: Some("admin".into()),
                    tags: None,
                    clear: false,
                },
                WorkflowStep::CaptureWindow {
                    window_id: 999_999,
                    max_width: None,
                    include_png: true,
                },
                WorkflowStep::PeekWorkspace {
                    workspace: Some("agent:temp-rollback".into()),
                    style: Some("pip".into()),
                },
            ],
        };
        let req_fail = JsonRpcRequest {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id: Some(json!(2)),
            method: "ai.run_workflow".to_string(),
            params: serde_json::to_value(&failing_plan).unwrap(),
        };
        let resp_fail =
            match dispatch_session_rpc_with_identity(&req_fail, &mut admin, &mut backend) {
                SessionRpcOutcome::Reply(r) => r,
                other => panic!("expected reply, got {other:?}"),
            };
        assert!(resp_fail.error.is_none());
        let report: WorkflowRunReport = serde_json::from_value(resp_fail.result.unwrap()).unwrap();
        assert!(!report.succeeded);
        assert!(report.rolled_back);
        assert_eq!(report.steps[0].status, WorkflowStepStatus::Ok);
        assert_eq!(report.steps[1].status, WorkflowStepStatus::Ok);
        assert_eq!(report.steps[2].status, WorkflowStepStatus::Failed);
        assert_eq!(report.steps[3].status, WorkflowStepStatus::Skipped);
        // Verify rollback completely removed agent:temp-rollback and restored annotation!
        assert!(
            backend
                .wm
                .find_workspace_by_name("agent:temp-rollback")
                .is_none()
        );
        assert!(backend.wm.window_annotation(w_agent).unwrap().is_empty());

        // 3. Full happy-path workflow executes atomically and returns captures!
        let ok_plan = WorkflowPlan {
            name: Some("e2e-happy".into()),
            atomic: true,
            rollback_on_error: true,
            steps: vec![
                WorkflowStep::CreateAgentWorkspace {
                    name: "agent:run".into(),
                    owner: Some("claude".into()),
                    width: Some(1200.0),
                    height: Some(720.0),
                },
                WorkflowStep::AssignWindow {
                    window_id: w_agent.raw(),
                    workspace: "agent:run".into(),
                },
                WorkflowStep::SolveLayout {
                    workspace: Some("agent:run".into()),
                    constraints: vec![PaneConstraint::new(w_agent, PaneRole::Primary)],
                    gap: Some(6.0),
                    label: None,
                },
                WorkflowStep::AnnotateWindow {
                    window_id: w_agent.raw(),
                    badge: Some("BOT".into()),
                    status: Some("working".into()),
                    owner: Some("claude".into()),
                    tags: None,
                    clear: false,
                },
                WorkflowStep::ClickWindow {
                    window_id: w_agent.raw(),
                    x: 24.0,
                    y: 36.0,
                    button: VirtualPointerButton::Left,
                    action: PointerAction::Click,
                },
                WorkflowStep::TypeText {
                    window_id: w_agent.raw(),
                    text: "hi".into(),
                },
                WorkflowStep::CaptureWindow {
                    window_id: w_agent.raw(),
                    max_width: None,
                    include_png: true,
                },
            ],
        };
        let req_ok = JsonRpcRequest {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id: Some(json!(3)),
            method: "ai.run_workflow".to_string(),
            params: serde_json::to_value(&ok_plan).unwrap(),
        };
        let resp_ok = match dispatch_session_rpc_with_identity(&req_ok, &mut admin, &mut backend) {
            SessionRpcOutcome::Reply(r) => r,
            other => panic!("expected reply, got {other:?}"),
        };
        assert!(resp_ok.error.is_none());
        let ok_report: WorkflowRunReport = serde_json::from_value(resp_ok.result.unwrap()).unwrap();
        assert!(ok_report.succeeded);
        assert!(!ok_report.rolled_back);
        assert_eq!(ok_report.completed_steps, 7);
        assert_eq!(ok_report.captures.len(), 1);
        assert!(ok_report.captures[0].png_base64.is_some());
    }

    #[test]
    fn desktop_profiles_and_agent_hud_over_rpc() {
        let mut backend = MockBackend::new();
        let mut caps = AgentCapabilities::full();

        let list_r = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":1,"method":"ai.list_profiles","params":{}}"#,
            &mut caps,
            &mut backend,
        )
        .unwrap();
        let list: ProfileListResult = serde_json::from_value(list_r.result.unwrap()).unwrap();
        assert_eq!(list.count, 3);

        let save_r = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":2,"method":"ai.save_profile","params":{"name":"custom-focus"}}"#,
            &mut caps,
            &mut backend,
        )
        .unwrap();
        let saved: ProfileSaveResult = serde_json::from_value(save_r.result.unwrap()).unwrap();
        assert_eq!(saved.profile.name, "custom-focus");

        let preview_r = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":3,"method":"ai.apply_profile","params":{"name":"deep-code","preview":true}}"#,
            &mut caps,
            &mut backend,
        )
        .unwrap();
        let prev: ProfileApplyResult = serde_json::from_value(preview_r.result.unwrap()).unwrap();
        assert!(prev.preview);
        assert_eq!(prev.composition_mode.as_deref(), Some("layout_preview"));

        let del_builtin = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":4,"method":"ai.delete_profile","params":{"name":"deep-code"}}"#,
            &mut caps,
            &mut backend,
        )
        .unwrap();
        assert!(del_builtin.error.is_some());

        let del_custom = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":5,"method":"ai.delete_profile","params":{"name":"custom-focus"}}"#,
            &mut caps,
            &mut backend,
        )
        .unwrap();
        let del: ProfileDeleteResult = serde_json::from_value(del_custom.result.unwrap()).unwrap();
        assert!(del.deleted);

        let hud_r = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":6,"method":"ai.toggle_agent_hud","params":{"enabled":true}}"#,
            &mut caps,
            &mut backend,
        )
        .unwrap();
        let hud: AgentHudResult = serde_json::from_value(hud_r.result.unwrap()).unwrap();
        assert!(hud.active);
        assert_eq!(hud.composition_mode, "agent_hud");
    }

    #[test]
    fn workspace_scoped_agent_cannot_end_the_session() {
        let scoped =
            AgentCapabilities::full().with_allowed_workspaces(vec!["agent:alpha".to_string()]);
        let exit = [WmCommand::WithCriteria {
            criteria: Box::default(),
            same_match: false,
            inner: Box::new(WmCommand::Exit),
        }];
        let id = Value::from(1);
        let wm = WmState::new();
        assert!(check_commands_workspace_scope(&id, &scoped, &wm, &exit).is_err());
        assert!(
            check_commands_workspace_scope(&id, &AgentCapabilities::full(), &wm, &exit).is_ok()
        );
    }

    #[test]
    fn semantic_rules_conditional_capture_visual_wait_and_config_roundtrip() {
        let mut backend = MockBackend::new();
        let mut admin_caps = AgentCapabilities::full();

        // 1. Add semantic rule via RPC and verify it is listed & audited.
        let add_r = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":1,"method":"ai.add_rule","params":{"id":"agent-web","matcher":{"app_id_glob":"agent-*","initial_only":true},"action":{"assign_workspace":"agent:web","auto_create_agent_workspace":true,"focus_policy":"no_focus","annotation":{"status":"working"}}}}"#,
            &mut admin_caps,
            &mut backend,
        )
        .unwrap();
        assert!(add_r.error.is_none(), "add_rule error: {:?}", add_r.error);
        let added: RuleAddResult = serde_json::from_value(add_r.result.unwrap()).unwrap();
        assert_eq!(added.rule.id, "agent-web");

        // Workspace-scoped agent cannot add rules targeting another workspace or global rules.
        let mut scoped_caps =
            AgentCapabilities::scoped_default().with_allowed_workspaces(vec!["agent:alpha".into()]);
        let denied_ws = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":2,"method":"ai.add_rule","params":{"id":"escape","matcher":{"app_id_glob":"*"},"action":{"assign_workspace":"1"}}}"#,
            &mut scoped_caps,
            &mut backend,
        )
        .unwrap();
        assert_eq!(denied_ws.error.unwrap().code, ERR_PERMISSION_DENIED);

        let denied_rm = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":3,"method":"ai.remove_rule","params":{"id":"agent-web"}}"#,
            &mut scoped_caps,
            &mut backend,
        )
        .unwrap();
        assert_eq!(denied_rm.error.unwrap().code, ERR_PERMISSION_DENIED);

        // 2. Conditional capture short-circuits when `if_changed_since_hash` matches.
        let cap1_r = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":4,"method":"ai.capture_window","params":{"window_id":1}}"#,
            &mut admin_caps,
            &mut backend,
        )
        .unwrap();
        let cap1: WindowCaptureResult = serde_json::from_value(cap1_r.result.unwrap()).unwrap();
        assert!(!cap1.unchanged);
        assert!(!cap1.png_base64.is_empty());
        assert_eq!(cap1.dhash64.len(), 16);

        let cap2_r = dispatch_rpc_line(
            &format!(
                r#"{{"jsonrpc":"2.0","id":5,"method":"ai.capture_window","params":{{"window_id":1,"if_changed_since_hash":"{}"}}}}"#,
                cap1.dhash64
            ),
            &mut admin_caps,
            &mut backend,
        )
        .unwrap();
        let cap2: WindowCaptureResult = serde_json::from_value(cap2_r.result.unwrap()).unwrap();
        assert!(cap2.unchanged);
        assert!(cap2.png_base64.is_empty());

        // 3. `ai.wait_for_visual_change` arms `SessionRpcOutcome::ArmVisualWait`.
        let wait_out = dispatch_session_rpc_line(
            &format!(
                r#"{{"jsonrpc":"2.0","id":6,"method":"ai.wait_for_visual_change","params":{{"window_id":1,"since_hash":"{}","min_change_ratio":0.05,"timeout_ms":1500}}}}"#,
                cap1.dhash64
            ),
            &mut admin_caps,
            &mut backend,
        );
        assert!(matches!(
            wait_out,
            SessionRpcOutcome::ArmVisualWait {
                window_id: WindowId(1),
                timeout_ms: 1500,
                ..
            }
        ));

        // 4. Save custom profile + export TOML -> clear -> import -> verify restored.
        let _ = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":7,"method":"ai.save_profile","params":{"name":"my-saved"}}"#,
            &mut admin_caps,
            &mut backend,
        )
        .unwrap();

        let exp_r = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":8,"method":"ai.export_config","params":{"format":"toml"}}"#,
            &mut admin_caps,
            &mut backend,
        )
        .unwrap();
        let exported: ConfigExportResult = serde_json::from_value(exp_r.result.unwrap()).unwrap();
        assert_eq!(exported.format, ConfigFormat::Toml);
        assert_eq!(exported.rule_count, 1);
        assert_eq!(exported.profile_count, 1);

        let _ = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":9,"method":"ai.remove_rule","params":{"id":"agent-web"}}"#,
            &mut admin_caps,
            &mut backend,
        )
        .unwrap();
        let _ = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":10,"method":"ai.delete_profile","params":{"name":"my-saved"}}"#,
            &mut admin_caps,
            &mut backend,
        )
        .unwrap();
        assert_eq!(backend.wm.semantic_rules.len(), 0);

        let imp_r = dispatch_rpc_line(
            &serde_json::to_string(&json!({
                "jsonrpc": "2.0",
                "id": 11,
                "method": "ai.import_config",
                "params": {
                    "content": exported.encoded,
                    "format": "toml",
                    "replace": true,
                }
            }))
            .unwrap(),
            &mut admin_caps,
            &mut backend,
        )
        .unwrap();
        let imported: ConfigImportResult = serde_json::from_value(imp_r.result.unwrap()).unwrap();
        assert!(imported.replaced);
        assert_eq!(imported.imported_rules, 1);
        assert_eq!(imported.imported_profiles, 1);
        assert_eq!(backend.wm.semantic_rules.len(), 1);
        assert!(backend.wm.profiles.get("my-saved").is_some());
    }

    #[test]
    fn v04_m4_timeline_rpcs_scrub_and_telemetry_work_end_to_end() {
        let mut backend = MockBackend::new();
        let mut admin_caps = AgentCapabilities::full();
        let r1_init = backend.wm.window_rect(WindowId(1)).unwrap();

        // 1. Mark initial keyframe, mutate layout, mark second keyframe.
        let m1_resp = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":1,"method":"ai.timeline_mark","params":{"label":"before-splitv"}}"#,
            &mut admin_caps,
            &mut backend,
        )
        .unwrap();
        let m1: TimelineMarkResult = serde_json::from_value(m1_resp.result.unwrap()).unwrap();
        assert_eq!(m1.keyframe.label, "mark:before-splitv");

        let _ = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":2,"method":"poise.run_commands","params":{"commands":"layout splitv; [con_id=1] focus"}}"#,
            &mut admin_caps,
            &mut backend,
        )
        .unwrap();
        let r1_splitv = backend.wm.window_rect(WindowId(1)).unwrap();
        assert_ne!(r1_init, r1_splitv);

        let m2_resp = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":3,"method":"ai.timeline_mark","params":{"label":"after-splitv"}}"#,
            &mut admin_caps,
            &mut backend,
        )
        .unwrap();
        let m2: TimelineMarkResult = serde_json::from_value(m2_resp.result.unwrap()).unwrap();

        // 2. List & diff keyframes without mutating live state.
        let list_resp = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":4,"method":"ai.timeline_list","params":{}}"#,
            &mut admin_caps,
            &mut backend,
        )
        .unwrap();
        let listed: TimelineListResult = serde_json::from_value(list_resp.result.unwrap()).unwrap();
        assert!(listed.keyframes.len() >= 3);

        let diff_resp = dispatch_rpc_line(
            &serde_json::to_string(&json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "ai.timeline_diff",
                "params": { "from_seq": m1.keyframe.seq, "to_seq": m2.keyframe.seq }
            }))
            .unwrap(),
            &mut admin_caps,
            &mut backend,
        )
        .unwrap();
        let diff_res: TimelineDiffResult =
            serde_json::from_value(diff_resp.result.unwrap()).unwrap();
        assert!(diff_res.diff.changed);
        assert_eq!(diff_res.diff.window_changes.len(), 2);

        // 3. Dry-run & preview restore leave WM untouched; live restore + undo reverses cleanly.
        let dry_resp = dispatch_rpc_line(
            &serde_json::to_string(&json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "ai.timeline_restore",
                "params": { "seq": m1.keyframe.seq, "dry_run": true }
            }))
            .unwrap(),
            &mut admin_caps,
            &mut backend,
        )
        .unwrap();
        let dry_res: TimelineRestoreResult =
            serde_json::from_value(dry_resp.result.unwrap()).unwrap();
        assert!(dry_res.dry_run);
        assert!(!dry_res.restored);
        assert_eq!(backend.wm.window_rect(WindowId(1)).unwrap(), r1_splitv);

        let prev_resp = dispatch_rpc_line(
            &serde_json::to_string(&json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "ai.timeline_restore",
                "params": { "seq": m1.keyframe.seq, "preview": true }
            }))
            .unwrap(),
            &mut admin_caps,
            &mut backend,
        )
        .unwrap();
        let prev_res: TimelineRestoreResult =
            serde_json::from_value(prev_resp.result.unwrap()).unwrap();
        assert!(prev_res.preview);
        assert_eq!(prev_res.composition_mode.as_deref(), Some("layout_preview"));
        assert_eq!(backend.wm.window_rect(WindowId(1)).unwrap(), r1_splitv);

        let live_resp = dispatch_rpc_line(
            &serde_json::to_string(&json!({
                "jsonrpc": "2.0",
                "id": 8,
                "method": "ai.timeline_restore",
                "params": { "seq": m1.keyframe.seq }
            }))
            .unwrap(),
            &mut admin_caps,
            &mut backend,
        )
        .unwrap();
        let live_res: TimelineRestoreResult =
            serde_json::from_value(live_resp.result.unwrap()).unwrap();
        assert!(live_res.restored);
        assert!(live_res.checkpoint_id.is_some());
        assert_eq!(backend.wm.window_rect(WindowId(1)).unwrap(), r1_init);

        // 4. Scrub timeline toggle & telemetry check (including capture_window dhash64 cache hit).
        let scrub_resp = dispatch_rpc_line(
            &serde_json::to_string(&json!({
                "jsonrpc": "2.0",
                "id": 9,
                "method": "ai.scrub_timeline",
                "params": { "enabled": true, "seq": m1.keyframe.seq }
            }))
            .unwrap(),
            &mut admin_caps,
            &mut backend,
        )
        .unwrap();
        let scrub: TimelineScrubResult =
            serde_json::from_value(scrub_resp.result.unwrap()).unwrap();
        assert!(scrub.active);
        assert_eq!(scrub.composition_mode, "timeline_scrub");
        assert_eq!(
            scrub.selected_keyframe.as_ref().map(|k| k.seq),
            Some(m1.keyframe.seq)
        );

        let cap1_resp = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":10,"method":"ai.capture_window","params":{"window_id":1}}"#,
            &mut admin_caps,
            &mut backend,
        )
        .unwrap();
        let cap1: WindowCaptureResult = serde_json::from_value(cap1_resp.result.unwrap()).unwrap();
        assert!(!cap1.unchanged);

        let cap2_resp = dispatch_rpc_line(
            &serde_json::to_string(&json!({
                "jsonrpc": "2.0",
                "id": 11,
                "method": "ai.capture_window",
                "params": { "window_id": 1, "if_changed_since_hash": cap1.dhash64 }
            }))
            .unwrap(),
            &mut admin_caps,
            &mut backend,
        )
        .unwrap();
        let cap2: WindowCaptureResult = serde_json::from_value(cap2_resp.result.unwrap()).unwrap();
        assert!(cap2.unchanged);

        let tel_resp = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":12,"method":"ai.get_telemetry","params":{}}"#,
            &mut admin_caps,
            &mut backend,
        )
        .unwrap();
        let tel: DesktopTelemetrySnapshot =
            serde_json::from_value(tel_resp.result.unwrap()).unwrap();
        assert_eq!(tel.compositor.active_outputs, 1);
        assert_eq!(tel.compositor.active_windows, 2);
        assert_eq!(tel.ai.capture_window_total, 2);
        assert_eq!(tel.ai.capture_window_cache_hits, 1);
        assert!(tel.ai.total_rpc_calls >= 11);
        assert_eq!(tel.ai.dry_run_calls, 1);
    }

    #[test]
    fn compile_intent_enforces_capabilities_preview_execute_audit_and_telemetry() {
        let mut backend = MockBackend::new();
        let mut admin_caps = AgentCapabilities::full();

        let orig_editor = backend.wm.window_rect(WindowId(1)).unwrap();
        let orig_term = backend.wm.window_rect(WindowId(2)).unwrap();

        // 1. Dry-run spatial intent -> compiles + returns LayoutDiff, zero mutation, logged as DryRun.
        let dry_resp = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":1,"method":"ai.compile_intent","params":{"text":"put terminal left 60% and editor right","dry_run":true}}"#,
            &mut admin_caps,
            &mut backend,
        )
        .unwrap();
        let dry: CompileIntentResult = serde_json::from_value(dry_resp.result.unwrap()).unwrap();
        assert!(dry.dry_run);
        assert!(!dry.executed);
        assert!(dry.diff.is_some());
        assert_eq!(dry.compiled.matched_windows, vec![2, 1]);
        assert_eq!(backend.wm.window_rect(WindowId(1)).unwrap(), orig_editor);
        assert_eq!(backend.wm.window_rect(WindowId(2)).unwrap(), orig_term);

        // 2. Preview spatial intent -> activates LayoutPreviewMode with zero mutation.
        let prev_resp = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":2,"method":"ai.compile_intent","params":{"text":"put terminal left 60% and editor right","preview":true}}"#,
            &mut admin_caps,
            &mut backend,
        )
        .unwrap();
        let prev: CompileIntentResult = serde_json::from_value(prev_resp.result.unwrap()).unwrap();
        assert!(prev.preview);
        assert!(!prev.executed);
        assert_eq!(prev.composition_mode.as_deref(), Some("layout_preview"));
        assert!(backend.preview.is_some());
        assert_eq!(backend.wm.window_rect(WindowId(2)).unwrap(), orig_term);

        // 3. Execute live -> mutates geometry to 60%/40% with undo checkpoint!
        let exec_resp = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":3,"method":"ai.compile_intent","params":{"text":"put terminal left 60% and editor right","execute":true}}"#,
            &mut admin_caps,
            &mut backend,
        )
        .unwrap();
        let exec: CompileIntentResult = serde_json::from_value(exec_resp.result.unwrap()).unwrap();
        assert!(exec.executed);
        assert!(exec.checkpoint_id.is_some());
        let new_term = backend.wm.window_rect(WindowId(2)).unwrap();
        let new_editor = backend.wm.window_rect(WindowId(1)).unwrap();
        assert!(new_term.x < new_editor.x);
        assert!(
            new_term.w > new_editor.w * 1.35,
            "expected ~60/40 split, got term={new_term:?}, editor={new_editor:?}"
        );

        // 4. Undo intent restores original geometry!
        let undo_resp = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":4,"method":"ai.compile_intent","params":{"text":"undo"}}"#,
            &mut admin_caps,
            &mut backend,
        )
        .unwrap();
        let undo: CompileIntentResult = serde_json::from_value(undo_resp.result.unwrap()).unwrap();
        assert!(undo.executed);
        assert_eq!(backend.wm.window_rect(WindowId(1)).unwrap(), orig_editor);
        assert_eq!(backend.wm.window_rect(WindowId(2)).unwrap(), orig_term);

        // 5. Read-only capability session MUST be denied mutating intents!
        let mut ro_caps = AgentCapabilities::read_only();
        let denied = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":5,"method":"ai.compile_intent","params":{"text":"tag terminal working"}}"#,
            &mut ro_caps,
            &mut backend,
        )
        .unwrap();
        assert_eq!(denied.error.unwrap().code, ERR_PERMISSION_DENIED);

        // 6. Toggle command palette RPC works cleanly.
        let pal_resp = dispatch_rpc_line(
            r#"{"jsonrpc":"2.0","id":6,"method":"ai.toggle_command_palette","params":{"enabled":true,"initial_query":"apply profile deep-code"}}"#,
            &mut admin_caps,
            &mut backend,
        )
        .unwrap();
        let pal: CommandPaletteResult = serde_json::from_value(pal_resp.result.unwrap()).unwrap();
        assert!(pal.active);
        assert_eq!(pal.composition_mode, "command_palette");
        assert_eq!(pal.query, "apply profile deep-code");

        // 7. Verify AuditJournal & Telemetry counters recorded all calls accurately.
        let tel = backend.telemetry.snapshot(2_000, &backend.wm, 0);
        assert_eq!(tel.ai.intents_compiled, 4);
        assert_eq!(tel.ai.intents_executed, 2);
        let audit_all = backend.audit.query(&AuditQueryParams::default(), None);
        assert!(
            audit_all
                .entries
                .iter()
                .any(|e| e.method == "ai.compile_intent" && e.outcome == AuditOutcome::DryRun)
        );
        assert!(
            audit_all
                .entries
                .iter()
                .any(|e| e.method == "ai.compile_intent" && e.outcome == AuditOutcome::Denied)
        );
    }

    #[test]
    fn approval_queue_gates_executes_rejects_and_enforces_focus_guard() {
        let mut backend = MockBackend::new();
        let mut admin = SessionIdentity::local_admin(1, 1_000);

        // 1. Mint scoped token with inject_input=true + require_approval_for=[InjectInput].
        let mint_req = JsonRpcRequest {
            jsonrpc: JSONRPC_VERSION.into(),
            id: Some(json!(1)),
            method: "ai.mint_token".into(),
            params: json!({
                "agent_id": "clicker",
                "inject_input": true,
                "require_approval_for": ["inject_input"],
            }),
        };
        let SessionRpcOutcome::Reply(mint_resp) =
            dispatch_session_rpc_with_identity(&mint_req, &mut admin, &mut backend)
        else {
            panic!("expected reply");
        };
        let minted: MintedTokenResult = serde_json::from_value(mint_resp.result.unwrap()).unwrap();
        assert!(minted.capabilities.inject_input);
        assert_eq!(
            minted.capabilities.require_approval_for,
            vec![Capability::InjectInput]
        );

        let mut agent = SessionIdentity::local_admin(2, 1_000);
        let auth_req = JsonRpcRequest {
            jsonrpc: JSONRPC_VERSION.into(),
            id: Some(json!(2)),
            method: "ai.authenticate".into(),
            params: json!({ "token": minted.token }),
        };
        let SessionRpcOutcome::Reply(auth_resp) =
            dispatch_session_rpc_with_identity(&auth_req, &mut agent, &mut backend)
        else {
            panic!("expected reply");
        };
        assert!(auth_resp.error.is_none());

        // 2. Agent calls ai.click_window -> queued as Pending, NeedsApproval tag set, ZERO input injected!
        let click_req = JsonRpcRequest {
            jsonrpc: JSONRPC_VERSION.into(),
            id: Some(json!(3)),
            method: "ai.click_window".into(),
            params: json!({ "window_id": 1, "x": 42.0, "y": 24.0 }),
        };
        let SessionRpcOutcome::Reply(click_resp) =
            dispatch_session_rpc_with_identity(&click_req, &mut agent, &mut backend)
        else {
            panic!("expected reply");
        };
        let queued: ApprovalQueuedResult =
            serde_json::from_value(click_resp.result.unwrap()).unwrap();
        assert!(queued.queued);
        assert_eq!(queued.status, "pending");
        assert!(backend.injected_inputs.is_empty());
        assert_eq!(
            backend
                .wm
                .window_annotation(WindowId(1))
                .and_then(|a| a.status.as_deref()),
            Some("needs_approval")
        );
        assert_eq!(backend.approval_events.len(), 1);
        assert_eq!(backend.approval_events[0].0, "approval.requested");

        // Non-admin agent cannot self-approve!
        let self_approve = JsonRpcRequest {
            jsonrpc: JSONRPC_VERSION.into(),
            id: Some(json!(4)),
            method: "ai.approve_request".into(),
            params: json!({ "id": queued.approval_id }),
        };
        let SessionRpcOutcome::Reply(self_resp) =
            dispatch_session_rpc_with_identity(&self_approve, &mut agent, &mut backend)
        else {
            panic!("expected reply");
        };
        assert_eq!(self_resp.error.unwrap().code, ERR_PERMISSION_DENIED);

        // 3. Admin approves -> executes exact click atomically & restores tag!
        let SessionRpcOutcome::Reply(app_resp) =
            dispatch_session_rpc_with_identity(&self_approve, &mut admin, &mut backend)
        else {
            panic!("expected reply");
        };
        let resolved: ApprovalResolveResult =
            serde_json::from_value(app_resp.result.unwrap()).unwrap();
        assert_eq!(resolved.status, ApprovalStatus::Approved);
        assert!(resolved.execution_result.is_some());
        assert_eq!(backend.injected_inputs.len(), 1);
        assert_eq!(backend.injected_inputs[0].0, WindowId(1));
        assert_eq!(
            backend
                .wm
                .window_annotation(WindowId(1))
                .and_then(|a| a.status.as_deref()),
            None
        );

        // 4. Reject flow logs Denied in AuditJournal with zero side effects.
        let SessionRpcOutcome::Reply(click_resp2) =
            dispatch_session_rpc_with_identity(&click_req, &mut agent, &mut backend)
        else {
            panic!("expected reply");
        };
        let queued2: ApprovalQueuedResult =
            serde_json::from_value(click_resp2.result.unwrap()).unwrap();
        let rej_req = JsonRpcRequest {
            jsonrpc: JSONRPC_VERSION.into(),
            id: Some(json!(5)),
            method: "ai.reject_request".into(),
            params: json!({ "id": queued2.approval_id, "reason": "not now" }),
        };
        let SessionRpcOutcome::Reply(rej_resp) =
            dispatch_session_rpc_with_identity(&rej_req, &mut admin, &mut backend)
        else {
            panic!("expected reply");
        };
        let rej: ApprovalResolveResult = serde_json::from_value(rej_resp.result.unwrap()).unwrap();
        assert_eq!(rej.status, ApprovalStatus::Rejected);
        assert_eq!(backend.injected_inputs.len(), 1);
        let denied_entries = backend.audit.query(
            &AuditQueryParams {
                outcome: Some(AuditOutcome::Denied),
                ..AuditQueryParams::default()
            },
            None,
        );
        assert!(
            denied_entries
                .entries
                .iter()
                .any(|e| e.method == "ai.click_window" && e.agent_id == "clicker")
        );

        // 5. Focus Guard blocks focused-window rearrangement during human cooldown.
        let fg_req = JsonRpcRequest {
            jsonrpc: JSONRPC_VERSION.into(),
            id: Some(json!(6)),
            method: "ai.set_focus_guard".into(),
            params: json!({
                "enabled": true,
                "cooldown_ms": 2000,
                "protect_focused_window": true,
            }),
        };
        let SessionRpcOutcome::Reply(fg_resp) =
            dispatch_session_rpc_with_identity(&fg_req, &mut admin, &mut backend)
        else {
            panic!("expected reply");
        };
        let fg_status: FocusGuardStatus = serde_json::from_value(fg_resp.result.unwrap()).unwrap();
        assert!(fg_status.enabled);

        backend.wm.focus_guard.record_human_input(1_000);
        backend.clock_ms = 1_500;
        let solve_req = JsonRpcRequest {
            jsonrpc: JSONRPC_VERSION.into(),
            id: Some(json!(7)),
            method: "ai.solve_layout".into(),
            params: json!({ "workspace": "1" }),
        };
        let SessionRpcOutcome::Reply(solve_resp) =
            dispatch_session_rpc_with_identity(&solve_req, &mut admin, &mut backend)
        else {
            panic!("expected reply");
        };
        assert_eq!(solve_resp.error.unwrap().code, ERR_PERMISSION_DENIED);
    }
}
