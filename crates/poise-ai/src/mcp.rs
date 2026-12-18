//! Pure-Rust MCP (Model Context Protocol) JSON-RPC 2.0 stdio server (`poise_ai::mcp`).
//!
//! Supports `initialize`, `notifications/initialized`, `ping`, `tools/list`, `tools/call`,
//! `resources/list`, and `resources/read`, forwarding tool/resource operations to a live Poise
//! compositor over `POISE_AI_SOCK` (or an in-process mock in unit tests).

use std::io::{BufRead, Write};
use std::path::Path;

use serde_json::{Value, json};

use crate::protocol::{
    AiClient, AiClientError, ERR_INTERNAL, ERR_INVALID_PARAMS, ERR_INVALID_REQUEST,
    ERR_METHOD_NOT_FOUND, ERR_PARSE, JSONRPC_VERSION, JsonRpcRequest, JsonRpcResponse,
    WindowCaptureResult,
};

pub const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

pub const RESOURCE_DESKTOP_SNAPSHOT: &str = "poise://desktop/snapshot";
pub const RESOURCE_DESKTOP_HISTORY: &str = "poise://desktop/history";

/// Transport bridge used by [`McpServer`] to call `POISE_AI_SOCK` methods.
pub trait McpBridge {
    fn call_poise(&mut self, method: &str, params: Value) -> Result<Value, String>;
}

/// Live Unix-socket bridge backed by [`AiClient`].
pub struct SocketMcpBridge {
    client: AiClient,
}

impl SocketMcpBridge {
    pub fn connect(path: impl AsRef<Path>) -> Result<Self, AiClientError> {
        Ok(Self {
            client: AiClient::connect(path)?,
        })
    }

    pub fn connect_env() -> Result<Self, AiClientError> {
        Ok(Self {
            client: AiClient::connect_env()?,
        })
    }

    #[must_use]
    pub fn from_client(client: AiClient) -> Self {
        Self { client }
    }
}

impl McpBridge for SocketMcpBridge {
    fn call_poise(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.client
            .call_raw(method, params)
            .map_err(|e| e.to_string())
    }
}

/// Pure-Rust MCP JSON-RPC 2.0 server handler.
pub struct McpServer<B: McpBridge> {
    bridge: B,
    initialized: bool,
}

impl<B: McpBridge> McpServer<B> {
    #[must_use]
    pub fn new(bridge: B) -> Self {
        Self {
            bridge,
            initialized: false,
        }
    }

    #[must_use]
    pub fn is_initialized(&self) -> bool {
        self.initialized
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
                            "resources": { "subscribe": false, "listChanged": false },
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
                    });
                    return JsonRpcResponse::ok(
                        id,
                        json!({
                            "content": [
                                {
                                    "type": "image",
                                    "data": cap.png_base64,
                                    "mimeType": cap.mime_type,
                                },
                                {
                                    "type": "text",
                                    "text": serde_json::to_string_pretty(&meta).unwrap_or_default(),
                                }
                            ],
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
            "description": "Capture a window's latest or frozen buffer as PNG without switching workspaces or stealing focus (works for occluded and off-workspace windows).",
            "inputSchema": {
                "type": "object",
                "required": ["window_id"],
                "properties": {
                    "window_id": { "type": "integer", "description": "Poise WindowId to capture" },
                    "max_width": { "type": "integer", "description": "Optional aspect-preserving max output width in pixels" }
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
                "poise.capture_window" => Ok(json!(WindowCaptureResult {
                    window_id: params["window_id"].as_u64().unwrap_or(1),
                    width: 64,
                    height: 32,
                    original_width: 128,
                    original_height: 64,
                    mime_type: "image/png".to_string(),
                    png_base64: base64::encode(b"png-bytes"),
                    from_frozen_snapshot: true,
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
            12
        );
        assert_eq!(
            lines[3].result.as_ref().unwrap()["resources"]
                .as_array()
                .unwrap()
                .len(),
            2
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
}
