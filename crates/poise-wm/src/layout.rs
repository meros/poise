//! What a layout is: where the tiled windows of a workspace go, and what `focus`, `move` and
//! `resize` mean there.

use std::collections::BTreeMap;

use poise_math::Rect;
use serde::{Deserialize, Serialize};

use crate::command::{Direction, ResizeEdge};
use crate::id::{NodeId, WindowId};
use crate::seams::Seam;
use crate::tree::{Container, ContainerKind, LayoutMode, Workspace};

mod dwindle;
mod master_stack;
mod scrolling;

pub use dwindle::DwindleLayout;
pub use master_stack::MasterStackLayout;
pub use scrolling::{Column, ColumnWidth, ScrollingLayout};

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

/// Built-in pluggable workspace layout engines.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LayoutEngineKind {
    /// Default i3/Sway manual n-ary container tree (`SplitH | SplitV | Tabbed | Stacked`).
    #[default]
    ManualTree,
    /// Automatic master-stack layout (first leaf = master column, remainder stacked vertically).
    MasterStack,
    /// Columns on a strip wider than the output, and a viewport onto it (niri, PaperWM).
    Scrolling,
    /// Each new window takes half of the focused one (Hyprland, bspwm).
    Dwindle,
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

    /// The container of the tiled window `window`.
    #[must_use]
    pub fn node_of(&self, window: WindowId) -> Option<NodeId> {
        self.windows
            .iter()
            .copied()
            .find(|n| self.window_of(*n) == Some(window))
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

/// Set a number, or change it by an amount.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Adjust {
    Set(f32),
    By(f32),
}

impl Adjust {
    #[must_use]
    pub fn apply(self, now: f32) -> f32 {
        match self {
            Self::Set(v) => v,
            Self::By(d) => now + d,
        }
    }
}

/// How `column_width` changes the focused column of the scrolling strip.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WidthChange {
    /// To the next of a third, a half and two thirds of the output.
    Cycle,
    Set(ColumnWidth),
    /// By percent of the output's width.
    Grow(f32),
}

/// What moves the viewport of the scrolling strip.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScrollCommand {
    /// A key or a finger holds the viewport and moves it by this many pixels. It follows 1:1.
    By(f32),
    /// Let go: settle on the nearest column, which gets the focus when the focus scrolled away.
    End,
    /// Let go moving at this many pixels a second (positive scrolls right): settle on the column
    /// nearest to where that speed would carry the viewport, as a flick does.
    Fling(f32),
    /// Put the focused column in the middle.
    Center,
}

/// How `stack_zoom` changes whether, and how far, the stack is zoomed out.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoomChange {
    Toggle,
    On,
    Off,
    /// To this many percent, and on. 100 is off.
    To(Adjust),
}

/// A command for the engine of the focused workspace (`poise_layout ...`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineCommand {
    /// How many windows the master column holds.
    MasterCount(Adjust),
    /// How wide the master column is, in percent.
    MasterRatio(Adjust),
    /// The windows outside of the master column show more, smaller.
    StackZoom(ZoomChange),
    /// The focused window trades places with the first master.
    Promote,
    ColumnWidth(WidthChange),
    Scroll(ScrollCommand),
    /// The focused window joins the column to its left or right.
    Consume(Direction),
    /// The focused window leaves its column for a new one right of it.
    Expel,
    /// The focused window and what it shares its split with lie the other way.
    ToggleSplit,
    /// The two halves of the focused window's split trade places.
    SwapSplit,
    /// Every window gets the same area.
    Balance,
    /// The next window opens at this side of the focused one. `None` takes that back.
    Preselect(Option<Direction>),
}

/// What the WM does after an engine took a command.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EngineOutcome {
    /// Sizes or order changed: lay the workspace out again.
    pub relayout: bool,
    /// Focus this window.
    pub focus: Option<NodeId>,
    /// The first window, which the user moves, trades places in the tree with the second.
    pub swap: Option<(NodeId, NodeId)>,
    /// The user chose where the next window opens ([`LayoutEngine::opens_at`]).
    pub side_chosen: bool,
}

impl EngineOutcome {
    #[must_use]
    pub const fn relayout() -> Self {
        Self {
            relayout: true,
            focus: None,
            swap: None,
            side_chosen: false,
        }
    }
}

/// Where an engine's viewport is on its strip. The look scrolls the workspace's space by it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Viewport {
    /// How far the content is scrolled to the left, in logical pixels.
    pub x: f32,
    /// How far it can be scrolled: 0 when the strip fits.
    pub max: f32,
    /// A key or a finger holds it: follow it 1:1, and settle when it is let go.
    pub held: bool,
}

/// Which tiled windows an engine shows zoomed out. Such a window fills its rect, but its client is
/// told a size that is larger by `1 / scale`, so that it shows more of its content.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Zoom {
    /// The first of them, in the flat order. All after it are zoomed too.
    pub from: usize,
    pub scale: f32,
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

    /// The dragged window `id` was dropped at `side` of `next_to`, both windows of this
    /// workspace. Returns whether the engine has its own order and put it there; if not, it is
    /// put next to `next_to` in the tree.
    fn place_window(
        &mut self,
        _view: &EngineView<'_>,
        _id: NodeId,
        _next_to: NodeId,
        _side: Direction,
    ) -> bool {
        false
    }

    /// The window `id` has just come from another workspace, going in direction `dir`: an engine
    /// with its own order puts it on the side that it came in at. The tree has it there already.
    fn enter(&mut self, _view: &EngineView<'_>, _id: NodeId, _dir: Direction) {}

    /// Windows `a` and `b` trade places. Only one of them may be on this workspace; the other
    /// takes its place then. Returns whether the engine has its own order and did so.
    fn swap_windows(&mut self, _view: &EngineView<'_>, _a: NodeId, _b: NodeId) -> bool {
        false
    }

    /// Whether [`Self::place_window`] would leave `id` where it is.
    fn is_beside(
        &self,
        view: &EngineView<'_>,
        id: NodeId,
        next_to: NodeId,
        side: Direction,
    ) -> bool {
        view.flat_neighbour(next_to, side.is_forward()) == Some(id)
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

    /// The edges between tiles that [`Self::resize`] moves: by the right or the lower edge of
    /// [`Seam::before`].
    fn seams(&self, _view: &EngineView<'_>) -> Vec<Seam> {
        Vec::new()
    }

    /// Give both sides of the edge after `before` the same length.
    fn even_seam(&mut self, _view: &EngineView<'_>, _before: NodeId, _upright: bool) {}

    /// The pointer holds an edge: the viewport stays where it is until it lets go. Returns whether
    /// that is new.
    fn pin_viewport(&mut self, _pinned: bool) -> bool {
        false
    }

    /// The tiled window `focused` got the focus.
    fn focus_changed(&mut self, _view: &EngineView<'_>, _focused: NodeId) {}

    /// A command of this engine.
    ///
    /// # Errors
    /// The engine has no such command, or it is not possible now.
    fn command(
        &mut self,
        _view: &EngineView<'_>,
        _cmd: &EngineCommand,
    ) -> Result<EngineOutcome, String> {
        Err(format!("The {} layout has no such command", self.name()))
    }

    /// Where the viewport is, for an engine whose strip can be wider than the output.
    fn viewport(&self) -> Option<Viewport> {
        None
    }

    /// The side of `window` that the next window opens at, when the user chose one.
    fn opens_at(&self, _window: WindowId) -> Option<Direction> {
        None
    }

    /// The windows that are shown zoomed out, for an engine that does that.
    fn zoom(&self) -> Option<Zoom> {
        None
    }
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
    #[serde(skip_serializing_if = "ScrollingLayout::is_default")]
    pub scrolling: ScrollingLayout,
    #[serde(skip_serializing_if = "DwindleLayout::is_default")]
    pub dwindle: DwindleLayout,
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
            LayoutEngineKind::Scrolling => &self.scrolling,
            LayoutEngineKind::Dwindle => &self.dwindle,
        }
    }

    pub fn engine_mut(&mut self, kind: LayoutEngineKind) -> &mut dyn LayoutEngine {
        match kind {
            LayoutEngineKind::ManualTree => &mut self.manual,
            LayoutEngineKind::MasterStack => &mut self.master_stack,
            LayoutEngineKind::Scrolling => &mut self.scrolling,
            LayoutEngineKind::Dwindle => &mut self.dwindle,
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

pub(crate) fn collect_leaves(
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
    if kind.is_automatic() {
        enclose_children(workspace.root, containers);
    }
    arrange_floating(workspace, spacing, containers);
}

/// Give every container below `id` that holds others the rect around them, and return the one
/// around the children of `id`. An automatic engine places windows only; without this, a group
/// keeps the rect it had before the engine or while it floated.
fn enclose_children(id: NodeId, containers: &mut BTreeMap<NodeId, Container>) -> Rect {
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
