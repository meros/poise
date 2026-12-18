//! Deterministic bounded-memory Time-Travel Session Timeline (`TimelineRecorder`).
//!
//! Captures lightweight [`TimelineKeyframe`] metadata paired with restorable [`WmSnapshot`]
//! checkpoints across meaningful desktop and AI transitions, supports pure-Rust
//! [`timeline_diff`] comparisons between any two historical keyframes without mutating live
//! state, and powers both `ai.timeline_*` RPCs and non-destructive `TimelineScrubMode`.

use std::collections::VecDeque;

use poise_wm::{LayoutDiff, WindowId, WmSnapshot, WmState};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Default maximum number of keyframes retained in [`TimelineRecorder`].
pub const DEFAULT_TIMELINE_CAPACITY: usize = 128;

/// Lightweight metadata describing one recorded desktop/AI timeline keyframe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineKeyframe {
    pub seq: u64,
    pub timestamp_ms: u64,
    pub label: String,
    pub actor: String,
    pub workspace_count: usize,
    pub window_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused_window: Option<u64>,
}

/// One stored timeline record pairing [`TimelineKeyframe`] metadata with a restorable [`WmSnapshot`].
#[derive(Debug, Clone)]
pub struct TimelineEntry {
    pub keyframe: TimelineKeyframe,
    pub snapshot: WmSnapshot,
}

/// Filter parameters for `ai.timeline_list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineListParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

/// Response returned by `ai.timeline_list` and `poise://desktop/timeline`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineListResult {
    pub total_recorded: u64,
    pub capacity: usize,
    pub keyframes: Vec<TimelineKeyframe>,
}

/// Request parameters for `ai.timeline_diff`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineDiffParams {
    pub from_seq: u64,
    pub to_seq: u64,
}

/// Response returned by `ai.timeline_diff`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimelineDiffResult {
    pub from: TimelineKeyframe,
    pub to: TimelineKeyframe,
    pub diff: LayoutDiff,
}

/// Request parameters for `ai.timeline_mark`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineMarkParams {
    pub label: String,
}

/// Response returned by `ai.timeline_mark`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineMarkResult {
    pub keyframe: TimelineKeyframe,
}

/// Request parameters for `ai.timeline_restore`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineRestoreParams {
    pub seq: u64,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub preview: bool,
}

/// Response returned by `ai.timeline_restore`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimelineRestoreResult {
    pub keyframe: TimelineKeyframe,
    pub dry_run: bool,
    pub preview: bool,
    pub restored: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub composition_mode: Option<String>,
    pub diff: LayoutDiff,
}

/// Request parameters for `ai.scrub_timeline`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineScrubParams {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub seq: Option<u64>,
}

/// Response returned by `ai.scrub_timeline`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineScrubResult {
    pub active: bool,
    pub composition_mode: String,
    pub keyframe_count: usize,
    pub selected_index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_keyframe: Option<TimelineKeyframe>,
    pub keyframes: Vec<TimelineKeyframe>,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TimelineError {
    #[error("timeline keyframe seq {0} not found")]
    NotFound(u64),
    #[error("timeline mark label must not be empty")]
    EmptyLabel,
}

/// Pure-Rust diff comparing any two historical [`WmSnapshot`] checkpoints without mutating live
/// compositor state.
#[must_use]
pub fn timeline_diff(from: &WmSnapshot, to: &WmSnapshot) -> LayoutDiff {
    from.diff_against(to, &[])
}

/// Bounded ring-buffer timeline capturing lightweight desktop & AI keyframes alongside restorable
/// [`WmSnapshot`] checkpoints.
#[derive(Debug, Clone)]
pub struct TimelineRecorder {
    capacity: usize,
    next_seq: u64,
    entries: VecDeque<TimelineEntry>,
}

impl Default for TimelineRecorder {
    fn default() -> Self {
        Self::new(DEFAULT_TIMELINE_CAPACITY)
    }
}

impl TimelineRecorder {
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            next_seq: 1,
            entries: VecDeque::new(),
        }
    }

    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[must_use]
    pub const fn total_recorded(&self) -> u64 {
        self.next_seq.saturating_sub(1)
    }

    #[must_use]
    pub fn latest_seq(&self) -> Option<u64> {
        self.entries.back().map(|e| e.keyframe.seq)
    }

    /// Always record a new keyframe from `wm` (used by explicit `ai.timeline_mark` and initial
    /// session checkpoints).
    pub fn record(
        &mut self,
        timestamp_ms: u64,
        label: impl Into<String>,
        actor: impl Into<String>,
        wm: &WmState,
    ) -> &TimelineKeyframe {
        self.record_snapshot(timestamp_ms, label, actor, WmSnapshot::capture(wm))
    }

    /// Always record a new keyframe from a pre-captured [`WmSnapshot`].
    pub fn record_snapshot(
        &mut self,
        timestamp_ms: u64,
        label: impl Into<String>,
        actor: impl Into<String>,
        snapshot: WmSnapshot,
    ) -> &TimelineKeyframe {
        let seq = self.next_seq;
        self.next_seq += 1;
        while self.entries.len() >= self.capacity {
            self.entries.pop_front();
        }
        let keyframe = TimelineKeyframe {
            seq,
            timestamp_ms,
            label: label.into(),
            actor: actor.into(),
            workspace_count: snapshot.workspace_count(),
            window_count: snapshot.window_count(),
            focused_window: snapshot.focused_window().map(WindowId::raw),
        };
        self.entries.push_back(TimelineEntry { keyframe, snapshot });
        &self.entries.back().expect("just pushed").keyframe
    }

    /// Record a new keyframe only if the timeline is currently empty or `wm` structurally differs
    /// from the most recent recorded keyframe (prevents redundant no-op entries).
    pub fn record_if_changed(
        &mut self,
        timestamp_ms: u64,
        label: impl Into<String>,
        actor: impl Into<String>,
        wm: &WmState,
    ) -> Option<&TimelineKeyframe> {
        let next = WmSnapshot::capture(wm);
        if let Some(last) = self.entries.back()
            && last.snapshot.structural_eq(&next)
        {
            return None;
        }
        Some(self.record_snapshot(timestamp_ms, label, actor, next))
    }

    #[must_use]
    pub fn get(&self, seq: u64) -> Option<&TimelineEntry> {
        self.entries.iter().find(|e| e.keyframe.seq == seq)
    }

    /// Iterate over all retained entries ordered oldest-to-newest by `seq`.
    pub fn iter(&self) -> impl Iterator<Item = &TimelineEntry> {
        self.entries.iter()
    }

    /// Query retained keyframes filtered by `since_seq`, `actor`, and `limit` (most recent `limit`
    /// matching entries returned in ascending `seq` order).
    #[must_use]
    pub fn list(&self, params: &TimelineListParams) -> TimelineListResult {
        let mut keyframes: Vec<TimelineKeyframe> = self
            .entries
            .iter()
            .filter(|e| params.since_seq.is_none_or(|s| e.keyframe.seq > s))
            .filter(|e| {
                params
                    .actor
                    .as_deref()
                    .is_none_or(|a| e.keyframe.actor == a)
            })
            .map(|e| e.keyframe.clone())
            .collect();

        if let Some(limit) = params.limit
            && keyframes.len() > limit
        {
            let drain = keyframes.len() - limit;
            keyframes.drain(..drain);
        }

        TimelineListResult {
            total_recorded: self.total_recorded(),
            capacity: self.capacity,
            keyframes,
        }
    }

    /// Compute a pure [`LayoutDiff`] between two historical keyframes identified by `from_seq` and
    /// `to_seq` without mutating any live state.
    pub fn diff_seqs(
        &self,
        from_seq: u64,
        to_seq: u64,
    ) -> Result<TimelineDiffResult, TimelineError> {
        let from_entry = self
            .get(from_seq)
            .ok_or(TimelineError::NotFound(from_seq))?;
        let to_entry = self.get(to_seq).ok_or(TimelineError::NotFound(to_seq))?;
        let diff = timeline_diff(&from_entry.snapshot, &to_entry.snapshot);
        Ok(TimelineDiffResult {
            from: from_entry.keyframe.clone(),
            to: to_entry.keyframe.clone(),
            diff,
        })
    }
}

#[cfg(test)]
mod tests {
    use poise_math::Rect;
    use poise_wm::{LayoutMode, WmCommand};

    use super::*;

    #[test]
    fn ring_buffer_bounds_capacity_and_filters_accurately() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);

        let mut rec = TimelineRecorder::new(3);
        let k1 = rec.record(10, "init", "system", &wm).clone();
        assert_eq!(k1.seq, 1);
        assert_eq!(k1.window_count, 0);

        let (w1, _) = wm.open_window("editor", "helix");
        let k2 = rec.record(20, "open:editor", "human", &wm).clone();
        assert_eq!(k2.seq, 2);
        assert_eq!(k2.window_count, 1);
        assert_eq!(k2.focused_window, Some(w1.raw()));

        let (w2, _) = wm.open_window("term", "foot");
        let k3 = rec.record(30, "open:term", "alpha", &wm).clone();
        assert_eq!(k3.seq, 3);
        assert_eq!(k3.focused_window, Some(w2.raw()));

        wm.apply(WmCommand::SetLayout(LayoutMode::SplitV));
        let k4 = rec.record(40, "layout:splitv", "alpha", &wm).clone();
        assert_eq!(k4.seq, 4);

        // Ring buffer evicted seq 1 and retains seq 2..=4.
        assert_eq!(rec.len(), 3);
        assert_eq!(rec.total_recorded(), 4);
        assert!(rec.get(1).is_none());
        assert!(rec.get(2).is_some());

        let by_actor = rec.list(&TimelineListParams {
            actor: Some("alpha".into()),
            ..TimelineListParams::default()
        });
        assert_eq!(by_actor.keyframes.len(), 2);
        assert_eq!(by_actor.keyframes[0].seq, 3);
        assert_eq!(by_actor.keyframes[1].seq, 4);

        let limited = rec.list(&TimelineListParams {
            since_seq: Some(2),
            limit: Some(1),
            ..TimelineListParams::default()
        });
        assert_eq!(limited.keyframes.len(), 1);
        assert_eq!(limited.keyframes[0].seq, 4);

        // record_if_changed skips identical state.
        assert!(rec.record_if_changed(50, "noop", "human", &wm).is_none());
    }

    #[test]
    fn timeline_diff_and_restore_with_undo_are_deterministic_and_reversible() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (w1, _) = wm.open_window("editor", "helix");
        let (w2, _) = wm.open_window("term", "foot");
        let orig_r1 = wm.window_rect(w1).unwrap();
        let orig_r2 = wm.window_rect(w2).unwrap();

        let mut rec = TimelineRecorder::new(16);
        let k_splith = rec.record(100, "mark:splith", "human", &wm).seq;

        wm.apply_transaction(
            "switch-splitv",
            vec![
                WmCommand::SetLayout(LayoutMode::SplitV),
                WmCommand::FocusWindow(w1),
            ],
        );
        let splitv_r1 = wm.window_rect(w1).unwrap();
        assert_ne!(orig_r1, splitv_r1);
        let k_splitv = rec.record(200, "layout:splitv", "alpha", &wm).seq;

        // Diff k_splith -> k_splitv without mutating live wm.
        let diff_res = rec.diff_seqs(k_splith, k_splitv).expect("diff");
        assert!(diff_res.diff.changed);
        assert_eq!(diff_res.diff.window_changes.len(), 2);
        assert_eq!(diff_res.diff.focus_before, Some(w2));
        assert_eq!(diff_res.diff.focus_after, Some(w1));
        assert_eq!(wm.window_rect(w1).unwrap(), splitv_r1);

        // Dry-run restore does not mutate live wm.
        let snap_splith = rec.get(k_splith).unwrap().snapshot.clone();
        let dry = wm.dry_run_restore_snapshot(&snap_splith);
        assert!(dry.changed);
        assert_eq!(wm.window_rect(w1).unwrap(), splitv_r1);

        // Live restore with undo restores original SplitH geometry and pushes undo checkpoint.
        let outcome = wm.restore_snapshot_with_undo(snap_splith, "timeline:restore:1");
        assert!(outcome.checkpoint_id.is_some());
        assert_eq!(wm.window_rect(w1).unwrap(), orig_r1);
        assert_eq!(wm.window_rect(w2).unwrap(), orig_r2);
        assert_eq!(wm.focused_window(), Some(w2));

        // Undo reverses the time-travel restore cleanly!
        let undone = wm.undo().expect("undo timeline restore");
        assert!(undone.diff.changed);
        assert_eq!(wm.window_rect(w1).unwrap(), splitv_r1);
        assert_eq!(wm.focused_window(), Some(w1));
    }
}
