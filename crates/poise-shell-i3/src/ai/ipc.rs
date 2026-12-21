//! Non-blocking `POISE_AI_SOCK` newline-delimited JSON-RPC 2.0 server, and the adapter that
//! answers the agents' tools from the shell and the engine ([`AiEngine`]).

use std::collections::{BTreeMap, BTreeSet};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use calloop::generic::Generic;
use calloop::{Interest, LoopHandle, Mode, PostAction, RegistrationToken};

use poise_ai::{
    AgentAnnotation, AgentHandoffStore, AgentHudCardSummary, AgentHudResult, AgentSessionRegistry,
    AiBackendError, AiControlBackend, AiEvent, AiStateBundle, ApprovalQueue, ApprovalRequest,
    AuditJournal, ClearCalloutsResult, CommandPaletteResult, ConfigImportResult, DesktopProfile,
    EventFilter, EventTopic, FocusGuard, FocusGuardStatus, HandoffPacket, HistoryStepResult,
    JsonRpcResponse, LayoutPreviewResult, ModeToggleResult, OverlaySnapshot, OverlayState,
    PeekWorkspaceResult, PreviewCancelResult, PreviewCommitResult, ProfileError, ProfileStore,
    RgbaBuffer, RuleError, RuntimeDesktopInfo, SemanticDesktopSnapshot, SemanticLayerSurface,
    SemanticRule, SemanticRuleEngine, SessionIdentity, SessionRpcOutcome, SetCalloutsResult,
    SetFocusGuardParams, SetSpotlightResult, SpatialCallout, SpotlightConfig, TelemetryCollector,
    TimelineError, TimelineRecorder, TimelineRestoreResult, TimelineScrubResult, TransactionResult,
    VirtualInputCommand, VirtualInputResult, VisualChangeWaitResult, VisualDiff, WaitResult,
    WalkthroughDirection, WalkthroughGuide, WalkthroughResult, WindowCaptureDiffResult,
    WindowCaptureResult, base64, build_overlay_snapshot, build_semantic_snapshot, compute_dhash64,
    dhash_hamming_distance, diff_rgba_frames, dispatch_session_rpc_with_identity,
    dispatch_session_rpc_with_identity_line, format_dhash64,
};
use poise_config::AgentPeekStyle;
use poise_presence::ProvenanceKind;

use crate::mode::{AgentHudMode, LayoutPreviewMode};
use poise_math::Rect;
use poise_wm::{LayoutDiff, WindowId, WmCommand, WmRollbackToken, WmState};
use serde_json::{Value, json};
use tracing::{debug, warn};

use super::{AiEngine, LayerSurfaceInfo};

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

/// Pending zero-polling visual-change trigger armed by `ai.wait_for_visual_change`.
pub struct PendingVisualWait {
    pub id: Value,
    pub window_id: WindowId,
    pub baseline_frame: Option<RgbaBuffer>,
    pub baseline_hash: Option<u64>,
    pub since_hash: Option<u64>,
    pub min_change_ratio: Option<f32>,
    pub tile_size: u32,
    pub deadline: Instant,
}

/// Upper bound on queued outbound bytes per AI IPC client before disconnecting a stalled peer.
const MAX_AI_OUTBOUND_BYTES: usize = 32 * 1024 * 1024;
const AI_COMPACT_THRESHOLD: usize = 64 * 1024;

/// Persistent connected `POISE_AI_SOCK` peer with its own session identity, capability mask,
/// subscriptions, pending wait triggers, non-blocking read buffer, and non-blocking outbound queue.
pub struct AiIpcClient {
    stream: UnixStream,
    buf: Vec<u8>,
    out_buf: Vec<u8>,
    out_offset: usize,
    eof_read: bool,
    loop_token: Option<(RegistrationToken, bool)>,
    pub session: SessionIdentity,
    pub subscriptions: BTreeSet<EventTopic>,
    pub pending_waits: Vec<PendingWait>,
    pub pending_visual_waits: Vec<PendingVisualWait>,
}

impl AiIpcClient {
    fn new(stream: UnixStream, session: SessionIdentity) -> Self {
        let _ = stream.set_nonblocking(true);
        Self {
            stream,
            buf: Vec::new(),
            out_buf: Vec::new(),
            out_offset: 0,
            eof_read: false,
            loop_token: None,
            session,
            subscriptions: BTreeSet::new(),
            pending_waits: Vec::new(),
            pending_visual_waits: Vec::new(),
        }
    }

    #[must_use]
    pub fn pending_write_bytes(&self) -> usize {
        self.out_buf.len().saturating_sub(self.out_offset)
    }

    #[must_use]
    pub fn has_pending_writes(&self) -> bool {
        self.out_offset < self.out_buf.len()
    }

    /// Flush queued outbound bytes without blocking. Returns `Ok(true)` when empty, `Ok(false)`
    /// when the socket buffer is full (`WouldBlock`), or `Err` on fatal I/O.
    pub fn flush_writes(&mut self) -> std::io::Result<bool> {
        while self.out_offset < self.out_buf.len() {
            match self.stream.write(&self.out_buf[self.out_offset..]) {
                Ok(0) => {
                    return Err(std::io::Error::new(
                        ErrorKind::WriteZero,
                        "ai ipc peer closed during write",
                    ));
                }
                Ok(n) => self.out_offset += n,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    if self.out_offset >= AI_COMPACT_THRESHOLD {
                        self.out_buf.drain(..self.out_offset);
                        self.out_offset = 0;
                    }
                    return Ok(false);
                }
                Err(err) => return Err(err),
            }
        }
        self.out_buf.clear();
        self.out_offset = 0;
        Ok(true)
    }

    /// Enqueue one JSON-RPC response line and flush non-blockingly (never blocks Wayland/KMS).
    pub fn write_line(&mut self, line: &str) -> std::io::Result<()> {
        let needed = line.len().saturating_add(1);
        if self.pending_write_bytes().saturating_add(needed) > MAX_AI_OUTBOUND_BYTES {
            return Err(std::io::Error::new(
                ErrorKind::WriteZero,
                "ai ipc client outbound queue overflow",
            ));
        }
        self.out_buf.extend_from_slice(line.as_bytes());
        self.out_buf.push(b'\n');
        self.flush_writes().map(|_| ())
    }

    fn pump_read(&mut self) -> bool {
        if self.eof_read {
            return false;
        }
        let mut chunk = [0u8; 4096];
        loop {
            match self.stream.read(&mut chunk) {
                Ok(0) => {
                    self.eof_read = true;
                    return false;
                }
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => return true,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(err) => {
                    debug!("ai ipc read error: {err}");
                    self.eof_read = true;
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

    fn detach_loop<D>(&mut self, handle: Option<&LoopHandle<'static, D>>) {
        if let (Some(h), Some((tok, _))) = (handle, self.loop_token.take()) {
            h.remove(tok);
        }
    }

    fn sync_loop_interest<D>(&mut self, handle: &LoopHandle<'static, D>) {
        let want_write = self.has_pending_writes();
        if let Some((_, cur_write)) = self.loop_token
            && cur_write == want_write
        {
            return;
        }
        if let Some((old_tok, _)) = self.loop_token.take() {
            handle.remove(old_tok);
        }
        let Ok(fd) = self.stream.as_fd().try_clone_to_owned() else {
            return;
        };
        let interest = if want_write {
            Interest::BOTH
        } else {
            Interest::READ
        };
        if let Ok(tok) = handle.insert_source(Generic::new(fd, interest, Mode::Level), |_, _, _| {
            Ok(PostAction::Continue)
        }) {
            self.loop_token = Some((tok, want_write));
        }
    }
}

/// Event-driven non-blocking `POISE_AI_SOCK` Unix socket server integrated with the main `calloop` loop.
pub struct AiIpcServer<D: 'static> {
    socket_path: PathBuf,
    listener: UnixListener,
    clients: Vec<AiIpcClient>,
    loop_handle: Option<LoopHandle<'static, D>>,
    listener_token: Option<RegistrationToken>,
}

impl<D: 'static> AiIpcServer<D> {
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
            loop_handle: None,
            listener_token: None,
        })
    }

    /// Register the AI IPC listener and active client sockets on the shared `calloop::EventLoop`.
    pub fn attach_loop(&mut self, handle: LoopHandle<'static, D>) {
        if let (Some(old_h), Some(tok)) = (self.loop_handle.as_ref(), self.listener_token.take()) {
            old_h.remove(tok);
        }
        if let Ok(fd) = self.listener.as_fd().try_clone_to_owned()
            && let Ok(tok) = handle
                .insert_source(Generic::new(fd, Interest::READ, Mode::Level), |_, _, _| {
                    Ok(PostAction::Continue)
                })
        {
            self.listener_token = Some(tok);
        }
        for client in &mut self.clients {
            client.sync_loop_interest(&handle);
        }
        self.loop_handle = Some(handle);
    }

    /// Earliest armed `wait_for_event` / `wait_for_visual_change` deadline across all AI clients.
    #[must_use]
    pub fn next_deadline(&self) -> Option<Instant> {
        self.clients
            .iter()
            .flat_map(|c| {
                c.pending_waits
                    .iter()
                    .map(|w| w.deadline)
                    .chain(c.pending_visual_waits.iter().map(|w| w.deadline))
            })
            .min()
    }

    /// Flush queued outbound bytes for all connected AI clients, unregistering errored peers.
    pub fn flush_pending_writes<E: AiEngine>(&mut self, state: &mut E) {
        let handle = self.loop_handle.clone();
        self.clients.retain_mut(|client| {
            let failed = client.has_pending_writes() && client.flush_writes().is_err();
            let done_after_eof = client.eof_read && !client.has_pending_writes();
            if failed || done_after_eof {
                client.detach_loop(handle.as_ref());
                state
                    .shell_mut()
                    .ai
                    .session_registry
                    .unregister_session(client.session.session_id);
                state
                    .shell_mut()
                    .ai
                    .session_last_frames
                    .retain(|&(sid, _), _| sid != client.session.session_id);
                return false;
            }
            if let Some(h) = handle.as_ref() {
                client.sync_loop_interest(h);
            }
            true
        });
    }

    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub fn drain_requests<E: AiEngine>(
        &mut self,
        state: &mut E,
    ) -> Vec<(AiIpcClient, Vec<String>)> {
        let handle = self.loop_handle.clone();
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    let now_ms = state.now_ms();
                    let session = state
                        .shell_mut()
                        .ai
                        .session_registry
                        .register_session(now_ms);
                    let mut client = AiIpcClient::new(stream, session);
                    if let Some(h) = handle.as_ref() {
                        client.sync_loop_interest(h);
                    }
                    self.clients.push(client);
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
            if client.has_pending_writes() && client.flush_writes().is_err() {
                client.detach_loop(handle.as_ref());
                state
                    .shell_mut()
                    .ai
                    .session_registry
                    .unregister_session(client.session.session_id);
                state
                    .shell_mut()
                    .ai
                    .session_last_frames
                    .retain(|&(sid, _), _| sid != client.session.session_id);
                continue;
            }
            let alive = client.pump_read();
            let mut lines = Vec::new();
            while let Some(line) = client.pop_line() {
                if !line.is_empty() {
                    lines.push(line);
                }
            }
            if !lines.is_empty() {
                ready.push((client, lines));
            } else if alive || client.has_pending_writes() {
                if let Some(h) = handle.as_ref() {
                    client.sync_loop_interest(h);
                }
                idle.push(client);
            } else {
                client.detach_loop(handle.as_ref());
                state
                    .shell_mut()
                    .ai
                    .session_registry
                    .unregister_session(client.session.session_id);
                state
                    .shell_mut()
                    .ai
                    .session_last_frames
                    .retain(|&(sid, _), _| sid != client.session.session_id);
            }
        }
        self.clients = idle;
        ready
    }

    pub fn return_client(&mut self, mut client: AiIpcClient) {
        if let Some(h) = self.loop_handle.as_ref() {
            client.sync_loop_interest(h);
        }
        self.clients.push(client);
    }

    pub fn drop_client(&self, mut client: AiIpcClient) {
        client.detach_loop(self.loop_handle.as_ref());
    }

    /// Push live `AiEvent`s to all subscribed clients and unblock matching wait triggers.
    pub fn broadcast_events<E: AiEngine>(&mut self, events: &[AiEvent], state: &mut E) {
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
                    .shell()
                    .ai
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
                if let Some(h) = self.loop_handle.as_ref() {
                    client.sync_loop_interest(h);
                }
                alive_clients.push(client);
            } else {
                client.detach_loop(self.loop_handle.as_ref());
                state
                    .shell_mut()
                    .ai
                    .session_registry
                    .unregister_session(client.session.session_id);
                state
                    .shell_mut()
                    .ai
                    .session_last_frames
                    .retain(|&(sid, _), _| sid != client.session.session_id);
            }
        }
        self.clients = alive_clients;
    }

    /// Wake any armed `ai.wait_for_visual_change` triggers immediately when their target window
    /// commits a visually modified buffer inside the compositor commit loop (zero polling).
    pub fn notify_visual_changes<E: AiEngine>(
        &mut self,
        dirty_windows: &BTreeSet<WindowId>,
        state: &mut E,
    ) {
        if dirty_windows.is_empty() || self.clients.is_empty() {
            return;
        }
        let now_ms = state.now_ms();
        let mut frame_cache: BTreeMap<WindowId, Option<(RgbaBuffer, u64)>> = BTreeMap::new();
        let mut alive_clients = Vec::with_capacity(self.clients.len());

        for mut client in std::mem::take(&mut self.clients) {
            let mut keep_alive = true;
            let token_active = client.session.token_id.as_deref().is_none_or(|tid| {
                state
                    .shell()
                    .ai
                    .session_registry
                    .check_token_active(tid, now_ms)
                    .is_ok()
            });

            if token_active && !client.pending_visual_waits.is_empty() {
                let mut remaining = Vec::with_capacity(client.pending_visual_waits.len());
                for wait in std::mem::take(&mut client.pending_visual_waits) {
                    if !dirty_windows.contains(&wait.window_id) {
                        remaining.push(wait);
                        continue;
                    }
                    let ws_allowed = state
                        .wm()
                        .window_workspace(wait.window_id)
                        .and_then(|wid| state.wm().workspaces.get(&wid))
                        .is_none_or(|w| client.session.capabilities.allows_workspace(&w.name));
                    if !ws_allowed {
                        remaining.push(wait);
                        continue;
                    }

                    let captured = frame_cache.entry(wait.window_id).or_insert_with(|| {
                        state
                            .capture_window_rgba(wait.window_id)
                            .ok()
                            .map(|(f, _)| {
                                let hash = compute_dhash64(f.width, f.height, &f.data);
                                (RgbaBuffer::new(f.width, f.height, f.data), hash)
                            })
                    });

                    let Some((next_buf, next_hash)) = captured.as_ref() else {
                        remaining.push(wait);
                        continue;
                    };
                    let next_hash = *next_hash;

                    let diff = if let Some(prev) = &wait.baseline_frame {
                        diff_rgba_frames(prev, next_buf, wait.tile_size)
                    } else {
                        let prev_h = wait.since_hash.or(wait.baseline_hash).unwrap_or(0);
                        VisualDiff {
                            prev_hash: format_dhash64(prev_h),
                            next_hash: format_dhash64(next_hash),
                            hamming_distance: dhash_hamming_distance(prev_h, next_hash),
                            changed_pixel_ratio: 1.0,
                            dirty_regions: vec![Rect::new(
                                0.0,
                                0.0,
                                next_buf.width as f32,
                                next_buf.height as f32,
                            )],
                            prev_width: 0,
                            prev_height: 0,
                            next_width: next_buf.width,
                            next_height: next_buf.height,
                        }
                    };

                    let hash_changed = wait
                        .since_hash
                        .or(wait.baseline_hash)
                        .is_some_and(|h| h != next_hash);
                    let triggered = match wait.min_change_ratio {
                        Some(min_r) if min_r > 0.0 => diff.changed_pixel_ratio >= min_r,
                        _ => diff.changed_pixel_ratio > 0.0 || hash_changed,
                    };

                    if triggered {
                        state
                            .shell_mut()
                            .telemetry
                            .as_collector_mut()
                            .record_visual_diff_wakeup();
                        state.shell_mut().ai.session_last_frames.insert(
                            (client.session.session_id, wait.window_id),
                            next_buf.clone(),
                        );
                        state.trigger_provenance_pulse(wait.window_id, ProvenanceKind::Capture);
                        let resp = JsonRpcResponse::ok(
                            wait.id,
                            json!(VisualChangeWaitResult {
                                window_id: wait.window_id.raw(),
                                changed: true,
                                timed_out: false,
                                dhash64: Some(format_dhash64(next_hash)),
                                diff: Some(diff),
                            }),
                        );
                        if let Ok(encoded) = serde_json::to_string(&resp)
                            && let Err(err) = client.write_line(&encoded)
                        {
                            debug!("ai ipc visual wait resolution write failed: {err}");
                            keep_alive = false;
                            break;
                        }
                    } else {
                        remaining.push(wait);
                    }
                }
                client.pending_visual_waits = remaining;
            }

            if keep_alive {
                if let Some(h) = self.loop_handle.as_ref() {
                    client.sync_loop_interest(h);
                }
                alive_clients.push(client);
            } else {
                client.detach_loop(self.loop_handle.as_ref());
                state
                    .shell_mut()
                    .ai
                    .session_registry
                    .unregister_session(client.session.session_id);
                state
                    .shell_mut()
                    .ai
                    .session_last_frames
                    .retain(|&(sid, _), _| sid != client.session.session_id);
            }
        }
        self.clients = alive_clients;
    }

    /// Resolve any server-side wait triggers whose deadline has expired.
    pub fn expire_waits<E: AiEngine>(&mut self, state: &mut E) {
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
            if keep_alive && !client.pending_visual_waits.is_empty() {
                let mut remaining = Vec::with_capacity(client.pending_visual_waits.len());
                for wait in std::mem::take(&mut client.pending_visual_waits) {
                    if now >= wait.deadline {
                        let resp = if let Err(err) = state.refuse_while_locked("window capture") {
                            let err = AiBackendError::SessionLocked(err);
                            JsonRpcResponse::err(wait.id, err.rpc_code(), err.to_string())
                        } else {
                            let current_hash = state
                                .capture_window_rgba(wait.window_id)
                                .ok()
                                .map(|(f, _)| {
                                    format_dhash64(compute_dhash64(f.width, f.height, &f.data))
                                })
                                .or_else(|| wait.baseline_hash.map(format_dhash64));
                            JsonRpcResponse::ok(
                                wait.id,
                                json!(VisualChangeWaitResult {
                                    window_id: wait.window_id.raw(),
                                    changed: false,
                                    timed_out: true,
                                    dhash64: current_hash,
                                    diff: None,
                                }),
                            )
                        };
                        if let Ok(encoded) = serde_json::to_string(&resp)
                            && let Err(err) = client.write_line(&encoded)
                        {
                            debug!("ai ipc visual wait timeout write failed: {err}");
                            keep_alive = false;
                            break;
                        }
                    } else {
                        remaining.push(wait);
                    }
                }
                client.pending_visual_waits = remaining;
            }
            if keep_alive {
                if let Some(h) = self.loop_handle.as_ref() {
                    client.sync_loop_interest(h);
                }
                alive_clients.push(client);
            } else {
                client.detach_loop(self.loop_handle.as_ref());
                state
                    .shell_mut()
                    .ai
                    .session_registry
                    .unregister_session(client.session.session_id);
                state
                    .shell_mut()
                    .ai
                    .session_last_frames
                    .retain(|&(sid, _), _| sid != client.session.session_id);
            }
        }
        self.clients = alive_clients;
    }
}

impl<D: 'static> Drop for AiIpcServer<D> {
    fn drop(&mut self) {
        let handle = self.loop_handle.take();
        if let (Some(h), Some(tok)) = (handle.as_ref(), self.listener_token.take()) {
            h.remove(tok);
        }
        for client in &mut self.clients {
            client.detach_loop(handle.as_ref());
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

/// The agents' tools (`poise_ai::AiControlBackend`), answered from the shell and the engine.
pub struct PoiseAiAdapter<'a, E: AiEngine> {
    state: &'a mut E,
}

impl<'a, E: AiEngine> PoiseAiAdapter<'a, E> {
    pub fn new(state: &'a mut E) -> Self {
        Self { state }
    }
}

impl<E: AiEngine> AiControlBackend for PoiseAiAdapter<'_, E> {
    fn wm(&self) -> &WmState {
        self.state.wm()
    }

    fn now_ms(&self) -> u64 {
        self.state.now_ms()
    }

    fn session_registry(&self) -> &AgentSessionRegistry {
        &self.state.shell().ai.session_registry
    }

    fn session_registry_mut(&mut self) -> &mut AgentSessionRegistry {
        &mut self.state.shell_mut().ai.session_registry
    }

    fn audit_journal(&self) -> &AuditJournal {
        &self.state.shell().ai.audit_journal
    }

    fn audit_journal_mut(&mut self) -> &mut AuditJournal {
        &mut self.state.shell_mut().ai.audit_journal
    }

    fn timeline(&self) -> &TimelineRecorder {
        &self.state.shell().ai.timeline
    }

    fn timeline_mut(&mut self) -> &mut TimelineRecorder {
        &mut self.state.shell_mut().ai.timeline
    }

    fn telemetry(&self) -> &TelemetryCollector {
        self.state.shell().telemetry.as_collector()
    }

    fn telemetry_mut(&mut self) -> &mut TelemetryCollector {
        self.state.shell_mut().telemetry.as_collector_mut()
    }

    fn profiles(&self) -> &ProfileStore {
        &self.state.shell().ai.profiles
    }

    fn semantic_rules(&self) -> &SemanticRuleEngine {
        &self.state.shell().semantic_rules
    }

    fn focus_guard(&self) -> &FocusGuard {
        &self.state.shell().ai.focus_guard
    }

    fn set_active_actor(&mut self, actor: Option<String>) {
        self.state.shell_mut().ai.active_ai_actor = actor;
    }

    fn snapshot(&mut self) -> SemanticDesktopSnapshot {
        self.state.sync_scene();

        let window_buffers = self.state.window_buffer_sizes();
        let mut layer_surfaces: Vec<SemanticLayerSurface> = self
            .state
            .layer_surfaces()
            .into_iter()
            .map(|l: LayerSurfaceInfo| SemanticLayerSurface {
                id: l.id,
                namespace: l.namespace,
                layer: l.layer,
                output: l.output,
                rect: l.rect,
                anchor: l.anchor,
                exclusive_zone: l.exclusive_zone,
                interactivity: l.interactivity,
                mapped: l.mapped,
            })
            .collect();
        layer_surfaces.sort_by_key(|l| l.id);

        let now_ms = self.state.now_ms();
        let runtime = RuntimeDesktopInfo {
            window_buffers,
            layer_surfaces,
            composition_mode: self.state.shell().mode_stack.active_mode_name().to_string(),
            pip_window: self.state.shell().mode_stack.clone_preview_window(),
            peek_workspace: self
                .state
                .shell()
                .mode_stack
                .peek_workspace()
                .map(ToOwned::to_owned),
            peek_style: self
                .state
                .shell()
                .mode_stack
                .peek_style()
                .map(|s| s.as_str().to_string()),
            preview_label: self
                .state
                .shell()
                .mode_stack
                .active_layout_preview()
                .map(|p| p.label.clone()),
            session_locked: self.state.is_session_locked(),
            now_ms,
            pending_approvals: self.state.shell().ai.approval_queue.pending_count(),
            focus_guard: self.state.shell().ai.focus_guard.status(now_ms),
        };
        build_semantic_snapshot(self.state.wm(), &runtime)
    }

    fn capture_window(
        &mut self,
        window_id: WindowId,
        max_width: Option<u32>,
    ) -> Result<WindowCaptureResult, AiBackendError> {
        self.capture_window_with_options(0, window_id, max_width, None)
    }

    fn capture_window_with_options(
        &mut self,
        session_id: u64,
        window_id: WindowId,
        max_width: Option<u32>,
        if_changed_since_hash: Option<u64>,
    ) -> Result<WindowCaptureResult, AiBackendError> {
        self.state
            .refuse_while_locked("window capture")
            .map_err(AiBackendError::SessionLocked)?;
        if !self.state.wm().window_to_node.contains_key(&window_id) {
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
        let live_hash = compute_dhash64(frame.width, frame.height, &frame.data);
        let dhash64 = format_dhash64(live_hash);

        // Cache the full-resolution RGBA8 buffer for this session so subsequent
        // `ai.capture_window_diff` calls can diff accurately.
        self.state.shell_mut().ai.session_last_frames.insert(
            (session_id, window_id),
            RgbaBuffer::new(frame.width, frame.height, frame.data.clone()),
        );

        // Short-circuit without downscaling or PNG encoding when the hash matches!
        if if_changed_since_hash == Some(live_hash) {
            let (out_w, out_h) = match max_width {
                Some(mw) if mw > 0 && original_width > mw => {
                    let scaled_h = ((u64::from(original_height) * u64::from(mw))
                        / u64::from(original_width).max(1))
                    .max(1) as u32;
                    (mw, scaled_h)
                }
                _ => (original_width, original_height),
            };
            return Ok(WindowCaptureResult {
                window_id: window_id.raw(),
                width: out_w,
                height: out_h,
                original_width,
                original_height,
                mime_type: "image/png".to_string(),
                png_base64: String::new(),
                from_frozen_snapshot,
                dhash64,
                unchanged: true,
            });
        }

        let scaled = match max_width {
            Some(mw) if mw > 0 && frame.width > mw => frame.downscale_max_width(mw),
            _ => frame,
        };
        let png_bytes = scaled.encode_png();
        // Trigger a deterministic Visual Provenance Pulse so the human sees AI observation in real time.
        self.state
            .trigger_provenance_pulse(window_id, ProvenanceKind::Capture);
        self.state.sync_scene();
        Ok(WindowCaptureResult {
            window_id: window_id.raw(),
            width: scaled.width,
            height: scaled.height,
            original_width,
            original_height,
            mime_type: "image/png".to_string(),
            png_base64: base64::encode(&png_bytes),
            from_frozen_snapshot,
            dhash64,
            unchanged: false,
        })
    }

    fn capture_window_diff(
        &mut self,
        session_id: u64,
        window_id: WindowId,
        max_width: Option<u32>,
        include_png: bool,
        tile_size: u32,
    ) -> Result<WindowCaptureDiffResult, AiBackendError> {
        self.state
            .refuse_while_locked("window capture")
            .map_err(AiBackendError::SessionLocked)?;
        if !self.state.wm().window_to_node.contains_key(&window_id) {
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
        let next_buf = RgbaBuffer::new(frame.width, frame.height, frame.data.clone());
        let prev_opt = self
            .state
            .shell_mut()
            .ai
            .session_last_frames
            .insert((session_id, window_id), next_buf.clone());

        let (has_previous, diff) = match prev_opt {
            Some(prev_buf) => (true, diff_rgba_frames(&prev_buf, &next_buf, tile_size)),
            None => {
                let empty = RgbaBuffer::new(0, 0, Vec::new());
                (false, diff_rgba_frames(&empty, &next_buf, tile_size))
            }
        };
        let unchanged =
            has_previous && diff.changed_pixel_ratio == 0.0 && diff.hamming_distance == 0;
        let dhash64 = diff.next_hash.clone();

        let (width, height, mime_type, png_base64) = if include_png && !unchanged {
            let scaled = match max_width {
                Some(mw) if mw > 0 && frame.width > mw => frame.downscale_max_width(mw),
                _ => frame,
            };
            let png_bytes = scaled.encode_png();
            (
                scaled.width,
                scaled.height,
                Some("image/png".to_string()),
                Some(base64::encode(&png_bytes)),
            )
        } else {
            let (out_w, out_h) = match max_width {
                Some(mw) if mw > 0 && original_width > mw => {
                    let scaled_h = ((u64::from(original_height) * u64::from(mw))
                        / u64::from(original_width).max(1))
                    .max(1) as u32;
                    (mw, scaled_h)
                }
                _ => (original_width, original_height),
            };
            (out_w, out_h, None, None)
        };

        self.state
            .trigger_provenance_pulse(window_id, ProvenanceKind::Capture);
        self.state.sync_scene();

        Ok(WindowCaptureDiffResult {
            window_id: window_id.raw(),
            width,
            height,
            original_width,
            original_height,
            from_frozen_snapshot,
            has_previous,
            unchanged,
            dhash64,
            diff,
            mime_type,
            png_base64,
        })
    }

    fn current_window_dhash64(&self, window_id: WindowId) -> Option<(u64, u32, u32)> {
        let (frame, _) = self.state.capture_window_rgba(window_id).ok()?;
        let hash = compute_dhash64(frame.width, frame.height, &frame.data);
        Some((hash, frame.width, frame.height))
    }

    fn apply_transaction(
        &mut self,
        label: String,
        commands: Vec<WmCommand>,
    ) -> Result<TransactionResult, AiBackendError> {
        let outcome = self
            .state
            .wm_mut()
            .apply_transaction(label, commands.clone());
        self.state
            .trigger_arrange_provenance(&outcome.diff, &commands);
        self.state.process_wm_events(outcome.events);
        Ok(TransactionResult {
            label: outcome.label,
            dry_run: false,
            applied_commands: outcome.applied_commands,
            checkpoint_id: outcome.checkpoint_id,
            diff: outcome.diff,
            failures: outcome.failures.into_iter().map(Into::into).collect(),
        })
    }

    fn undo(&mut self) -> HistoryStepResult {
        match self.state.wm_mut().undo() {
            Some(step) => {
                self.state.process_wm_events(step.events);
                HistoryStepResult {
                    applied: true,
                    action: "undo".to_string(),
                    entry: Some(step.entry),
                    diff: Some(step.diff),
                    undo_depth: self.state.wm().history.undo_depth(),
                    redo_depth: self.state.wm().history.redo_depth(),
                }
            }
            None => HistoryStepResult {
                applied: false,
                action: "undo".to_string(),
                entry: None,
                diff: None,
                undo_depth: self.state.wm().history.undo_depth(),
                redo_depth: self.state.wm().history.redo_depth(),
            },
        }
    }

    fn redo(&mut self) -> HistoryStepResult {
        match self.state.wm_mut().redo() {
            Some(step) => {
                self.state.process_wm_events(step.events);
                HistoryStepResult {
                    applied: true,
                    action: "redo".to_string(),
                    entry: Some(step.entry),
                    diff: Some(step.diff),
                    undo_depth: self.state.wm().history.undo_depth(),
                    redo_depth: self.state.wm().history.redo_depth(),
                }
            }
            None => HistoryStepResult {
                applied: false,
                action: "redo".to_string(),
                entry: None,
                diff: None,
                undo_depth: self.state.wm().history.undo_depth(),
                redo_depth: self.state.wm().history.redo_depth(),
            },
        }
    }

    fn toggle_overview(&mut self, enabled: Option<bool>) -> ModeToggleResult {
        match enabled {
            Some(on) => self.state.shell_mut().mode_stack.set_overview(on),
            None => self.state.shell_mut().mode_stack.toggle_overview(),
        }
        self.state.sync_scene();
        let res = ModeToggleResult {
            composition_mode: self.state.shell().mode_stack.active_mode_name().to_string(),
            overview_active: self.state.shell().mode_stack.is_overview_active(),
            pip_window: self
                .state
                .shell()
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
                "peek_workspace": self.state.shell().mode_stack.peek_workspace(),
            }),
        );
        res
    }

    fn toggle_pip(
        &mut self,
        window_id: Option<WindowId>,
    ) -> Result<ModeToggleResult, AiBackendError> {
        if let Some(win) = window_id {
            if !self.state.wm().window_to_node.contains_key(&win) {
                return Err(AiBackendError::NotFound(format!(
                    "window {} not found",
                    win.raw()
                )));
            }
            if self.state.shell().mode_stack.clone_preview_window() == Some(win) {
                self.state.shell_mut().mode_stack.set_clone_preview(None);
            } else {
                self.state
                    .shell_mut()
                    .mode_stack
                    .set_clone_preview(Some(win));
            }
        } else {
            let focused = self.state.wm().focused_window();
            self.state
                .shell_mut()
                .mode_stack
                .toggle_clone_preview(focused);
        }
        self.state.sync_scene();
        let res = ModeToggleResult {
            composition_mode: self.state.shell().mode_stack.active_mode_name().to_string(),
            overview_active: self.state.shell().mode_stack.is_overview_active(),
            pip_window: self
                .state
                .shell()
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
                "peek_workspace": self.state.shell().mode_stack.peek_workspace(),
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
                if self.state.wm().find_workspace_by_name(&ws_name).is_none() {
                    return Err(AiBackendError::NotFound(format!(
                        "workspace `{ws_name}` not found"
                    )));
                }
                self.state
                    .shell_mut()
                    .mode_stack
                    .set_agent_peek(Some(ws_name.clone()), parsed_style);
                self.state.sync_scene();
                let res = PeekWorkspaceResult {
                    workspace: Some(ws_name),
                    style: Some(parsed_style.as_str().to_string()),
                    active: true,
                    composition_mode: self.state.shell().mode_stack.active_mode_name().to_string(),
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
                self.state.shell_mut().mode_stack.clear_agent_peek();
                self.state.sync_scene();
                let res = PeekWorkspaceResult {
                    workspace: None,
                    style: None,
                    active: false,
                    composition_mode: self.state.shell().mode_stack.active_mode_name().to_string(),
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
        let actions = self
            .state
            .shell_mut()
            .enter_layout_preview(LayoutPreviewMode::new(
                label.clone(),
                commands,
                diff.clone(),
            ));
        self.state.run_shell_actions(actions);
        Ok(LayoutPreviewResult {
            active: true,
            label,
            composition_mode: self.state.shell().mode_stack.active_mode_name().to_string(),
            command_count,
            diff,
        })
    }

    fn commit_preview(&mut self) -> Result<PreviewCommitResult, AiBackendError> {
        match self.state.commit_layout_preview() {
            Some(outcome) => Ok(PreviewCommitResult {
                committed: true,
                composition_mode: self.state.shell().mode_stack.active_mode_name().to_string(),
                label: Some(outcome.label),
                applied_commands: outcome.applied_commands,
                checkpoint_id: outcome.checkpoint_id,
                diff: Some(outcome.diff),
            }),
            None => Ok(PreviewCommitResult {
                committed: false,
                composition_mode: self.state.shell().mode_stack.active_mode_name().to_string(),
                label: None,
                applied_commands: 0,
                checkpoint_id: None,
                diff: None,
            }),
        }
    }

    fn cancel_preview(&mut self) -> PreviewCancelResult {
        let label = self
            .state
            .shell_mut()
            .cancel_layout_preview()
            .map(|(label, actions)| {
                self.state.run_shell_actions(actions);
                label
            });
        PreviewCancelResult {
            cancelled: label.is_some(),
            composition_mode: self.state.shell().mode_stack.active_mode_name().to_string(),
            label,
        }
    }

    fn inject_virtual_input(
        &mut self,
        window_id: WindowId,
        command: VirtualInputCommand,
    ) -> Result<VirtualInputResult, AiBackendError> {
        super::virtual_input::inject_virtual_input(self.state, window_id, command)
    }

    fn restore_rollback_token(&mut self, token: WmRollbackToken, label: String) {
        let events = self.state.wm_mut().restore_rollback_token(token, &label);
        self.state.process_wm_events(events);
        let now_ms = self.state.now_ms();
        let actor = self
            .state
            .shell()
            .ai
            .active_ai_actor
            .clone()
            .unwrap_or_else(|| "system".to_string());
        let (shell, wm) = self.state.shell_and_wm();
        shell
            .ai
            .timeline
            .record_if_changed(now_ms, label, actor, wm);
        self.state.sync_scene();
    }

    fn save_profile(
        &mut self,
        name: String,
        description: Option<String>,
        workspace: Option<String>,
    ) -> Result<DesktopProfile, AiBackendError> {
        let profile =
            ProfileStore::build_from_wm(self.state.wm(), name, description, workspace.as_deref())
                .map_err(|e| AiBackendError::InvalidParams(e.to_string()))?;
        self.state
            .shell_mut()
            .ai
            .profiles
            .save(profile)
            .map_err(|e| AiBackendError::InvalidParams(e.to_string()))
    }

    fn delete_profile(&mut self, name: String) -> Result<DesktopProfile, AiBackendError> {
        self.state
            .shell_mut()
            .ai
            .profiles
            .delete(&name)
            .map_err(|e| match e {
                ProfileError::NotFound(_) => AiBackendError::NotFound(e.to_string()),
                _ => AiBackendError::InvalidParams(e.to_string()),
            })
    }

    fn toggle_agent_hud(&mut self, enabled: Option<bool>) -> AgentHudResult {
        match enabled {
            Some(on) => self.state.shell_mut().mode_stack.set_agent_hud(on),
            None => self.state.shell_mut().mode_stack.toggle_agent_hud(),
        }
        self.state.shell_mut().sync_agent_hud();
        self.state.sync_scene();
        let active = self.state.shell().mode_stack.is_agent_hud_active();
        let raw_cards = AgentHudMode::collect_cards(self.state.wm());
        let selected_index = self
            .state
            .shell()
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
        let pending_approvals = self.state.shell().ai.approval_queue.pending_count();
        let focus_guard_active = self.state.shell().ai.focus_guard.enabled;
        let res = AgentHudResult {
            active,
            composition_mode: self.state.shell().mode_stack.active_mode_name().to_string(),
            card_count: cards.len(),
            selected_index,
            cards,
            pending_approvals,
            focus_guard_active,
        };
        self.state.push_ai_event(
            EventTopic::Mode,
            "mode.changed",
            json!({
                "composition_mode": res.composition_mode,
                "agent_hud_active": res.active,
                "card_count": res.card_count,
                "selected_index": res.selected_index,
                "pending_approvals": res.pending_approvals,
                "focus_guard_active": res.focus_guard_active,
            }),
        );
        res
    }

    fn next_rule_id(&mut self) -> String {
        self.state.shell_mut().semantic_rules.next_rule_id()
    }

    fn add_rule(&mut self, rule: SemanticRule) -> Result<SemanticRule, AiBackendError> {
        self.state
            .shell_mut()
            .semantic_rules
            .add_rule(rule)
            .map_err(|e| AiBackendError::InvalidParams(e.to_string()))
    }

    fn remove_rule(&mut self, id: String) -> Result<SemanticRule, AiBackendError> {
        self.state
            .shell_mut()
            .semantic_rules
            .remove_rule(&id)
            .map_err(|e| match e {
                RuleError::NotFound(_) => AiBackendError::NotFound(e.to_string()),
                _ => AiBackendError::InvalidParams(e.to_string()),
            })
    }

    fn import_config(
        &mut self,
        bundle: AiStateBundle,
        replace: bool,
    ) -> Result<ConfigImportResult, AiBackendError> {
        let imported_profiles = self
            .state
            .shell_mut()
            .ai
            .profiles
            .import_profiles(bundle.profiles, replace)
            .map_err(|e| AiBackendError::InvalidParams(e.to_string()))?;
        let imported_rules = if replace {
            self.state
                .shell_mut()
                .semantic_rules
                .replace_all(bundle.rules)
        } else {
            self.state
                .shell_mut()
                .semantic_rules
                .merge_rules(bundle.rules)
        }
        .map_err(|e| AiBackendError::InvalidParams(e.to_string()))?;
        Ok(ConfigImportResult {
            replaced: replace,
            imported_profiles,
            imported_rules,
            total_profiles: self.state.shell().ai.profiles.len(),
            total_rules: self.state.shell().semantic_rules.len(),
        })
    }

    fn restore_timeline_keyframe(
        &mut self,
        seq: u64,
        actor: &str,
        dry_run: bool,
        preview: bool,
    ) -> Result<TimelineRestoreResult, AiBackendError> {
        let entry = self
            .state
            .shell()
            .ai
            .timeline
            .get(seq)
            .ok_or_else(|| AiBackendError::NotFound(TimelineError::NotFound(seq).to_string()))?
            .clone();
        if preview {
            let diff = self.state.wm().dry_run_restore_snapshot(&entry.snapshot);
            let label = format!("timeline:restore:{seq}");
            let actions = self.state.shell_mut().enter_layout_preview(
                LayoutPreviewMode::from_timeline_restore(label, seq, diff.clone()),
            );
            self.state.run_shell_actions(actions);
            return Ok(TimelineRestoreResult {
                keyframe: entry.keyframe,
                dry_run: false,
                preview: true,
                restored: false,
                checkpoint_id: None,
                composition_mode: Some(
                    self.state.shell().mode_stack.active_mode_name().to_string(),
                ),
                diff,
            });
        }
        if dry_run {
            let diff = self.state.wm().dry_run_restore_snapshot(&entry.snapshot);
            return Ok(TimelineRestoreResult {
                keyframe: entry.keyframe,
                dry_run: true,
                preview: false,
                restored: false,
                checkpoint_id: None,
                composition_mode: None,
                diff,
            });
        }
        let (keyframe, outcome) =
            super::modes::restore_timeline_keyframe_live(self.state, seq, actor)?;
        Ok(TimelineRestoreResult {
            keyframe,
            dry_run: false,
            preview: false,
            restored: true,
            checkpoint_id: outcome.checkpoint_id,
            composition_mode: None,
            diff: outcome.diff,
        })
    }

    fn scrub_timeline(
        &mut self,
        enabled: Option<bool>,
        seq: Option<u64>,
    ) -> Result<TimelineScrubResult, AiBackendError> {
        super::modes::toggle_timeline_scrub(self.state, enabled, seq)
    }

    fn toggle_command_palette(
        &mut self,
        enabled: Option<bool>,
        initial_query: Option<String>,
    ) -> CommandPaletteResult {
        super::modes::toggle_command_palette(self.state, enabled, initial_query)
    }

    fn overlay_state(&self) -> &OverlayState {
        self.state.shell().overlays()
    }

    fn set_callouts(
        &mut self,
        callouts: Vec<SpatialCallout>,
        replace: bool,
    ) -> Result<SetCalloutsResult, AiBackendError> {
        let single_win = if callouts.len() == 1 {
            Some(callouts[0].window_id)
        } else {
            None
        };
        self.state
            .shell_mut()
            .overlays_mut()
            .set_callouts(callouts, replace);
        self.state.sync_scene();
        let now = self.state.now_ms();
        let snap = build_overlay_snapshot(
            self.state.shell().overlays(),
            self.state.wm(),
            self.state.shell().overlay_node_count(),
            now,
        );
        let payload = json!({
            "active_count": snap.callouts.len(),
            "replace": replace,
            "projected_scene_nodes": snap.projected_scene_nodes,
        });
        if let Some(wid) = single_win {
            self.state.push_window_ai_event(
                EventTopic::Overlay,
                "overlay.callouts_updated",
                wid,
                payload,
            );
        } else {
            self.state
                .push_ai_event(EventTopic::Overlay, "overlay.callouts_updated", payload);
        }
        Ok(SetCalloutsResult {
            active_count: snap.callouts.len(),
            callouts: snap.callouts,
            projected_scene_nodes: snap.projected_scene_nodes,
        })
    }

    fn clear_callouts(
        &mut self,
        window_id: Option<WindowId>,
        ids: Option<Vec<String>>,
    ) -> Result<ClearCalloutsResult, AiBackendError> {
        let removed = self
            .state
            .shell_mut()
            .overlays_mut()
            .clear_callouts(window_id, ids.as_deref());
        self.state.sync_scene();
        let remaining = self.state.shell().overlays().callouts.len();
        let projected_scene_nodes = self.state.shell().overlay_node_count();
        let payload = json!({
            "removed": removed,
            "remaining": remaining,
            "projected_scene_nodes": projected_scene_nodes,
        });
        if let Some(wid) = window_id {
            self.state.push_window_ai_event(
                EventTopic::Overlay,
                "overlay.callouts_cleared",
                wid,
                payload,
            );
        } else {
            self.state
                .push_ai_event(EventTopic::Overlay, "overlay.callouts_cleared", payload);
        }
        Ok(ClearCalloutsResult {
            removed,
            remaining,
            projected_scene_nodes,
        })
    }

    fn list_overlays(&mut self) -> OverlaySnapshot {
        let now = self.state.now_ms();
        if self.state.shell_mut().overlays_mut().prune_expired(now) > 0 {
            self.state.sync_scene();
        }
        build_overlay_snapshot(
            self.state.shell().overlays(),
            self.state.wm(),
            self.state.shell().overlay_node_count(),
            now,
        )
    }

    fn set_spotlight(
        &mut self,
        spotlight: SpotlightConfig,
    ) -> Result<SetSpotlightResult, AiBackendError> {
        let single_win = if spotlight.focus_windows.len() == 1 && spotlight.focus_regions.is_empty()
        {
            Some(spotlight.focus_windows[0])
        } else {
            None
        };
        self.state
            .shell_mut()
            .overlays_mut()
            .set_spotlight(spotlight);
        self.state.sync_scene();
        let now = self.state.now_ms();
        let snap = build_overlay_snapshot(
            self.state.shell().overlays(),
            self.state.wm(),
            self.state.shell().overlay_node_count(),
            now,
        );
        let payload = json!({
            "enabled": snap.spotlight.enabled,
            "dim_opacity": snap.spotlight.dim_opacity,
            "focus_windows": snap.spotlight.focus_windows,
            "projected_scene_nodes": snap.projected_scene_nodes,
        });
        if let Some(wid) = single_win {
            self.state.push_window_ai_event(
                EventTopic::Overlay,
                "overlay.spotlight_updated",
                wid,
                payload,
            );
        } else {
            self.state
                .push_ai_event(EventTopic::Overlay, "overlay.spotlight_updated", payload);
        }
        Ok(SetSpotlightResult {
            spotlight: snap.spotlight,
            projected_focus_regions: snap.projected_focus_regions,
            projected_scene_nodes: snap.projected_scene_nodes,
        })
    }

    fn start_walkthrough(
        &mut self,
        guide: WalkthroughGuide,
    ) -> Result<WalkthroughResult, AiBackendError> {
        self.state
            .shell_mut()
            .overlays_mut()
            .start_walkthrough(guide)
            .map_err(AiBackendError::InvalidParams)?;
        self.state.sync_scene();
        let overlay = self.list_overlays();
        self.state.push_ai_event(
            EventTopic::Overlay,
            "overlay.walkthrough_started",
            json!({
                "walkthrough": overlay.walkthrough,
                "active_callouts": overlay.callouts.len(),
                "spotlight_enabled": overlay.spotlight.enabled,
            }),
        );
        Ok(WalkthroughResult {
            active: overlay.walkthrough.is_some(),
            changed: true,
            walkthrough: overlay.walkthrough.clone(),
            overlay,
        })
    }

    fn step_walkthrough(
        &mut self,
        direction: WalkthroughDirection,
        index: Option<usize>,
    ) -> Result<WalkthroughResult, AiBackendError> {
        let changed = match direction {
            WalkthroughDirection::Next => self
                .state
                .shell_mut()
                .overlays_mut()
                .step_walkthrough_next()
                .map_err(AiBackendError::NotFound)?,
            WalkthroughDirection::Prev => self
                .state
                .shell_mut()
                .overlays_mut()
                .step_walkthrough_prev()
                .map_err(AiBackendError::NotFound)?,
            WalkthroughDirection::Goto => {
                let idx = index.ok_or_else(|| {
                    AiBackendError::InvalidParams(
                        "step_walkthrough with direction `goto` requires `index`".into(),
                    )
                })?;
                self.state
                    .shell_mut()
                    .overlays_mut()
                    .step_walkthrough_goto(idx)
                    .map_err(AiBackendError::InvalidParams)?
            }
        };
        self.state.sync_scene();
        let overlay = self.list_overlays();
        self.state.push_ai_event(
            EventTopic::Overlay,
            "overlay.walkthrough_stepped",
            json!({
                "direction": direction.as_str(),
                "changed": changed,
                "walkthrough": overlay.walkthrough,
                "active_callouts": overlay.callouts.len(),
                "spotlight_enabled": overlay.spotlight.enabled,
            }),
        );
        Ok(WalkthroughResult {
            active: overlay.walkthrough.is_some(),
            changed,
            walkthrough: overlay.walkthrough.clone(),
            overlay,
        })
    }

    fn stop_walkthrough(&mut self) -> WalkthroughResult {
        let changed = self
            .state
            .shell_mut()
            .overlays_mut()
            .stop_walkthrough()
            .is_some();
        self.state.sync_scene();
        let overlay = self.list_overlays();
        self.state.push_ai_event(
            EventTopic::Overlay,
            "overlay.walkthrough_stopped",
            json!({
                "changed": changed,
                "projected_scene_nodes": overlay.projected_scene_nodes,
            }),
        );
        WalkthroughResult {
            active: false,
            changed,
            walkthrough: None,
            overlay,
        }
    }

    fn approval_queue(&self) -> &ApprovalQueue {
        &self.state.shell().ai.approval_queue
    }

    fn approval_queue_mut(&mut self) -> &mut ApprovalQueue {
        &mut self.state.shell_mut().ai.approval_queue
    }

    fn set_focus_guard(&mut self, params: SetFocusGuardParams) -> FocusGuardStatus {
        self.state.shell_mut().ai.focus_guard.enabled = params.enabled;
        if let Some(cd) = params.cooldown_ms {
            self.state.shell_mut().ai.focus_guard.cooldown_ms = cd;
        }
        if let Some(pfw) = params.protect_focused_window {
            self.state.shell_mut().ai.focus_guard.protect_focused_window = pfw;
        }
        if let Some(workspaces) = params.protected_workspaces {
            self.state
                .shell_mut()
                .ai
                .focus_guard
                .set_protected_workspaces(workspaces);
        }
        let status = self
            .state
            .shell()
            .ai
            .focus_guard
            .status(self.state.now_ms());
        self.state.shell_mut().sync_agent_hud();
        self.state.sync_scene();
        self.state.push_ai_event(
            EventTopic::Approval,
            "focus_guard.updated",
            json!({
                "enabled": status.enabled,
                "cooldown_ms": status.cooldown_ms,
                "protect_focused_window": status.protect_focused_window,
                "protected_workspaces": status.protected_workspaces,
                "in_cooldown": status.in_cooldown,
            }),
        );
        status
    }

    fn apply_approval_annotations(
        &mut self,
        windows: &[WindowId],
        agent_id: &str,
    ) -> BTreeMap<u64, AgentAnnotation> {
        let mut prev = BTreeMap::new();
        let mut all_events = Vec::new();
        for &win in windows {
            if let Some(existing) = self.state.wm().window_annotation(win).cloned() {
                let mut next = existing.clone();
                next.badge = Some("APPROVE".to_string());
                next.status = Some("needs_approval".to_string());
                next.owner = Some(agent_id.to_string());
                all_events.extend(self.state.wm_mut().annotate_window(win, next));
                prev.insert(win.raw(), existing);
            }
        }
        if !all_events.is_empty() {
            self.state.process_wm_events(all_events);
        }
        self.state.shell_mut().sync_agent_hud();
        self.state.sync_scene();
        prev
    }

    fn restore_approval_annotations(
        &mut self,
        previous: &BTreeMap<u64, AgentAnnotation>,
        exclude_id: &str,
    ) {
        let mut all_events = Vec::new();
        for (&wid, ann) in previous {
            if !self
                .state
                .shell()
                .ai
                .approval_queue
                .has_other_pending_for_window(wid, exclude_id)
                && self.state.wm().window_to_node.contains_key(&WindowId(wid))
            {
                all_events.extend(
                    self.state
                        .wm_mut()
                        .annotate_window(WindowId(wid), ann.clone()),
                );
            }
        }
        if !all_events.is_empty() {
            self.state.process_wm_events(all_events);
        }
        self.state.shell_mut().sync_agent_hud();
        self.state.sync_scene();
    }

    fn emit_approval_event(&mut self, kind: &str, req: &ApprovalRequest) {
        self.state.shell_mut().sync_agent_hud();
        self.state.sync_scene();
        let payload = json!({
            "approval_id": req.id,
            "agent_id": req.agent_id,
            "token_id": req.token_id,
            "method": req.method,
            "summary": req.summary,
            "status": req.status.as_str(),
            "target_workspace": req.target_workspace,
            "target_windows": req.target_windows,
            "reason": req.reason,
            "resolved_by": req.resolved_by,
            "pending_approvals": self.state.shell().ai.approval_queue.pending_count(),
        });
        if let Some(&first_win) = req.target_windows.first() {
            self.state.push_window_ai_event(
                EventTopic::Approval,
                kind,
                WindowId(first_win),
                payload,
            );
        } else {
            self.state
                .push_ai_event(EventTopic::Approval, kind, payload);
        }
    }

    fn handoff_store(&self) -> &AgentHandoffStore {
        &self.state.shell().ai.handoff_store
    }

    fn handoff_store_mut(&mut self) -> &mut AgentHandoffStore {
        &mut self.state.shell_mut().ai.handoff_store
    }

    fn emit_handoff_event(&mut self, kind: &str, packet: &HandoffPacket) {
        let payload = json!({
            "handoff_id": packet.id,
            "from_agent": packet.from_agent,
            "to_agent": packet.to_agent,
            "claimed_by": packet.claimed_by,
            "workspace": packet.workspace,
            "windows": packet.windows,
            "summary": packet.summary,
            "state": packet.state.as_str(),
            "resolution": packet.resolution,
            "open_handoffs": self.state.shell().ai.handoff_store.open_count(),
            "claimed_handoffs": self.state.shell().ai.handoff_store.claimed_count(),
        });
        self.state.push_workspace_ai_event(
            EventTopic::Handoff,
            kind,
            packet.workspace.clone(),
            packet.windows.first().copied(),
            payload,
        );
    }
}

/// Dispatch an interactive [`crate::AgentHudMode`] approval (`a`) or rejection (`x`) locally
/// through the full `ai.approve_request` / `ai.reject_request` pipeline so it inherits undo
/// checkpoints, audit logging, tag cleanup, and live event emission.
pub fn dispatch_local_approval_action<E: AiEngine>(
    state: &mut E,
    approve: bool,
    workspace: Option<String>,
    window: Option<WindowId>,
) {
    let target_id = window
        .and_then(|w| {
            state
                .shell()
                .ai
                .approval_queue
                .latest_pending_for_window(w.raw())
        })
        .or_else(|| {
            workspace.as_deref().and_then(|ws| {
                state
                    .shell()
                    .ai
                    .approval_queue
                    .latest_pending_for_workspace(ws)
            })
        })
        .or_else(|| state.shell().ai.approval_queue.latest_pending())
        .map(|r| r.id.clone());

    let Some(id) = target_id else {
        return;
    };

    let (method, params) = if approve {
        ("ai.approve_request", json!({ "id": id }))
    } else {
        (
            "ai.reject_request",
            json!({ "id": id, "reason": "rejected from Agent HUD" }),
        )
    };
    let req = poise_ai::JsonRpcRequest {
        jsonrpc: poise_ai::JSONRPC_VERSION.to_string(),
        id: Some(json!(0)),
        method: method.to_string(),
        params,
    };
    let mut session = SessionIdentity::local_admin(0, state.now_ms());
    let mut adapter = PoiseAiAdapter { state };
    let outcome = dispatch_session_rpc_with_identity(&req, &mut session, &mut adapter);
    if let SessionRpcOutcome::Reply(resp) = outcome
        && let Some(err) = resp.error
    {
        warn!(
            method,
            code = err.code,
            "agent HUD approval action failed: {}",
            err.message
        );
    }
}

/// Dispatch an interactive [`crate::CommandPaletteMode`] intent locally through the full
/// `ai.compile_intent` pipeline so it inherits audit logging, undo checkpoints, timeline keyframes,
/// provenance pulses, and telemetry counters.
pub fn dispatch_local_palette_intent<E: AiEngine>(state: &mut E, query: &str) {
    let req = poise_ai::JsonRpcRequest {
        jsonrpc: poise_ai::JSONRPC_VERSION.to_string(),
        id: Some(json!(0)),
        method: "ai.compile_intent".to_string(),
        params: json!({
            "text": query,
            "execute": true,
        }),
    };
    let mut session = SessionIdentity::local_admin(0, state.now_ms());
    let mut adapter = PoiseAiAdapter { state };
    let outcome = dispatch_session_rpc_with_identity(&req, &mut session, &mut adapter);
    if let SessionRpcOutcome::Reply(resp) = outcome
        && let Some(err) = resp.error
    {
        warn!(
            query,
            code = err.code,
            "command palette intent failed: {}",
            err.message
        );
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
pub fn poll_ai_ipc<D: 'static, E: AiEngine>(ai_server: &mut AiIpcServer<D>, state: &mut E) {
    ai_server.flush_pending_writes(state);
    // 1. Flush events and visual-commit dirty windows generated prior to this poll (Wayland
    //    client commits, Sway IPC) to existing subscribers and armed waiters before processing
    //    new subscriptions or waits. Visual changes behind a lock screen wait for the unlock.
    if !state.shell().ai.queued_ai_events.is_empty() {
        let pre_events = std::mem::take(&mut state.shell_mut().ai.queued_ai_events);
        ai_server.broadcast_events(&pre_events, state);
    }
    if !state.shell().ai.visually_dirty_windows.is_empty() && !state.is_session_locked() {
        let dirty = std::mem::take(&mut state.shell_mut().ai.visually_dirty_windows);
        ai_server.notify_visual_changes(&dirty, state);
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
                SessionRpcOutcome::ArmVisualWait {
                    id,
                    window_id,
                    since_hash,
                    min_change_ratio,
                    tile_size,
                    timeout_ms,
                } => {
                    if let Err(err) = state.refuse_while_locked("window capture") {
                        let err = AiBackendError::SessionLocked(err);
                        let resp = JsonRpcResponse::err(id, err.rpc_code(), err.to_string());
                        if !write_rpc_response(&mut client, &resp) {
                            keep_alive = false;
                            break;
                        }
                        continue;
                    }
                    let (baseline_frame, baseline_hash) = match state.capture_window_rgba(window_id)
                    {
                        Ok((f, _)) => {
                            let h = compute_dhash64(f.width, f.height, &f.data);
                            (Some(RgbaBuffer::new(f.width, f.height, f.data)), Some(h))
                        }
                        Err(_) => (None, None),
                    };
                    client.pending_visual_waits.push(PendingVisualWait {
                        id,
                        window_id,
                        baseline_frame,
                        baseline_hash,
                        since_hash,
                        min_change_ratio,
                        tile_size,
                        deadline: Instant::now() + Duration::from_millis(timeout_ms),
                    });
                }
            }
        }
        if keep_alive {
            ai_server.return_client(client);
        } else {
            let sid = client.session.session_id;
            ai_server.drop_client(client);
            state
                .shell_mut()
                .ai
                .session_registry
                .unregister_session(sid);
            state
                .shell_mut()
                .ai
                .session_last_frames
                .retain(|&(s, _), _| s != sid);
        }
    }

    // 3. Flush events generated by AI RPC mutations themselves (annotations, workspace ops, peek).
    if !state.shell().ai.queued_ai_events.is_empty() {
        let post_events = std::mem::take(&mut state.shell_mut().ai.queued_ai_events);
        ai_server.broadcast_events(&post_events, state);
    }
    if !state.shell().ai.visually_dirty_windows.is_empty() && !state.is_session_locked() {
        let dirty = std::mem::take(&mut state.shell_mut().ai.visually_dirty_windows);
        ai_server.notify_visual_changes(&dirty, state);
    }

    // 4. Expire any server-side wait triggers that passed their timeout deadline.
    ai_server.expire_waits(state);
}

#[cfg(test)]
mod non_blocking_tests {
    use super::*;

    #[test]
    fn non_blocking_ai_write_line_queues_under_backpressure_and_drains() {
        let (server_stream, mut peer_stream) = UnixStream::pair().expect("unix stream pair");
        let mut reg = AgentSessionRegistry::new();
        let session = reg.register_session(0);
        let mut client = AiIpcClient::new(server_stream, session);

        let line = "A".repeat(64 * 1024);
        let mut count = 0usize;
        let started = Instant::now();
        while !client.has_pending_writes() && count < 128 {
            client
                .write_line(&line)
                .expect("write_line must not block on WouldBlock");
            count += 1;
        }
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "write_line stalled: {:?}",
            started.elapsed()
        );
        assert!(client.has_pending_writes());

        let expected = count * (line.len() + 1);
        peer_stream.set_nonblocking(true).unwrap();
        let mut got = 0usize;
        let mut buf = [0u8; 32 * 1024];
        for _ in 0..2048 {
            loop {
                match peer_stream.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => got += n,
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(err) => panic!("peer read failed: {err}"),
                }
            }
            if client.has_pending_writes() {
                client.flush_writes().expect("flush queued ai ipc bytes");
            }
            if got == expected && !client.has_pending_writes() {
                break;
            }
        }
        assert!(!client.has_pending_writes());
        assert_eq!(got, expected);
    }
}
