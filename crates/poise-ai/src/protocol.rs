//! Typed newline-delimited JSON-RPC 2.0 control protocol for `POISE_AI_SOCK`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use poise_math::Size;
use poise_wm::{
    AgentAnnotation, HistoryEntrySummary, LayoutDiff, PaneConstraint, PaneRole, SolvedLayout,
    WindowId, WmCommand, WmState, parse_sway_commands, solve_spatial_constraints,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;

use crate::audit::{AuditJournal, AuditLogResult, AuditOutcome, AuditQueryParams};
use crate::capabilities::{AgentCapabilities, Capability};
use crate::events::{
    AI_EVENT_NOTIFICATION_METHOD, AiEvent, EventFilter, EventTopic, JsonRpcNotification,
    SubscribeParams, SubscribeResult, WaitForEventParams, WaitForWindowParams, WaitResult,
};
use crate::recipe::{
    ArrangeWorkspaceSpec, RecipeError, RecipeParams, WorkspaceRecipe, compile_arrange_workspace,
    compile_recipe,
};
use crate::session::{
    AgentSessionRegistry, AuthenticateResult, ListSessionsResult, MintedTokenResult,
    RevokeTokenResult, SessionIdentity,
};
use crate::snapshot::{
    HistorySummary, SemanticDesktopSnapshot, SemanticWindow, build_history_summary,
};
use crate::virtual_input::{
    ClickWindowParams, KeyAction, KeyStroke, PointerAction, ScrollWindowParams, SendKeyParams,
    TypeTextParams, VirtualInputCommand, VirtualInputResult, VirtualModifiers,
    VirtualPointerButton, encode_text_to_keystrokes, parse_key_name,
};

pub const JSONRPC_VERSION: &str = "2.0";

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

/// Captured per-window PNG payload returned by `poise.capture_window`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowCaptureResult {
    pub window_id: u64,
    pub width: u32,
    pub height: u32,
    pub original_width: u32,
    pub original_height: u32,
    pub mime_type: String,
    pub png_base64: String,
    pub from_frozen_snapshot: bool,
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

    fn snapshot(&mut self) -> SemanticDesktopSnapshot;

    fn capture_window(
        &mut self,
        window_id: WindowId,
        max_width: Option<u32>,
    ) -> Result<WindowCaptureResult, AiBackendError>;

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
    capabilities: Option<AgentCapabilities>,
    #[serde(default)]
    allowed_workspaces: Option<Vec<String>>,
    #[serde(default)]
    ttl_ms: Option<u64>,
    #[serde(default)]
    inject_input: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct AuthenticateParams {
    token: String,
}

#[derive(Debug, Deserialize)]
struct RevokeTokenParams {
    token_id: String,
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
    for cmd in commands {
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
            WmCommand::FocusWindow(win) | WmCommand::AnnotateWindow { window: win, .. } => {
                require_window_in_scope(id, caps, wm, *win)?;
            }
            WmCommand::RenameWorkspace { old, new } => {
                if let Some(old_name) = old {
                    require_workspace_scope(id, caps, old_name)?;
                } else if let Some(active) = wm
                    .active_workspace_id()
                    .and_then(|wid| wm.workspaces.get(&wid))
                {
                    require_workspace_scope(id, caps, &active.name)?;
                }
                require_workspace_scope(id, caps, new)?;
            }
            WmCommand::WithCriteria { inner, .. } => {
                check_commands_workspace_scope(id, caps, wm, std::slice::from_ref(inner.as_ref()))?;
            }
            WmCommand::Nop(_) | WmCommand::Exec(_) => {}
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

    // Double-check simulated diff to guarantee zero cross-workspace leakage.
    let diff = wm.dry_run_transaction(commands);
    for wc in &diff.window_changes {
        if let Some(before_ws) = wc
            .before_workspace
            .and_then(|wid| wm.workspaces.get(&wid))
            .map(|w| w.name.as_str())
        {
            require_workspace_scope(id, caps, before_ws)?;
        }
        if let Some(after_ws) = wc
            .after_workspace
            .and_then(|wid| wm.workspaces.get(&wid))
            .map(|w| w.name.as_str())
        {
            require_workspace_scope(id, caps, after_ws)?;
        }
    }
    for wsc in &diff.workspace_changes {
        if let Some(after_ws) = &wsc.after {
            require_workspace_scope(id, caps, after_ws)?;
        }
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
            windows
                .first()
                .and_then(|&w| window_workspace_name(wm, WindowId(w)))
        });

    let dry_run = params
        .get("dry_run")
        .and_then(Value::as_bool)
        .unwrap_or(false);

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
    let (workspace, windows, is_dry_run) =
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
        return SessionRpcOutcome::Reply(JsonRpcResponse::err(id, ERR_PERMISSION_DENIED, msg));
    }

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
        _ => match dispatch_rpc_inner(&id, req, session, backend) {
            Ok(val) => SessionRpcOutcome::Reply(JsonRpcResponse::ok(id, val)),
            Err(err_resp) => SessionRpcOutcome::Reply(*err_resp),
        },
    };

    // Record structured audit journal entry for every dispatched RPC.
    let (audit_outcome, detail) = match &outcome {
        SessionRpcOutcome::Reply(resp) => match &resp.error {
            Some(err) if err.code == ERR_PERMISSION_DENIED => {
                (AuditOutcome::Denied, Some(err.message.clone()))
            }
            Some(err) => (AuditOutcome::Failed, Some(err.message.clone())),
            None if is_dry_run => (AuditOutcome::DryRun, None),
            None => (AuditOutcome::Allowed, None),
        },
        SessionRpcOutcome::Subscribed { .. }
        | SessionRpcOutcome::Unsubscribed { .. }
        | SessionRpcOutcome::ArmWait { .. } => (AuditOutcome::Allowed, None),
        SessionRpcOutcome::NoReply => return outcome,
    };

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
        SessionRpcOutcome::NoReply | SessionRpcOutcome::ArmWait { .. } => None,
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
        SessionRpcOutcome::NoReply | SessionRpcOutcome::ArmWait { .. } => None,
    }
}

fn dispatch_rpc_inner<B: AiControlBackend>(
    id: &Value,
    req: &JsonRpcRequest,
    session: &mut SessionIdentity,
    backend: &mut B,
) -> Result<Value, Box<JsonRpcResponse>> {
    let caps = &mut session.capabilities;
    match req.method.as_str() {
        "poise.hello" | "ai.hello" => {
            let params: HelloParams = parse_params(id, &req.params)?;
            if let Some(requested) = params.capabilities {
                *caps = caps.attenuate(requested);
            }
            let updated_caps = caps.clone();
            backend.session_registry_mut().update_session(session);
            Ok(json!(HelloResult {
                protocol_version: "0.3.0".to_string(),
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
            let mut base_caps = params
                .capabilities
                .unwrap_or_else(AgentCapabilities::scoped_default);
            if let Some(inject_input) = params.inject_input {
                base_caps.inject_input = inject_input;
            }
            let minted = backend
                .session_registry_mut()
                .mint_token(
                    params.agent_id,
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
            let (agent_id, token_id, tok_caps, expires_at_ms) = {
                let tok = backend
                    .session_registry()
                    .authenticate(&params.token, now_ms)
                    .map_err(|msg| {
                        Box::new(JsonRpcResponse::err(id.clone(), ERR_PERMISSION_DENIED, msg))
                    })?;
                (
                    tok.agent_id.clone(),
                    tok.token_id.clone(),
                    tok.capabilities.clone(),
                    tok.expires_at_ms,
                )
            };
            session.agent_id = agent_id.clone();
            session.token_id = Some(token_id.clone());
            session.is_admin = false;
            session.capabilities = tok_caps.clone();
            backend.session_registry_mut().update_session(session);
            Ok(json!(AuthenticateResult {
                authenticated: true,
                agent_id,
                token_id,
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
        "poise.capture_window" => {
            require_cap(id, caps, Capability::CaptureWindow)?;
            let params: CaptureWindowParams = parse_params(id, &req.params)?;
            require_window_in_scope(id, caps, backend.wm(), WindowId(params.window_id))?;
            let cap = backend
                .capture_window(WindowId(params.window_id), params.max_width)
                .map_err(|e| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        e.rpc_code(),
                        e.to_string(),
                    ))
                })?;
            Ok(json!(cap))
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
                let diff = backend.wm().dry_run_transaction(&cmds);
                Ok(json!(TransactionResult {
                    label,
                    dry_run: true,
                    applied_commands: cmds.len(),
                    checkpoint_id: None,
                    diff,
                }))
            } else {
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
                }))
            } else {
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
                    if c.workspace != ws_id || backend.wm().scratchpad.contains(&nid) {
                        return None;
                    }
                    if c.as_leaf().is_some_and(|m| m.floating) {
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
        other => Err(Box::new(JsonRpcResponse::err(
            id.clone(),
            ERR_METHOD_NOT_FOUND,
            format!("method not found: `{other}`"),
        ))),
    }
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
}

#[cfg(test)]
mod tests {
    use poise_math::Rect;

    use super::*;
    use crate::snapshot::{RuntimeDesktopInfo, build_semantic_snapshot};

    struct MockBackend {
        wm: WmState,
        clock_ms: u64,
        sessions: AgentSessionRegistry,
        audit: AuditJournal,
        overview: bool,
        pip: Option<WindowId>,
        peek_workspace: Option<String>,
        peek_style: Option<String>,
        preview: Option<(String, Vec<WmCommand>, LayoutDiff)>,
        injected_inputs: Vec<(WindowId, VirtualInputCommand)>,
    }

    impl MockBackend {
        fn new() -> Self {
            let mut wm = WmState::new();
            wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
            let _ = wm.open_window("editor", "nvim");
            let _ = wm.open_window("terminal", "foot");
            Self {
                wm,
                clock_ms: 1_000,
                sessions: AgentSessionRegistry::new(),
                audit: AuditJournal::default(),
                overview: false,
                pip: None,
                peek_workspace: None,
                peek_style: None,
                preview: None,
                injected_inputs: Vec::new(),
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

        fn snapshot(&mut self) -> SemanticDesktopSnapshot {
            let info = RuntimeDesktopInfo {
                composition_mode: if self.overview {
                    "overview".to_string()
                } else {
                    "normal".to_string()
                },
                pip_window: self.pip,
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
}
