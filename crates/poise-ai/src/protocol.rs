//! Typed newline-delimited JSON-RPC 2.0 control protocol for `POISE_AI_SOCK`.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use poise_wm::{
    AgentAnnotation, HistoryEntrySummary, LayoutDiff, WindowId, WmCommand, WmState,
    parse_sway_commands,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;

use crate::capabilities::{AgentCapabilities, Capability};
use crate::recipe::{
    ArrangeWorkspaceSpec, RecipeError, RecipeParams, WorkspaceRecipe, compile_arrange_workspace,
    compile_recipe,
};
use crate::snapshot::{
    HistorySummary, SemanticDesktopSnapshot, SemanticWindow, build_history_summary,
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

fn require_cap(
    id: &Value,
    caps: &AgentCapabilities,
    cap: Capability,
) -> Result<(), Box<JsonRpcResponse>> {
    caps.require(cap)
        .map_err(|msg| Box::new(JsonRpcResponse::err(id.clone(), ERR_PERMISSION_DENIED, msg)))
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

/// Dispatch one JSON-RPC 2.0 request line against `backend` with per-session `caps` enforcement.
///
/// Returns `None` for JSON-RPC notifications (requests with `id: None`).
#[must_use]
pub fn dispatch_rpc_line<B: AiControlBackend>(
    line: &str,
    caps: &mut AgentCapabilities,
    backend: &mut B,
) -> Option<JsonRpcResponse> {
    let req: JsonRpcRequest = match serde_json::from_str(line) {
        Ok(r) => r,
        Err(err) => {
            return Some(JsonRpcResponse::err(
                Value::Null,
                ERR_PARSE,
                format!("JSON parse error: {err}"),
            ));
        }
    };
    dispatch_rpc(&req, caps, backend)
}

/// Dispatch one parsed [`JsonRpcRequest`] against `backend` enforcing `caps`.
#[must_use]
pub fn dispatch_rpc<B: AiControlBackend>(
    req: &JsonRpcRequest,
    caps: &mut AgentCapabilities,
    backend: &mut B,
) -> Option<JsonRpcResponse> {
    let id = req.id.clone()?;
    if req.jsonrpc != JSONRPC_VERSION {
        return Some(JsonRpcResponse::err(
            id,
            ERR_INVALID_REQUEST,
            "jsonrpc must be \"2.0\"",
        ));
    }

    let resp = match dispatch_rpc_inner(&id, req, caps, backend) {
        Ok(val) => JsonRpcResponse::ok(id, val),
        Err(err_resp) => *err_resp,
    };
    Some(resp)
}

fn dispatch_rpc_inner<B: AiControlBackend>(
    id: &Value,
    req: &JsonRpcRequest,
    caps: &mut AgentCapabilities,
    backend: &mut B,
) -> Result<Value, Box<JsonRpcResponse>> {
    match req.method.as_str() {
        "poise.hello" => {
            let params: HelloParams = parse_params(id, &req.params)?;
            if let Some(requested) = params.capabilities {
                *caps = caps.attenuate(requested);
            }
            Ok(json!(HelloResult {
                protocol_version: "0.3.0".to_string(),
                capabilities: *caps,
            }))
        }
        "poise.get_desktop" => {
            require_cap(id, caps, Capability::ReadTree)?;
            let snap = backend.snapshot();
            Ok(json!(snap))
        }
        "poise.list_windows" => {
            require_cap(id, caps, Capability::ReadTree)?;
            let params: ListWindowsParams = parse_params(id, &req.params)?;
            let snap = backend.snapshot();
            let filtered: Vec<SemanticWindow> = snap
                .windows
                .into_iter()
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
        "poise.focus_window" => {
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
        "poise.run_commands" => {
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
        "poise.arrange_workspace" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let spec: ArrangeWorkspaceSpec = parse_params(id, &req.params)?;
            let plan = compile_arrange_workspace(backend.wm(), &spec).map_err(|e| {
                let code = match e {
                    RecipeError::WindowNotFound(_) => ERR_NOT_FOUND,
                    _ => ERR_INVALID_PARAMS,
                };
                Box::new(JsonRpcResponse::err(id.clone(), code, e.to_string()))
            })?;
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
        "poise.apply_recipe" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let params: RecipeParams = parse_params(id, &req.params)?;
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
        "poise.undo" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            Ok(json!(backend.undo()))
        }
        "poise.redo" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            Ok(json!(backend.redo()))
        }
        "poise.annotate_window" => {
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
            let params: ToggleOverviewParams = parse_params(id, &req.params)?;
            Ok(json!(backend.toggle_overview(params.enabled)))
        }
        "poise.toggle_pip" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let params: TogglePipParams = parse_params(id, &req.params)?;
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

/// Synchronous newline-delimited JSON-RPC 2.0 client for `POISE_AI_SOCK`.
pub struct AiClient {
    reader: BufReader<UnixStream>,
    next_id: u64,
}

impl AiClient {
    pub fn connect(path: impl AsRef<Path>) -> Result<Self, AiClientError> {
        let stream = UnixStream::connect(path)?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        stream.set_write_timeout(Some(Duration::from_secs(10)))?;
        Ok(Self {
            reader: BufReader::new(stream),
            next_id: 1,
        })
    }

    pub fn connect_env() -> Result<Self, AiClientError> {
        let sock = std::env::var("POISE_AI_SOCK").map_err(|_| AiClientError::MissingSocketEnv)?;
        Self::connect(sock)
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
        let n = self.reader.read_line(&mut line)?;
        if n == 0 {
            return Err(AiClientError::EmptyResponse);
        }
        let resp: JsonRpcResponse = serde_json::from_str(&line)?;
        if let Some(err) = resp.error {
            return Err(AiClientError::Rpc {
                code: err.code,
                message: err.message,
            });
        }
        Ok(resp.result.unwrap_or(Value::Null))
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
}

#[cfg(test)]
mod tests {
    use poise_math::Rect;

    use super::*;
    use crate::snapshot::{RuntimeDesktopInfo, build_semantic_snapshot};

    struct MockBackend {
        wm: WmState,
        overview: bool,
        pip: Option<WindowId>,
    }

    impl MockBackend {
        fn new() -> Self {
            let mut wm = WmState::new();
            wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
            let _ = wm.open_window("editor", "nvim");
            let _ = wm.open_window("terminal", "foot");
            Self {
                wm,
                overview: false,
                pip: None,
            }
        }
    }

    impl AiControlBackend for MockBackend {
        fn wm(&self) -> &WmState {
            &self.wm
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
}
