//! Wire DTOs, JSON-RPC 2.0 envelopes, error codes, and parameter schemas for `POISE_AI_SOCK`.

use std::collections::{BTreeMap, BTreeSet};

use poise_wm::{AgentAnnotation, HistoryEntrySummary, LayoutDiff, WindowId};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::capabilities::{AgentCapabilities, Capability};
use crate::events::{EventFilter, EventTopic};
use crate::focus_guard::FocusGuardStatus;
use crate::session::{AgentRolePreset, RolePresetSummary};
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
    pub role_presets: Vec<RolePresetSummary>,
    pub mcp_tool_count: usize,
    pub mcp_resource_count: usize,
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
    /// Fetch the picture of an earlier call that waited for the owner's yes.
    #[serde(default)]
    pub(super) approval_id: Option<String>,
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
