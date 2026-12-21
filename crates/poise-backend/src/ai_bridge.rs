//! Cohesive AI control-plane runtime bridge for `PoiseState`.
//!
//! When the default-on `ai` Cargo feature is enabled, [`AiRuntimeBridge`] owns all AI control-plane
//! state (scoped sessions, audit journal, time-travel timeline, approval queue, handoff packets,
//! visual-diff caches, profiles, semantic auto-routing rules, and Human-Priority Focus Guard) and
//! [`TelemetryBridge`] wraps `poise_ai::TelemetryCollector`.
//!
//! When compiled with `--no-default-features`, both types collapse to zero-sized no-op stubs so
//! core WM / scene / renderer iteration never compiles `poise-ai`.

#[cfg(feature = "ai")]
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering;

#[cfg(feature = "ai")]
pub use poise_ai::EventTopic;
#[cfg(feature = "ai")]
use poise_ai::{
    AgentHandoffStore, AgentSessionRegistry, AiBackendError, AiEvent, ApprovalQueue, AuditJournal,
    CommandPaletteResult, FocusGuard, IntentAction, PaneConstraint, PaneRole, ProfileStore,
    RgbaBuffer, RuntimeDesktopInfo, SemanticRuleEngine, TelemetryCollector, TimelineError,
    TimelineKeyframe, TimelineRecorder, TimelineScrubResult, WorkspaceRecipe,
    build_semantic_snapshot, compile_intent_with_profiles, compile_recipe, dry_run_solved_layout,
    solve_spatial_constraints, translate_wm_event,
};
use poise_input::{CommandPaletteMode, PaletteSuggestion};
#[cfg(feature = "ai")]
use poise_input::{TimelineScrubKeyframe, TimelineScrubMode};
#[cfg(feature = "ai")]
use poise_shell::WindowChanges;
use poise_shell::{Event, World};
use poise_wm::{LayoutDiff, TransactionOutcome, WindowId, WmEvent, WmState};
#[cfg(feature = "ai")]
use serde_json::json;

use crate::counters::{FRAMES, SCENE_SYNCS};
use crate::state::PoiseState;

/// Zero-cost stub of `poise_ai::EventTopic` when the `ai` Cargo feature is disabled.
#[cfg(not(feature = "ai"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventTopic {
    Window,
    Workspace,
    Focus,
    Output,
    Layer,
    Layout,
    Mode,
    Annotation,
    Transaction,
    History,
    Approval,
    Handoff,
    All,
}

/// Frame and AI control-plane telemetry bridge (`TelemetryCollector` when `ai` is enabled,
/// zero-sized no-op when disabled).
#[cfg(feature = "ai")]
#[derive(Debug, Default)]
pub struct TelemetryBridge {
    pub inner: TelemetryCollector,
}

#[cfg(feature = "ai")]
impl TelemetryBridge {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn record_frame(&mut self, frame_us: u64, direct_scanout: bool) {
        FRAMES.fetch_add(1, Ordering::Relaxed);
        self.inner.record_frame(frame_us, direct_scanout);
    }

    #[inline]
    pub fn record_scene_sync(&self) {
        SCENE_SYNCS.fetch_add(1, Ordering::Relaxed);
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

/// Zero-sized telemetry stub when the `ai` Cargo feature is disabled.
#[cfg(not(feature = "ai"))]
#[derive(Debug, Default)]
pub struct TelemetryBridge;

#[cfg(not(feature = "ai"))]
impl TelemetryBridge {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    #[inline]
    pub fn record_frame(&mut self, _frame_us: u64, _direct_scanout: bool) {
        FRAMES.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn record_scene_sync(&self) {
        SCENE_SYNCS.fetch_add(1, Ordering::Relaxed);
    }
}

/// Cohesive AI runtime state owned by `PoiseState` when the `ai` feature is enabled.
#[cfg(feature = "ai")]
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
    /// Pure-Rust semantic auto-routing & focus-isolation rule engine.
    pub semantic_rules: SemanticRuleEngine,
    /// Human-Priority Focus Guard protecting active human interactions from AI disruption.
    pub focus_guard: FocusGuard,
}

#[cfg(feature = "ai")]
impl Default for AiRuntimeBridge {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(feature = "ai")]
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
            semantic_rules: SemanticRuleEngine::new(),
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

    /// One event of the engine, for the semantic rules and then the WM: rules route a new window
    /// and run again when its title or app id changes.
    pub fn event(&mut self, wm: &mut WmState, world: &World, event: &Event) -> Vec<WmEvent> {
        match event {
            Event::WindowOpened { window } => self.semantic_rules.window_opened(wm, world, *window),
            Event::WindowChanged { window, changes } if changes.title || changes.app_id => {
                let info = world.window(*window);
                let mut events = self.semantic_rules.update_window_metadata(
                    wm,
                    *window,
                    info.filter(|_| changes.title).map(|w| w.title.clone()),
                    info.filter(|_| changes.app_id).map(|w| w.app_id.clone()),
                );
                let rest = WindowChanges {
                    title: false,
                    app_id: false,
                    ..*changes
                };
                events.extend(wm.event(
                    world,
                    &Event::WindowChanged {
                        window: *window,
                        changes: rest,
                    },
                ));
                events
            }
            Event::WindowClosed { window, .. } => {
                self.on_window_closed(*window);
                wm.event(world, event)
            }
            _ => wm.event(world, event),
        }
    }
}

/// Zero-sized AI runtime stub when the `ai` Cargo feature is disabled.
#[cfg(not(feature = "ai"))]
#[derive(Debug, Default)]
pub struct AiRuntimeBridge;

#[cfg(not(feature = "ai"))]
impl AiRuntimeBridge {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    #[inline]
    pub fn record_human_input(&mut self, _now_ms: u64) {}

    #[inline]
    pub fn mark_window_visually_dirty(&mut self, _window: WindowId) {}

    #[inline]
    pub fn on_window_closed(&mut self, _window: WindowId) {}

    #[inline]
    #[must_use]
    pub const fn has_pending_work(&self) -> bool {
        false
    }

    #[inline]
    #[must_use]
    pub const fn pending_approvals(&self) -> usize {
        0
    }

    #[inline]
    #[must_use]
    pub const fn focus_guard_enabled(&self) -> bool {
        false
    }

    #[inline]
    pub fn record_initial_timeline(&mut self, _ts: u64, _wm: &WmState) {}

    #[inline]
    pub fn translate_wm_event(&mut self, _ev: &WmEvent, _wm: &WmState, _now_ms: u64) {}

    #[inline]
    pub fn record_timeline_from_events(
        &mut self,
        _events: &[WmEvent],
        _wm: &WmState,
        _now_ms: u64,
    ) {
    }

    #[inline]
    pub fn event(&mut self, wm: &mut WmState, world: &World, event: &Event) -> Vec<WmEvent> {
        wm.event(world, event)
    }
}

impl PoiseState {
    /// Emit a structured runtime AI event onto the live `POISE_AI_SOCK` notification queue
    /// (zero-cost no-op when the `ai` feature is disabled).
    #[cfg(feature = "ai")]
    pub fn push_ai_event(
        &mut self,
        topic: EventTopic,
        kind: impl Into<String>,
        payload: serde_json::Value,
    ) {
        let seq = self.ai.next_ai_event_seq;
        self.ai.next_ai_event_seq += 1;
        let timestamp_ms = self.now_ms();
        self.ai.queued_ai_events.push(AiEvent {
            seq,
            timestamp_ms,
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

    /// Zero-cost no-op when the `ai` feature is disabled.
    #[cfg(not(feature = "ai"))]
    #[inline]
    pub fn push_ai_event(
        &mut self,
        _topic: EventTopic,
        _kind: impl Into<String>,
        _payload: serde_json::Value,
    ) {
    }

    /// Emit a workspace-scoped structured [`AiEvent`] (optionally enriched with a window) so
    /// `AiIpcServer::broadcast_events` enforces workspace sandbox scoping.
    #[cfg(feature = "ai")]
    pub fn push_workspace_ai_event(
        &mut self,
        topic: EventTopic,
        kind: impl Into<String>,
        workspace: String,
        window: Option<WindowId>,
        payload: serde_json::Value,
    ) {
        let seq = self.ai.next_ai_event_seq;
        self.ai.next_ai_event_seq += 1;
        let timestamp_ms = self.now_ms();
        let (window_id, app_id, title, annotation_status) = match window {
            Some(win) => {
                let meta = self
                    .wm
                    .window_to_node
                    .get(&win)
                    .and_then(|nid| self.wm.containers.get(nid))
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
        self.ai.queued_ai_events.push(AiEvent {
            seq,
            timestamp_ms,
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

    /// Emit a window-scoped structured [`AiEvent`] enriched with window metadata and workspace name
    /// so `AiIpcServer::broadcast_events` enforces workspace sandbox scoping.
    #[cfg(feature = "ai")]
    pub fn push_window_ai_event(
        &mut self,
        topic: EventTopic,
        kind: impl Into<String>,
        window: WindowId,
        payload: serde_json::Value,
    ) {
        let seq = self.ai.next_ai_event_seq;
        self.ai.next_ai_event_seq += 1;
        let timestamp_ms = self.now_ms();
        let (app_id, title, workspace, annotation_status) = self
            .wm
            .window_to_node
            .get(&window)
            .and_then(|nid| self.wm.containers.get(nid))
            .map(|container| {
                let ws_name = self
                    .wm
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

        self.ai.queued_ai_events.push(AiEvent {
            seq,
            timestamp_ms,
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

    /// Restore a historical timeline keyframe atomically onto `self.wm`, recording an undo
    /// checkpoint and emitting downstream Wayland configures + AI events.
    #[cfg(feature = "ai")]
    pub fn restore_timeline_keyframe_live(
        &mut self,
        seq: u64,
        actor: &str,
    ) -> Result<(TimelineKeyframe, TransactionOutcome), AiBackendError> {
        let entry = self
            .ai
            .timeline
            .get(seq)
            .ok_or_else(|| AiBackendError::NotFound(TimelineError::NotFound(seq).to_string()))?
            .clone();
        let label = format!("timeline:restore:{seq}");
        let outcome = self
            .wm
            .restore_snapshot_with_undo(entry.snapshot, label.clone());
        self.trigger_arrange_provenance(&outcome.diff, &[]);
        let prev_actor = self.ai.active_ai_actor.replace(actor.to_string());
        self.process_wm_events(outcome.events.clone());
        self.ai.active_ai_actor = prev_actor;
        Ok((entry.keyframe, outcome))
    }

    /// Internal helper used by `commit_layout_preview` and input actions to restore a timeline
    /// keyframe cleanly in both `ai` and `--no-default-features` builds.
    pub(crate) fn restore_timeline_keyframe_for_current_actor(
        &mut self,
        seq: u64,
    ) -> Result<TransactionOutcome, String> {
        #[cfg(feature = "ai")]
        {
            let actor = self
                .ai
                .active_ai_actor
                .clone()
                .unwrap_or_else(|| "human".to_string());
            self.restore_timeline_keyframe_live(seq, &actor)
                .map(|(_, out)| out)
                .map_err(|e| e.to_string())
        }
        #[cfg(not(feature = "ai"))]
        {
            let _ = seq;
            Err("timeline restore requires the `ai` Cargo feature".to_string())
        }
    }

    /// Toggle or enter/exit non-destructive Interactive Timeline Scrubbing Mode without mutating
    /// `poise-wm`.
    #[cfg(feature = "ai")]
    pub fn toggle_timeline_scrub(
        &mut self,
        enabled: Option<bool>,
        seq: Option<u64>,
    ) -> Result<TimelineScrubResult, AiBackendError> {
        let scrub_entries: Vec<TimelineScrubKeyframe> = self
            .ai
            .timeline
            .iter()
            .map(|e| TimelineScrubKeyframe {
                seq: e.keyframe.seq,
                timestamp_ms: e.keyframe.timestamp_ms,
                label: e.keyframe.label.clone(),
                actor: e.keyframe.actor.clone(),
                snapshot: e.snapshot.clone(),
            })
            .collect();
        let keyframes: Vec<TimelineKeyframe> = self
            .ai
            .timeline
            .iter()
            .map(|e| e.keyframe.clone())
            .collect();

        if let Some(target_seq) = seq
            && !keyframes.iter().any(|k| k.seq == target_seq)
        {
            return Err(AiBackendError::NotFound(
                TimelineError::NotFound(target_seq).to_string(),
            ));
        }

        let want_active = match enabled {
            Some(on) => on,
            None => seq.is_some() || !self.mode_stack.is_timeline_scrub_active(),
        };

        if want_active {
            let mode = TimelineScrubMode::new(scrub_entries, seq);
            self.mode_stack.enter_timeline_scrub(mode);
        } else {
            self.mode_stack.exit_timeline_scrub();
        }
        self.sync_scene(0.0);

        let active = self.mode_stack.is_timeline_scrub_active();
        let selected_index = self
            .mode_stack
            .active_timeline_scrub()
            .map_or(0, |m| m.selected_index)
            .min(keyframes.len().saturating_sub(1));
        let selected_keyframe = keyframes.get(selected_index).cloned();
        let res = TimelineScrubResult {
            active,
            composition_mode: self.mode_stack.active_mode_name().to_string(),
            keyframe_count: keyframes.len(),
            selected_index,
            selected_keyframe: selected_keyframe.clone(),
            keyframes,
        };
        self.push_ai_event(
            EventTopic::Mode,
            "mode.changed",
            json!({
                "composition_mode": res.composition_mode,
                "timeline_scrub_active": res.active,
                "keyframe_count": res.keyframe_count,
                "selected_index": res.selected_index,
                "selected_seq": selected_keyframe.map(|k| k.seq),
            }),
        );
        Ok(res)
    }

    pub(crate) fn toggle_timeline_scrub_action(&mut self) {
        #[cfg(feature = "ai")]
        {
            let _ = self.toggle_timeline_scrub(None, None);
        }
    }

    /// Build context-aware quick suggestion chips for [`CommandPaletteMode`] from live profiles,
    /// recipes, active offscreen agent workspaces, and built-in compositor modes.
    #[must_use]
    pub fn build_palette_suggestions(&self) -> Vec<PaletteSuggestion> {
        let mut list = Vec::new();
        #[cfg(feature = "ai")]
        for profile in self.ai.profiles.list() {
            if list.len() >= 3 {
                break;
            }
            list.push(PaletteSuggestion::new(
                profile.name.clone(),
                format!("apply profile {}", profile.name),
                "profile",
            ));
        }
        list.push(PaletteSuggestion::new(
            "side-by-side",
            "recipe side-by-side",
            "recipe",
        ));
        if let Some(agent_ws) = self.wm.workspaces.values().find(|ws| ws.kind.is_agent()) {
            list.push(PaletteSuggestion::new(
                format!("peek {}", agent_ws.name),
                format!("peek {}", agent_ws.name),
                "agent",
            ));
        } else {
            list.push(PaletteSuggestion::new("agent hud", "hud", "mode"));
        }
        list.push(PaletteSuggestion::new(
            "scrub timeline",
            "scrub timeline",
            "timeline",
        ));
        list
    }

    /// Purely compile `query` against the live desktop and compute a side-effect-free spatial
    /// [`LayoutDiff`] preview when `query` resolves to a spatial layout, profile, or recipe.
    #[must_use]
    pub fn compute_palette_spatial_preview(
        &self,
        query: &str,
    ) -> Option<(LayoutDiff, String, f32)> {
        #[cfg(not(feature = "ai"))]
        {
            let _ = query;
            None
        }
        #[cfg(feature = "ai")]
        {
            let trimmed = query.trim();
            if trimmed.is_empty() {
                return None;
            }
            let snap = build_semantic_snapshot(&self.wm, &RuntimeDesktopInfo::default());
            let profiles: Vec<String> = self
                .ai
                .profiles
                .list()
                .into_iter()
                .map(|p| p.name.clone())
                .collect();
            let compiled = compile_intent_with_profiles(trimmed, &snap, &profiles).ok()?;
            match compiled.plan {
                IntentAction::SolveLayout(spec) => {
                    let ws_name = spec.workspace.or_else(|| {
                        self.wm
                            .active_workspace_id()
                            .and_then(|id| self.wm.workspaces.get(&id))
                            .map(|w| w.name.clone())
                    })?;
                    let ws_id = self.wm.find_workspace_by_name(&ws_name)?;
                    let mut constraints = spec.constraints;
                    let explicit: BTreeSet<WindowId> =
                        constraints.iter().map(|c| c.window_id).collect();
                    let mut extras: Vec<WindowId> = self
                        .wm
                        .window_to_node
                        .iter()
                        .filter_map(|(&win, &nid)| {
                            let c = self.wm.containers.get(&nid)?;
                            if c.workspace != ws_id
                                || self.wm.is_scratchpad_hidden(nid)
                                || self.wm.is_floating(nid)
                            {
                                return None;
                            }
                            (!explicit.contains(&win)).then_some(win)
                        })
                        .collect();
                    extras.sort_by_key(|w| w.raw());
                    for win in extras {
                        constraints.push(PaneConstraint::new(win, PaneRole::Utility));
                    }
                    if constraints.is_empty() {
                        return None;
                    }
                    let bounds = self.wm.workspace_area(ws_id);
                    let solved = solve_spatial_constraints(bounds, self.wm.inner_gap, &constraints);
                    let diff = dry_run_solved_layout(&self.wm, &ws_name, &solved);
                    Some((diff, compiled.summary, compiled.confidence))
                }
                IntentAction::ApplyProfile { name, workspace } => {
                    let plan = self
                        .ai
                        .profiles
                        .compile_apply(&self.wm, &name, workspace.as_deref())
                        .ok()?;
                    let diff = self.wm.dry_run_transaction(&plan.commands);
                    Some((diff, compiled.summary, compiled.confidence))
                }
                IntentAction::ApplyRecipe {
                    recipe,
                    workspace,
                    target_window,
                } => {
                    let parsed = WorkspaceRecipe::parse(&recipe).ok()?;
                    let plan = compile_recipe(
                        &self.wm,
                        parsed,
                        workspace.as_deref(),
                        target_window.map(WindowId),
                    )
                    .ok()?;
                    let diff = self.wm.dry_run_transaction(&plan.commands);
                    Some((diff, compiled.summary, compiled.confidence))
                }
                _ => None,
            }
        }
    }

    /// Refresh the live spatial ghost layout preview attached to an active [`CommandPaletteMode`].
    pub fn refresh_command_palette_preview(&mut self) {
        let Some(query) = self
            .mode_stack
            .active_command_palette()
            .map(|p| p.query.clone())
        else {
            return;
        };
        let preview = self.compute_palette_spatial_preview(&query);
        if let Some(palette) = self.mode_stack.active_command_palette_mut() {
            match preview {
                Some((diff, summary, conf)) => {
                    palette.set_spatial_preview(Some(diff), Some(summary), Some(conf));
                }
                None => {
                    palette.set_spatial_preview(None, None, None);
                }
            }
        }
    }

    /// Toggle or enter/exit non-destructive native linear `F16` Liquid Glass Command Palette Mode.
    #[cfg(feature = "ai")]
    pub fn toggle_command_palette(
        &mut self,
        enabled: Option<bool>,
        initial_query: Option<String>,
    ) -> CommandPaletteResult {
        self.set_command_palette_mode(enabled, initial_query);

        let active = self.mode_stack.is_command_palette_active();
        let (query, suggestion_count, selected_index, has_spatial_preview, preview_summary) =
            if let Some(pal) = self.mode_stack.active_command_palette() {
                (
                    pal.query.clone(),
                    pal.suggestions.len(),
                    pal.selected_index,
                    pal.preview_diff.is_some(),
                    pal.preview_summary.clone(),
                )
            } else {
                (String::new(), 0, 0, false, None)
            };

        let res = CommandPaletteResult {
            active,
            composition_mode: self.mode_stack.active_mode_name().to_string(),
            query,
            suggestion_count,
            selected_index,
            has_spatial_preview,
            preview_summary,
        };
        self.push_ai_event(
            EventTopic::Mode,
            "mode.changed",
            json!({
                "composition_mode": res.composition_mode,
                "command_palette_active": res.active,
                "query": res.query,
                "has_spatial_preview": res.has_spatial_preview,
            }),
        );
        res
    }

    pub(crate) fn set_command_palette_mode(
        &mut self,
        enabled: Option<bool>,
        initial_query: Option<String>,
    ) {
        let want_active = match enabled {
            Some(on) => on,
            None => initial_query.is_some() || !self.mode_stack.is_command_palette_active(),
        };

        if want_active {
            let suggestions = self.build_palette_suggestions();
            let mut mode = CommandPaletteMode::new(suggestions);
            if let Some(q) = initial_query {
                mode = mode.with_query(q);
            }
            self.mode_stack.enter_command_palette(mode);
            self.refresh_command_palette_preview();
        } else {
            self.mode_stack.exit_command_palette();
        }
        self.sync_scene(0.0);
    }

    pub(crate) fn toggle_command_palette_action(&mut self) {
        #[cfg(feature = "ai")]
        {
            let _ = self.toggle_command_palette(None, None);
        }
        #[cfg(not(feature = "ai"))]
        {
            self.set_command_palette_mode(None, None);
        }
    }
}
