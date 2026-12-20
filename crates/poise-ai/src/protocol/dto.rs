//! Wire DTOs, JSON-RPC 2.0 envelopes, error codes, and parameter schemas for `POISE_AI_SOCK`.

use std::collections::{BTreeMap, BTreeSet};

use poise_math::Size;
use poise_wm::{AgentAnnotation, HistoryEntrySummary, LayoutDiff, WindowId};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::capabilities::{AgentCapabilities, Capability};
use crate::config_bundle::{AiStateBundle, ConfigFormat};
use crate::events::{EventFilter, EventTopic};
use crate::focus_guard::FocusGuardStatus;
use crate::profile::DesktopProfile;
use crate::recipe::ArrangeWorkspaceSpec;
use crate::rules::{FocusPolicy, RuleAction, RuleMatcher, SemanticRule};
use crate::session::{AgentRolePreset, RolePresetSummary};
use crate::solver::{PaneConstraint, SolvedLayout};
use crate::vision::VisualDiff;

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
/// Refused because the session is locked; works again after the unlock.
pub const ERR_SESSION_LOCKED: i32 = -32004;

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

#[derive(Debug, Deserialize)]
pub(super) struct HelloParams {
    #[serde(default)]
    pub(super) capabilities: Option<AgentCapabilities>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct ListWindowsParams {
    #[serde(default)]
    pub(super) workspace: Option<String>,
    #[serde(default)]
    pub(super) app_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct CaptureWindowParams {
    pub(super) window_id: u64,
    #[serde(default)]
    pub(super) max_width: Option<u32>,
    #[serde(default)]
    pub(super) if_changed_since_hash: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct CaptureWindowDiffParams {
    pub(super) window_id: u64,
    #[serde(default)]
    pub(super) max_width: Option<u32>,
    #[serde(default)]
    pub(super) include_png: Option<bool>,
    #[serde(default)]
    pub(super) tile_size: Option<u32>,
}

#[derive(Debug, Deserialize)]
pub(super) struct WaitForVisualChangeParams {
    pub(super) window_id: u64,
    #[serde(default)]
    pub(super) since_hash: Option<String>,
    #[serde(default)]
    pub(super) min_change_ratio: Option<f32>,
    #[serde(default)]
    pub(super) tile_size: Option<u32>,
    #[serde(default)]
    pub(super) timeout_ms: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct AddRuleParams {
    #[serde(default)]
    pub(super) id: Option<String>,
    #[serde(default)]
    pub(super) description: Option<String>,
    #[serde(default)]
    pub(super) matcher: Option<RuleMatcher>,
    #[serde(default)]
    pub(super) action: Option<RuleAction>,
    #[serde(default)]
    pub(super) priority: i32,
    // Optional ergonomic top-level aliases when `matcher` / `action` are omitted.
    #[serde(default)]
    pub(super) app_id_glob: Option<String>,
    #[serde(default)]
    pub(super) title_contains: Option<String>,
    #[serde(default)]
    pub(super) initial_only: bool,
    #[serde(default)]
    pub(super) assign_workspace: Option<String>,
    #[serde(default)]
    pub(super) auto_create_agent_workspace: bool,
    #[serde(default)]
    pub(super) floating: Option<bool>,
    #[serde(default)]
    pub(super) mark: Option<String>,
    #[serde(default)]
    pub(super) annotation: Option<AgentAnnotation>,
    #[serde(default)]
    pub(super) focus_policy: Option<FocusPolicy>,
}

impl AddRuleParams {
    pub(super) fn into_rule(self, fallback_id: impl FnOnce() -> String) -> SemanticRule {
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
pub(super) struct RemoveRuleParams {
    pub(super) id: String,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct ExportConfigParams {
    #[serde(default)]
    pub(super) format: Option<String>,
    #[serde(default)]
    pub(super) include_builtin_profiles: bool,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct ImportConfigParams {
    #[serde(default)]
    pub(super) bundle: Option<AiStateBundle>,
    #[serde(default)]
    pub(super) content: Option<String>,
    #[serde(default)]
    pub(super) format: Option<String>,
    #[serde(default)]
    pub(super) replace: bool,
}

#[derive(Debug, Deserialize)]
pub(super) struct FocusWindowParams {
    pub(super) window_id: u64,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(super) enum CommandInput {
    Single(String),
    List(Vec<String>),
}

#[derive(Debug, Deserialize)]
pub(super) struct RunCommandsParams {
    pub(super) commands: CommandInput,
    #[serde(default)]
    pub(super) label: Option<String>,
    #[serde(default)]
    pub(super) dry_run: bool,
}

#[derive(Debug, Deserialize)]
pub(super) struct AnnotateWindowParams {
    pub(super) window_id: u64,
    #[serde(default)]
    pub(super) badge: Option<String>,
    #[serde(default)]
    pub(super) status: Option<String>,
    #[serde(default)]
    pub(super) owner: Option<String>,
    #[serde(default)]
    pub(super) tags: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub(super) clear: bool,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct ToggleOverviewParams {
    #[serde(default)]
    pub(super) enabled: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct TogglePipParams {
    #[serde(default)]
    pub(super) window_id: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub(super) struct CreateAgentWorkspaceParams {
    pub(super) name: String,
    #[serde(default = "default_agent_owner")]
    pub(super) owner: String,
    #[serde(default = "default_agent_width")]
    pub(super) width: f32,
    #[serde(default = "default_agent_height")]
    pub(super) height: f32,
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
pub(super) struct DestroyAgentWorkspaceParams {
    pub(super) name: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct MoveWindowToWorkspaceParams {
    pub(super) window_id: u64,
    pub(super) workspace: String,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct PeekWorkspaceParams {
    #[serde(default)]
    pub(super) workspace: Option<String>,
    #[serde(default)]
    pub(super) style: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct PreviewLayoutParams {
    #[serde(default)]
    pub(super) commands: Option<CommandInput>,
    #[serde(default)]
    pub(super) recipe: Option<String>,
    #[serde(default)]
    pub(super) target_window: Option<u64>,
    #[serde(default)]
    pub(super) arrange: Option<ArrangeWorkspaceSpec>,
    #[serde(default)]
    pub(super) workspace: Option<String>,
    #[serde(default)]
    pub(super) layout: Option<String>,
    #[serde(default)]
    pub(super) engine: Option<String>,
    #[serde(default)]
    pub(super) windows: Vec<u64>,
    #[serde(default)]
    pub(super) focus_window: Option<u64>,
    #[serde(default)]
    pub(super) inner_gap: Option<f32>,
    #[serde(default)]
    pub(super) outer_gap: Option<f32>,
    #[serde(default)]
    pub(super) label: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct MintTokenParams {
    pub(super) agent_id: String,
    #[serde(default)]
    pub(super) preset: Option<String>,
    #[serde(default)]
    pub(super) capabilities: Option<AgentCapabilities>,
    #[serde(default)]
    pub(super) allowed_workspaces: Option<Vec<String>>,
    #[serde(default)]
    pub(super) ttl_ms: Option<u64>,
    #[serde(default)]
    pub(super) inject_input: Option<bool>,
    #[serde(default)]
    pub(super) require_approval_for: Option<Vec<Capability>>,
}

#[derive(Debug, Deserialize)]
pub(super) struct AuthenticateParams {
    pub(super) token: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct RevokeTokenParams {
    pub(super) token_id: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct SaveProfileParams {
    pub(super) name: String,
    #[serde(default)]
    pub(super) description: Option<String>,
    #[serde(default)]
    pub(super) workspace: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct ApplyProfileParams {
    pub(super) name: String,
    #[serde(default)]
    pub(super) workspace: Option<String>,
    #[serde(default)]
    pub(super) dry_run: bool,
    #[serde(default)]
    pub(super) preview: bool,
}

#[derive(Debug, Deserialize)]
pub(super) struct DeleteProfileParams {
    pub(super) name: String,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct ToggleAgentHudParams {
    #[serde(default)]
    pub(super) enabled: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct ToggleCommandPaletteParams {
    #[serde(default)]
    pub(super) enabled: Option<bool>,
    #[serde(default)]
    pub(super) initial_query: Option<String>,
}
