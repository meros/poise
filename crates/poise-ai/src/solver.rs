//! Deterministic constraint-based spatial layout solver for Poise (Plane 1).
//!
//! Pure Rust with zero Wayland, Smithay, OS, or GPU dependencies.
//!
//! Given workspace bounds, inner gap, and a set of [`PaneConstraint`] declarations
//! (roles, weights, optional min widths/heights, preferred aspect ratios, and pinned edges),
//! [`solve_spatial_constraints`] computes a deterministic, non-overlapping, in-bounds
//! recursive container tree (`SplitH` / `SplitV`) and exact per-window placements that
//! materialize cleanly into [`crate::WmState`].

use std::collections::BTreeSet;

use poise_math::Rect;
use poise_wm::{
    LayoutDiff, LayoutMode, LayoutTreeNode, TransactionOutcome, WindowId, WmCommand, WmState,
};
use serde::{Deserialize, Serialize};

/// Semantic importance role of a window pane within a spatial layout.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum PaneRole {
    Primary,
    #[default]
    Secondary,
    Reference,
    Utility,
}

impl PaneRole {
    #[must_use]
    pub const fn sort_rank(self) -> u8 {
        match self {
            Self::Primary => 0,
            Self::Secondary => 1,
            Self::Reference => 2,
            Self::Utility => 3,
        }
    }

    #[must_use]
    pub const fn default_weight(self) -> f32 {
        match self {
            Self::Primary => 2.0,
            Self::Secondary => 1.0,
            Self::Reference => 0.75,
            Self::Utility => 0.5,
        }
    }

    #[must_use]
    pub const fn default_aspect(self) -> f32 {
        match self {
            Self::Primary => 1.45,
            Self::Secondary => 1.25,
            Self::Reference => 0.85,
            Self::Utility => 1.6,
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "primary" | "main" | "master" => Some(Self::Primary),
            "secondary" | "side" | "stack" => Some(Self::Secondary),
            "reference" | "ref" | "docs" => Some(Self::Reference),
            "utility" | "util" | "tool" | "logs" | "terminal" => Some(Self::Utility),
            _ => None,
        }
    }
}

/// Optional workspace edge to pin a reference or utility pane against.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PinnedEdge {
    Left,
    Right,
    Top,
    Bottom,
}

impl PinnedEdge {
    #[must_use]
    pub const fn sort_rank(self) -> u8 {
        match self {
            Self::Left => 0,
            Self::Right => 1,
            Self::Top => 2,
            Self::Bottom => 3,
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "left" | "l" => Some(Self::Left),
            "right" | "r" => Some(Self::Right),
            "top" | "t" => Some(Self::Top),
            "bottom" | "b" => Some(Self::Bottom),
            _ => None,
        }
    }
}

const fn default_pane_weight() -> f32 {
    1.0
}

/// Declarative spatial layout constraint for one managed window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaneConstraint {
    pub window_id: WindowId,
    #[serde(default)]
    pub role: PaneRole,
    #[serde(default = "default_pane_weight")]
    pub weight: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_width: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_height: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_aspect: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_edge: Option<PinnedEdge>,
}

impl PaneConstraint {
    #[must_use]
    pub fn new(window_id: WindowId, role: PaneRole) -> Self {
        Self {
            window_id,
            role,
            weight: role.default_weight(),
            min_width: None,
            min_height: None,
            preferred_aspect: None,
            pinned_edge: None,
        }
    }

    fn sanitized_weight(&self) -> f32 {
        if self.weight.is_finite() && self.weight > 0.0 {
            self.weight.clamp(0.05, 1000.0)
        } else {
            self.role.default_weight()
        }
    }

    fn sanitized_min_w(&self) -> f32 {
        self.min_width
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(0.0)
    }

    fn sanitized_min_h(&self) -> f32 {
        self.min_height
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(0.0)
    }

    fn target_aspect(&self) -> f32 {
        self.preferred_aspect
            .filter(|v| v.is_finite() && *v > 0.0)
            .map_or_else(|| self.role.default_aspect(), |a| a.clamp(0.2, 5.0))
    }
}

/// Exact solved geometry for a single pane.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SolvedPane {
    pub window_id: WindowId,
    pub role: PaneRole,
    pub rect: Rect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_edge: Option<PinnedEdge>,
}

/// Recursive `SplitH`/`SplitV` container tree emitted by the solver, ready to materialize
/// directly into `WmState`'s i3/Sway manual container tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SolvedNode {
    Leaf {
        window_id: WindowId,
        weight: f32,
        rect: Rect,
    },
    Branch {
        layout: LayoutMode,
        weight: f32,
        rect: Rect,
        children: Vec<SolvedNode>,
    },
}

impl SolvedNode {
    #[must_use]
    pub const fn rect(&self) -> Rect {
        match self {
            Self::Leaf { rect, .. } | Self::Branch { rect, .. } => *rect,
        }
    }

    #[must_use]
    pub const fn weight(&self) -> f32 {
        match self {
            Self::Leaf { weight, .. } | Self::Branch { weight, .. } => *weight,
        }
    }

    fn set_weight(&mut self, new_weight: f32) {
        let w = new_weight.max(0.01);
        match self {
            Self::Leaf { weight, .. } | Self::Branch { weight, .. } => *weight = w,
        }
    }

    /// Convert this solved spatial node into a pure [`LayoutTreeNode`] for [`WmCommand::ApplyLayoutTree`].
    #[must_use]
    pub fn to_layout_tree(&self) -> LayoutTreeNode {
        match self {
            Self::Leaf {
                window_id, weight, ..
            } => LayoutTreeNode::Leaf {
                window_id: *window_id,
                weight: *weight,
            },
            Self::Branch {
                layout,
                weight,
                children,
                ..
            } => LayoutTreeNode::Branch {
                layout: *layout,
                weight: *weight,
                children: children.iter().map(Self::to_layout_tree).collect(),
            },
        }
    }
}

/// Complete deterministic result of [`solve_spatial_constraints`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SolvedLayout {
    pub bounds: Rect,
    pub gap: f32,
    pub placements: Vec<SolvedPane>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<SolvedNode>,
}

impl SolvedLayout {
    /// Look up the solved rectangle for a specific `WindowId`.
    #[must_use]
    pub fn rect_for(&self, window_id: WindowId) -> Option<Rect> {
        self.placements
            .iter()
            .find(|p| p.window_id == window_id)
            .map(|p| p.rect)
    }

    /// Convert this solved layout's tree into a pure [`LayoutTreeNode`].
    #[must_use]
    pub fn to_layout_tree(&self) -> Option<LayoutTreeNode> {
        self.root.as_ref().map(SolvedNode::to_layout_tree)
    }

    /// Build a pure [`WmCommand::ApplyLayoutTree`] applying this solved layout onto `workspace`.
    #[must_use]
    pub fn to_wm_command(&self, workspace: impl Into<String>) -> WmCommand {
        WmCommand::ApplyLayoutTree {
            workspace: workspace.into(),
            root: self.to_layout_tree(),
        }
    }
}

/// Evaluate a constraint-solved [`SolvedLayout`] on `workspace` without mutating live state.
#[must_use]
pub fn dry_run_solved_layout(wm: &WmState, workspace: &str, layout: &SolvedLayout) -> LayoutDiff {
    wm.dry_run_layout_tree(workspace, layout.to_layout_tree())
}

/// Apply a constraint-solved [`SolvedLayout`] onto `workspace` atomically with an undo checkpoint.
pub fn apply_solved_layout(
    wm: &mut WmState,
    workspace: &str,
    label: impl Into<String>,
    layout: &SolvedLayout,
) -> TransactionOutcome {
    wm.apply_layout_tree(workspace, label, layout.to_layout_tree())
}

/// Deterministically solve spatial layout constraints inside `bounds` with inner spacing `gap`.
///
/// Guarantees:
/// - **Strict containment:** every solved pane rect lies strictly inside `bounds`.
/// - **Zero pairwise overlaps:** no two pane rects share positive intersection area.
/// - **Permutation stability:** permuting `constraints` produces the exact same `SolvedLayout`.
/// - **Edge pinning & aspect-aware orientation:** pinned panes anchor to their requested edges,
///   unpinned panes choose `SplitH` vs `SplitV` to minimize min-size violation and aspect-ratio
///   distortion while honoring primary/secondary weights.
#[must_use]
pub fn solve_spatial_constraints(
    bounds: Rect,
    gap: f32,
    constraints: &[PaneConstraint],
) -> SolvedLayout {
    let bounds = Rect::new(
        if bounds.x.is_finite() { bounds.x } else { 0.0 },
        if bounds.y.is_finite() { bounds.y } else { 0.0 },
        if bounds.w.is_finite() {
            bounds.w.max(0.0)
        } else {
            0.0
        },
        if bounds.h.is_finite() {
            bounds.h.max(0.0)
        } else {
            0.0
        },
    );
    let gap = if gap.is_finite() { gap.max(0.0) } else { 0.0 };

    // Canonicalize order so output is 100% invariant to input permutations, and deduplicate by WindowId.
    let mut canonical: Vec<PaneConstraint> = constraints.to_vec();
    canonical.sort_by_key(|c| {
        (
            c.pinned_edge.map_or(4, PinnedEdge::sort_rank),
            c.role.sort_rank(),
            c.window_id.raw(),
        )
    });
    let mut seen = BTreeSet::new();
    canonical.retain(|c| seen.insert(c.window_id));

    if canonical.is_empty() {
        return SolvedLayout {
            bounds,
            gap,
            placements: Vec::new(),
            root: None,
        };
    }

    if canonical.len() == 1 {
        let pane = &canonical[0];
        let root = SolvedNode::Leaf {
            window_id: pane.window_id,
            weight: 1.0,
            rect: bounds,
        };
        return SolvedLayout {
            bounds,
            gap,
            placements: vec![SolvedPane {
                window_id: pane.window_id,
                role: pane.role,
                rect: bounds,
                pinned_edge: pane.pinned_edge,
            }],
            root: Some(root),
        };
    }

    // Partition edge-pinned panes in canonical order (Left, Right, Top, Bottom) vs unpinned panes.
    let mut left_pinned = Vec::new();
    let mut right_pinned = Vec::new();
    let mut top_pinned = Vec::new();
    let mut bottom_pinned = Vec::new();
    let mut unpinned = Vec::new();

    for c in canonical {
        match c.pinned_edge {
            Some(PinnedEdge::Left) => left_pinned.push(c),
            Some(PinnedEdge::Right) => right_pinned.push(c),
            Some(PinnedEdge::Top) => top_pinned.push(c),
            Some(PinnedEdge::Bottom) => bottom_pinned.push(c),
            None => unpinned.push(c),
        }
    }

    let mut edge_groups: Vec<(PinnedEdge, Vec<PaneConstraint>)> = Vec::new();
    if !left_pinned.is_empty() {
        edge_groups.push((PinnedEdge::Left, left_pinned));
    }
    if !right_pinned.is_empty() {
        edge_groups.push((PinnedEdge::Right, right_pinned));
    }
    if !top_pinned.is_empty() {
        edge_groups.push((PinnedEdge::Top, top_pinned));
    }
    if !bottom_pinned.is_empty() {
        edge_groups.push((PinnedEdge::Bottom, bottom_pinned));
    }

    let root = solve_with_pinned_edges(bounds, gap, &edge_groups, &unpinned);

    let mut placements = Vec::new();
    let meta_map: std::collections::BTreeMap<WindowId, &PaneConstraint> =
        constraints.iter().map(|c| (c.window_id, c)).collect();
    collect_placements(&root, &meta_map, &mut placements);
    placements.sort_by_key(|p| p.window_id.raw());

    SolvedLayout {
        bounds,
        gap,
        placements,
        root: Some(root),
    }
}

fn collect_placements(
    node: &SolvedNode,
    meta: &std::collections::BTreeMap<WindowId, &PaneConstraint>,
    out: &mut Vec<SolvedPane>,
) {
    match node {
        SolvedNode::Leaf {
            window_id, rect, ..
        } => {
            let (role, pinned_edge) = meta
                .get(window_id)
                .map_or((PaneRole::Secondary, None), |c| (c.role, c.pinned_edge));
            out.push(SolvedPane {
                window_id: *window_id,
                role,
                rect: *rect,
                pinned_edge,
            });
        }
        SolvedNode::Branch { children, .. } => {
            for child in children {
                collect_placements(child, meta, out);
            }
        }
    }
}

fn group_total_weight(panes: &[PaneConstraint]) -> f32 {
    panes
        .iter()
        .map(PaneConstraint::sanitized_weight)
        .sum::<f32>()
        .max(0.05)
}

fn group_min_width_for_strip(panes: &[PaneConstraint], layout: LayoutMode, gap: f32) -> f32 {
    if panes.is_empty() {
        return 0.0;
    }
    match layout {
        LayoutMode::SplitH => {
            let sum: f32 = panes.iter().map(PaneConstraint::sanitized_min_w).sum();
            if sum > 0.0 {
                sum + gap * (panes.len().saturating_sub(1) as f32)
            } else {
                0.0
            }
        }
        _ => panes
            .iter()
            .map(PaneConstraint::sanitized_min_w)
            .fold(0.0_f32, f32::max),
    }
}

fn group_min_height_for_strip(panes: &[PaneConstraint], layout: LayoutMode, gap: f32) -> f32 {
    if panes.is_empty() {
        return 0.0;
    }
    match layout {
        LayoutMode::SplitV => {
            let sum: f32 = panes.iter().map(PaneConstraint::sanitized_min_h).sum();
            if sum > 0.0 {
                sum + gap * (panes.len().saturating_sub(1) as f32)
            } else {
                0.0
            }
        }
        _ => panes
            .iter()
            .map(PaneConstraint::sanitized_min_h)
            .fold(0.0_f32, f32::max),
    }
}

fn remaining_min_span(
    remaining_edges: &[(PinnedEdge, Vec<PaneConstraint>)],
    unpinned: &[PaneConstraint],
    horizontal: bool,
) -> f32 {
    let mut min_span = 0.0_f32;
    for (_, panes) in remaining_edges {
        let m = if horizontal {
            panes
                .iter()
                .map(PaneConstraint::sanitized_min_w)
                .fold(0.0_f32, f32::max)
        } else {
            panes
                .iter()
                .map(PaneConstraint::sanitized_min_h)
                .fold(0.0_f32, f32::max)
        };
        min_span = min_span.max(m);
    }
    if !unpinned.is_empty() {
        let u = if horizontal {
            unpinned
                .iter()
                .map(PaneConstraint::sanitized_min_w)
                .fold(0.0_f32, f32::max)
        } else {
            unpinned
                .iter()
                .map(PaneConstraint::sanitized_min_h)
                .fold(0.0_f32, f32::max)
        };
        min_span = min_span.max(u);
    }
    min_span
}

fn solve_with_pinned_edges(
    area: Rect,
    gap: f32,
    edge_groups: &[(PinnedEdge, Vec<PaneConstraint>)],
    unpinned: &[PaneConstraint],
) -> SolvedNode {
    let Some(((edge, strip_panes), rest_edges)) = edge_groups.split_first() else {
        return solve_unpinned(area, gap, unpinned);
    };

    let has_rest = !rest_edges.is_empty() || !unpinned.is_empty();
    let strip_inner_layout = match edge {
        PinnedEdge::Left | PinnedEdge::Right => LayoutMode::SplitV,
        PinnedEdge::Top | PinnedEdge::Bottom => LayoutMode::SplitH,
    };

    if !has_rest {
        return layout_strip(area, gap, strip_panes, strip_inner_layout);
    }

    let strip_weight = group_total_weight(strip_panes);
    let rest_weight: f32 = rest_edges
        .iter()
        .map(|(_, p)| group_total_weight(p))
        .sum::<f32>()
        + if unpinned.is_empty() {
            0.0
        } else {
            group_total_weight(unpinned)
        };

    let has_primary = strip_panes.iter().any(|p| p.role == PaneRole::Primary);
    let max_ratio = if has_primary { 0.65 } else { 0.45 };
    let base_ratio = (strip_weight / (strip_weight + rest_weight)).clamp(0.16, max_ratio);

    match edge {
        PinnedEdge::Left | PinnedEdge::Right => {
            let strip_min = group_min_width_for_strip(strip_panes, strip_inner_layout, gap);
            let rest_min = remaining_min_span(rest_edges, unpinned, true);

            // Aspect-ratio hint for a single pinned pane when `preferred_aspect` is explicit.
            let aspect_ratio_weight = if strip_panes.len() == 1
                && let Some(pa) = strip_panes[0].preferred_aspect
                && pa.is_finite()
                && pa > 0.0
                && area.w > 1.0
                && area.h > 1.0
            {
                let ideal_w =
                    (area.h * pa.clamp(0.2, 5.0)).clamp(area.w * 0.16, area.w * max_ratio);
                (ideal_w / area.w).clamp(0.16, max_ratio)
            } else {
                base_ratio
            };

            let desired_strip_w = aspect_ratio_weight;
            let desired_rest_w = (1.0 - aspect_ratio_weight).max(0.05);

            let (spans, _eff_gap) = match edge {
                PinnedEdge::Left => allocate_1d_intervals(
                    area.x,
                    area.w,
                    gap,
                    &[desired_strip_w, desired_rest_w],
                    &[strip_min, rest_min],
                ),
                PinnedEdge::Right => allocate_1d_intervals(
                    area.x,
                    area.w,
                    gap,
                    &[desired_rest_w, desired_strip_w],
                    &[rest_min, strip_min],
                ),
                _ => unreachable!(),
            };

            let (strip_rect, rest_rect) = match edge {
                PinnedEdge::Left => (
                    Rect::new(spans[0].0, area.y, spans[0].1, area.h),
                    Rect::new(spans[1].0, area.y, spans[1].1, area.h),
                ),
                PinnedEdge::Right => (
                    Rect::new(spans[1].0, area.y, spans[1].1, area.h),
                    Rect::new(spans[0].0, area.y, spans[0].1, area.h),
                ),
                _ => unreachable!(),
            };

            let mut strip_node = layout_strip(strip_rect, gap, strip_panes, strip_inner_layout);
            let mut rest_node = solve_with_pinned_edges(rest_rect, gap, rest_edges, unpinned);
            strip_node.set_weight(strip_rect.w.max(0.01));
            rest_node.set_weight(rest_rect.w.max(0.01));

            let children = match edge {
                PinnedEdge::Left => vec![strip_node, rest_node],
                PinnedEdge::Right => vec![rest_node, strip_node],
                _ => unreachable!(),
            };
            SolvedNode::Branch {
                layout: LayoutMode::SplitH,
                weight: 1.0,
                rect: area,
                children,
            }
        }
        PinnedEdge::Top | PinnedEdge::Bottom => {
            let strip_min = group_min_height_for_strip(strip_panes, strip_inner_layout, gap);
            let rest_min = remaining_min_span(rest_edges, unpinned, false);

            let aspect_ratio_weight = if strip_panes.len() == 1
                && let Some(pa) = strip_panes[0].preferred_aspect
                && pa.is_finite()
                && pa > 0.0
                && area.w > 1.0
                && area.h > 1.0
            {
                let ideal_h =
                    (area.w / pa.clamp(0.2, 5.0)).clamp(area.h * 0.16, area.h * max_ratio);
                (ideal_h / area.h).clamp(0.16, max_ratio)
            } else {
                base_ratio
            };

            let desired_strip_h = aspect_ratio_weight;
            let desired_rest_h = (1.0 - aspect_ratio_weight).max(0.05);

            let (spans, _eff_gap) = match edge {
                PinnedEdge::Top => allocate_1d_intervals(
                    area.y,
                    area.h,
                    gap,
                    &[desired_strip_h, desired_rest_h],
                    &[strip_min, rest_min],
                ),
                PinnedEdge::Bottom => allocate_1d_intervals(
                    area.y,
                    area.h,
                    gap,
                    &[desired_rest_h, desired_strip_h],
                    &[rest_min, strip_min],
                ),
                _ => unreachable!(),
            };

            let (strip_rect, rest_rect) = match edge {
                PinnedEdge::Top => (
                    Rect::new(area.x, spans[0].0, area.w, spans[0].1),
                    Rect::new(area.x, spans[1].0, area.w, spans[1].1),
                ),
                PinnedEdge::Bottom => (
                    Rect::new(area.x, spans[1].0, area.w, spans[1].1),
                    Rect::new(area.x, spans[0].0, area.w, spans[0].1),
                ),
                _ => unreachable!(),
            };

            let mut strip_node = layout_strip(strip_rect, gap, strip_panes, strip_inner_layout);
            let mut rest_node = solve_with_pinned_edges(rest_rect, gap, rest_edges, unpinned);
            strip_node.set_weight(strip_rect.h.max(0.01));
            rest_node.set_weight(rest_rect.h.max(0.01));

            let children = match edge {
                PinnedEdge::Top => vec![strip_node, rest_node],
                PinnedEdge::Bottom => vec![rest_node, strip_node],
                _ => unreachable!(),
            };
            SolvedNode::Branch {
                layout: LayoutMode::SplitV,
                weight: 1.0,
                rect: area,
                children,
            }
        }
    }
}

fn solve_unpinned(area: Rect, gap: f32, panes: &[PaneConstraint]) -> SolvedNode {
    debug_assert!(!panes.is_empty());
    if panes.len() == 1 {
        return SolvedNode::Leaf {
            window_id: panes[0].window_id,
            weight: 1.0,
            rect: area,
        };
    }

    // Separate Primary panes from non-Primary panes so Primary always occupies a coherent zone.
    let primaries: Vec<PaneConstraint> = panes
        .iter()
        .filter(|p| p.role == PaneRole::Primary)
        .cloned()
        .collect();
    let others: Vec<PaneConstraint> = panes
        .iter()
        .filter(|p| p.role != PaneRole::Primary)
        .cloned()
        .collect();

    if !primaries.is_empty() && !others.is_empty() {
        return solve_two_groups(area, gap, &primaries, &others);
    }

    solve_homogeneous_group(area, gap, panes)
}

fn solve_two_groups(
    area: Rect,
    gap: f32,
    first: &[PaneConstraint],
    second: &[PaneConstraint],
) -> SolvedNode {
    let w_first = group_total_weight(first);
    let w_second = group_total_weight(second);

    // Evaluate SplitH candidate
    let min_w_first = first
        .iter()
        .map(PaneConstraint::sanitized_min_w)
        .fold(0.0_f32, f32::max);
    let min_w_second = second
        .iter()
        .map(PaneConstraint::sanitized_min_w)
        .fold(0.0_f32, f32::max);
    let (h_spans, _) = allocate_1d_intervals(
        area.x,
        area.w,
        gap,
        &[w_first, w_second],
        &[min_w_first, min_w_second],
    );
    let h_left = Rect::new(h_spans[0].0, area.y, h_spans[0].1, area.h);
    let h_right = Rect::new(h_spans[1].0, area.y, h_spans[1].1, area.h);
    let mut h_first_node = solve_homogeneous_group(h_left, gap, first);
    let mut h_second_node = solve_homogeneous_group(h_right, gap, second);
    h_first_node.set_weight(h_left.w.max(0.01));
    h_second_node.set_weight(h_right.w.max(0.01));
    let cand_h = SolvedNode::Branch {
        layout: LayoutMode::SplitH,
        weight: 1.0,
        rect: area,
        children: vec![h_first_node, h_second_node],
    };

    // Evaluate SplitV candidate
    let min_h_first = first
        .iter()
        .map(PaneConstraint::sanitized_min_h)
        .fold(0.0_f32, f32::max);
    let min_h_second = second
        .iter()
        .map(PaneConstraint::sanitized_min_h)
        .fold(0.0_f32, f32::max);
    let (v_spans, _) = allocate_1d_intervals(
        area.y,
        area.h,
        gap,
        &[w_first, w_second],
        &[min_h_first, min_h_second],
    );
    let v_top = Rect::new(area.x, v_spans[0].0, area.w, v_spans[0].1);
    let v_bot = Rect::new(area.x, v_spans[1].0, area.w, v_spans[1].1);
    let mut v_first_node = solve_homogeneous_group(v_top, gap, first);
    let mut v_second_node = solve_homogeneous_group(v_bot, gap, second);
    v_first_node.set_weight(v_top.h.max(0.01));
    v_second_node.set_weight(v_bot.h.max(0.01));
    let cand_v = SolvedNode::Branch {
        layout: LayoutMode::SplitV,
        weight: 1.0,
        rect: area,
        children: vec![v_first_node, v_second_node],
    };

    let mut all = Vec::with_capacity(first.len() + second.len());
    all.extend_from_slice(first);
    all.extend_from_slice(second);
    pick_best_candidate(area, &all, vec![cand_h, cand_v])
}

fn solve_homogeneous_group(area: Rect, gap: f32, panes: &[PaneConstraint]) -> SolvedNode {
    debug_assert!(!panes.is_empty());
    if panes.len() == 1 {
        return SolvedNode::Leaf {
            window_id: panes[0].window_id,
            weight: 1.0,
            rect: area,
        };
    }

    let cand_h = layout_strip(area, gap, panes, LayoutMode::SplitH);
    let cand_v = layout_strip(area, gap, panes, LayoutMode::SplitV);

    if panes.len() == 2 {
        return pick_best_candidate(area, panes, vec![cand_h, cand_v]);
    }

    // For 3+ panes, also evaluate a balanced binary BSP split so tall/wide workspaces avoid
    // razor-thin strips.
    let split_idx = balanced_split_index(panes);
    let (left_panes, right_panes) = panes.split_at(split_idx);
    let bsp = solve_two_groups(area, gap, left_panes, right_panes);

    pick_best_candidate(area, panes, vec![cand_h, cand_v, bsp])
}

fn balanced_split_index(panes: &[PaneConstraint]) -> usize {
    let total = group_total_weight(panes);
    let half = total * 0.5;
    let mut acc = 0.0_f32;
    let mut best_idx = 1usize;
    let mut best_diff = f32::INFINITY;
    for (idx, p) in panes.iter().enumerate().take(panes.len() - 1) {
        acc += p.sanitized_weight();
        let diff = (acc - half).abs();
        if diff < best_diff {
            best_diff = diff;
            best_idx = idx + 1;
        }
    }
    best_idx.clamp(1, panes.len() - 1)
}

fn layout_strip(area: Rect, gap: f32, panes: &[PaneConstraint], layout: LayoutMode) -> SolvedNode {
    debug_assert!(!panes.is_empty());
    if panes.len() == 1 {
        return SolvedNode::Leaf {
            window_id: panes[0].window_id,
            weight: 1.0,
            rect: area,
        };
    }

    let weights: Vec<f32> = panes.iter().map(PaneConstraint::sanitized_weight).collect();
    match layout {
        LayoutMode::SplitH => {
            let mins: Vec<f32> = panes.iter().map(PaneConstraint::sanitized_min_w).collect();
            let (intervals, _) = allocate_1d_intervals(area.x, area.w, gap, &weights, &mins);
            let children: Vec<SolvedNode> = panes
                .iter()
                .zip(intervals)
                .map(|(p, (x, w))| SolvedNode::Leaf {
                    window_id: p.window_id,
                    weight: w.max(0.01),
                    rect: Rect::new(x, area.y, w, area.h),
                })
                .collect();
            SolvedNode::Branch {
                layout: LayoutMode::SplitH,
                weight: 1.0,
                rect: area,
                children,
            }
        }
        _ => {
            let mins: Vec<f32> = panes.iter().map(PaneConstraint::sanitized_min_h).collect();
            let (intervals, _) = allocate_1d_intervals(area.y, area.h, gap, &weights, &mins);
            let children: Vec<SolvedNode> = panes
                .iter()
                .zip(intervals)
                .map(|(p, (y, h))| SolvedNode::Leaf {
                    window_id: p.window_id,
                    weight: h.max(0.01),
                    rect: Rect::new(area.x, y, area.w, h),
                })
                .collect();
            SolvedNode::Branch {
                layout: LayoutMode::SplitV,
                weight: 1.0,
                rect: area,
                children,
            }
        }
    }
}

fn pick_best_candidate(
    area: Rect,
    panes: &[PaneConstraint],
    candidates: Vec<SolvedNode>,
) -> SolvedNode {
    let prefer_horizontal = area.w >= area.h;
    let mut best_score = f32::INFINITY;
    let mut best_node: Option<SolvedNode> = None;

    for (idx, cand) in candidates.into_iter().enumerate() {
        let mut score = evaluate_layout_cost(&cand, panes);
        // Tiny deterministic tie-breaker favoring SplitH on landscape, SplitV on portrait.
        let tie_bias = match (idx, prefer_horizontal) {
            (0, true) | (1, false) => 0.0,
            (0, false) | (1, true) => 1e-3,
            _ => 5e-4,
        };
        score += tie_bias;
        if best_node.is_none() || score < best_score {
            best_score = score;
            best_node = Some(cand);
        }
    }
    best_node.expect("at least one layout candidate")
}

fn evaluate_layout_cost(root: &SolvedNode, panes: &[PaneConstraint]) -> f32 {
    let mut leaf_rects = Vec::with_capacity(panes.len());
    collect_leaf_rects(root, &mut leaf_rects);

    let mut total_cost = 0.0_f32;
    for p in panes {
        let Some((_, rect)) = leaf_rects.iter().find(|(id, _)| *id == p.window_id) else {
            continue;
        };
        let min_w = p.sanitized_min_w();
        let min_h = p.sanitized_min_h();

        // Heavy penalty for violating explicit min_width / min_height constraints.
        if min_w > 0.0 && rect.w + 0.5 < min_w {
            total_cost += 12.0 * ((min_w - rect.w) / min_w.max(1.0));
        }
        if min_h > 0.0 && rect.h + 0.5 < min_h {
            total_cost += 12.0 * ((min_h - rect.h) / min_h.max(1.0));
        }

        // Aspect ratio distortion penalty in log-space (symmetric for too-wide vs too-tall).
        let target_aspect = p.target_aspect();
        let achieved_aspect = (rect.w.max(1.0)) / (rect.h.max(1.0));
        let aspect_err = (achieved_aspect / target_aspect).ln().abs();
        let aspect_weight = if p.preferred_aspect.is_some() {
            3.0
        } else {
            1.0
        };
        total_cost += aspect_weight * aspect_err;
    }
    total_cost
}

fn collect_leaf_rects(node: &SolvedNode, out: &mut Vec<(WindowId, Rect)>) {
    match node {
        SolvedNode::Leaf {
            window_id, rect, ..
        } => out.push((*window_id, *rect)),
        SolvedNode::Branch { children, .. } => {
            for child in children {
                collect_leaf_rects(child, out);
            }
        }
    }
}

/// Allocate `n` non-overlapping 1D intervals `(offset, length)` spanning `[start, start + total_span]`
/// with spacing `gap`, honoring proportional `weights` and `mins` via exact water-filling.
///
/// Guarantees:
/// - `intervals.len() == weights.len()`
/// - every interval has `length >= 0.0`, `offset >= start`, and `offset + length <= start + total_span`
/// - intervals are strictly ordered and non-overlapping (`offset[i] + length[i] <= offset[i+1]`).
fn allocate_1d_intervals(
    start: f32,
    total_span: f32,
    gap: f32,
    weights: &[f32],
    mins: &[f32],
) -> (Vec<(f32, f32)>, f32) {
    let n = weights.len();
    debug_assert_eq!(n, mins.len());
    if n == 0 {
        return (Vec::new(), 0.0);
    }
    let total_span = total_span.max(0.0);
    let end = start + total_span;
    if n == 1 {
        return (vec![(start, total_span)], 0.0);
    }

    let gap_slots = (n - 1) as f32;
    let total_gap = gap * gap_slots;
    // If requested gaps would consume the entire span, drop gaps to 0 so panes remain strictly
    // in-bounds and non-degenerate.
    let (effective_gap, usable) = if total_gap <= total_span {
        (gap, (total_span - total_gap).max(0.0))
    } else {
        (0.0, total_span)
    };

    let clean_weights: Vec<f32> = weights.iter().map(|w| w.max(0.01)).collect();
    let clean_mins: Vec<f32> = mins.iter().map(|m| m.max(0.0)).collect();
    let sum_mins: f32 = clean_mins.iter().sum();

    let mut sizes = vec![0.0_f32; n];
    if usable <= 0.0 {
        // Zero-width span: all intervals collapse cleanly to start.
    } else if sum_mins >= usable {
        if sum_mins > 0.0 {
            for i in 0..n {
                sizes[i] = usable * (clean_mins[i] / sum_mins);
            }
        }
    } else {
        // Exact water-filling: guarantee every min_i is met while preserving weight ratios
        // among all unconstrained items.
        let mut frozen = vec![false; n];
        let mut remaining = usable;

        for _ in 0..n {
            let active_weight: f32 = (0..n)
                .filter(|&i| !frozen[i])
                .map(|i| clean_weights[i])
                .sum();
            if active_weight <= 0.0 {
                break;
            }
            let mut newly_frozen = false;
            for i in 0..n {
                if frozen[i] {
                    continue;
                }
                let share = remaining * (clean_weights[i] / active_weight);
                if share < clean_mins[i] {
                    sizes[i] = clean_mins[i];
                    frozen[i] = true;
                    remaining = (remaining - clean_mins[i]).max(0.0);
                    newly_frozen = true;
                }
            }
            if !newly_frozen {
                for i in 0..n {
                    if !frozen[i] {
                        sizes[i] = remaining * (clean_weights[i] / active_weight);
                    }
                }
                break;
            }
        }
    }

    let mut intervals = Vec::with_capacity(n);
    let mut cursor = start;
    for (i, &sz) in sizes.iter().enumerate() {
        let len = if i + 1 == n {
            (end - cursor).max(0.0)
        } else {
            sz.clamp(0.0, (end - cursor).max(0.0))
        };
        intervals.push((cursor, len));
        cursor = (cursor + len + effective_gap).min(end);
    }

    (intervals, effective_gap)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn rects_overlap_strictly(a: Rect, b: Rect, eps: f32) -> bool {
        let ox = (a.right().min(b.right()) - a.x.max(b.x)).max(0.0);
        let oy = (a.bottom().min(b.bottom()) - a.y.max(b.y)).max(0.0);
        ox > eps && oy > eps
    }

    fn assert_layout_invariants(solved: &SolvedLayout, bounds: Rect, expected_ids: &[WindowId]) {
        assert_eq!(solved.placements.len(), expected_ids.len());
        let eps = 1e-2_f32;

        // Every unique input window appears once.
        let mut seen = BTreeSet::new();
        for p in &solved.placements {
            assert!(seen.insert(p.window_id), "duplicate window {}", p.window_id);
            assert!(p.rect.w >= 0.0 && p.rect.h >= 0.0);
            assert!(
                p.rect.x >= bounds.x - eps
                    && p.rect.y >= bounds.y - eps
                    && p.rect.right() <= bounds.right() + eps
                    && p.rect.bottom() <= bounds.bottom() + eps,
                "pane {:?} outside bounds {:?}",
                p.rect,
                bounds
            );
        }

        // Pairwise non-overlapping.
        for i in 0..solved.placements.len() {
            for j in (i + 1)..solved.placements.len() {
                assert!(
                    !rects_overlap_strictly(
                        solved.placements[i].rect,
                        solved.placements[j].rect,
                        eps
                    ),
                    "overlap between {:?} and {:?}",
                    solved.placements[i],
                    solved.placements[j]
                );
            }
        }
    }

    #[test]
    fn pinned_edges_and_primary_secondary_weights() {
        let bounds = Rect::new(0.0, 0.0, 1600.0, 900.0);
        let constraints = vec![
            PaneConstraint {
                window_id: WindowId(1),
                role: PaneRole::Primary,
                weight: 2.0,
                min_width: Some(600.0),
                min_height: None,
                preferred_aspect: Some(1.5),
                pinned_edge: None,
            },
            PaneConstraint {
                window_id: WindowId(2),
                role: PaneRole::Secondary,
                weight: 1.0,
                min_width: Some(300.0),
                min_height: None,
                preferred_aspect: None,
                pinned_edge: None,
            },
            PaneConstraint {
                window_id: WindowId(3),
                role: PaneRole::Reference,
                weight: 0.6,
                min_width: Some(260.0),
                min_height: None,
                preferred_aspect: None,
                pinned_edge: Some(PinnedEdge::Right),
            },
            PaneConstraint {
                window_id: WindowId(4),
                role: PaneRole::Utility,
                weight: 0.4,
                min_width: None,
                min_height: Some(180.0),
                preferred_aspect: None,
                pinned_edge: Some(PinnedEdge::Bottom),
            },
        ];

        let solved = solve_spatial_constraints(bounds, 8.0, &constraints);
        assert_layout_invariants(
            &solved,
            bounds,
            &[WindowId(1), WindowId(2), WindowId(3), WindowId(4)],
        );

        let r1 = solved.rect_for(WindowId(1)).unwrap();
        let r2 = solved.rect_for(WindowId(2)).unwrap();
        let r3 = solved.rect_for(WindowId(3)).unwrap();
        let r4 = solved.rect_for(WindowId(4)).unwrap();

        // Right-pinned reference touches right edge and respects min_width.
        assert!((r3.right() - bounds.right()).abs() < 1.0);
        assert!(r3.w >= 259.5, "expected min_width 260, got {}", r3.w);

        // Bottom-pinned utility touches bottom edge and respects min_height.
        assert!((r4.bottom() - bounds.bottom()).abs() < 1.0);
        assert!(r4.h >= 179.5, "expected min_height 180, got {}", r4.h);

        // Primary receives strictly more area than Secondary and meets min_width.
        assert!(r1.w * r1.h > r2.w * r2.h);
        assert!(
            r1.w >= 599.5,
            "expected primary min_width 600, got {}",
            r1.w
        );
    }

    #[test]
    fn aspect_ratio_switches_split_orientation_deterministically() {
        let bounds = Rect::new(0.0, 0.0, 1200.0, 800.0);
        // Two wide cinema panes (aspect 3.0) prefer vertical stacking (each 1200x400 => 3.0)
        // over side-by-side (each 600x800 => 0.75).
        let wide_panes = vec![
            PaneConstraint {
                window_id: WindowId(1),
                role: PaneRole::Primary,
                weight: 1.0,
                min_width: None,
                min_height: None,
                preferred_aspect: Some(3.0),
                pinned_edge: None,
            },
            PaneConstraint {
                window_id: WindowId(2),
                role: PaneRole::Secondary,
                weight: 1.0,
                min_width: None,
                min_height: None,
                preferred_aspect: Some(3.0),
                pinned_edge: None,
            },
        ];
        let solved_v = solve_spatial_constraints(bounds, 0.0, &wide_panes);
        let r1 = solved_v.rect_for(WindowId(1)).unwrap();
        let r2 = solved_v.rect_for(WindowId(2)).unwrap();
        assert!((r1.w - 1200.0).abs() < 1.0 && (r1.h - 400.0).abs() < 1.0);
        assert!((r2.w - 1200.0).abs() < 1.0 && (r2.h - 400.0).abs() < 1.0);

        // Two tall portrait panes (aspect 0.75) prefer horizontal side-by-side (600x800 => 0.75).
        let tall_panes = vec![
            PaneConstraint {
                window_id: WindowId(1),
                role: PaneRole::Primary,
                weight: 1.0,
                min_width: None,
                min_height: None,
                preferred_aspect: Some(0.75),
                pinned_edge: None,
            },
            PaneConstraint {
                window_id: WindowId(2),
                role: PaneRole::Secondary,
                weight: 1.0,
                min_width: None,
                min_height: None,
                preferred_aspect: Some(0.75),
                pinned_edge: None,
            },
        ];
        let solved_h = solve_spatial_constraints(bounds, 0.0, &tall_panes);
        let h1 = solved_h.rect_for(WindowId(1)).unwrap();
        let h2 = solved_h.rect_for(WindowId(2)).unwrap();
        assert!((h1.w - 600.0).abs() < 1.0 && (h1.h - 800.0).abs() < 1.0);
        assert!((h2.w - 600.0).abs() < 1.0 && (h2.h - 800.0).abs() < 1.0);
    }

    fn arb_role() -> impl Strategy<Value = PaneRole> {
        prop_oneof![
            Just(PaneRole::Primary),
            Just(PaneRole::Secondary),
            Just(PaneRole::Reference),
            Just(PaneRole::Utility),
        ]
    }

    fn arb_edge() -> impl Strategy<Value = Option<PinnedEdge>> {
        prop_oneof![
            4 => Just(None),
            1 => Just(Some(PinnedEdge::Left)),
            1 => Just(Some(PinnedEdge::Right)),
            1 => Just(Some(PinnedEdge::Top)),
            1 => Just(Some(PinnedEdge::Bottom)),
        ]
    }

    fn arb_constraints(max_n: usize) -> impl Strategy<Value = Vec<PaneConstraint>> {
        prop::collection::vec(
            (
                arb_role(),
                0.1_f32..5.0_f32,
                prop::option::of(40.0_f32..500.0_f32),
                prop::option::of(40.0_f32..400.0_f32),
                prop::option::of(0.4_f32..3.0_f32),
                arb_edge(),
            ),
            1..=max_n,
        )
        .prop_map(|items| {
            items
                .into_iter()
                .enumerate()
                .map(
                    |(i, (role, weight, min_w, min_h, aspect, edge))| PaneConstraint {
                        window_id: WindowId((i as u64) + 1),
                        role,
                        weight,
                        min_width: min_w,
                        min_height: min_h,
                        preferred_aspect: aspect,
                        pinned_edge: edge,
                    },
                )
                .collect()
        })
    }

    proptest! {
        #[test]
        fn prop_non_overlapping_in_bounds_and_covering(
            x in -200.0_f32..200.0_f32,
            y in -200.0_f32..200.0_f32,
            w in 64.0_f32..3840.0_f32,
            h in 64.0_f32..2160.0_f32,
            gap in 0.0_f32..24.0_f32,
            constraints in arb_constraints(8),
        ) {
            let bounds = Rect::new(x, y, w, h);
            let ids: Vec<WindowId> = constraints.iter().map(|c| c.window_id).collect();
            let solved = solve_spatial_constraints(bounds, gap, &constraints);
            assert_layout_invariants(&solved, bounds, &ids);

            // With zero gap, pane areas partition the entire workspace bounds.
            let zero_gap = solve_spatial_constraints(bounds, 0.0, &constraints);
            assert_layout_invariants(&zero_gap, bounds, &ids);
            let total_area: f32 = zero_gap.placements.iter().map(|p| p.rect.w * p.rect.h).sum();
            let expected_area = bounds.w * bounds.h;
            prop_assert!(
                (total_area - expected_area).abs() <= expected_area * 1e-3 + 1.0,
                "zero-gap coverage mismatch: got {total_area}, expected {expected_area}"
            );
        }

        #[test]
        fn prop_permutation_deterministic_stability(
            w in 320.0_f32..2560.0_f32,
            h in 240.0_f32..1440.0_f32,
            gap in 0.0_f32..16.0_f32,
            constraints in arb_constraints(7),
            rotate_by in 0usize..16usize,
        ) {
            let bounds = Rect::new(0.0, 0.0, w, h);
            let mut permuted = constraints.clone();
            permuted.reverse();
            let len = permuted.len();
            if len > 0 {
                permuted.rotate_left(rotate_by % len);
            }

            let a = solve_spatial_constraints(bounds, gap, &constraints);
            let b = solve_spatial_constraints(bounds, gap, &permuted);
            prop_assert_eq!(a, b);
        }
    }

    #[test]
    fn apply_and_dry_run_solved_layout_with_undo_and_offscreen_isolation() {
        use poise_math::Size;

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
        let diff = dry_run_solved_layout(&wm, "agent:alpha", &solved);
        assert!(diff.changed);
        assert_eq!(wm.window_rect(w1).unwrap(), orig_w1);
        assert_eq!(wm.history.undo_depth(), 0);

        // Apply solved layout atomically with undo checkpoint; human focus stays untouched!
        let outcome = apply_solved_layout(&mut wm, "agent:alpha", "solve:alpha", &solved);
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
}
