//! The state of the window manager: outputs, workspaces, and the tree of containers on each.
//! What happens to it is in the files below `state/`, and what a command does in `exec/`.

mod event;
mod outputs;
mod rules;
mod run;
mod transactions;
mod windows;

use std::collections::{BTreeMap, BTreeSet};

use poise_desktop::Insets;
use poise_math::{Point, Rect};
use poise_shell::{Edges, InputDeviceInfo};

use crate::command::{CommandError, parse_workspace_num};
use crate::exec::FocusWrapping;
use crate::gaps::{Gaps, OwnGaps, SideGaps};
use crate::glass::LayerEffects;
use crate::history::WmHistory;
use crate::homes::OutputRef;
use crate::id::{NodeId, OutputId, WindowId, WorkspaceId};
use crate::layout::{
    DEFAULT_TAB_BAR_HEIGHT, LayoutEngineKind, Spacing, arrange_workspace, layout_subtree,
};
use crate::tree::{
    BindingEventInfo, Container, ContainerKind, FullscreenMode, HideEdgeBorders, LayoutMode,
    Output, SmartBorders, SmartGaps, WindowAssignRule, WindowRule, Workspace,
};
use crate::tree_ops::PendingChanges;
use crate::workspace_ops::{BoundWorkspace, WorkspaceAssignment};
use crate::workspace_transform::{WorkspaceTransform, WorkspaceTransformTarget};

pub use event::{ClosedWindow, ClosedWorkspace, ContainerChange, ContainerContext, WmEvent};
pub use windows::OpenWindowOptions;

/// Reads the config as a reload would and says what is wrong with it. The WM knows no file, so
/// the shell gives it this; without it a `reload` always goes on.
#[derive(Clone, Default)]
pub struct ConfigCheck(pub Option<std::sync::Arc<dyn Fn() -> Result<(), String> + Send + Sync>>);

impl std::fmt::Debug for ConfigCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ConfigCheck({})", self.0.is_some())
    }
}

/// Pure, deterministic window manager state.
#[derive(Debug, Clone)]
pub struct WmState {
    next_output_id: u64,
    next_workspace_id: u64,
    next_node_id: u64,
    /// One above every window id the WM has been given. The engine gives the ids out
    /// (`poise_shell::World`); this only says how far they went, for sessions and tests.
    next_window_id: u64,

    pub outputs: BTreeMap<OutputId, Output>,
    pub workspaces: BTreeMap<WorkspaceId, Workspace>,
    pub containers: BTreeMap<NodeId, Container>,
    pub window_to_node: BTreeMap<WindowId, NodeId>,
    /// Containers in the scratchpad, hidden or shown, next one to show first. Use
    /// [`Self::is_scratchpad_hidden`] to tell whether one is on a workspace now.
    pub scratchpad: Vec<NodeId>,

    pub focused_output: Option<OutputId>,
    /// The focused container; the root of the workspace when that itself is focused (after
    /// `focus parent`), and `None` on a workspace without windows.
    pub focused_node: Option<NodeId>,
    /// Next value of [`Container::focus_seq`].
    pub(crate) next_focus_seq: u64,
    /// Workspaces that had the focus themselves last, and not something on them.
    pub(crate) focused_whole: BTreeSet<WorkspaceId>,
    /// What `focus <direction>` does at the edge (sway `focus_wrapping`).
    pub focus_wrapping: FocusWrapping,
    /// Where the pointer is, for `move position pointer`. Set by the backend.
    pub pointer: Option<Point>,
    pub(crate) pending: PendingChanges,
    /// What the last `[criteria]` selected, for the commands after a `,`.
    criteria_matches: Vec<NodeId>,
    pub inner_gap: f32,
    pub outer_gap: f32,
    /// Where the outer gap differs by side, on all workspaces.
    pub side_gaps: SideGaps,
    /// `workspace <name> gaps ...`, by name.
    pub workspace_gaps: BTreeMap<String, OwnGaps>,
    /// Sway `smart_gaps on|off|inverse_outer`.
    pub smart_gaps: SmartGaps,
    /// Configured default tiled border width in logical pixels (reported in IPC `current_border_width`).
    pub border_width: f32,
    /// Optional floating border width (`default_floating_border`); `None` inherits `border_width`.
    pub floating_border_width: Option<f32>,
    /// Sway `smart_borders on|no_gaps|off`.
    pub smart_borders: SmartBorders,
    /// Sway `hide_edge_borders none|smart|smart_no_gaps`.
    pub hide_edge_borders: HideEdgeBorders,
    /// SwayFX `smart_corner_radius`: a window that fills the screen has square corners.
    pub smart_corner_radius: bool,
    /// What each setting is now, for the text of a command that is refused. Set with the config.
    pub settings_now: std::sync::Arc<BTreeMap<String, String>>,
    /// Sway `workspace_auto_back_and_forth yes|no`.
    pub workspace_auto_back_and_forth: bool,
    /// Sway `floating_minimum_size <w> x <h>` (`-1` = default `75x50`, `0` = unbounded).
    pub floating_min_size: (i32, i32),
    /// Sway `floating_maximum_size <w> x <h>` (`-1` = output bounds, `0` = unbounded).
    pub floating_max_size: (i32, i32),
    /// Reserved logical height for a single tab/stack title bar row (`0.0` disables tab bars).
    pub tab_bar_height: f32,
    /// Hide the tab/stack title bar on single-child tabbed or stacked containers (`hide_lone_tab`).
    pub hide_lone_tab: bool,
    /// Global default blur toggle (used when evaluating per-window `blur toggle`).
    pub default_blur_enabled: bool,
    /// Global default shadow toggle (used when evaluating per-window `shadows toggle`).
    pub default_shadows_enabled: bool,
    pub default_layout: LayoutMode,
    pub active_binding_mode: String,
    /// Per-layer-shell-namespace glass & blur material state (Posture `layer_effects`).
    pub layer_effects: BTreeMap<String, LayerEffects>,
    pub private_layers: crate::private::PrivateLayers,
    /// Per-workspace compositor-side presentation transforms (`workspace_transform` command).
    pub workspace_transforms: BTreeMap<WorkspaceId, WorkspaceTransform>,
    next_transform_revision: u64,
    /// `for_window [...]` rules applied on window open & metadata updates.
    pub window_rules: Vec<WindowRule>,
    /// Indices of `window_rules` already executed for each window (Sway `for_window` executes
    /// each matching rule at most once per container).
    applied_window_rules: BTreeMap<WindowId, BTreeSet<usize>>,
    /// Sway `assign [criteria] [→] [number] <workspace>` rules evaluated on window open/metadata.
    pub window_assigns: Vec<WindowAssignRule>,
    /// Windows that have already matched an `assign` rule (applied at most once per window).
    applied_window_assigns: BTreeSet<WindowId>,
    /// `workspace "<name>" output <outputs...>` assignments, in config order.
    pub workspace_outputs: Vec<WorkspaceAssignment>,
    /// Workspaces that key bindings switch to, in config order (names for new outputs).
    pub workspace_bindings: Vec<BoundWorkspace>,
    /// Name of the workspace that was active before this one (`workspace back_and_forth`).
    pub(crate) previous_workspace: Option<String>,
    /// ID of the workspace that was active before the current one (for Sway IPC `workspace.old`).
    pub previous_workspace_id: Option<WorkspaceId>,
    /// Monotonic counter incremented on structural layout changes (not pure focus hovers).
    pub layout_rev: u64,
    /// Active floating toplevel undergoing interactive drag/resize, if any.
    pub(crate) active_floating_drag: Option<NodeId>,
    /// Where `active_floating_drag` goes back to.
    pub(crate) floating_drag_home: Option<crate::exec::floating::DragHome>,
    /// The tile that the pointer carries, if any.
    pub(crate) tiled_drag: Option<crate::tiled_drag::TiledDrag>,
    /// The tiled container the user moved last: drawn above the other tiles while it passes
    /// them, and left there, where at rest it overlaps nothing.
    pub(crate) lifted: Option<NodeId>,
    /// Snap-to-edge of dragged floating windows (`floating_snap`).
    pub snap: crate::snap::Snap,
    /// Live trigger metadata for the currently executing keybinding (`nop <payload>`).
    pub active_binding_trigger: Option<BindingEventInfo>,
    /// The input devices for `get_inputs` and `get_seats`, as the engine last told them. Empty
    /// where nobody told.
    pub input_devices: Vec<InputDeviceInfo>,
    /// The binding modes of the config. `mode` takes no other; empty when nobody said.
    pub binding_modes: Vec<String>,
    /// What `reload` asks before it says that it worked.
    pub config_check: ConfigCheck,
    /// Active seat name reported via Sway IPC `get_seats`.
    pub seat_name: String,
    /// Bounded transactional undo/redo checkpoint stack.
    pub history: WmHistory,
    /// Outputs that a workspace belongs to, best first: it was there when they went away. It goes
    /// to a better one when that comes back ([`crate::homes`]). No entry: it belongs where it is.
    pub workspace_home: BTreeMap<WorkspaceId, Vec<OutputRef>>,
    /// Workspace that was visible on an output when it went away.
    pub output_last_active: BTreeMap<OutputRef, WorkspaceId>,
    /// Outputs that were powered off when they went away. Many monitors drop their link in
    /// standby: such an output comes back powered off, until a `power on` covers its name.
    pub output_powered_off: BTreeSet<OutputRef>,
    /// Connected but disabled outputs (listed by `get_outputs` with `active: false`).
    pub disabled_outputs: Vec<crate::output::DisabledOutput>,
    /// Monotonic counter bumped whenever an incremental `resize grow|shrink` command runs.
    /// Used by `SceneReconciler` to animate all affected siblings in lockstep on the resize spring.
    pub resize_command_seq: u64,
    /// Counts the times the user chose, with a split command, the side that the next window opens
    /// at. A look shows it then.
    pub split_command_seq: u64,
    /// Leaf windows resized by the latest incremental `resize grow|shrink` command.
    pub last_resized_windows: BTreeSet<WindowId>,
    /// The container that the latest resize command changed, and the edges it moved.
    pub(crate) last_resize: Option<(NodeId, Edges)>,
    /// The edges the pointer holds of `active_floating_drag`; none while it moves it.
    pub(crate) held_edges: Edges,
    /// The edges between tiles that the pointer is on or holds ([`crate::seams`]).
    pub(crate) seam_grip: Option<crate::seams::SeamGrip>,
    /// What was there when the pointer took hold of them.
    pub(crate) seam_before: Option<Box<crate::history::WmSnapshot>>,
    pub(crate) clock_ms: u64,
}

impl Default for WmState {
    fn default() -> Self {
        Self::new()
    }
}

impl WmState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_output_id: 1,
            next_workspace_id: 1,
            next_node_id: 1,
            next_window_id: 1,
            outputs: BTreeMap::new(),
            workspaces: BTreeMap::new(),
            containers: BTreeMap::new(),
            window_to_node: BTreeMap::new(),
            scratchpad: Vec::new(),
            focused_output: None,
            focused_node: None,
            next_focus_seq: 1,
            focused_whole: BTreeSet::new(),
            focus_wrapping: FocusWrapping::default(),
            pointer: None,
            pending: PendingChanges::default(),
            criteria_matches: Vec::new(),
            inner_gap: 0.0,
            outer_gap: 0.0,
            side_gaps: SideGaps::default(),
            workspace_gaps: BTreeMap::new(),
            smart_gaps: SmartGaps::Off,
            border_width: 2.0,
            floating_border_width: None,
            smart_borders: SmartBorders::Off,
            hide_edge_borders: HideEdgeBorders::None,
            smart_corner_radius: false,
            settings_now: Default::default(),
            workspace_auto_back_and_forth: false,
            floating_min_size: (75, 50),
            floating_max_size: (-1, -1),
            tab_bar_height: DEFAULT_TAB_BAR_HEIGHT,
            hide_lone_tab: false,
            default_blur_enabled: false,
            default_shadows_enabled: false,
            default_layout: LayoutMode::SplitH,
            active_binding_mode: "default".to_string(),
            layer_effects: BTreeMap::new(),
            private_layers: crate::private::PrivateLayers::default(),
            workspace_transforms: BTreeMap::new(),
            next_transform_revision: 1,
            window_rules: Vec::new(),
            applied_window_rules: BTreeMap::new(),
            window_assigns: Vec::new(),
            applied_window_assigns: BTreeSet::new(),
            workspace_outputs: Vec::new(),
            workspace_bindings: Vec::new(),
            previous_workspace: None,
            previous_workspace_id: None,
            layout_rev: 0,
            active_floating_drag: None,
            floating_drag_home: None,
            tiled_drag: None,
            lifted: None,
            snap: crate::snap::Snap::default(),
            active_binding_trigger: None,
            input_devices: Vec::new(),
            binding_modes: Vec::new(),
            config_check: ConfigCheck::default(),
            seat_name: "seat0".to_string(),
            history: WmHistory::default(),
            workspace_home: BTreeMap::new(),
            output_last_active: BTreeMap::new(),
            output_powered_off: BTreeSet::new(),
            disabled_outputs: Vec::new(),
            resize_command_seq: 0,
            split_command_seq: 0,
            last_resized_windows: BTreeSet::new(),
            last_resize: None,
            held_edges: Edges::NONE,
            seam_grip: None,
            seam_before: None,
            clock_ms: 0,
        }
    }

    pub(crate) const fn next_output_id_raw(&self) -> u64 {
        self.next_output_id
    }

    pub(crate) const fn next_workspace_id_raw(&self) -> u64 {
        self.next_workspace_id
    }

    pub(crate) const fn next_node_id_raw(&self) -> u64 {
        self.next_node_id
    }

    pub(crate) const fn next_focus_seq_raw(&self) -> u64 {
        self.next_focus_seq
    }

    pub(crate) const fn next_window_id_raw(&self) -> u64 {
        self.next_window_id
    }

    pub fn set_gaps(&mut self, inner_gap: f32, outer_gap: f32) -> Vec<WmEvent> {
        self.inner_gap = inner_gap.max(0.0);
        self.outer_gap = outer_gap;
        self.side_gaps = SideGaps::default();
        self.relayout_all()
    }

    /// Lay every workspace out again, after a setting changed.
    pub fn relayout_all(&mut self) -> Vec<WmEvent> {
        let mut events = Vec::new();
        let ws_ids: Vec<WorkspaceId> = self.workspaces.keys().copied().collect();
        for ws_id in ws_ids {
            self.relayout_workspace(ws_id, &mut events);
        }
        events
    }

    pub fn set_tab_bar_height(&mut self, height: f32) -> Vec<WmEvent> {
        let clamped = height.max(0.0);
        if (self.tab_bar_height - clamped).abs() < 0.01 {
            return Vec::new();
        }
        self.tab_bar_height = clamped;
        let mut events = Vec::new();
        let ws_ids: Vec<WorkspaceId> = self.workspaces.keys().copied().collect();
        for ws_id in ws_ids {
            self.relayout_workspace(ws_id, &mut events);
        }
        events
    }

    pub fn set_hide_lone_tab(&mut self, hide: bool) -> Vec<WmEvent> {
        if self.hide_lone_tab == hide {
            return Vec::new();
        }
        self.hide_lone_tab = hide;
        let mut events = Vec::new();
        let ws_ids: Vec<WorkspaceId> = self.workspaces.keys().copied().collect();
        for ws_id in ws_ids {
            self.relayout_workspace(ws_id, &mut events);
        }
        events
    }

    /// Number of tiled leaf windows on `ws_id` (excluding floating and hidden scratchpad windows).
    #[must_use]
    pub fn tiled_window_count(&self, ws_id: WorkspaceId) -> usize {
        let Some(root) = self.root_of(ws_id) else {
            return 0;
        };
        self.subtree(root)
            .into_iter()
            .filter(|id| self.is_window(*id))
            .count()
    }

    /// How many windows are on `ws`, also behind tabs and floating.
    #[must_use]
    pub fn window_count_on(&self, ws: WorkspaceId) -> usize {
        let on = |id: &&NodeId| self.workspace_of(**id) == Some(ws);
        let nodes = self.window_to_node.values().filter(on);
        nodes.filter(|id| !self.is_scratchpad_hidden(**id)).count()
    }

    #[must_use]
    pub fn window_title(&self, window: WindowId) -> Option<&str> {
        let id = self.window_to_node.get(&window)?;
        self.containers.get(id)?.as_leaf().map(|m| m.title.as_str())
    }

    /// Width of the border of `id` when it is shown, whatever `border none`, fullscreen or smart
    /// borders say: the floating border for a floating container, else the theme's.
    #[must_use]
    pub fn border_thickness(&self, id: NodeId) -> f32 {
        let own = self
            .containers
            .get(&id)
            .and_then(|c| c.as_leaf()?.border_width);
        let floating = self.floating_border_width.filter(|_| self.is_floating(id));
        own.or(floating).unwrap_or(self.border_width).max(0.0)
    }

    /// Effective border width in logical pixels for container `id`, honoring `border_none`,
    /// `default_floating_border`, `smart_borders`, `hide_edge_borders`, and fullscreen state.
    #[must_use]
    pub fn effective_border_width(&self, id: NodeId) -> f32 {
        let Some(c) = self.containers.get(&id) else {
            return self.border_width.max(0.0);
        };
        if c.fullscreen.is_fullscreen() {
            return 0.0;
        }
        if c.as_leaf().is_some_and(|m| m.border_none) {
            return 0.0;
        }
        if self.is_floating(id) {
            return self.border_thickness(id);
        }
        let tiled_count = self.tiled_window_count(c.workspace);
        if tiled_count <= 1 {
            let effective_gaps_zero = { self.effective_workspace_gaps(c.workspace).is_none() };
            let suppress = match self.smart_borders {
                SmartBorders::On => true,
                SmartBorders::NoGaps => effective_gaps_zero,
                SmartBorders::Off => false,
            } || match self.hide_edge_borders {
                HideEdgeBorders::Smart => true,
                HideEdgeBorders::SmartNoGaps => effective_gaps_zero,
                _ => false,
            };
            if suppress {
                return 0.0;
            }
        }
        self.border_thickness(id)
    }

    /// Effective `(inner_gap, outer_gap)` for `ws_id`, applying Sway's `smart_gaps` policy.
    #[must_use]
    pub fn effective_workspace_gaps(&self, ws_id: WorkspaceId) -> Gaps {
        let gaps = self.set_gaps_of(ws_id);
        let lone_tiled = self.tiled_window_count(ws_id) <= 1;
        match self.smart_gaps {
            SmartGaps::Off => gaps,
            SmartGaps::On => {
                if lone_tiled {
                    Gaps::default()
                } else {
                    gaps
                }
            }
            SmartGaps::InverseOuter => {
                if lone_tiled {
                    Gaps { inner: 0.0, ..gaps }
                } else {
                    Gaps::even(gaps.inner, 0.0)
                }
            }
        }
    }

    pub fn set_clock_ms(&mut self, now_ms: u64) {
        self.clock_ms = now_ms;
    }

    fn alloc_output_id(&mut self) -> OutputId {
        let id = OutputId(self.next_output_id);
        self.next_output_id += 1;
        id
    }

    fn alloc_workspace_id(&mut self) -> WorkspaceId {
        let id = WorkspaceId(self.next_workspace_id);
        self.next_workspace_id += 1;
        id
    }

    pub(crate) fn alloc_node_id(&mut self) -> NodeId {
        let id = NodeId(self.next_node_id);
        self.next_node_id += 1;
        id
    }

    /// For tests: the id that the engine would give the next window. The WM never takes one by
    /// itself.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub const fn fresh_window_id(&self) -> WindowId {
        WindowId(self.next_window_id)
    }

    /// Layout of a new workspace. With `workspace_layout tabbed|stacking` the workspace is split
    /// and the containers in it get that layout (see `insert_tiling`), as in sway.
    pub(crate) fn initial_layout(&self, output: Option<OutputId>) -> LayoutMode {
        let portrait = output
            .and_then(|o| self.outputs.get(&o))
            .is_some_and(|o| o.rect.h > o.rect.w);
        match self.default_layout {
            LayoutMode::SplitV => LayoutMode::SplitV,
            _ if portrait => LayoutMode::SplitV,
            _ => LayoutMode::SplitH,
        }
    }

    fn create_workspace_internal(&mut self, name: String, output: Option<OutputId>) -> WorkspaceId {
        let ws_id = self.alloc_workspace_id();
        let root_id = self.alloc_node_id();
        let num = parse_workspace_num(&name);
        let resolved_output = self.assigned_output(&name).or(output);

        self.containers.insert(
            root_id,
            Container::new_branch(root_id, ws_id, self.initial_layout(resolved_output)),
        );
        self.workspaces.insert(
            ws_id,
            Workspace {
                id: ws_id,
                name,
                num,
                output: resolved_output,
                root: root_id,
                floating: Vec::new(),
                layout_engine: LayoutEngineKind::ManualTree,
                engine_state: Default::default(),
                gaps: OwnGaps::default(),
                title: None,
            },
        );
        ws_id
    }

    /// A new workspace `name` on `output`, which does not show it yet.
    pub(crate) fn create_workspace_on(&mut self, name: String, output: OutputId) -> WorkspaceId {
        self.create_workspace_internal(name, Some(output))
    }

    /// Look up a workspace id by exact name.
    #[must_use]
    pub fn find_workspace_by_name(&self, name: &str) -> Option<WorkspaceId> {
        self.workspaces
            .values()
            .find(|w| w.name == name)
            .map(|w| w.id)
    }

    pub(crate) fn apply_workspace_transform(
        &mut self,
        target: &WorkspaceTransformTarget,
        scale: f32,
        alpha: f32,
        dx: f32,
        dy: f32,
        events: &mut Vec<WmEvent>,
    ) -> Result<(), CommandError> {
        let ws_id = match target {
            WorkspaceTransformTarget::Current => self.active_workspace_id().ok_or_else(|| {
                CommandError::Failed("workspace_transform: no workspace 'current'".to_string())
            })?,
            WorkspaceTransformTarget::Name(name) => {
                self.find_workspace_by_name(name).ok_or_else(|| {
                    CommandError::Failed(format!("workspace_transform: no workspace '{name}'"))
                })?
            }
        };
        if self.workspace_output_rect(ws_id).is_none() {
            return Ok(());
        }
        let shown = self.is_workspace_shown(ws_id);
        let rev = self.next_transform_revision;
        self.next_transform_revision = self.next_transform_revision.wrapping_add(1).max(1);
        let entry = self.workspace_transforms.entry(ws_id).or_default();
        if entry.apply(shown, scale, alpha, dx, dy, rev) {
            events.push(WmEvent::WorkspaceTransformUpdated { workspace: ws_id });
        }
        Ok(())
    }

    /// Active workspace on the currently focused output (creating one if needed).
    #[must_use]
    pub fn active_workspace_id(&self) -> Option<WorkspaceId> {
        let out_id = self.focused_output?;
        self.outputs.get(&out_id).map(|o| o.active_workspace)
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
    pub fn window_rect(&self, window: WindowId) -> Option<Rect> {
        let node_id = *self.window_to_node.get(&window)?;
        self.containers.get(&node_id).map(|c| c.rect)
    }

    #[must_use]
    pub fn window_workspace(&self, window: WindowId) -> Option<WorkspaceId> {
        let node_id = *self.window_to_node.get(&window)?;
        self.containers.get(&node_id).map(|c| c.workspace)
    }

    /// The output that `window` belongs to: that of its workspace, also while it is hidden. A
    /// window in the scratchpad belongs to the output it was on last.
    #[must_use]
    pub fn window_output(&self, window: WindowId) -> Option<OutputId> {
        let &id = self.window_to_node.get(&window)?;
        if self.is_scratchpad_hidden(id) {
            let area = self.containers.get(&self.toplevel(id))?.scratchpad_area;
            if let Some(out) = self.outputs.values().find(|o| o.rect == area) {
                return Some(out.id);
            }
        }
        self.workspaces.get(&self.window_workspace(window)?)?.output
    }

    #[must_use]
    pub fn is_workspace_shown(&self, ws_id: WorkspaceId) -> bool {
        self.workspaces
            .get(&ws_id)
            .and_then(|w| self.outputs.get(&w.output?))
            .is_some_and(|o| o.active_workspace == ws_id)
    }

    #[must_use]
    pub fn workspace_output_rect(&self, ws_id: WorkspaceId) -> Option<Rect> {
        let ws = self.workspaces.get(&ws_id)?;
        let out = self.outputs.get(&ws.output?)?;
        Some(out.rect)
    }

    /// Whether `window` would be drawn if its workspace were on screen (not scratchpad-hidden,
    /// not obstructed by a fullscreen container, and not behind an inactive tab/stack sibling).
    #[must_use]
    pub fn is_window_visible_on_workspace(&self, window: WindowId) -> bool {
        let Some(&id) = self.window_to_node.get(&window) else {
            return false;
        };
        if self.is_scratchpad_hidden(id) || self.obstructing_fullscreen(id).is_some() {
            return false;
        }
        // Below tabs and stacks, only the active branch of each shows. Nothing outside of a
        // fullscreen container matters to what is in it.
        let top = self.fullscreen_ancestor(id);
        let mut child = id;
        while Some(child) != top
            && let Some(parent) = self.parent(child)
        {
            if self.layout_of(parent).is_some_and(|l| !l.is_split())
                && self.active_child(parent) != Some(child)
            {
                return false;
            }
            child = parent;
        }
        true
    }

    #[must_use]
    pub fn is_window_visible(&self, window: WindowId) -> bool {
        if !self.is_window_visible_on_workspace(window) {
            return false;
        }
        let Some(&id) = self.window_to_node.get(&window) else {
            return false;
        };
        let ws = self.containers[&id].workspace;
        // Nothing that is covered gets here.
        let covers_all = self.global_fullscreen().is_some();
        covers_all || self.is_workspace_shown(ws)
    }

    /// Find an existing workspace named `name` or create a new user workspace on the focused output.
    pub fn ensure_workspace(&mut self, name: &str) -> WorkspaceId {
        self.find_or_create_workspace(name, false)
    }

    /// New ids must not name anything in a restored session.
    pub(crate) fn raise_ids(&mut self, workspace: u64, node: u64, window: u64) {
        self.next_workspace_id = self.next_workspace_id.max(workspace);
        self.next_node_id = self.next_node_id.max(node);
        self.next_window_id = self.next_window_id.max(window);
    }

    /// The workspace transforms of the last Poise. They are where they were going: nothing enters.
    pub(crate) fn take_transforms(&mut self, from: BTreeMap<WorkspaceId, WorkspaceTransform>) {
        self.workspace_transforms = from;
        self.workspace_transforms
            .retain(|id, _| self.workspaces.contains_key(id));
        for transform in self.workspace_transforms.values_mut() {
            transform.entry_origin = None;
            self.next_transform_revision = self
                .next_transform_revision
                .max(transform.revision.wrapping_add(1));
        }
    }

    /// The rectangle of the floating container that `window` is in.
    #[must_use]
    pub fn floating_rect(&self, window: WindowId) -> Option<Rect> {
        let top = self.toplevel(*self.window_to_node.get(&window)?);
        let c = self.containers.get(&top)?;
        c.floating.then_some(c.floating_rect)
    }

    /// Fullscreen state of the window itself; a window inside a fullscreen container is not.
    #[must_use]
    pub fn is_window_fullscreen(&self, window: WindowId) -> bool {
        self.window_to_node
            .get(&window)
            .is_some_and(|id| self.fullscreen_mode(*id).is_fullscreen())
    }

    /// Make `window` fullscreen on its workspace or not, as asked by its client or a taskbar.
    pub fn set_window_fullscreen(&mut self, window: WindowId, on: bool) -> Vec<WmEvent> {
        let mut events = Vec::new();
        if let Some(&id) = self.window_to_node.get(&window)
            && self.is_window_fullscreen(window) != on
            && !(on && self.is_scratchpad_hidden(id))
        {
            let mode = if on {
                FullscreenMode::Workspace
            } else {
                FullscreenMode::None
            };
            self.set_fullscreen(id, mode, &mut events);
            self.finish_changes(&mut events);
        }
        events
    }

    /// Make `window` fullscreen on `output`, as asked by its client: it moves to the workspace that
    /// shows there. Focus goes along when the window has it and `follow` is set, and stays where
    /// it is otherwise.
    pub fn set_window_fullscreen_on(
        &mut self,
        window: WindowId,
        output: OutputId,
        follow: bool,
    ) -> Vec<WmEvent> {
        let mut events = Vec::new();
        let Some(&id) = self.window_to_node.get(&window) else {
            return events;
        };
        if self.is_scratchpad_hidden(id) || self.fullscreen_mode(id) == FullscreenMode::Global {
            return events;
        }
        let focused = self.focused_node == Some(id);
        let from = self.workspace_of(id);
        let to = self.outputs.get(&output).map(|o| o.active_workspace);
        let moves = from.is_some() && to.is_some() && from != to;
        if let Some(to) = to.filter(|_| moves) {
            let parent = self.parent(id);
            self.move_to_workspace_node(id, to);
            if let Some(parent) = parent {
                self.reap_empty(parent);
            }
            self.set_focus_inactive(id);
        }
        self.set_fullscreen(id, FullscreenMode::Workspace, &mut events);
        if moves && focused && follow {
            self.set_focus(id, &mut events);
        }
        self.finish_changes(&mut events);
        events
    }

    /// Bring the floating container that `window` is in to the front, as on a click.
    pub fn raise_window(&mut self, window: WindowId) -> Vec<WmEvent> {
        let mut events = Vec::new();
        if let Some(&id) = self.window_to_node.get(&window) {
            self.raise_floating(id);
            self.finish_changes(&mut events);
        }
        events
    }

    /// Focus what was last focused on the visible workspace of `output`.
    pub(crate) fn focus_output(&mut self, output: OutputId, events: &mut Vec<WmEvent>) {
        if let Some(id) = self.output_focus(output) {
            self.set_focus(id, events);
        }
    }

    pub(crate) fn find_or_create_workspace(
        &mut self,
        name: &str,
        match_by_number: bool,
    ) -> WorkspaceId {
        if match_by_number && let Some(num) = parse_workspace_num(name) {
            if let Some(ws) = self.workspaces.values().find(|w| w.num == Some(num)) {
                return ws.id;
            }
        }
        if let Some(ws) = self.workspaces.values().find(|w| w.name == name) {
            return ws.id;
        }
        self.create_workspace_internal(name.to_string(), self.focused_output)
    }

    fn focus_workspace(
        &mut self,
        name: &str,
        match_by_number: bool,
        allow_auto_back_and_forth: bool,
        events: &mut Vec<WmEvent>,
    ) -> Result<(), CommandError> {
        if self.global_fullscreen().is_some() {
            return Err(CommandError::failed(
                "Can't switch workspaces while fullscreen global",
            ));
        }
        let mut target_ws_id = self.resolve_workspace_target(name, match_by_number)?;
        let is_relative = matches!(
            name,
            "current" | "next" | "prev" | "next_on_output" | "prev_on_output" | "back_and_forth"
        );
        if allow_auto_back_and_forth
            && self.workspace_auto_back_and_forth
            && !is_relative
            && self.active_workspace_id() == Some(target_ws_id)
            && let Some(prev) = self.previous_workspace.clone()
            && self.workspaces.get(&target_ws_id).map(|w| w.name.as_str()) != Some(prev.as_str())
        {
            target_ws_id = self.find_or_create_workspace(&prev, false);
        }
        self.activate_workspace_by_id(target_ws_id, events);
        Ok(())
    }

    fn activate_workspace_by_id(&mut self, ws_id: WorkspaceId, events: &mut Vec<WmEvent>) {
        self.focus_workspace_by_id(ws_id, events);
        // Focus that stays where it is does not show the workspace again, and `workspace N` asks
        // to see it.
        if self.is_workspace_shown(ws_id)
            && let Some(t) = self.workspace_transforms.get_mut(&ws_id)
        {
            t.on_shown();
        }
    }

    #[must_use]
    pub fn workspace_area(&self, ws_id: WorkspaceId) -> Rect {
        let raw = match self.workspaces.get(&ws_id) {
            Some(ws) => ws
                .output
                .and_then(|oid| self.outputs.get(&oid))
                .map_or(Rect::new(0.0, 0.0, 1280.0, 720.0), |o| o.usable_area),
            None => Rect::new(0.0, 0.0, 1280.0, 720.0),
        };
        // As in sway, the inner gap also separates the windows from the edges of the workspace,
        // subject to `smart_gaps`.
        let [top, right, bottom, left] = self.effective_workspace_gaps(ws_id).edges();
        Insets {
            top,
            right,
            bottom,
            left,
        }
        .apply(raw)
    }

    pub(crate) fn relayout_workspace(&mut self, ws_id: WorkspaceId, events: &mut Vec<WmEvent>) {
        let Some(ws) = self.workspaces.get(&ws_id).cloned() else {
            return;
        };
        let area = self.workspace_area(ws_id);
        let full_output_rect = ws
            .output
            .and_then(|oid| self.outputs.get(&oid))
            .map_or(area, |o| o.rect);

        let before: BTreeMap<WindowId, Rect> = self
            .containers
            .values()
            .filter(|c| c.workspace == ws_id)
            .filter_map(|c| c.as_leaf().map(|m| (m.window, c.rect)))
            .collect();

        // Floating containers keep their relative place when the workspace moves or changes size.
        let old_area = self.containers.get(&ws.root).map_or(area, |c| c.rect);
        if !old_area.is_empty() && old_area != area {
            for &id in &ws.floating {
                self.carry_over(id, old_area, area);
            }
        }

        let inner_gap = self.effective_workspace_gaps(ws_id).inner;
        let spacing = Spacing {
            inner_gap,
            tab_bar_height: self.tab_bar_height.max(0.0),
            hide_lone_tab: self.hide_lone_tab,
        };
        if let Some(ws) = self.workspaces.get_mut(&ws_id) {
            arrange_workspace(ws, area, spacing, &mut self.containers);
        }
        // An engine that scrolls keeps the focused window in view, also right after it took over.
        if self.focused_node.and_then(|id| self.workspace_of(id)) == Some(ws_id) {
            self.engine_focus_changed();
        }
        if let Some(id) = self.fullscreen_on(ws_id) {
            layout_subtree(id, full_output_rect, spacing, &mut self.containers);
        }
        if let Some(id) = self
            .global_fullscreen()
            .filter(|id| self.workspace_of(*id) == Some(ws_id))
        {
            let all = self.total_output_bounds().unwrap_or(full_output_rect);
            layout_subtree(id, all, spacing, &mut self.containers);
        }
        // `carry_over` is part of this layout, not a reason for another one.
        self.pending.dirty_layout.remove(&ws_id);
        self.layout_rev = self.layout_rev.wrapping_add(1);

        // A configure carries a size, not a place. On a strip, windows that only move along when
        // a column opens or closes next to them are not told anything.
        let size_only = ws.layout_engine == LayoutEngineKind::Scrolling;
        let mut configures_to_emit = Vec::new();
        for c in self.containers.values() {
            if c.workspace == ws_id
                && let ContainerKind::Leaf(meta) = &c.kind
            {
                let changed = before.get(&meta.window).is_none_or(|prev| {
                    if size_only && !c.floating {
                        (prev.w - c.rect.w).abs() > 0.5 || (prev.h - c.rect.h).abs() > 0.5
                    } else {
                        !prev.approx_eq(c.rect, 0.5)
                    }
                });
                if changed && !c.rect.is_empty() {
                    configures_to_emit.push((meta.window, c.rect));
                }
            }
        }
        for (window, rect) in configures_to_emit {
            events.push(WmEvent::ConfigureRequested { window, rect });
        }
        events.push(WmEvent::LayoutChanged { workspace: ws_id });
    }
}

#[cfg(test)]
mod tests;
