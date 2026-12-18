use std::collections::{BTreeMap, BTreeSet};

use poise_math::Rect;

use crate::command::{Direction, SplitOrientation, WmCommand};
use crate::glass::LayerEffects;
use crate::id::{NodeId, OutputId, WindowId, WorkspaceId};
use crate::layout::{LayoutEngineKind, arrange_workspace};
use crate::transaction::ConfigureTracker;
use crate::tree::{Container, ContainerKind, LayoutMode, Output, WindowMeta, Workspace};

/// Events emitted by `WmState` mutations for downstream planes (Scene, IPC, Backend).
#[derive(Debug, Clone, PartialEq)]
pub enum WmEvent {
    OutputAdded(OutputId),
    OutputRemoved(OutputId),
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
    SpawnRequested(String),
    OverviewToggled,
    ReloadRequested,
    LayerEffectsUpdated {
        namespace: String,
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
    pub default_layout: LayoutMode,
    pub configures: ConfigureTracker,
    /// Per-layer-shell-namespace glass & blur material state (swaypplet `layer_effects`).
    pub layer_effects: BTreeMap<String, LayerEffects>,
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
            default_layout: LayoutMode::SplitH,
            configures: ConfigureTracker::new(150),
            layer_effects: BTreeMap::new(),
            clock_ms: 0,
        }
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
        let mut events = Vec::new();
        let output_id = self.alloc_output_id();
        let ws_name = self.next_unused_workspace_name();
        let ws_id = self.create_workspace_internal(ws_name, Some(output_id));
        let output = Output {
            id: output_id,
            name: name.into(),
            rect,
            usable_area: rect,
            scale: scale.max(0.5),
            active_workspace: ws_id,
        };
        self.outputs.insert(output_id, output);
        if self.focused_output.is_none() {
            self.focused_output = Some(output_id);
        }
        self.relayout_workspace(ws_id, &mut events);
        events.push(WmEvent::OutputAdded(output_id));
        (output_id, events)
    }

    /// Resize an existing output (e.g. nested window resized).
    pub fn resize_output(&mut self, output_id: OutputId, new_rect: Rect) -> Vec<WmEvent> {
        let mut events = Vec::new();
        if let Some(out) = self.outputs.get_mut(&output_id) {
            out.rect = new_rect;
            out.usable_area = new_rect;
            let active_ws = out.active_workspace;
            self.relayout_workspace(active_ws, &mut events);
        }
        events
    }

    /// Remove an output, migrating its workspaces cleanly to any remaining output.
    pub fn remove_output(&mut self, output_id: OutputId) -> Vec<WmEvent> {
        let mut events = Vec::new();
        if self.outputs.remove(&output_id).is_none() {
            return events;
        }
        let fallback_output = self.outputs.keys().next().copied();
        let migrated: Vec<WorkspaceId> = self
            .workspaces
            .values()
            .filter(|ws| ws.output == Some(output_id))
            .map(|ws| ws.id)
            .collect();
        for ws_id in migrated {
            if let Some(ws) = self.workspaces.get_mut(&ws_id) {
                ws.output = fallback_output;
            }
            self.relayout_workspace(ws_id, &mut events);
        }
        if self.focused_output == Some(output_id) {
            self.focused_output = fallback_output;
            self.sync_focus_to_active_workspace(&mut events);
        }
        events.push(WmEvent::OutputRemoved(output_id));
        events
    }

    fn next_unused_workspace_name(&self) -> String {
        for n in 1..1000 {
            let candidate = n.to_string();
            if !self.workspaces.values().any(|ws| ws.name == candidate) {
                return candidate;
            }
        }
        format!("ws-{}", self.next_workspace_id)
    }

    fn create_workspace_internal(&mut self, name: String, output: Option<OutputId>) -> WorkspaceId {
        let ws_id = self.alloc_workspace_id();
        let root_id = self.alloc_node_id();
        let num = name.parse::<i32>().ok();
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
                output,
                root: root_id,
                floating: Vec::new(),
                focus_history: Vec::new(),
                layout_engine: LayoutEngineKind::ManualTree,
            },
        );
        ws_id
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
        // Workspace must be the active workspace on some output.
        let Some(ws) = self.workspaces.get(&ws_id) else {
            return false;
        };
        let on_active_output = ws
            .output
            .and_then(|oid| self.outputs.get(&oid))
            .is_some_and(|o| o.active_workspace == ws_id);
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

    /// Open a new managed window on the active workspace (or first available workspace).
    pub fn open_window(
        &mut self,
        title: impl Into<String>,
        app_id: impl Into<String>,
    ) -> (WindowId, Vec<WmEvent>) {
        let mut events = Vec::new();
        let ws_id = match self.active_workspace_id() {
            Some(id) => id,
            None => {
                let (_, mut out_ev) =
                    self.add_output("headless-0", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
                events.append(&mut out_ev);
                self.active_workspace_id().expect("just created output")
            }
        };

        let window_id = self.alloc_window_id();
        let node_id = self.alloc_node_id();
        let area = self.workspace_area(ws_id);
        let default_float = Rect::new(
            area.x + area.w * 0.15,
            area.y + area.h * 0.15,
            (area.w * 0.7).max(200.0),
            (area.h * 0.7).max(150.0),
        );

        let (parent_id, insert_idx) = self.insertion_target(ws_id);

        self.containers.insert(
            node_id,
            Container {
                id: node_id,
                parent: Some(parent_id),
                workspace: ws_id,
                kind: ContainerKind::Leaf(WindowMeta {
                    window: window_id,
                    title: title.into(),
                    app_id: app_id.into(),
                    floating: false,
                    fullscreen: false,
                    floating_rect: default_float,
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

        self.set_focus_node(Some(node_id), &mut events);
        events.push(WmEvent::WindowOpened {
            window: window_id,
            workspace: ws_id,
        });
        self.relayout_workspace(ws_id, &mut events);
        (window_id, events)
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
        // If focused container is a branch (e.g. right after `split`), insert as its child.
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

    pub fn update_window_metadata(
        &mut self,
        window: WindowId,
        title: Option<String>,
        app_id: Option<String>,
    ) {
        if let Some(&node_id) = self.window_to_node.get(&window)
            && let Some(meta) = self
                .containers
                .get_mut(&node_id)
                .and_then(Container::as_leaf_mut)
        {
            if let Some(t) = title {
                meta.title = t;
            }
            if let Some(a) = app_id {
                meta.app_id = a;
            }
        }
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

        // Remove from scratchpad / floating / focus history.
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

    /// Recursively collapse non-root branches that have 0 children (or flatten redundant 1-child splits
    /// only when empty; note keeping a 1-child branch right after `split` is valid in i3/Sway until
    /// emptied, and collapsing empty branches preserves structural cleanliness).
    fn collapse_empty_branches(&mut self, mut branch_id: NodeId) {
        while let Some(branch) = self.containers.get(&branch_id) {
            // Never remove a workspace root.
            let Some(parent_id) = branch.parent else {
                break;
            };
            let is_empty = branch.children().is_empty();
            if !is_empty {
                break;
            }
            self.containers.remove(&branch_id);
            self.detach_from_parent(parent_id, branch_id);
            branch_id = parent_id;
        }
    }

    /// Execute a `WmCommand` atomically.
    pub fn apply(&mut self, cmd: WmCommand) -> Vec<WmEvent> {
        let mut events = Vec::new();
        match cmd {
            WmCommand::Nop => {}
            WmCommand::Exec(command) => events.push(WmEvent::SpawnRequested(command)),
            WmCommand::ToggleOverview => events.push(WmEvent::OverviewToggled),
            WmCommand::ReloadConfig => events.push(WmEvent::ReloadRequested),
            WmCommand::LayerEffects {
                namespace,
                directives,
            } => {
                let entry = self.layer_effects.entry(namespace.clone()).or_default();
                if entry.apply_directives(&directives).is_ok() {
                    events.push(WmEvent::LayerEffectsUpdated { namespace });
                }
            }
            WmCommand::FocusWindow(win) => {
                if let Some(&node_id) = self.window_to_node.get(&win) {
                    if let Some(ws_id) = self.containers.get(&node_id).map(|c| c.workspace) {
                        self.activate_workspace_by_id(ws_id, &mut events);
                    }
                    self.set_focus_node(Some(node_id), &mut events);
                }
            }
            WmCommand::FocusDirection(dir) => self.focus_direction(dir, &mut events),
            WmCommand::Split(orient) => self.split_focused(orient, &mut events),
            WmCommand::SetLayout(mode) => self.set_focused_layout(mode, &mut events),
            WmCommand::ToggleSplitLayout => self.toggle_split_layout(&mut events),
            WmCommand::SetWorkspaceEngine(engine) => {
                if let Some(ws_id) = self.active_workspace_id() {
                    if let Some(ws) = self.workspaces.get_mut(&ws_id) {
                        ws.layout_engine = engine;
                    }
                    self.relayout_workspace(ws_id, &mut events);
                }
            }
            WmCommand::MoveDirection(dir) => self.move_focused_direction(dir, &mut events),
            WmCommand::ToggleFloating => self.toggle_floating(&mut events),
            WmCommand::ToggleFullscreen => self.toggle_fullscreen(&mut events),
            WmCommand::FocusWorkspace(name) => self.focus_workspace(&name, &mut events),
            WmCommand::MoveToWorkspace(name) => self.move_focused_to_workspace(&name, &mut events),
            WmCommand::MoveToScratchpad => self.move_focused_to_scratchpad(&mut events),
            WmCommand::ToggleScratchpad => self.toggle_scratchpad(&mut events),
            WmCommand::KillFocused => {
                if let Some(win) = self.focused_window() {
                    events.push(WmEvent::WindowCloseRequested { window: win });
                }
            }
            WmCommand::MarkFocused(mark) => {
                if let Some(node_id) = self.focused_node {
                    // Marks are unique across containers (i3/Sway semantics).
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
                    self.activate_workspace_by_id(target.1, &mut events);
                    self.set_focus_node(Some(target.0), &mut events);
                }
            }
            WmCommand::ResizeFocused { dw, dh } => self.resize_focused(dw, dh, &mut events),
            WmCommand::FocusOutput(out_id) => {
                if self.outputs.contains_key(&out_id) {
                    self.focused_output = Some(out_id);
                    self.sync_focus_to_active_workspace(&mut events);
                }
            }
        }
        events
    }

    fn set_focus_node(&mut self, target: Option<NodeId>, events: &mut Vec<WmEvent>) {
        if self.focused_node == target {
            return;
        }
        self.focused_node = target;
        if let Some(node_id) = target {
            // Update active_child pointers up to workspace root.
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
            // If workspace is empty, set root layout directly.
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
        // Ignore split on floating windows.
        let Some(parent_id) = focused.parent else {
            return;
        };

        // i3/Sway optimization: if parent only has this single child, just change parent's layout.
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

        // Wrap focused node in a new Branch with the requested orientation.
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
            .and_then(|c| c.parent)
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
            .and_then(|c| c.parent)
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

        // Walk up ancestors looking for one matching the navigation axis.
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
        let Some((ws_id, parent_id, is_floating, current_rect)) =
            self.containers.get(&node_id).and_then(|c| {
                c.as_leaf()
                    .map(|m| (c.workspace, c.parent, m.floating, c.rect))
            })
        else {
            return;
        };

        if is_floating {
            // Re-attach to workspace root as tiled.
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
            // Detach from tiled tree into floating layer.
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

    fn focus_workspace(&mut self, name: &str, events: &mut Vec<WmEvent>) {
        let target_ws_id = if let Some(ws) = self.workspaces.values().find(|w| w.name == name) {
            ws.id
        } else {
            self.create_workspace_internal(name.to_string(), self.focused_output)
        };
        self.activate_workspace_by_id(target_ws_id, events);
    }

    fn activate_workspace_by_id(&mut self, ws_id: WorkspaceId, events: &mut Vec<WmEvent>) {
        let Some(ws_name) = self.workspaces.get(&ws_id).map(|w| w.name.clone()) else {
            return;
        };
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

    fn move_focused_to_workspace(&mut self, name: &str, events: &mut Vec<WmEvent>) {
        let Some(node_id) = self.focused_node else {
            return;
        };
        let Some((src_ws, parent_id, is_floating)) = self
            .containers
            .get(&node_id)
            .and_then(|c| c.as_leaf().map(|m| (c.workspace, c.parent, m.floating)))
        else {
            return;
        };
        let dst_ws = if let Some(ws) = self.workspaces.values().find(|w| w.name == name) {
            ws.id
        } else {
            self.create_workspace_internal(name.to_string(), self.focused_output)
        };
        if src_ws == dst_ws {
            return;
        }

        // Remove from source workspace.
        if let Some(ws) = self.workspaces.get_mut(&src_ws) {
            ws.floating.retain(|&id| id != node_id);
            ws.focus_history.retain(|&id| id != node_id);
        }
        if let Some(pid) = parent_id {
            self.detach_from_parent(pid, node_id);
            self.collapse_empty_branches(pid);
        }

        // Attach to destination workspace.
        let dst_root = self.workspaces[&dst_ws].root;
        if let Some(node) = self.containers.get_mut(&node_id) {
            node.workspace = dst_ws;
            node.parent = if is_floating { None } else { Some(dst_root) };
        }
        if is_floating {
            if let Some(ws) = self.workspaces.get_mut(&dst_ws) {
                ws.floating.push(node_id);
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
                ws.focus_history.push(node_id);
            }
        }

        self.focused_node = None;
        self.sync_focus_to_active_workspace(events);
        self.relayout_workspace(src_ws, events);
        self.relayout_workspace(dst_ws, events);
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
            let delta = (dw + dh) * 0.002;
            node.weight = (node.weight + delta).clamp(0.15, 8.0);
        }
        self.relayout_workspace(ws_id, events);
    }

    #[must_use]
    pub fn workspace_area(&self, ws_id: WorkspaceId) -> Rect {
        let raw = self
            .workspaces
            .get(&ws_id)
            .and_then(|ws| ws.output)
            .and_then(|oid| self.outputs.get(&oid))
            .map_or(Rect::new(0.0, 0.0, 1280.0, 720.0), |o| o.usable_area);
        if self.outer_gap > 0.0 {
            raw.inset(self.outer_gap)
        } else {
            raw
        }
    }

    fn relayout_workspace(&mut self, ws_id: WorkspaceId, events: &mut Vec<WmEvent>) {
        let Some(ws) = self.workspaces.get(&ws_id).cloned() else {
            return;
        };
        let area = self.workspace_area(ws_id);
        let full_output_rect = ws
            .output
            .and_then(|oid| self.outputs.get(&oid))
            .map_or(area, |o| o.rect);

        // Snapshot previous rects of leaves on this workspace to emit configures only on change.
        let before: BTreeMap<WindowId, Rect> = self
            .containers
            .values()
            .filter(|c| c.workspace == ws_id)
            .filter_map(|c| c.as_leaf().map(|m| (m.window, c.rect)))
            .collect();

        arrange_workspace(&ws, area, self.inner_gap, &mut self.containers);

        // Override fullscreen leaf rect to cover the entire output.
        for c in self.containers.values_mut() {
            if c.workspace == ws_id
                && let ContainerKind::Leaf(meta) = &c.kind
                && meta.fullscreen
            {
                c.rect = full_output_rect;
            }
        }

        // Emit configure events for any window whose rect changed.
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

        // Verify window_to_node bijection.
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

        // Verify focus invariant on active workspace.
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
            // Check non-overlapping tiled siblings for SplitH/SplitV in ManualTree mode.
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
}
