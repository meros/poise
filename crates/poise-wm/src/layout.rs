use std::collections::BTreeMap;

use poise_math::Rect;
use serde::{Deserialize, Serialize};

use crate::id::{NodeId, WindowId, WorkspaceId};
use crate::tree::{Container, ContainerKind, LayoutMode, Workspace};

/// Default logical height of a single tab/stack title bar row in pixels.
pub const DEFAULT_TAB_BAR_HEIGHT: f32 = 26.0;

/// One clickable tab or stacked title-bar slot inside a `Tabbed` or `Stacked` container.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TabSlotLayout {
    pub container_id: NodeId,
    pub child_id: NodeId,
    pub target_window: Option<WindowId>,
    pub is_leaf: bool,
    pub rect: Rect,
    pub title: String,
    pub app_id: String,
    pub index: usize,
    pub is_active: bool,
    pub is_focused: bool,
}

/// Computed tab/stack header bar chrome for one visible `Tabbed` or `Stacked` branch container.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TabBarLayout {
    pub container_id: NodeId,
    pub workspace_id: WorkspaceId,
    pub layout: LayoutMode,
    pub bar_rect: Rect,
    pub tabs: Vec<TabSlotLayout>,
    pub is_focused_container: bool,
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
    if child_count == 0 || tab_bar_height <= 0.0 || area.h <= 1.0 || area.w <= 1.0 {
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

/// Pluggable per-workspace layout strategy.
pub trait LayoutEngine {
    fn name(&self) -> &'static str;

    fn arrange(
        &self,
        workspace: &Workspace,
        area: Rect,
        inner_gap: f32,
        containers: &mut BTreeMap<NodeId, Container>,
    );
}

/// Default i3/Sway recursive n-ary container tree layout.
#[derive(Debug, Clone, Copy)]
pub struct ManualTreeLayout {
    pub tab_bar_height: f32,
}

impl Default for ManualTreeLayout {
    fn default() -> Self {
        Self {
            tab_bar_height: DEFAULT_TAB_BAR_HEIGHT,
        }
    }
}

impl LayoutEngine for ManualTreeLayout {
    fn name(&self) -> &'static str {
        "manual-tree"
    }

    fn arrange(
        &self,
        workspace: &Workspace,
        area: Rect,
        inner_gap: f32,
        containers: &mut BTreeMap<NodeId, Container>,
    ) {
        layout_subtree(
            workspace.root,
            area,
            inner_gap.max(0.0),
            self.tab_bar_height.max(0.0),
            containers,
        );
        arrange_floating(workspace, containers);
    }
}

fn layout_subtree(
    node_id: NodeId,
    area: Rect,
    inner_gap: f32,
    tab_bar_height: f32,
    containers: &mut BTreeMap<NodeId, Container>,
) {
    let Some((layout, children)) = containers.get_mut(&node_id).and_then(|c| {
        c.rect = area;
        match &c.kind {
            ContainerKind::Branch {
                layout, children, ..
            } => Some((*layout, children.clone())),
            ContainerKind::Leaf(_) => None,
        }
    }) else {
        return;
    };

    if children.is_empty() {
        return;
    }

    match layout {
        LayoutMode::Tabbed | LayoutMode::Stacked => {
            let (bar_h, _) = tab_bar_metrics(layout, children.len(), area, tab_bar_height);
            let content_area = Rect::new(area.x, area.y + bar_h, area.w, (area.h - bar_h).max(0.0));
            for child_id in children {
                layout_subtree(
                    child_id,
                    content_area,
                    inner_gap,
                    tab_bar_height,
                    containers,
                );
            }
        }
        LayoutMode::SplitH => {
            let count = children.len();
            let total_gap = inner_gap * (count.saturating_sub(1) as f32);
            let usable_w = (area.w - total_gap).max(0.0);
            let total_weight: f32 = children
                .iter()
                .map(|id| containers.get(id).map_or(1.0, |c| c.weight.max(0.01)))
                .sum();
            let mut cursor_x = area.x;
            for (idx, child_id) in children.iter().enumerate() {
                let weight = containers.get(child_id).map_or(1.0, |c| c.weight.max(0.01));
                let child_w = if idx + 1 == count {
                    (area.right() - cursor_x).max(0.0)
                } else if total_weight > 0.0 {
                    usable_w * (weight / total_weight)
                } else {
                    usable_w / (count as f32)
                };
                let child_rect = Rect::new(cursor_x, area.y, child_w, area.h);
                layout_subtree(*child_id, child_rect, inner_gap, tab_bar_height, containers);
                cursor_x += child_w + inner_gap;
            }
        }
        LayoutMode::SplitV => {
            let count = children.len();
            let total_gap = inner_gap * (count.saturating_sub(1) as f32);
            let usable_h = (area.h - total_gap).max(0.0);
            let total_weight: f32 = children
                .iter()
                .map(|id| containers.get(id).map_or(1.0, |c| c.weight.max(0.01)))
                .sum();
            let mut cursor_y = area.y;
            for (idx, child_id) in children.iter().enumerate() {
                let weight = containers.get(child_id).map_or(1.0, |c| c.weight.max(0.01));
                let child_h = if idx + 1 == count {
                    (area.bottom() - cursor_y).max(0.0)
                } else if total_weight > 0.0 {
                    usable_h * (weight / total_weight)
                } else {
                    usable_h / (count as f32)
                };
                let child_rect = Rect::new(area.x, cursor_y, area.w, child_h);
                layout_subtree(*child_id, child_rect, inner_gap, tab_bar_height, containers);
                cursor_y += child_h + inner_gap;
            }
        }
    }
}

/// Alternative pluggable engine: master column on the left, stack column on the right.
#[derive(Debug, Clone, Copy)]
pub struct MasterStackLayout {
    pub master_ratio: f32,
}

impl Default for MasterStackLayout {
    fn default() -> Self {
        Self { master_ratio: 0.55 }
    }
}

impl LayoutEngine for MasterStackLayout {
    fn name(&self) -> &'static str {
        "master-stack"
    }

    fn arrange(
        &self,
        workspace: &Workspace,
        area: Rect,
        inner_gap: f32,
        containers: &mut BTreeMap<NodeId, Container>,
    ) {
        let gap = inner_gap.max(0.0);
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
        arrange_floating(workspace, containers);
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

fn arrange_floating(workspace: &Workspace, containers: &mut BTreeMap<NodeId, Container>) {
    for &float_id in &workspace.floating {
        if let Some(container) = containers.get_mut(&float_id)
            && let ContainerKind::Leaf(meta) = &container.kind
        {
            container.rect = meta.floating_rect;
        }
    }
}

pub fn arrange_workspace(
    workspace: &Workspace,
    area: Rect,
    inner_gap: f32,
    containers: &mut BTreeMap<NodeId, Container>,
) {
    arrange_workspace_with_tab_bar(
        workspace,
        area,
        inner_gap,
        DEFAULT_TAB_BAR_HEIGHT,
        containers,
    );
}

pub fn arrange_workspace_with_tab_bar(
    workspace: &Workspace,
    area: Rect,
    inner_gap: f32,
    tab_bar_height: f32,
    containers: &mut BTreeMap<NodeId, Container>,
) {
    match workspace.layout_engine {
        LayoutEngineKind::ManualTree => {
            ManualTreeLayout { tab_bar_height }.arrange(workspace, area, inner_gap, containers);
        }
        LayoutEngineKind::MasterStack => {
            MasterStackLayout::default().arrange(workspace, area, inner_gap, containers);
        }
    }
}
