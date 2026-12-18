//! Non-blocking `POISE_AI_SOCK` newline-delimited JSON-RPC 2.0 server and live `PoiseState` adapter.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use poise_ai::{
    AgentHudCardSummary, AgentHudResult, AgentSessionRegistry, AiBackendError, AiControlBackend,
    AiEvent, AuditJournal, DesktopProfile, EventFilter, EventTopic, HistoryStepResult,
    JsonRpcResponse, LayoutPreviewResult, ModeToggleResult, PeekWorkspaceResult,
    PreviewCancelResult, PreviewCommitResult, ProfileError, RuntimeDesktopInfo,
    SemanticDesktopSnapshot, SemanticLayerSurface, SessionIdentity, SessionRpcOutcome,
    TransactionResult, VirtualInputCommand, VirtualInputResult, WaitResult, WindowCaptureResult,
    base64, build_semantic_snapshot, dispatch_session_rpc_with_identity_line,
};
use poise_input::{AgentHudMode, AgentPeekStyle};
use poise_scene::ProvenanceKind;
use poise_wm::{
    LayerAnchor, LayerExclusiveZone, LayoutDiff, WindowId, WmCommand, WmRollbackToken, WmState,
};
use serde_json::{Value, json};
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

/// Pending server-side wait trigger armed by `ai.wait_for_event` or `ai.wait_for_window`.
pub struct PendingWait {
    pub id: Value,
    pub is_window_wait: bool,
    pub filter: EventFilter,
    pub deadline: Instant,
}

/// Persistent connected `POISE_AI_SOCK` peer with its own session identity, capability mask,
/// subscriptions, pending wait triggers, and line read buffer.
pub struct AiIpcClient {
    stream: UnixStream,
    buf: Vec<u8>,
    pub session: SessionIdentity,
    pub subscriptions: BTreeSet<EventTopic>,
    pub pending_waits: Vec<PendingWait>,
}

impl AiIpcClient {
    fn new(stream: UnixStream, session: SessionIdentity) -> Self {
        let _ = stream.set_nonblocking(true);
        Self {
            stream,
            buf: Vec::new(),
            session,
            subscriptions: BTreeSet::new(),
            pending_waits: Vec::new(),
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

    pub fn drain_requests(&mut self, state: &mut PoiseState) -> Vec<(AiIpcClient, Vec<String>)> {
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    let session = state.session_registry.register_session(state.now_ms());
                    self.clients.push(AiIpcClient::new(stream, session));
                }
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
            } else {
                state
                    .session_registry
                    .unregister_session(client.session.session_id);
            }
        }
        self.clients = idle;
        ready
    }

    pub fn return_client(&mut self, client: AiIpcClient) {
        self.clients.push(client);
    }

    /// Push live `AiEvent`s to all subscribed clients and unblock matching wait triggers.
    pub fn broadcast_events(&mut self, events: &[AiEvent], state: &mut PoiseState) {
        if events.is_empty() || self.clients.is_empty() {
            return;
        }
        let now_ms = state.now_ms();
        let mut cached_snapshot: Option<SemanticDesktopSnapshot> = None;
        let mut alive_clients = Vec::with_capacity(self.clients.len());

        for mut client in std::mem::take(&mut self.clients) {
            let mut keep_alive = true;

            // Do not deliver live events or wait resolutions to revoked/expired token sessions.
            let token_active = client.session.token_id.as_deref().is_none_or(|tid| {
                state
                    .session_registry
                    .check_token_active(tid, now_ms)
                    .is_ok()
            });

            if token_active {
                for ev in events {
                    // Enforce workspace sandbox scoping on pushed events.
                    if let Some(ws) = ev.workspace.as_deref()
                        && !client.session.capabilities.allows_workspace(ws)
                    {
                        continue;
                    }

                    // 1. Push structured JSON-RPC 2.0 notification to subscribed topics.
                    if client.subscriptions.contains(&ev.topic) {
                        let notif = ev.to_notification();
                        if let Ok(encoded) = serde_json::to_string(&notif)
                            && let Err(err) = client.write_line(&encoded)
                        {
                            debug!("ai ipc notification write failed: {err}");
                            keep_alive = false;
                            break;
                        }
                    }

                    // 2. Evaluate any armed server-side wait triggers.
                    if !client.pending_waits.is_empty() {
                        let mut remaining = Vec::with_capacity(client.pending_waits.len());
                        for wait in std::mem::take(&mut client.pending_waits) {
                            let matched = if wait.is_window_wait {
                                wait.filter.matches_window_wait_event(ev)
                            } else {
                                wait.filter.matches_event(ev)
                            };
                            if matched {
                                let window = ev.window_id.and_then(|wid| {
                                    let snap = cached_snapshot.get_or_insert_with(|| {
                                        let mut adapter = PoiseAiAdapter::new(state);
                                        adapter.snapshot()
                                    });
                                    snap.windows.iter().find(|w| w.id == wid).cloned()
                                });
                                let resp = JsonRpcResponse::ok(
                                    wait.id,
                                    json!(WaitResult {
                                        matched: true,
                                        timed_out: false,
                                        from_existing: false,
                                        event: Some(ev.clone()),
                                        window,
                                    }),
                                );
                                if let Ok(encoded) = serde_json::to_string(&resp)
                                    && let Err(err) = client.write_line(&encoded)
                                {
                                    debug!("ai ipc wait resolution write failed: {err}");
                                    keep_alive = false;
                                    break;
                                }
                            } else {
                                remaining.push(wait);
                            }
                        }
                        client.pending_waits = remaining;
                        if !keep_alive {
                            break;
                        }
                    }
                }
            }

            if keep_alive {
                alive_clients.push(client);
            } else {
                state
                    .session_registry
                    .unregister_session(client.session.session_id);
            }
        }
        self.clients = alive_clients;
    }

    /// Resolve any server-side wait triggers whose deadline has expired.
    pub fn expire_waits(&mut self, state: &mut PoiseState) {
        if self.clients.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut alive_clients = Vec::with_capacity(self.clients.len());
        for mut client in std::mem::take(&mut self.clients) {
            let mut keep_alive = true;
            if !client.pending_waits.is_empty() {
                let mut remaining = Vec::with_capacity(client.pending_waits.len());
                for wait in std::mem::take(&mut client.pending_waits) {
                    if now >= wait.deadline {
                        let resp = JsonRpcResponse::ok(
                            wait.id,
                            json!(WaitResult {
                                matched: false,
                                timed_out: true,
                                from_existing: false,
                                event: None,
                                window: None,
                            }),
                        );
                        if let Ok(encoded) = serde_json::to_string(&resp)
                            && let Err(err) = client.write_line(&encoded)
                        {
                            debug!("ai ipc wait timeout write failed: {err}");
                            keep_alive = false;
                            break;
                        }
                    } else {
                        remaining.push(wait);
                    }
                }
                client.pending_waits = remaining;
            }
            if keep_alive {
                alive_clients.push(client);
            } else {
                state
                    .session_registry
                    .unregister_session(client.session.session_id);
            }
        }
        self.clients = alive_clients;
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

    fn now_ms(&self) -> u64 {
        self.state.now_ms()
    }

    fn session_registry(&self) -> &AgentSessionRegistry {
        &self.state.session_registry
    }

    fn session_registry_mut(&mut self) -> &mut AgentSessionRegistry {
        &mut self.state.session_registry
    }

    fn audit_journal(&self) -> &AuditJournal {
        &self.state.audit_journal
    }

    fn audit_journal_mut(&mut self) -> &mut AuditJournal {
        &mut self.state.audit_journal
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
            peek_workspace: self
                .state
                .mode_stack
                .peek_workspace()
                .map(ToOwned::to_owned),
            peek_style: self
                .state
                .mode_stack
                .peek_style()
                .map(|s| s.as_str().to_string()),
            preview_label: self
                .state
                .mode_stack
                .active_layout_preview()
                .map(|p| p.label.clone()),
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
        // Trigger a deterministic Visual Provenance Pulse so the human sees AI observation in real time.
        self.state
            .trigger_provenance_pulse(window_id, ProvenanceKind::Capture);
        self.state.sync_scene(0.0);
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
        let outcome = self.state.wm.apply_transaction(label, commands.clone());
        self.state
            .trigger_arrange_provenance(&outcome.diff, &commands);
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
        let res = ModeToggleResult {
            composition_mode: self.state.mode_stack.active_mode_name().to_string(),
            overview_active: self.state.mode_stack.is_overview_active(),
            pip_window: self
                .state
                .mode_stack
                .clone_preview_window()
                .map(WindowId::raw),
        };
        self.state.push_ai_event(
            EventTopic::Mode,
            "mode.changed",
            json!({
                "composition_mode": res.composition_mode,
                "overview_active": res.overview_active,
                "pip_window": res.pip_window,
                "peek_workspace": self.state.mode_stack.peek_workspace(),
            }),
        );
        res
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
        let res = ModeToggleResult {
            composition_mode: self.state.mode_stack.active_mode_name().to_string(),
            overview_active: self.state.mode_stack.is_overview_active(),
            pip_window: self
                .state
                .mode_stack
                .clone_preview_window()
                .map(WindowId::raw),
        };
        self.state.push_ai_event(
            EventTopic::Mode,
            "mode.changed",
            json!({
                "composition_mode": res.composition_mode,
                "overview_active": res.overview_active,
                "pip_window": res.pip_window,
                "peek_workspace": self.state.mode_stack.peek_workspace(),
            }),
        );
        Ok(res)
    }

    fn peek_workspace(
        &mut self,
        workspace: Option<String>,
        style: Option<String>,
    ) -> Result<PeekWorkspaceResult, AiBackendError> {
        let parsed_style = match style.as_deref() {
            None => AgentPeekStyle::Pip,
            Some(raw) => AgentPeekStyle::parse(raw).ok_or_else(|| {
                AiBackendError::InvalidParams(format!(
                    "invalid peek style `{raw}` (expected `pip` or `split`)"
                ))
            })?,
        };
        match workspace {
            Some(ws_name) => {
                if self.state.wm.find_workspace_by_name(&ws_name).is_none() {
                    return Err(AiBackendError::NotFound(format!(
                        "workspace `{ws_name}` not found"
                    )));
                }
                self.state
                    .mode_stack
                    .set_agent_peek(Some(ws_name.clone()), parsed_style);
                self.state.sync_scene(0.0);
                let res = PeekWorkspaceResult {
                    workspace: Some(ws_name),
                    style: Some(parsed_style.as_str().to_string()),
                    active: true,
                    composition_mode: self.state.mode_stack.active_mode_name().to_string(),
                };
                self.state.push_ai_event(
                    EventTopic::Mode,
                    "mode.changed",
                    json!({
                        "composition_mode": res.composition_mode,
                        "peek_workspace": res.workspace,
                        "peek_style": res.style,
                        "peek_active": true,
                    }),
                );
                Ok(res)
            }
            None => {
                self.state.mode_stack.clear_agent_peek();
                self.state.sync_scene(0.0);
                let res = PeekWorkspaceResult {
                    workspace: None,
                    style: None,
                    active: false,
                    composition_mode: self.state.mode_stack.active_mode_name().to_string(),
                };
                self.state.push_ai_event(
                    EventTopic::Mode,
                    "mode.changed",
                    json!({
                        "composition_mode": res.composition_mode,
                        "peek_workspace": Value::Null,
                        "peek_active": false,
                    }),
                );
                Ok(res)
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
        self.state
            .enter_layout_preview(label.clone(), commands, diff.clone());
        Ok(LayoutPreviewResult {
            active: true,
            label,
            composition_mode: self.state.mode_stack.active_mode_name().to_string(),
            command_count,
            diff,
        })
    }

    fn commit_preview(&mut self) -> Result<PreviewCommitResult, AiBackendError> {
        match self.state.commit_layout_preview() {
            Some(outcome) => Ok(PreviewCommitResult {
                committed: true,
                composition_mode: self.state.mode_stack.active_mode_name().to_string(),
                label: Some(outcome.label),
                applied_commands: outcome.applied_commands,
                checkpoint_id: outcome.checkpoint_id,
                diff: Some(outcome.diff),
            }),
            None => Ok(PreviewCommitResult {
                committed: false,
                composition_mode: self.state.mode_stack.active_mode_name().to_string(),
                label: None,
                applied_commands: 0,
                checkpoint_id: None,
                diff: None,
            }),
        }
    }

    fn cancel_preview(&mut self) -> PreviewCancelResult {
        let label = self.state.cancel_layout_preview();
        PreviewCancelResult {
            cancelled: label.is_some(),
            composition_mode: self.state.mode_stack.active_mode_name().to_string(),
            label,
        }
    }

    fn inject_virtual_input(
        &mut self,
        window_id: WindowId,
        command: VirtualInputCommand,
    ) -> Result<VirtualInputResult, AiBackendError> {
        crate::virtual_input::inject_virtual_input(self.state, window_id, command)
    }

    fn restore_rollback_token(&mut self, token: WmRollbackToken, label: String) {
        let events = self.state.wm.restore_rollback_token(token, &label);
        self.state.process_wm_events(events);
        self.state.sync_scene(0.0);
    }

    fn save_profile(
        &mut self,
        name: String,
        description: Option<String>,
        workspace: Option<String>,
    ) -> Result<DesktopProfile, AiBackendError> {
        self.state
            .wm
            .save_profile(name, description, workspace.as_deref())
            .map_err(|e| AiBackendError::InvalidParams(e.to_string()))
    }

    fn delete_profile(&mut self, name: String) -> Result<DesktopProfile, AiBackendError> {
        self.state.wm.delete_profile(&name).map_err(|e| match e {
            ProfileError::NotFound(_) => AiBackendError::NotFound(e.to_string()),
            _ => AiBackendError::InvalidParams(e.to_string()),
        })
    }

    fn toggle_agent_hud(&mut self, enabled: Option<bool>) -> AgentHudResult {
        match enabled {
            Some(on) => self.state.mode_stack.set_agent_hud(on),
            None => self.state.mode_stack.toggle_agent_hud(),
        }
        self.state.sync_scene(0.0);
        let active = self.state.mode_stack.is_agent_hud_active();
        let raw_cards = AgentHudMode::collect_cards(&self.state.wm);
        let selected_index = self
            .state
            .mode_stack
            .active_agent_hud()
            .map_or(0, |hud| hud.selected_index)
            .min(raw_cards.len().saturating_sub(1));
        let cards: Vec<AgentHudCardSummary> = raw_cards
            .into_iter()
            .enumerate()
            .map(|(idx, c)| AgentHudCardSummary {
                workspace: c.workspace,
                owner: c.owner,
                kind: c.kind.as_str().to_string(),
                status: c.status.as_str().to_string(),
                window_ids: c.windows.iter().map(|w| w.raw()).collect(),
                selected: active && idx == selected_index,
            })
            .collect();
        let res = AgentHudResult {
            active,
            composition_mode: self.state.mode_stack.active_mode_name().to_string(),
            card_count: cards.len(),
            selected_index,
            cards,
        };
        self.state.push_ai_event(
            EventTopic::Mode,
            "mode.changed",
            json!({
                "composition_mode": res.composition_mode,
                "agent_hud_active": res.active,
                "card_count": res.card_count,
                "selected_index": res.selected_index,
            }),
        );
        res
    }
}

fn write_rpc_response(client: &mut AiIpcClient, resp: &JsonRpcResponse) -> bool {
    let encoded = serde_json::to_string(resp).unwrap_or_else(|_| {
        r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32603,"message":"serialization error"}}"#
            .to_string()
    });
    if let Err(err) = client.write_line(&encoded) {
        debug!("ai ipc reply write failed: {err}");
        return false;
    }
    true
}

/// Drain and dispatch all ready JSON-RPC 2.0 requests on `POISE_AI_SOCK`, broadcast live
/// `AiEvent` notifications to subscribers, and resolve/expire server-side wait triggers.
pub fn poll_ai_ipc(ai_server: &mut AiIpcServer, state: &mut PoiseState) {
    // 1. Flush events generated prior to this poll (Wayland client commits, Sway IPC) to existing
    //    subscribers and armed waiters before processing new subscriptions.
    if !state.queued_ai_events.is_empty() {
        let pre_events = std::mem::take(&mut state.queued_ai_events);
        ai_server.broadcast_events(&pre_events, state);
    }

    // 2. Dispatch newly arrived JSON-RPC 2.0 requests.
    for (mut client, lines) in ai_server.drain_requests(state) {
        let mut keep_alive = true;
        for line in lines {
            let outcome = {
                let mut adapter = PoiseAiAdapter::new(state);
                dispatch_session_rpc_with_identity_line(&line, &mut client.session, &mut adapter)
            };
            match outcome {
                SessionRpcOutcome::NoReply => {}
                SessionRpcOutcome::Reply(resp) => {
                    if !write_rpc_response(&mut client, &resp) {
                        keep_alive = false;
                        break;
                    }
                }
                SessionRpcOutcome::Subscribed { topics, reply } => {
                    client.subscriptions = topics;
                    if !write_rpc_response(&mut client, &reply) {
                        keep_alive = false;
                        break;
                    }
                }
                SessionRpcOutcome::Unsubscribed { topics, reply } => {
                    match topics {
                        None => client.subscriptions.clear(),
                        Some(remove) => {
                            for t in remove {
                                client.subscriptions.remove(&t);
                            }
                        }
                    }
                    if !write_rpc_response(&mut client, &reply) {
                        keep_alive = false;
                        break;
                    }
                }
                SessionRpcOutcome::ArmWait {
                    id,
                    is_window_wait,
                    filter,
                    timeout_ms,
                } => {
                    client.pending_waits.push(PendingWait {
                        id,
                        is_window_wait,
                        filter,
                        deadline: Instant::now() + Duration::from_millis(timeout_ms),
                    });
                }
            }
        }
        if keep_alive {
            ai_server.return_client(client);
        } else {
            state
                .session_registry
                .unregister_session(client.session.session_id);
        }
    }

    // 3. Flush events generated by AI RPC mutations themselves (annotations, workspace ops, peek).
    if !state.queued_ai_events.is_empty() {
        let post_events = std::mem::take(&mut state.queued_ai_events);
        ai_server.broadcast_events(&post_events, state);
    }

    // 4. Expire any server-side wait triggers that passed their timeout deadline.
    ai_server.expire_waits(state);
}
