//! Real-time bounded-memory compositor and AI control-plane telemetry (`TelemetryCollector`).
//!
//! Tracks compositor frame timings (last / sliding avg / p95 µs, direct-scanout vs GPU-composite
//! counters) and AI control-plane metrics (RPC counts, per-method breakdown, allowed/denied/
//! dry-run/failed counts, `capture_window` `dhash64` cache hits, scoped sessions, workflow runs &
//! rollbacks, visual-diff trigger wakeups) with zero Wayland/Smithay/GPU dependencies.

use std::collections::{BTreeMap, VecDeque};

use poise_wm::WmState;
use serde::{Deserialize, Serialize};

use crate::audit::AuditOutcome;
use crate::focus_guard::FocusGuardStatus;

/// Default sliding-window size for computing average and p95 frame render times.
pub const DEFAULT_FRAME_WINDOW: usize = 256;

/// Maximum distinct RPC method keys tracked individually before collapsing unknown methods into
/// `"<other>"` (keeps memory strictly bounded even under bogus method floods).
pub const MAX_TRACKED_METHODS: usize = 128;

/// Compositor rendering & live topology snapshot included inside [`DesktopTelemetrySnapshot`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CompositorRenderTelemetry {
    pub total_frames_rendered: u64,
    pub last_frame_time_us: u64,
    pub avg_frame_time_us: f64,
    pub p95_frame_time_us: u64,
    pub direct_scanout_frames: u64,
    pub gpu_composite_frames: u64,
    pub active_outputs: usize,
    pub active_windows: usize,
    pub active_agent_workspaces: usize,
}

/// AI control-plane metrics snapshot included inside [`DesktopTelemetrySnapshot`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiControlPlaneTelemetry {
    pub total_rpc_calls: u64,
    pub per_method_calls: BTreeMap<String, u64>,
    pub allowed_calls: u64,
    pub denied_calls: u64,
    pub dry_run_calls: u64,
    pub failed_calls: u64,
    pub capture_window_total: u64,
    pub capture_window_cache_hits: u64,
    pub active_scoped_sessions: usize,
    pub workflow_runs: u64,
    pub workflow_rollbacks: u64,
    pub visual_diff_trigger_wakeups: u64,
    #[serde(default)]
    pub intents_compiled: u64,
    #[serde(default)]
    pub intents_executed: u64,
    #[serde(default)]
    pub overlay_updates: u64,
    #[serde(default)]
    pub walkthrough_runs: u64,
    #[serde(default)]
    pub pending_approval_calls: u64,
    #[serde(default)]
    pub approvals_approved: u64,
    #[serde(default)]
    pub approvals_rejected: u64,
    #[serde(default)]
    pub pending_approvals: usize,
    #[serde(default)]
    pub focus_guard_blocks: u64,
    #[serde(default)]
    pub focus_guard_deferrals: u64,
    #[serde(default)]
    pub focus_guard: FocusGuardStatus,
    #[serde(default)]
    pub handoffs_created: u64,
    #[serde(default)]
    pub handoffs_claimed: u64,
    #[serde(default)]
    pub handoffs_completed: u64,
    #[serde(default)]
    pub open_handoffs: usize,
    #[serde(default)]
    pub claimed_handoffs: usize,
}

/// Complete real-time telemetry payload returned by `ai.get_telemetry` and
/// `poise://desktop/telemetry`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesktopTelemetrySnapshot {
    pub uptime_ms: u64,
    pub compositor: CompositorRenderTelemetry,
    pub ai: AiControlPlaneTelemetry,
}

/// Pure-Rust bounded-memory telemetry collector owned by the compositor / AI control plane.
#[derive(Debug, Clone)]
pub struct TelemetryCollector {
    frame_window: usize,
    total_frames_rendered: u64,
    last_frame_time_us: u64,
    frame_times_us: VecDeque<u64>,
    direct_scanout_frames: u64,
    gpu_composite_frames: u64,

    total_rpc_calls: u64,
    per_method_calls: BTreeMap<String, u64>,
    allowed_calls: u64,
    denied_calls: u64,
    dry_run_calls: u64,
    failed_calls: u64,
    capture_window_total: u64,
    capture_window_cache_hits: u64,
    workflow_runs: u64,
    workflow_rollbacks: u64,
    visual_diff_trigger_wakeups: u64,
    intents_compiled: u64,
    intents_executed: u64,
    overlay_updates: u64,
    walkthrough_runs: u64,
    pending_approval_calls: u64,
    approvals_approved: u64,
    approvals_rejected: u64,
    focus_guard_blocks: u64,
    focus_guard_deferrals: u64,
    handoffs_created: u64,
    handoffs_claimed: u64,
    handoffs_completed: u64,
}

impl Default for TelemetryCollector {
    fn default() -> Self {
        Self::new(DEFAULT_FRAME_WINDOW)
    }
}

impl TelemetryCollector {
    #[must_use]
    pub fn new(frame_window: usize) -> Self {
        Self {
            frame_window: frame_window.max(1),
            total_frames_rendered: 0,
            last_frame_time_us: 0,
            frame_times_us: VecDeque::new(),
            direct_scanout_frames: 0,
            gpu_composite_frames: 0,
            total_rpc_calls: 0,
            per_method_calls: BTreeMap::new(),
            allowed_calls: 0,
            denied_calls: 0,
            dry_run_calls: 0,
            failed_calls: 0,
            capture_window_total: 0,
            capture_window_cache_hits: 0,
            workflow_runs: 0,
            workflow_rollbacks: 0,
            visual_diff_trigger_wakeups: 0,
            intents_compiled: 0,
            intents_executed: 0,
            overlay_updates: 0,
            walkthrough_runs: 0,
            pending_approval_calls: 0,
            approvals_approved: 0,
            approvals_rejected: 0,
            focus_guard_blocks: 0,
            focus_guard_deferrals: 0,
            handoffs_created: 0,
            handoffs_claimed: 0,
            handoffs_completed: 0,
        }
    }

    #[must_use]
    pub const fn frame_window(&self) -> usize {
        self.frame_window
    }

    /// Record one rendered compositor frame with its duration in microseconds and whether it used
    /// zero-copy KMS direct scanout or GPU compositing.
    pub fn record_frame(&mut self, frame_time_us: u64, direct_scanout: bool) {
        self.total_frames_rendered = self.total_frames_rendered.saturating_add(1);
        self.last_frame_time_us = frame_time_us;
        if direct_scanout {
            self.direct_scanout_frames = self.direct_scanout_frames.saturating_add(1);
        } else {
            self.gpu_composite_frames = self.gpu_composite_frames.saturating_add(1);
        }
        while self.frame_times_us.len() >= self.frame_window {
            self.frame_times_us.pop_front();
        }
        self.frame_times_us.push_back(frame_time_us);
    }

    /// Record one dispatched `POISE_AI_SOCK` JSON-RPC call and its authorization/execution outcome.
    pub fn record_rpc(&mut self, method: &str, outcome: AuditOutcome) {
        self.total_rpc_calls = self.total_rpc_calls.saturating_add(1);
        if let Some(count) = self.per_method_calls.get_mut(method) {
            *count = count.saturating_add(1);
        } else if self.per_method_calls.len() < MAX_TRACKED_METHODS {
            self.per_method_calls.insert(method.to_string(), 1);
        } else {
            let other = self
                .per_method_calls
                .entry("<other>".to_string())
                .or_insert(0);
            *other = other.saturating_add(1);
        }
        match outcome {
            AuditOutcome::Allowed => {
                self.allowed_calls = self.allowed_calls.saturating_add(1);
            }
            AuditOutcome::Denied => {
                self.denied_calls = self.denied_calls.saturating_add(1);
            }
            AuditOutcome::DryRun => {
                self.dry_run_calls = self.dry_run_calls.saturating_add(1);
            }
            AuditOutcome::PendingApproval => {
                self.pending_approval_calls = self.pending_approval_calls.saturating_add(1);
            }
            AuditOutcome::Failed => {
                self.failed_calls = self.failed_calls.saturating_add(1);
            }
        }
    }

    /// Record one `capture_window` invocation, distinguishing `dhash64` unchanged short-circuit
    /// cache hits from full PNG encodes.
    pub fn record_capture_window(&mut self, cache_hit: bool) {
        self.capture_window_total = self.capture_window_total.saturating_add(1);
        if cache_hit {
            self.capture_window_cache_hits = self.capture_window_cache_hits.saturating_add(1);
        }
    }

    /// Record one completed `ai.run_workflow` invocation (and whether it rolled back).
    pub fn record_workflow_run(&mut self, rolled_back: bool) {
        self.workflow_runs = self.workflow_runs.saturating_add(1);
        if rolled_back {
            self.workflow_rollbacks = self.workflow_rollbacks.saturating_add(1);
        }
    }

    /// Record one commit-driven `ai.wait_for_visual_change` trigger wakeup.
    pub fn record_visual_diff_wakeup(&mut self) {
        self.visual_diff_trigger_wakeups = self.visual_diff_trigger_wakeups.saturating_add(1);
    }

    /// Record one compiled natural-language spatial intent (and whether it executed live).
    pub fn record_intent(&mut self, executed: bool) {
        self.intents_compiled = self.intents_compiled.saturating_add(1);
        if executed {
            self.intents_executed = self.intents_executed.saturating_add(1);
        }
    }

    /// Record one overlay mutation (spatial callouts, spotlight dimming, or walkthrough step).
    pub fn record_overlay_update(&mut self) {
        self.overlay_updates = self.overlay_updates.saturating_add(1);
    }

    /// Record one guided walkthrough start (`ai.start_walkthrough`).
    pub fn record_walkthrough_run(&mut self) {
        self.walkthrough_runs = self.walkthrough_runs.saturating_add(1);
    }

    /// Record one human approval resolution (`approved = true` vs rejected `false`).
    pub fn record_approval_resolved(&mut self, approved: bool) {
        if approved {
            self.approvals_approved = self.approvals_approved.saturating_add(1);
        } else {
            self.approvals_rejected = self.approvals_rejected.saturating_add(1);
        }
    }

    /// Record one Focus Guard immediate block during active human interaction cooldown.
    pub fn record_focus_guard_block(&mut self) {
        self.focus_guard_blocks = self.focus_guard_blocks.saturating_add(1);
    }

    /// Record one Focus Guard deferral to the human-in-the-loop approval queue.
    pub fn record_focus_guard_deferral(&mut self) {
        self.focus_guard_deferrals = self.focus_guard_deferrals.saturating_add(1);
    }

    /// Record one multi-agent handoff packet creation (`ai.create_handoff`).
    pub fn record_handoff_created(&mut self) {
        self.handoffs_created = self.handoffs_created.saturating_add(1);
    }

    /// Record one multi-agent handoff claim (`ai.claim_handoff`).
    pub fn record_handoff_claimed(&mut self) {
        self.handoffs_claimed = self.handoffs_claimed.saturating_add(1);
    }

    /// Record one multi-agent handoff completion/cancellation (`ai.complete_handoff`).
    pub fn record_handoff_completed(&mut self) {
        self.handoffs_completed = self.handoffs_completed.saturating_add(1);
    }

    #[must_use]
    pub fn avg_frame_time_us(&self) -> f64 {
        if self.frame_times_us.is_empty() {
            return 0.0;
        }
        let sum: u128 = self.frame_times_us.iter().map(|&v| u128::from(v)).sum();
        (sum as f64) / (self.frame_times_us.len() as f64)
    }

    /// Nearest-rank 95th percentile frame time (µs) across the bounded sliding window.
    #[must_use]
    pub fn p95_frame_time_us(&self) -> u64 {
        if self.frame_times_us.is_empty() {
            return 0;
        }
        let mut sorted: Vec<u64> = self.frame_times_us.iter().copied().collect();
        sorted.sort_unstable();
        let n = sorted.len();
        // Nearest-rank index for p95: ceil(0.95 * n) - 1, clamped to [0, n - 1].
        let idx = ((n * 95).div_ceil(100)).saturating_sub(1).min(n - 1);
        sorted[idx]
    }

    /// Build a complete, deterministic [`DesktopTelemetrySnapshot`] combining live WM topology,
    /// active scoped session counts, and bounded telemetry counters.
    #[must_use]
    pub fn snapshot(
        &self,
        uptime_ms: u64,
        wm: &WmState,
        active_scoped_sessions: usize,
    ) -> DesktopTelemetrySnapshot {
        self.snapshot_with_approvals(uptime_ms, wm, active_scoped_sessions, 0)
    }

    /// Build a complete [`DesktopTelemetrySnapshot`] including live pending approval count and
    /// [`FocusGuardStatus`] computed at `uptime_ms`.
    #[must_use]
    pub fn snapshot_with_approvals(
        &self,
        uptime_ms: u64,
        wm: &WmState,
        active_scoped_sessions: usize,
        pending_approvals: usize,
    ) -> DesktopTelemetrySnapshot {
        self.snapshot_full(
            uptime_ms,
            wm,
            active_scoped_sessions,
            pending_approvals,
            0,
            0,
            FocusGuardStatus::default(),
        )
    }

    /// Build a complete [`DesktopTelemetrySnapshot`] including live pending approvals,
    /// [`FocusGuardStatus`], and multi-agent handoff counts.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn snapshot_full(
        &self,
        uptime_ms: u64,
        wm: &WmState,
        active_scoped_sessions: usize,
        pending_approvals: usize,
        open_handoffs: usize,
        claimed_handoffs: usize,
        focus_guard: FocusGuardStatus,
    ) -> DesktopTelemetrySnapshot {
        let active_agent_workspaces = wm
            .workspaces
            .values()
            .filter(|ws| ws.kind.is_agent())
            .count();

        DesktopTelemetrySnapshot {
            uptime_ms,
            compositor: CompositorRenderTelemetry {
                total_frames_rendered: self.total_frames_rendered,
                last_frame_time_us: self.last_frame_time_us,
                avg_frame_time_us: self.avg_frame_time_us(),
                p95_frame_time_us: self.p95_frame_time_us(),
                direct_scanout_frames: self.direct_scanout_frames,
                gpu_composite_frames: self.gpu_composite_frames,
                active_outputs: wm.outputs.len(),
                active_windows: wm.window_to_node.len(),
                active_agent_workspaces,
            },
            ai: AiControlPlaneTelemetry {
                total_rpc_calls: self.total_rpc_calls,
                per_method_calls: self.per_method_calls.clone(),
                allowed_calls: self.allowed_calls,
                denied_calls: self.denied_calls,
                dry_run_calls: self.dry_run_calls,
                failed_calls: self.failed_calls,
                capture_window_total: self.capture_window_total,
                capture_window_cache_hits: self.capture_window_cache_hits,
                active_scoped_sessions,
                workflow_runs: self.workflow_runs,
                workflow_rollbacks: self.workflow_rollbacks,
                visual_diff_trigger_wakeups: self.visual_diff_trigger_wakeups,
                intents_compiled: self.intents_compiled,
                intents_executed: self.intents_executed,
                overlay_updates: self.overlay_updates,
                walkthrough_runs: self.walkthrough_runs,
                pending_approval_calls: self.pending_approval_calls,
                approvals_approved: self.approvals_approved,
                approvals_rejected: self.approvals_rejected,
                pending_approvals,
                focus_guard_blocks: self.focus_guard_blocks,
                focus_guard_deferrals: self.focus_guard_deferrals,
                focus_guard,
                handoffs_created: self.handoffs_created,
                handoffs_claimed: self.handoffs_claimed,
                handoffs_completed: self.handoffs_completed,
                open_handoffs,
                claimed_handoffs,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use poise_math::{Rect, Size};

    use super::*;

    #[test]
    fn telemetry_tracks_bounded_frame_p95_and_ai_counters() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let _ = wm.open_window("code", "helix");
        let _ = wm
            .create_agent_workspace("agent:alpha", "alpha", Size::new(960.0, 600.0))
            .expect("agent ws");

        let mut col = TelemetryCollector::new(20);
        // Push 25 samples so window evicts first 5 and keeps 6..=25 (in 100us increments).
        for i in 1..=25u64 {
            col.record_frame(i * 100, i % 5 == 0);
        }
        col.record_rpc("poise.get_desktop", AuditOutcome::Allowed);
        col.record_rpc("poise.capture_window", AuditOutcome::Allowed);
        col.record_rpc("poise.capture_window", AuditOutcome::Denied);
        col.record_rpc("ai.solve_layout", AuditOutcome::DryRun);
        col.record_rpc("ai.run_workflow", AuditOutcome::Failed);
        col.record_capture_window(false);
        col.record_capture_window(true);
        col.record_workflow_run(false);
        col.record_workflow_run(true);
        col.record_visual_diff_wakeup();

        let snap = col.snapshot(12_345, &wm, 2);
        assert_eq!(snap.uptime_ms, 12_345);
        assert_eq!(snap.compositor.total_frames_rendered, 25);
        assert_eq!(snap.compositor.last_frame_time_us, 2500);
        assert_eq!(snap.compositor.direct_scanout_frames, 5);
        assert_eq!(snap.compositor.gpu_composite_frames, 20);
        // Window retains 600..=2500 (20 samples): mean = 1550.0, p95 (19th sorted = idx 18) = 2400.
        assert!((snap.compositor.avg_frame_time_us - 1550.0).abs() < 1e-6);
        assert_eq!(snap.compositor.p95_frame_time_us, 2400);
        assert_eq!(snap.compositor.active_outputs, 1);
        assert_eq!(snap.compositor.active_windows, 1);
        assert_eq!(snap.compositor.active_agent_workspaces, 1);

        assert_eq!(snap.ai.total_rpc_calls, 5);
        assert_eq!(
            snap.ai.per_method_calls.get("poise.capture_window"),
            Some(&2)
        );
        assert_eq!(snap.ai.allowed_calls, 2);
        assert_eq!(snap.ai.denied_calls, 1);
        assert_eq!(snap.ai.dry_run_calls, 1);
        assert_eq!(snap.ai.failed_calls, 1);
        assert_eq!(snap.ai.capture_window_total, 2);
        assert_eq!(snap.ai.capture_window_cache_hits, 1);
        assert_eq!(snap.ai.active_scoped_sessions, 2);
        assert_eq!(snap.ai.workflow_runs, 2);
        assert_eq!(snap.ai.workflow_rollbacks, 1);
        assert_eq!(snap.ai.visual_diff_trigger_wakeups, 1);
    }

    #[test]
    fn per_method_map_stays_bounded_on_unknown_method_flood() {
        let mut col = TelemetryCollector::default();
        for i in 0..(MAX_TRACKED_METHODS + 50) {
            col.record_rpc(&format!("bogus.method_{i}"), AuditOutcome::Failed);
        }
        assert_eq!(col.per_method_calls.len(), MAX_TRACKED_METHODS + 1);
        assert_eq!(col.per_method_calls.get("<other>"), Some(&50));
    }
}
