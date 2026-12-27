//! Pure-Rust MCP (Model Context Protocol) JSON-RPC 2.0 stdio server (`poise_ai::mcp`).
//!
//! Supports `initialize`, `notifications/initialized`, `ping`, `tools/list`, `tools/call`,
//! `resources/list`, `resources/read`, `resources/subscribe`, and `resources/unsubscribe`,
//! forwarding tool/resource operations to a live Poise compositor over `POISE_AI_SOCK`
//! (or an in-process mock in unit tests).

use std::collections::BTreeSet;
use std::io::{BufRead, Write};
use std::path::Path;

use serde_json::{Value, json};

use crate::events::{AiEvent, EventTopic, JsonRpcNotification};
use crate::protocol::{
    AiClient, AiClientError, ERR_INTERNAL, ERR_INVALID_PARAMS, ERR_INVALID_REQUEST,
    ERR_METHOD_NOT_FOUND, ERR_PARSE, JSONRPC_VERSION, JsonRpcRequest, JsonRpcResponse,
    WindowCaptureDiffResult, WindowCaptureResult,
};

pub const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

pub const RESOURCE_DESKTOP_SNAPSHOT: &str = "poise://desktop/snapshot";
pub const RESOURCE_DESKTOP_HISTORY: &str = "poise://desktop/history";
pub const RESOURCE_DESKTOP_AUDIT: &str = "poise://desktop/audit";
pub const RESOURCE_DESKTOP_APPROVALS: &str = "poise://desktop/approvals";

/// Transport bridge used by [`McpServer`] to call `POISE_AI_SOCK` methods.
pub trait McpBridge {
    fn call_poise(&mut self, method: &str, params: Value) -> Result<Value, String>;

    /// Notify the bridge when an MCP client subscribes to a resource URI.
    fn on_resource_subscribed(&mut self, _uri: &str) -> Result<(), String> {
        Ok(())
    }

    /// Notify the bridge when an MCP client unsubscribes from a resource URI.
    fn on_resource_unsubscribed(&mut self, _uri: &str) -> Result<(), String> {
        Ok(())
    }

    /// Drain any buffered compositor events received on the underlying `POISE_AI_SOCK` stream.
    fn poll_events(&mut self) -> Vec<AiEvent> {
        Vec::new()
    }
}

/// Live Unix-socket bridge backed by [`AiClient`].
pub struct SocketMcpBridge {
    client: AiClient,
    subscribed_stream: bool,
}

impl SocketMcpBridge {
    pub fn connect(path: impl AsRef<Path>) -> Result<Self, AiClientError> {
        Ok(Self {
            client: AiClient::connect(path)?,
            subscribed_stream: false,
        })
    }

    /// Connect to `path` and authenticate with `token` if provided and non-empty.
    pub fn connect_with_token(
        path: impl AsRef<Path>,
        token: Option<&str>,
    ) -> Result<Self, AiClientError> {
        Ok(Self {
            client: AiClient::connect_with_token(path, token)?,
            subscribed_stream: false,
        })
    }

    /// Connect via `POISE_AI_SOCK` and automatically authenticate if `POISE_AI_TOKEN` is set.
    pub fn connect_env() -> Result<Self, AiClientError> {
        Ok(Self {
            client: AiClient::connect_env_with_token()?,
            subscribed_stream: false,
        })
    }

    #[must_use]
    pub fn from_client(client: AiClient) -> Self {
        Self {
            client,
            subscribed_stream: false,
        }
    }
}

impl McpBridge for SocketMcpBridge {
    fn call_poise(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.client
            .call_raw(method, params)
            .map_err(|e| e.to_string())
    }

    fn on_resource_subscribed(&mut self, _uri: &str) -> Result<(), String> {
        if !self.subscribed_stream {
            self.client
                .subscribe(&[
                    "window",
                    "workspace",
                    "focus",
                    "layout",
                    "annotation",
                    "layer",
                    "mode",
                    "input",
                    "approval",
                ])
                .map_err(|e| e.to_string())?;
            self.subscribed_stream = true;
        }
        Ok(())
    }

    fn poll_events(&mut self) -> Vec<AiEvent> {
        self.client.drain_buffered_events()
    }
}

/// Pure-Rust MCP JSON-RPC 2.0 server handler.
pub struct McpServer<B: McpBridge> {
    bridge: B,
    initialized: bool,
    subscribed_resources: BTreeSet<String>,
}

impl<B: McpBridge> McpServer<B> {
    #[must_use]
    pub fn new(bridge: B) -> Self {
        Self {
            bridge,
            initialized: false,
            subscribed_resources: BTreeSet::new(),
        }
    }

    #[must_use]
    pub fn is_initialized(&self) -> bool {
        self.initialized
    }

    #[must_use]
    pub fn subscribed_resources(&self) -> &BTreeSet<String> {
        &self.subscribed_resources
    }

    /// Translate an [`AiEvent`] into MCP `notifications/resources/updated` notifications for any
    /// currently subscribed resource URIs affected by that event.
    #[must_use]
    pub fn notifications_for_event(&self, event: &AiEvent) -> Vec<JsonRpcNotification> {
        let mut out = Vec::new();
        if self
            .subscribed_resources
            .contains(RESOURCE_DESKTOP_SNAPSHOT)
        {
            out.push(JsonRpcNotification {
                jsonrpc: JSONRPC_VERSION.to_string(),
                method: "notifications/resources/updated".to_string(),
                params: json!({
                    "uri": RESOURCE_DESKTOP_SNAPSHOT,
                    "event": event,
                }),
            });
        }
        let affects_history = event.topic == EventTopic::Layout
            && matches!(
                event.kind.as_str(),
                "history.committed" | "history.undone" | "history.redone"
            );
        if affects_history && self.subscribed_resources.contains(RESOURCE_DESKTOP_HISTORY) {
            out.push(JsonRpcNotification {
                jsonrpc: JSONRPC_VERSION.to_string(),
                method: "notifications/resources/updated".to_string(),
                params: json!({
                    "uri": RESOURCE_DESKTOP_HISTORY,
                    "event": event,
                }),
            });
        }
        if event.topic == EventTopic::Approval
            && self
                .subscribed_resources
                .contains(RESOURCE_DESKTOP_APPROVALS)
        {
            out.push(JsonRpcNotification {
                jsonrpc: JSONRPC_VERSION.to_string(),
                method: "notifications/resources/updated".to_string(),
                params: json!({
                    "uri": RESOURCE_DESKTOP_APPROVALS,
                    "event": event,
                }),
            });
        }
        out
    }

    /// Drain pending compositor events from the bridge and convert them into MCP resource
    /// update notifications.
    pub fn drain_resource_notifications(&mut self) -> Vec<JsonRpcNotification> {
        let events = self.bridge.poll_events();
        let mut notifications = Vec::new();
        for ev in &events {
            notifications.extend(self.notifications_for_event(ev));
        }
        notifications
    }

    /// Handle a single newline-delimited JSON-RPC 2.0 MCP message.
    ///
    /// Returns `None` for notifications (such as `notifications/initialized`).
    #[must_use]
    pub fn handle_line(&mut self, line: &str) -> Option<JsonRpcResponse> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }
        let req: JsonRpcRequest = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(err) => {
                return Some(JsonRpcResponse::err(
                    Value::Null,
                    ERR_PARSE,
                    format!("JSON parse error: {err}"),
                ));
            }
        };
        self.handle_request(&req)
    }

    /// Handle a parsed MCP JSON-RPC 2.0 request.
    #[must_use]
    pub fn handle_request(&mut self, req: &JsonRpcRequest) -> Option<JsonRpcResponse> {
        if req.method == "notifications/initialized" {
            self.initialized = true;
            return None;
        }
        let id = req.id.clone()?;
        if req.jsonrpc != JSONRPC_VERSION {
            return Some(JsonRpcResponse::err(
                id,
                ERR_INVALID_REQUEST,
                "jsonrpc must be \"2.0\"",
            ));
        }

        let resp = match req.method.as_str() {
            "initialize" => {
                let requested_ver = req
                    .params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or(MCP_PROTOCOL_VERSION);
                JsonRpcResponse::ok(
                    id,
                    json!({
                        "protocolVersion": requested_ver,
                        "capabilities": {
                            "tools": { "listChanged": false },
                            "resources": { "subscribe": true, "listChanged": false },
                        },
                        "serverInfo": {
                            "name": "poise-mcp",
                            "version": env!("CARGO_PKG_VERSION"),
                        },
                    }),
                )
            }
            "ping" => JsonRpcResponse::ok(id, json!({})),
            "tools/list" => JsonRpcResponse::ok(id, json!({ "tools": mcp_tool_definitions() })),
            "tools/call" => self.handle_tool_call(id, &req.params),
            "resources/list" => {
                JsonRpcResponse::ok(id, json!({ "resources": mcp_resource_definitions() }))
            }
            "resources/read" => self.handle_resource_read(id, &req.params),
            "resources/subscribe" => self.handle_resource_subscribe(id, &req.params),
            "resources/unsubscribe" => self.handle_resource_unsubscribe(id, &req.params),
            other => JsonRpcResponse::err(
                id,
                ERR_METHOD_NOT_FOUND,
                format!("unsupported MCP method: `{other}`"),
            ),
        };
        Some(resp)
    }

    fn handle_tool_call(&mut self, id: Value, params: &Value) -> JsonRpcResponse {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return JsonRpcResponse::err(id, ERR_INVALID_PARAMS, "tools/call requires `name`");
        };
        let args = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));

        let rpc_method = match name {
            "poise_get_desktop" => "poise.get_desktop",
            "poise_list_windows" => "poise.list_windows",
            "poise_capture_window" => "poise.capture_window",
            "poise_focus_window" => "poise.focus_window",
            "poise_run_commands" => "poise.run_commands",
            "poise_undo" => "poise.undo",
            "poise_redo" => "poise.redo",
            "poise_annotate_window" => "poise.annotate_window",
            "poise_wait_for_window" => "ai.wait_for_window",
            "poise_mint_token" => "ai.mint_token",
            "poise_revoke_token" => "ai.revoke_token",
            "poise_list_sessions" => "ai.list_sessions",
            "poise_get_audit_log" => "ai.audit_log",
            "poise_send_key" => "ai.send_key",
            "poise_type_text" => "ai.type_text",
            "poise_click_window" => "ai.click_window",
            "poise_scroll_window" => "ai.scroll_window",
            "poise_capture_window_diff" => "ai.capture_window_diff",
            "poise_wait_for_visual_change" => "ai.wait_for_visual_change",
            "poise_list_approvals" => "ai.list_approvals",
            "poise_approve_request" => "ai.approve_request",
            "poise_reject_request" => "ai.reject_request",
            "poise_set_focus_guard" => "ai.set_focus_guard",
            "poise_describe_capabilities" => "ai.describe_capabilities",
            other => {
                return JsonRpcResponse::err(
                    id,
                    ERR_METHOD_NOT_FOUND,
                    crate::removed::removed_message(other)
                        .unwrap_or_else(|| format!("unknown MCP tool: `{other}`")),
                );
            }
        };

        match self.bridge.call_poise(rpc_method, args) {
            Ok(result) => {
                if name == "poise_capture_window"
                    && let Ok(cap) = serde_json::from_value::<WindowCaptureResult>(result.clone())
                {
                    let meta = json!({
                        "window_id": cap.window_id,
                        "width": cap.width,
                        "height": cap.height,
                        "original_width": cap.original_width,
                        "original_height": cap.original_height,
                        "mime_type": cap.mime_type,
                        "from_frozen_snapshot": cap.from_frozen_snapshot,
                        "dhash64": cap.dhash64,
                        "unchanged": cap.unchanged,
                    });
                    let mut content = Vec::new();
                    if !cap.unchanged && !cap.png_base64.is_empty() {
                        content.push(json!({
                            "type": "image",
                            "data": cap.png_base64,
                            "mimeType": cap.mime_type,
                        }));
                    }
                    content.push(json!({
                        "type": "text",
                        "text": serde_json::to_string_pretty(&meta).unwrap_or_default(),
                    }));
                    return JsonRpcResponse::ok(
                        id,
                        json!({
                            "content": content,
                            "isError": false,
                        }),
                    );
                }
                if name == "poise_capture_window_diff"
                    && let Ok(cap) =
                        serde_json::from_value::<WindowCaptureDiffResult>(result.clone())
                {
                    let meta = json!({
                        "window_id": cap.window_id,
                        "width": cap.width,
                        "height": cap.height,
                        "original_width": cap.original_width,
                        "original_height": cap.original_height,
                        "from_frozen_snapshot": cap.from_frozen_snapshot,
                        "has_previous": cap.has_previous,
                        "unchanged": cap.unchanged,
                        "dhash64": cap.dhash64,
                        "diff": cap.diff,
                    });
                    let mut content = Vec::new();
                    if let (Some(b64), Some(mime)) = (cap.png_base64, cap.mime_type)
                        && !b64.is_empty()
                    {
                        content.push(json!({
                            "type": "image",
                            "data": b64,
                            "mimeType": mime,
                        }));
                    }
                    content.push(json!({
                        "type": "text",
                        "text": serde_json::to_string_pretty(&meta).unwrap_or_default(),
                    }));
                    return JsonRpcResponse::ok(
                        id,
                        json!({
                            "content": content,
                            "isError": false,
                        }),
                    );
                }
                let text =
                    serde_json::to_string_pretty(&result).unwrap_or_else(|_| result.to_string());
                JsonRpcResponse::ok(
                    id,
                    json!({
                        "content": [
                            { "type": "text", "text": text }
                        ],
                        "isError": false,
                    }),
                )
            }
            Err(err_msg) => JsonRpcResponse::ok(
                id,
                json!({
                    "content": [
                        { "type": "text", "text": err_msg }
                    ],
                    "isError": true,
                }),
            ),
        }
    }

    fn handle_resource_read(&mut self, id: Value, params: &Value) -> JsonRpcResponse {
        let Some(uri) = params.get("uri").and_then(Value::as_str) else {
            return JsonRpcResponse::err(id, ERR_INVALID_PARAMS, "resources/read requires `uri`");
        };
        let rpc_method = match uri {
            RESOURCE_DESKTOP_SNAPSHOT => "poise.get_desktop",
            RESOURCE_DESKTOP_HISTORY => "poise.get_history",
            RESOURCE_DESKTOP_AUDIT => "ai.audit_log",
            RESOURCE_DESKTOP_APPROVALS => "ai.list_approvals",
            other => {
                return JsonRpcResponse::err(id, ERR_INVALID_PARAMS, unknown_resource(other));
            }
        };
        match self.bridge.call_poise(rpc_method, json!({})) {
            Ok(val) => {
                let text = serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string());
                JsonRpcResponse::ok(
                    id,
                    json!({
                        "contents": [
                            {
                                "uri": uri,
                                "mimeType": "application/json",
                                "text": text,
                            }
                        ]
                    }),
                )
            }
            Err(err_msg) => JsonRpcResponse::err(id, ERR_INTERNAL, err_msg),
        }
    }

    fn handle_resource_subscribe(&mut self, id: Value, params: &Value) -> JsonRpcResponse {
        let Some(uri) = params.get("uri").and_then(Value::as_str) else {
            return JsonRpcResponse::err(
                id,
                ERR_INVALID_PARAMS,
                "resources/subscribe requires `uri`",
            );
        };
        if !matches!(
            uri,
            RESOURCE_DESKTOP_SNAPSHOT
                | RESOURCE_DESKTOP_HISTORY
                | RESOURCE_DESKTOP_AUDIT
                | RESOURCE_DESKTOP_APPROVALS
        ) {
            return JsonRpcResponse::err(id, ERR_INVALID_PARAMS, unknown_resource(uri));
        }
        if let Err(err_msg) = self.bridge.on_resource_subscribed(uri) {
            return JsonRpcResponse::err(id, ERR_INTERNAL, err_msg);
        }
        self.subscribed_resources.insert(uri.to_string());
        JsonRpcResponse::ok(id, json!({}))
    }

    fn handle_resource_unsubscribe(&mut self, id: Value, params: &Value) -> JsonRpcResponse {
        let Some(uri) = params.get("uri").and_then(Value::as_str) else {
            return JsonRpcResponse::err(
                id,
                ERR_INVALID_PARAMS,
                "resources/unsubscribe requires `uri`",
            );
        };
        if !matches!(
            uri,
            RESOURCE_DESKTOP_SNAPSHOT
                | RESOURCE_DESKTOP_HISTORY
                | RESOURCE_DESKTOP_AUDIT
                | RESOURCE_DESKTOP_APPROVALS
        ) {
            return JsonRpcResponse::err(id, ERR_INVALID_PARAMS, unknown_resource(uri));
        }
        self.subscribed_resources.remove(uri);
        if let Err(err_msg) = self.bridge.on_resource_unsubscribed(uri) {
            return JsonRpcResponse::err(id, ERR_INTERNAL, err_msg);
        }
        JsonRpcResponse::ok(id, json!({}))
    }

    /// Run a newline-delimited JSON-RPC 2.0 MCP loop reading from `reader` and writing to `writer`.
    pub fn serve_stdio<R: BufRead, W: Write>(
        &mut self,
        mut reader: R,
        mut writer: W,
    ) -> std::io::Result<()> {
        let mut line = String::new();
        loop {
            line.clear();
            let n = reader.read_line(&mut line)?;
            if n == 0 {
                break;
            }
            if let Some(resp) = self.handle_line(&line)
                && let Ok(encoded) = serde_json::to_string(&resp)
            {
                writeln!(writer, "{encoded}")?;
                writer.flush()?;
            }
            for notif in self.drain_resource_notifications() {
                if let Ok(encoded) = serde_json::to_string(&notif) {
                    writeln!(writer, "{encoded}")?;
                    writer.flush()?;
                }
            }
        }
        Ok(())
    }
}

fn unknown_resource(uri: &str) -> String {
    match uri.strip_prefix("poise://desktop/") {
        Some("profiles" | "rules" | "timeline" | "telemetry" | "overlays" | "handoffs") => {
            format!("`{uri}` was removed in Poise 0.9")
        }
        _ => format!("unknown resource URI: `{uri}`"),
    }
}

/// Convenience helper for `poisectl mcp`.
pub fn run_mcp_stdio<B: McpBridge, R: BufRead, W: Write>(
    bridge: B,
    reader: R,
    writer: W,
) -> std::io::Result<()> {
    let mut server = McpServer::new(bridge);
    server.serve_stdio(reader, writer)
}

/// Complete MCP tool schema catalog exposed by `tools/list`.
#[must_use]
pub fn mcp_tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "poise_get_desktop",
            "description": "Return a complete semantic snapshot of outputs, workspaces, windows, layer surfaces, composition mode, and undo/redo history.",
            "inputSchema": {
                "type": "object",
                "properties": {},
            }
        }),
        json!({
            "name": "poise_list_windows",
            "description": "List managed windows with optional workspace or app_id filter.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": { "type": "string", "description": "Filter by workspace name" },
                    "app_id": { "type": "string", "description": "Filter by app_id exact or substring match" }
                }
            }
        }),
        json!({
            "name": "poise_capture_window",
            "description": "Capture a window's latest or frozen buffer as PNG (with perceptual dhash64) without switching workspaces or stealing focus. Pass if_changed_since_hash to omit PNG encoding when unchanged.",
            "inputSchema": {
                "type": "object",
                "required": ["window_id"],
                "properties": {
                    "window_id": { "type": "integer", "description": "Poise WindowId to capture" },
                    "max_width": { "type": "integer", "description": "Optional aspect-preserving max output width in pixels" },
                    "if_changed_since_hash": { "type": "string", "description": "Optional 16-char hex dhash64; when matching the live frame, returns unchanged: true and omits PNG data" },
                    "approval_id": { "type": "string", "description": "When an earlier call answered that it waits for the owner's approval: its approval_id, to fetch that picture, once" }
                }
            }
        }),
        json!({
            "name": "poise_focus_window",
            "description": "Focus a specific window by WindowId (switching to its workspace if needed) with automatic undo checkpoint.",
            "inputSchema": {
                "type": "object",
                "required": ["window_id"],
                "properties": {
                    "window_id": { "type": "integer", "description": "Poise WindowId to focus" }
                }
            }
        }),
        json!({
            "name": "poise_run_commands",
            "description": "Execute Sway/Poise WM commands atomically as a single transaction, or preview their LayoutDiff with dry_run: true. Aim at a window with its node_id from the snapshot, for example `[con_id=<node_id>] move container to workspace 3`. poise_undo takes back what they do to the layout, not the settings they change.",
            "inputSchema": {
                "type": "object",
                "required": ["commands"],
                "properties": {
                    "commands": {
                        "oneOf": [
                            { "type": "string" },
                            { "type": "array", "items": { "type": "string" } }
                        ],
                        "description": "Semicolon-separated Sway/Poise command string or list of commands"
                    },
                    "label": { "type": "string", "description": "Optional human-readable label for the undo checkpoint" },
                    "dry_run": { "type": "boolean", "description": "When true, compute LayoutDiff without mutating live WM state" }
                }
            }
        }),
        json!({
            "name": "poise_undo",
            "description": "Atomically revert the most recent transactional layout/window change. Settings (gaps, modes, layer effects) and the outputs stay as they are now.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "poise_redo",
            "description": "Atomically re-apply the most recently undone transactional layout/window change.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "poise_annotate_window",
            "description": "Attach or clear structured AI metadata (badge, status, owner, tags) on a managed window.",
            "inputSchema": {
                "type": "object",
                "required": ["window_id"],
                "properties": {
                    "window_id": { "type": "integer" },
                    "badge": { "type": "string" },
                    "status": { "type": "string" },
                    "owner": { "type": "string" },
                    "tags": { "type": "object", "additionalProperties": { "type": "string" } },
                    "clear": { "type": "boolean" }
                }
            }
        }),
        json!({
            "name": "poise_wait_for_window",
            "description": "Block server-side until a window matching the filter opens, updates, or matches existing state (zero polling).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "app_id": { "type": "string", "description": "Match exact or substring app_id" },
                    "title_contains": { "type": "string", "description": "Match substring of window title" },
                    "workspace": { "type": "string", "description": "Match exact workspace name" },
                    "annotation_status": { "type": "string", "description": "Match window annotation status" },
                    "event_kind": { "type": "string", "description": "Optional specific event kind filter" },
                    "timeout_ms": { "type": "integer", "description": "Bounded wait timeout in milliseconds (default 5000)" },
                    "include_existing": { "type": "boolean", "description": "When true, immediately match already-open windows" }
                }
            }
        }),
        json!({
            "name": "poise_mint_token",
            "description": "Mint a scoped multi-agent capability token optionally locked to specific workspaces and bounded TTL (admin only).",
            "inputSchema": {
                "type": "object",
                "required": ["agent_id"],
                "properties": {
                    "agent_id": { "type": "string", "description": "Logical agent identifier (e.g. 'agent-alpha')" },
                    "preset": {
                        "type": "string",
                        "enum": ["observer", "layout_copilot", "sandboxed_runner", "supervised_operator", "admin"],
                        "description": "Optional audited least-privilege role preset (e.g. 'observer', 'layout_copilot', 'sandboxed_runner', 'supervised_operator', 'admin')"
                    },
                    "capabilities": {
                        "type": "object",
                        "description": "Optional AgentCapabilities mask (defaults to scoped capabilities with inject_input=false)"
                    },
                    "inject_input": {
                        "type": "boolean",
                        "description": "Explicit opt-in granting virtual input injection (default false)"
                    },
                    "require_approval_for": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Capabilities that pause in the human-in-the-loop approval queue"
                    },
                    "allowed_workspaces": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional workspace allowlist enforced across mutations, captures, and reads"
                    },
                    "ttl_ms": { "type": "integer", "description": "Optional token lifetime in milliseconds" }
                }
            }
        }),
        json!({
            "name": "poise_revoke_token",
            "description": "Immediately live-revoke a minted agent capability token by token_id so subsequent RPCs from that session are denied (admin only).",
            "inputSchema": {
                "type": "object",
                "required": ["token_id"],
                "properties": {
                    "token_id": { "type": "string", "description": "Token ID returned by poise_mint_token (e.g. 'tok-1')" }
                }
            }
        }),
        json!({
            "name": "poise_list_sessions",
            "description": "List active POISE_AI_SOCK sessions and minted capability token summaries (never exposes raw bearer secrets).",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "poise_get_audit_log",
            "description": "Query the bounded structured AI control-plane audit journal with optional agent_id, outcome, since_seq, and limit filters.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "agent_id": { "type": "string", "description": "Filter by agent_id" },
                    "outcome": { "type": "string", "enum": ["allowed", "denied", "dry_run", "failed"] },
                    "since_seq": { "type": "integer", "description": "Return only entries with seq > since_seq" },
                    "limit": { "type": "integer", "description": "Maximum number of most recent matching entries to return" }
                }
            }
        }),
        json!({
            "name": "poise_send_key",
            "description": "Inject a targeted synthetic Wayland keyboard event directly into a window without stealing human focus or switching workspaces (requires inject_input capability and workspace scope).",
            "inputSchema": {
                "type": "object",
                "required": ["window_id", "key"],
                "properties": {
                    "window_id": { "type": "integer", "description": "Target Poise WindowId" },
                    "key": { "type": "string", "description": "Key name (e.g. 'a', 'Return', 'Escape', 'Tab', 'F5', 'Up', 'space')" },
                    "modifiers": {
                        "type": "array",
                        "items": { "type": "string", "enum": ["ctrl", "shift", "alt", "super"] },
                        "description": "Optional modifier keys active during the key event"
                    },
                    "action": {
                        "type": "string",
                        "enum": ["tap", "press", "release"],
                        "description": "Key action (default 'tap')"
                    }
                }
            }
        }),
        json!({
            "name": "poise_type_text",
            "description": "Type deterministic printable ASCII text directly into a target window without stealing human focus (requires inject_input capability and workspace scope).",
            "inputSchema": {
                "type": "object",
                "required": ["window_id", "text"],
                "properties": {
                    "window_id": { "type": "integer", "description": "Target Poise WindowId" },
                    "text": { "type": "string", "description": "Printable ASCII text (including spaces, tabs, and newlines) to type" }
                }
            }
        }),
        json!({
            "name": "poise_click_window",
            "description": "Deliver a targeted synthetic Wayland pointer move/press/release/click/double_click at window-local coordinates without moving the human cursor or stealing focus (requires inject_input capability and workspace scope).",
            "inputSchema": {
                "type": "object",
                "required": ["window_id", "x", "y"],
                "properties": {
                    "window_id": { "type": "integer", "description": "Target Poise WindowId" },
                    "x": { "type": "number", "description": "Window-local X coordinate" },
                    "y": { "type": "number", "description": "Window-local Y coordinate" },
                    "button": {
                        "type": "string",
                        "enum": ["left", "right", "middle"],
                        "description": "Pointer button (default 'left')"
                    },
                    "action": {
                        "type": "string",
                        "enum": ["click", "double_click", "press", "release", "move"],
                        "description": "Pointer action (default 'click')"
                    }
                }
            }
        }),
        json!({
            "name": "poise_scroll_window",
            "description": "Deliver targeted synthetic Wayland pointer scroll axis events at window-local coordinates without moving the human cursor or stealing focus (requires inject_input capability and workspace scope).",
            "inputSchema": {
                "type": "object",
                "required": ["window_id", "x", "y", "dy"],
                "properties": {
                    "window_id": { "type": "integer", "description": "Target Poise WindowId" },
                    "x": { "type": "number", "description": "Window-local X coordinate" },
                    "y": { "type": "number", "description": "Window-local Y coordinate" },
                    "dx": { "type": "number", "description": "Optional horizontal scroll delta (default 0.0)" },
                    "dy": { "type": "number", "description": "Vertical scroll delta" }
                }
            }
        }),
        json!({
            "name": "poise_capture_window_diff",
            "description": "Compare a window's live RGBA8 framebuffer against this session's last captured frame, returning VisualDiff (prev_hash, next_hash, hamming_distance, changed_pixel_ratio, dirty_regions) plus optional PNG.",
            "inputSchema": {
                "type": "object",
                "required": ["window_id"],
                "properties": {
                    "window_id": { "type": "integer", "description": "Poise WindowId to capture and diff" },
                    "max_width": { "type": "integer", "description": "Optional aspect-preserving max PNG output width in pixels" },
                    "include_png": { "type": "boolean", "description": "Whether to attach PNG data when pixels changed (default true)" },
                    "tile_size": { "type": "integer", "description": "Optional tile size in pixels for dirty_regions detection (default 32)" }
                }
            }
        }),
        json!({
            "name": "poise_wait_for_visual_change",
            "description": "Zero-polling compositor-native wait trigger that wakes immediately when the target window commits a visually changed buffer, returning updated dhash64, changed_pixel_ratio, and dirty_regions.",
            "inputSchema": {
                "type": "object",
                "required": ["window_id"],
                "properties": {
                    "window_id": { "type": "integer", "description": "Poise WindowId to watch" },
                    "since_hash": { "type": "string", "description": "Optional 16-char hex dhash64 baseline (wakes immediately if live buffer already differs)" },
                    "min_change_ratio": { "type": "number", "description": "Optional minimum changed_pixel_ratio threshold in [0.0, 1.0]" },
                    "tile_size": { "type": "integer", "description": "Optional tile size in pixels for dirty_regions detection (default 32)" },
                    "timeout_ms": { "type": "integer", "description": "Bounded wait timeout in milliseconds (default 5000, max 300000)" }
                }
            }
        }),
        json!({
            "name": "poise_list_approvals",
            "description": "List human-in-the-loop approval requests queued on POISE_AI_SOCK, optionally filtered by status or agent_id.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "status": { "type": "string", "enum": ["pending", "approved", "rejected", "expired"] },
                    "agent_id": { "type": "string" }
                }
            }
        }),
        json!({
            "name": "poise_approve_request",
            "description": "Approve a pending human-in-the-loop request by ID, executing the exact queued action atomically with undo checkpoint and audit log.",
            "inputSchema": {
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": { "type": "string", "description": "Approval request ID (e.g. 'apr-1')" }
                }
            }
        }),
        json!({
            "name": "poise_reject_request",
            "description": "Reject a pending human-in-the-loop request by ID with zero side effects and log Denied in the AuditJournal.",
            "inputSchema": {
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": { "type": "string", "description": "Approval request ID (e.g. 'apr-1')" },
                    "reason": { "type": "string", "description": "Optional human rejection reason" }
                }
            }
        }),
        json!({
            "name": "poise_set_focus_guard",
            "description": "Configure Human-Priority Focus Guard to protect active human typing/pointer cooldowns and protected workspaces from AI disruption.",
            "inputSchema": {
                "type": "object",
                "required": ["enabled"],
                "properties": {
                    "enabled": { "type": "boolean" },
                    "cooldown_ms": { "type": "integer", "description": "Human interaction cooldown window in milliseconds (default 2000)" },
                    "protect_focused_window": { "type": "boolean", "description": "Shield the human's focused window during cooldown (default true)" },
                    "protected_workspaces": { "type": "array", "items": { "type": "string" }, "description": "Workspaces shielded from autonomous AI mutations" }
                }
            }
        }),
        json!({
            "name": "poise_describe_capabilities",
            "description": "Self-discover live Poise AI protocol version, caller's effective capabilities, workspace sandbox, approval requirements, Focus Guard status, audited role presets, and MCP catalog counts.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
    ]
}

/// Complete MCP resource catalog exposed by `resources/list`.
#[must_use]
pub fn mcp_resource_definitions() -> Vec<Value> {
    vec![
        json!({
            "uri": RESOURCE_DESKTOP_SNAPSHOT,
            "name": "Poise Desktop Snapshot",
            "description": "Live semantic snapshot of outputs, workspaces, windows, layer surfaces, composition mode, and undo/redo depth.",
            "mimeType": "application/json",
        }),
        json!({
            "uri": RESOURCE_DESKTOP_HISTORY,
            "name": "Poise Transaction History",
            "description": "Bounded undo/redo checkpoint stack metadata.",
            "mimeType": "application/json",
        }),
        json!({
            "uri": RESOURCE_DESKTOP_AUDIT,
            "name": "Poise AI Audit Journal",
            "description": "Bounded structured audit journal recording every POISE_AI_SOCK control-plane RPC and authorization outcome.",
            "mimeType": "application/json",
        }),
        json!({
            "uri": RESOURCE_DESKTOP_APPROVALS,
            "name": "Poise Human-in-the-Loop Approval Queue",
            "description": "Bounded queue of pending and resolved human-in-the-loop AI agent approval requests.",
            "mimeType": "application/json",
        }),
    ]
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;
    use crate::base64;

    struct FakeBridge;

    impl McpBridge for FakeBridge {
        fn call_poise(&mut self, method: &str, params: Value) -> Result<Value, String> {
            match method {
                "poise.get_desktop" => Ok(json!({ "composition_mode": "normal", "windows": [] })),
                "poise.get_history" => Ok(json!({ "undo_depth": 1, "redo_depth": 0 })),
                "ai.audit_log" => {
                    Ok(json!({ "total_recorded": 0, "capacity": 1024, "entries": [] }))
                }
                "poise.capture_window" => Ok(json!(WindowCaptureResult {
                    window_id: params["window_id"].as_u64().unwrap_or(1),
                    width: 64,
                    height: 32,
                    original_width: 128,
                    original_height: 64,
                    mime_type: "image/png".to_string(),
                    png_base64: base64::encode(b"png-bytes"),
                    from_frozen_snapshot: true,
                    dhash64: "0123456789abcdef".to_string(),
                    unchanged: false,
                })),
                other => Err(format!("unexpected method {other}")),
            }
        }
    }

    #[test]
    fn mcp_stdio_handles_handshake_tools_and_resources() {
        let input = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","method":"notifications/initialized","params":{}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"ping","params":{}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/list","params":{}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":4,"method":"resources/list","params":{}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":5,"method":"resources/read","params":{"uri":"poise://desktop/snapshot"}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":6,"method":"resources/read","params":{"uri":"poise://desktop/history"}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"poise_capture_window","arguments":{"window_id":42,"max_width":64}}}"#,
            "\n",
        );

        let mut server = McpServer::new(FakeBridge);
        let mut out = Vec::new();
        server
            .serve_stdio(Cursor::new(input.as_bytes()), &mut out)
            .expect("serve_stdio");
        assert!(server.is_initialized());

        let lines: Vec<JsonRpcResponse> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        // 7 requests with ids (notification produces no response).
        assert_eq!(lines.len(), 7);
        assert_eq!(
            lines[0].result.as_ref().unwrap()["serverInfo"]["name"],
            "poise-mcp"
        );
        assert_eq!(
            lines[2].result.as_ref().unwrap()["tools"]
                .as_array()
                .unwrap()
                .len(),
            24
        );
        assert_eq!(
            lines[3].result.as_ref().unwrap()["resources"]
                .as_array()
                .unwrap()
                .len(),
            4
        );
        assert_eq!(
            lines[4].result.as_ref().unwrap()["contents"][0]["uri"],
            RESOURCE_DESKTOP_SNAPSHOT
        );
        assert_eq!(
            lines[5].result.as_ref().unwrap()["contents"][0]["uri"],
            RESOURCE_DESKTOP_HISTORY
        );
        // Capture tool emits MCP image block + metadata text block.
        let cap_content = lines[6].result.as_ref().unwrap()["content"]
            .as_array()
            .unwrap();
        assert_eq!(cap_content[0]["type"], "image");
        assert_eq!(cap_content[0]["mimeType"], "image/png");
        assert_eq!(cap_content[0]["data"], base64::encode(b"png-bytes"));
    }

    #[test]
    fn mcp_resource_subscribe_unsubscribe_and_m2_tools() {
        let input = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"resources/subscribe","params":{"uri":"poise://desktop/snapshot"}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":3,"method":"resources/subscribe","params":{"uri":"poise://desktop/history"}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":4,"method":"resources/unsubscribe","params":{"uri":"poise://desktop/history"}}"#,
            "\n",
        );

        let mut server = McpServer::new(FakeBridge);
        let mut out = Vec::new();
        server
            .serve_stdio(Cursor::new(input.as_bytes()), &mut out)
            .expect("serve_stdio");

        let lines: Vec<JsonRpcResponse> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 4);
        assert!(lines.iter().all(|r| r.error.is_none()));
        assert_eq!(
            lines[0].result.as_ref().unwrap()["capabilities"]["resources"]["subscribe"],
            true
        );
        assert!(
            server
                .subscribed_resources()
                .contains(RESOURCE_DESKTOP_SNAPSHOT)
        );
        assert!(
            !server
                .subscribed_resources()
                .contains(RESOURCE_DESKTOP_HISTORY)
        );

        // Verify notifications_for_event emits MCP resource update notifications.
        let ev = AiEvent {
            seq: 1,
            timestamp_ms: 42,
            topic: EventTopic::Window,
            kind: "window.opened".to_string(),
            window_id: Some(7),
            app_id: Some("foot".to_string()),
            title: Some("shell".to_string()),
            workspace: Some("1".to_string()),
            annotation_status: None,
            payload: json!({}),
        };
        let notifs = server.notifications_for_event(&ev);
        assert_eq!(notifs.len(), 1);
        assert_eq!(notifs[0].method, "notifications/resources/updated");
        assert_eq!(notifs[0].params["uri"], RESOURCE_DESKTOP_SNAPSHOT);

        // Verify all 4 new M2 MCP tools exist in catalog.
        let defs = mcp_tool_definitions();
        let tool_names: Vec<&str> = defs.iter().filter_map(|t| t["name"].as_str()).collect();
        for required in [
            "poise_wait_for_window",
            "poise_send_key",
            "poise_type_text",
            "poise_click_window",
            "poise_scroll_window",
            "poise_capture_window_diff",
            "poise_wait_for_visual_change",
            "poise_list_approvals",
            "poise_approve_request",
            "poise_reject_request",
            "poise_set_focus_guard",
            "poise_describe_capabilities",
        ] {
            assert!(
                tool_names.contains(&required),
                "missing MCP tool `{required}`"
            );
        }
    }
}
