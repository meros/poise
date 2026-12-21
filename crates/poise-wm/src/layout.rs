use std::collections::BTreeMap;

use poise_math::Rect;
use serde::{Deserialize, Serialize};

use crate::command::{Direction, ResizeEdge};
use crate::id::{NodeId, WindowId};
use crate::tree::{Container, ContainerKind, LayoutMode, Workspace};

/// Generic recursive container tree specification (`SplitH`/`SplitV` branches and weighted leaves)
/// materialized onto a workspace via [`crate::WmCommand::ApplyLayoutTree`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LayoutTreeNode {
    Leaf {
        window_id: WindowId,
        weight: f32,
    },
    Branch {
        layout: LayoutMode,
        weight: f32,
        children: Vec<LayoutTreeNode>,
    },
}

impl LayoutTreeNode {
    /// Collect all leaf [`WindowId`]s in deterministic pre-order.
    pub fn collect_windows(&self, out: &mut Vec<WindowId>) {
        match self {
            Self::Leaf { window_id, .. } => out.push(*window_id),
            Self::Branch { children, .. } => {
                for child in children {
                    child.collect_windows(out);
                }
            }
        }
    }

    /// Return all leaf [`WindowId`]s in deterministic pre-order.
    #[must_use]
    pub fn window_ids(&self) -> Vec<WindowId> {
        let mut ids = Vec::new();
        self.collect_windows(&mut ids);
        ids
    }
}

/// Default logical height of a single tab/stack title bar row in pixels.
pub const DEFAULT_TAB_BAR_HEIGHT: f32 = 26.0;

/// Space that a layout leaves between and above containers.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spacing {
    pub inner_gap: f32,
    /// Height of one title bar of tabbed and stacked containers (`0.0` for none).
    pub tab_bar_height: f32,
    /// Hide the tab/stack title bar when a container holds only a single child (`hide_lone_tab`).
    pub hide_lone_tab: bool,
}

/// Compute `(total_bar_height, single_row_height)` reserved at the top of a container for its
/// tab/stack chrome. Shared by layout arrangement, scene projection, and IPC `deco_rect` so
/// geometry never drifts.
#[must_use]
pub fn tab_bar_metrics(
    layout: LayoutMode,
    child_count: usize,
    area: Rect,
    tab_bar_height: f32,
) -> (f32, f32) {
    tab_bar_metrics_ex(layout, child_count, area, tab_bar_height, false)
}

/// Like [`tab_bar_metrics`], with optional `hide_lone_tab` suppression for single-child
/// tabbed/stacked containers.
#[must_use]
pub fn tab_bar_metrics_ex(
    layout: LayoutMode,
    child_count: usize,
    area: Rect,
    tab_bar_height: f32,
    hide_lone_tab: bool,
) -> (f32, f32) {
    if child_count == 0
        || (hide_lone_tab && child_count <= 1)
        || tab_bar_height <= 0.0
        || area.h <= 1.0
        || area.w <= 1.0
    {
        return (0.0, 0.0);
    }
    match layout {
        LayoutMode::Tabbed => {
            let bar_h = tab_bar_height.min((area.h * 0.4).max(0.0));
            (bar_h, bar_h)
        }
        LayoutMode::Stacked => {
            let max_total = (area.h * 0.5).max(0.0);
            let row_h = tab_bar_height.min(max_total / (child_count as f32));
            (row_h * (child_count as f32), row_h)
        }
        LayoutMode::SplitH | LayoutMode::SplitV => (0.0, 0.0),
    }
}

/// Built-in pluggable workspace layout engines.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LayoutEngineKind {
    /// Default i3/Sway manual n-ary container tree (`SplitH | SplitV | Tabbed | Stacked`).
    #[default]
    ManualTree,
    /// Automatic master-stack layout (first leaf = master column, remainder stacked vertically).
    MasterStack,
}

impl LayoutEngineKind {
    /// Whether the engine places the tiled windows itself, in one flat order, instead of the
    /// manual tree doing it.
    #[must_use]
    pub const fn is_automatic(self) -> bool {
        !matches!(self, Self::ManualTree)
    }
}

/// What an engine sees of its workspace when it answers a command or a question.
#[derive(Debug, Clone, Copy)]
pub struct EngineView<'a> {
    pub workspace: &'a Workspace,
    /// The tiled windows (leaf containers under the workspace root), in tree pre-order.
    pub windows: &'a [NodeId],
    /// The focused container, if it is a tiled window of this workspace.
    pub focused: Option<NodeId>,
    pub containers: &'a BTreeMap<NodeId, Container>,
}

impl EngineView<'_> {
    /// The window that `id` is, or `None` when it is not a window.
    #[must_use]
    pub fn window_of(&self, id: NodeId) -> Option<WindowId> {
        self.containers
            .get(&id)
            .and_then(Container::as_leaf)
            .map(|m| m.window)
    }

    /// The tiled window before or after `id` in the flat order.
    #[must_use]
    pub fn flat_neighbour(&self, id: NodeId, forward: bool) -> Option<NodeId> {
        let at = self.windows.iter().position(|n| *n == id)?;
        if forward {
            self.windows.get(at + 1).copied()
        } else {
            self.windows.get(at.checked_sub(1)?).copied()
        }
    }
}

/// Where `focus <direction>` goes from a tiled window, as an engine sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusStep {
    /// To this window.
    To(NodeId),
    /// Out of the workspace: the WM goes on to the next output, as at the edge of a tree.
    Edge,
    /// The engine has no opinion: walk the manual tree.
    Tree,
}

/// What `move <direction>` does to a tiled window, as an engine sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveStep {
    /// Trade places in the tree with this window.
    Swap(NodeId),
    /// The engine changed its own order; nothing in the tree moves.
    Moved,
    /// Out of the workspace, to the next output.
    Edge,
    /// Move it in the manual tree.
    Tree,
}

/// What `resize` does to a tiled window, as an engine sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeStep {
    /// The engine changed its sizes; the workspace is laid out again.
    Done,
    /// Resize it in the manual tree.
    Tree,
    /// Not possible here, with the message for the user.
    Refused(&'static str),
}

/// A pluggable per-workspace layout strategy, with its own state.
///
/// The state is a value in [`Workspace::engine_state`], so it is part of undo history and of the
/// session that a live switch hands over. Windows always stay leaves of the workspace's tree, so
/// everything that is not layout (IPC, marks, kill, criteria, focus history) works the same for
/// every engine. An engine only decides where the tiled ones go, and how focus, move and resize
/// go between them. Floating windows are never the engine's.
pub trait LayoutEngine {
    fn name(&self) -> &'static str;

    /// Set the `rect` of the workspace root and of every tiled container in it. The engine may
    /// update its own state from what it finds (windows that came or went).
    fn arrange(
        &mut self,
        workspace: &Workspace,
        area: Rect,
        spacing: Spacing,
        containers: &mut BTreeMap<NodeId, Container>,
    );

    /// `focus <dir>` from the tiled window `from`.
    fn focus(&self, _view: &EngineView<'_>, _from: NodeId, _dir: Direction) -> FocusStep {
        FocusStep::Tree
    }

    /// `move <dir>` of the tiled window `id`.
    fn move_window(&mut self, _view: &EngineView<'_>, _id: NodeId, _dir: Direction) -> MoveStep {
        MoveStep::Tree
    }

    /// `resize grow|shrink <edge> <ppt>` of the tiled window `id`. `ppt` is negative to shrink.
    fn resize(
        &mut self,
        _view: &EngineView<'_>,
        _id: NodeId,
        _edge: ResizeEdge,
        _ppt: f32,
    ) -> ResizeStep {
        ResizeStep::Tree
    }

    /// The tiled window `focused` got the focus.
    fn focus_changed(&mut self, _view: &EngineView<'_>, _focused: NodeId) {}
}

/// The state of every engine of one workspace. Each engine keeps its own, so switching to another
/// engine and back finds things as they were.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EngineState {
    #[serde(skip)]
    manual: ManualTreeLayout,
    #[serde(skip_serializing_if = "MasterStackLayout::is_default")]
    pub master_stack: MasterStackLayout,
}

impl EngineState {
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    #[must_use]
    pub fn engine(&self, kind: LayoutEngineKind) -> &dyn LayoutEngine {
        match kind {
            LayoutEngineKind::ManualTree => &self.manual,
            LayoutEngineKind::MasterStack => &self.master_stack,
        }
    }

    pub fn engine_mut(&mut self, kind: LayoutEngineKind) -> &mut dyn LayoutEngine {
        match kind {
            LayoutEngineKind::ManualTree => &mut self.manual,
            LayoutEngineKind::MasterStack => &mut self.master_stack,
        }
    }
}

/// Default i3/Sway recursive n-ary container tree layout. The tree is all of its state.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ManualTreeLayout;

impl LayoutEngine for ManualTreeLayout {
    fn name(&self) -> &'static str {
        "manual-tree"
    }

    fn arrange(
        &mut self,
        workspace: &Workspace,
        area: Rect,
        spacing: Spacing,
        containers: &mut BTreeMap<NodeId, Container>,
    ) {
        layout_subtree(workspace.root, area, spacing, containers);
    }
}

/// Lay out `node_id` and everything below it inside `area`.
pub(crate) fn layout_subtree(
    node_id: NodeId,
    area: Rect,
    spacing: Spacing,
    containers: &mut BTreeMap<NodeId, Container>,
) {
    let Some((layout, children)) = containers.get_mut(&node_id).and_then(|c| {
        c.rect = area;
        match &c.kind {
            ContainerKind::Branch { layout, children } => Some((*layout, children.clone())),
            ContainerKind::Leaf(_) => None,
        }
    }) else {
        return;
    };

    if children.is_empty() {
        return;
    }

    let horizontal = match layout {
        LayoutMode::Tabbed | LayoutMode::Stacked => {
            let (bar_h, _) = tab_bar_metrics_ex(
                layout,
                children.len(),
                area,
                spacing.tab_bar_height,
                spacing.hide_lone_tab,
            );
            let content_area = Rect::new(area.x, area.y + bar_h, area.w, (area.h - bar_h).max(0.0));
            for child_id in children {
                layout_subtree(child_id, content_area, spacing, containers);
            }
            return;
        }
        LayoutMode::SplitH => true,
        LayoutMode::SplitV => false,
    };

    let fractions = normalize_fractions(&children, horizontal, containers);
    let gaps = spacing.inner_gap * (children.len() - 1) as f32;
    let (start, length, end) = if horizontal {
        (area.x, area.w, area.right())
    } else {
        (area.y, area.h, area.bottom())
    };
    let usable = (length - gaps).max(0.0);
    let mut cursor = start;
    for (idx, (&child_id, fraction)) in children.iter().zip(fractions).enumerate() {
        // The last child takes what is left, so rounding never leaves a gap at the edge.
        let extent = if idx + 1 == children.len() {
            (end - cursor).max(0.0)
        } else {
            usable * fraction
        };
        let rect = if horizontal {
            Rect::new(cursor, area.y, extent, area.h)
        } else {
            Rect::new(area.x, cursor, area.w, extent)
        };
        layout_subtree(child_id, rect, spacing, containers);
        cursor += extent + spacing.inner_gap;
    }
}

/// Make the children's fractions along one axis positive and sum to 1, like Sway: a child without
/// a size yet gets the average of its siblings.
fn normalize_fractions(
    children: &[NodeId],
    horizontal: bool,
    containers: &mut BTreeMap<NodeId, Container>,
) -> Vec<f32> {
    let current: Vec<f32> = children
        .iter()
        .map(|id| {
            containers.get(id).map_or(0.0, |c| {
                let f = if horizontal {
                    c.width_fraction
                } else {
                    c.height_fraction
                };
                if f.is_finite() { f.max(0.0) } else { 0.0 }
            })
        })
        .collect();
    let sized = current.iter().filter(|f| **f > 0.0).count();
    let average = if sized == 0 {
        1.0
    } else {
        current.iter().sum::<f32>() / sized as f32
    };
    let filled: Vec<f32> = current
        .iter()
        .map(|&f| if f > 0.0 { f } else { average })
        .collect();
    let total: f32 = filled.iter().sum();
    // Already normalized: keep the exact values, so laying out twice changes nothing.
    if sized == children.len() && (total - 1.0).abs() < 1e-5 {
        return current;
    }
    let normalized: Vec<f32> = filled.iter().map(|f| f / total).collect();
    for (id, &f) in children.iter().zip(&normalized) {
        if let Some(c) = containers.get_mut(id) {
            if horizontal {
                c.width_fraction = f;
            } else {
                c.height_fraction = f;
            }
        }
    }
    normalized
}

/// Master column on the left, stack column on the right.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MasterStackLayout {
    pub master_ratio: f32,
}

impl Default for MasterStackLayout {
    fn default() -> Self {
        Self { master_ratio: 0.55 }
    }
}

impl MasterStackLayout {
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

impl LayoutEngine for MasterStackLayout {
    fn name(&self) -> &'static str {
        "master-stack"
    }

    fn arrange(
        &mut self,
        workspace: &Workspace,
        area: Rect,
        spacing: Spacing,
        containers: &mut BTreeMap<NodeId, Container>,
    ) {
        let gap = spacing.inner_gap;
        if let Some(root) = containers.get_mut(&workspace.root) {
            root.rect = area;
        }
        let mut leaves = Vec::new();
        collect_leaves(workspace.root, containers, &mut leaves);

        match leaves.len() {
            0 => {}
            1 => {
                if let Some(leaf) = containers.get_mut(&leaves[0]) {
                    leaf.rect = area;
                }
            }
            n => {
                let ratio = self.master_ratio.clamp(0.2, 0.8);
                let usable_w = (area.w - gap).max(0.0);
                let master_w = usable_w * ratio;
                let stack_w = (usable_w - master_w).max(0.0);
                if let Some(master) = containers.get_mut(&leaves[0]) {
                    master.rect = Rect::new(area.x, area.y, master_w, area.h);
                }
                let stack_count = n - 1;
                let stack_x = area.x + master_w + gap;
                let total_gap_y = gap * (stack_count.saturating_sub(1) as f32);
                let usable_h = (area.h - total_gap_y).max(0.0);
                let cell_h = usable_h / (stack_count as f32);
                let mut cursor_y = area.y;
                for (i, leaf_id) in leaves[1..].iter().enumerate() {
                    let h = if i + 1 == stack_count {
                        (area.bottom() - cursor_y).max(0.0)
                    } else {
                        cell_h
                    };
                    if let Some(leaf) = containers.get_mut(leaf_id) {
                        leaf.rect = Rect::new(stack_x, cursor_y, stack_w, h);
                    }
                    cursor_y += h + gap;
                }
            }
        }
    }

    fn focus(&self, view: &EngineView<'_>, from: NodeId, dir: Direction) -> FocusStep {
        view.flat_neighbour(from, dir.is_forward())
            .map_or(FocusStep::Edge, FocusStep::To)
    }

    fn move_window(&mut self, view: &EngineView<'_>, id: NodeId, dir: Direction) -> MoveStep {
        view.flat_neighbour(id, dir.is_forward())
            .map_or(MoveStep::Edge, MoveStep::Swap)
    }

    fn resize(
        &mut self,
        _view: &EngineView<'_>,
        _id: NodeId,
        _edge: ResizeEdge,
        _ppt: f32,
    ) -> ResizeStep {
        ResizeStep::Refused("The master-stack layout sets the sizes of its windows")
    }
}

fn collect_leaves(
    node_id: NodeId,
    containers: &BTreeMap<NodeId, Container>,
    out: &mut Vec<NodeId>,
) {
    let Some(node) = containers.get(&node_id) else {
        return;
    };
    match &node.kind {
        ContainerKind::Leaf(_) => out.push(node_id),
        ContainerKind::Branch { children, .. } => {
            for &child in children {
                collect_leaves(child, containers, out);
            }
        }
    }
}

fn arrange_floating(
    workspace: &Workspace,
    spacing: Spacing,
    containers: &mut BTreeMap<NodeId, Container>,
) {
    for &id in &workspace.floating {
        if let Some(rect) = containers.get(&id).map(|c| c.floating_rect) {
            layout_subtree(id, rect, spacing, containers);
        }
    }
}

/// Lay out a workspace with its engine, then its floating containers.
pub fn arrange_workspace(
    workspace: &mut Workspace,
    area: Rect,
    spacing: Spacing,
    containers: &mut BTreeMap<NodeId, Container>,
) {
    let kind = workspace.layout_engine;
    let mut state = std::mem::take(&mut workspace.engine_state);
    state
        .engine_mut(kind)
        .arrange(workspace, area, spacing, containers);
    workspace.engine_state = state;
    arrange_floating(workspace, spacing, containers);
}
