//! Blocking Unix-socket JSON-RPC 2.0 client for `POISE_AI_SOCK`.

use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use thiserror::Error;

use super::dto::{
    AnnotateResult, DescribeCapabilitiesResult, HelloResult, HistoryStepResult, JSONRPC_VERSION,
    JsonRpcRequest, JsonRpcResponse, TransactionResult, VisualChangeWaitResult,
    WindowCaptureDiffResult, WindowCaptureResult,
};
use crate::approval::{ApprovalListResult, ApprovalResolveResult, SetFocusGuardParams};
use crate::audit::{AuditLogResult, AuditQueryParams};
use crate::capabilities::AgentCapabilities;
use crate::events::{
    AI_EVENT_NOTIFICATION_METHOD, AiEvent, JsonRpcNotification, SubscribeResult,
    WaitForEventParams, WaitForWindowParams, WaitResult,
};
use crate::focus_guard::FocusGuardStatus;
use crate::session::{
    AgentRolePreset, AuthenticateResult, ListSessionsResult, MintedTokenResult, RevokeTokenResult,
};
use crate::snapshot::{HistorySummary, SemanticDesktopSnapshot, SemanticWindow};
use crate::virtual_input::{KeyAction, PointerAction, VirtualInputResult, VirtualPointerButton};

#[derive(Debug, Error)]
pub enum AiClientError {
    #[error(
        "POISE_AI_SOCK is not set: the socket for AI agents is off unless the config has `poise_ai_socket on`, and only programs started after that know it"
    )]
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
    /// Connect with the 10 s read and write timeout real clients use.
    pub fn connect(path: impl AsRef<Path>) -> Result<Self, AiClientError> {
        Self::connect_with_timeout(path, Duration::from_secs(10))
    }

    /// Connect with another read and write timeout (the test harness waits longer).
    pub fn connect_with_timeout(
        path: impl AsRef<Path>,
        timeout: Duration,
    ) -> Result<Self, AiClientError> {
        let stream = UnixStream::connect(path)?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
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
        self.send_request(method, params)?;
        self.read_reply()
    }

    /// Send a request without waiting for its reply; [`Self::read_reply`] reads it. Lets a caller
    /// know a request (a wait, say) is on its way before it does the next thing.
    pub fn send_request(&mut self, method: &str, params: Value) -> Result<(), AiClientError> {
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
        Ok(())
    }

    /// Read the reply to the request [`Self::send_request`] sent, keeping notifications for
    /// [`Self::next_event`].
    pub fn read_reply(&mut self) -> Result<Value, AiClientError> {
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
}
