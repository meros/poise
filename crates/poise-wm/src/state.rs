use std::collections::{BTreeMap, BTreeSet};

use poise_math::{Point, Rect, Size};

use crate::command::{
    CommandError, CursorWarp, OutputPowerAction, WmCommand, parse_command_list, parse_workspace_num,
};
use crate::exec::FocusWrapping;
use crate::focus_guard::FocusGuard;
use crate::glass::LayerEffects;
use crate::history::{
    CommandPreview, HistoryStepOutcome, LayoutDiff, TransactionOutcome, WmCheckpoint, WmHistory,
    WmRollbackToken, WmSnapshot,
};
use crate::id::{NodeId, OutputId, WindowId, WorkspaceId};
use crate::layout::{
    DEFAULT_TAB_BAR_HEIGHT, LayoutEngineKind, Spacing, arrange_workspace, layout_subtree,
};
use crate::profile::{DesktopProfile, ProfileError, ProfilePlan, ProfileStore};
use crate::rules::{EvaluatedRuleAction, FocusPolicy, RuleError, SemanticRule, SemanticRuleEngine};
use crate::solver::{SolvedLayout, SolvedNode};
use crate::transaction::ConfigureTracker;
use crate::tree::{
    AgentAnnotation, BindingEventInfo, Container, ContainerKind, FullscreenMode, HideEdgeBorders,
    InputDeviceInfo, LayoutMode, Output, SmartBorders, SmartGaps, WindowAssignRule, WindowMeta,
    WindowRule, Workspace, WorkspaceKind,
};
use crate::tree_ops::PendingChanges;
use crate::workspace_ops::{BoundWorkspace, OutputNames, WorkspaceAssignment};
use crate::workspace_transform::{WorkspaceTransform, WorkspaceTransformTarget};

/// Events emitted by `WmState` mutations for downstream planes (Scene, IPC, Backend).
#[derive(Debug, Clone, PartialEq)]
pub enum WmEvent {
    OutputAdded(OutputId),
    OutputRemoved(OutputId),
    OutputPowerChanged {
        output: OutputId,
        power: bool,
    },
    BackgroundChanged {
        target: String,
        path: String,
        mode: String,
    },
    /// Runtime `output <target> enable|disable|mode|...` request for the backend reconciler.
    OutputConfigRequested {
        target: String,
        directives: Vec<crate::output::OutputDirective>,
    },
    WindowOpened {
        window: WindowId,
        workspace: WorkspaceId,
    },
    WindowClosed {
        window: WindowId,
        /// The window as it was, since the tree no longer has it.
        last: Box<ClosedWindow>,
    },
    WindowCloseRequested {
        window: WindowId,
    },
    /// A window's title changed (Sway IPC `window` event, change `title`).
    WindowTitleChanged {
        window: WindowId,
    },
    FocusChanged {
        window: Option<WindowId>,
    },
    WorkspaceChanged {
        workspace: WorkspaceId,
        name: String,
    },
    LayoutChanged {
        workspace: WorkspaceId,
    },
    ConfigureRequested {
        window: WindowId,
        rect: Rect,
        serial: u32,
    },
    BindingModeChanged {
        mode: String,
    },
    NopTriggered {
        payload: String,
        /// Trigger metadata for keyboard/gesture bindings (`None` when invoked via IPC).
        binding: Option<BindingEventInfo>,
        /// When `true`, encodes as a Sway IPC `tick` event (`SEND_TICK`) rather than `binding`.
        is_tick: bool,
    },
    /// Something about a container that the events about windows do not say (Sway IPC `window`
    /// events `move`, `floating`, `fullscreen_mode` and `mark`).
    ContainerChanged {
        node: NodeId,
        change: ContainerChange,
    },
    SpawnRequested(String),
    OverviewToggled,
    AgentHudToggled,
    TimelineScrubToggled,
    CommandPaletteToggled,
    AgentPeekRequested {
        workspace: String,
    },
    ReloadRequested,
    /// `exit` was run: the compositor should shut down cleanly.
    ExitRequested,
    /// `seat <name> cursor move|set`: the backend moves the pointer as if by input.
    CursorWarpRequested(CursorWarp),
    LayerEffectsUpdated {
        namespace: String,
    },
    WorkspaceTransformUpdated {
        workspace: WorkspaceId,
    },
    WindowAnnotated {
        window: WindowId,
    },
    WindowMetadataChanged {
        window: WindowId,
    },
    WindowMoved {
        window: WindowId,
        from_workspace: WorkspaceId,
        to_workspace: WorkspaceId,
    },
    WorkspaceCreated {
        workspace: WorkspaceId,
        name: String,
        is_agent: bool,
        owner: Option<String>,
    },
    WorkspaceDestroyed {
        workspace: WorkspaceId,
        name: String,
        /// The workspace as it was, since the tree no longer has it.
        last: Box<ClosedWorkspace>,
    },
    /// `rename workspace`; `name` is the new name.
    WorkspaceRenamed {
        workspace: WorkspaceId,
        name: String,
    },
    /// A workspace went to another output.
    WorkspaceMoved {
        workspace: WorkspaceId,
        name: String,
    },
    TransactionCommitted {
        label: String,
        checkpoint_id: Option<u64>,
    },
    HistoryRestored {
        label: String,
        is_redo: bool,
    },
}

/// What the tree around a container says about it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContainerContext {
    /// Rect of the parent container, or the area of the workspace.
    pub parent_rect: Rect,
    /// Title bar in a tabbed or stacked parent.
    pub deco_rect: Option<Rect>,
    pub focused: bool,
    pub in_scratchpad: bool,
    /// Windows only.
    pub visible: bool,
    /// Effective border width in logical pixels (`0` when border is `none` or suppressed).
    pub border_width: i32,
}

/// A window just before it left the tree.
#[derive(Debug, Clone, PartialEq)]
pub struct ClosedWindow {
    pub container: Container,
    pub context: ContainerContext,
}

/// A workspace just before it was removed. It was empty and not focused.
#[derive(Debug, Clone, PartialEq)]
pub struct ClosedWorkspace {
    pub workspace: Workspace,
    pub layout: LayoutMode,
    pub area: Rect,
    /// Name of the output it was on.
    pub output: Option<String>,
}

/// What [`WmEvent::ContainerChanged`] is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerChange {
    Move,
    Floating,
    FullscreenMode,
    Mark,
}

impl ContainerChange {
    #[must_use]
    pub const fn sway_name(self) -> &'static str {
        match self {
            Self::Move => "move",
            Self::Floating => "floating",
            Self::FullscreenMode => "fullscreen_mode",
            Self::Mark => "mark",
        }
    }
}

/// Pure, deterministic window manager state (Plane 1).
#[derive(Debug, Clone)]
pub struct WmState {
    next_output_id: u64,
    next_workspace_id: u64,
    next_node_id: u64,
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
    /// What `focus <direction>` does at the edge (sway `focus_wrapping`).
    pub focus_wrapping: FocusWrapping,
    /// Where the pointer is, for `move position pointer`. Set by the backend.
    pub pointer: Option<Point>,
    pub(crate) pending: PendingChanges,
    /// What the last `[criteria]` selected, for the commands after a `,`.
    criteria_matches: Vec<NodeId>,
    pub inner_gap: f32,
    pub outer_gap: f32,
    /// Sway `smart_gaps on|off|inverse_outer`.
    pub smart_gaps: SmartGaps,
    /// Configured default tiled border width in logical pixels (reported in IPC `current_border_width`).
    pub border_width: f32,
    /// Optional floating border width (`default_floating_border`); `None` inherits `border_width`.
    pub floating_border_width: Option<f32>,
    /// Sway `smart_borders on|no_gaps|off`.
    pub smart_borders: SmartBorders,
    /// Sway `hide_edge_borders none|vertical|horizontal|both|smart|smart_no_gaps`.
    pub hide_edge_borders: HideEdgeBorders,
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
    pub configures: ConfigureTracker,
    /// Per-layer-shell-namespace glass & blur material state (swaypplet `layer_effects`).
    pub layer_effects: BTreeMap<String, LayerEffects>,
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
    /// Live trigger metadata for the currently executing keybinding (`nop <payload>`).
    pub active_binding_trigger: Option<BindingEventInfo>,
    /// Live input devices reported via Sway IPC `get_inputs` / `get_seats`.
    pub input_devices: Vec<InputDeviceInfo>,
    /// Active seat name reported via Sway IPC `get_seats`.
    pub seat_name: String,
    /// Bounded transactional undo/redo checkpoint stack.
    pub history: WmHistory,
    /// Named semantic desktop context profiles (built-in + user-saved).
    pub profiles: ProfileStore,
    /// Pure-Rust semantic auto-routing & focus-isolation rule engine.
    pub semantic_rules: SemanticRuleEngine,
    /// Human-Priority Focus Guard protecting active human interactions from AI disruption.
    pub focus_guard: FocusGuard,
    /// Output a workspace was evacuated from on unplug/disable; it returns there on replug.
    pub workspace_home: BTreeMap<WorkspaceId, String>,
    /// Workspace that was visible on an output name when it went away.
    pub output_last_active: BTreeMap<String, WorkspaceId>,
    /// Connected but disabled outputs (listed by `get_outputs` with `active: false`).
    pub disabled_outputs: Vec<crate::output::DisabledOutput>,
    /// Monotonic counter bumped whenever an incremental `resize grow|shrink` command runs.
    /// Used by `SceneReconciler` to animate all affected siblings in lockstep on a snappy curve.
    pub resize_command_seq: u64,
    /// Leaf windows resized by the latest incremental `resize grow|shrink` command.
    pub last_resized_windows: BTreeSet<WindowId>,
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
            focus_wrapping: FocusWrapping::default(),
            pointer: None,
            pending: PendingChanges::default(),
            criteria_matches: Vec::new(),
            inner_gap: 0.0,
            outer_gap: 0.0,
            smart_gaps: SmartGaps::Off,
            border_width: 2.0,
            floating_border_width: None,
            smart_borders: SmartBorders::Off,
            hide_edge_borders: HideEdgeBorders::None,
            workspace_auto_back_and_forth: false,
            floating_min_size: (75, 50),
            floating_max_size: (-1, -1),
            tab_bar_height: DEFAULT_TAB_BAR_HEIGHT,
            hide_lone_tab: false,
            default_blur_enabled: false,
            default_shadows_enabled: false,
            default_layout: LayoutMode::SplitH,
            active_binding_mode: "default".to_string(),
            configures: ConfigureTracker::new(150),
            layer_effects: BTreeMap::new(),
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
            active_binding_trigger: None,
            input_devices: Vec::new(),
            seat_name: "seat0".to_string(),
            history: WmHistory::default(),
            profiles: ProfileStore::with_builtins(),
            semantic_rules: SemanticRuleEngine::new(),
            focus_guard: FocusGuard::default(),
            workspace_home: BTreeMap::new(),
            output_last_active: BTreeMap::new(),
            disabled_outputs: Vec::new(),
            resize_command_seq: 0,
            last_resized_windows: BTreeSet::new(),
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
        self.outer_gap = outer_gap.max(0.0);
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

    /// Replace `for_window` rules, pre-compiling regexes and preserving `applied_window_rules`
    /// indices for unchanged rules so hot-reloading config never re-fires existing rules
    /// (such as `floating toggle`).
    pub fn set_window_rules(&mut self, mut rules: Vec<WindowRule>) {
        for rule in &mut rules {
            rule.precompile();
        }
        let old_rules = std::mem::replace(&mut self.window_rules, rules);
        for applied in self.applied_window_rules.values_mut() {
            let mut remapped = BTreeSet::new();
            for &old_idx in applied.iter() {
                if let Some(old_rule) = old_rules.get(old_idx) {
                    for (new_idx, new_rule) in self.window_rules.iter().enumerate() {
                        if new_rule == old_rule && remapped.insert(new_idx) {
                            break;
                        }
                    }
                }
            }
            *applied = remapped;
        }
    }

    /// Replace `assign [criteria] [→] [number] <workspace>` rules, pre-compiling all regexes.
    pub fn set_window_assigns(&mut self, mut assigns: Vec<WindowAssignRule>) {
        for assign in &mut assigns {
            assign.precompile();
        }
        self.window_assigns = assigns;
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
            return self
                .floating_border_width
                .unwrap_or(self.border_width)
                .max(0.0);
        }
        let tiled_count = self.tiled_window_count(c.workspace);
        if tiled_count <= 1 {
            let effective_gaps_zero = {
                let (inner, outer) = self.effective_workspace_gaps(c.workspace);
                inner <= 0.0 && outer <= 0.0
            };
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
        self.border_width.max(0.0)
    }

    /// Effective `(inner_gap, outer_gap)` for `ws_id`, applying Sway's `smart_gaps` policy.
    #[must_use]
    pub fn effective_workspace_gaps(&self, ws_id: WorkspaceId) -> (f32, f32) {
        let inner = self.inner_gap.max(0.0);
        let outer = self.outer_gap.max(0.0);
        let lone_tiled = self.tiled_window_count(ws_id) <= 1;
        match self.smart_gaps {
            SmartGaps::Off => (inner, outer),
            SmartGaps::On => {
                if lone_tiled {
                    (0.0, 0.0)
                } else {
                    (inner, outer)
                }
            }
            SmartGaps::InverseOuter => {
                if lone_tiled {
                    (0.0, outer)
                } else {
                    (inner, 0.0)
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

    fn alloc_window_id(&mut self) -> WindowId {
        let id = WindowId(self.next_window_id);
        self.next_window_id += 1;
        id
    }

    /// Add an output and assign it an initial workspace (creating workspace "1" or next number).
    pub fn add_output(
        &mut self,
        name: impl Into<String>,
        rect: Rect,
        scale: f32,
    ) -> (OutputId, Vec<WmEvent>) {
        self.add_output_detailed(name, "Poise", "Virtual", "", rect, scale, 60_000)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn add_output_detailed(
        &mut self,
        name: impl Into<String>,
        make: impl Into<String>,
        model: impl Into<String>,
        serial: impl Into<String>,
        rect: Rect,
        scale: f32,
        refresh_mhz: i32,
    ) -> (OutputId, Vec<WmEvent>) {
        let mut events = Vec::new();
        let output_id = self.alloc_output_id();
        let (name, make, model, serial) = (name.into(), make.into(), model.into(), serial.into());
        self.disabled_outputs.retain(|d| d.name != name);
        let names = OutputNames::new(&name, &make, &model, &serial);

        // Sway semantics: workspaces evacuated from this output (or pinned to it via
        // `workspace <ws> output <name>`) move back; orphaned workspaces are adopted.
        let returning: Vec<WorkspaceId> = self
            .workspaces
            .values()
            .filter(|ws| !ws.kind.is_agent())
            .filter(|ws| {
                self.workspace_home.get(&ws.id) == Some(&name)
                    || self.is_assigned_to_new_output(&ws.name, &names)
                    || ws.output.is_none_or(|o| !self.outputs.contains_key(&o))
            })
            .map(|ws| ws.id)
            .collect();
        let remembered = self.output_last_active.remove(&name);
        let active_ws = match remembered.filter(|w| returning.contains(w)) {
            Some(ws) => ws,
            None => match returning.first() {
                Some(&ws) => ws,
                None => {
                    let ws_name = self.next_workspace_name(&names);
                    let ws = self.create_workspace_internal(ws_name, Some(output_id));
                    if let Some(w) = self.workspaces.get_mut(&ws) {
                        w.output = Some(output_id);
                    }
                    ws
                }
            },
        };

        let output = Output {
            id: output_id,
            name: name.clone(),
            make,
            model,
            serial,
            rect,
            usable_area: rect,
            scale: scale.clamp(0.25, 8.0),
            refresh_mhz,
            power: true,
            active_workspace: active_ws,
            mode_size: (
                (rect.w * scale).round().max(1.0) as u32,
                (rect.h * scale).round().max(1.0) as u32,
            ),
            modes: Vec::new(),
            transform: crate::output::OutputTransform::Normal,
            adaptive_sync: false,
        };
        self.outputs.insert(output_id, output);

        let mut previous_owners = BTreeSet::new();
        for &ws_id in &returning {
            if let Some(ws) = self.workspaces.get_mut(&ws_id) {
                if let Some(prev) = ws.output {
                    previous_owners.insert(prev);
                }
                ws.output = Some(output_id);
            }
            if self.workspace_home.get(&ws_id) == Some(&name) {
                self.workspace_home.remove(&ws_id);
            }
        }
        for prev in previous_owners {
            if prev != output_id && self.outputs.contains_key(&prev) {
                self.ensure_output_has_active_workspace(prev, &mut events);
            }
        }

        if self
            .focused_output
            .is_none_or(|o| !self.outputs.contains_key(&o))
        {
            self.focused_output = Some(output_id);
        }
        let ws_on_output: Vec<WorkspaceId> = self
            .workspaces
            .values()
            .filter(|ws| ws.output == Some(output_id))
            .map(|ws| ws.id)
            .collect();
        for ws_id in ws_on_output {
            self.relayout_workspace(ws_id, &mut events);
        }
        if !returning.is_empty() {
            self.sync_focus_to_active_workspace(&mut events);
        }
        events.push(WmEvent::OutputAdded(output_id));
        (output_id, events)
    }

    /// Make sure `output_id`'s `active_workspace` actually lives on it, picking another of its
    /// workspaces or creating a fresh one (Sway never leaves an output without a workspace).
    pub(crate) fn ensure_output_has_active_workspace(
        &mut self,
        output_id: OutputId,
        events: &mut Vec<WmEvent>,
    ) {
        let Some(current) = self.outputs.get(&output_id).map(|o| o.active_workspace) else {
            return;
        };
        if self
            .workspaces
            .get(&current)
            .is_some_and(|ws| ws.output == Some(output_id))
        {
            return;
        }
        let replacement = self
            .workspaces
            .values()
            .filter(|ws| ws.output == Some(output_id))
            .min_by_key(|ws| (ws.num.unwrap_or(i32::MAX), ws.id))
            .map(|ws| ws.id);
        let ws_id = replacement.unwrap_or_else(|| {
            let ws_name = self.next_workspace_name_on(output_id);
            let ws = self.create_workspace_internal(ws_name, Some(output_id));
            if let Some(w) = self.workspaces.get_mut(&ws) {
                w.output = Some(output_id);
            }
            ws
        });
        if let Some(out) = self.outputs.get_mut(&output_id) {
            out.active_workspace = ws_id;
        }
        if let Some(t) = self.workspace_transforms.get_mut(&ws_id) {
            t.staged = None;
        }
        self.relayout_workspace(ws_id, events);
    }

    /// Resize an existing output (e.g. nested window resized or DRM mode change).
    pub fn resize_output(&mut self, output_id: OutputId, new_rect: Rect) -> Vec<WmEvent> {
        let mut events = Vec::new();
        if let Some(out) = self.outputs.get_mut(&output_id) {
            out.rect = new_rect;
            out.usable_area = new_rect;
        }
        let ws_ids: Vec<WorkspaceId> = self
            .workspaces
            .values()
            .filter(|ws| ws.output == Some(output_id))
            .map(|ws| ws.id)
            .collect();
        for ws_id in ws_ids {
            self.relayout_workspace(ws_id, &mut events);
        }
        events
    }

    /// Update an output's logical geometry and fractional scale factor atomically.
    pub fn configure_output(
        &mut self,
        output_id: OutputId,
        new_rect: Rect,
        new_scale: f32,
    ) -> Vec<WmEvent> {
        let mut events = Vec::new();
        if let Some(out) = self.outputs.get_mut(&output_id) {
            out.rect = new_rect;
            out.usable_area = new_rect;
            out.scale = new_scale.clamp(0.25, 8.0);
        }
        let ws_ids: Vec<WorkspaceId> = self
            .workspaces
            .values()
            .filter(|ws| ws.output == Some(output_id))
            .map(|ws| ws.id)
            .collect();
        for ws_id in ws_ids {
            self.relayout_workspace(ws_id, &mut events);
        }
        events
    }

    /// Find which output contains logical point `pos`, if any.
    #[must_use]
    pub fn output_at(&self, pos: Point) -> Option<OutputId> {
        self.outputs
            .values()
            .find(|o| o.rect.contains(pos))
            .map(|o| o.id)
    }

    /// Compute the bounding box covering all active outputs in logical coordinates.
    #[must_use]
    pub fn total_output_bounds(&self) -> Option<Rect> {
        let mut iter = self.outputs.values().map(|o| o.rect);
        let first = iter.next()?;
        let (mut min_x, mut min_y, mut max_x, mut max_y) =
            (first.x, first.y, first.right(), first.bottom());
        for r in iter {
            min_x = min_x.min(r.x);
            min_y = min_y.min(r.y);
            max_x = max_x.max(r.right());
            max_y = max_y.max(r.bottom());
        }
        Some(Rect::new(
            min_x,
            min_y,
            (max_x - min_x).max(0.0),
            (max_y - min_y).max(0.0),
        ))
    }

    /// Update an output's usable area (after `zwlr_layer_shell_v1` exclusive zones are reserved)
    /// and relayout all workspaces bound to that output.
    pub fn set_output_usable_area(
        &mut self,
        output_id: OutputId,
        usable_area: Rect,
    ) -> Vec<WmEvent> {
        let mut events = Vec::new();
        let changed = if let Some(out) = self.outputs.get_mut(&output_id) {
            let clamped = usable_area.intersection(out.rect).unwrap_or(out.rect);
            if out.usable_area.approx_eq(clamped, 0.25) {
                false
            } else {
                out.usable_area = clamped;
                true
            }
        } else {
            false
        };
        if !changed {
            return events;
        }
        let ws_ids: Vec<WorkspaceId> = self
            .workspaces
            .values()
            .filter(|ws| ws.output == Some(output_id))
            .map(|ws| ws.id)
            .collect();
        for ws_id in ws_ids {
            self.relayout_workspace(ws_id, &mut events);
        }
        events
    }

    /// Remove an output (unplug or `output <name> disable`), migrating its workspaces to the
    /// focused (or first) remaining output and remembering where they came from so they
    /// return when the output comes back.
    pub fn remove_output(&mut self, output_id: OutputId) -> Vec<WmEvent> {
        let mut events = Vec::new();
        let Some(removed) = self.outputs.remove(&output_id) else {
            return events;
        };
        let fallback_output = self
            .focused_output
            .filter(|o| self.outputs.contains_key(o))
            .or_else(|| self.outputs.keys().next().copied());
        self.output_last_active
            .insert(removed.name.clone(), removed.active_workspace);
        let migrated: Vec<WorkspaceId> = self
            .workspaces
            .values()
            .filter(|ws| ws.output == Some(output_id))
            .map(|ws| ws.id)
            .collect();
        for ws_id in migrated {
            self.workspace_home
                .entry(ws_id)
                .or_insert_with(|| removed.name.clone());
            if let Some(ws) = self.workspaces.get_mut(&ws_id) {
                ws.output = fallback_output;
            }
            self.relayout_workspace(ws_id, &mut events);
        }
        if self.focused_output == Some(output_id) || self.focused_output.is_none() {
            self.focused_output = fallback_output;
            self.sync_focus_to_active_workspace(&mut events);
        }
        events.push(WmEvent::OutputRemoved(output_id));
        events
    }

    /// Layout of a new workspace. With `workspace_layout tabbed|stacking` the workspace is split
    /// and the containers in it get that layout (see `insert_tiling`), as in sway.
    fn initial_layout(&self, output: Option<OutputId>) -> LayoutMode {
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
                kind: WorkspaceKind::User,
                root: root_id,
                floating: Vec::new(),
                layout_engine: LayoutEngineKind::ManualTree,
            },
        );
        ws_id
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

    /// Create (or update) a sandboxed offscreen Agent Workspace decoupled from physical outputs.
    ///
    /// Never switches the user's active workspace or steals human focus.
    pub fn create_agent_workspace(
        &mut self,
        name: impl Into<String>,
        owner: impl Into<String>,
        logical_size: Size,
    ) -> Result<(WorkspaceId, Vec<WmEvent>), String> {
        let name = name.into();
        if name.trim().is_empty() {
            return Err("agent workspace name must not be empty".to_string());
        }
        let owner = owner.into();
        let clamped_size = Size::new(logical_size.w.max(64.0), logical_size.h.max(64.0));
        let mut events = Vec::new();

        if let Some(existing_id) = self.find_workspace_by_name(&name) {
            let is_agent = self
                .workspaces
                .get(&existing_id)
                .is_some_and(|w| w.kind.is_agent());
            if !is_agent {
                return Err(format!(
                    "workspace `{name}` already exists as a user workspace"
                ));
            }
            if let Some(ws) = self.workspaces.get_mut(&existing_id) {
                ws.output = None;
                ws.kind = WorkspaceKind::Agent {
                    owner,
                    logical_size: clamped_size,
                };
            }
            self.relayout_workspace(existing_id, &mut events);
            return Ok((existing_id, events));
        }

        let ws_id = self.alloc_workspace_id();
        let root_id = self.alloc_node_id();
        let num = parse_workspace_num(&name);
        self.containers.insert(
            root_id,
            Container::new_branch(root_id, ws_id, self.initial_layout(None)),
        );
        self.workspaces.insert(
            ws_id,
            Workspace {
                id: ws_id,
                name: name.clone(),
                num,
                output: None,
                kind: WorkspaceKind::Agent {
                    owner: owner.clone(),
                    logical_size: clamped_size,
                },
                root: root_id,
                floating: Vec::new(),
                layout_engine: LayoutEngineKind::ManualTree,
            },
        );
        events.push(WmEvent::WorkspaceCreated {
            workspace: ws_id,
            name,
            is_agent: true,
            owner: Some(owner),
        });
        self.relayout_workspace(ws_id, &mut events);
        Ok((ws_id, events))
    }

    /// Destroy an offscreen Agent Workspace without disturbing the user's active workspace.
    ///
    /// Any remaining windows on the destroyed agent workspace are parked safely in the hidden
    /// scratchpad so WM invariants remain intact and user focus is untouched.
    pub fn destroy_agent_workspace(&mut self, name: &str) -> Result<Vec<WmEvent>, String> {
        let Some(ws_id) = self.find_workspace_by_name(name) else {
            return Err(format!("agent workspace `{name}` not found"));
        };
        let is_agent = self
            .workspaces
            .get(&ws_id)
            .is_some_and(|w| w.kind.is_agent());
        if !is_agent {
            return Err(format!(
                "workspace `{name}` is a user workspace and cannot be destroyed as an agent workspace"
            ));
        }

        let mut events = Vec::new();
        let fallback_ws = self
            .active_workspace_id()
            .or_else(|| self.workspaces.keys().copied().find(|w| *w != ws_id))
            .ok_or_else(|| format!("no other workspace can take the windows of `{name}`"))?;
        let remaining = self.workspace_nodes(ws_id);
        for id in remaining
            .into_iter()
            .filter(|id| self.containers[id].as_leaf().is_some())
            .collect::<Vec<_>>()
        {
            self.park_in_scratchpad(id, fallback_ws);
        }
        for id in self.scratchpad.clone() {
            if self.workspace_of(id) == Some(ws_id) {
                self.rehome_hidden(id, fallback_ws);
            }
        }
        let last = self.closing_workspace(ws_id).expect("checked above");
        self.containers.retain(|_, c| c.workspace != ws_id);
        self.workspaces.remove(&ws_id);
        self.workspace_transforms.remove(&ws_id);
        self.pending.dirty_layout.remove(&ws_id);
        self.finish_changes(&mut events);

        events.push(WmEvent::WorkspaceDestroyed {
            workspace: ws_id,
            name: last.workspace.name.clone(),
            last: Box::new(last),
        });
        Ok(events)
    }

    /// Open a new window directly on a specific workspace (including offscreen Agent Workspaces).
    ///
    /// When `ws_id` is an Agent Workspace, the window is tiled and focused inside that workspace
    /// WITHOUT switching the user's active workspace or stealing human focus.
    pub fn open_window_on_workspace(
        &mut self,
        ws_id: WorkspaceId,
        title: impl Into<String>,
        app_id: impl Into<String>,
    ) -> Result<(WindowId, Vec<WmEvent>), String> {
        if !self.workspaces.contains_key(&ws_id) {
            return Err(format!("workspace {ws_id} not found"));
        }
        let mut events = Vec::new();
        let meta = self.new_window_meta(title.into(), app_id.into());
        let window_id = meta.window;
        let node_id = self.insert_new_window(ws_id, meta);
        self.focus_new_window(node_id, &mut events);
        events.push(WmEvent::WindowOpened {
            window: window_id,
            workspace: ws_id,
        });
        self.apply_rules_for_window(window_id, &mut events);
        self.finish_changes(&mut events);
        Ok((window_id, events))
    }

    fn new_window_meta(&mut self, title: String, app_id: String) -> WindowMeta {
        let window = self.alloc_window_id();
        WindowMeta {
            window,
            title,
            app_id,
            pid: None,
            foreign_toplevel_id: format!("poise-win-{}", window.raw()),
            border_none: false,
            title_format: None,
            annotation: AgentAnnotation::default(),
            shell: crate::tree::WindowShell::XdgShell,
            transient_for: None,
            blur: None,
            shadows: None,
        }
    }

    /// Put a new window on `ws`: after the container that was last focused there, and tiled even
    /// when that one floats, unless it is inside a floating split.
    fn insert_new_window(&mut self, ws: WorkspaceId, meta: WindowMeta) -> NodeId {
        let window = meta.window;
        let id = self.alloc_node_id();
        self.containers
            .insert(id, Container::new_leaf(id, ws, meta));
        self.window_to_node.insert(window, id);
        let root = self.workspaces[&ws].root;
        let focused = match self.focused_node {
            Some(f) if self.is_workspace_root(f) && self.active_workspace_id() == Some(ws) => root,
            _ => self.focus_inactive(root),
        };
        let near = if self.is_floating_toplevel(focused) {
            self.focus_inactive_layer(ws, false)
                .map(|t| self.focus_inactive_window(t).unwrap_or(t))
        } else {
            Some(focused).filter(|f| *f != root && *f != id)
        };
        match near {
            Some(near) => self.add_sibling(near, id, true),
            None => {
                self.add_tiling(ws, id);
            }
        }
        id
    }

    fn focus_new_window(&mut self, id: NodeId, events: &mut Vec<WmEvent>) {
        if self.obstructing_fullscreen(id).is_none() {
            self.set_focus(id, events);
        }
    }

    /// Move `window` to `workspace_name` without switching the user's active workspace or
    /// stealing human focus.
    pub fn assign_window_to_workspace(
        &mut self,
        window: WindowId,
        workspace_name: &str,
        match_by_number: bool,
    ) -> Vec<WmEvent> {
        let mut events = Vec::new();
        let Some(&id) = self.window_to_node.get(&window) else {
            return events;
        };
        let dst = self.find_or_create_workspace(workspace_name, match_by_number);
        let hidden = self.is_scratchpad_hidden(id);
        if self.workspace_of(id) == Some(dst) && !hidden {
            return events;
        }
        let parent = self.parent(id);
        let top = self.toplevel(id);
        if hidden && top != id {
            // Take it out of the hidden container that it is in.
            self.add_tiling(dst, id);
        } else if hidden {
            self.scratchpad.retain(|n| *n != id);
            self.add_floating(dst, id);
        } else {
            self.move_to_workspace_node(id, dst);
        }
        if let Some(parent) = parent {
            self.reap_empty(parent);
        }
        self.set_focus_inactive(id);
        self.finish_changes(&mut events);
        events
    }

    #[must_use]
    pub fn find_output_by_name(&self, name: &str) -> Option<OutputId> {
        self.outputs
            .values()
            .find(|o| {
                o.name == name || format!("{} {} {}", o.make, o.model, o.serial).trim() == name
            })
            .map(|o| o.id)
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

    /// Open a new managed window, applying any matching [`SemanticRule`]s (including offscreen
    /// agent workspace auto-routing and focus isolation) before insertion so human focus is never
    /// disturbed when a rule specifies `NoFocus`, `Peek`, or routes to an offscreen workspace.
    pub fn open_window(
        &mut self,
        title: impl Into<String>,
        app_id: impl Into<String>,
    ) -> (WindowId, Vec<WmEvent>) {
        let mut events = Vec::new();
        let active_ws_id = match self.active_workspace_id() {
            Some(id) => id,
            None => {
                let (_, mut out_ev) =
                    self.add_output("headless-0", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
                events.append(&mut out_ev);
                self.active_workspace_id().expect("just created output")
            }
        };

        let title = title.into();
        let app_id = app_id.into();
        let semantic_eval = self.semantic_rules.evaluate(&app_id, &title, true);

        let mut meta = self.new_window_meta(title, app_id);
        let window_id = meta.window;
        meta.annotation = semantic_eval.annotation.clone().unwrap_or_default();
        let has_initial_annotation = !meta.annotation.is_empty();

        // Check semantic rules first, then Sway `assign [criteria] [→] [number] <workspace>`.
        let (ws_id, assigned_by_sway) =
            if let Some(target_ws_name) = semantic_eval.assign_workspace.as_deref() {
                (
                    self.resolve_rule_target_workspace(target_ws_name, &semantic_eval, &mut events),
                    false,
                )
            } else if let Some((target_ws, by_number)) =
                self.matching_assign_for_meta(&meta, active_ws_id)
            {
                (self.find_or_create_workspace(&target_ws, by_number), true)
            } else {
                (active_ws_id, false)
            };
        if assigned_by_sway {
            self.applied_window_assigns.insert(window_id);
        }
        let is_agent = self
            .workspaces
            .get(&ws_id)
            .is_some_and(|w| w.kind.is_agent());

        let node_id = self.insert_new_window(ws_id, meta);
        if let Some(c) = self.containers.get_mut(&node_id) {
            c.marks = semantic_eval.marks.clone();
        }

        let should_focus =
            !is_agent && ws_id == active_ws_id && semantic_eval.focus_policy == FocusPolicy::Focus;
        if should_focus {
            self.focus_new_window(node_id, &mut events);
        } else {
            self.set_focus_inactive(node_id);
        }

        events.push(WmEvent::WindowOpened {
            window: window_id,
            workspace: ws_id,
        });
        if has_initial_annotation {
            events.push(WmEvent::WindowAnnotated { window: window_id });
        }
        if let Some(want_float) = semantic_eval.floating {
            self.set_floating(node_id, want_float, &mut events);
        }
        if semantic_eval.focus_policy == FocusPolicy::Peek
            && let Some(ws_name) = self.workspaces.get(&ws_id).map(|w| w.name.clone())
        {
            events.push(WmEvent::AgentPeekRequested { workspace: ws_name });
        }
        self.apply_rules_for_window(window_id, &mut events);
        self.finish_changes(&mut events);
        (window_id, events)
    }

    fn resolve_rule_target_workspace(
        &mut self,
        target_ws_name: &str,
        eval: &EvaluatedRuleAction,
        events: &mut Vec<WmEvent>,
    ) -> WorkspaceId {
        if let Some(existing) = self.find_workspace_by_name(target_ws_name) {
            return existing;
        }
        if eval.auto_create_agent_workspace {
            let owner = eval
                .annotation
                .as_ref()
                .and_then(|a| a.owner.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "rule".to_string());
            if let Ok((ws_id, mut ws_events)) =
                self.create_agent_workspace(target_ws_name, owner, Size::new(1280.0, 720.0))
            {
                events.append(&mut ws_events);
                return ws_id;
            }
        }
        self.find_or_create_workspace(target_ws_name, false)
    }

    /// Add (or upsert) a semantic auto-routing rule.
    pub fn add_semantic_rule(&mut self, rule: SemanticRule) -> Result<SemanticRule, RuleError> {
        self.semantic_rules.add_rule(rule)
    }

    /// Remove a semantic auto-routing rule by id.
    pub fn remove_semantic_rule(&mut self, id: &str) -> Result<SemanticRule, RuleError> {
        self.semantic_rules.remove_rule(id)
    }

    /// List all active semantic auto-routing rules in deterministic evaluation order.
    #[must_use]
    pub fn list_semantic_rules(&self) -> Vec<SemanticRule> {
        self.semantic_rules.list_rules()
    }

    pub fn set_window_pid(&mut self, window: WindowId, pid: Option<i32>) {
        if let Some(&node_id) = self.window_to_node.get(&window)
            && let Some(meta) = self
                .containers
                .get_mut(&node_id)
                .and_then(Container::as_leaf_mut)
        {
            meta.pid = pid;
        }
    }

    /// Read structured AI-agent annotations attached to `window`, if it exists.
    #[must_use]
    pub fn window_annotation(&self, window: WindowId) -> Option<&AgentAnnotation> {
        let node_id = *self.window_to_node.get(&window)?;
        self.containers
            .get(&node_id)
            .and_then(Container::as_leaf)
            .map(|m| &m.annotation)
    }

    /// Set or replace structured AI-agent annotations on `window`.
    pub fn annotate_window(
        &mut self,
        window: WindowId,
        annotation: AgentAnnotation,
    ) -> Vec<WmEvent> {
        let Some(&node_id) = self.window_to_node.get(&window) else {
            return Vec::new();
        };
        if let Some(meta) = self
            .containers
            .get_mut(&node_id)
            .and_then(Container::as_leaf_mut)
        {
            meta.annotation = annotation;
            return vec![WmEvent::WindowAnnotated { window }];
        }
        Vec::new()
    }

    /// Evaluate `commands` against an isolated clone of `self` without mutating live state,
    /// returning a structured [`LayoutDiff`] describing every window, focus, and workspace change.
    #[must_use]
    pub fn dry_run_transaction(&self, commands: &[WmCommand]) -> LayoutDiff {
        self.preview_commands(commands).diff
    }

    /// Run `commands` on a copy and report what they do, without changing anything.
    #[must_use]
    pub fn preview_commands(&self, commands: &[WmCommand]) -> CommandPreview {
        let before = WmSnapshot::capture(self);
        let mut preview = self.clone_without_history();
        let mut events = Vec::new();
        let mut failures = Vec::new();
        for (index, cmd) in commands.iter().enumerate() {
            let (changes, result) = preview.try_apply(cmd.clone());
            events.extend(changes);
            if let Err(error) = result {
                failures.push((index, error.to_string()));
            }
        }
        let after = WmSnapshot::capture(&preview);
        let diff = before.diff_against(&after, &events);
        let touched_workspaces = before.touched_workspaces(&after, &diff);
        CommandPreview {
            diff,
            failures,
            touched_workspaces,
        }
    }

    /// Evaluate a constraint-solved [`SolvedLayout`] on `workspace` without mutating live state,
    /// returning a structured [`LayoutDiff`].
    #[must_use]
    pub fn dry_run_solved_layout(&self, workspace: &str, layout: &SolvedLayout) -> LayoutDiff {
        self.dry_run_transaction(&[WmCommand::ApplySolvedLayout {
            workspace: workspace.to_string(),
            layout: layout.clone(),
        }])
    }

    /// Apply a constraint-solved [`SolvedLayout`] onto `workspace` atomically with an undo
    /// checkpoint in `self.history`.
    pub fn apply_solved_layout(
        &mut self,
        workspace: &str,
        label: impl Into<String>,
        layout: &SolvedLayout,
    ) -> TransactionOutcome {
        self.apply_transaction(
            label,
            vec![WmCommand::ApplySolvedLayout {
                workspace: workspace.to_string(),
                layout: layout.clone(),
            }],
        )
    }

    /// Execute a batch of commands atomically and record a single undo checkpoint in `self.history`
    /// whenever state changed.
    pub fn apply_transaction(
        &mut self,
        label: impl Into<String>,
        commands: Vec<WmCommand>,
    ) -> TransactionOutcome {
        let label = label.into();
        let command_count = commands.len();
        let before = WmSnapshot::capture(self);
        let mut events = Vec::new();
        let mut failures = Vec::new();
        for (index, cmd) in commands.into_iter().enumerate() {
            let (changes, result) = self.try_apply(cmd);
            events.extend(changes);
            if let Err(error) = result {
                failures.push((index, error.to_string()));
            }
        }
        let after = WmSnapshot::capture(self);
        let diff = before.diff_against(&after, &events);

        let checkpoint_id = if !before.structural_eq(&after) {
            Some(
                self.history
                    .push_undo(label.clone(), command_count, self.clock_ms, before),
            )
        } else {
            None
        };

        if checkpoint_id.is_some() {
            events.push(WmEvent::TransactionCommitted {
                label: label.clone(),
                checkpoint_id,
            });
        }

        TransactionOutcome {
            label,
            checkpoint_id,
            diff,
            events,
            applied_commands: command_count - failures.len(),
            failures,
        }
    }

    /// Undo the most recent checkpoint in `self.history` in one atomic step.
    pub fn undo(&mut self) -> Option<HistoryStepOutcome> {
        let checkpoint = self.history.pop_undo()?;
        let current = WmSnapshot::capture(self);
        let entry = checkpoint.summary.clone();
        self.history.push_redo(WmCheckpoint {
            summary: entry.clone(),
            snapshot: current.clone(),
        });
        let events = self.restore_snapshot(checkpoint.snapshot, &current, &entry.label, false);
        let after = WmSnapshot::capture(self);
        let diff = current.diff_against(&after, &events);
        Some(HistoryStepOutcome {
            entry,
            diff,
            events,
        })
    }

    /// Redo the most recently undone checkpoint in `self.history` in one atomic step.
    pub fn redo(&mut self) -> Option<HistoryStepOutcome> {
        let checkpoint = self.history.pop_redo()?;
        let current = WmSnapshot::capture(self);
        let entry = checkpoint.summary.clone();
        self.history.push_undo_raw(WmCheckpoint {
            summary: entry.clone(),
            snapshot: current.clone(),
        });
        let events = self.restore_snapshot(checkpoint.snapshot, &current, &entry.label, true);
        let after = WmSnapshot::capture(self);
        let diff = current.diff_against(&after, &events);
        Some(HistoryStepOutcome {
            entry,
            diff,
            events,
        })
    }

    /// Capture an opaque rollback checkpoint (including current `WmHistory`) before running a
    /// multi-step workflow so any mid-workflow error can roll back cleanly.
    #[must_use]
    pub fn capture_rollback_token(&self) -> WmRollbackToken {
        WmRollbackToken {
            snapshot: WmSnapshot::capture(self),
            history: self.history.clone(),
        }
    }

    /// Restore `self` to a previously captured [`WmRollbackToken`] and return downstream events.
    pub fn restore_rollback_token(&mut self, token: WmRollbackToken, label: &str) -> Vec<WmEvent> {
        let current = WmSnapshot::capture(self);
        self.history = token.history;
        self.restore_snapshot(token.snapshot, &current, label, false)
    }

    /// Compute the exact [`LayoutDiff`] that restoring a historical [`WmSnapshot`] would produce
    /// against the current live `WmState` without mutating `self`.
    #[must_use]
    pub fn dry_run_restore_snapshot(&self, snapshot: &WmSnapshot) -> LayoutDiff {
        let mut simulated = self.clone_without_history();
        let before = WmSnapshot::capture(&simulated);
        let events =
            simulated.restore_snapshot(snapshot.clone(), &before, "dry_run_restore", false);
        let after = WmSnapshot::capture(&simulated);
        before.diff_against(&after, &events)
    }

    /// Atomically restore a historical [`WmSnapshot`] onto `self`, recording an undo checkpoint
    /// in `self.history` so the time-travel restore is cleanly reversible via [`Self::undo`].
    pub fn restore_snapshot_with_undo(
        &mut self,
        snapshot: WmSnapshot,
        label: impl Into<String>,
    ) -> TransactionOutcome {
        let label = label.into();
        let before = WmSnapshot::capture(self);
        let mut events = self.restore_snapshot(snapshot, &before, &label, false);
        let after = WmSnapshot::capture(self);
        let diff = before.diff_against(&after, &events);

        let checkpoint_id = if !before.structural_eq(&after) {
            Some(
                self.history
                    .push_undo(label.clone(), 1, self.clock_ms, before),
            )
        } else {
            None
        };

        if checkpoint_id.is_some() {
            events.push(WmEvent::TransactionCommitted {
                label: label.clone(),
                checkpoint_id,
            });
        }

        TransactionOutcome {
            label,
            checkpoint_id,
            diff,
            events,
            applied_commands: 1,
            failures: Vec::new(),
        }
    }

    /// Capture the current workspace layout, gaps, roles, marks, and annotations into a named
    /// [`DesktopProfile`] stored in `self.profiles`.
    pub fn save_profile(
        &mut self,
        name: impl Into<String>,
        description: Option<String>,
        workspace: Option<&str>,
    ) -> Result<DesktopProfile, ProfileError> {
        let profile = ProfileStore::build_from_wm(self, name, description, workspace)?;
        self.profiles.save(profile)
    }

    /// Return all built-in and saved [`DesktopProfile`]s in deterministic order.
    #[must_use]
    pub fn list_profiles(&self) -> Vec<DesktopProfile> {
        self.profiles.list()
    }

    /// Delete a saved [`DesktopProfile`] by name (built-in profiles cannot be deleted).
    pub fn delete_profile(&mut self, name: &str) -> Result<DesktopProfile, ProfileError> {
        self.profiles.delete(name)
    }

    /// Compile applying named profile `name` against the current `WmState`.
    pub fn compile_profile(
        &self,
        name: &str,
        workspace_override: Option<&str>,
    ) -> Result<ProfilePlan, ProfileError> {
        self.profiles.compile_apply(self, name, workspace_override)
    }

    fn clone_without_history(&self) -> Self {
        Self {
            next_output_id: self.next_output_id,
            next_workspace_id: self.next_workspace_id,
            next_node_id: self.next_node_id,
            next_window_id: self.next_window_id,
            outputs: self.outputs.clone(),
            workspaces: self.workspaces.clone(),
            containers: self.containers.clone(),
            window_to_node: self.window_to_node.clone(),
            scratchpad: self.scratchpad.clone(),
            focused_output: self.focused_output,
            focused_node: self.focused_node,
            next_focus_seq: self.next_focus_seq,
            focus_wrapping: self.focus_wrapping,
            pointer: self.pointer,
            pending: self.pending.clone(),
            criteria_matches: self.criteria_matches.clone(),
            inner_gap: self.inner_gap,
            outer_gap: self.outer_gap,
            smart_gaps: self.smart_gaps,
            border_width: self.border_width,
            floating_border_width: self.floating_border_width,
            smart_borders: self.smart_borders,
            hide_edge_borders: self.hide_edge_borders,
            workspace_auto_back_and_forth: self.workspace_auto_back_and_forth,
            floating_min_size: self.floating_min_size,
            floating_max_size: self.floating_max_size,
            tab_bar_height: self.tab_bar_height,
            hide_lone_tab: self.hide_lone_tab,
            default_blur_enabled: self.default_blur_enabled,
            default_shadows_enabled: self.default_shadows_enabled,
            default_layout: self.default_layout,
            active_binding_mode: self.active_binding_mode.clone(),
            configures: self.configures.clone(),
            layer_effects: self.layer_effects.clone(),
            workspace_transforms: self.workspace_transforms.clone(),
            next_transform_revision: self.next_transform_revision,
            window_rules: self.window_rules.clone(),
            applied_window_rules: self.applied_window_rules.clone(),
            window_assigns: self.window_assigns.clone(),
            applied_window_assigns: self.applied_window_assigns.clone(),
            workspace_outputs: self.workspace_outputs.clone(),
            workspace_bindings: self.workspace_bindings.clone(),
            previous_workspace: self.previous_workspace.clone(),
            previous_workspace_id: self.previous_workspace_id,
            layout_rev: self.layout_rev,
            active_floating_drag: self.active_floating_drag,
            active_binding_trigger: self.active_binding_trigger.clone(),
            input_devices: self.input_devices.clone(),
            seat_name: self.seat_name.clone(),
            history: WmHistory::new(self.history.capacity()),
            profiles: self.profiles.clone(),
            semantic_rules: self.semantic_rules.clone(),
            focus_guard: self.focus_guard.clone(),
            workspace_home: self.workspace_home.clone(),
            output_last_active: self.output_last_active.clone(),
            disabled_outputs: self.disabled_outputs.clone(),
            resize_command_seq: self.resize_command_seq,
            last_resized_windows: self.last_resized_windows.clone(),
            clock_ms: self.clock_ms,
        }
    }

    fn restore_snapshot(
        &mut self,
        snapshot: WmSnapshot,
        before: &WmSnapshot,
        label: &str,
        is_redo: bool,
    ) -> Vec<WmEvent> {
        // Track currently live windows so restoring a snapshot never resurrects destroyed Wayland
        // clients or orphans windows opened after the checkpoint was captured.
        let live_windows: BTreeSet<WindowId> = self.window_to_node.keys().copied().collect();
        let added_since: Vec<(WindowId, Container)> = self
            .window_to_node
            .iter()
            .filter(|(w, _)| !snapshot.window_to_node.contains_key(w))
            .filter_map(|(&w, &nid)| {
                let mut c = self.containers.get(&nid)?.clone();
                c.floating = self.is_floating(nid);
                Some((w, c))
            })
            .collect();

        // Preserve monotonic ID allocators so future nodes/workspaces never collide.
        self.next_output_id = self.next_output_id.max(snapshot.next_output_id);
        self.next_workspace_id = self.next_workspace_id.max(snapshot.next_workspace_id);
        self.next_node_id = self.next_node_id.max(snapshot.next_node_id);
        self.next_window_id = self.next_window_id.max(snapshot.next_window_id);
        self.next_focus_seq = self.next_focus_seq.max(snapshot.next_focus_seq);

        self.outputs = snapshot.outputs;
        self.workspaces = snapshot.workspaces;
        self.containers = snapshot.containers;
        self.window_to_node = snapshot.window_to_node;
        self.scratchpad = snapshot.scratchpad;
        self.focused_output = snapshot.focused_output;
        self.focused_node = snapshot.focused_node;
        self.inner_gap = snapshot.inner_gap;
        self.outer_gap = snapshot.outer_gap;
        self.default_layout = snapshot.default_layout;
        self.active_binding_mode = snapshot.active_binding_mode;
        self.layer_effects = snapshot.layer_effects;
        self.workspace_transforms
            .retain(|ws, _| self.workspaces.contains_key(ws));

        // Reconcile windows closed since the checkpoint was taken.
        let vanished: Vec<WindowId> = self
            .window_to_node
            .keys()
            .copied()
            .filter(|w| !live_windows.contains(w))
            .collect();
        for w in vanished {
            let _ = self.close_window(w);
        }

        // Re-attach windows opened since the checkpoint so they are never lost.
        for (window, mut container) in added_since {
            let Some(ws) = Some(container.workspace)
                .filter(|ws| self.workspaces.contains_key(ws))
                .or_else(|| self.active_workspace_id())
                .or_else(|| self.workspaces.keys().next().copied())
            else {
                continue;
            };
            let id = self.alloc_node_id();
            let floats = container.floating;
            container.id = id;
            container.parent = None;
            container.workspace = ws;
            container.fullscreen = FullscreenMode::None;
            container.focus_seq = 0;
            self.containers.insert(id, container);
            self.window_to_node.insert(window, id);
            self.reset_size(id);
            if floats {
                self.add_floating(ws, id);
            } else {
                self.add_tiling(ws, id);
            }
        }
        // Outputs may have changed since the snapshot, and with them every size. The events for
        // that follow below, from the comparison with `before`.
        self.finish_changes(&mut Vec::new());

        // Emit downstream configure, focus, workspace, and layout events for every change.
        let mut events = Vec::new();
        let mut changed_workspaces = BTreeSet::new();

        for (&oid, out) in &self.outputs {
            let prev_ws = before.outputs.get(&oid).map(|o| o.active_workspace);
            if prev_ws != Some(out.active_workspace)
                && let Some(ws) = self.workspaces.get(&out.active_workspace)
            {
                events.push(WmEvent::WorkspaceChanged {
                    workspace: ws.id,
                    name: ws.name.clone(),
                });
                changed_workspaces.insert(ws.id);
            }
        }

        let after_focus = self.focused_window();
        if before.focused_window() != after_focus {
            events.push(WmEvent::FocusChanged {
                window: after_focus,
            });
        }

        for (&win, &node_id) in &self.window_to_node {
            let Some(after_c) = self.containers.get(&node_id) else {
                continue;
            };
            let prev_rect = before
                .window_to_node
                .get(&win)
                .and_then(|nid| before.containers.get(nid))
                .map(|c| c.rect);
            if prev_rect.is_none_or(|r| !r.approx_eq(after_c.rect, 0.25)) {
                let serial = self.configures.issue(win, after_c.rect, self.clock_ms);
                events.push(WmEvent::ConfigureRequested {
                    window: win,
                    rect: after_c.rect,
                    serial,
                });
                changed_workspaces.insert(after_c.workspace);
            }
        }

        for ws_id in changed_workspaces {
            events.push(WmEvent::LayoutChanged { workspace: ws_id });
        }
        events.push(WmEvent::HistoryRestored {
            label: label.to_string(),
            is_redo,
        });
        events
    }

    /// Record which protocol a window speaks (`xdg_shell` or `xwayland`) and re-run
    /// `for_window` rules, since `class`/`shell` criteria depend on it.
    pub fn set_window_shell(
        &mut self,
        window: WindowId,
        shell: crate::tree::WindowShell,
    ) -> Vec<WmEvent> {
        let mut events = Vec::new();
        let changed = self
            .window_to_node
            .get(&window)
            .and_then(|n| self.containers.get_mut(n))
            .and_then(Container::as_leaf_mut)
            .is_some_and(|meta| {
                let changed = meta.shell != shell;
                meta.shell = shell;
                changed
            });
        if changed {
            self.apply_assign_for_window(window, &mut events);
            self.apply_rules_for_window(window, &mut events);
            self.finish_changes(&mut events);
        }
        events
    }

    /// `window` is a dialog of `parent`. It shows above its parent when that is fullscreen, and
    /// gets the focus that it could not have before this was known.
    pub fn set_transient_for(
        &mut self,
        window: WindowId,
        parent: Option<WindowId>,
    ) -> Vec<WmEvent> {
        let mut events = Vec::new();
        let Some(&id) = self.window_to_node.get(&window) else {
            return events;
        };
        let covered = self.obstructing_fullscreen(id);
        if let Some(meta) = self
            .containers
            .get_mut(&id)
            .and_then(Container::as_leaf_mut)
        {
            meta.transient_for = parent.filter(|p| *p != window);
        }
        if covered.is_some()
            && self.obstructing_fullscreen(id).is_none()
            && self.workspace_of(id) == self.active_workspace_id()
        {
            self.set_focus(id, &mut events);
        }
        self.finish_changes(&mut events);
        events
    }

    /// Apply the initial placement decided by [`crate::placement::initial_placement`]: float the
    /// window (centered at `size` when the client asked for a fixed size) or leave it tiled.
    pub fn apply_initial_placement(
        &mut self,
        window: WindowId,
        placement: crate::placement::Placement,
        size: Option<(f32, f32)>,
    ) -> Vec<WmEvent> {
        let mut events = Vec::new();
        if placement != crate::placement::Placement::Floating {
            return events;
        }
        let Some(&node_id) = self.window_to_node.get(&window) else {
            return events;
        };
        let ws_id = match self.containers.get(&node_id) {
            Some(c) => c.workspace,
            None => return events,
        };
        self.set_floating(node_id, true, &mut events);
        if let Some((w, h)) = size.filter(|(w, h)| *w > 0.0 && *h > 0.0) {
            let area = self.workspace_area(ws_id);
            let (w, h) = (w.min(area.w), h.min(area.h));
            let rect = Rect::new(
                area.x + (area.w - w) * 0.5,
                area.y + (area.h - h) * 0.5,
                w,
                h,
            );
            self.place_floating(node_id, rect, &mut events);
        }
        self.finish_changes(&mut events);
        events
    }

    pub fn update_window_metadata(
        &mut self,
        window: WindowId,
        title: Option<String>,
        app_id: Option<String>,
    ) -> Vec<WmEvent> {
        let mut changed = false;
        let mut title_changed = false;
        if let Some(&node_id) = self.window_to_node.get(&window)
            && let Some(meta) = self
                .containers
                .get_mut(&node_id)
                .and_then(Container::as_leaf_mut)
        {
            if let Some(t) = title
                && meta.title != t
            {
                meta.title = t;
                changed = true;
                title_changed = true;
            }
            if let Some(a) = app_id
                && meta.app_id != a
            {
                meta.app_id = a;
                changed = true;
            }
        }
        let mut events = Vec::new();
        if title_changed {
            events.push(WmEvent::WindowTitleChanged { window });
        }
        if changed {
            events.push(WmEvent::WindowMetadataChanged { window });
            self.apply_semantic_rules_on_update(window, &mut events);
            self.apply_assign_for_window(window, &mut events);
            self.apply_rules_for_window(window, &mut events);
            self.finish_changes(&mut events);
        }
        events
    }

    fn apply_semantic_rules_on_update(&mut self, window: WindowId, events: &mut Vec<WmEvent>) {
        let Some(&node_id) = self.window_to_node.get(&window) else {
            return;
        };
        let Some((app_id, title)) = self
            .containers
            .get(&node_id)
            .and_then(Container::as_leaf)
            .map(|m| (m.app_id.clone(), m.title.clone()))
        else {
            return;
        };
        let eval = self.semantic_rules.evaluate(&app_id, &title, false);
        if eval.is_empty() {
            return;
        }

        if let Some(target_ws_name) = eval.assign_workspace.as_deref() {
            let target_ws_id = self.resolve_rule_target_workspace(target_ws_name, &eval, events);
            let target_name = self
                .workspaces
                .get(&target_ws_id)
                .map_or_else(|| target_ws_name.to_string(), |w| w.name.clone());
            events.extend(self.assign_window_to_workspace(window, &target_name, false));
        }

        if let Some(want_float) = eval.floating {
            self.set_floating(node_id, want_float, events);
        }

        if !eval.marks.is_empty()
            && let Some(container) = self.containers.get_mut(&node_id)
        {
            for mark in &eval.marks {
                if !container.marks.contains(mark) {
                    container.marks.push(mark.clone());
                }
            }
        }

        if let Some(ann) = &eval.annotation
            && let Some(meta) = self
                .containers
                .get_mut(&node_id)
                .and_then(Container::as_leaf_mut)
        {
            let mut updated = meta.annotation.clone();
            if let Some(b) = &ann.badge {
                updated.badge = Some(b.clone());
            }
            if let Some(s) = &ann.status {
                updated.status = Some(s.clone());
            }
            if let Some(o) = &ann.owner {
                updated.owner = Some(o.clone());
            }
            for (k, v) in &ann.tags {
                updated.tags.insert(k.clone(), v.clone());
            }
            if updated != meta.annotation {
                meta.annotation = updated;
                events.push(WmEvent::WindowAnnotated { window });
            }
        }

        if eval.focus_policy == FocusPolicy::Peek
            && let Some(ws_id) = self.window_workspace(window)
            && let Some(ws_name) = self.workspaces.get(&ws_id).map(|w| w.name.clone())
        {
            events.push(WmEvent::AgentPeekRequested { workspace: ws_name });
        }
    }

    fn matching_assign_for_meta(
        &self,
        meta: &WindowMeta,
        ws_id: WorkspaceId,
    ) -> Option<(String, bool)> {
        if self.window_assigns.is_empty() {
            return None;
        }
        let probe = Container::new_leaf(NodeId(0), ws_id, meta.clone());
        for assign in &self.window_assigns {
            if self.container_matches(&probe, &assign.criteria) {
                return Some((assign.workspace.clone(), assign.by_number));
            }
        }
        None
    }

    fn apply_assign_for_window(&mut self, window: WindowId, events: &mut Vec<WmEvent>) {
        if self.window_assigns.is_empty() || self.applied_window_assigns.contains(&window) {
            return;
        }
        let Some(&node_id) = self.window_to_node.get(&window) else {
            return;
        };
        let Some(container) = self.containers.get(&node_id) else {
            return;
        };
        let matched = self.window_assigns.iter().find_map(|assign| {
            self.container_matches(container, &assign.criteria)
                .then(|| (assign.workspace.clone(), assign.by_number))
        });
        if let Some((target_ws, by_number)) = matched {
            self.applied_window_assigns.insert(window);
            events.extend(self.assign_window_to_workspace(window, &target_ws, by_number));
        }
    }

    fn apply_rules_for_window(&mut self, window: WindowId, events: &mut Vec<WmEvent>) {
        let rule_count = self.window_rules.len();
        for idx in 0..rule_count {
            if self
                .applied_window_rules
                .get(&window)
                .is_some_and(|applied| applied.contains(&idx))
            {
                continue;
            }
            let Some(&node_id) = self.window_to_node.get(&window) else {
                return;
            };
            let Some(container) = self.containers.get(&node_id) else {
                return;
            };
            let Some(meta) = container.as_leaf() else {
                return;
            };
            let rule = &self.window_rules[idx];
            let matched = match &rule.criteria {
                Some(criteria) => self.container_matches(container, criteria),
                None => rule.matches(meta),
            };
            if !matched {
                continue;
            }
            let rule = rule.clone();
            self.applied_window_rules
                .entry(window)
                .or_default()
                .insert(idx);

            if let Some(cmd_str) = &rule.command {
                let (commands, _) = parse_command_list(cmd_str);
                for cmd in commands {
                    if !self.containers.contains_key(&node_id) {
                        return;
                    }
                    let _ = self.run_command(cmd, Some(node_id), events);
                    self.finish_changes(events);
                }
            } else {
                if let Some(want_float) = rule.floating {
                    self.set_floating(node_id, want_float, events);
                }
                if let Some(sticky) = rule.sticky {
                    self.set_sticky(node_id, sticky);
                }
                if let Some(meta) = self
                    .containers
                    .get_mut(&node_id)
                    .and_then(Container::as_leaf_mut)
                {
                    if let Some(border_none) = rule.border_none {
                        meta.border_none = border_none;
                    }
                    if let Some(fmt) = rule.title_format {
                        meta.title_format = Some(fmt);
                    }
                }
            }
        }
    }

    /// Move or resize the floating container that `window` is in (e.g. `Mod4`+drag). `rect` is
    /// that of the whole container.
    pub fn set_floating_rect(&mut self, window: WindowId, rect: Rect) -> Vec<WmEvent> {
        let mut events = Vec::new();
        if let Some(&id) = self.window_to_node.get(&window) {
            self.place_floating(self.toplevel(id), rect, &mut events);
            self.finish_changes(&mut events);
        }
        events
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
    /// it is otherwise. Nothing moves to or from an agent workspace this way.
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
        let is_user =
            |ws: &WorkspaceId| self.workspaces.get(ws).is_some_and(|w| !w.kind.is_agent());
        let from = self.workspace_of(id).filter(is_user);
        let to = self
            .outputs
            .get(&output)
            .map(|o| o.active_workspace)
            .filter(is_user);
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

    /// What the tree around `id` says about it.
    #[must_use]
    pub fn container_context(&self, id: NodeId) -> Option<ContainerContext> {
        let c = self.containers.get(&id)?;
        let parent_rect = c
            .parent
            .and_then(|parent| self.containers.get(&parent))
            .map_or_else(|| self.workspace_area(c.workspace), |parent| parent.rect);
        Some(ContainerContext {
            parent_rect,
            deco_rect: self.deco_rect_for_node(id),
            focused: self.focused_node == Some(id),
            in_scratchpad: self.scratchpad.contains(&id),
            visible: c
                .as_leaf()
                .is_some_and(|meta| self.is_window_visible(meta.window)),
            border_width: self.effective_border_width(id).round() as i32,
        })
    }

    /// What [`WmEvent::WorkspaceDestroyed`] tells about `id`. Call it before removing anything.
    pub(crate) fn closing_workspace(&self, id: WorkspaceId) -> Option<ClosedWorkspace> {
        let workspace = self.workspaces.get(&id)?.clone();
        let output = workspace.output.and_then(|o| self.outputs.get(&o));
        Some(ClosedWorkspace {
            layout: self.layout_of(workspace.root).unwrap_or(LayoutMode::SplitH),
            area: self.workspace_area(id),
            output: output.map(|o| o.name.clone()),
            workspace,
        })
    }

    /// Close and remove a window from the container tree, collapsing empty splits and restoring focus.
    pub fn close_window(&mut self, window: WindowId) -> Vec<WmEvent> {
        let mut events = Vec::new();
        let Some(&id) = self.window_to_node.get(&window) else {
            return events;
        };
        let last = self
            .container_context(id)
            .map(|context| ClosedWindow {
                container: self.containers[&id].clone(),
                context,
            })
            .expect("a window has a container in the tree");
        self.window_to_node.remove(&window);
        self.applied_window_rules.remove(&window);
        self.applied_window_assigns.remove(&window);
        self.configures.remove(window);
        let parent = self.parent(id);
        self.remove_container(id);
        if let Some(parent) = parent {
            self.reap_empty(parent);
        }
        events.push(WmEvent::WindowClosed {
            window,
            last: Box::new(last),
        });
        self.finish_changes(&mut events);
        events
    }

    /// Execute a `WmCommand` atomically.
    pub fn apply(&mut self, cmd: WmCommand) -> Vec<WmEvent> {
        self.try_apply(cmd).0
    }

    /// Like [`Self::apply`], and says why a command could not be carried out. The events are
    /// valid in both cases: a command can fail after it changed something.
    pub fn try_apply(&mut self, cmd: WmCommand) -> (Vec<WmEvent>, Result<(), CommandError>) {
        let mut events = Vec::new();
        let result = self.run_command(cmd, None, &mut events);
        self.finish_changes(&mut events);
        (events, result)
    }

    /// Run a line of sway commands as sway does: each one has a result, and the list ends at the
    /// first command that is not valid. What comes before that one still runs.
    pub fn run_commands(&mut self, line: &str) -> (Vec<WmEvent>, Vec<Result<(), CommandError>>) {
        let (commands, parse_error) = parse_command_list(line);
        let mut events = Vec::new();
        let mut results = Vec::with_capacity(commands.len());
        for command in commands {
            let (changes, result) = self.try_apply(command);
            events.extend(changes);
            let ends_list = result.as_ref().is_err_and(CommandError::ends_list);
            results.push(result);
            if ends_list {
                return (events, results);
            }
        }
        if let Some(error) = parse_error {
            results.push(Err(CommandError::invalid(error.to_string())));
        }
        (events, results)
    }

    /// Bring everything in line with the changed tree: focus, empty workspaces, and the layout
    /// of the workspaces that were touched.
    pub(crate) fn finish_changes(&mut self, events: &mut Vec<WmEvent>) {
        self.refresh_focus(events);
        self.reap_empty_workspaces(events);
        let changes = std::mem::take(&mut self.pending);
        for (window, from) in changes.moved {
            if let Some(to) = self.window_workspace(window).filter(|to| *to != from) {
                events.push(WmEvent::WindowMoved {
                    window,
                    from_workspace: from,
                    to_workspace: to,
                });
            }
        }
        for ws in changes.dirty_layout {
            self.relayout_workspace(ws, events);
        }
        for top in changes.dirty_floating {
            if let Some(ws) = self.workspace_of(top)
                && let Some(rect) = self
                    .containers
                    .get(&top)
                    .filter(|c| c.floating)
                    .map(|c| c.floating_rect)
            {
                let (inner_gap, _) = self.effective_workspace_gaps(ws);
                let spacing = Spacing {
                    inner_gap,
                    tab_bar_height: self.tab_bar_height.max(0.0),
                    hide_lone_tab: self.hide_lone_tab,
                };
                layout_subtree(top, rect, spacing, &mut self.containers);
                self.layout_rev = self.layout_rev.wrapping_add(1);
                events.push(WmEvent::LayoutChanged { workspace: ws });
            }
        }
    }

    /// Run `cmd`; tree commands act on `selected`, or on what is focused.
    fn run_command(
        &mut self,
        cmd: WmCommand,
        selected: Option<NodeId>,
        events: &mut Vec<WmEvent>,
    ) -> Result<(), CommandError> {
        match cmd {
            WmCommand::Nop(payload) => {
                if let Some(p) = payload {
                    events.push(WmEvent::NopTriggered {
                        payload: p,
                        binding: self.active_binding_trigger.clone(),
                        is_tick: false,
                    });
                }
            }
            WmCommand::Exec(command) => events.push(WmEvent::SpawnRequested(command)),
            WmCommand::ToggleOverview => events.push(WmEvent::OverviewToggled),
            WmCommand::ToggleAgentHud => events.push(WmEvent::AgentHudToggled),
            WmCommand::ToggleTimelineScrub => events.push(WmEvent::TimelineScrubToggled),
            WmCommand::ToggleCommandPalette => events.push(WmEvent::CommandPaletteToggled),
            WmCommand::ReloadConfig => events.push(WmEvent::ReloadRequested),
            WmCommand::Exit => events.push(WmEvent::ExitRequested),
            WmCommand::SeatCursor(warp) => events.push(WmEvent::CursorWarpRequested(warp)),
            WmCommand::SetBindingMode(mode) => {
                if self.active_binding_mode != mode {
                    self.active_binding_mode = mode.clone();
                    events.push(WmEvent::BindingModeChanged { mode });
                }
            }
            WmCommand::LayerEffects {
                namespace,
                directives,
            } => {
                let entry = self.layer_effects.entry(namespace.clone()).or_default();
                if entry.apply_directives(&directives).is_ok() {
                    events.push(WmEvent::LayerEffectsUpdated { namespace });
                }
            }
            WmCommand::WorkspaceTransform {
                target,
                scale,
                alpha,
                dx,
                dy,
            } => {
                self.apply_workspace_transform(&target, scale, alpha, dx, dy, events)?;
            }
            WmCommand::ForWindow(mut rule) => {
                rule.precompile();
                self.window_rules.push(*rule);
            }
            WmCommand::SetHideLoneTab(on) => {
                let next = on.unwrap_or(!self.hide_lone_tab);
                events.extend(self.set_hide_lone_tab(next));
            }
            WmCommand::WithCriteria {
                criteria,
                same_match,
                inner,
            } => {
                if !same_match {
                    self.criteria_matches = self.match_criteria(&criteria);
                }
                return self.run_on_matches(*inner, events);
            }
            WmCommand::SetWorkspaceEngine(engine) => {
                if let Some(ws_id) = self.active_workspace_id() {
                    if let Some(ws) = self.workspaces.get_mut(&ws_id) {
                        ws.layout_engine = engine;
                    }
                    self.mark_dirty(ws_id);
                }
            }
            WmCommand::FocusWorkspace(name) => {
                self.focus_workspace(&name, false, true, events)?;
            }
            WmCommand::FocusWorkspaceNumber(name) => {
                self.focus_workspace(&name, true, true, events)?;
            }
            WmCommand::FocusWorkspaceNoBackAndForth { name, by_number } => {
                self.focus_workspace(&name, by_number, false, events)?;
            }
            WmCommand::MoveWorkspaceToOutput(target) => {
                self.move_active_workspace_to_output(&target, events)?;
            }
            WmCommand::RenameWorkspace {
                old,
                old_is_number,
                new,
            } => {
                self.rename_workspace(old.as_deref(), old_is_number, &new, events)?;
            }
            WmCommand::SetGaps { inner, outer } => {
                let next_inner = inner.unwrap_or(self.inner_gap);
                let next_outer = outer.unwrap_or(self.outer_gap);
                events.extend(self.set_gaps(next_inner, next_outer));
            }
            WmCommand::FocusOutput(out_id) => {
                self.focus_output(out_id, events);
            }
            WmCommand::FocusOutputName(name) => {
                let out_id = self
                    .resolve_output_target(&name)
                    .ok_or_else(|| CommandError::invalid("There is no output with that name."))?;
                self.focus_output(out_id, events);
            }
            WmCommand::OutputPower { target, action } => {
                let target_ids: Vec<OutputId> = if target == "*" {
                    self.outputs.keys().copied().collect()
                } else {
                    self.find_output_by_name(&target).into_iter().collect()
                };
                for oid in target_ids {
                    if let Some(out) = self.outputs.get_mut(&oid) {
                        let next_power = match action {
                            OutputPowerAction::On => true,
                            OutputPowerAction::Off => false,
                            OutputPowerAction::Toggle => !out.power,
                        };
                        out.power = next_power;
                        events.push(WmEvent::OutputPowerChanged {
                            output: oid,
                            power: next_power,
                        });
                    }
                }
            }
            WmCommand::OutputBackground { target, path, mode } => {
                events.push(WmEvent::BackgroundChanged { target, path, mode });
            }
            WmCommand::Undo => {
                if let Some(step) = self.undo() {
                    events.extend(step.events);
                }
            }
            WmCommand::Redo => {
                if let Some(step) = self.redo() {
                    events.extend(step.events);
                }
            }
            WmCommand::AnnotateWindow { window, annotation } => {
                events.extend(self.annotate_window(window, annotation));
            }
            WmCommand::CreateAgentWorkspace {
                name,
                owner,
                width,
                height,
            } => {
                if let Ok((_, evs)) =
                    self.create_agent_workspace(name, owner, Size::new(width, height))
                {
                    events.extend(evs);
                }
            }
            WmCommand::DestroyAgentWorkspace { name } => {
                if let Ok(evs) = self.destroy_agent_workspace(&name) {
                    events.extend(evs);
                }
            }
            WmCommand::AssignWindowToWorkspace { window, workspace } => {
                events.extend(self.assign_window_to_workspace(window, &workspace, false));
            }
            WmCommand::ApplySolvedLayout { workspace, layout } => {
                events.extend(self.materialize_solved_layout(&workspace, &layout));
            }
            WmCommand::OutputConfig { target, directives } => {
                events.push(WmEvent::OutputConfigRequested { target, directives });
            }
            tree_command => return self.run_tree_command(tree_command, selected, events),
        }
        Ok(())
    }

    /// Run `cmd` on everything in `criteria_matches`. The last failure is the result.
    fn run_on_matches(
        &mut self,
        cmd: WmCommand,
        events: &mut Vec<WmEvent>,
    ) -> Result<(), CommandError> {
        let matches = self.criteria_matches.clone();
        if matches.is_empty() {
            return Err(CommandError::failed("No matching node."));
        }
        let mut result = Ok(());
        for id in matches {
            if !self.containers.contains_key(&id) {
                continue;
            }
            if let Err(error) = self.run_command(cmd.clone(), Some(id), events) {
                let ends_list = error.ends_list();
                result = Err(error);
                if ends_list {
                    break;
                }
            }
            self.finish_changes(events);
        }
        result
    }

    /// Focus what was last focused on the visible workspace of `output`.
    pub(crate) fn focus_output(&mut self, output: OutputId, events: &mut Vec<WmEvent>) {
        if let Some(ws) = self.outputs.get(&output).map(|o| o.active_workspace) {
            self.focus_workspace_by_id(ws, events);
        }
    }

    /// Materialize a [`SolvedLayout`] container tree onto `workspace_name`, moving referenced
    /// windows onto the workspace if needed, preserving any unreferenced tiled windows so zero
    /// containers are ever orphaned, and preserving human focus when targeting an offscreen or
    /// inactive workspace.
    fn materialize_solved_layout(
        &mut self,
        workspace_name: &str,
        solved: &SolvedLayout,
    ) -> Vec<WmEvent> {
        let mut events = Vec::new();
        let Some(ws_id) = self.find_workspace_by_name(workspace_name) else {
            return events;
        };
        let Some(root_solved) = &solved.root else {
            return events;
        };

        // Take the windows of the solution out of wherever they are, then build the new tree from
        // them. What else is tiled here keeps its windows, after the solved ones.
        let solved_nodes: Vec<NodeId> = solved
            .placements
            .iter()
            .filter_map(|pane| self.window_to_node.get(&pane.window_id).copied())
            .collect();
        if solved_nodes.is_empty() {
            return events;
        }
        let Some(root_id) = self.root_of(ws_id) else {
            return events;
        };
        let was_focused = self.focused_node;
        for &id in &solved_nodes {
            let parent = self.parent(id);
            self.scratchpad.retain(|n| *n != id);
            if let Some(c) = self.containers.get_mut(&id) {
                c.fullscreen = FullscreenMode::None;
            }
            self.add_child(root_id, id);
            if let Some(parent) = parent.filter(|p| *p != root_id) {
                self.reap_empty(parent);
            }
        }
        let leftover: Vec<NodeId> = self
            .subtree(root_id)
            .into_iter()
            .filter(|id| self.is_window(*id) && !solved_nodes.contains(id))
            .collect();
        for &id in &leftover {
            let parent = self.parent(id);
            self.add_child(root_id, id);
            if let Some(parent) = parent.filter(|p| *p != root_id) {
                self.reap_empty(parent);
            }
        }
        if let Some(ws) = self.workspaces.get_mut(&ws_id) {
            ws.layout_engine = LayoutEngineKind::ManualTree;
        }
        match root_solved {
            SolvedNode::Leaf { .. } => {
                self.set_layout(root_id, LayoutMode::SplitH);
                self.materialize_solved_node(root_id, root_solved);
            }
            SolvedNode::Branch {
                layout, children, ..
            } => {
                self.set_layout(root_id, *layout);
                for child in children {
                    self.materialize_solved_node(root_id, child);
                }
            }
        }
        // Solved weights are relative to each other; the rest gets an average share.
        for &id in &leftover {
            self.add_child(root_id, id);
            self.reset_size(id);
        }
        // Focus a window of the solution, unless the user was on another one.
        if self.active_workspace_id() == Some(ws_id)
            && was_focused.is_none_or(|f| !self.containers.contains_key(&f))
            && let Some(&first) = solved_nodes.first()
        {
            self.set_focus(first, &mut events);
        }
        self.finish_changes(&mut events);
        events
    }

    /// Append the tree of `node` to `parent`. Its windows are on the workspace already.
    fn materialize_solved_node(&mut self, parent: NodeId, node: &SolvedNode) {
        let (id, weight) = match node {
            SolvedNode::Leaf {
                window_id, weight, ..
            } => {
                let Some(&id) = self.window_to_node.get(window_id) else {
                    return;
                };
                self.add_child(parent, id);
                (id, *weight)
            }
            SolvedNode::Branch {
                layout,
                weight,
                children,
                ..
            } => {
                let id = self.add_branch(parent, *layout);
                for child in children {
                    self.materialize_solved_node(id, child);
                }
                let id = match *self.children(id) {
                    [] => {
                        self.reap_empty(id);
                        return;
                    }
                    [only] => {
                        self.dissolve(id, only);
                        only
                    }
                    _ => id,
                };
                (id, *weight)
            }
        };
        if let Some(c) = self.containers.get_mut(&id) {
            c.width_fraction = weight.max(0.01);
            c.height_fraction = weight.max(0.01);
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
        // Offscreen Agent Workspaces are strictly decoupled from physical outputs and never
        // hijack the user's active output workspace or human keyboard focus.
        if self
            .workspaces
            .get(&ws_id)
            .is_some_and(|w| !w.kind.is_agent())
        {
            self.focus_workspace_by_id(ws_id, events);
        }
    }

    #[must_use]
    pub fn workspace_area(&self, ws_id: WorkspaceId) -> Rect {
        let raw = match self.workspaces.get(&ws_id) {
            Some(Workspace {
                kind: WorkspaceKind::Agent { logical_size, .. },
                ..
            }) => Rect::new(0.0, 0.0, logical_size.w.max(64.0), logical_size.h.max(64.0)),
            Some(ws) => ws
                .output
                .and_then(|oid| self.outputs.get(&oid))
                .map_or(Rect::new(0.0, 0.0, 1280.0, 720.0), |o| o.usable_area),
            None => Rect::new(0.0, 0.0, 1280.0, 720.0),
        };
        // As in sway, the inner gap also separates the windows from the edges of the workspace,
        // subject to `smart_gaps`.
        let (inner, outer) = self.effective_workspace_gaps(ws_id);
        let gap = outer + inner;
        if gap > 0.0 { raw.inset(gap) } else { raw }
    }

    pub(crate) fn relayout_workspace(&mut self, ws_id: WorkspaceId, events: &mut Vec<WmEvent>) {
        let Some(ws) = self.workspaces.get(&ws_id).cloned() else {
            return;
        };
        let area = self.workspace_area(ws_id);
        let full_output_rect = match &ws.kind {
            WorkspaceKind::Agent { logical_size, .. } => {
                Rect::new(0.0, 0.0, logical_size.w.max(64.0), logical_size.h.max(64.0))
            }
            WorkspaceKind::User => ws
                .output
                .and_then(|oid| self.outputs.get(&oid))
                .map_or(area, |o| o.rect),
        };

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

        let (effective_inner_gap, _) = self.effective_workspace_gaps(ws_id);
        let spacing = Spacing {
            inner_gap: effective_inner_gap,
            tab_bar_height: self.tab_bar_height.max(0.0),
            hide_lone_tab: self.hide_lone_tab,
        };
        arrange_workspace(&ws, area, spacing, &mut self.containers);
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

        let mut configures_to_emit = Vec::new();
        for c in self.containers.values() {
            if c.workspace == ws_id
                && let ContainerKind::Leaf(meta) = &c.kind
            {
                let changed = before
                    .get(&meta.window)
                    .is_none_or(|prev| !prev.approx_eq(c.rect, 0.5));
                if changed && !c.rect.is_empty() {
                    configures_to_emit.push((meta.window, c.rect));
                }
            }
        }
        for (window, rect) in configures_to_emit {
            let serial = self.configures.issue(window, rect, self.clock_ms);
            events.push(WmEvent::ConfigureRequested {
                window,
                rect,
                serial,
            });
        }
        events.push(WmEvent::LayoutChanged { workspace: ws_id });
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::command::{Direction, SplitOrientation};

    #[test]
    fn splith_tiles_two_windows_side_by_side() {
        let mut wm = WmState::new();
        wm.add_output("eDP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (w1, _) = wm.open_window("term-1", "foot");
        let (w2, _) = wm.open_window("term-2", "foot");
        assert!(wm.check_invariants().is_ok());

        let r1 = wm.window_rect(w1).expect("w1 rect");
        let r2 = wm.window_rect(w2).expect("w2 rect");
        assert!(r1.approx_eq(Rect::new(0.0, 0.0, 640.0, 720.0), 0.5));
        assert!(r2.approx_eq(Rect::new(640.0, 0.0, 640.0, 720.0), 0.5));
        assert_eq!(wm.focused_window(), Some(w2));
    }

    #[test]
    fn nested_split_and_focus_navigation() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1200.0, 800.0), 1.0);
        let (w1, _) = wm.open_window("a", "app");
        let (w2, _) = wm.open_window("b", "app");
        wm.apply(WmCommand::Split(SplitOrientation::Vertical));
        let (w3, _) = wm.open_window("c", "app");
        assert!(wm.check_invariants().is_ok());

        assert!(
            wm.window_rect(w1)
                .unwrap()
                .approx_eq(Rect::new(0.0, 0.0, 600.0, 800.0), 0.5)
        );
        assert!(
            wm.window_rect(w2)
                .unwrap()
                .approx_eq(Rect::new(600.0, 0.0, 600.0, 400.0), 0.5)
        );
        assert!(
            wm.window_rect(w3)
                .unwrap()
                .approx_eq(Rect::new(600.0, 400.0, 600.0, 400.0), 0.5)
        );

        assert_eq!(wm.focused_window(), Some(w3));
        wm.apply(WmCommand::FocusDirection(Direction::Up));
        assert_eq!(wm.focused_window(), Some(w2));
        wm.apply(WmCommand::FocusDirection(Direction::Left));
        assert_eq!(wm.focused_window(), Some(w1));
    }

    #[test]
    fn pluggable_master_stack_layout_works() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1000.0, 600.0), 1.0);
        wm.apply(WmCommand::SetWorkspaceEngine(LayoutEngineKind::MasterStack));
        let (w1, _) = wm.open_window("master", "app");
        let (w2, _) = wm.open_window("stack-1", "app");
        let (w3, _) = wm.open_window("stack-2", "app");
        assert!(wm.check_invariants().is_ok());

        assert!(
            wm.window_rect(w1)
                .unwrap()
                .approx_eq(Rect::new(0.0, 0.0, 550.0, 600.0), 0.5)
        );
        assert!(
            wm.window_rect(w2)
                .unwrap()
                .approx_eq(Rect::new(550.0, 0.0, 450.0, 300.0), 0.5)
        );
        assert!(
            wm.window_rect(w3)
                .unwrap()
                .approx_eq(Rect::new(550.0, 300.0, 450.0, 300.0), 0.5)
        );
    }

    #[test]
    fn output_hotplug_migrates_workspaces_cleanly() {
        let mut wm = WmState::new();
        let (out1, _) = wm.add_output("HDMI-1", Rect::new(0.0, 0.0, 1920.0, 1080.0), 1.0);
        let (out2, _) = wm.add_output("DP-1", Rect::new(1920.0, 0.0, 1280.0, 720.0), 1.0);
        let (w1, _) = wm.open_window("kept", "app");
        wm.remove_output(out1);
        assert!(wm.check_invariants().is_ok());
        assert_eq!(wm.focused_output, Some(out2));
        assert!(wm.window_to_node.contains_key(&w1));
    }

    #[test]
    fn workspace_number_and_window_rules_work() {
        let mut wm = WmState::new();
        wm.window_rules.push(WindowRule {
            app_id: Some("pwvucontrol".to_string()),
            floating: Some(true),
            sticky: Some(true),
            ..WindowRule::default()
        });
        wm.add_output("eDP-1", Rect::new(0.0, 0.0, 1920.0, 1080.0), 1.0);
        wm.apply(WmCommand::FocusWorkspaceNumber("17:w3".to_string()));
        assert_eq!(
            wm.workspaces[&wm.active_workspace_id().unwrap()].name,
            "17:w3"
        );
        // Switching by `17` finds existing `17:w3` instead of creating a duplicate!
        wm.apply(WmCommand::FocusWorkspaceNumber("17:renamed".to_string()));
        // (The empty workspace it started on is gone.)
        assert_eq!(wm.workspaces.len(), 1);

        let (w_float, _) = wm.open_window("Volume", "pwvucontrol");
        let container = &wm.containers[&wm.window_to_node[&w_float]];
        assert!(container.floating);
        assert!(container.sticky);
        assert!(wm.check_invariants().is_ok());
    }

    #[test]
    fn transaction_dry_run_undo_redo_and_annotations() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1200.0, 800.0), 1.0);
        let (w1, _) = wm.open_window("editor", "code");
        let (w2, _) = wm.open_window("browser", "firefox");
        let (w3, _) = wm.open_window("terminal", "foot");

        let before_snap = WmSnapshot::capture(&wm);
        let cmds = vec![
            WmCommand::FocusWindow(w2),
            WmCommand::MoveToWorkspace("2".to_string()),
            WmCommand::FocusWorkspace("2".to_string()),
            WmCommand::AnnotateWindow {
                window: w2,
                annotation: AgentAnnotation {
                    badge: Some("PR".to_string()),
                    status: Some("reviewing".to_string()),
                    owner: Some("agent-1".to_string()),
                    tags: [("pr".to_string(), "42".to_string())].into_iter().collect(),
                },
            },
        ];

        // Dry run returns accurate LayoutDiff without mutating live state.
        let preview = wm.dry_run_transaction(&cmds);
        assert!(preview.changed);
        assert!(WmSnapshot::capture(&wm).structural_eq(&before_snap));
        assert_eq!(wm.history.undo_depth(), 0);
        assert!(wm.window_annotation(w2).unwrap().is_empty());
        assert_eq!(preview.focus_before, Some(w3));
        assert_eq!(preview.focus_after, Some(w2));
        assert_eq!(preview.workspace_changes.len(), 1);
        assert_eq!(preview.workspace_changes[0].after.as_deref(), Some("2"));
        assert!(preview.window_changes.iter().any(|wc| wc.window == w2));

        // Commit transaction atomically.
        let outcome = wm.apply_transaction("move browser to ws2", cmds);
        assert!(outcome.checkpoint_id.is_some());
        assert_eq!(outcome.diff, preview);
        assert_eq!(wm.history.undo_depth(), 1);
        assert_eq!(wm.history.redo_depth(), 0);
        assert_eq!(wm.focused_window(), Some(w2));
        assert_eq!(
            wm.window_annotation(w2).unwrap().badge.as_deref(),
            Some("PR")
        );
        let after_snap = WmSnapshot::capture(&wm);
        assert!(wm.check_invariants().is_ok());

        // Undo restores exact prior state in one step.
        let undone = wm.undo().expect("undo entry");
        assert_eq!(undone.entry.label, "move browser to ws2");
        assert!(WmSnapshot::capture(&wm).structural_eq(&before_snap));
        assert_eq!(wm.history.undo_depth(), 0);
        assert_eq!(wm.history.redo_depth(), 1);
        assert!(wm.window_annotation(w2).unwrap().is_empty());
        assert!(wm.check_invariants().is_ok());

        // Redo restores exact post-transaction state in one step.
        let redone = wm.redo().expect("redo entry");
        assert_eq!(redone.entry.label, "move browser to ws2");
        assert!(WmSnapshot::capture(&wm).structural_eq(&after_snap));
        assert_eq!(wm.history.undo_depth(), 1);
        assert_eq!(wm.history.redo_depth(), 0);
        assert_eq!(
            wm.window_annotation(w2).unwrap().badge.as_deref(),
            Some("PR")
        );
        assert!(wm.check_invariants().is_ok());

        // Verify poise_undo / poise_redo via WmCommand::apply.
        let evs = wm.apply(WmCommand::Undo);
        assert!(
            evs.iter()
                .any(|e| matches!(e, WmEvent::HistoryRestored { is_redo: false, .. }))
        );
        assert!(WmSnapshot::capture(&wm).structural_eq(&before_snap));
        let evs = wm.apply(WmCommand::Redo);
        assert!(
            evs.iter()
                .any(|e| matches!(e, WmEvent::HistoryRestored { is_redo: true, .. }))
        );
        assert!(WmSnapshot::capture(&wm).structural_eq(&after_snap));

        // Ensure w1 is still valid and bounded history evicts oldest.
        assert!(wm.window_rect(w1).is_some());
        wm.history = WmHistory::new(2);
        wm.apply_transaction(
            "t1",
            vec![WmCommand::SetGaps {
                inner: Some(4.0),
                outer: None,
            }],
        );
        wm.apply_transaction(
            "t2",
            vec![WmCommand::SetGaps {
                inner: Some(8.0),
                outer: None,
            }],
        );
        wm.apply_transaction(
            "t3",
            vec![WmCommand::SetGaps {
                inner: Some(12.0),
                outer: None,
            }],
        );
        assert_eq!(wm.history.undo_depth(), 2);
        assert_eq!(wm.history.undo_entries()[0].label, "t2");
        assert_eq!(wm.history.undo_entries()[1].label, "t3");
    }

    #[derive(Debug, Clone)]
    enum TxOp {
        SplitH,
        SplitV,
        FocusDir(Direction),
        MoveDir(Direction),
        ToggleFloat,
        ToggleFullscreen,
        SwitchWs(u8),
        MoveToWs(u8),
        SetLayout(LayoutMode),
        SetGaps(u8),
        MasterStack,
        ManualTree,
    }

    fn tx_op_strategy() -> impl Strategy<Value = TxOp> {
        prop_oneof![
            Just(TxOp::SplitH),
            Just(TxOp::SplitV),
            Just(TxOp::FocusDir(Direction::Left)),
            Just(TxOp::FocusDir(Direction::Right)),
            Just(TxOp::FocusDir(Direction::Up)),
            Just(TxOp::FocusDir(Direction::Down)),
            Just(TxOp::MoveDir(Direction::Left)),
            Just(TxOp::MoveDir(Direction::Right)),
            Just(TxOp::ToggleFloat),
            Just(TxOp::ToggleFullscreen),
            (1u8..=3).prop_map(TxOp::SwitchWs),
            (1u8..=3).prop_map(TxOp::MoveToWs),
            Just(TxOp::SetLayout(LayoutMode::SplitH)),
            Just(TxOp::SetLayout(LayoutMode::SplitV)),
            Just(TxOp::SetLayout(LayoutMode::Tabbed)),
            Just(TxOp::SetLayout(LayoutMode::Stacked)),
            (0u8..=16).prop_map(TxOp::SetGaps),
            Just(TxOp::MasterStack),
            Just(TxOp::ManualTree),
        ]
    }

    fn tx_op_to_cmd(op: &TxOp) -> WmCommand {
        match op {
            TxOp::SplitH => WmCommand::Split(SplitOrientation::Horizontal),
            TxOp::SplitV => WmCommand::Split(SplitOrientation::Vertical),
            TxOp::FocusDir(d) => WmCommand::FocusDirection(*d),
            TxOp::MoveDir(d) => WmCommand::MoveDirection(*d),
            TxOp::ToggleFloat => WmCommand::ToggleFloating,
            TxOp::ToggleFullscreen => WmCommand::SetFullscreen {
                enable: None,
                global: false,
            },
            TxOp::SwitchWs(n) => WmCommand::FocusWorkspace(n.to_string()),
            TxOp::MoveToWs(n) => WmCommand::MoveToWorkspace(n.to_string()),
            TxOp::SetLayout(l) => WmCommand::SetLayout(*l),
            TxOp::SetGaps(g) => WmCommand::SetGaps {
                inner: Some(f32::from(*g)),
                outer: None,
            },
            TxOp::MasterStack => WmCommand::SetWorkspaceEngine(LayoutEngineKind::MasterStack),
            TxOp::ManualTree => WmCommand::SetWorkspaceEngine(LayoutEngineKind::ManualTree),
        }
    }

    proptest! {
        #[test]
        fn transaction_undo_redo_round_trip_and_dry_run_invariants(
            batches in prop::collection::vec(prop::collection::vec(tx_op_strategy(), 1..5), 1..12)
        ) {
            let mut wm = WmState::new();
            wm.add_output("test-0", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
            for i in 0..4 {
                let _ = wm.open_window(format!("win-{i}"), format!("app-{i}"));
            }

            let mut snapshots = vec![WmSnapshot::capture(&wm)];

            for (idx, batch) in batches.iter().enumerate() {
                let cmds: Vec<WmCommand> = batch.iter().map(tx_op_to_cmd).collect();
                let before = WmSnapshot::capture(&wm);

                let dry = wm.dry_run_transaction(&cmds);
                prop_assert!(
                    WmSnapshot::capture(&wm).structural_eq(&before),
                    "dry_run_transaction mutated live state at batch {idx}"
                );

                let outcome = wm.apply_transaction(format!("batch-{idx}"), cmds);
                prop_assert_eq!(outcome.diff, dry);
                prop_assert!(wm.check_invariants().is_ok());

                if outcome.checkpoint_id.is_some() {
                    snapshots.push(WmSnapshot::capture(&wm));
                }
            }

            // Undo every committed checkpoint and assert exact restoration at every step.
            for expected in snapshots.iter().rev().skip(1) {
                let step = wm.undo();
                prop_assert!(step.is_some());
                prop_assert!(wm.check_invariants().is_ok());
                prop_assert!(WmSnapshot::capture(&wm).structural_eq(expected));
            }
            prop_assert!(wm.undo().is_none());

            // Redo every checkpoint and assert exact forward replay.
            for expected in snapshots.iter().skip(1) {
                let step = wm.redo();
                prop_assert!(step.is_some());
                prop_assert!(wm.check_invariants().is_ok());
                prop_assert!(WmSnapshot::capture(&wm).structural_eq(expected));
            }
            prop_assert!(wm.redo().is_none());
        }
    }

    #[derive(Debug, Clone)]
    enum Op {
        Open,
        CloseFocused,
        SplitH,
        SplitV,
        FocusDir(Direction),
        MoveDir(Direction),
        ToggleFloat,
        ToggleFullscreen,
        SwitchWs(u8),
        MoveToWs(u8),
        SetLayout(LayoutMode),
        ScratchMove,
        ScratchToggle,
    }

    fn op_strategy() -> impl Strategy<Value = Op> {
        prop_oneof![
            4 => Just(Op::Open),
            2 => Just(Op::CloseFocused),
            2 => Just(Op::SplitH),
            2 => Just(Op::SplitV),
            2 => prop_oneof![
                Just(Op::FocusDir(Direction::Left)),
                Just(Op::FocusDir(Direction::Right)),
                Just(Op::FocusDir(Direction::Up)),
                Just(Op::FocusDir(Direction::Down)),
            ],
            2 => prop_oneof![
                Just(Op::MoveDir(Direction::Left)),
                Just(Op::MoveDir(Direction::Right)),
                Just(Op::MoveDir(Direction::Up)),
                Just(Op::MoveDir(Direction::Down)),
            ],
            2 => Just(Op::ToggleFloat),
            1 => Just(Op::ToggleFullscreen),
            2 => (1u8..=4).prop_map(Op::SwitchWs),
            2 => (1u8..=4).prop_map(Op::MoveToWs),
            2 => prop_oneof![
                Just(Op::SetLayout(LayoutMode::SplitH)),
                Just(Op::SetLayout(LayoutMode::SplitV)),
                Just(Op::SetLayout(LayoutMode::Tabbed)),
                Just(Op::SetLayout(LayoutMode::Stacked)),
            ],
            1 => Just(Op::ScratchMove),
            1 => Just(Op::ScratchToggle),
        ]
    }

    proptest! {
        #[test]
        fn arbitrary_wm_operations_preserve_all_invariants(ops in prop::collection::vec(op_strategy(), 1..60)) {
            let mut wm = WmState::new();
            wm.add_output("test-0", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);

            for (i, op) in ops.into_iter().enumerate() {
                match op {
                    Op::Open => {
                        let _ = wm.open_window(format!("w-{i}"), "test");
                    }
                    Op::CloseFocused => {
                        if let Some(w) = wm.focused_window() {
                            wm.close_window(w);
                        }
                    }
                    Op::SplitH => { wm.apply(WmCommand::Split(SplitOrientation::Horizontal)); }
                    Op::SplitV => { wm.apply(WmCommand::Split(SplitOrientation::Vertical)); }
                    Op::FocusDir(d) => { wm.apply(WmCommand::FocusDirection(d)); }
                    Op::MoveDir(d) => { wm.apply(WmCommand::MoveDirection(d)); }
                    Op::ToggleFloat => { wm.apply(WmCommand::ToggleFloating); }
                    Op::ToggleFullscreen => { wm.apply(WmCommand::SetFullscreen {
                        enable: None,
                        global: false,
                    }); }
                    Op::SwitchWs(n) => { wm.apply(WmCommand::FocusWorkspace(n.to_string())); }
                    Op::MoveToWs(n) => { wm.apply(WmCommand::MoveToWorkspace(n.to_string())); }
                    Op::SetLayout(l) => { wm.apply(WmCommand::SetLayout(l)); }
                    Op::ScratchMove => { wm.apply(WmCommand::MoveToScratchpad); }
                    Op::ScratchToggle => { wm.apply(WmCommand::ToggleScratchpad); }
                }
                if let Err(err) = wm.check_invariants() {
                    prop_assert!(false, "invariant broken at step {i}: {err}");
                }
            }
        }
    }

    #[test]
    fn agent_workspace_lifecycle_layout_and_non_disruptive_assignment() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1920.0, 1080.0), 1.0);
        let (user_win, _) = wm.open_window("Editor", "nvim");
        let user_ws = wm.active_workspace_id().unwrap();
        assert_eq!(wm.focused_window(), Some(user_win));

        // Create a sandboxed offscreen agent workspace with its own 800x600 logical geometry.
        let (agent_ws, evs) = wm
            .create_agent_workspace("agent-1", "claude", Size::new(800.0, 600.0))
            .expect("create agent workspace");
        assert!(
            evs.iter()
                .any(|e| matches!(e, WmEvent::WorkspaceCreated { is_agent: true, .. }))
        );
        assert!(wm.workspaces[&agent_ws].output.is_none());
        assert_eq!(wm.workspaces[&agent_ws].kind.owner(), Some("claude"));
        assert_eq!(wm.active_workspace_id(), Some(user_ws));
        assert_eq!(wm.focused_window(), Some(user_win));

        // Cannot overwrite an existing user workspace with an agent workspace.
        assert!(
            wm.create_agent_workspace("1", "claude", Size::new(800.0, 600.0))
                .is_err()
        );

        // Open two windows directly on the agent workspace -> tiled at 400x600 each, independent
        // of the 1920x1080 physical output, and NEVER stealing human focus or active workspace!
        let (a1, _) = wm
            .open_window_on_workspace(agent_ws, "agent-term", "foot")
            .expect("open a1");
        let (a2, _) = wm
            .open_window_on_workspace(agent_ws, "agent-browser", "firefox")
            .expect("open a2");
        assert!(wm.check_invariants().is_ok());
        assert_eq!(wm.active_workspace_id(), Some(user_ws));
        assert_eq!(wm.focused_window(), Some(user_win));
        assert!(!wm.is_window_visible(a1));
        assert!(!wm.is_window_visible(a2));
        assert!(wm.is_window_visible(user_win));

        assert!(
            wm.window_rect(a1)
                .unwrap()
                .approx_eq(Rect::new(0.0, 0.0, 400.0, 600.0), 0.5)
        );
        assert!(
            wm.window_rect(a2)
                .unwrap()
                .approx_eq(Rect::new(400.0, 0.0, 400.0, 600.0), 0.5)
        );

        // Focusing a window inside the agent workspace updates agent ws focus_history without
        // disturbing user focus or active workspace.
        let _ = wm.apply(WmCommand::FocusWindow(a1));
        assert_eq!(wm.active_workspace_id(), Some(user_ws));
        assert_eq!(wm.focused_window(), Some(user_win));
        let agent_focus_node = wm.focus_inactive(wm.workspaces[&agent_ws].root);
        assert_eq!(
            wm.containers[&agent_focus_node].as_leaf().unwrap().window,
            a1
        );

        // Assign a newly opened window non-disruptively to the agent workspace.
        let (extra, _) = wm.open_window("extra", "term");
        assert_eq!(wm.focused_window(), Some(extra));
        let move_evs = wm.assign_window_to_workspace(extra, "agent-1", false);
        assert!(
            move_evs
                .iter()
                .any(|e| matches!(e, WmEvent::WindowMoved { window, .. } if *window == extra))
        );
        assert_eq!(wm.window_workspace(extra), Some(agent_ws));
        assert_eq!(wm.focused_window(), Some(user_win));
        assert_eq!(wm.active_workspace_id(), Some(user_ws));
        assert!(wm.check_invariants().is_ok());

        // Destroying the agent workspace parks remaining windows safely in scratchpad, preserves
        // all invariants, and never disturbs user focus.
        let destroy_evs = wm
            .destroy_agent_workspace("agent-1")
            .expect("destroy agent workspace");
        assert!(
            destroy_evs.iter().any(
                |e| matches!(e, WmEvent::WorkspaceDestroyed { name, .. } if name == "agent-1")
            )
        );
        assert!(wm.find_workspace_by_name("agent-1").is_none());
        assert_eq!(wm.active_workspace_id(), Some(user_ws));
        assert_eq!(wm.focused_window(), Some(user_win));
        assert!(wm.check_invariants().is_ok());
    }

    proptest! {
        #[test]
        fn agent_workspace_operations_preserve_invariants_and_user_focus(
            ops in prop::collection::vec(0u8..6, 1..40)
        ) {
            let mut wm = WmState::new();
            wm.add_output("DP-1", Rect::new(0.0, 0.0, 1920.0, 1080.0), 1.0);
            let (user_win, _) = wm.open_window("user-main", "nvim");
            let user_ws = wm.active_workspace_id().unwrap();
            let mut agent_wins: Vec<WindowId> = Vec::new();

            for (i, op) in ops.into_iter().enumerate() {
                match op {
                    0 => {
                        let name = format!("agent-{}", i % 3);
                        let _ = wm.create_agent_workspace(
                            name,
                            "bot",
                            Size::new(640.0 + ((i % 4) as f32) * 160.0, 480.0),
                        );
                    }
                    1 => {
                        let name = format!("agent-{}", i % 3);
                        if let Some(ws_id) = wm.find_workspace_by_name(&name)
                            && let Ok((w, _)) = wm.open_window_on_workspace(ws_id, format!("a-{i}"), "agent")
                        {
                            agent_wins.push(w);
                        }
                    }
                    2 => {
                        if let Some(&w) = agent_wins.get(i % agent_wins.len().max(1)) {
                            let target = format!("agent-{}", (i + 1) % 3);
                            if wm.find_workspace_by_name(&target).is_some() {
                                let _ = wm.assign_window_to_workspace(w, &target, false);
                            }
                        }
                    }
                    3 => {
                        if let Some(&w) = agent_wins.get(i % agent_wins.len().max(1)) {
                            let _ = wm.apply(WmCommand::FocusWindow(w));
                        }
                    }
                    4 => {
                        let name = format!("agent-{}", i % 3);
                        let _ = wm.destroy_agent_workspace(&name);
                    }
                    _ => {
                        if let Some(w) = agent_wins.pop() {
                            let _ = wm.close_window(w);
                        }
                    }
                }
                prop_assert!(wm.check_invariants().is_ok());
                // User's active workspace and focused window must NEVER be hijacked by agent ops.
                prop_assert_eq!(wm.active_workspace_id(), Some(user_ws));
                prop_assert_eq!(wm.focused_window(), Some(user_win));
            }
        }
    }

    #[test]
    fn apply_and_dry_run_solved_layout_with_undo_and_offscreen_isolation() {
        use crate::solver::{PaneConstraint, PaneRole, PinnedEdge, solve_spatial_constraints};

        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1600.0, 900.0), 1.0);
        let (human_win, _) = wm.open_window("human-editor", "nvim");
        let human_ws = wm.active_workspace_id().unwrap();

        let (agent_ws, _) = wm
            .create_agent_workspace("agent:alpha", "alpha", Size::new(1200.0, 800.0))
            .unwrap();
        let (w1, _) = wm
            .open_window_on_workspace(agent_ws, "primary", "code")
            .unwrap();
        let (w2, _) = wm
            .open_window_on_workspace(agent_ws, "secondary", "term")
            .unwrap();
        let (w3, _) = wm
            .open_window_on_workspace(agent_ws, "ref-docs", "docs")
            .unwrap();

        let orig_w1 = wm.window_rect(w1).unwrap();
        let constraints = vec![
            PaneConstraint {
                window_id: w1,
                role: PaneRole::Primary,
                weight: 2.0,
                min_width: Some(500.0),
                min_height: None,
                preferred_aspect: Some(1.5),
                pinned_edge: None,
            },
            PaneConstraint {
                window_id: w2,
                role: PaneRole::Secondary,
                weight: 1.0,
                min_width: None,
                min_height: None,
                preferred_aspect: None,
                pinned_edge: None,
            },
            PaneConstraint {
                window_id: w3,
                role: PaneRole::Reference,
                weight: 0.6,
                min_width: Some(260.0),
                min_height: None,
                preferred_aspect: None,
                pinned_edge: Some(PinnedEdge::Right),
            },
        ];

        let bounds = wm.workspace_area(agent_ws);
        let solved = solve_spatial_constraints(bounds, wm.inner_gap, &constraints);

        // Dry-run returns non-empty diff with zero live mutation.
        let diff = wm.dry_run_solved_layout("agent:alpha", &solved);
        assert!(diff.changed);
        assert_eq!(wm.window_rect(w1).unwrap(), orig_w1);
        assert_eq!(wm.history.undo_depth(), 0);

        // Apply solved layout atomically with undo checkpoint; human focus stays untouched!
        let outcome = wm.apply_solved_layout("agent:alpha", "solve:alpha", &solved);
        assert!(outcome.checkpoint_id.is_some());
        assert!(outcome.diff.changed);
        assert!(wm.check_invariants().is_ok());
        assert_eq!(wm.active_workspace_id(), Some(human_ws));
        assert_eq!(wm.focused_window(), Some(human_win));

        // Materialized window rects match the solver's exact placements!
        for pane in &solved.placements {
            let live = wm.window_rect(pane.window_id).unwrap();
            assert!(
                live.approx_eq(pane.rect, 1.5),
                "window {} live rect {:?} != solved {:?}",
                pane.window_id,
                live,
                pane.rect
            );
        }

        // Undo reverts cleanly to exact prior geometry.
        let undone = wm.undo().expect("undo solved layout");
        assert!(undone.diff.changed);
        assert!(wm.check_invariants().is_ok());
        assert!(wm.window_rect(w1).unwrap().approx_eq(orig_w1, 1.0));
    }

    #[test]
    fn semantic_rules_auto_route_agent_windows_without_stealing_human_focus() {
        use crate::rules::{FocusPolicy, RuleAction, RuleMatcher, SemanticRule};

        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let human_ws = wm.active_workspace_id().unwrap();
        let (human_win, _) = wm.open_window("Human Editor", "zed");
        assert_eq!(wm.focused_window(), Some(human_win));

        // Register a rule routing `agent-*` to auto-created `agent:web` with NoFocus + working badge.
        wm.add_semantic_rule(SemanticRule {
            id: "route-agent-web".to_string(),
            description: Some("Isolate agent browsers".to_string()),
            matcher: RuleMatcher {
                app_id_glob: Some("agent-*".to_string()),
                title_contains: None,
                initial_only: true,
            },
            action: RuleAction {
                assign_workspace: Some("agent:web".to_string()),
                auto_create_agent_workspace: true,
                floating: Some(false),
                mark: Some("auto-routed".to_string()),
                annotation: Some(AgentAnnotation {
                    badge: Some("WEB".to_string()),
                    status: Some("working".to_string()),
                    owner: Some("web-agent".to_string()),
                    tags: BTreeMap::new(),
                }),
                focus_policy: FocusPolicy::NoFocus,
            },
            priority: 10,
        })
        .expect("add semantic rule");

        // Open an agent browser: must land on auto-created WorkspaceKind::Agent `agent:web`,
        // receive the annotation and mark, and NEVER steal focus or emit FocusChanged!
        let (agent_win, open_events) = wm.open_window("Agent Browser", "agent-browser");
        assert!(wm.check_invariants().is_ok());
        assert_eq!(wm.focused_window(), Some(human_win));
        assert_eq!(wm.active_workspace_id(), Some(human_ws));
        assert!(
            !open_events
                .iter()
                .any(|e| matches!(e, WmEvent::FocusChanged { .. })),
            "FocusChanged must NOT be emitted on NoFocus agent routing: {open_events:?}"
        );

        let agent_ws_id = wm.find_workspace_by_name("agent:web").expect("agent:web");
        assert!(wm.workspaces[&agent_ws_id].kind.is_agent());
        assert_eq!(wm.window_workspace(agent_win), Some(agent_ws_id));
        let ann = wm.window_annotation(agent_win).expect("annotation");
        assert_eq!(ann.status.as_deref(), Some("working"));
        assert_eq!(ann.badge.as_deref(), Some("WEB"));
        assert_eq!(ann.owner.as_deref(), Some("web-agent"));
        let agent_node = wm.window_to_node[&agent_win];
        assert!(
            wm.containers[&agent_node]
                .marks
                .contains(&"auto-routed".to_string())
        );

        // Dynamic non-initial rule triggers on title update and requests Peek without stealing focus.
        wm.add_semantic_rule(SemanticRule {
            id: "peek-on-approval".to_string(),
            description: None,
            matcher: RuleMatcher {
                app_id_glob: Some("agent-*".to_string()),
                title_contains: Some("APPROVAL".to_string()),
                initial_only: false,
            },
            action: RuleAction {
                assign_workspace: None,
                auto_create_agent_workspace: false,
                floating: None,
                mark: None,
                annotation: Some(AgentAnnotation {
                    badge: None,
                    status: Some("needs_approval".to_string()),
                    owner: None,
                    tags: BTreeMap::new(),
                }),
                focus_policy: FocusPolicy::Peek,
            },
            priority: 20,
        })
        .expect("add dynamic rule");

        let upd_events = wm.update_window_metadata(
            agent_win,
            Some("Checkout - APPROVAL Required".to_string()),
            None,
        );
        assert_eq!(wm.focused_window(), Some(human_win));
        assert_eq!(
            wm.window_annotation(agent_win)
                .and_then(|a| a.status.as_deref()),
            Some("needs_approval")
        );
        assert!(upd_events.iter().any(|e| matches!(
            e,
            WmEvent::AgentPeekRequested { workspace } if workspace == "agent:web"
        )));
    }

    #[test]
    fn inner_gap_also_applies_at_the_workspace_edges() {
        let mut wm = WmState::new();
        wm.inner_gap = 4.0;
        wm.outer_gap = 3.0;
        wm.add_output("eDP-1", Rect::new(0.0, 0.0, 1000.0, 500.0), 1.0);
        let (a, _) = wm.open_window("a", "A");
        let (b, _) = wm.open_window("b", "B");
        assert_eq!(wm.window_rect(a), Some(Rect::new(7.0, 7.0, 491.0, 486.0)));
        assert_eq!(wm.window_rect(b), Some(Rect::new(502.0, 7.0, 491.0, 486.0)));
    }

    #[test]
    fn for_window_dispatches_arbitrary_sway_commands_once_per_window() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        wm.default_blur_enabled = true;
        wm.default_shadows_enabled = false;

        // Register rules via both parse_for_window_rule and runtime Sway IPC `for_window`.
        let rule1 = crate::parse_for_window_rule(
            r#"for_window [app_id="^foot$"] floating enable, resize set 640 400, move position center, mark term, blur disable, shadows enable"#,
        )
        .expect("valid for_window");
        wm.window_rules.push(rule1);

        let (_, res) = wm.run_commands(
            r#"for_window [title="Picture-in-Picture"] move container to workspace 3, sticky enable, border none"#,
        );
        assert!(res.iter().all(Result::is_ok), "runtime for_window IPC");

        let (_, res) = wm.run_commands(r#"for_window [app_id="toggle-me"] floating toggle"#);
        assert!(res.iter().all(Result::is_ok));

        // Opening foot fires rule1 atomically across all chained commands.
        let (w_foot, _) = wm.open_window("shell", "foot");
        let n_foot = wm.window_to_node[&w_foot];
        assert!(wm.is_floating(n_foot));
        let r_foot = wm.window_rect(w_foot).unwrap();
        assert!(
            r_foot.approx_eq(Rect::new(320.0, 160.0, 640.0, 400.0), 1.0),
            "expected centered 640x400, got {r_foot:?}"
        );
        assert!(wm.containers[&n_foot].marks.contains(&"term".to_string()));
        let meta = wm.containers[&n_foot].as_leaf().unwrap();
        assert_eq!(meta.blur, Some(false));
        assert_eq!(meta.shadows, Some(true));

        // Title update triggers the PiP rule once, moving it to workspace 3.
        let (w_pip, _) = wm.open_window("YouTube", "firefox");
        wm.update_window_metadata(w_pip, Some("Picture-in-Picture".to_string()), None);
        let ws_pip = wm.window_workspace(w_pip).unwrap();
        assert_eq!(wm.workspaces[&ws_pip].name, "3");
        let n_pip = wm.window_to_node[&w_pip];
        assert!(wm.containers[&n_pip].sticky);
        assert!(wm.containers[&n_pip].as_leaf().unwrap().border_none);

        // Moving w_pip back to workspace 1 and changing title again must NOT re-trigger rule2.
        let (_, res) = wm.run_commands(r#"[app_id="firefox"] move container to workspace 1"#);
        assert!(res.iter().all(Result::is_ok));
        wm.update_window_metadata(w_pip, Some("Picture-in-Picture (2)".to_string()), None);
        let ws_after = wm.window_workspace(w_pip).unwrap();
        assert_eq!(wm.workspaces[&ws_after].name, "1");

        // `floating toggle` rule must fire once on open and NOT toggle back off on title update.
        let (w_tog, _) = wm.open_window("first", "toggle-me");
        let n_tog = wm.window_to_node[&w_tog];
        assert!(wm.is_floating(n_tog));
        wm.update_window_metadata(w_tog, Some("second".to_string()), None);
        assert!(wm.is_floating(n_tog));

        // Runtime per-window `blur toggle` and `shadows toggle` inherit global defaults when None.
        let (_, res) = wm.run_commands(r#"[app_id="firefox"] blur toggle, shadows toggle"#);
        assert!(res.iter().all(Result::is_ok));
        let pip_meta = wm.containers[&n_pip].as_leaf().unwrap();
        assert_eq!(pip_meta.blur, Some(false), "toggled from default true");
        assert_eq!(pip_meta.shadows, Some(true), "toggled from default false");
    }

    #[test]
    fn clone_without_history_skips_history_and_preserves_state() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (w1, _) = wm.open_window("a", "foot");
        wm.apply_transaction(
            "gap1",
            vec![WmCommand::SetGaps {
                inner: Some(6.0),
                outer: None,
            }],
        );
        wm.apply_transaction(
            "gap2",
            vec![WmCommand::SetGaps {
                inner: Some(12.0),
                outer: None,
            }],
        );
        assert_eq!(wm.history.undo_depth(), 2);

        let cloned = wm.clone_without_history();
        assert_eq!(cloned.history.undo_depth(), 0);
        assert_eq!(cloned.history.redo_depth(), 0);
        assert_eq!(cloned.history.capacity(), wm.history.capacity());
        assert_eq!(cloned.focused_window(), Some(w1));
        assert!((cloned.inner_gap - 12.0).abs() < 1e-4);
    }

    #[test]
    fn focus_hover_avoids_relayout_and_structural_eq_ignores_focus_seq() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (w1, _) = wm.open_window("left", "foot");
        let (w2, _) = wm.open_window("right", "firefox");
        assert_eq!(wm.focused_window(), Some(w2));

        let snap_before = WmSnapshot::capture(&wm);
        let rev_before = wm.layout_rev;

        // Switching focus between tiled siblings must NOT emit LayoutChanged or bump layout_rev.
        let ev1 = wm.apply(WmCommand::FocusWindow(w1));
        assert!(
            !ev1.iter()
                .any(|e| matches!(e, WmEvent::LayoutChanged { .. })),
            "focusing tiled sibling must not trigger relayout: {ev1:?}"
        );
        assert_eq!(wm.layout_rev, rev_before);

        let ev2 = wm.apply(WmCommand::FocusWindow(w2));
        assert!(
            !ev2.iter()
                .any(|e| matches!(e, WmEvent::LayoutChanged { .. })),
            "focusing back must not trigger relayout: {ev2:?}"
        );
        assert_eq!(wm.layout_rev, rev_before);

        // Focus A -> B -> A incremented `focus_seq`, yet snapshots remain structurally equal!
        let snap_after = WmSnapshot::capture(&wm);
        assert_ne!(snap_before.next_focus_seq, snap_after.next_focus_seq);
        assert!(snap_before.structural_eq(&snap_after));

        // By contrast, switching active tab inside a Tabbed container DOES mark layout dirty.
        wm.run_commands("layout tabbed");
        let rev_tab = wm.layout_rev;
        let ev_tab = wm.apply(WmCommand::FocusWindow(w1));
        assert!(
            ev_tab
                .iter()
                .any(|e| matches!(e, WmEvent::LayoutChanged { .. })),
            "changing active child of tabbed container must mark layout dirty"
        );
        assert!(wm.layout_rev > rev_tab);
    }

    #[test]
    fn floating_drag_api_avoids_relayout_churn_and_commits_once_on_end() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        wm.floating_min_size = (100, 80);
        wm.floating_max_size = (600, 500);
        let (_tiled, _) = wm.open_window("tiled", "foot");
        let (flt, _) = wm.open_window("dialog", "popup");
        wm.run_commands("floating enable, resize set 400 300");
        let start = wm.begin_floating_drag(flt).expect("floating start rect");
        let rev_before = wm.layout_rev;

        // 50 move ticks: zero LayoutChanged, zero ConfigureRequested, zero layout_rev bumps.
        for i in 1..=50 {
            let next = Rect::new(start.x + i as f32, start.y + i as f32, start.w, start.h);
            let evs = wm.update_floating_drag(flt, next);
            assert!(
                !evs.iter()
                    .any(|e| matches!(e, WmEvent::LayoutChanged { .. })),
                "move tick {i} must not emit LayoutChanged"
            );
            assert!(
                !evs.iter()
                    .any(|e| matches!(e, WmEvent::ConfigureRequested { .. })),
                "pure move tick {i} must not emit ConfigureRequested"
            );
            assert_eq!(wm.layout_rev, rev_before);
        }

        // Resize ticks clamp to floating_min_size / floating_max_size and emit ConfigureRequested
        // without emitting LayoutChanged.
        let too_small = Rect::new(start.x, start.y, 10.0, 10.0);
        let resize_evs = wm.update_floating_drag(flt, too_small);
        assert!(
            !resize_evs
                .iter()
                .any(|e| matches!(e, WmEvent::LayoutChanged { .. }))
        );
        assert!(
            resize_evs
                .iter()
                .any(|e| matches!(e, WmEvent::ConfigureRequested { window, .. } if *window == flt))
        );
        let clamped_rect = wm.window_rect(flt).unwrap();
        assert!((clamped_rect.w - 100.0).abs() < 0.5);
        assert!((clamped_rect.h - 80.0).abs() < 0.5);

        // end_floating_drag emits exactly one LayoutChanged and bumps layout_rev once.
        let end_evs = wm.end_floating_drag(flt);
        let layout_count = end_evs
            .iter()
            .filter(|e| matches!(e, WmEvent::LayoutChanged { .. }))
            .count();
        assert_eq!(layout_count, 1);
        assert_eq!(wm.layout_rev, rev_before + 1);
        assert!(wm.check_invariants().is_ok());
    }

    #[test]
    fn split_floating_leaves_match_floating_criteria_not_tiling() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (t1, _) = wm.open_window("tiled", "foot");
        let (f1, _) = wm.open_window("f1", "app1");
        wm.run_commands("floating enable; splitv");
        let (f2, _) = wm.open_window("f2", "app2");
        let n_t1 = wm.window_to_node[&t1];
        let n_f1 = wm.window_to_node[&f1];
        let n_f2 = wm.window_to_node[&f2];

        assert!(!wm.is_floating(n_t1));
        assert!(wm.is_floating(n_f1));
        assert!(wm.is_floating(n_f2));
        // Inside a split floating container, leaf `c.floating` is false while `is_floating` is true!
        assert!(!wm.containers[&n_f1].floating);
        assert!(!wm.containers[&n_f2].floating);

        let floating_crit = crate::criteria::WindowCriteria::parse("floating").unwrap();
        let tiling_crit = crate::criteria::WindowCriteria::parse("tiling").unwrap();
        let floating_matches = wm.match_criteria(&floating_crit);
        let tiling_matches = wm.match_criteria(&tiling_crit);

        assert!(floating_matches.contains(&n_f1));
        assert!(floating_matches.contains(&n_f2));
        assert!(!floating_matches.contains(&n_t1));
        assert_eq!(tiling_matches, vec![n_t1]);
    }

    #[test]
    fn reload_window_rules_preserves_applied_for_unchanged_rules() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let toggle_rule = crate::command::parse_for_window_rule(
            r#"for_window [app_id="^toggle"] floating toggle"#,
        )
        .unwrap();
        wm.set_window_rules(vec![toggle_rule.clone()]);

        let (w, _) = wm.open_window("win", "toggle-app");
        let nid = wm.window_to_node[&w];
        assert!(wm.is_floating(nid), "first open should float");

        // Reload with the same rule (plus a new rule): `floating toggle` MUST NOT re-fire.
        let mark_rule =
            crate::command::parse_for_window_rule(r#"for_window [app_id="^toggle"] mark reloaded"#)
                .unwrap();
        wm.set_window_rules(vec![mark_rule, toggle_rule]);
        wm.update_window_metadata(w, Some("new title".to_string()), None);
        assert!(
            wm.is_floating(nid),
            "unchanged floating toggle rule must not re-fire after reload"
        );
        assert!(
            wm.containers[&nid].marks.contains(&"reloaded".to_string()),
            "newly added rule should apply"
        );
    }

    #[test]
    fn assign_rules_auto_back_and_forth_and_smart_gaps_borders() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1200.0, 800.0), 1.0);
        wm.workspace_auto_back_and_forth = true;
        wm.set_window_assigns(vec![
            crate::command::parse_assign_rule(r#"assign [app_id="^chat$"] → number 3:chat"#)
                .unwrap(),
        ]);

        let (w_main, _) = wm.open_window("editor", "code");
        let ws1 = wm.active_workspace_id().unwrap();
        let (w_chat, _) = wm.open_window("Slack", "chat");

        // Assigned window lands on 3:chat without stealing focus from ws1.
        let chat_ws = wm.window_workspace(w_chat).unwrap();
        assert_eq!(wm.workspaces[&chat_ws].name, "3:chat");
        assert_eq!(wm.active_workspace_id(), Some(ws1));
        assert_eq!(wm.focused_window(), Some(w_main));

        // workspace_auto_back_and_forth: switch to 3:chat, then switching to 3:chat again goes back to 1.
        wm.run_commands("workspace number 3:chat");
        assert_eq!(wm.active_workspace_id(), Some(chat_ws));
        wm.run_commands("workspace number 3:chat");
        assert_eq!(wm.active_workspace_id(), Some(ws1));
        // --no-auto-back-and-forth stays on ws1.
        wm.run_commands("workspace --no-auto-back-and-forth 1");
        assert_eq!(wm.active_workspace_id(), Some(ws1));

        // smart_gaps + smart_borders + default_floating_border.
        wm.inner_gap = 10.0;
        wm.outer_gap = 20.0;
        wm.border_width = 3.0;
        wm.floating_border_width = Some(1.0);
        wm.smart_gaps = SmartGaps::On;
        wm.smart_borders = SmartBorders::On;
        wm.set_gaps(10.0, 20.0);

        let n_main = wm.window_to_node[&w_main];
        // Single tiled window on ws1: smart_gaps omits gaps, smart_borders hides border.
        assert_eq!(wm.effective_workspace_gaps(ws1), (0.0, 0.0));
        assert_eq!(wm.effective_border_width(n_main), 0.0);
        assert_eq!(
            wm.window_rect(w_main).unwrap(),
            Rect::new(0.0, 0.0, 1200.0, 800.0)
        );

        // Second tiled window restores gaps and border.
        let (w_second, _) = wm.open_window("term", "foot");
        assert_eq!(wm.effective_workspace_gaps(ws1), (10.0, 20.0));
        assert_eq!(wm.effective_border_width(n_main), 3.0);

        // Floating window uses floating_border_width.
        wm.apply(WmCommand::FocusWindow(w_second));
        wm.run_commands("floating enable");
        let n_second = wm.window_to_node[&w_second];
        assert_eq!(wm.effective_border_width(n_second), 1.0);
    }

    proptest! {
        #[test]
        fn prop_floating_drag_never_emits_relayout_and_clamps_limits(
            steps in prop::collection::vec((-400.0f32..400.0, -400.0f32..400.0, 0.0f32..1400.0, 0.0f32..1000.0), 1..25)
        ) {
            let mut wm = WmState::new();
            wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
            wm.floating_min_size = (80, 60);
            wm.floating_max_size = (900, 600);
            let (win, _) = wm.open_window("flt", "app");
            wm.run_commands("floating enable");
            prop_assert!(wm.begin_floating_drag(win).is_some());
            let rev_before = wm.layout_rev;

            for (x, y, w, h) in steps {
                let evs = wm.update_floating_drag(win, Rect::new(x, y, w, h));
                let has_layout = evs.iter().any(|e| matches!(e, WmEvent::LayoutChanged { .. }));
                prop_assert!(!has_layout);
                prop_assert_eq!(wm.layout_rev, rev_before);
                let r = wm.window_rect(win).unwrap();
                prop_assert!(r.w >= 79.9 && r.w <= 900.1);
                prop_assert!(r.h >= 59.9 && r.h <= 600.1);
                prop_assert!(wm.check_invariants().is_ok());
            }

            let end = wm.end_floating_drag(win);
            let layout_count = end
                .iter()
                .filter(|e| matches!(e, WmEvent::LayoutChanged { .. }))
                .count();
            prop_assert_eq!(layout_count, 1);
            prop_assert_eq!(wm.layout_rev, rev_before + 1);
            prop_assert!(wm.check_invariants().is_ok());
        }
    }
}
