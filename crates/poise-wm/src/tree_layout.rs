//! How the manual tree lays its containers out: sway's splits, tabs and stacks.

use std::collections::BTreeMap;

use poise_math::Rect;

use crate::id::NodeId;
use crate::tree::{Container, ContainerKind, LayoutMode, Workspace};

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
/// geometry never drifts. With `hide_lone_tab` a container of one child has none.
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

pub(crate) fn arrange_floating(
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

/// Give every container below `id` that holds others the rect around them, and return the one
/// around the children of `id`. A flat layout places windows only; without this, a group
/// keeps the rect it had in the tree or while it floated.
pub(crate) fn enclose_children(id: NodeId, containers: &mut BTreeMap<NodeId, Container>) -> Rect {
    let children = containers
        .get(&id)
        .map_or_else(Vec::new, |c| c.children().to_vec());
    let mut around = Rect::ZERO;
    for child in children {
        let is_leaf = containers.get(&child).is_none_or(Container::is_leaf);
        if !is_leaf {
            let rect = enclose_children(child, containers);
            if let Some(c) = containers.get_mut(&child) {
                c.rect = rect;
            }
        }
        around = around.union(containers.get(&child).map_or(Rect::ZERO, |c| c.rect));
    }
    around
}
