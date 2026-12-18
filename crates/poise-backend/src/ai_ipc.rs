//! Non-blocking `POISE_AI_SOCK` newline-delimited JSON-RPC 2.0 server and live `PoiseState` adapter.

use std::collections::BTreeMap;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use poise_ai::{
    AgentCapabilities, AiBackendError, AiControlBackend, HistoryStepResult, ModeToggleResult,
    RuntimeDesktopInfo, SemanticDesktopSnapshot, SemanticLayerSurface, TransactionResult,
    WindowCaptureResult, base64, build_semantic_snapshot, dispatch_rpc_line,
};
use poise_wm::{LayerAnchor, LayerExclusiveZone, WindowId, WmCommand, WmState};
use tracing::{debug, warn};

use crate::state::PoiseState;

/// Derive a deterministic sibling `POISE_AI_SOCK` path next to `ipc_socket` when no explicit
/// `--ai-socket` path was supplied (so isolated `TempDir` harnesses never collide).
#[must_use]
pub fn default_ai_socket_for_ipc(ipc_socket: &Path) -> PathBuf {
    let parent = ipc_socket.parent().unwrap_or_else(|| Path::new("/tmp"));
    let stem = ipc_socket
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("poise");
    parent.join(format!("{stem}.ai.sock"))
}

/// Persistent connected `POISE_AI_SOCK` peer with its own capability mask and line read buffer.
pub struct AiIpcClient {
    stream: UnixStream,
    buf: Vec<u8>,
    pub capabilities: AgentCapabilities,
}

impl AiIpcClient {
    fn new(stream: UnixStream) -> Self {
        let _ = stream.set_nonblocking(true);
        Self {
            stream,
            buf: Vec::new(),
            capabilities: AgentCapabilities::full(),
        }
    }

    /// Write one JSON-RPC response line blocking briefly so large PNG captures never truncate.
    pub fn write_line(&mut self, line: &str) -> std::io::Result<()> {
        let _ = self.stream.set_nonblocking(false);
        let _ = self
            .stream
            .set_write_timeout(Some(Duration::from_millis(500)));
        let res = (|| {
            self.stream.write_all(line.as_bytes())?;
            self.stream.write_all(b"\n")?;
            self.stream.flush()
        })();
        let _ = self.stream.set_nonblocking(true);
        res
    }

    fn pump_read(&mut self) -> bool {
        let mut chunk = [0u8; 4096];
        loop {
            match self.stream.read(&mut chunk) {
                Ok(0) => return false,
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => return true,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(err) => {
                    debug!("ai ipc read error: {err}");
                    return false;
                }
            }
        }
    }

    fn pop_line(&mut self) -> Option<String> {
        let pos = self.buf.iter().position(|&b| b == b'\n')?;
        let line_bytes: Vec<u8> = self.buf.drain(..=pos).collect();
        let trimmed = String::from_utf8_lossy(&line_bytes).trim().to_string();
        Some(trimmed)
    }
}

/// Non-blocking `POISE_AI_SOCK` Unix socket server polled from every Poise backend event loop.
pub struct AiIpcServer {
    socket_path: PathBuf,
    listener: UnixListener,
    clients: Vec<AiIpcClient>,
}

impl AiIpcServer {
    pub fn bind(path: impl AsRef<Path>) -> std::io::Result<Self> {
        let socket_path = path.as_ref().to_path_buf();
        if socket_path.exists() {
            let _ = std::fs::remove_file(&socket_path);
        }
        if let Some(parent) = socket_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let listener = UnixListener::bind(&socket_path)?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            socket_path,
            listener,
            clients: Vec::new(),
        })
    }

    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub fn drain_requests(&mut self) -> Vec<(AiIpcClient, Vec<String>)> {
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => self.clients.push(AiIpcClient::new(stream)),
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(err) => {
                    warn!("ai ipc accept error: {err}");
                    break;
                }
            }
        }

        let mut ready = Vec::new();
        let mut idle = Vec::new();
        for mut client in std::mem::take(&mut self.clients) {
            let alive = client.pump_read();
            let mut lines = Vec::new();
            while let Some(line) = client.pop_line() {
                if !line.is_empty() {
                    lines.push(line);
                }
            }
            if !lines.is_empty() {
                ready.push((client, lines));
            } else if alive {
                idle.push(client);
            }
        }
        self.clients = idle;
        ready
    }

    pub fn return_client(&mut self, client: AiIpcClient) {
        self.clients.push(client);
    }
}

impl Drop for AiIpcServer {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

fn anchor_names(anchor: LayerAnchor) -> Vec<String> {
    let mut names = Vec::new();
    if anchor.contains(LayerAnchor::TOP) {
        names.push("top".to_string());
    }
    if anchor.contains(LayerAnchor::BOTTOM) {
        names.push("bottom".to_string());
    }
    if anchor.contains(LayerAnchor::LEFT) {
        names.push("left".to_string());
    }
    if anchor.contains(LayerAnchor::RIGHT) {
        names.push("right".to_string());
    }
    names
}

fn exclusive_zone_i32(zone: LayerExclusiveZone) -> i32 {
    match zone {
        LayerExclusiveZone::Exclusive(px) => px.round() as i32,
        LayerExclusiveZone::Neutral => 0,
        LayerExclusiveZone::DontCare => -1,
    }
}

/// Live `poise_ai::AiControlBackend` implementation backed by `PoiseState`.
pub struct PoiseAiAdapter<'a> {
    state: &'a mut PoiseState,
}

impl<'a> PoiseAiAdapter<'a> {
    pub fn new(state: &'a mut PoiseState) -> Self {
        Self { state }
    }
}

impl AiControlBackend for PoiseAiAdapter<'_> {
    fn wm(&self) -> &WmState {
        &self.state.wm
    }

    fn snapshot(&mut self) -> SemanticDesktopSnapshot {
        self.state.sync_scene(0.0);

        let mut window_buffers = BTreeMap::new();
        for &win_id in self.state.wm.window_to_node.keys() {
            if let Some(sid) = self.state.window_surface_id(win_id)
                && let Some(src) = self.state.scene.surfaces.get(sid)
                && let Some(buf) = src.effective_buffer(false)
            {
                window_buffers.insert(win_id, (buf.width, buf.height));
            }
        }

        let mut layer_surfaces: Vec<SemanticLayerSurface> = self
            .state
            .layer_surfaces
            .values()
            .map(|l| {
                let cfg = l.layer_surface.current_config();
                let output_name = l
                    .output_id
                    .and_then(|oid| self.state.wm.outputs.get(&oid))
                    .map(|o| o.name.clone());
                SemanticLayerSurface {
                    id: l.id,
                    namespace: l.namespace.clone(),
                    layer: format!("{:?}", l.layer).to_ascii_lowercase(),
                    output: output_name,
                    rect: l.rect,
                    anchor: anchor_names(cfg.anchor),
                    exclusive_zone: exclusive_zone_i32(cfg.exclusive_zone),
                    interactivity: format!("{:?}", l.keyboard_interactivity).to_ascii_lowercase(),
                    mapped: l.mapped,
                }
            })
            .collect();
        layer_surfaces.sort_by_key(|l| l.id);

        let runtime = RuntimeDesktopInfo {
            window_buffers,
            layer_surfaces,
            composition_mode: self.state.mode_stack.active_mode_name().to_string(),
            pip_window: self.state.mode_stack.clone_preview_window(),
            session_locked: self.state.is_session_locked(),
        };
        build_semantic_snapshot(&self.state.wm, &runtime)
    }

    fn capture_window(
        &mut self,
        window_id: WindowId,
        max_width: Option<u32>,
    ) -> Result<WindowCaptureResult, AiBackendError> {
        if !self.state.wm.window_to_node.contains_key(&window_id) {
            return Err(AiBackendError::NotFound(format!(
                "window {} not found",
                window_id.raw()
            )));
        }
        let (frame, from_frozen_snapshot) = self
            .state
            .capture_window_rgba(window_id)
            .map_err(AiBackendError::CaptureUnavailable)?;
        let original_width = frame.width;
        let original_height = frame.height;
        let scaled = match max_width {
            Some(mw) if mw > 0 && frame.width > mw => frame.downscale_max_width(mw),
            _ => frame,
        };
        let png_bytes = scaled.encode_png();
        Ok(WindowCaptureResult {
            window_id: window_id.raw(),
            width: scaled.width,
            height: scaled.height,
            original_width,
            original_height,
            mime_type: "image/png".to_string(),
            png_base64: base64::encode(&png_bytes),
            from_frozen_snapshot,
        })
    }

    fn apply_transaction(
        &mut self,
        label: String,
        commands: Vec<WmCommand>,
    ) -> Result<TransactionResult, AiBackendError> {
        let outcome = self.state.wm.apply_transaction(label, commands);
        self.state.process_wm_events(outcome.events);
        Ok(TransactionResult {
            label: outcome.label,
            dry_run: false,
            applied_commands: outcome.applied_commands,
            checkpoint_id: outcome.checkpoint_id,
            diff: outcome.diff,
        })
    }

    fn undo(&mut self) -> HistoryStepResult {
        match self.state.wm.undo() {
            Some(step) => {
                self.state.process_wm_events(step.events);
                HistoryStepResult {
                    applied: true,
                    action: "undo".to_string(),
                    entry: Some(step.entry),
                    diff: Some(step.diff),
                    undo_depth: self.state.wm.history.undo_depth(),
                    redo_depth: self.state.wm.history.redo_depth(),
                }
            }
            None => HistoryStepResult {
                applied: false,
                action: "undo".to_string(),
                entry: None,
                diff: None,
                undo_depth: self.state.wm.history.undo_depth(),
                redo_depth: self.state.wm.history.redo_depth(),
            },
        }
    }

    fn redo(&mut self) -> HistoryStepResult {
        match self.state.wm.redo() {
            Some(step) => {
                self.state.process_wm_events(step.events);
                HistoryStepResult {
                    applied: true,
                    action: "redo".to_string(),
                    entry: Some(step.entry),
                    diff: Some(step.diff),
                    undo_depth: self.state.wm.history.undo_depth(),
                    redo_depth: self.state.wm.history.redo_depth(),
                }
            }
            None => HistoryStepResult {
                applied: false,
                action: "redo".to_string(),
                entry: None,
                diff: None,
                undo_depth: self.state.wm.history.undo_depth(),
                redo_depth: self.state.wm.history.redo_depth(),
            },
        }
    }

    fn toggle_overview(&mut self, enabled: Option<bool>) -> ModeToggleResult {
        match enabled {
            Some(on) => self.state.mode_stack.set_overview(on),
            None => self.state.mode_stack.toggle_overview(),
        }
        self.state.sync_scene(0.0);
        ModeToggleResult {
            composition_mode: self.state.mode_stack.active_mode_name().to_string(),
            overview_active: self.state.mode_stack.is_overview_active(),
            pip_window: self
                .state
                .mode_stack
                .clone_preview_window()
                .map(WindowId::raw),
        }
    }

    fn toggle_pip(
        &mut self,
        window_id: Option<WindowId>,
    ) -> Result<ModeToggleResult, AiBackendError> {
        if let Some(win) = window_id {
            if !self.state.wm.window_to_node.contains_key(&win) {
                return Err(AiBackendError::NotFound(format!(
                    "window {} not found",
                    win.raw()
                )));
            }
            if self.state.mode_stack.clone_preview_window() == Some(win) {
                self.state.mode_stack.set_clone_preview(None);
            } else {
                self.state.mode_stack.set_clone_preview(Some(win));
            }
        } else {
            let focused = self.state.wm.focused_window();
            self.state.mode_stack.toggle_clone_preview(focused);
        }
        self.state.sync_scene(0.0);
        Ok(ModeToggleResult {
            composition_mode: self.state.mode_stack.active_mode_name().to_string(),
            overview_active: self.state.mode_stack.is_overview_active(),
            pip_window: self
                .state
                .mode_stack
                .clone_preview_window()
                .map(WindowId::raw),
        })
    }
}

/// Drain and dispatch all ready JSON-RPC 2.0 requests on `POISE_AI_SOCK`.
pub fn poll_ai_ipc(ai_server: &mut AiIpcServer, state: &mut PoiseState) {
    for (mut client, lines) in ai_server.drain_requests() {
        let mut keep_alive = true;
        for line in lines {
            let mut adapter = PoiseAiAdapter::new(state);
            if let Some(resp) = dispatch_rpc_line(&line, &mut client.capabilities, &mut adapter) {
                let encoded = serde_json::to_string(&resp).unwrap_or_else(|_| {
                    r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32603,"message":"serialization error"}}"#
                        .to_string()
                });
                if let Err(err) = client.write_line(&encoded) {
                    debug!("ai ipc reply write failed: {err}");
                    keep_alive = false;
                    break;
                }
            }
        }
        if keep_alive {
            ai_server.return_client(client);
        }
    }
}
