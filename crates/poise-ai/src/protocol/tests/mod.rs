mod advanced;
mod core;

use std::collections::BTreeMap;

use poise_math::Rect;
use poise_wm::{AgentAnnotation, LayoutDiff, WindowId, WmCommand, WmRollbackToken, WmState};

use super::dispatch::window_workspace_name;
use super::*;
use crate::approval::{ApprovalQueue, ApprovalRequest, SetFocusGuardParams};
use crate::audit::AuditJournal;
use crate::config_bundle::AiStateBundle;
use crate::focus_guard::{FocusGuard, FocusGuardStatus};
use crate::handoff::{AgentHandoffStore, HandoffPacket};
use crate::intent::CommandPaletteResult;
use crate::overlay::{
    ClearCalloutsResult, OverlaySnapshot, OverlayState, SetCalloutsResult, SetSpotlightResult,
    SpatialCallout, SpotlightConfig, WalkthroughDirection, WalkthroughGuide, WalkthroughResult,
    build_overlay_snapshot,
};
use crate::profile::{DesktopProfile, ProfileError, ProfileStore};
use crate::rules::{RuleError, SemanticRule, SemanticRuleEngine};
use crate::session::AgentSessionRegistry;
use crate::snapshot::{RuntimeDesktopInfo, SemanticDesktopSnapshot, build_semantic_snapshot};
use crate::telemetry::TelemetryCollector;
use crate::timeline::{
    TimelineError, TimelineRecorder, TimelineRestoreResult, TimelineScrubResult,
};
use crate::virtual_input::{VirtualInputCommand, VirtualInputResult};
use crate::vision::format_dhash64;

pub(super) struct MockBackend {
    pub(super) wm: WmState,
    pub(super) clock_ms: u64,
    pub(super) sessions: AgentSessionRegistry,
    pub(super) audit: AuditJournal,
    pub(super) timeline: TimelineRecorder,
    pub(super) telemetry: TelemetryCollector,
    pub(super) profiles: ProfileStore,
    pub(super) semantic_rules: SemanticRuleEngine,
    pub(super) focus_guard: FocusGuard,
    pub(super) overview: bool,
    pub(super) agent_hud: bool,
    pub(super) timeline_scrub: bool,
    pub(super) timeline_scrub_index: usize,
    pub(super) command_palette: bool,
    pub(super) command_palette_query: String,
    pub(super) pip: Option<WindowId>,
    pub(super) peek_workspace: Option<String>,
    pub(super) peek_style: Option<String>,
    pub(super) preview: Option<(String, Vec<WmCommand>, LayoutDiff)>,
    pub(super) preview_restore_seq: Option<u64>,
    pub(super) injected_inputs: Vec<(WindowId, VirtualInputCommand)>,
    pub(super) overlays: OverlayState,
    pub(super) approvals: ApprovalQueue,
    pub(super) approval_events: Vec<(String, ApprovalRequest)>,
    pub(super) handoffs: AgentHandoffStore,
    pub(super) handoff_events: Vec<(String, HandoffPacket)>,
}

impl MockBackend {
    pub(super) fn new() -> Self {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let _ = wm.open_window("editor", "nvim");
        let _ = wm.open_window("terminal", "foot");
        let mut timeline = TimelineRecorder::default();
        timeline.record(1_000, "session:init", "system", &wm);
        Self {
            wm,
            clock_ms: 1_000,
            sessions: AgentSessionRegistry::new(),
            audit: AuditJournal::default(),
            timeline,
            telemetry: TelemetryCollector::default(),
            profiles: ProfileStore::with_builtins(),
            semantic_rules: SemanticRuleEngine::new(),
            focus_guard: FocusGuard::default(),
            overview: false,
            agent_hud: false,
            timeline_scrub: false,
            timeline_scrub_index: 0,
            command_palette: false,
            command_palette_query: String::new(),
            pip: None,
            peek_workspace: None,
            peek_style: None,
            preview: None,
            preview_restore_seq: None,
            injected_inputs: Vec::new(),
            overlays: OverlayState::default(),
            approvals: ApprovalQueue::default(),
            approval_events: Vec::new(),
            handoffs: AgentHandoffStore::default(),
            handoff_events: Vec::new(),
        }
    }
}

impl AiControlBackend for MockBackend {
    fn wm(&self) -> &WmState {
        &self.wm
    }

    fn now_ms(&self) -> u64 {
        self.clock_ms
    }

    fn session_registry(&self) -> &AgentSessionRegistry {
        &self.sessions
    }

    fn session_registry_mut(&mut self) -> &mut AgentSessionRegistry {
        &mut self.sessions
    }

    fn audit_journal(&self) -> &AuditJournal {
        &self.audit
    }

    fn audit_journal_mut(&mut self) -> &mut AuditJournal {
        &mut self.audit
    }

    fn timeline(&self) -> &TimelineRecorder {
        &self.timeline
    }

    fn timeline_mut(&mut self) -> &mut TimelineRecorder {
        &mut self.timeline
    }

    fn telemetry(&self) -> &TelemetryCollector {
        &self.telemetry
    }

    fn telemetry_mut(&mut self) -> &mut TelemetryCollector {
        &mut self.telemetry
    }

    fn profiles(&self) -> &ProfileStore {
        &self.profiles
    }

    fn semantic_rules(&self) -> &SemanticRuleEngine {
        &self.semantic_rules
    }

    fn focus_guard(&self) -> &FocusGuard {
        &self.focus_guard
    }

    fn snapshot(&mut self) -> SemanticDesktopSnapshot {
        let info = RuntimeDesktopInfo {
            composition_mode: if self.overview {
                "overview".to_string()
            } else {
                "normal".to_string()
            },
            pip_window: self.pip,
            now_ms: self.clock_ms,
            pending_approvals: self.approvals.pending_count(),
            focus_guard: self.focus_guard.status(self.clock_ms),
            ..RuntimeDesktopInfo::default()
        };
        build_semantic_snapshot(&self.wm, &info)
    }

    fn capture_window(
        &mut self,
        window_id: WindowId,
        _max_width: Option<u32>,
    ) -> Result<WindowCaptureResult, AiBackendError> {
        if !self.wm.window_to_node.contains_key(&window_id) {
            return Err(AiBackendError::NotFound(format!(
                "window {} not found",
                window_id.raw()
            )));
        }
        Ok(WindowCaptureResult {
            window_id: window_id.raw(),
            width: 4,
            height: 4,
            original_width: 4,
            original_height: 4,
            mime_type: "image/png".to_string(),
            png_base64: crate::base64::encode(b"fake-png"),
            from_frozen_snapshot: false,
            dhash64: format_dhash64(0x0123_4567_89ab_cdef ^ window_id.raw()),
            unchanged: false,
        })
    }

    fn apply_transaction(
        &mut self,
        label: String,
        commands: Vec<WmCommand>,
    ) -> Result<TransactionResult, AiBackendError> {
        let out = self.wm.apply_transaction(label, commands);
        Ok(TransactionResult {
            label: out.label,
            dry_run: false,
            applied_commands: out.applied_commands,
            checkpoint_id: out.checkpoint_id,
            diff: out.diff,
            failures: out.failures.into_iter().map(Into::into).collect(),
        })
    }

    fn undo(&mut self) -> HistoryStepResult {
        match self.wm.undo() {
            Some(step) => HistoryStepResult {
                applied: true,
                action: "undo".to_string(),
                entry: Some(step.entry),
                diff: Some(step.diff),
                undo_depth: self.wm.history.undo_depth(),
                redo_depth: self.wm.history.redo_depth(),
            },
            None => HistoryStepResult {
                applied: false,
                action: "undo".to_string(),
                entry: None,
                diff: None,
                undo_depth: self.wm.history.undo_depth(),
                redo_depth: self.wm.history.redo_depth(),
            },
        }
    }

    fn redo(&mut self) -> HistoryStepResult {
        match self.wm.redo() {
            Some(step) => HistoryStepResult {
                applied: true,
                action: "redo".to_string(),
                entry: Some(step.entry),
                diff: Some(step.diff),
                undo_depth: self.wm.history.undo_depth(),
                redo_depth: self.wm.history.redo_depth(),
            },
            None => HistoryStepResult {
                applied: false,
                action: "redo".to_string(),
                entry: None,
                diff: None,
                undo_depth: self.wm.history.undo_depth(),
                redo_depth: self.wm.history.redo_depth(),
            },
        }
    }

    fn toggle_overview(&mut self, enabled: Option<bool>) -> ModeToggleResult {
        self.overview = enabled.unwrap_or(!self.overview);
        ModeToggleResult {
            composition_mode: if self.overview {
                "overview".to_string()
            } else {
                "normal".to_string()
            },
            overview_active: self.overview,
            pip_window: self.pip.map(WindowId::raw),
        }
    }

    fn toggle_pip(
        &mut self,
        window_id: Option<WindowId>,
    ) -> Result<ModeToggleResult, AiBackendError> {
        self.pip = match window_id {
            Some(w) => Some(w),
            None => {
                if self.pip.is_some() {
                    None
                } else {
                    self.wm.focused_window()
                }
            }
        };
        Ok(ModeToggleResult {
            composition_mode: if self.overview {
                "overview".to_string()
            } else {
                "normal".to_string()
            },
            overview_active: self.overview,
            pip_window: self.pip.map(WindowId::raw),
        })
    }

    fn peek_workspace(
        &mut self,
        workspace: Option<String>,
        style: Option<String>,
    ) -> Result<PeekWorkspaceResult, AiBackendError> {
        match workspace {
            Some(ws) => {
                if self.wm.find_workspace_by_name(&ws).is_none() {
                    return Err(AiBackendError::NotFound(format!(
                        "workspace `{ws}` not found"
                    )));
                }
                let resolved_style = style.unwrap_or_else(|| "pip".to_string());
                self.peek_workspace = Some(ws.clone());
                self.peek_style = Some(resolved_style.clone());
                Ok(PeekWorkspaceResult {
                    workspace: Some(ws),
                    style: Some(resolved_style),
                    active: true,
                    composition_mode: if self.overview {
                        "overview".to_string()
                    } else {
                        "normal".to_string()
                    },
                })
            }
            None => {
                self.peek_workspace = None;
                self.peek_style = None;
                Ok(PeekWorkspaceResult {
                    workspace: None,
                    style: None,
                    active: false,
                    composition_mode: if self.overview {
                        "overview".to_string()
                    } else {
                        "normal".to_string()
                    },
                })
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
        self.preview = Some((label.clone(), commands, diff.clone()));
        Ok(LayoutPreviewResult {
            active: true,
            label,
            composition_mode: "layout_preview".to_string(),
            command_count,
            diff,
        })
    }

    fn commit_preview(&mut self) -> Result<PreviewCommitResult, AiBackendError> {
        let Some((label, commands, _)) = self.preview.take() else {
            return Ok(PreviewCommitResult {
                committed: false,
                composition_mode: if self.overview {
                    "overview".to_string()
                } else {
                    "normal".to_string()
                },
                label: None,
                applied_commands: 0,
                checkpoint_id: None,
                diff: None,
            });
        };
        let out = self.wm.apply_transaction(label, commands);
        Ok(PreviewCommitResult {
            committed: true,
            composition_mode: if self.overview {
                "overview".to_string()
            } else {
                "normal".to_string()
            },
            label: Some(out.label),
            applied_commands: out.applied_commands,
            checkpoint_id: out.checkpoint_id,
            diff: Some(out.diff),
        })
    }

    fn cancel_preview(&mut self) -> PreviewCancelResult {
        let cancelled = self.preview.take();
        PreviewCancelResult {
            cancelled: cancelled.is_some(),
            composition_mode: if self.overview {
                "overview".to_string()
            } else {
                "normal".to_string()
            },
            label: cancelled.map(|(l, _, _)| l),
        }
    }

    fn inject_virtual_input(
        &mut self,
        window_id: WindowId,
        command: VirtualInputCommand,
    ) -> Result<VirtualInputResult, AiBackendError> {
        let ws = window_workspace_name(&self.wm, window_id);
        let method = command.method_name().to_string();
        let delivered_events = match &command {
            VirtualInputCommand::SendKey { .. } => 1,
            VirtualInputCommand::TypeText { strokes, .. } => strokes.len(),
            VirtualInputCommand::ClickWindow { .. } => 1,
            VirtualInputCommand::ScrollWindow { .. } => 1,
        };
        self.injected_inputs.push((window_id, command));
        Ok(VirtualInputResult {
            window_id: window_id.raw(),
            workspace: ws,
            method,
            delivered_events,
            target_resources: 1,
            focus_stolen: false,
        })
    }

    fn restore_rollback_token(&mut self, token: WmRollbackToken, label: String) {
        let _ = self.wm.restore_rollback_token(token, &label);
    }

    fn save_profile(
        &mut self,
        name: String,
        description: Option<String>,
        workspace: Option<String>,
    ) -> Result<DesktopProfile, AiBackendError> {
        let profile =
            ProfileStore::build_from_wm(&self.wm, name, description, workspace.as_deref())
                .map_err(|e| AiBackendError::InvalidParams(e.to_string()))?;
        self.profiles
            .save(profile)
            .map_err(|e| AiBackendError::InvalidParams(e.to_string()))
    }

    fn delete_profile(&mut self, name: String) -> Result<DesktopProfile, AiBackendError> {
        self.profiles.delete(&name).map_err(|e| match e {
            ProfileError::NotFound(_) => AiBackendError::NotFound(e.to_string()),
            _ => AiBackendError::InvalidParams(e.to_string()),
        })
    }

    fn toggle_agent_hud(&mut self, enabled: Option<bool>) -> AgentHudResult {
        self.agent_hud = enabled.unwrap_or(!self.agent_hud);
        AgentHudResult {
            active: self.agent_hud,
            composition_mode: if self.agent_hud {
                "agent_hud".to_string()
            } else {
                "normal".to_string()
            },
            card_count: 0,
            selected_index: 0,
            cards: Vec::new(),
            pending_approvals: self.approvals.pending_count(),
            focus_guard_active: self.focus_guard.enabled,
        }
    }

    fn next_rule_id(&mut self) -> String {
        self.semantic_rules.next_rule_id()
    }

    fn add_rule(&mut self, rule: SemanticRule) -> Result<SemanticRule, AiBackendError> {
        self.semantic_rules
            .add_rule(rule)
            .map_err(|e| AiBackendError::InvalidParams(e.to_string()))
    }

    fn remove_rule(&mut self, id: String) -> Result<SemanticRule, AiBackendError> {
        self.semantic_rules.remove_rule(&id).map_err(|e| match e {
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
            .profiles
            .import_profiles(bundle.profiles, replace)
            .map_err(|e| AiBackendError::InvalidParams(e.to_string()))?;
        let imported_rules = if replace {
            self.semantic_rules.replace_all(bundle.rules)
        } else {
            self.semantic_rules.merge_rules(bundle.rules)
        }
        .map_err(|e| AiBackendError::InvalidParams(e.to_string()))?;
        Ok(ConfigImportResult {
            replaced: replace,
            imported_profiles,
            imported_rules,
            total_profiles: self.profiles.len(),
            total_rules: self.semantic_rules.len(),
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
            .timeline
            .get(seq)
            .ok_or_else(|| AiBackendError::NotFound(TimelineError::NotFound(seq).to_string()))?
            .clone();
        if preview {
            let diff = self.wm.dry_run_restore_snapshot(&entry.snapshot);
            let label = format!("timeline:restore:{seq}");
            self.preview = Some((label, Vec::new(), diff.clone()));
            self.preview_restore_seq = Some(seq);
            return Ok(TimelineRestoreResult {
                keyframe: entry.keyframe,
                dry_run: false,
                preview: true,
                restored: false,
                checkpoint_id: None,
                composition_mode: Some("layout_preview".to_string()),
                diff,
            });
        }
        if dry_run {
            let diff = self.wm.dry_run_restore_snapshot(&entry.snapshot);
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
        let out = self
            .wm
            .restore_snapshot_with_undo(entry.snapshot, format!("timeline:restore:{seq}"));
        let now = self.clock_ms;
        self.timeline
            .record(now, format!("timeline:restore:{seq}"), actor, &self.wm);
        Ok(TimelineRestoreResult {
            keyframe: entry.keyframe,
            dry_run: false,
            preview: false,
            restored: true,
            checkpoint_id: out.checkpoint_id,
            composition_mode: None,
            diff: out.diff,
        })
    }

    fn scrub_timeline(
        &mut self,
        enabled: Option<bool>,
        seq: Option<u64>,
    ) -> Result<TimelineScrubResult, AiBackendError> {
        let keyframes: Vec<_> = self.timeline.iter().map(|e| e.keyframe.clone()).collect();
        let active = match enabled {
            Some(on) => on,
            None => seq.is_some() || !self.timeline_scrub,
        };
        self.timeline_scrub = active;
        if let Some(target) = seq {
            let idx = keyframes
                .iter()
                .position(|k| k.seq == target)
                .ok_or_else(|| {
                    AiBackendError::NotFound(TimelineError::NotFound(target).to_string())
                })?;
            self.timeline_scrub_index = idx;
        } else if active {
            self.timeline_scrub_index = keyframes.len().saturating_sub(1);
        }
        let selected_index = self
            .timeline_scrub_index
            .min(keyframes.len().saturating_sub(1));
        let selected_keyframe = keyframes.get(selected_index).cloned();
        Ok(TimelineScrubResult {
            active,
            composition_mode: if active {
                "timeline_scrub".to_string()
            } else {
                "normal".to_string()
            },
            keyframe_count: keyframes.len(),
            selected_index,
            selected_keyframe,
            keyframes,
        })
    }

    fn toggle_command_palette(
        &mut self,
        enabled: Option<bool>,
        initial_query: Option<String>,
    ) -> CommandPaletteResult {
        let active = match enabled {
            Some(on) => on,
            None => initial_query.is_some() || !self.command_palette,
        };
        self.command_palette = active;
        if let Some(q) = initial_query {
            self.command_palette_query = q;
        } else if !active {
            self.command_palette_query.clear();
        }
        CommandPaletteResult {
            active,
            composition_mode: if active {
                "command_palette".to_string()
            } else {
                "normal".to_string()
            },
            query: self.command_palette_query.clone(),
            suggestion_count: 6,
            selected_index: 0,
            has_spatial_preview: false,
            preview_summary: None,
        }
    }

    fn overlay_state(&self) -> &OverlayState {
        &self.overlays
    }

    fn set_callouts(
        &mut self,
        callouts: Vec<SpatialCallout>,
        replace: bool,
    ) -> Result<SetCalloutsResult, AiBackendError> {
        self.overlays.set_callouts(callouts, replace);
        self.overlays.prune_expired(self.clock_ms);
        let snap = build_overlay_snapshot(
            &self.overlays,
            &self.wm,
            self.overlays.callouts.len() * 2,
            self.clock_ms,
        );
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
        let removed = self.overlays.clear_callouts(window_id, ids.as_deref());
        let remaining = self.overlays.callouts.len();
        Ok(ClearCalloutsResult {
            removed,
            remaining,
            projected_scene_nodes: remaining * 2,
        })
    }

    fn list_overlays(&mut self) -> OverlaySnapshot {
        self.overlays.prune_expired(self.clock_ms);
        build_overlay_snapshot(
            &self.overlays,
            &self.wm,
            self.overlays.callouts.len() * 2 + usize::from(self.overlays.spotlight.is_active()),
            self.clock_ms,
        )
    }

    fn set_spotlight(
        &mut self,
        spotlight: SpotlightConfig,
    ) -> Result<SetSpotlightResult, AiBackendError> {
        self.overlays.set_spotlight(spotlight);
        let snap = self.list_overlays();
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
        self.overlays
            .start_walkthrough(guide)
            .map_err(AiBackendError::InvalidParams)?;
        let overlay = self.list_overlays();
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
                .overlays
                .step_walkthrough_next()
                .map_err(AiBackendError::NotFound)?,
            WalkthroughDirection::Prev => self
                .overlays
                .step_walkthrough_prev()
                .map_err(AiBackendError::NotFound)?,
            WalkthroughDirection::Goto => {
                let idx = index.ok_or_else(|| {
                    AiBackendError::InvalidParams(
                        "step_walkthrough with direction `goto` requires `index`".into(),
                    )
                })?;
                self.overlays
                    .step_walkthrough_goto(idx)
                    .map_err(AiBackendError::InvalidParams)?
            }
        };
        let overlay = self.list_overlays();
        Ok(WalkthroughResult {
            active: overlay.walkthrough.is_some(),
            changed,
            walkthrough: overlay.walkthrough.clone(),
            overlay,
        })
    }

    fn stop_walkthrough(&mut self) -> WalkthroughResult {
        let changed = self.overlays.stop_walkthrough().is_some();
        let overlay = self.list_overlays();
        WalkthroughResult {
            active: false,
            changed,
            walkthrough: None,
            overlay,
        }
    }

    fn approval_queue(&self) -> &ApprovalQueue {
        &self.approvals
    }

    fn approval_queue_mut(&mut self) -> &mut ApprovalQueue {
        &mut self.approvals
    }

    fn set_focus_guard(&mut self, params: SetFocusGuardParams) -> FocusGuardStatus {
        self.focus_guard.enabled = params.enabled;
        if let Some(cd) = params.cooldown_ms {
            self.focus_guard.cooldown_ms = cd;
        }
        if let Some(pfw) = params.protect_focused_window {
            self.focus_guard.protect_focused_window = pfw;
        }
        if let Some(ws) = params.protected_workspaces {
            self.focus_guard.set_protected_workspaces(ws);
        }
        self.focus_guard.status(self.clock_ms)
    }

    fn apply_approval_annotations(
        &mut self,
        windows: &[WindowId],
        agent_id: &str,
    ) -> BTreeMap<u64, AgentAnnotation> {
        let mut prev = BTreeMap::new();
        for &win in windows {
            if let Some(existing) = self.wm.window_annotation(win).cloned() {
                let mut next = existing.clone();
                next.badge = Some("APPROVE".to_string());
                next.status = Some("needs_approval".to_string());
                next.owner = Some(agent_id.to_string());
                self.wm.annotate_window(win, next);
                prev.insert(win.raw(), existing);
            }
        }
        prev
    }

    fn restore_approval_annotations(
        &mut self,
        previous: &BTreeMap<u64, AgentAnnotation>,
        exclude_id: &str,
    ) {
        for (&wid, ann) in previous {
            if !self.approvals.has_other_pending_for_window(wid, exclude_id)
                && self.wm.window_to_node.contains_key(&WindowId(wid))
            {
                self.wm.annotate_window(WindowId(wid), ann.clone());
            }
        }
    }

    fn emit_approval_event(&mut self, kind: &str, req: &ApprovalRequest) {
        self.approval_events.push((kind.to_string(), req.clone()));
    }

    fn handoff_store(&self) -> &AgentHandoffStore {
        &self.handoffs
    }

    fn handoff_store_mut(&mut self) -> &mut AgentHandoffStore {
        &mut self.handoffs
    }

    fn emit_handoff_event(&mut self, kind: &str, packet: &HandoffPacket) {
        self.handoff_events.push((kind.to_string(), packet.clone()));
    }
}
