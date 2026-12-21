//! The AI runtime state the shell keeps ([`AiRuntimeBridge`]) and the telemetry collector
//! ([`TelemetryBridge`]). The engine counts frames and scene syncs itself (`poise-backend`'s
//! `counters`) and hands each frame's time here.

use std::collections::{BTreeMap, BTreeSet};

use poise_ai::{
    AgentHandoffStore, AgentSessionRegistry, AiEvent, ApprovalQueue, AuditJournal, EventTopic,
    FocusGuard, ProfileStore, RgbaBuffer, TelemetryCollector, TimelineRecorder, translate_wm_event,
};
use poise_wm::{WindowId, WmEvent, WmState};

/// The agents' frame and control-plane telemetry.
#[derive(Debug, Default)]
pub struct TelemetryBridge {
    pub inner: TelemetryCollector,
}

impl TelemetryBridge {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn record_frame(&mut self, frame_us: u64, direct_scanout: bool) {
        self.inner.record_frame(frame_us, direct_scanout);
    }

    #[inline]
    pub fn as_collector(&self) -> &TelemetryCollector {
        &self.inner
    }

    #[inline]
    pub fn as_collector_mut(&mut self) -> &mut TelemetryCollector {
        &mut self.inner
    }
}

/// The AI runtime state of the shell.
pub struct AiRuntimeBridge {
    /// Live AI-plane event stream queued for `POISE_AI_SOCK` subscribers and wait triggers.
    pub queued_ai_events: Vec<AiEvent>,
    pub next_ai_event_seq: u64,
    /// Multi-agent scoped capability token and active session registry (`POISE_AI_SOCK`).
    pub session_registry: AgentSessionRegistry,
    /// Bounded ring-buffer audit journal recording every AI control-plane RPC.
    pub audit_journal: AuditJournal,
    /// Bounded deterministic time-travel session timeline capturing restorable keyframes.
    pub timeline: TimelineRecorder,
    /// Compositor-native human-in-the-loop approval queue for gated AI RPCs.
    pub approval_queue: ApprovalQueue,
    /// Bounded multi-agent handoff packet store (`ai.create_handoff` / `claim` / `complete`).
    pub handoff_store: AgentHandoffStore,
    /// Active AI session `agent_id` attributed to WM transitions triggered inside an AI RPC.
    pub active_ai_actor: Option<String>,
    /// Per-(session_id, window_id) last captured RGBA8 framebuffer used by `ai.capture_window_diff`.
    pub session_last_frames: BTreeMap<(u64, WindowId), RgbaBuffer>,
    /// Windows that committed a new buffer since the last AI visual-change notification pass
    /// (drives zero-polling `ai.wait_for_visual_change` triggers inside the commit loop).
    pub visually_dirty_windows: BTreeSet<WindowId>,
    /// Named semantic desktop context profiles (built-in + user-saved).
    pub profiles: ProfileStore,
    /// Human-Priority Focus Guard protecting active human interactions from AI disruption.
    pub focus_guard: FocusGuard,
}

impl Default for AiRuntimeBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl AiRuntimeBridge {
    #[must_use]
    pub fn new() -> Self {
        Self {
            queued_ai_events: Vec::new(),
            next_ai_event_seq: 1,
            session_registry: AgentSessionRegistry::new(),
            audit_journal: AuditJournal::default(),
            timeline: TimelineRecorder::default(),
            approval_queue: ApprovalQueue::default(),
            handoff_store: AgentHandoffStore::default(),
            active_ai_actor: None,
            session_last_frames: BTreeMap::new(),
            visually_dirty_windows: BTreeSet::new(),
            profiles: ProfileStore::with_builtins(),
            focus_guard: FocusGuard::default(),
        }
    }

    #[inline]
    pub fn record_human_input(&mut self, now_ms: u64) {
        self.focus_guard.record_human_input(now_ms);
    }

    #[inline]
    pub fn mark_window_visually_dirty(&mut self, window: WindowId) {
        self.visually_dirty_windows.insert(window);
    }

    #[inline]
    pub fn on_window_closed(&mut self, window: WindowId) {
        self.session_last_frames.retain(|&(_, w), _| w != window);
        self.visually_dirty_windows.remove(&window);
    }

    #[inline]
    #[must_use]
    pub fn has_pending_work(&self) -> bool {
        !self.queued_ai_events.is_empty() || !self.visually_dirty_windows.is_empty()
    }

    #[inline]
    #[must_use]
    pub fn pending_approvals(&self) -> usize {
        self.approval_queue.pending_count()
    }

    #[inline]
    #[must_use]
    pub const fn focus_guard_enabled(&self) -> bool {
        self.focus_guard.enabled
    }

    pub fn record_initial_timeline(&mut self, ts: u64, wm: &WmState) {
        self.timeline.record(ts, "session:init", "system", wm);
    }

    pub fn translate_wm_event(&mut self, ev: &WmEvent, wm: &WmState, now_ms: u64) {
        if let Some(ai_ev) = translate_wm_event(ev, wm, &mut self.next_ai_event_seq, now_ms) {
            self.queued_ai_events.push(ai_ev);
        }
    }

    pub fn record_timeline_from_events(&mut self, events: &[WmEvent], wm: &WmState, now_ms: u64) {
        let mut label: Option<String> = None;
        let mut priority: u8 = 0;

        for ev in events {
            let candidate = match ev {
                WmEvent::TransactionCommitted { label: lbl, .. } => Some((10, lbl.clone())),
                WmEvent::HistoryRestored {
                    label: lbl,
                    is_redo,
                } => Some((
                    9,
                    if *is_redo {
                        format!("redo:{lbl}")
                    } else {
                        format!("undo:{lbl}")
                    },
                )),
                WmEvent::WindowOpened { window, .. } => {
                    Some((8, format!("window:open:{}", window.raw())))
                }
                WmEvent::WindowClosed { window, .. } => {
                    Some((7, format!("window:close:{}", window.raw())))
                }
                WmEvent::WorkspaceCreated { name, .. } => {
                    Some((6, format!("workspace:create:{name}")))
                }
                WmEvent::WorkspaceDestroyed { name, .. } => {
                    Some((2, format!("workspace:destroy:{name}")))
                }
                WmEvent::WorkspaceRenamed { name, .. } => {
                    Some((6, format!("workspace:rename:{name}")))
                }
                WmEvent::WorkspaceMoved { name, .. } => Some((6, format!("workspace:move:{name}"))),
                WmEvent::WindowMoved { window, .. } => {
                    Some((5, format!("window:move:{}", window.raw())))
                }
                WmEvent::LayoutChanged { .. } => Some((4, "layout:change".to_string())),
                WmEvent::WorkspaceChanged { name, .. } => {
                    Some((3, format!("workspace:focus:{name}")))
                }
                _ => None,
            };
            if let Some((prio, lbl)) = candidate
                && prio > priority
            {
                priority = prio;
                label = Some(lbl);
            }
        }

        if let Some(lbl) = label {
            let actor = self
                .active_ai_actor
                .clone()
                .unwrap_or_else(|| "human".to_string());
            self.timeline.record_if_changed(now_ms, lbl, actor, wm);
        }
    }

    /// Queue an event for the agents' event stream.
    pub fn push_event(
        &mut self,
        now_ms: u64,
        topic: EventTopic,
        kind: impl Into<String>,
        payload: serde_json::Value,
    ) {
        let seq = self.next_ai_event_seq;
        self.next_ai_event_seq += 1;
        self.queued_ai_events.push(AiEvent {
            seq,
            timestamp_ms: now_ms,
            topic,
            kind: kind.into(),
            window_id: None,
            app_id: None,
            title: None,
            workspace: None,
            annotation_status: None,
            payload,
        });
    }

    /// Queue a workspace-scoped event (optionally enriched with a window), so the socket only
    /// sends it to sessions that may see the workspace.
    #[allow(clippy::too_many_arguments)]
    pub fn push_workspace_event(
        &mut self,
        wm: &WmState,
        now_ms: u64,
        topic: EventTopic,
        kind: impl Into<String>,
        workspace: String,
        window: Option<WindowId>,
        payload: serde_json::Value,
    ) {
        let seq = self.next_ai_event_seq;
        self.next_ai_event_seq += 1;
        let (window_id, app_id, title, annotation_status) = match window {
            Some(win) => {
                let meta = wm
                    .window_to_node
                    .get(&win)
                    .and_then(|nid| wm.containers.get(nid))
                    .and_then(|c| c.as_leaf());
                (
                    Some(win.raw()),
                    meta.map(|m| m.app_id.clone()),
                    meta.map(|m| m.title.clone()),
                    meta.and_then(|m| m.annotation.status.clone()),
                )
            }
            None => (None, None, None, None),
        };
        self.queued_ai_events.push(AiEvent {
            seq,
            timestamp_ms: now_ms,
            topic,
            kind: kind.into(),
            window_id,
            app_id,
            title,
            workspace: Some(workspace),
            annotation_status,
            payload,
        });
    }

    /// Queue a window-scoped event, enriched with the window's metadata and workspace, so the
    /// socket only sends it to sessions that may see the workspace.
    pub fn push_window_event(
        &mut self,
        wm: &WmState,
        now_ms: u64,
        topic: EventTopic,
        kind: impl Into<String>,
        window: WindowId,
        payload: serde_json::Value,
    ) {
        let seq = self.next_ai_event_seq;
        self.next_ai_event_seq += 1;
        let (app_id, title, workspace, annotation_status) = wm
            .window_to_node
            .get(&window)
            .and_then(|nid| wm.containers.get(nid))
            .map(|container| {
                let ws_name = wm
                    .workspaces
                    .get(&container.workspace)
                    .map(|w| w.name.clone());
                match container.as_leaf() {
                    Some(meta) => (
                        Some(meta.app_id.clone()),
                        Some(meta.title.clone()),
                        ws_name,
                        meta.annotation.status.clone(),
                    ),
                    None => (None, None, ws_name, None),
                }
            })
            .unwrap_or((None, None, None, None));

        self.queued_ai_events.push(AiEvent {
            seq,
            timestamp_ms: now_ms,
            topic,
            kind: kind.into(),
            window_id: Some(window.raw()),
            app_id,
            title,
            workspace,
            annotation_status,
            payload,
        });
    }

    /// The names of the saved profiles, for the command palette's suggestions.
    pub fn profile_names(&self) -> Vec<String> {
        self.profiles
            .list()
            .into_iter()
            .map(|p| p.name.clone())
            .collect()
    }
}
