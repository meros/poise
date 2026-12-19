use std::collections::{BTreeMap, BTreeSet};

use poise_math::{Rect, Size};

use crate::command::{
    CommandError, CursorWarp, Direction, OutputPowerAction, SplitOrientation, WindowCriteria,
    WmCommand, parse_workspace_num,
};
use crate::focus_guard::FocusGuard;
use crate::glass::LayerEffects;
use crate::history::{
    HistoryStepOutcome, LayoutDiff, TransactionOutcome, WmCheckpoint, WmHistory, WmRollbackToken,
    WmSnapshot,
};
use crate::id::{NodeId, OutputId, WindowId, WorkspaceId};
use crate::layout::{
    DEFAULT_TAB_BAR_HEIGHT, LayoutEngineKind, TabBarLayout, TabSlotLayout,
    arrange_workspace_with_tab_bar, tab_bar_metrics,
};
use crate::profile::{DesktopProfile, ProfileError, ProfilePlan, ProfileStore};
use crate::rules::{EvaluatedRuleAction, FocusPolicy, RuleError, SemanticRule, SemanticRuleEngine};
use crate::solver::{SolvedLayout, SolvedNode};
use crate::transaction::ConfigureTracker;
use crate::tree::{
    AgentAnnotation, Container, ContainerKind, LayoutMode, Output, WindowMeta, WindowRule,
    Workspace, WorkspaceKind,
};
use crate::workspace_ops::{BoundWorkspace, OutputNames, WorkspaceAssignment};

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
    pub scratchpad: Vec<NodeId>,

    pub focused_output: Option<OutputId>,
    pub focused_node: Option<NodeId>,
    pub inner_gap: f32,
    pub outer_gap: f32,
    /// Reserved logical height for a single tab/stack title bar row (`0.0` disables tab bars).
    pub tab_bar_height: f32,
    pub default_layout: LayoutMode,
    pub active_binding_mode: String,
    pub configures: ConfigureTracker,
    /// Per-layer-shell-namespace glass & blur material state (swaypplet `layer_effects`).
    pub layer_effects: BTreeMap<String, LayerEffects>,
    /// `for_window [...]` rules applied on window open & metadata updates.
    pub window_rules: Vec<WindowRule>,
    /// `workspace "<name>" output <outputs...>` assignments, in config order.
    pub workspace_outputs: Vec<WorkspaceAssignment>,
    /// Workspaces that key bindings switch to, in config order (names for new outputs).
    pub workspace_bindings: Vec<BoundWorkspace>,
    /// Name of the workspace that was active before this one (`workspace back_and_forth`).
    pub(crate) previous_workspace: Option<String>,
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
    clock_ms: u64,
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
            inner_gap: 0.0,
            outer_gap: 0.0,
            tab_bar_height: DEFAULT_TAB_BAR_HEIGHT,
            default_layout: LayoutMode::SplitH,
            active_binding_mode: "default".to_string(),
            configures: ConfigureTracker::new(150),
            layer_effects: BTreeMap::new(),
            window_rules: Vec::new(),
            workspace_outputs: Vec::new(),
            workspace_bindings: Vec::new(),
            previous_workspace: None,
            history: WmHistory::default(),
            profiles: ProfileStore::with_builtins(),
            semantic_rules: SemanticRuleEngine::new(),
            focus_guard: FocusGuard::default(),
            workspace_home: BTreeMap::new(),
            output_last_active: BTreeMap::new(),
            disabled_outputs: Vec::new(),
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

    fn alloc_node_id(&mut self) -> NodeId {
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
    pub fn output_at(&self, pos: poise_math::Point) -> Option<OutputId> {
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

    fn create_workspace_internal(&mut self, name: String, output: Option<OutputId>) -> WorkspaceId {
        let ws_id = self.alloc_workspace_id();
        let root_id = self.alloc_node_id();
        let num = parse_workspace_num(&name);
        let resolved_output = self.assigned_output(&name).or(output);

        self.containers.insert(
            root_id,
            Container {
                id: root_id,
                parent: None,
                workspace: ws_id,
                kind: ContainerKind::Branch {
                    layout: self.default_layout,
                    children: Vec::new(),
                    active_child: None,
                },
                weight: 1.0,
                rect: Rect::ZERO,
                marks: Vec::new(),
            },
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
                focus_history: Vec::new(),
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
            Container {
                id: root_id,
                parent: None,
                workspace: ws_id,
                kind: ContainerKind::Branch {
                    layout: self.default_layout,
                    children: Vec::new(),
                    active_child: None,
                },
                weight: 1.0,
                rect: Rect::new(0.0, 0.0, clamped_size.w, clamped_size.h),
                marks: Vec::new(),
            },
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
                focus_history: Vec::new(),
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
        let ws = self.workspaces.remove(&ws_id).expect("checked above");

        // Collect all nodes belonging to this workspace.
        let mut leaf_nodes = Vec::new();
        let mut branch_nodes = Vec::new();
        for (&nid, container) in &self.containers {
            if container.workspace == ws_id {
                if container.is_leaf() {
                    leaf_nodes.push(nid);
                } else {
                    branch_nodes.push(nid);
                }
            }
        }

        // Remove all branch containers (including root).
        for bid in branch_nodes {
            if self.focused_node == Some(bid) {
                self.focused_node = None;
            }
            self.containers.remove(&bid);
        }

        // Park any remaining leaf windows in the hidden scratchpad (never stealing user focus).
        let fallback_ws = self
            .active_workspace_id()
            .or_else(|| self.workspaces.keys().next().copied())
            .unwrap_or(ws_id);
        for lid in leaf_nodes {
            if self.focused_node == Some(lid) {
                self.focused_node = None;
            }
            if let Some(node) = self.containers.get_mut(&lid) {
                node.parent = None;
                node.workspace = fallback_ws;
                if let Some(meta) = node.as_leaf_mut() {
                    meta.floating = true;
                }
            }
            if !self.scratchpad.contains(&lid) {
                self.scratchpad.push(lid);
            }
        }

        if self.focused_node.is_none() {
            self.sync_focus_to_active_workspace(&mut events);
        }

        events.push(WmEvent::WorkspaceDestroyed {
            workspace: ws_id,
            name: ws.name,
        });
        Ok(events)
    }

    /// Open a new window directly on a specific workspace (including offscreen Agent Workspaces).
    ///
    /// When `ws_id` is an Agent Workspace, the window is tiled and tracked inside that workspace's
    /// focus history WITHOUT switching the user's active workspace or stealing human focus.
    pub fn open_window_on_workspace(
        &mut self,
        ws_id: WorkspaceId,
        title: impl Into<String>,
        app_id: impl Into<String>,
    ) -> Result<(WindowId, Vec<WmEvent>), String> {
        let Some(is_agent) = self.workspaces.get(&ws_id).map(|w| w.kind.is_agent()) else {
            return Err(format!("workspace {ws_id} not found"));
        };
        let mut events = Vec::new();
        let title = title.into();
        let app_id = app_id.into();
        let window_id = self.alloc_window_id();
        let node_id = self.alloc_node_id();
        let area = self.workspace_area(ws_id);
        let default_float = Rect::new(
            area.x + area.w * 0.15,
            area.y + area.h * 0.15,
            (area.w * 0.7).max(200.0),
            (area.h * 0.7).max(150.0),
        );

        let (parent_id, insert_idx) = if is_agent {
            let root_id = self.workspaces[&ws_id].root;
            let len = self.containers[&root_id].children().len();
            (root_id, len)
        } else {
            self.insertion_target(ws_id)
        };

        self.containers.insert(
            node_id,
            Container {
                id: node_id,
                parent: Some(parent_id),
                workspace: ws_id,
                kind: ContainerKind::Leaf(WindowMeta {
                    window: window_id,
                    title,
                    app_id,
                    pid: None,
                    foreign_toplevel_id: format!("poise-win-{}", window_id.raw()),
                    floating: false,
                    fullscreen: false,
                    sticky: false,
                    border_none: false,
                    title_format: None,
                    floating_rect: default_float,
                    annotation: AgentAnnotation::default(),
                    shell: crate::tree::WindowShell::XdgShell,
                }),
                weight: 1.0,
                rect: Rect::ZERO,
                marks: Vec::new(),
            },
        );
        self.window_to_node.insert(window_id, node_id);

        if let Some(Container {
            kind:
                ContainerKind::Branch {
                    children,
                    active_child,
                    ..
                },
            ..
        }) = self.containers.get_mut(&parent_id)
        {
            let idx = insert_idx.min(children.len());
            children.insert(idx, node_id);
            *active_child = Some(node_id);
        }

        if is_agent {
            if let Some(ws) = self.workspaces.get_mut(&ws_id) {
                ws.focus_history.retain(|&id| id != node_id);
                ws.focus_history.push(node_id);
            }
        } else {
            self.set_focus_node(Some(node_id), &mut events);
        }

        events.push(WmEvent::WindowOpened {
            window: window_id,
            workspace: ws_id,
        });
        self.apply_rules_for_window(window_id, &mut events);
        self.relayout_workspace(ws_id, &mut events);
        Ok((window_id, events))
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
        let Some(&node_id) = self.window_to_node.get(&window) else {
            return events;
        };
        let Some((src_ws, parent_id, is_floating)) = self
            .containers
            .get(&node_id)
            .and_then(|c| c.as_leaf().map(|m| (c.workspace, c.parent, m.floating)))
        else {
            return events;
        };
        let dst_ws = self.find_or_create_workspace(workspace_name, match_by_number);
        let was_scratchpad = self.scratchpad.contains(&node_id);
        if src_ws == dst_ws && !was_scratchpad {
            return events;
        }

        self.scratchpad.retain(|&id| id != node_id);
        if let Some(ws) = self.workspaces.get_mut(&src_ws) {
            ws.floating.retain(|&id| id != node_id);
            ws.focus_history.retain(|&id| id != node_id);
        }
        if let Some(pid) = parent_id {
            self.detach_from_parent(pid, node_id);
            self.collapse_empty_branches(pid);
        }

        let dst_root = self.workspaces[&dst_ws].root;
        if let Some(node) = self.containers.get_mut(&node_id) {
            node.workspace = dst_ws;
            node.parent = if is_floating { None } else { Some(dst_root) };
        }
        if is_floating {
            if let Some(ws) = self.workspaces.get_mut(&dst_ws) {
                ws.floating.push(node_id);
                ws.focus_history.retain(|&id| id != node_id);
                ws.focus_history.push(node_id);
            }
        } else {
            if let Some(Container {
                kind:
                    ContainerKind::Branch {
                        children,
                        active_child,
                        ..
                    },
                ..
            }) = self.containers.get_mut(&dst_root)
            {
                children.push(node_id);
                *active_child = Some(node_id);
            }
            if let Some(ws) = self.workspaces.get_mut(&dst_ws) {
                ws.focus_history.retain(|&id| id != node_id);
                ws.focus_history.push(node_id);
            }
        }

        // Only restore focus on the user's active workspace if the moved window WAS focused.
        if self.focused_node == Some(node_id) {
            self.focused_node = None;
            self.sync_focus_to_active_workspace(&mut events);
        }

        events.push(WmEvent::WindowMoved {
            window,
            from_workspace: src_ws,
            to_workspace: dst_ws,
        });
        if src_ws != dst_ws {
            self.relayout_workspace(src_ws, &mut events);
        }
        self.relayout_workspace(dst_ws, &mut events);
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
    pub fn is_window_visible(&self, window: WindowId) -> bool {
        let Some(&node_id) = self.window_to_node.get(&window) else {
            return false;
        };
        if self.scratchpad.contains(&node_id) {
            return false;
        }
        let Some(node) = self.containers.get(&node_id) else {
            return false;
        };
        let ws_id = node.workspace;
        let Some(ws) = self.workspaces.get(&ws_id) else {
            return false;
        };
        // Sticky floating windows stay visible on their output regardless of active workspace.
        let is_sticky = node.as_leaf().is_some_and(|m| m.sticky && m.floating);
        let on_active_output = ws
            .output
            .and_then(|oid| self.outputs.get(&oid))
            .is_some_and(|o| o.active_workspace == ws_id || is_sticky);
        if !on_active_output {
            return false;
        }
        // If inside a tabbed/stacked ancestor, must be on the active branch path.
        let mut cursor = node_id;
        while let Some(parent_id) = self.containers.get(&cursor).and_then(|c| c.parent) {
            if let Some(Container {
                kind:
                    ContainerKind::Branch {
                        layout,
                        active_child,
                        ..
                    },
                ..
            }) = self.containers.get(&parent_id)
                && matches!(layout, LayoutMode::Tabbed | LayoutMode::Stacked)
                && *active_child != Some(cursor)
            {
                return false;
            }
            cursor = parent_id;
        }
        true
    }

    /// Returns `true` if `descendant` is `ancestor` itself or lies anywhere inside its subtree.
    #[must_use]
    pub fn is_node_ancestor_or_self(&self, ancestor: NodeId, descendant: NodeId) -> bool {
        let mut cursor = Some(descendant);
        while let Some(id) = cursor {
            if id == ancestor {
                return true;
            }
            cursor = self.containers.get(&id).and_then(|c| c.parent);
        }
        false
    }

    /// Human-readable `(title, app_id)` label for a container shown in a tab or stacked header.
    #[must_use]
    pub fn container_tab_label(&self, node_id: NodeId) -> (String, String) {
        let Some(node) = self.containers.get(&node_id) else {
            return ("window".to_string(), String::new());
        };
        match &node.kind {
            ContainerKind::Leaf(meta) => {
                let raw = meta
                    .title_format
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| (!meta.title.trim().is_empty()).then_some(meta.title.as_str()))
                    .or_else(|| (!meta.app_id.trim().is_empty()).then_some(meta.app_id.as_str()))
                    .unwrap_or("window");
                (raw.to_string(), meta.app_id.clone())
            }
            ContainerKind::Branch {
                layout, children, ..
            } => {
                let prefix = match layout {
                    LayoutMode::SplitH => "H",
                    LayoutMode::SplitV => "V",
                    LayoutMode::Tabbed => "T",
                    LayoutMode::Stacked => "S",
                };
                let parts: Vec<String> = children
                    .iter()
                    .take(4)
                    .map(|&cid| self.container_tab_label(cid).0)
                    .collect();
                let suffix = if children.len() > 4 { ", ..." } else { "" };
                (
                    format!("{prefix}[{}{suffix}]", parts.join(", ")),
                    String::new(),
                )
            }
        }
    }

    /// Compute the tab/stack header `deco_rect` (relative to parent) for `node_id` if its
    /// immediate parent is a `Tabbed` or `Stacked` container.
    #[must_use]
    pub fn deco_rect_for_node(&self, node_id: NodeId) -> Option<Rect> {
        let parent_id = self.containers.get(&node_id)?.parent?;
        let parent = self.containers.get(&parent_id)?;
        let ContainerKind::Branch {
            layout, children, ..
        } = &parent.kind
        else {
            return None;
        };
        if !matches!(layout, LayoutMode::Tabbed | LayoutMode::Stacked) || children.is_empty() {
            return None;
        }
        let idx = children.iter().position(|&id| id == node_id)?;
        let (total_bar_h, row_h) =
            tab_bar_metrics(*layout, children.len(), parent.rect, self.tab_bar_height);
        if total_bar_h <= 0.5 {
            return None;
        }
        match layout {
            LayoutMode::Tabbed => {
                let count = children.len();
                let slot_w = parent.rect.w / (count as f32);
                let x = (idx as f32) * slot_w;
                let w = if idx + 1 == count {
                    (parent.rect.w - x).max(0.0)
                } else {
                    slot_w
                };
                Some(Rect::new(x, 0.0, w, total_bar_h))
            }
            LayoutMode::Stacked => Some(Rect::new(0.0, (idx as f32) * row_h, parent.rect.w, row_h)),
            LayoutMode::SplitH | LayoutMode::SplitV => None,
        }
    }

    /// Project all visible `Tabbed` and `Stacked` container header bars on active user outputs.
    #[must_use]
    pub fn visible_tab_bars(&self) -> Vec<TabBarLayout> {
        if self.tab_bar_height <= 0.0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        for output in self.outputs.values() {
            let ws_id = output.active_workspace;
            let Some(ws) = self.workspaces.get(&ws_id) else {
                continue;
            };
            if ws.kind.is_agent() || ws.layout_engine != LayoutEngineKind::ManualTree {
                continue;
            }
            // Fullscreen window covers the entire output, hiding all tab bars on this workspace.
            let has_fullscreen = self.containers.values().any(|c| {
                c.workspace == ws_id
                    && c.as_leaf().is_some_and(|m| m.fullscreen)
                    && self.is_window_visible(c.as_leaf().expect("leaf").window)
            });
            if has_fullscreen {
                continue;
            }
            self.collect_tab_bars_in_subtree(ws_id, ws.root, &mut out);
        }
        out
    }

    fn collect_tab_bars_in_subtree(
        &self,
        ws_id: WorkspaceId,
        node_id: NodeId,
        out: &mut Vec<TabBarLayout>,
    ) {
        let Some(node) = self.containers.get(&node_id) else {
            return;
        };
        let ContainerKind::Branch {
            layout,
            children,
            active_child,
        } = &node.kind
        else {
            return;
        };
        if children.is_empty() {
            return;
        }

        if matches!(layout, LayoutMode::Tabbed | LayoutMode::Stacked) {
            let (total_bar_h, row_h) =
                tab_bar_metrics(*layout, children.len(), node.rect, self.tab_bar_height);
            let effective_active = active_child.or_else(|| children.first().copied());
            if total_bar_h > 0.5 && !node.rect.is_empty() {
                let bar_rect = Rect::new(node.rect.x, node.rect.y, node.rect.w, total_bar_h);
                let is_focused_container = self
                    .focused_node
                    .is_some_and(|f| self.is_node_ancestor_or_self(node_id, f));
                let count = children.len();
                let mut tabs = Vec::with_capacity(count);
                for (idx, &child_id) in children.iter().enumerate() {
                    let rect = match layout {
                        LayoutMode::Tabbed => {
                            let slot_w = node.rect.w / (count as f32);
                            let x = node.rect.x + (idx as f32) * slot_w;
                            let w = if idx + 1 == count {
                                (node.rect.right() - x).max(0.0)
                            } else {
                                slot_w
                            };
                            Rect::new(x, node.rect.y, w, total_bar_h)
                        }
                        LayoutMode::Stacked => Rect::new(
                            node.rect.x,
                            node.rect.y + (idx as f32) * row_h,
                            node.rect.w,
                            row_h,
                        ),
                        LayoutMode::SplitH | LayoutMode::SplitV => Rect::ZERO,
                    };
                    let target_window = self
                        .first_leaf_in_subtree(child_id)
                        .and_then(|nid| self.containers.get(&nid))
                        .and_then(Container::as_leaf)
                        .map(|m| m.window);
                    let is_leaf = self
                        .containers
                        .get(&child_id)
                        .is_some_and(Container::is_leaf);
                    let (title, app_id) = self.container_tab_label(child_id);
                    let is_active = effective_active == Some(child_id);
                    let is_focused = self
                        .focused_node
                        .is_some_and(|f| self.is_node_ancestor_or_self(child_id, f));
                    tabs.push(TabSlotLayout {
                        container_id: node_id,
                        child_id,
                        target_window,
                        is_leaf,
                        rect,
                        title,
                        app_id,
                        index: idx,
                        is_active,
                        is_focused,
                    });
                }
                out.push(TabBarLayout {
                    container_id: node_id,
                    workspace_id: ws_id,
                    layout: *layout,
                    bar_rect,
                    tabs,
                    is_focused_container,
                });
            }
            if let Some(active) = effective_active {
                self.collect_tab_bars_in_subtree(ws_id, active, out);
            }
        } else {
            for &child_id in children {
                self.collect_tab_bars_in_subtree(ws_id, child_id, out);
            }
        }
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

        let ws_id = if let Some(target_ws_name) = semantic_eval.assign_workspace.as_deref() {
            self.resolve_rule_target_workspace(target_ws_name, &semantic_eval, &mut events)
        } else {
            active_ws_id
        };
        let is_agent = self
            .workspaces
            .get(&ws_id)
            .is_some_and(|w| w.kind.is_agent());

        let window_id = self.alloc_window_id();
        let node_id = self.alloc_node_id();
        let area = self.workspace_area(ws_id);
        let default_float = Rect::new(
            area.x + area.w * 0.15,
            area.y + area.h * 0.15,
            (area.w * 0.7).max(200.0),
            (area.h * 0.7).max(150.0),
        );

        let (parent_id, insert_idx) = if is_agent || ws_id != active_ws_id {
            let root_id = self.workspaces[&ws_id].root;
            let len = self.containers[&root_id].children().len();
            (root_id, len)
        } else {
            self.insertion_target(ws_id)
        };

        let initial_annotation = semantic_eval.annotation.clone().unwrap_or_default();
        let has_initial_annotation = !initial_annotation.is_empty();
        let initial_marks = semantic_eval.marks.clone();

        self.containers.insert(
            node_id,
            Container {
                id: node_id,
                parent: Some(parent_id),
                workspace: ws_id,
                kind: ContainerKind::Leaf(WindowMeta {
                    window: window_id,
                    title: title.clone(),
                    app_id: app_id.clone(),
                    pid: None,
                    foreign_toplevel_id: format!("poise-win-{}", window_id.raw()),
                    floating: false,
                    fullscreen: false,
                    sticky: false,
                    border_none: false,
                    title_format: None,
                    floating_rect: default_float,
                    annotation: initial_annotation,
                    shell: crate::tree::WindowShell::XdgShell,
                }),
                weight: 1.0,
                rect: Rect::ZERO,
                marks: initial_marks,
            },
        );
        self.window_to_node.insert(window_id, node_id);

        if let Some(Container {
            kind:
                ContainerKind::Branch {
                    children,
                    active_child,
                    ..
                },
            ..
        }) = self.containers.get_mut(&parent_id)
        {
            let idx = insert_idx.min(children.len());
            children.insert(idx, node_id);
            *active_child = Some(node_id);
        }

        let should_focus =
            !is_agent && ws_id == active_ws_id && semantic_eval.focus_policy == FocusPolicy::Focus;
        if should_focus {
            self.set_focus_node(Some(node_id), &mut events);
        } else if let Some(ws) = self.workspaces.get_mut(&ws_id) {
            ws.focus_history.retain(|&id| id != node_id);
            ws.focus_history.push(node_id);
        }

        events.push(WmEvent::WindowOpened {
            window: window_id,
            workspace: ws_id,
        });
        if has_initial_annotation {
            events.push(WmEvent::WindowAnnotated { window: window_id });
        }
        if let Some(want_float) = semantic_eval.floating {
            self.set_node_floating(node_id, want_float, &mut events);
        }
        if semantic_eval.focus_policy == FocusPolicy::Peek
            && let Some(ws_name) = self.workspaces.get(&ws_id).map(|w| w.name.clone())
        {
            events.push(WmEvent::AgentPeekRequested { workspace: ws_name });
        }
        self.apply_rules_for_window(window_id, &mut events);
        self.relayout_workspace(ws_id, &mut events);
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

    fn insertion_target(&self, ws_id: WorkspaceId) -> (NodeId, usize) {
        let root_id = self.workspaces[&ws_id].root;
        let Some(focused) = self.focused_node else {
            let len = self.containers[&root_id].children().len();
            return (root_id, len);
        };
        let Some(focused_container) = self.containers.get(&focused) else {
            let len = self.containers[&root_id].children().len();
            return (root_id, len);
        };
        if focused_container.workspace != ws_id {
            let len = self.containers[&root_id].children().len();
            return (root_id, len);
        }
        if !focused_container.is_leaf() {
            return (focused, focused_container.children().len());
        }
        if let Some(parent_id) = focused_container.parent {
            let siblings = self.containers[&parent_id].children();
            let pos = siblings
                .iter()
                .position(|&id| id == focused)
                .map_or(siblings.len(), |i| i + 1);
            (parent_id, pos)
        } else {
            let len = self.containers[&root_id].children().len();
            (root_id, len)
        }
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
        let before = WmSnapshot::capture(self);
        let mut preview = self.clone_without_history();
        let mut events = Vec::new();
        for cmd in commands {
            events.extend(preview.apply(cmd.clone()));
        }
        let after = WmSnapshot::capture(&preview);
        before.diff_against(&after, &events)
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
        let applied_commands = commands.len();
        let before = WmSnapshot::capture(self);
        let mut events = Vec::new();
        for cmd in commands {
            events.extend(self.apply(cmd));
        }
        let after = WmSnapshot::capture(self);
        let diff = before.diff_against(&after, &events);

        let checkpoint_id = if !before.structural_eq(&after) {
            Some(
                self.history
                    .push_undo(label.clone(), applied_commands, self.clock_ms, before),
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
            applied_commands,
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
        let mut cloned = self.clone();
        cloned.history = WmHistory::new(self.history.capacity());
        cloned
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
        let added_since: Vec<(WindowId, WindowMeta, Vec<String>, WorkspaceId)> = self
            .window_to_node
            .iter()
            .filter(|(w, _)| !snapshot.window_to_node.contains_key(w))
            .filter_map(|(&w, &nid)| {
                let c = self.containers.get(&nid)?;
                let meta = c.as_leaf()?.clone();
                Some((w, meta, c.marks.clone(), c.workspace))
            })
            .collect();

        // Preserve monotonic ID allocators so future nodes/workspaces never collide.
        self.next_output_id = self.next_output_id.max(snapshot.next_output_id);
        self.next_workspace_id = self.next_workspace_id.max(snapshot.next_workspace_id);
        self.next_node_id = self.next_node_id.max(snapshot.next_node_id);
        self.next_window_id = self.next_window_id.max(snapshot.next_window_id);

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
        for (win_id, meta, marks, preferred_ws) in added_since {
            let target_ws = if self.workspaces.contains_key(&preferred_ws) {
                preferred_ws
            } else if let Some(active) = self.active_workspace_id() {
                active
            } else if let Some(&first_ws) = self.workspaces.keys().next() {
                first_ws
            } else {
                continue;
            };
            let root_id = self.workspaces[&target_ws].root;
            let node_id = self.alloc_node_id();
            let is_floating = meta.floating;
            let rect = meta.floating_rect;
            self.containers.insert(
                node_id,
                Container {
                    id: node_id,
                    parent: if is_floating { None } else { Some(root_id) },
                    workspace: target_ws,
                    kind: ContainerKind::Leaf(meta),
                    weight: 1.0,
                    rect,
                    marks,
                },
            );
            self.window_to_node.insert(win_id, node_id);
            if is_floating {
                if let Some(ws) = self.workspaces.get_mut(&target_ws) {
                    ws.floating.push(node_id);
                }
            } else if let Some(Container {
                kind:
                    ContainerKind::Branch {
                        children,
                        active_child,
                        ..
                    },
                ..
            }) = self.containers.get_mut(&root_id)
            {
                children.push(node_id);
                *active_child = Some(node_id);
            }
            let mut relayout_ev = Vec::new();
            self.relayout_workspace(target_ws, &mut relayout_ev);
        }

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
            self.apply_rules_for_window(window, &mut events);
        }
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
        self.set_node_floating(node_id, true, &mut events);
        if let Some((w, h)) = size.filter(|(w, h)| *w > 0.0 && *h > 0.0) {
            let area = self.workspace_area(ws_id);
            let (w, h) = (w.min(area.w), h.min(area.h));
            let rect = Rect::new(
                area.x + (area.w - w) * 0.5,
                area.y + (area.h - h) * 0.5,
                w,
                h,
            );
            events.extend(self.set_floating_rect(window, rect));
        }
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
            self.apply_rules_for_window(window, &mut events);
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
            self.set_node_floating(node_id, want_float, events);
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

    fn apply_rules_for_window(&mut self, window: WindowId, events: &mut Vec<WmEvent>) {
        let Some(&node_id) = self.window_to_node.get(&window) else {
            return;
        };
        let Some(meta) = self.containers.get(&node_id).and_then(Container::as_leaf) else {
            return;
        };
        let matching: Vec<WindowRule> = self
            .window_rules
            .iter()
            .filter(|r| r.matches(meta))
            .cloned()
            .collect();
        for rule in matching {
            if let Some(want_float) = rule.floating {
                self.set_node_floating(node_id, want_float, events);
            }
            if let Some(meta) = self
                .containers
                .get_mut(&node_id)
                .and_then(Container::as_leaf_mut)
            {
                if let Some(sticky) = rule.sticky {
                    meta.sticky = sticky;
                }
                if let Some(border_none) = rule.border_none {
                    meta.border_none = border_none;
                }
                if let Some(fmt) = rule.title_format {
                    meta.title_format = Some(fmt);
                }
            }
        }
    }

    /// Move or resize a floating window directly (e.g. `Mod4`+drag).
    pub fn set_floating_rect(&mut self, window: WindowId, rect: Rect) -> Vec<WmEvent> {
        let mut events = Vec::new();
        let Some(&node_id) = self.window_to_node.get(&window) else {
            return events;
        };
        let ws_id = if let Some(node) = self.containers.get_mut(&node_id)
            && let Some(meta) = node.as_leaf_mut()
            && meta.floating
        {
            meta.floating_rect = rect;
            node.rect = rect;
            Some(node.workspace)
        } else {
            None
        };
        if let Some(ws) = ws_id {
            self.relayout_workspace(ws, &mut events);
        }
        events
    }

    /// Close and remove a window from the container tree, collapsing empty splits and restoring focus.
    pub fn close_window(&mut self, window: WindowId) -> Vec<WmEvent> {
        let mut events = Vec::new();
        let Some(node_id) = self.window_to_node.remove(&window) else {
            return events;
        };
        self.configures.remove(window);

        let Some(node) = self.containers.remove(&node_id) else {
            return events;
        };
        let ws_id = node.workspace;

        self.scratchpad.retain(|&id| id != node_id);
        if let Some(ws) = self.workspaces.get_mut(&ws_id) {
            ws.floating.retain(|&id| id != node_id);
            ws.focus_history.retain(|&id| id != node_id);
        }

        if let Some(parent_id) = node.parent {
            self.detach_from_parent(parent_id, node_id);
            self.collapse_empty_branches(parent_id);
        }

        if self.focused_node == Some(node_id) {
            self.focused_node = None;
            self.sync_focus_to_active_workspace(&mut events);
        }

        events.push(WmEvent::WindowClosed { window });
        self.relayout_workspace(ws_id, &mut events);
        self.reap_empty_workspaces(&mut events);
        events
    }

    fn detach_from_parent(&mut self, parent_id: NodeId, child_id: NodeId) {
        if let Some(Container {
            kind:
                ContainerKind::Branch {
                    children,
                    active_child,
                    ..
                },
            ..
        }) = self.containers.get_mut(&parent_id)
        {
            if let Some(pos) = children.iter().position(|&id| id == child_id) {
                children.remove(pos);
                if *active_child == Some(child_id) {
                    *active_child = children
                        .get(pos.saturating_sub(1))
                        .or_else(|| children.first())
                        .copied();
                }
            }
        }
    }

    fn collapse_empty_branches(&mut self, mut branch_id: NodeId) {
        while let Some(branch) = self.containers.get(&branch_id) {
            let Some(parent_id) = branch.parent else {
                break;
            };
            if !branch.children().is_empty() {
                break;
            }
            self.containers.remove(&branch_id);
            self.detach_from_parent(parent_id, branch_id);
            branch_id = parent_id;
        }
    }

    /// Execute a `WmCommand` atomically.
    pub fn apply(&mut self, cmd: WmCommand) -> Vec<WmEvent> {
        self.try_apply(cmd).0
    }

    /// Like [`Self::apply`], and says why a command could not be carried out. The events are
    /// valid in both cases: a command can fail after it changed something.
    pub fn try_apply(&mut self, cmd: WmCommand) -> (Vec<WmEvent>, Result<(), CommandError>) {
        let mut events = Vec::new();
        let result = self.run_command(cmd, &mut events);
        self.reap_empty_workspaces(&mut events);
        (events, result)
    }

    fn run_command(
        &mut self,
        cmd: WmCommand,
        events: &mut Vec<WmEvent>,
    ) -> Result<(), CommandError> {
        match cmd {
            WmCommand::Nop(payload) => {
                if let Some(p) = payload {
                    events.push(WmEvent::NopTriggered { payload: p });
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
            WmCommand::WithCriteria { criteria, inner } => {
                if let Some(target_node) = self.match_criteria(&criteria) {
                    let prev_focus = self.focused_node;
                    let is_focus_only = matches!(inner.as_ref(), WmCommand::Nop(None));
                    if let Some(ws_id) = self.containers.get(&target_node).map(|c| c.workspace) {
                        let is_agent = self
                            .workspaces
                            .get(&ws_id)
                            .is_some_and(|w| w.kind.is_agent());
                        if is_focus_only {
                            if is_agent {
                                self.focus_node_in_agent_workspace(ws_id, target_node, events);
                            } else {
                                self.activate_workspace_by_id(ws_id, events);
                                self.set_focus_node(Some(target_node), events);
                            }
                        } else {
                            self.focused_node = Some(target_node);
                            let result = self.run_command(*inner, events);
                            if is_agent
                                && prev_focus.is_some_and(|p| self.containers.contains_key(&p))
                            {
                                self.focused_node = prev_focus;
                            }
                            result?;
                        }
                    }
                }
            }
            WmCommand::FocusWindow(win) => {
                if let Some(&node_id) = self.window_to_node.get(&win)
                    && !self.scratchpad.contains(&node_id)
                    && let Some(ws_id) = self.containers.get(&node_id).map(|c| c.workspace)
                {
                    if self
                        .workspaces
                        .get(&ws_id)
                        .is_some_and(|w| w.kind.is_agent())
                    {
                        self.focus_node_in_agent_workspace(ws_id, node_id, events);
                    } else {
                        self.activate_workspace_by_id(ws_id, events);
                        self.set_focus_node(Some(node_id), events);
                    }
                }
            }
            WmCommand::FocusDirection(dir) => self.focus_direction(dir, events),
            WmCommand::FocusParent => {
                if let Some(cur) = self.focused_node
                    && let Some(parent_id) = self.containers.get(&cur).and_then(|c| c.parent)
                {
                    self.set_focus_node(Some(parent_id), events);
                }
            }
            WmCommand::FocusChild => {
                if let Some(cur) = self.focused_node
                    && let Some(child) = self.containers.get(&cur).and_then(|c| match &c.kind {
                        ContainerKind::Branch {
                            active_child,
                            children,
                            ..
                        } => active_child.or_else(|| children.first().copied()),
                        ContainerKind::Leaf(_) => None,
                    })
                {
                    self.set_focus_node(Some(child), events);
                }
            }
            WmCommand::ActivateTab { container, child } => {
                self.activate_tab(container, child, events);
            }
            WmCommand::CycleTab { container, delta } => {
                self.cycle_tab(container, delta, events);
            }
            WmCommand::FocusSibling { delta } => {
                self.focus_sibling(delta, events);
            }
            WmCommand::CloseWindow(window) => {
                if self.window_to_node.contains_key(&window) {
                    events.push(WmEvent::WindowCloseRequested { window });
                }
            }
            WmCommand::Split(orient) => self.split_focused(orient, events),
            WmCommand::SetLayout(mode) => self.set_focused_layout(mode, events),
            WmCommand::ToggleSplitLayout => self.toggle_split_layout(events),
            WmCommand::SetWorkspaceEngine(engine) => {
                if let Some(ws_id) = self.active_workspace_id() {
                    if let Some(ws) = self.workspaces.get_mut(&ws_id) {
                        ws.layout_engine = engine;
                    }
                    self.relayout_workspace(ws_id, events);
                }
            }
            WmCommand::MoveDirection(dir) => self.move_focused_direction(dir, events),
            WmCommand::ToggleFloating => self.toggle_floating(events),
            WmCommand::SetFloating(want) => {
                if let Some(node_id) = self.focused_node {
                    self.set_node_floating(node_id, want, events);
                }
            }
            WmCommand::ToggleFullscreen => self.toggle_fullscreen(events),
            WmCommand::ToggleSticky => {
                if let Some(node_id) = self.focused_node
                    && let Some(meta) = self
                        .containers
                        .get_mut(&node_id)
                        .and_then(Container::as_leaf_mut)
                {
                    meta.sticky = !meta.sticky;
                }
            }
            WmCommand::SetSticky(sticky) => {
                if let Some(node_id) = self.focused_node
                    && let Some(meta) = self
                        .containers
                        .get_mut(&node_id)
                        .and_then(Container::as_leaf_mut)
                {
                    meta.sticky = sticky;
                }
            }
            WmCommand::SetBorderNone(none) => {
                if let Some(node_id) = self.focused_node
                    && let Some(meta) = self
                        .containers
                        .get_mut(&node_id)
                        .and_then(Container::as_leaf_mut)
                {
                    meta.border_none = none;
                }
            }
            WmCommand::SetTitleFormat(fmt) => {
                if let Some(node_id) = self.focused_node
                    && let Some(meta) = self
                        .containers
                        .get_mut(&node_id)
                        .and_then(Container::as_leaf_mut)
                {
                    meta.title_format = Some(fmt);
                }
            }
            WmCommand::FocusWorkspace(name) => {
                self.focus_workspace(&name, false, events)?;
            }
            WmCommand::FocusWorkspaceNumber(name) => {
                self.focus_workspace(&name, true, events)?;
            }
            WmCommand::MoveToWorkspace(name) => {
                self.move_focused_to_workspace(&name, false, events);
            }
            WmCommand::MoveToWorkspaceNumber(name) => {
                self.move_focused_to_workspace(&name, true, events);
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
            WmCommand::MoveToScratchpad => self.move_focused_to_scratchpad(events),
            WmCommand::ToggleScratchpad => self.toggle_scratchpad(events),
            WmCommand::KillFocused => {
                if let Some(win) = self.focused_window() {
                    events.push(WmEvent::WindowCloseRequested { window: win });
                }
            }
            WmCommand::MarkFocused(mark) => {
                if let Some(node_id) = self.focused_node {
                    for c in self.containers.values_mut() {
                        c.marks.retain(|m| m != &mark);
                    }
                    if let Some(c) = self.containers.get_mut(&node_id) {
                        c.marks.push(mark);
                    }
                }
            }
            WmCommand::FocusMark(mark) => {
                if let Some(target) = self
                    .containers
                    .values()
                    .find(|c| c.marks.iter().any(|m| m == &mark))
                    .map(|c| (c.id, c.workspace))
                {
                    self.activate_workspace_by_id(target.1, events);
                    self.set_focus_node(Some(target.0), events);
                }
            }
            WmCommand::ResizeFocused { dw, dh } => self.resize_focused(dw, dh, events),
            WmCommand::SetGaps { inner, outer } => {
                let next_inner = inner.unwrap_or(self.inner_gap);
                let next_outer = outer.unwrap_or(self.outer_gap);
                events.extend(self.set_gaps(next_inner, next_outer));
            }
            WmCommand::FocusOutput(out_id) => {
                if self.outputs.contains_key(&out_id) {
                    self.focused_output = Some(out_id);
                    self.sync_focus_to_active_workspace(events);
                }
            }
            WmCommand::FocusOutputName(name) => {
                let out_id = self
                    .resolve_output_target(&name)
                    .ok_or_else(|| CommandError::invalid("There is no output with that name."))?;
                self.focused_output = Some(out_id);
                self.sync_focus_to_active_workspace(events);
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
        }
        Ok(())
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

        // 1. Ensure every existing window referenced by `solved` lives on `ws_id` as a tiled leaf.
        let mut solved_windows: Vec<WindowId> = Vec::with_capacity(solved.placements.len());
        for pane in &solved.placements {
            let win = pane.window_id;
            let Some(&node_id) = self.window_to_node.get(&win) else {
                continue;
            };
            solved_windows.push(win);

            // Pull out of scratchpad if needed.
            if let Some(pos) = self.scratchpad.iter().position(|&id| id == node_id) {
                self.scratchpad.remove(pos);
                if let Some(c) = self.containers.get_mut(&node_id) {
                    c.workspace = ws_id;
                    c.parent = None;
                    if let Some(meta) = c.as_leaf_mut() {
                        meta.floating = false;
                        meta.fullscreen = false;
                    }
                }
            } else if self.window_workspace(win) != Some(ws_id) {
                events.extend(self.assign_window_to_workspace(win, workspace_name, false));
            }

            // Ensure tiled (not floating / not fullscreen).
            if let Some(ws) = self.workspaces.get_mut(&ws_id) {
                ws.floating.retain(|&id| id != node_id);
            }
            if let Some(c) = self.containers.get_mut(&node_id)
                && let Some(meta) = c.as_leaf_mut()
            {
                meta.floating = false;
                meta.fullscreen = false;
            }
        }

        if solved_windows.is_empty() {
            return events;
        }

        let root_id = self.workspaces[&ws_id].root;

        // 2. Collect existing tiled leaves and non-root branches under `root_id`.
        let mut existing_leaves = Vec::new();
        let mut old_branches = Vec::new();
        self.collect_subtree_nodes(root_id, true, &mut existing_leaves, &mut old_branches);

        let solved_node_set: BTreeSet<NodeId> = solved_windows
            .iter()
            .filter_map(|w| self.window_to_node.get(w).copied())
            .collect();
        let leftover_leaves: Vec<NodeId> = existing_leaves
            .into_iter()
            .filter(|nid| !solved_node_set.contains(nid))
            .collect();

        // 3. Remove old intermediate branch containers belonging to `ws_id`.
        let old_branch_set: BTreeSet<NodeId> = old_branches.iter().copied().collect();
        for branch_id in old_branches {
            self.containers.remove(&branch_id);
        }
        if let Some(ws) = self.workspaces.get_mut(&ws_id) {
            ws.focus_history.retain(|id| !old_branch_set.contains(id));
            ws.layout_engine = LayoutEngineKind::ManualTree;
        }
        if let Some(focused) = self.focused_node
            && old_branch_set.contains(&focused)
        {
            self.focused_node = solved_windows
                .first()
                .and_then(|w| self.window_to_node.get(w).copied());
        }

        // 4. Materialize `root_solved` directly under `root_id`.
        match root_solved {
            SolvedNode::Leaf {
                window_id, weight, ..
            } => {
                let mut children = Vec::new();
                if let Some(&leaf_id) = self.window_to_node.get(window_id) {
                    if let Some(c) = self.containers.get_mut(&leaf_id) {
                        c.parent = Some(root_id);
                        c.workspace = ws_id;
                        c.weight = weight.max(0.01);
                    }
                    children.push(leaf_id);
                }
                for leaf_id in leftover_leaves {
                    if let Some(c) = self.containers.get_mut(&leaf_id) {
                        c.parent = Some(root_id);
                        c.workspace = ws_id;
                        c.weight = 1.0;
                    }
                    children.push(leaf_id);
                }
                let active_child = children.first().copied();
                if let Some(root) = self.containers.get_mut(&root_id) {
                    root.kind = ContainerKind::Branch {
                        layout: LayoutMode::SplitH,
                        children,
                        active_child,
                    };
                }
            }
            SolvedNode::Branch {
                layout, children, ..
            } => {
                let mut root_children = Vec::with_capacity(children.len() + leftover_leaves.len());
                for child in children {
                    if let Some(child_id) = self.materialize_solved_node(ws_id, root_id, child) {
                        root_children.push(child_id);
                    }
                }
                for leaf_id in leftover_leaves {
                    if let Some(c) = self.containers.get_mut(&leaf_id) {
                        c.parent = Some(root_id);
                        c.workspace = ws_id;
                        c.weight = 1.0;
                    }
                    root_children.push(leaf_id);
                }
                let active_child = root_children.first().copied();
                if let Some(root) = self.containers.get_mut(&root_id) {
                    root.kind = ContainerKind::Branch {
                        layout: *layout,
                        children: root_children,
                        active_child,
                    };
                }
            }
        }

        // 5. Recompute workspace geometry, emit Wayland configures, and keep active focus valid.
        self.relayout_workspace(ws_id, &mut events);
        if self.active_workspace_id() == Some(ws_id) && self.focused_node.is_none() {
            self.focused_node = self.first_leaf_in_workspace(ws_id);
        }
        events
    }

    fn collect_subtree_nodes(
        &self,
        node_id: NodeId,
        is_root: bool,
        leaves: &mut Vec<NodeId>,
        branches: &mut Vec<NodeId>,
    ) {
        let Some(node) = self.containers.get(&node_id) else {
            return;
        };
        match &node.kind {
            ContainerKind::Leaf(_) => leaves.push(node_id),
            ContainerKind::Branch { children, .. } => {
                if !is_root {
                    branches.push(node_id);
                }
                for &child in children {
                    self.collect_subtree_nodes(child, false, leaves, branches);
                }
            }
        }
    }

    fn materialize_solved_node(
        &mut self,
        ws_id: WorkspaceId,
        parent_id: NodeId,
        node: &SolvedNode,
    ) -> Option<NodeId> {
        match node {
            SolvedNode::Leaf {
                window_id, weight, ..
            } => {
                let leaf_id = *self.window_to_node.get(window_id)?;
                if let Some(c) = self.containers.get_mut(&leaf_id) {
                    c.parent = Some(parent_id);
                    c.workspace = ws_id;
                    c.weight = weight.max(0.01);
                }
                Some(leaf_id)
            }
            SolvedNode::Branch {
                layout,
                weight,
                children,
                ..
            } => {
                let branch_id = self.alloc_node_id();
                self.containers.insert(
                    branch_id,
                    Container {
                        id: branch_id,
                        parent: Some(parent_id),
                        workspace: ws_id,
                        kind: ContainerKind::Branch {
                            layout: *layout,
                            children: Vec::new(),
                            active_child: None,
                        },
                        weight: weight.max(0.01),
                        rect: Rect::ZERO,
                        marks: Vec::new(),
                    },
                );
                let mut child_ids = Vec::with_capacity(children.len());
                for child in children {
                    if let Some(cid) = self.materialize_solved_node(ws_id, branch_id, child) {
                        child_ids.push(cid);
                    }
                }
                if child_ids.is_empty() {
                    self.containers.remove(&branch_id);
                    return None;
                }
                if child_ids.len() == 1 {
                    let only = child_ids[0];
                    self.containers.remove(&branch_id);
                    if let Some(c) = self.containers.get_mut(&only) {
                        c.parent = Some(parent_id);
                        c.weight = weight.max(0.01);
                    }
                    return Some(only);
                }
                let active_child = child_ids.first().copied();
                if let Some(b) = self.containers.get_mut(&branch_id) {
                    b.kind = ContainerKind::Branch {
                        layout: *layout,
                        children: child_ids,
                        active_child,
                    };
                }
                Some(branch_id)
            }
        }
    }

    fn match_criteria(&self, c: &WindowCriteria) -> Option<NodeId> {
        if let Some(con_id) = c.con_id {
            // Match either raw NodeId or IPC-serialized node id (raw + 100_000).
            if self.containers.contains_key(&NodeId(con_id)) {
                return Some(NodeId(con_id));
            }
            if con_id >= 100_000 && self.containers.contains_key(&NodeId(con_id - 100_000)) {
                return Some(NodeId(con_id - 100_000));
            }
        }
        for container in self.containers.values() {
            if let Some(meta) = container.as_leaf()
                && crate::tree::criteria_match(
                    meta,
                    c.app_id.as_deref(),
                    c.class.as_deref(),
                    c.title.as_deref(),
                    c.shell,
                )
            {
                return Some(container.id);
            }
        }
        None
    }

    fn set_focus_node(&mut self, target: Option<NodeId>, events: &mut Vec<WmEvent>) {
        if self.focused_node == target {
            return;
        }
        self.focused_node = target;
        if let Some(node_id) = target {
            let mut child = node_id;
            while let Some(parent_id) = self.containers.get(&child).and_then(|c| c.parent) {
                if let Some(Container {
                    kind: ContainerKind::Branch { active_child, .. },
                    ..
                }) = self.containers.get_mut(&parent_id)
                {
                    *active_child = Some(child);
                }
                child = parent_id;
            }
            if let Some(ws_id) = self.containers.get(&node_id).map(|c| c.workspace)
                && let Some(ws) = self.workspaces.get_mut(&ws_id)
            {
                ws.focus_history.retain(|&id| id != node_id);
                ws.focus_history.push(node_id);
            }
        }
        events.push(WmEvent::FocusChanged {
            window: self.focused_window(),
        });
    }

    fn sync_focus_to_active_workspace(&mut self, events: &mut Vec<WmEvent>) {
        let Some(ws_id) = self.active_workspace_id() else {
            self.set_focus_node(None, events);
            return;
        };
        let candidate =
            self.workspaces
                .get(&ws_id)
                .and_then(|ws| {
                    ws.focus_history.iter().rev().copied().find(|id| {
                        self.containers.contains_key(id) && !self.scratchpad.contains(id)
                    })
                })
                .or_else(|| self.first_leaf_in_workspace(ws_id));
        self.set_focus_node(candidate, events);
    }

    fn first_leaf_in_workspace(&self, ws_id: WorkspaceId) -> Option<NodeId> {
        let ws = self.workspaces.get(&ws_id)?;
        if let Some(leaf) = self.first_leaf_in_subtree(ws.root) {
            return Some(leaf);
        }
        ws.floating.first().copied()
    }

    fn first_leaf_in_subtree(&self, node_id: NodeId) -> Option<NodeId> {
        let node = self.containers.get(&node_id)?;
        match &node.kind {
            ContainerKind::Leaf(_) => Some(node_id),
            ContainerKind::Branch {
                children,
                active_child,
                ..
            } => {
                if let Some(active) = active_child
                    && let Some(leaf) = self.first_leaf_in_subtree(*active)
                {
                    return Some(leaf);
                }
                for &child in children {
                    if let Some(leaf) = self.first_leaf_in_subtree(child) {
                        return Some(leaf);
                    }
                }
                None
            }
        }
    }

    fn split_focused(&mut self, orient: SplitOrientation, events: &mut Vec<WmEvent>) {
        let layout = match orient {
            SplitOrientation::Horizontal => LayoutMode::SplitH,
            SplitOrientation::Vertical => LayoutMode::SplitV,
        };
        let Some(focused_id) = self.focused_node else {
            if let Some(ws_id) = self.active_workspace_id() {
                let root_id = self.workspaces[&ws_id].root;
                if let Some(Container {
                    kind: ContainerKind::Branch { layout: l, .. },
                    ..
                }) = self.containers.get_mut(&root_id)
                {
                    *l = layout;
                }
                self.relayout_workspace(ws_id, events);
            }
            return;
        };

        let Some(focused) = self.containers.get(&focused_id) else {
            return;
        };
        let ws_id = focused.workspace;
        let Some(parent_id) = focused.parent else {
            return;
        };

        let parent_single_child = self
            .containers
            .get(&parent_id)
            .is_some_and(|p| p.children().len() == 1);
        if parent_single_child {
            if let Some(Container {
                kind: ContainerKind::Branch { layout: l, .. },
                ..
            }) = self.containers.get_mut(&parent_id)
            {
                *l = layout;
            }
            self.relayout_workspace(ws_id, events);
            return;
        }

        let new_branch_id = self.alloc_node_id();
        let old_weight = self.containers[&focused_id].weight;
        let old_rect = self.containers[&focused_id].rect;

        self.containers.insert(
            new_branch_id,
            Container {
                id: new_branch_id,
                parent: Some(parent_id),
                workspace: ws_id,
                kind: ContainerKind::Branch {
                    layout,
                    children: vec![focused_id],
                    active_child: Some(focused_id),
                },
                weight: old_weight,
                rect: old_rect,
                marks: Vec::new(),
            },
        );

        if let Some(f) = self.containers.get_mut(&focused_id) {
            f.parent = Some(new_branch_id);
            f.weight = 1.0;
        }

        if let Some(Container {
            kind:
                ContainerKind::Branch {
                    children,
                    active_child,
                    ..
                },
            ..
        }) = self.containers.get_mut(&parent_id)
        {
            if let Some(slot) = children.iter_mut().find(|id| **id == focused_id) {
                *slot = new_branch_id;
            }
            if *active_child == Some(focused_id) {
                *active_child = Some(new_branch_id);
            }
        }

        self.relayout_workspace(ws_id, events);
    }

    fn set_focused_layout(&mut self, mode: LayoutMode, events: &mut Vec<WmEvent>) {
        let Some(ws_id) = self.active_workspace_id() else {
            return;
        };
        let target_branch = self
            .focused_node
            .and_then(|id| self.containers.get(&id))
            .and_then(|c| if c.is_leaf() { c.parent } else { Some(c.id) })
            .unwrap_or_else(|| self.workspaces[&ws_id].root);

        if let Some(Container {
            kind: ContainerKind::Branch { layout, .. },
            ..
        }) = self.containers.get_mut(&target_branch)
        {
            *layout = mode;
            self.relayout_workspace(ws_id, events);
        }
    }

    fn toggle_split_layout(&mut self, events: &mut Vec<WmEvent>) {
        let Some(ws_id) = self.active_workspace_id() else {
            return;
        };
        let target_branch = self
            .focused_node
            .and_then(|id| self.containers.get(&id))
            .and_then(|c| if c.is_leaf() { c.parent } else { Some(c.id) })
            .unwrap_or_else(|| self.workspaces[&ws_id].root);

        let next = self
            .containers
            .get(&target_branch)
            .and_then(Container::layout_mode)
            .map(|m| match m {
                LayoutMode::SplitH => LayoutMode::SplitV,
                _ => LayoutMode::SplitH,
            });
        if let Some(mode) = next {
            self.set_focused_layout(mode, events);
        }
    }

    fn focus_direction(&mut self, dir: Direction, events: &mut Vec<WmEvent>) {
        let Some(start) = self.focused_node else {
            self.sync_focus_to_active_workspace(events);
            return;
        };
        let Some(start_node) = self.containers.get(&start) else {
            return;
        };
        let ws_id = start_node.workspace;

        let mut child = start;
        while let Some(parent_id) = self.containers.get(&child).and_then(|c| c.parent) {
            let Some(Container {
                kind:
                    ContainerKind::Branch {
                        layout, children, ..
                    },
                ..
            }) = self.containers.get(&parent_id)
            else {
                break;
            };
            let step: Option<isize> = match (layout, dir) {
                (LayoutMode::SplitH | LayoutMode::Tabbed, Direction::Left) => Some(-1),
                (LayoutMode::SplitH | LayoutMode::Tabbed, Direction::Right) => Some(1),
                (LayoutMode::SplitV | LayoutMode::Stacked, Direction::Up) => Some(-1),
                (LayoutMode::SplitV | LayoutMode::Stacked, Direction::Down) => Some(1),
                _ => None,
            };
            if let Some(delta) = step
                && let Some(pos) = children.iter().position(|&id| id == child)
            {
                let next_idx = pos as isize + delta;
                if next_idx >= 0 && (next_idx as usize) < children.len() {
                    let sibling = children[next_idx as usize];
                    if let Some(target_leaf) = self.first_leaf_in_subtree(sibling) {
                        self.set_focus_node(Some(target_leaf), events);
                        self.relayout_workspace(ws_id, events);
                        return;
                    }
                }
            }
            child = parent_id;
        }

        // Cross-output focus when reaching edge of current output.
        let dir_name = match dir {
            Direction::Left => "left",
            Direction::Right => "right",
            Direction::Up => "up",
            Direction::Down => "down",
        };
        if let Some(next_out) = self.resolve_output_target(dir_name) {
            self.focused_output = Some(next_out);
            self.sync_focus_to_active_workspace(events);
            return;
        }

        // Sway-style focus wrapping inside a Tabbed/Stacked container when at the outer edge.
        let mut child = start;
        while let Some(parent_id) = self.containers.get(&child).and_then(|c| c.parent) {
            let Some(Container {
                kind:
                    ContainerKind::Branch {
                        layout, children, ..
                    },
                ..
            }) = self.containers.get(&parent_id)
            else {
                break;
            };
            let step: Option<isize> = match (layout, dir) {
                (LayoutMode::Tabbed, Direction::Left) => Some(-1),
                (LayoutMode::Tabbed, Direction::Right) => Some(1),
                (LayoutMode::Stacked, Direction::Up) => Some(-1),
                (LayoutMode::Stacked, Direction::Down) => Some(1),
                _ => None,
            };
            if let Some(delta) = step
                && children.len() > 1
                && let Some(pos) = children.iter().position(|&id| id == child)
            {
                let wrapped = (pos as isize + delta).rem_euclid(children.len() as isize) as usize;
                let sibling = children[wrapped];
                if let Some(target_leaf) = self.first_leaf_in_subtree(sibling) {
                    self.set_focus_node(Some(target_leaf), events);
                    self.relayout_workspace(ws_id, events);
                    return;
                }
            }
            child = parent_id;
        }
    }

    fn activate_tab(&mut self, container_id: NodeId, child_id: NodeId, events: &mut Vec<WmEvent>) {
        let Some((ws_id, valid)) = self.containers.get(&container_id).map(|c| {
            let has_child = match &c.kind {
                ContainerKind::Branch { children, .. } => children.contains(&child_id),
                ContainerKind::Leaf(_) => false,
            };
            (c.workspace, has_child)
        }) else {
            return;
        };
        if !valid {
            return;
        }

        if let Some(Container {
            kind: ContainerKind::Branch { active_child, .. },
            ..
        }) = self.containers.get_mut(&container_id)
        {
            *active_child = Some(child_id);
        }

        let target = self.first_leaf_in_subtree(child_id).unwrap_or(child_id);
        if self
            .workspaces
            .get(&ws_id)
            .is_some_and(|w| w.kind.is_agent())
        {
            self.focus_node_in_agent_workspace(ws_id, target, events);
        } else {
            self.activate_workspace_by_id(ws_id, events);
            self.set_focus_node(Some(target), events);
        }
        self.relayout_workspace(ws_id, events);
    }

    fn cycle_tab(&mut self, container_id: NodeId, delta: i32, events: &mut Vec<WmEvent>) {
        if delta == 0 {
            return;
        }
        let Some((children, active_child)) =
            self.containers
                .get(&container_id)
                .and_then(|c| match &c.kind {
                    ContainerKind::Branch {
                        children,
                        active_child,
                        ..
                    } => Some((children.clone(), *active_child)),
                    ContainerKind::Leaf(_) => None,
                })
        else {
            return;
        };
        if children.len() < 2 {
            return;
        }
        let cur_idx = active_child
            .and_then(|ac| children.iter().position(|&id| id == ac))
            .unwrap_or(0);
        let next_idx =
            (cur_idx as isize + delta as isize).rem_euclid(children.len() as isize) as usize;
        self.activate_tab(container_id, children[next_idx], events);
    }

    fn focus_sibling(&mut self, delta: i32, events: &mut Vec<WmEvent>) {
        if delta == 0 {
            return;
        }
        let Some(start) = self.focused_node else {
            return;
        };
        let mut cursor = start;
        while let Some(parent_id) = self.containers.get(&cursor).and_then(|c| c.parent) {
            let Some(children) = self
                .containers
                .get(&parent_id)
                .map(|c| c.children().to_vec())
            else {
                break;
            };
            if children.len() > 1
                && let Some(pos) = children.iter().position(|&id| id == cursor)
            {
                let next_idx =
                    (pos as isize + delta as isize).rem_euclid(children.len() as isize) as usize;
                self.activate_tab(parent_id, children[next_idx], events);
                return;
            }
            cursor = parent_id;
        }
    }

    fn move_focused_direction(&mut self, dir: Direction, events: &mut Vec<WmEvent>) {
        let Some(node_id) = self.focused_node else {
            return;
        };
        let Some(parent_id) = self.containers.get(&node_id).and_then(|c| c.parent) else {
            return;
        };
        let ws_id = self.containers[&node_id].workspace;
        let Some(Container {
            kind: ContainerKind::Branch {
                layout, children, ..
            },
            ..
        }) = self.containers.get_mut(&parent_id)
        else {
            return;
        };

        let delta: Option<isize> = match (*layout, dir) {
            (LayoutMode::SplitH | LayoutMode::Tabbed, Direction::Left) => Some(-1),
            (LayoutMode::SplitH | LayoutMode::Tabbed, Direction::Right) => Some(1),
            (LayoutMode::SplitV | LayoutMode::Stacked, Direction::Up) => Some(-1),
            (LayoutMode::SplitV | LayoutMode::Stacked, Direction::Down) => Some(1),
            _ => None,
        };
        if let Some(d) = delta
            && let Some(pos) = children.iter().position(|&id| id == node_id)
        {
            let target = pos as isize + d;
            if target >= 0 && (target as usize) < children.len() {
                children.swap(pos, target as usize);
                self.relayout_workspace(ws_id, events);
            }
        }
    }

    fn toggle_floating(&mut self, events: &mut Vec<WmEvent>) {
        let Some(node_id) = self.focused_node else {
            return;
        };
        let Some(is_floating) = self
            .containers
            .get(&node_id)
            .and_then(Container::as_leaf)
            .map(|m| m.floating)
        else {
            return;
        };
        self.set_node_floating(node_id, !is_floating, events);
    }

    fn set_node_floating(&mut self, node_id: NodeId, want_float: bool, events: &mut Vec<WmEvent>) {
        let Some((ws_id, parent_id, is_floating, current_rect)) =
            self.containers.get(&node_id).and_then(|c| {
                c.as_leaf()
                    .map(|m| (c.workspace, c.parent, m.floating, c.rect))
            })
        else {
            return;
        };
        if is_floating == want_float {
            return;
        }

        if !want_float {
            if let Some(ws) = self.workspaces.get_mut(&ws_id) {
                ws.floating.retain(|&id| id != node_id);
            }
            let root_id = self.workspaces[&ws_id].root;
            if let Some(node) = self.containers.get_mut(&node_id) {
                node.parent = Some(root_id);
                if let Some(meta) = node.as_leaf_mut() {
                    meta.floating = false;
                }
            }
            if let Some(Container {
                kind:
                    ContainerKind::Branch {
                        children,
                        active_child,
                        ..
                    },
                ..
            }) = self.containers.get_mut(&root_id)
            {
                children.push(node_id);
                *active_child = Some(node_id);
            }
        } else {
            if let Some(pid) = parent_id {
                self.detach_from_parent(pid, node_id);
                self.collapse_empty_branches(pid);
            }
            let ws_area = self.workspace_area(ws_id);
            let float_rect = if current_rect.is_empty() {
                Rect::new(
                    ws_area.x + ws_area.w * 0.15,
                    ws_area.y + ws_area.h * 0.15,
                    (ws_area.w * 0.7).max(200.0),
                    (ws_area.h * 0.7).max(150.0),
                )
            } else {
                current_rect.inset(24.0)
            };
            if let Some(node) = self.containers.get_mut(&node_id) {
                node.parent = None;
                node.rect = float_rect;
                if let Some(meta) = node.as_leaf_mut() {
                    meta.floating = true;
                    meta.floating_rect = float_rect;
                }
            }
            if let Some(ws) = self.workspaces.get_mut(&ws_id) {
                ws.floating.push(node_id);
            }
        }
        self.relayout_workspace(ws_id, events);
    }

    fn toggle_fullscreen(&mut self, events: &mut Vec<WmEvent>) {
        let Some(node_id) = self.focused_node else {
            return;
        };
        let Some(ws_id) = self.containers.get(&node_id).map(|c| c.workspace) else {
            return;
        };
        if let Some(meta) = self
            .containers
            .get_mut(&node_id)
            .and_then(Container::as_leaf_mut)
        {
            meta.fullscreen = !meta.fullscreen;
        }
        self.relayout_workspace(ws_id, events);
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
        events: &mut Vec<WmEvent>,
    ) -> Result<(), CommandError> {
        let target_ws_id = self.resolve_workspace_target(name, match_by_number)?;
        self.activate_workspace_by_id(target_ws_id, events);
        Ok(())
    }

    fn focus_node_in_agent_workspace(
        &mut self,
        ws_id: WorkspaceId,
        node_id: NodeId,
        events: &mut Vec<WmEvent>,
    ) {
        let mut child = node_id;
        while let Some(parent_id) = self.containers.get(&child).and_then(|c| c.parent) {
            if let Some(Container {
                kind: ContainerKind::Branch { active_child, .. },
                ..
            }) = self.containers.get_mut(&parent_id)
            {
                *active_child = Some(child);
            }
            child = parent_id;
        }
        if let Some(ws) = self.workspaces.get_mut(&ws_id) {
            ws.focus_history.retain(|&id| id != node_id);
            ws.focus_history.push(node_id);
        }
        self.relayout_workspace(ws_id, events);
    }

    fn activate_workspace_by_id(&mut self, ws_id: WorkspaceId, events: &mut Vec<WmEvent>) {
        let Some((ws_name, is_agent)) = self
            .workspaces
            .get(&ws_id)
            .map(|w| (w.name.clone(), w.kind.is_agent()))
        else {
            return;
        };
        // Offscreen Agent Workspaces are strictly decoupled from physical outputs and never
        // hijack the user's active output workspace or human keyboard focus.
        if is_agent {
            return;
        }
        if let Some(previous) = self.active_workspace_id().filter(|p| *p != ws_id) {
            self.previous_workspace = self.workspaces.get(&previous).map(|w| w.name.clone());
        }
        let output_id = self
            .workspaces
            .get(&ws_id)
            .and_then(|w| w.output)
            .or(self.focused_output)
            .or_else(|| self.outputs.keys().next().copied());

        if let Some(out_id) = output_id {
            if let Some(ws) = self.workspaces.get_mut(&ws_id) {
                ws.output = Some(out_id);
            }
            if let Some(out) = self.outputs.get_mut(&out_id) {
                out.active_workspace = ws_id;
            }
            self.focused_output = Some(out_id);
        }
        self.sync_focus_to_active_workspace(events);
        self.relayout_workspace(ws_id, events);
        events.push(WmEvent::WorkspaceChanged {
            workspace: ws_id,
            name: ws_name,
        });
    }

    fn move_focused_to_workspace(
        &mut self,
        name: &str,
        match_by_number: bool,
        events: &mut Vec<WmEvent>,
    ) {
        let Some(window) = self.focused_window() else {
            return;
        };
        events.extend(self.assign_window_to_workspace(window, name, match_by_number));
    }

    fn move_focused_to_scratchpad(&mut self, events: &mut Vec<WmEvent>) {
        let Some(node_id) = self.focused_node else {
            return;
        };
        let Some((ws_id, parent_id)) = self
            .containers
            .get(&node_id)
            .and_then(|c| c.is_leaf().then_some((c.workspace, c.parent)))
        else {
            return;
        };
        if let Some(pid) = parent_id {
            self.detach_from_parent(pid, node_id);
            self.collapse_empty_branches(pid);
        }
        if let Some(ws) = self.workspaces.get_mut(&ws_id) {
            ws.floating.retain(|&id| id != node_id);
            ws.focus_history.retain(|&id| id != node_id);
        }
        if let Some(node) = self.containers.get_mut(&node_id) {
            node.parent = None;
            if let Some(meta) = node.as_leaf_mut() {
                meta.floating = true;
            }
        }
        self.scratchpad.push(node_id);
        self.focused_node = None;
        self.sync_focus_to_active_workspace(events);
        self.relayout_workspace(ws_id, events);
    }

    fn toggle_scratchpad(&mut self, events: &mut Vec<WmEvent>) {
        let Some(ws_id) = self.active_workspace_id() else {
            return;
        };
        let Some(node_id) = self.scratchpad.pop() else {
            return;
        };
        if let Some(node) = self.containers.get_mut(&node_id) {
            node.workspace = ws_id;
            node.parent = None;
            if let Some(meta) = node.as_leaf_mut() {
                meta.floating = true;
            }
        }
        if let Some(ws) = self.workspaces.get_mut(&ws_id) {
            ws.floating.push(node_id);
        }
        self.set_focus_node(Some(node_id), events);
        self.relayout_workspace(ws_id, events);
    }

    fn resize_focused(&mut self, dw: f32, dh: f32, events: &mut Vec<WmEvent>) {
        let Some(node_id) = self.focused_node else {
            return;
        };
        let Some(ws_id) = self.containers.get(&node_id).map(|c| c.workspace) else {
            return;
        };
        let is_floating = self
            .containers
            .get(&node_id)
            .and_then(Container::as_leaf)
            .is_some_and(|m| m.floating);

        if is_floating {
            if let Some(meta) = self
                .containers
                .get_mut(&node_id)
                .and_then(Container::as_leaf_mut)
            {
                meta.floating_rect.w = (meta.floating_rect.w + dw).max(120.0);
                meta.floating_rect.h = (meta.floating_rect.h + dh).max(80.0);
            }
        } else if let Some(node) = self.containers.get_mut(&node_id) {
            let delta = (dw + dh) * 0.004;
            node.weight = (node.weight + delta).clamp(0.15, 8.0);
        }
        self.relayout_workspace(ws_id, events);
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
        if self.outer_gap > 0.0 {
            raw.inset(self.outer_gap)
        } else {
            raw
        }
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

        arrange_workspace_with_tab_bar(
            &ws,
            area,
            self.inner_gap,
            self.tab_bar_height,
            &mut self.containers,
        );

        for c in self.containers.values_mut() {
            if c.workspace == ws_id
                && let ContainerKind::Leaf(meta) = &c.kind
                && meta.fullscreen
            {
                c.rect = full_output_rect;
            }
        }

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

    /// Audit all structural and geometric invariants of the WM tree.
    pub fn check_invariants(&self) -> Result<(), String> {
        let mut reachable = BTreeSet::new();

        for (ws_id, ws) in &self.workspaces {
            if ws.kind.is_agent() && ws.output.is_some() {
                return Err(format!(
                    "agent workspace {ws_id} (`{}`) must not be bound to a physical output",
                    ws.name
                ));
            }
            let Some(root) = self.containers.get(&ws.root) else {
                return Err(format!("workspace {ws_id} missing root {}", ws.root));
            };
            if root.parent.is_some() {
                return Err(format!("workspace {ws_id} root has non-None parent"));
            }
            if root.is_leaf() {
                return Err(format!("workspace {ws_id} root is not a Branch"));
            }
            self.audit_subtree(ws.root, None, *ws_id, &mut reachable)?;

            for &fid in &ws.floating {
                if !reachable.insert(fid) {
                    return Err(format!("duplicate floating node {fid}"));
                }
                let f = self
                    .containers
                    .get(&fid)
                    .ok_or_else(|| format!("missing floating node {fid}"))?;
                if f.parent.is_some() {
                    return Err(format!("floating node {fid} has parent {:?}", f.parent));
                }
                if !f.is_leaf() {
                    return Err(format!("floating node {fid} is not a leaf"));
                }
            }

            for &hid in &ws.focus_history {
                if !self.containers.contains_key(&hid) {
                    return Err(format!("stale node {hid} in focus_history of {ws_id}"));
                }
            }
        }

        for &sid in &self.scratchpad {
            if !reachable.insert(sid) {
                return Err(format!("scratchpad node {sid} also reachable elsewhere"));
            }
            if !self.containers.contains_key(&sid) {
                return Err(format!("missing scratchpad node {sid}"));
            }
        }

        if reachable.len() != self.containers.len() {
            return Err(format!(
                "orphan containers detected: {} reachable vs {} total",
                reachable.len(),
                self.containers.len()
            ));
        }

        let mut leaf_count = 0usize;
        for c in self.containers.values() {
            if let Some(meta) = c.as_leaf() {
                leaf_count += 1;
                if self.window_to_node.get(&meta.window) != Some(&c.id) {
                    return Err(format!("window_to_node mismatch for {}", meta.window));
                }
            }
        }
        if leaf_count != self.window_to_node.len() {
            return Err("window_to_node count does not match leaf count".to_string());
        }

        if let Some(ws_id) = self.active_workspace_id() {
            let has_windows = self.first_leaf_in_workspace(ws_id).is_some();
            if has_windows {
                let Some(f_id) = self.focused_node else {
                    return Err("active workspace has windows but focused_node is None".to_string());
                };
                if !self.containers.contains_key(&f_id) {
                    return Err(format!("focused_node {f_id} does not exist"));
                }
            }
        }

        Ok(())
    }

    fn audit_subtree(
        &self,
        node_id: NodeId,
        expected_parent: Option<NodeId>,
        expected_ws: WorkspaceId,
        reachable: &mut BTreeSet<NodeId>,
    ) -> Result<(), String> {
        if !reachable.insert(node_id) {
            return Err(format!("cycle or duplicate reference to {node_id}"));
        }
        let node = self
            .containers
            .get(&node_id)
            .ok_or_else(|| format!("dangling child pointer {node_id}"))?;
        if node.parent != expected_parent {
            return Err(format!(
                "node {node_id} parent mismatch: {:?} != {:?}",
                node.parent, expected_parent
            ));
        }
        if node.workspace != expected_ws {
            return Err(format!("node {node_id} workspace mismatch"));
        }

        if let ContainerKind::Branch {
            layout, children, ..
        } = &node.kind
        {
            if expected_parent.is_some() && children.is_empty() {
                return Err(format!("empty non-root branch {node_id}"));
            }
            for &child_id in children {
                self.audit_subtree(child_id, Some(node_id), expected_ws, reachable)?;
            }
            let is_manual = self
                .workspaces
                .get(&expected_ws)
                .is_some_and(|w| w.layout_engine == LayoutEngineKind::ManualTree);
            if is_manual
                && matches!(layout, LayoutMode::SplitH | LayoutMode::SplitV)
                && !node.rect.is_empty()
                && children.len() > 1
            {
                let rects: Vec<Rect> = children
                    .iter()
                    .filter_map(|id| self.containers.get(id))
                    .filter(|c| c.as_leaf().is_none_or(|m| !m.fullscreen))
                    .map(|c| c.rect)
                    .collect();
                for i in 0..rects.len() {
                    for j in (i + 1)..rects.len() {
                        if let Some(ov) = rects[i].intersection(rects[j])
                            && ov.w > 0.5
                            && ov.h > 0.5
                        {
                            return Err(format!(
                                "overlapping tiled siblings in {node_id}: {:?} vs {:?}",
                                rects[i], rects[j]
                            ));
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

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
        let meta = wm.containers[&wm.window_to_node[&w_float]]
            .as_leaf()
            .unwrap();
        assert!(meta.floating);
        assert!(meta.sticky);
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
            TxOp::ToggleFullscreen => WmCommand::ToggleFullscreen,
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
                    Op::ToggleFullscreen => { wm.apply(WmCommand::ToggleFullscreen); }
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
        let agent_focus_node = *wm.workspaces[&agent_ws].focus_history.last().unwrap();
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
    fn tabbed_mode_reserves_tab_bar_activates_cycles_wraps_and_hides_in_fullscreen() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (w1, _) = wm.open_window("Editor", "nvim");
        let (w2, _) = wm.open_window("Terminal", "foot");
        let (w3, _) = wm.open_window("Browser", "firefox");

        wm.apply(WmCommand::SetLayout(LayoutMode::Tabbed));
        assert!(wm.check_invariants().is_ok());

        // Every tab child sits strictly below the 26px reserved tab bar.
        let r3 = wm.window_rect(w3).unwrap();
        assert!(r3.approx_eq(Rect::new(0.0, 26.0, 1280.0, 694.0), 0.5));
        assert!(wm.is_window_visible(w3));
        assert!(!wm.is_window_visible(w1));
        assert!(!wm.is_window_visible(w2));

        let bars = wm.visible_tab_bars();
        assert_eq!(bars.len(), 1);
        let bar = &bars[0];
        assert_eq!(bar.layout, LayoutMode::Tabbed);
        assert!(
            bar.bar_rect
                .approx_eq(Rect::new(0.0, 0.0, 1280.0, 26.0), 0.5)
        );
        assert_eq!(bar.tabs.len(), 3);
        assert_eq!(bar.tabs[0].title, "Editor");
        assert_eq!(bar.tabs[1].title, "Terminal");
        assert_eq!(bar.tabs[2].title, "Browser");
        assert!(!bar.tabs[0].is_active && !bar.tabs[0].is_focused);
        assert!(bar.tabs[2].is_active && bar.tabs[2].is_focused);

        // deco_rect matches the tab slot geometry.
        let n1 = wm.window_to_node[&w1];
        let deco1 = wm.deco_rect_for_node(n1).expect("tab deco_rect");
        assert!((deco1.h - 26.0).abs() < 0.5);
        assert!((deco1.x - 0.0).abs() < 0.5);

        // ActivateTab switches active & focused window to w1.
        wm.apply(WmCommand::ActivateTab {
            container: bar.container_id,
            child: bar.tabs[0].child_id,
        });
        assert_eq!(wm.focused_window(), Some(w1));
        assert!(wm.is_window_visible(w1));
        assert!(!wm.is_window_visible(w3));

        // CycleTab +1 moves to w2; FocusDirection Left/Right wraps cleanly.
        wm.apply(WmCommand::CycleTab {
            container: bar.container_id,
            delta: 1,
        });
        assert_eq!(wm.focused_window(), Some(w2));
        wm.apply(WmCommand::FocusDirection(Direction::Right));
        assert_eq!(wm.focused_window(), Some(w3));
        wm.apply(WmCommand::FocusDirection(Direction::Right));
        assert_eq!(wm.focused_window(), Some(w1));

        // FocusSibling cycles siblings as well.
        wm.apply(WmCommand::FocusSibling { delta: -1 });
        assert_eq!(wm.focused_window(), Some(w3));

        // CloseWindow emits WindowCloseRequested for a specific tab window without stealing focus.
        let close_ev = wm.apply(WmCommand::CloseWindow(w1));
        assert!(close_ev.contains(&WmEvent::WindowCloseRequested { window: w1 }));

        // Fullscreen hides tab bars; unfullscreen restores them.
        wm.apply(WmCommand::ToggleFullscreen);
        assert!(wm.visible_tab_bars().is_empty());
        assert!(
            wm.window_rect(w3)
                .unwrap()
                .approx_eq(Rect::new(0.0, 0.0, 1280.0, 720.0), 0.5)
        );
        wm.apply(WmCommand::ToggleFullscreen);
        assert_eq!(wm.visible_tab_bars().len(), 1);
    }

    #[test]
    fn stacked_mode_reserves_rows_and_nested_container_tab_label() {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let (w1, _) = wm.open_window("Alpha", "foot");
        let (w2, _) = wm.open_window("Beta", "foot");
        wm.apply(WmCommand::SetLayout(LayoutMode::Stacked));

        let r2 = wm.window_rect(w2).unwrap();
        // 2 stacked rows * 26px = 52px reserved at top.
        assert!(r2.approx_eq(Rect::new(0.0, 52.0, 1280.0, 668.0), 0.5));
        let bars = wm.visible_tab_bars();
        assert_eq!(bars.len(), 1);
        assert_eq!(bars[0].tabs.len(), 2);
        assert!(
            bars[0].tabs[0]
                .rect
                .approx_eq(Rect::new(0.0, 0.0, 1280.0, 26.0), 0.5)
        );
        assert!(
            bars[0].tabs[1]
                .rect
                .approx_eq(Rect::new(0.0, 26.0, 1280.0, 26.0), 0.5)
        );

        // Split inside tab 2 to verify nested container label ("H[Beta, Gamma]").
        wm.apply(WmCommand::Split(SplitOrientation::Horizontal));
        let (_w3, _) = wm.open_window("Gamma", "foot");
        let bars_nested = wm.visible_tab_bars();
        assert_eq!(bars_nested.len(), 1);
        assert_eq!(bars_nested[0].tabs[0].title, "Alpha");
        assert_eq!(bars_nested[0].tabs[1].title, "H[Beta, Gamma]");
        assert!(!bars_nested[0].tabs[1].is_leaf);
        assert_eq!(bars_nested[0].tabs[0].target_window, Some(w1));
    }
}
