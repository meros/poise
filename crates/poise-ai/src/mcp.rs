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
pub const RESOURCE_DESKTOP_PROFILES: &str = "poise://desktop/profiles";
pub const RESOURCE_DESKTOP_RULES: &str = "poise://desktop/rules";
pub const RESOURCE_DESKTOP_TIMELINE: &str = "poise://desktop/timeline";
pub const RESOURCE_DESKTOP_TELEMETRY: &str = "poise://desktop/telemetry";
pub const RESOURCE_DESKTOP_OVERLAYS: &str = "poise://desktop/overlays";
pub const RESOURCE_DESKTOP_APPROVALS: &str = "poise://desktop/approvals";
pub const RESOURCE_DESKTOP_HANDOFFS: &str = "poise://desktop/handoffs";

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
                    "overlay",
                    "approval",
                    "handoff",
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
        if event.topic == EventTopic::Overlay
            && self
                .subscribed_resources
                .contains(RESOURCE_DESKTOP_OVERLAYS)
        {
            out.push(JsonRpcNotification {
                jsonrpc: JSONRPC_VERSION.to_string(),
                method: "notifications/resources/updated".to_string(),
                params: json!({
                    "uri": RESOURCE_DESKTOP_OVERLAYS,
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
        if event.topic == EventTopic::Handoff
            && self
                .subscribed_resources
                .contains(RESOURCE_DESKTOP_HANDOFFS)
        {
            out.push(JsonRpcNotification {
                jsonrpc: JSONRPC_VERSION.to_string(),
                method: "notifications/resources/updated".to_string(),
                params: json!({
                    "uri": RESOURCE_DESKTOP_HANDOFFS,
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
            "poise_arrange_workspace" => "poise.arrange_workspace",
            "poise_apply_recipe" => "poise.apply_recipe",
            "poise_undo" => "poise.undo",
            "poise_redo" => "poise.redo",
            "poise_annotate_window" => "poise.annotate_window",
            "poise_toggle_overview" => "poise.toggle_overview",
            "poise_toggle_pip" => "poise.toggle_pip",
            "poise_wait_for_window" => "ai.wait_for_window",
            "poise_create_agent_workspace" => "ai.create_agent_workspace",
            "poise_destroy_agent_workspace" => "ai.destroy_agent_workspace",
            "poise_peek_workspace" => "ai.peek_workspace",
            "poise_preview_layout" => "ai.preview_layout",
            "poise_commit_preview" => "ai.commit_preview",
            "poise_cancel_preview" => "ai.cancel_preview",
            "poise_mint_token" => "ai.mint_token",
            "poise_revoke_token" => "ai.revoke_token",
            "poise_list_sessions" => "ai.list_sessions",
            "poise_get_audit_log" => "ai.audit_log",
            "poise_solve_layout" => "ai.solve_layout",
            "poise_send_key" => "ai.send_key",
            "poise_type_text" => "ai.type_text",
            "poise_click_window" => "ai.click_window",
            "poise_scroll_window" => "ai.scroll_window",
            "poise_run_workflow" => "ai.run_workflow",
            "poise_save_profile" => "ai.save_profile",
            "poise_apply_profile" => "ai.apply_profile",
            "poise_list_profiles" => "ai.list_profiles",
            "poise_delete_profile" => "ai.delete_profile",
            "poise_toggle_agent_hud" => "ai.toggle_agent_hud",
            "poise_add_rule" => "ai.add_rule",
            "poise_remove_rule" => "ai.remove_rule",
            "poise_list_rules" => "ai.list_rules",
            "poise_capture_window_diff" => "ai.capture_window_diff",
            "poise_wait_for_visual_change" => "ai.wait_for_visual_change",
            "poise_timeline_list" => "ai.timeline_list",
            "poise_timeline_diff" => "ai.timeline_diff",
            "poise_timeline_mark" => "ai.timeline_mark",
            "poise_timeline_restore" => "ai.timeline_restore",
            "poise_scrub_timeline" => "ai.scrub_timeline",
            "poise_get_telemetry" => "ai.get_telemetry",
            "poise_run_intent" => "ai.compile_intent",
            "poise_toggle_command_palette" => "ai.toggle_command_palette",
            "poise_set_callouts" => "ai.set_callouts",
            "poise_clear_callouts" => "ai.clear_callouts",
            "poise_set_spotlight" => "ai.set_spotlight",
            "poise_start_walkthrough" => "ai.start_walkthrough",
            "poise_step_walkthrough" => "ai.step_walkthrough",
            "poise_stop_walkthrough" => "ai.stop_walkthrough",
            "poise_list_approvals" => "ai.list_approvals",
            "poise_approve_request" => "ai.approve_request",
            "poise_reject_request" => "ai.reject_request",
            "poise_set_focus_guard" => "ai.set_focus_guard",
            "poise_create_handoff" => "ai.create_handoff",
            "poise_list_handoffs" => "ai.list_handoffs",
            "poise_claim_handoff" => "ai.claim_handoff",
            "poise_complete_handoff" => "ai.complete_handoff",
            "poise_describe_capabilities" => "ai.describe_capabilities",
            other => {
                return JsonRpcResponse::err(
                    id,
                    ERR_METHOD_NOT_FOUND,
                    format!("unknown MCP tool: `{other}`"),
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
            RESOURCE_DESKTOP_PROFILES => "ai.list_profiles",
            RESOURCE_DESKTOP_RULES => "ai.list_rules",
            RESOURCE_DESKTOP_TIMELINE => "ai.timeline_list",
            RESOURCE_DESKTOP_TELEMETRY => "ai.get_telemetry",
            RESOURCE_DESKTOP_OVERLAYS => "ai.list_overlays",
            RESOURCE_DESKTOP_APPROVALS => "ai.list_approvals",
            RESOURCE_DESKTOP_HANDOFFS => "ai.list_handoffs",
            other => {
                return JsonRpcResponse::err(
                    id,
                    ERR_INVALID_PARAMS,
                    format!("unknown resource URI: `{other}`"),
                );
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
                | RESOURCE_DESKTOP_PROFILES
                | RESOURCE_DESKTOP_RULES
                | RESOURCE_DESKTOP_TIMELINE
                | RESOURCE_DESKTOP_TELEMETRY
                | RESOURCE_DESKTOP_OVERLAYS
                | RESOURCE_DESKTOP_APPROVALS
                | RESOURCE_DESKTOP_HANDOFFS
        ) {
            return JsonRpcResponse::err(
                id,
                ERR_INVALID_PARAMS,
                format!("unknown resource URI: `{uri}`"),
            );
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
                | RESOURCE_DESKTOP_PROFILES
                | RESOURCE_DESKTOP_RULES
                | RESOURCE_DESKTOP_TIMELINE
                | RESOURCE_DESKTOP_TELEMETRY
                | RESOURCE_DESKTOP_OVERLAYS
                | RESOURCE_DESKTOP_APPROVALS
                | RESOURCE_DESKTOP_HANDOFFS
        ) {
            return JsonRpcResponse::err(
                id,
                ERR_INVALID_PARAMS,
                format!("unknown resource URI: `{uri}`"),
            );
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
                    "if_changed_since_hash": { "type": "string", "description": "Optional 16-char hex dhash64; when matching the live frame, returns unchanged: true and omits PNG data" }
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
            "description": "Execute Sway/Poise WM commands atomically as a single undoable transaction, or preview their LayoutDiff with dry_run: true.",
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
            "name": "poise_arrange_workspace",
            "description": "Declaratively arrange windows, layout mode, engine, gaps, and focus on a workspace with optional dry_run preview.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": { "type": "string" },
                    "layout": { "type": "string", "enum": ["splith", "splitv", "tabbed", "stacked"] },
                    "engine": { "type": "string", "enum": ["manual", "master-stack"] },
                    "windows": { "type": "array", "items": { "type": "integer" } },
                    "focus_window": { "type": "integer" },
                    "inner_gap": { "type": "number" },
                    "outer_gap": { "type": "number" },
                    "dry_run": { "type": "boolean" }
                }
            }
        }),
        json!({
            "name": "poise_apply_recipe",
            "description": "Apply a built-in semantic workspace recipe (focus-code, review-pr, side-by-side, pip-watch) atomically with dry_run and undo support.",
            "inputSchema": {
                "type": "object",
                "required": ["recipe"],
                "properties": {
                    "recipe": {
                        "type": "string",
                        "enum": ["focus-code", "review-pr", "side-by-side", "pip-watch"]
                    },
                    "workspace": { "type": "string" },
                    "target_window": { "type": "integer" },
                    "dry_run": { "type": "boolean" }
                }
            }
        }),
        json!({
            "name": "poise_undo",
            "description": "Atomically revert the most recent transactional layout/window change.",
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
            "name": "poise_toggle_overview",
            "description": "Toggle or explicitly set Poise's non-destructive Exposé Overview composition mode.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "enabled": { "type": "boolean" }
                }
            }
        }),
        json!({
            "name": "poise_toggle_pip",
            "description": "Toggle or pin a specific window into Poise's zero-copy Picture-in-Picture live preview.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "window_id": { "type": "integer" }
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
            "name": "poise_create_agent_workspace",
            "description": "Create a sandboxed offscreen Agent Workspace decoupled from physical outputs with deterministic logical dimensions.",
            "inputSchema": {
                "type": "object",
                "required": ["name"],
                "properties": {
                    "name": { "type": "string", "description": "Unique agent workspace name (e.g. 'agent-build')" },
                    "owner": { "type": "string", "description": "Agent owner identifier (default 'agent')" },
                    "width": { "type": "number", "description": "Logical layout width in pixels (default 1280)" },
                    "height": { "type": "number", "description": "Logical layout height in pixels (default 720)" }
                }
            }
        }),
        json!({
            "name": "poise_destroy_agent_workspace",
            "description": "Destroy an offscreen Agent Workspace without disturbing the user's active workspace or focus.",
            "inputSchema": {
                "type": "object",
                "required": ["name"],
                "properties": {
                    "name": { "type": "string", "description": "Name of the agent workspace to destroy" }
                }
            }
        }),
        json!({
            "name": "poise_peek_workspace",
            "description": "Activate or disable non-destructive zero-copy Agent Peek overlay mirroring an offscreen Agent Workspace onto the user's active output without stealing focus.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": { "type": ["string", "null"], "description": "Agent workspace name to peek, or null to disable peek" },
                    "style": { "type": "string", "enum": ["pip", "split"], "description": "Floating PiP card ('pip') or right-edge split mirror ('split')" }
                }
            }
        }),
        json!({
            "name": "poise_preview_layout",
            "description": "Enter non-destructive Ghost Layout Preview Mode showing translucent zero-copy CloneNode ghost tiles and Oklch target outlines for proposed commands, a recipe, or an arrange_workspace spec without mutating live WM state.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "commands": {
                        "oneOf": [
                            { "type": "string" },
                            { "type": "array", "items": { "type": "string" } }
                        ],
                        "description": "Semicolon-separated Sway/Poise command string or list of commands"
                    },
                    "recipe": {
                        "type": "string",
                        "enum": ["focus-code", "review-pr", "side-by-side", "pip-watch"],
                        "description": "Built-in semantic workspace recipe to preview"
                    },
                    "workspace": { "type": "string" },
                    "layout": { "type": "string", "enum": ["splith", "splitv", "tabbed", "stacked"] },
                    "engine": { "type": "string", "enum": ["manual", "master-stack"] },
                    "windows": { "type": "array", "items": { "type": "integer" } },
                    "focus_window": { "type": "integer" },
                    "target_window": { "type": "integer" },
                    "inner_gap": { "type": "number" },
                    "outer_gap": { "type": "number" },
                    "label": { "type": "string", "description": "Optional human-readable label for the preview and undo checkpoint" }
                }
            }
        }),
        json!({
            "name": "poise_commit_preview",
            "description": "Commit the active Ghost Layout Preview Mode transaction atomically (recording an undo checkpoint) and return to normal mode.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "poise_cancel_preview",
            "description": "Dismiss the active Ghost Layout Preview Mode cleanly with zero WM state mutation.",
            "inputSchema": { "type": "object", "properties": {} }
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
            "name": "poise_solve_layout",
            "description": "Run Poise's deterministic constraint-based spatial layout solver (roles, weights, min sizes, preferred aspect ratios, pinned edges) with optional dry_run or Ghost Layout Preview Mode.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": { "type": "string", "description": "Target workspace name (defaults to inferred window workspace or active workspace)" },
                    "constraints": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "required": ["window_id"],
                            "properties": {
                                "window_id": { "type": "integer" },
                                "role": { "type": "string", "enum": ["primary", "secondary", "reference", "utility"] },
                                "weight": { "type": "number" },
                                "min_width": { "type": "number" },
                                "min_height": { "type": "number" },
                                "preferred_aspect": { "type": "number" },
                                "pinned_edge": { "type": "string", "enum": ["left", "right", "top", "bottom"] }
                            }
                        }
                    },
                    "gap": { "type": "number", "description": "Optional inner gap override in logical pixels" },
                    "dry_run": { "type": "boolean", "description": "Compute solved layout and LayoutDiff without mutating live WM state" },
                    "preview": { "type": "boolean", "description": "Enter non-destructive Ghost Layout Preview Mode with the solved layout" },
                    "label": { "type": "string", "description": "Optional label for the undo checkpoint or preview banner" }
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
            "name": "poise_run_workflow",
            "description": "Execute a declarative multi-step AI workflow with up-front capability/sandbox pre-flight validation (atomic: true rejects unauthorized workflows with zero side effects) and automatic rollback checkpointing on error.",
            "inputSchema": {
                "type": "object",
                "required": ["steps"],
                "properties": {
                    "name": { "type": "string", "description": "Optional human-readable workflow name" },
                    "atomic": { "type": "boolean", "description": "Validate all step capabilities and workspace scopes up-front before running step 0 (default true)" },
                    "rollback_on_error": { "type": "boolean", "description": "Automatically capture and restore a WmState rollback checkpoint if any step fails (default true)" },
                    "steps": {
                        "type": "array",
                        "description": "Ordered list of typed workflow steps (each tagged with `type`: create_agent_workspace, assign_window, solve_layout, apply_recipe, annotate_window, click_window, scroll_window, send_key, type_text, capture_window, peek_workspace, preview_layout)",
                        "items": {
                            "type": "object",
                            "required": ["type"],
                            "properties": {
                                "type": {
                                    "type": "string",
                                    "enum": [
                                        "create_agent_workspace",
                                        "assign_window",
                                        "solve_layout",
                                        "apply_recipe",
                                        "annotate_window",
                                        "click_window",
                                        "scroll_window",
                                        "send_key",
                                        "type_text",
                                        "capture_window",
                                        "peek_workspace",
                                        "preview_layout"
                                    ]
                                }
                            }
                        }
                    }
                }
            }
        }),
        json!({
            "name": "poise_save_profile",
            "description": "Capture the current workspace layout, gaps, window roles, marks, floating states, and annotations into a named desktop context profile.",
            "inputSchema": {
                "type": "object",
                "required": ["name"],
                "properties": {
                    "name": { "type": "string", "description": "Unique name for the saved desktop context profile" },
                    "description": { "type": "string", "description": "Optional human-readable profile description" },
                    "workspace": { "type": "string", "description": "Optional workspace name to capture (defaults to active workspace)" }
                }
            }
        }),
        json!({
            "name": "poise_apply_profile",
            "description": "Apply a built-in (deep-code, pr-review, ai-swarm-watch) or saved desktop context profile atomically with undo checkpoint, dry_run diff, or Ghost Layout Preview Mode.",
            "inputSchema": {
                "type": "object",
                "required": ["name"],
                "properties": {
                    "name": { "type": "string", "description": "Profile name (e.g. 'deep-code', 'pr-review', 'ai-swarm-watch', or custom saved profile)" },
                    "workspace": { "type": "string", "description": "Optional target workspace override" },
                    "dry_run": { "type": "boolean", "description": "Compute LayoutDiff without mutating live WM state" },
                    "preview": { "type": "boolean", "description": "Enter non-destructive Ghost Layout Preview Mode before committing" }
                }
            }
        }),
        json!({
            "name": "poise_list_profiles",
            "description": "List all built-in and dynamically saved named desktop context profiles.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        }),
        json!({
            "name": "poise_delete_profile",
            "description": "Delete a user-saved named desktop context profile (built-in profiles cannot be deleted).",
            "inputSchema": {
                "type": "object",
                "required": ["name"],
                "properties": {
                    "name": { "type": "string", "description": "Name of the custom saved profile to delete" }
                }
            }
        }),
        json!({
            "name": "poise_toggle_agent_hud",
            "description": "Toggle or explicitly set Poise's non-destructive native Liquid Glass Agent Command Deck HUD showing live zero-copy CloneNode cards for active agent workspaces and annotated windows.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "enabled": { "type": "boolean", "description": "Optional explicit on/off state (omit to toggle)" }
                }
            }
        }),
        json!({
            "name": "poise_add_rule",
            "description": "Register (or update) a semantic window auto-routing & focus-isolation rule (app_id glob + title substring -> assign_workspace, auto_create_agent_workspace, floating, mark, annotation, focus_policy: focus|no_focus|peek).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Optional unique rule identifier (auto-generated if omitted)" },
                    "description": { "type": "string", "description": "Optional human-readable description" },
                    "priority": { "type": "integer", "description": "Rule evaluation priority (higher wins overrides)" },
                    "matcher": {
                        "type": "object",
                        "properties": {
                            "app_id_glob": { "type": "string", "description": "Pure-Rust * / ? glob pattern matching window app_id" },
                            "title_contains": { "type": "string", "description": "Substring matching window title" },
                            "initial_only": { "type": "boolean", "description": "Only match when a window first opens (skip subsequent title/app_id updates)" }
                        }
                    },
                    "action": {
                        "type": "object",
                        "properties": {
                            "assign_workspace": { "type": "string", "description": "Target workspace name (e.g. 'agent:web')" },
                            "auto_create_agent_workspace": { "type": "boolean", "description": "Automatically create assign_workspace as an offscreen WorkspaceKind::Agent if absent" },
                            "floating": { "type": "boolean", "description": "Optional floating state override" },
                            "mark": { "type": "string", "description": "Optional Sway/Poise mark to attach" },
                            "annotation": { "type": "object", "description": "Optional AgentAnnotation ({ badge, status, owner, tags })" },
                            "focus_policy": { "type": "string", "enum": ["focus", "no_focus", "peek"], "description": "Focus behavior when routed ('no_focus' and 'peek' never steal human focus)" }
                        }
                    }
                }
            }
        }),
        json!({
            "name": "poise_remove_rule",
            "description": "Remove an active semantic auto-routing rule by id.",
            "inputSchema": {
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": { "type": "string", "description": "Semantic rule id to remove" }
                }
            }
        }),
        json!({
            "name": "poise_list_rules",
            "description": "List all active semantic window auto-routing and focus-isolation rules in evaluation order.",
            "inputSchema": {
                "type": "object",
                "properties": {}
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
            "name": "poise_timeline_list",
            "description": "List recorded time-travel session timeline keyframes with optional since_seq, actor, and limit filters.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "since_seq": { "type": "integer", "description": "Return only keyframes with seq strictly greater than since_seq" },
                    "actor": { "type": "string", "description": "Optional actor filter (e.g. 'local-admin', 'human', 'system', or an agent_id)" },
                    "limit": { "type": "integer", "description": "Optional max number of most recent matching keyframes to return" }
                }
            }
        }),
        json!({
            "name": "poise_timeline_diff",
            "description": "Compute a pure LayoutDiff comparing any two historical session timeline keyframes (from_seq -> to_seq) without mutating live desktop state.",
            "inputSchema": {
                "type": "object",
                "required": ["from_seq", "to_seq"],
                "properties": {
                    "from_seq": { "type": "integer", "description": "Starting historical timeline keyframe sequence number" },
                    "to_seq": { "type": "integer", "description": "Target historical timeline keyframe sequence number" }
                }
            }
        }),
        json!({
            "name": "poise_timeline_mark",
            "description": "Record an explicit named time-travel checkpoint keyframe on the session timeline.",
            "inputSchema": {
                "type": "object",
                "required": ["label"],
                "properties": {
                    "label": { "type": "string", "description": "Human-readable checkpoint label (e.g. 'before-refactor')" }
                }
            }
        }),
        json!({
            "name": "poise_timeline_restore",
            "description": "Restore a historical session timeline keyframe by seq (supports dry_run: true for diff inspection, preview: true for non-destructive Ghost Layout Preview Mode, or atomic undoable restore).",
            "inputSchema": {
                "type": "object",
                "required": ["seq"],
                "properties": {
                    "seq": { "type": "integer", "description": "Historical timeline keyframe sequence number to restore" },
                    "dry_run": { "type": "boolean", "description": "When true, compute LayoutDiff without mutating live desktop state" },
                    "preview": { "type": "boolean", "description": "When true, enter non-destructive Ghost Layout Preview Mode for human approval" }
                }
            }
        }),
        json!({
            "name": "poise_scrub_timeline",
            "description": "Toggle or control non-destructive Interactive Timeline Scrubbing Mode (floating Liquid Glass timeline scrubber bar with translucent ghost CloneNode previews).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "enabled": { "type": "boolean", "description": "Explicitly enable or disable TimelineScrubMode (omit to toggle or enter when seq is set)" },
                    "seq": { "type": "integer", "description": "Optional historical timeline keyframe sequence number to select" }
                }
            }
        }),
        json!({
            "name": "poise_get_telemetry",
            "description": "Return real-time compositor rendering stats (frames rendered, avg/p95 frame time us, direct-scanout vs GPU-composite counters) and AI control-plane telemetry (RPC counts, dhash64 cache hits, scoped sessions, workflows, visual-diff wakeups).",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        }),
        json!({
            "name": "poise_run_intent",
            "description": "Deterministically compile and optionally preview or execute a plain-English spatial desktop intent against the live semantic desktop snapshot (spatial weighted layouts, profiles, recipes, agent peek/routing, time-travel undo/checkpoints, annotations, modes, capture).",
            "inputSchema": {
                "type": "object",
                "required": ["text"],
                "properties": {
                    "text": { "type": "string", "description": "Natural-language desktop intent (e.g. 'put terminal left 60% and browser right', 'apply profile deep-code', 'tag browser needs_approval', 'undo')" },
                    "dry_run": { "type": "boolean", "description": "When true, compile and compute LayoutDiff with zero desktop mutation" },
                    "preview": { "type": "boolean", "description": "When true, activate non-destructive Ghost Layout Preview Mode for spatial plans" },
                    "execute": { "type": "boolean", "description": "When true (default unless dry_run or preview), execute atomically with undo checkpoint" }
                }
            }
        }),
        json!({
            "name": "poise_toggle_command_palette",
            "description": "Toggle or enter/exit Poise's native linear F16 Liquid Glass Command Palette Mode (non-destructive overlay with quick profile/recipe/mode suggestions and live spatial ghost preview tiles).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "enabled": { "type": "boolean", "description": "Explicitly open or close CommandPaletteMode (omit to toggle or open when initial_query is set)" },
                    "initial_query": { "type": "string", "description": "Optional pre-filled intent query string (attaches live spatial ghost preview when compilable)" }
                }
            }
        }),
        json!({
            "name": "poise_set_callouts",
            "description": "Place or update window-anchored spatial visual callouts (highlight, bounding_box, pointer_beacon, callout_card) clamped cleanly to window bounds with optional deterministic expiration.",
            "inputSchema": {
                "type": "object",
                "required": ["callouts"],
                "properties": {
                    "callouts": {
                        "type": "array",
                        "description": "List of SpatialCallout objects (id, window_id, region {x,y,w,h}, kind, accent, label?, step_index?, expires_at_ms?)",
                        "items": { "type": "object" }
                    },
                    "replace": { "type": "boolean", "description": "When true, replaces all existing callouts; when false (default), upserts by id" }
                }
            }
        }),
        json!({
            "name": "poise_clear_callouts",
            "description": "Clear active spatial visual callouts globally, for a specific window_id, or by callout ids.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "window_id": { "type": "integer", "description": "Optional window ID filter" },
                    "ids": { "type": "array", "items": { "type": "string" }, "description": "Optional list of callout IDs to clear" }
                }
            }
        }),
        json!({
            "name": "poise_set_spotlight",
            "description": "Enable or disable Spotlight Focus Dimming over non-target windows and sub-regions.",
            "inputSchema": {
                "type": "object",
                "required": ["enabled"],
                "properties": {
                    "enabled": { "type": "boolean", "description": "Whether Spotlight Focus Dimming is active" },
                    "dim_opacity": { "type": "number", "description": "Dimming scrim opacity in [0.0, 0.95] (default 0.62)" },
                    "focus_windows": { "type": "array", "items": { "type": "integer" }, "description": "Whole windows kept bright above the dimming scrim" },
                    "focus_regions": { "type": "array", "description": "Pairs of [window_id, {x,y,w,h}] window-local regions kept bright via cutout scrims" }
                }
            }
        }),
        json!({
            "name": "poise_start_walkthrough",
            "description": "Start a multi-step guided agent walkthrough controlling spotlight focus targets and spatial callouts atomically.",
            "inputSchema": {
                "type": "object",
                "required": ["id", "title", "steps"],
                "properties": {
                    "id": { "type": "string" },
                    "title": { "type": "string" },
                    "steps": { "type": "array", "items": { "type": "object" } },
                    "active_step": { "type": "integer", "description": "Optional initial 0-based step index (default 0)" }
                }
            }
        }),
        json!({
            "name": "poise_step_walkthrough",
            "description": "Advance, rewind, or jump the active guided walkthrough and atomically update spotlight & spatial callout overlays.",
            "inputSchema": {
                "type": "object",
                "required": ["direction"],
                "properties": {
                    "direction": { "type": "string", "enum": ["next", "prev", "goto"] },
                    "index": { "type": "integer", "description": "Target 0-based step index when direction is 'goto'" }
                }
            }
        }),
        json!({
            "name": "poise_stop_walkthrough",
            "description": "Stop the active guided walkthrough and clear its spotlight & callout overlays atomically.",
            "inputSchema": {
                "type": "object",
                "properties": {}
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
            "name": "poise_create_handoff",
            "description": "Create a structured multi-agent handoff packet transferring workspace context, window IDs, summary, and checklist to another agent or human operator.",
            "inputSchema": {
                "type": "object",
                "required": ["workspace", "summary"],
                "properties": {
                    "to_agent": { "type": "string", "description": "Optional target agent ID (omit for any eligible agent)" },
                    "workspace": { "type": "string", "description": "Workspace name owning the handed-off context" },
                    "windows": { "type": "array", "items": { "type": "integer" }, "description": "Optional list of relevant Poise WindowIds" },
                    "summary": { "type": "string", "description": "Concise handoff summary" },
                    "checklist": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "required": ["label"],
                            "properties": {
                                "label": { "type": "string" },
                                "done": { "type": "boolean" }
                            }
                        },
                        "description": "Optional checklist of follow-up items"
                    }
                }
            }
        }),
        json!({
            "name": "poise_list_handoffs",
            "description": "List structured multi-agent handoff packets within the caller's allowed workspaces with optional to_agent, workspace, and state filters.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "to_agent": { "type": "string", "description": "Filter by target or claiming agent ID" },
                    "workspace": { "type": "string", "description": "Filter by workspace name" },
                    "state": { "type": "string", "enum": ["open", "claimed", "completed", "cancelled"] }
                }
            }
        }),
        json!({
            "name": "poise_claim_handoff",
            "description": "Claim an open multi-agent handoff packet on behalf of the calling agent.",
            "inputSchema": {
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": { "type": "string", "description": "Handoff packet ID (e.g. 'hof-1')" }
                }
            }
        }),
        json!({
            "name": "poise_complete_handoff",
            "description": "Mark an open or claimed multi-agent handoff packet as completed (or cancelled) with an optional resolution summary.",
            "inputSchema": {
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": { "type": "string", "description": "Handoff packet ID (e.g. 'hof-1')" },
                    "resolution": { "type": "string", "description": "Optional summary of how the handoff was resolved" },
                    "cancel": { "type": "boolean", "description": "Cancel instead of completing (default false)" }
                }
            }
        }),
        json!({
            "name": "poise_describe_capabilities",
            "description": "Self-discover live Poise AI protocol version, caller's effective capabilities, workspace sandbox, approval requirements, Focus Guard status, audited role presets, profiles, recipes, and MCP catalog counts.",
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
            "uri": RESOURCE_DESKTOP_PROFILES,
            "name": "Poise Desktop Context Profiles",
            "description": "Built-in and dynamically saved named desktop context profiles (layout, gaps, window roles, marks, and constraints).",
            "mimeType": "application/json",
        }),
        json!({
            "uri": RESOURCE_DESKTOP_RULES,
            "name": "Poise Semantic Auto-Routing Rules",
            "description": "Active semantic window auto-routing and focus-isolation rules evaluated when windows open or update.",
            "mimeType": "application/json",
        }),
        json!({
            "uri": RESOURCE_DESKTOP_TIMELINE,
            "name": "Poise Session Timeline",
            "description": "Bounded deterministic time-travel session timeline keyframes recorded across desktop and AI transitions.",
            "mimeType": "application/json",
        }),
        json!({
            "uri": RESOURCE_DESKTOP_TELEMETRY,
            "name": "Poise Live Compositor & AI Telemetry",
            "description": "Real-time compositor render frame timings, direct-scanout vs GPU-composite stats, and AI control-plane RPC/cache/session metrics.",
            "mimeType": "application/json",
        }),
        json!({
            "uri": RESOURCE_DESKTOP_OVERLAYS,
            "name": "Poise Spatial Overlays & Walkthrough State",
            "description": "Active window-anchored spatial visual callouts (with clamped output projections), Spotlight Focus Dimming config, and guided walkthrough status.",
            "mimeType": "application/json",
        }),
        json!({
            "uri": RESOURCE_DESKTOP_APPROVALS,
            "name": "Poise Human-in-the-Loop Approval Queue",
            "description": "Bounded queue of pending and resolved human-in-the-loop AI agent approval requests.",
            "mimeType": "application/json",
        }),
        json!({
            "uri": RESOURCE_DESKTOP_HANDOFFS,
            "name": "Poise Multi-Agent Handoffs",
            "description": "Bounded queue of structured multi-agent handoff packets (open, claimed, completed, cancelled) scoped to the caller's allowed workspaces.",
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
                "ai.list_profiles" => Ok(json!({ "count": 3, "profiles": [] })),
                "ai.list_rules" => Ok(json!({ "count": 0, "rules": [] })),
                "ai.timeline_list" => {
                    Ok(json!({ "total_recorded": 1, "capacity": 128, "keyframes": [] }))
                }
                "ai.get_telemetry" => Ok(json!({
                    "uptime_ms": 1000,
                    "compositor": { "total_frames_rendered": 10 },
                    "ai": { "total_rpc_calls": 4 }
                })),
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
            62
        );
        assert_eq!(
            lines[3].result.as_ref().unwrap()["resources"]
                .as_array()
                .unwrap()
                .len(),
            10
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
            "poise_create_agent_workspace",
            "poise_destroy_agent_workspace",
            "poise_peek_workspace",
            "poise_send_key",
            "poise_type_text",
            "poise_click_window",
            "poise_scroll_window",
            "poise_run_workflow",
            "poise_save_profile",
            "poise_apply_profile",
            "poise_list_profiles",
            "poise_delete_profile",
            "poise_toggle_agent_hud",
            "poise_add_rule",
            "poise_remove_rule",
            "poise_list_rules",
            "poise_capture_window_diff",
            "poise_wait_for_visual_change",
            "poise_timeline_list",
            "poise_timeline_diff",
            "poise_timeline_mark",
            "poise_timeline_restore",
            "poise_scrub_timeline",
            "poise_get_telemetry",
            "poise_run_intent",
            "poise_toggle_command_palette",
            "poise_set_callouts",
            "poise_clear_callouts",
            "poise_set_spotlight",
            "poise_start_walkthrough",
            "poise_step_walkthrough",
            "poise_stop_walkthrough",
            "poise_list_approvals",
            "poise_approve_request",
            "poise_reject_request",
            "poise_set_focus_guard",
            "poise_create_handoff",
            "poise_list_handoffs",
            "poise_claim_handoff",
            "poise_complete_handoff",
            "poise_describe_capabilities",
        ] {
            assert!(
                tool_names.contains(&required),
                "missing MCP tool `{required}`"
            );
        }
    }
}
