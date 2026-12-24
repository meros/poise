//! The AI runtime state the shell keeps ([`AiRuntimeBridge`]).

use std::collections::{BTreeMap, BTreeSet};

use poise_ai::{
    AgentSessionRegistry, AiEvent, ApprovalQueue, AuditJournal, EventTopic, FocusGuard, RgbaBuffer,
    translate_wm_event,
};
use poise_wm::{WindowId, WmEvent, WmState};

/// The AI runtime state of the shell.
pub struct AiRuntimeBridge {
    /// Live AI-plane event stream queued for `POISE_AI_SOCK` subscribers and wait triggers.
    pub queued_ai_events: Vec<AiEvent>,
    pub next_ai_event_seq: u64,
    /// Multi-agent scoped capability token and active session registry (`POISE_AI_SOCK`).
    pub session_registry: AgentSessionRegistry,
    /// Bounded ring-buffer audit journal recording every AI control-plane RPC.
    pub audit_journal: AuditJournal,
    /// Compositor-native human-in-the-loop approval queue for gated AI RPCs.
    pub approval_queue: ApprovalQueue,
    /// Per-(session_id, window_id) last captured RGBA8 framebuffer used by `ai.capture_window_diff`.
    pub session_last_frames: BTreeMap<(u64, WindowId), RgbaBuffer>,
    /// Windows that committed a new buffer since the last AI visual-change notification pass
    /// (drives zero-polling `ai.wait_for_visual_change` triggers inside the commit loop).
    pub visually_dirty_windows: BTreeSet<WindowId>,
    /// The request on the screen, for the keys that answer it.
    pub(crate) prompts: super::prompt::Prompts,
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
            approval_queue: ApprovalQueue::default(),
            session_last_frames: BTreeMap::new(),
            visually_dirty_windows: BTreeSet::new(),
            prompts: super::prompt::Prompts::default(),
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

    pub fn translate_wm_event(&mut self, ev: &WmEvent, wm: &WmState, now_ms: u64) {
        if let Some(ai_ev) = translate_wm_event(ev, wm, &mut self.next_ai_event_seq, now_ms) {
            self.queued_ai_events.push(ai_ev);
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
}
