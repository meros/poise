use std::collections::{BTreeMap, BTreeSet, VecDeque};

use poise_math::Rect;
use serde::{Deserialize, Serialize};

use crate::glass::LayerEffects;
use crate::id::{NodeId, OutputId, WindowId, WorkspaceId};
use crate::state::{WmEvent, WmState};
use crate::tree::{Container, LayoutMode, Output, Workspace};

/// Default maximum number of checkpoints retained in `WmHistory`.
pub const DEFAULT_HISTORY_CAPACITY: usize = 64;

/// Per-window geometry and workspace state change reported by `LayoutDiff`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowRectDiff {
    pub window: WindowId,
    pub before: Rect,
    pub after: Rect,
    pub before_workspace: Option<WorkspaceId>,
    pub after_workspace: Option<WorkspaceId>,
    pub before_floating: bool,
    pub after_floating: bool,
    pub before_fullscreen: bool,
    pub after_fullscreen: bool,
}

/// Active workspace transition on an output reported by `LayoutDiff`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceChange {
    pub output: OutputId,
    pub before: Option<String>,
    pub after: Option<String>,
}

/// Structured diff comparing two `WmState` snapshots (used by `dry_run_transaction`,
/// `apply_transaction`, `undo`, and `redo`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LayoutDiff {
    pub window_changes: Vec<WindowRectDiff>,
    pub focus_before: Option<WindowId>,
    pub focus_after: Option<WindowId>,
    pub workspace_changes: Vec<WorkspaceChange>,
    pub opened_windows: Vec<WindowId>,
    pub closed_windows: Vec<WindowId>,
    pub spawn_requests: Vec<String>,
    pub close_requests: Vec<WindowId>,
    pub overview_toggled: bool,
    pub changed: bool,
}

/// Metadata summarizing one entry in the undo/redo journal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntrySummary {
    pub id: u64,
    pub label: String,
    pub command_count: usize,
    pub timestamp_ms: u64,
}

/// Result of executing an atomic command batch via `WmState::apply_transaction`.
#[derive(Debug, Clone)]
pub struct TransactionOutcome {
    pub label: String,
    pub checkpoint_id: Option<u64>,
    pub diff: LayoutDiff,
    pub events: Vec<WmEvent>,
    /// How many of the commands succeeded.
    pub applied_commands: usize,
    /// The commands that had no effect: their place in the list, and why.
    pub failures: Vec<(usize, String)>,
}

/// What a list of commands would do (see `WmState::preview_commands`).
#[derive(Debug, Clone)]
pub struct CommandPreview {
    pub diff: LayoutDiff,
    /// The commands that would have no effect: their place in the list, and why.
    pub failures: Vec<(usize, String)>,
    /// Names of the workspaces that anything would change on, that windows would leave or enter,
    /// or that would get focus.
    pub touched_workspaces: BTreeSet<String>,
}

/// Result of stepping backwards (`undo`) or forwards (`redo`) through `WmHistory`.
#[derive(Debug, Clone)]
pub struct HistoryStepOutcome {
    pub entry: HistoryEntrySummary,
    pub diff: LayoutDiff,
    pub events: Vec<WmEvent>,
}

/// Structural snapshot of `WmState` captured at transaction and timeline boundaries.
///
/// Intentionally excludes `WmHistory` (preventing recursive growth) and `ConfigureTracker`
/// (preserving monotonic Wayland configure serials across undo/redo and time-travel restore).
#[derive(Debug, Clone, PartialEq)]
pub struct WmSnapshot {
    pub next_output_id: u64,
    pub next_workspace_id: u64,
    pub next_node_id: u64,
    pub next_window_id: u64,
    pub next_focus_seq: u64,
    pub outputs: BTreeMap<OutputId, Output>,
    pub workspaces: BTreeMap<WorkspaceId, Workspace>,
    pub containers: BTreeMap<NodeId, Container>,
    pub window_to_node: BTreeMap<WindowId, NodeId>,
    pub scratchpad: Vec<NodeId>,
    pub focused_output: Option<OutputId>,
    pub focused_node: Option<NodeId>,
    pub inner_gap: f32,
    pub outer_gap: f32,
    pub default_layout: LayoutMode,
    pub active_binding_mode: String,
    pub layer_effects: BTreeMap<String, LayerEffects>,
}

impl WmSnapshot {
    #[must_use]
    pub fn capture(wm: &WmState) -> Self {
        Self {
            next_output_id: wm.next_output_id_raw(),
            next_workspace_id: wm.next_workspace_id_raw(),
            next_node_id: wm.next_node_id_raw(),
            next_window_id: wm.next_window_id_raw(),
            next_focus_seq: wm.next_focus_seq_raw(),
            outputs: wm.outputs.clone(),
            workspaces: wm.workspaces.clone(),
            containers: wm.containers.clone(),
            window_to_node: wm.window_to_node.clone(),
            scratchpad: wm.scratchpad.clone(),
            focused_output: wm.focused_output,
            focused_node: wm.focused_node,
            inner_gap: wm.inner_gap,
            outer_gap: wm.outer_gap,
            default_layout: wm.default_layout,
            active_binding_mode: wm.active_binding_mode.clone(),
            layer_effects: wm.layer_effects.clone(),
        }
    }

    #[must_use]
    pub fn focused_window(&self) -> Option<WindowId> {
        let node_id = self.focused_node?;
        self.containers
            .get(&node_id)
            .and_then(Container::as_leaf)
            .map(|m| m.window)
    }

    #[must_use]
    pub fn workspace_count(&self) -> usize {
        self.workspaces.len()
    }

    #[must_use]
    pub fn window_count(&self) -> usize {
        self.window_to_node.len()
    }

    #[must_use]
    pub fn active_workspace_id(&self) -> Option<WorkspaceId> {
        let oid = self.focused_output?;
        self.outputs.get(&oid).map(|o| o.active_workspace)
    }

    #[must_use]
    pub fn active_workspace_name(&self) -> Option<&str> {
        let ws_id = self.active_workspace_id()?;
        self.workspaces.get(&ws_id).map(|w| w.name.as_str())
    }

    #[must_use]
    pub fn window_rect(&self, window: WindowId) -> Option<Rect> {
        let nid = *self.window_to_node.get(&window)?;
        self.containers.get(&nid).map(|c| c.rect)
    }

    #[must_use]
    pub fn window_workspace(&self, window: WindowId) -> Option<WorkspaceId> {
        let nid = *self.window_to_node.get(&window)?;
        self.containers.get(&nid).map(|c| c.workspace)
    }

    /// Return all visible (non-scratchpad, non-empty) window rects on `workspace`, sorted by
    /// `WindowId` for deterministic scene projection.
    #[must_use]
    pub fn workspace_window_rects(&self, workspace: WorkspaceId) -> Vec<(WindowId, Rect)> {
        let mut out: Vec<(WindowId, Rect)> = self
            .window_to_node
            .iter()
            .filter_map(|(&win, &nid)| {
                let c = self.containers.get(&nid)?;
                if c.workspace != workspace || self.is_hidden(nid) || c.rect.is_empty() {
                    return None;
                }
                Some((win, c.rect))
            })
            .collect();
        out.sort_by_key(|(w, _)| w.raw());
        out
    }

    /// The container directly on the workspace or in the scratchpad that `id` is in.
    fn toplevel(&self, id: NodeId) -> NodeId {
        let mut top = id;
        while let Some(parent) = self.containers.get(&top).and_then(|c| c.parent)
            && self
                .containers
                .get(&parent)
                .is_some_and(|p| p.parent.is_some())
        {
            top = parent;
        }
        top
    }

    /// Whether `id` floats, itself or as part of a floating container.
    #[must_use]
    pub fn is_floating(&self, id: NodeId) -> bool {
        self.containers
            .get(&self.toplevel(id))
            .is_some_and(|c| c.floating)
    }

    /// Whether `id` is in the scratchpad and not shown.
    #[must_use]
    pub fn is_hidden(&self, id: NodeId) -> bool {
        let top = self.toplevel(id);
        self.scratchpad.contains(&top)
            && self
                .containers
                .get(&top)
                .and_then(|c| self.workspaces.get(&c.workspace))
                .is_none_or(|ws| !ws.floating.contains(&top))
    }

    #[must_use]
    pub fn structural_eq(&self, other: &Self) -> bool {
        let containers_eq = self.containers.len() == other.containers.len()
            && self
                .containers
                .iter()
                .zip(other.containers.iter())
                .all(|((k1, c1), (k2, c2))| k1 == k2 && c1.structural_eq(c2));
        // Screen power is not part of the layout, so it makes no undo step (see `restore_snapshot`).
        let outputs_eq = self.outputs.len() == other.outputs.len()
            && self
                .outputs
                .iter()
                .zip(other.outputs.iter())
                .all(|((k1, o1), (k2, o2))| {
                    k1 == k2
                        && *o1
                            == Output {
                                power: o1.power,
                                ..o2.clone()
                            }
                });
        outputs_eq
            && self.workspaces == other.workspaces
            && containers_eq
            && self.window_to_node == other.window_to_node
            && self.scratchpad == other.scratchpad
            && self.focused_output == other.focused_output
            && self.focused_node == other.focused_node
            && (self.inner_gap - other.inner_gap).abs() < 1e-4
            && (self.outer_gap - other.outer_gap).abs() < 1e-4
            && self.default_layout == other.default_layout
            && self.active_binding_mode == other.active_binding_mode
            && self.layer_effects == other.layer_effects
    }

    fn workspace_name(&self, id: WorkspaceId) -> Option<String> {
        self.workspaces.get(&id).map(|w| w.name.clone())
    }

    /// See [`CommandPreview::touched_workspaces`]. Focus order alone does not count.
    pub(crate) fn touched_workspaces(&self, after: &Self, diff: &LayoutDiff) -> BTreeSet<String> {
        let mut touched = BTreeSet::new();
        let nodes: BTreeSet<&NodeId> = self
            .containers
            .keys()
            .chain(after.containers.keys())
            .collect();
        for id in nodes {
            let (old, new) = (self.containers.get(id), after.containers.get(id));
            let same = match (old, new) {
                (Some(old), Some(new)) => old.structural_eq(new),
                _ => false,
            };
            if !same {
                touched.extend(old.and_then(|c| self.workspace_name(c.workspace)));
                touched.extend(new.and_then(|c| after.workspace_name(c.workspace)));
            }
        }
        for id in self.workspaces.keys().chain(after.workspaces.keys()) {
            let (old, new) = (self.workspace_name(*id), after.workspace_name(*id));
            if old != new {
                touched.extend(old);
                touched.extend(new);
            }
        }
        for change in &diff.workspace_changes {
            touched.extend(change.after.clone());
        }
        if self.focused_node != after.focused_node {
            let focused = after.focused_node.and_then(|n| after.containers.get(&n));
            touched.extend(focused.and_then(|c| after.workspace_name(c.workspace)));
        }
        for window in &diff.close_requests {
            let ws = self.window_workspace(*window);
            touched.extend(ws.and_then(|ws| self.workspace_name(ws)));
        }
        touched
    }

    #[must_use]
    pub fn diff_against(&self, after: &Self, events: &[WmEvent]) -> LayoutDiff {
        let mut window_changes = Vec::new();
        let mut opened_windows = Vec::new();
        let mut closed_windows = Vec::new();

        for (&win, &before_node_id) in &self.window_to_node {
            match after.window_to_node.get(&win) {
                Some(&after_node_id) => {
                    let Some(before_c) = self.containers.get(&before_node_id) else {
                        continue;
                    };
                    let Some(after_c) = after.containers.get(&after_node_id) else {
                        continue;
                    };
                    let before_floating = self.is_floating(before_node_id);
                    let after_floating = after.is_floating(after_node_id);
                    let before_fullscreen = before_c.fullscreen.is_fullscreen();
                    let after_fullscreen = after_c.fullscreen.is_fullscreen();

                    let rect_changed = !before_c.rect.approx_eq(after_c.rect, 0.25);
                    let ws_changed = before_c.workspace != after_c.workspace;
                    let mode_changed =
                        before_floating != after_floating || before_fullscreen != after_fullscreen;

                    if rect_changed || ws_changed || mode_changed {
                        window_changes.push(WindowRectDiff {
                            window: win,
                            before: before_c.rect,
                            after: after_c.rect,
                            before_workspace: Some(before_c.workspace),
                            after_workspace: Some(after_c.workspace),
                            before_floating,
                            after_floating,
                            before_fullscreen,
                            after_fullscreen,
                        });
                    }
                }
                None => closed_windows.push(win),
            }
        }

        for &win in after.window_to_node.keys() {
            if !self.window_to_node.contains_key(&win) {
                opened_windows.push(win);
            }
        }

        let mut workspace_changes = Vec::new();
        let mut output_ids: Vec<OutputId> = self
            .outputs
            .keys()
            .chain(after.outputs.keys())
            .copied()
            .collect();
        output_ids.sort();
        output_ids.dedup();
        for oid in output_ids {
            let before_name = self
                .outputs
                .get(&oid)
                .and_then(|o| self.workspaces.get(&o.active_workspace))
                .map(|w| w.name.clone());
            let after_name = after
                .outputs
                .get(&oid)
                .and_then(|o| after.workspaces.get(&o.active_workspace))
                .map(|w| w.name.clone());
            if before_name != after_name {
                workspace_changes.push(WorkspaceChange {
                    output: oid,
                    before: before_name,
                    after: after_name,
                });
            }
        }

        let mut spawn_requests = Vec::new();
        let mut close_requests = Vec::new();
        let mut overview_toggled = false;
        for ev in events {
            match ev {
                WmEvent::SpawnRequested(cmd) => spawn_requests.push(cmd.clone()),
                WmEvent::WindowCloseRequested { window } => close_requests.push(*window),
                WmEvent::OverviewToggled => overview_toggled = true,
                _ => {}
            }
        }

        let focus_before = self.focused_window();
        let focus_after = after.focused_window();
        let changed = !self.structural_eq(after)
            || !spawn_requests.is_empty()
            || !close_requests.is_empty()
            || overview_toggled;

        LayoutDiff {
            window_changes,
            focus_before,
            focus_after,
            workspace_changes,
            opened_windows,
            closed_windows,
            spawn_requests,
            close_requests,
            overview_toggled,
            changed,
        }
    }
}

/// Opaque rollback checkpoint token captured before a multi-step workflow so any mid-workflow
/// failure can deterministically restore the prior `WmState` (and `WmHistory` depth).
#[derive(Debug, Clone)]
pub struct WmRollbackToken {
    pub(crate) snapshot: WmSnapshot,
    pub(crate) history: WmHistory,
}

/// One checkpoint entry stored in `WmHistory`.
#[derive(Debug, Clone)]
pub struct WmCheckpoint {
    pub summary: HistoryEntrySummary,
    pub(crate) snapshot: WmSnapshot,
}

/// Bounded undo/redo journal owned by `WmState`.
#[derive(Debug, Clone)]
pub struct WmHistory {
    capacity: usize,
    next_id: u64,
    undo_stack: VecDeque<WmCheckpoint>,
    redo_stack: VecDeque<WmCheckpoint>,
}

impl Default for WmHistory {
    fn default() -> Self {
        Self::new(DEFAULT_HISTORY_CAPACITY)
    }
}

impl WmHistory {
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            next_id: 1,
            undo_stack: VecDeque::new(),
            redo_stack: VecDeque::new(),
        }
    }

    #[must_use]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    #[must_use]
    pub fn undo_depth(&self) -> usize {
        self.undo_stack.len()
    }

    #[must_use]
    pub fn redo_depth(&self) -> usize {
        self.redo_stack.len()
    }

    /// Undo stack summaries ordered from oldest to most recent.
    #[must_use]
    pub fn undo_entries(&self) -> Vec<HistoryEntrySummary> {
        self.undo_stack.iter().map(|c| c.summary.clone()).collect()
    }

    /// Redo stack summaries ordered from oldest to next-to-redo.
    #[must_use]
    pub fn redo_entries(&self) -> Vec<HistoryEntrySummary> {
        self.redo_stack.iter().map(|c| c.summary.clone()).collect()
    }

    pub fn clear(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
    }

    pub(crate) fn push_undo(
        &mut self,
        label: String,
        command_count: usize,
        timestamp_ms: u64,
        snapshot: WmSnapshot,
    ) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        while self.undo_stack.len() >= self.capacity {
            self.undo_stack.pop_front();
        }
        self.undo_stack.push_back(WmCheckpoint {
            summary: HistoryEntrySummary {
                id,
                label,
                command_count,
                timestamp_ms,
            },
            snapshot,
        });
        self.redo_stack.clear();
        id
    }

    pub(crate) fn pop_undo(&mut self) -> Option<WmCheckpoint> {
        self.undo_stack.pop_back()
    }

    pub(crate) fn push_redo(&mut self, checkpoint: WmCheckpoint) {
        while self.redo_stack.len() >= self.capacity {
            self.redo_stack.pop_front();
        }
        self.redo_stack.push_back(checkpoint);
    }

    pub(crate) fn pop_redo(&mut self) -> Option<WmCheckpoint> {
        self.redo_stack.pop_back()
    }

    pub(crate) fn push_undo_raw(&mut self, checkpoint: WmCheckpoint) {
        while self.undo_stack.len() >= self.capacity {
            self.undo_stack.pop_front();
        }
        self.undo_stack.push_back(checkpoint);
    }
}
