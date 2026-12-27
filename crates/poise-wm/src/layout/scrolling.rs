//! The scrolling strip: columns side by side on a strip that may be much wider than the output,
//! and a viewport that shows part of it (niri, PaperWM).
//!
//! Windows keep their size when others open: a new window becomes a new column next to the focused
//! one instead of squeezing everything. Only a column that is alone fills the output, until a second
//! one opens, unless its width was set by hand. Container rects are in strip coordinates, so scrolling
//! changes no rect and sends no configure. The viewport reaches the look as `Space.view` of the
//! workspace (`crate::desktop`); a window off to the side stays in `Desktop.items` with its real
//! rect, so the engine works out output enter and frame callbacks from where it is drawn.
//!
//! Sway IPC reports the layout rects, not where a window is on screen after scrolling. That
//! differs from niri on purpose: IPC clients get the same geometry as `resize set` takes.

use std::collections::BTreeMap;

use poise_math::Rect;
use serde::{Deserialize, Serialize};

use super::{
    EngineCommand, EngineOutcome, EngineView, FocusStep, LayoutEngine, MoveStep, ResizeStep,
    ScrollCommand, Spacing, Viewport, WidthChange, collect_leaves,
};
use crate::command::{Direction, ResizeEdge};
use crate::id::{NodeId, WindowId};
use crate::seams::Seam;
use crate::tree::{Container, Workspace};

/// No column gets narrower than this many pixels.
const MIN_WIDTH: f32 = 100.0;

/// The widths that `column_width cycle` goes through, as parts of the output's width.
const PRESETS: [f32; 3] = [1.0 / 3.0, 0.5, 2.0 / 3.0];

/// How wide a column is.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColumnWidth {
    /// A part of the width of the workspace's usable area.
    Proportion(f32),
    /// Logical pixels, whatever the output.
    Fixed(f32),
}

impl Default for ColumnWidth {
    fn default() -> Self {
        Self::Proportion(0.5)
    }
}

impl ColumnWidth {
    /// The width in pixels in an area `area_w` wide. Never wider than the area.
    #[must_use]
    pub fn resolve(self, area_w: f32) -> f32 {
        let px = match self {
            Self::Proportion(p) => area_w * p,
            Self::Fixed(px) => px,
        };
        px.max(MIN_WIDTH).min(area_w.max(MIN_WIDTH))
    }

    /// Wider by `ppt` percent of the area (narrower when negative).
    #[must_use]
    fn grow(self, ppt: f32, area_w: f32) -> Self {
        let max = 1.0;
        let min = if area_w > 0.0 {
            MIN_WIDTH / area_w
        } else {
            0.1
        };
        match self {
            Self::Proportion(p) => Self::Proportion((p + ppt / 100.0).clamp(min.min(max), max)),
            Self::Fixed(px) => Self::Fixed((px + area_w * ppt / 100.0).max(MIN_WIDTH)),
        }
    }

    /// The next preset after the current width.
    #[must_use]
    fn cycle(self, area_w: f32) -> Self {
        let now = if area_w > 0.0 {
            self.resolve(area_w) / area_w
        } else {
            0.5
        };
        let next = PRESETS
            .iter()
            .copied()
            .find(|p| *p > now + 0.01)
            .unwrap_or(PRESETS[0]);
        Self::Proportion(next)
    }
}

/// Windows stacked in one column, all of its width and equal heights.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Column {
    pub windows: Vec<WindowId>,
    /// The width beside other columns. An only column fills the area instead, unless this was set
    /// by hand.
    pub width: ColumnWidth,
    /// `width` came from a command, not from the default for new columns.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_hand: bool,
    /// The window of this column that focus goes to when it enters the column.
    #[serde(default)]
    pub active: usize,
}

impl Column {
    fn new(window: WindowId, width: ColumnWidth) -> Self {
        Self {
            windows: vec![window],
            width,
            by_hand: false,
            active: 0,
        }
    }

    fn active_window(&self) -> Option<WindowId> {
        self.windows
            .get(self.active)
            .or_else(|| self.windows.last())
            .copied()
    }
}

/// The state of the scrolling strip of one workspace.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScrollingLayout {
    /// Left to right.
    pub columns: Vec<Column>,
    /// How far the strip is scrolled: the strip's x at the left edge of the area, from the start of
    /// the strip.
    pub viewport: f32,
    /// A key or a finger moves the viewport right now.
    pub held: bool,
    /// The width that new columns get.
    pub default_width: ColumnWidth,
    /// The window that had the focus last; new windows open in a column right of its column.
    pub focus: Option<WindowId>,
    /// The area of the last arrange. The strip starts at its left edge.
    pub area: Rect,
    /// The inner gap of the last arrange, between columns and between windows in one.
    pub gap: f32,
    /// Where the fingers have the viewport while held, before the rubber band at the ends.
    #[serde(skip)]
    pub drag: Option<f32>,
    /// The pointer holds the edge of a column: the strip does not scroll.
    #[serde(skip)]
    pub pinned: bool,
}

/// How far ahead a fling looks at its speed, in seconds: where friction at a rate
/// of 5.5 a second would stop it.
const FLING_TAU_S: f32 = 1.0 / 5.5;

impl ScrollingLayout {
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Column and row of `window`.
    #[must_use]
    pub fn position(&self, window: WindowId) -> Option<(usize, usize)> {
        self.columns.iter().enumerate().find_map(|(c, col)| {
            col.windows
                .iter()
                .position(|w| *w == window)
                .map(|row| (c, row))
        })
    }

    /// The width that `col` has on the strip now: all of the area when it is the only column and
    /// nobody set its width.
    fn shown_width(&self, col: &Column) -> ColumnWidth {
        if self.columns.len() == 1 && !col.by_hand {
            ColumnWidth::Proportion(1.0)
        } else {
            col.width
        }
    }

    /// Set the width of column `c` by hand, starting from the one it is shown with. A change that
    /// does nothing, such as growing a column that fills the area, sets nothing.
    fn change_width(&mut self, c: usize, change: impl FnOnce(ColumnWidth) -> ColumnWidth) {
        let shown = self.shown_width(&self.columns[c]);
        let width = change(shown);
        if width != shown {
            self.columns[c].width = width;
            self.columns[c].by_hand = true;
        }
    }

    /// Left edge and width of column `c`, from the start of the strip.
    #[must_use]
    pub fn column_span(&self, c: usize) -> (f32, f32) {
        let mut x = 0.0;
        for (i, col) in self.columns.iter().enumerate() {
            let w = self.shown_width(col).resolve(self.area.w);
            if i == c {
                return (x, w);
            }
            x += w + self.gap;
        }
        (x, 0.0)
    }

    /// The width of the whole strip.
    #[must_use]
    pub fn strip_width(&self) -> f32 {
        match self.columns.len() {
            0 => 0.0,
            n => {
                let (x, w) = self.column_span(n - 1);
                x + w
            }
        }
    }

    fn max_viewport(&self) -> f32 {
        (self.strip_width() - self.area.w).max(0.0)
    }

    fn clamp_viewport(&mut self) {
        self.viewport = self.viewport.clamp(0.0, self.max_viewport());
    }

    /// Scroll as little as it takes to show all of column `c`.
    fn show_column(&mut self, c: usize) {
        let (x, w) = self.column_span(c);
        if x < self.viewport {
            self.viewport = x;
        } else if x + w > self.viewport + self.area.w {
            self.viewport = x + w - self.area.w;
        }
        self.clamp_viewport();
    }

    /// Put column `c` in the middle of the area.
    fn center_column(&mut self, c: usize) {
        let (x, w) = self.column_span(c);
        self.viewport = x + w / 2.0 - self.area.w / 2.0;
        self.clamp_viewport();
    }

    fn focused_column(&self) -> Option<usize> {
        self.focus.and_then(|w| self.position(w)).map(|(c, _)| c)
    }

    /// A new column for `window`, right of the focused one.
    fn insert(&mut self, window: WindowId) {
        let at = self.focused_column().map_or(self.columns.len(), |c| c + 1);
        self.columns
            .insert(at, Column::new(window, self.default_width));
    }

    /// Take in the windows that are there now: forget those that went, add those that came.
    fn reconcile(&mut self, present: &[WindowId]) {
        for col in &mut self.columns {
            col.windows.retain(|w| present.contains(w));
            col.active = col.active.min(col.windows.len().saturating_sub(1));
        }
        self.columns.retain(|col| !col.windows.is_empty());
        if self.focus.is_some_and(|w| self.position(w).is_none()) {
            self.focus = None;
        }
        // Of several that came at once, each goes right of the one before it.
        let mut beside = self.focused_column();
        for &window in present {
            if self.position(window).is_none() {
                let at = beside.map_or(self.columns.len(), |c| c + 1);
                self.columns
                    .insert(at, Column::new(window, self.default_width));
                beside = Some(at);
            }
        }
    }

    /// The column whose left edge is nearest to `x`, the one scrolling settles on.
    fn nearest_column(&self, x: f32) -> Option<usize> {
        let x = x.clamp(0.0, self.max_viewport());
        (0..self.columns.len()).min_by(|a, b| {
            let da = (self.column_span(*a).0 - x).abs();
            let db = (self.column_span(*b).0 - x).abs();
            da.total_cmp(&db)
        })
    }

    fn focus_target(&self, view: &EngineView<'_>, c: usize) -> Option<NodeId> {
        self.columns
            .get(c)
            .and_then(Column::active_window)
            .and_then(|w| view.node_of(w))
    }

    fn scroll(&mut self, view: &EngineView<'_>, cmd: ScrollCommand) -> EngineOutcome {
        match cmd {
            ScrollCommand::By(dx) => {
                self.held = true;
                // Past the ends the strip follows less and less: a rubber band.
                let raw = self.drag.unwrap_or(self.viewport) + dx;
                self.drag = Some(raw);
                self.viewport = poise_math::rubber_band_clamp(
                    f64::from(raw),
                    0.0,
                    f64::from(self.max_viewport()),
                    f64::from(self.area.w.max(1.0)),
                    poise_math::DEFAULT_RUBBER_BAND_RESISTANCE,
                ) as f32;
                EngineOutcome::default()
            }
            ScrollCommand::End | ScrollCommand::Fling(_) => {
                self.held = false;
                self.drag = None;
                let speed = match cmd {
                    ScrollCommand::Fling(v) if v.is_finite() => v,
                    _ => 0.0,
                };
                let Some(c) = self.nearest_column(self.viewport + speed * FLING_TAU_S) else {
                    self.clamp_viewport();
                    return EngineOutcome::default();
                };
                self.viewport = self.column_span(c).0;
                self.clamp_viewport();
                // What scrolled into view gets the focus, unless the focus is still in view.
                let (fx, fw) = self
                    .focused_column()
                    .map_or((0.0, 0.0), |f| self.column_span(f));
                let in_view = self.focused_column().is_some()
                    && fx >= self.viewport - 0.5
                    && fx + fw <= self.viewport + self.area.w + 0.5;
                EngineOutcome {
                    relayout: false,
                    focus: if in_view {
                        None
                    } else {
                        self.focus_target(view, c)
                    },
                    ..EngineOutcome::default()
                }
            }
            ScrollCommand::Center => {
                if let Some(c) = self.focused_column() {
                    self.center_column(c);
                }
                EngineOutcome::default()
            }
        }
    }
}

impl LayoutEngine for ScrollingLayout {
    fn name(&self) -> &'static str {
        "scrolling"
    }

    fn arrange(
        &mut self,
        workspace: &Workspace,
        area: Rect,
        spacing: Spacing,
        containers: &mut BTreeMap<NodeId, Container>,
    ) {
        if let Some(root) = containers.get_mut(&workspace.root) {
            root.rect = area;
        }
        let mut leaves = Vec::new();
        collect_leaves(workspace.root, containers, &mut leaves);
        let by_window: BTreeMap<WindowId, NodeId> = leaves
            .iter()
            .filter_map(|n| {
                containers
                    .get(n)
                    .and_then(Container::as_leaf)
                    .map(|m| (m.window, *n))
            })
            .collect();
        let present: Vec<WindowId> = leaves
            .iter()
            .filter_map(|n| containers.get(n).and_then(Container::as_leaf))
            .map(|m| m.window)
            .collect();
        self.reconcile(&present);
        self.area = area;
        self.gap = spacing.inner_gap;

        for c in 0..self.columns.len() {
            let (x, w) = self.column_span(c);
            let col = &self.columns[c];
            let n = col.windows.len();
            let usable = (area.h - self.gap * n.saturating_sub(1) as f32).max(0.0);
            let mut y = area.y;
            for (row, window) in col.windows.iter().enumerate() {
                let h = if row + 1 == n {
                    (area.bottom() - y).max(0.0)
                } else {
                    usable / n as f32
                };
                if let Some(leaf) = by_window.get(window).and_then(|n| containers.get_mut(n)) {
                    leaf.rect = Rect::new(area.x + x, y, w, h);
                }
                y += h + self.gap;
            }
        }
        if self.pinned {
            // Until the pointer lets go.
        } else if self.held {
            self.clamp_viewport();
        } else if let Some(c) = self.focused_column() {
            self.show_column(c);
        } else {
            self.clamp_viewport();
        }
    }

    fn focus(&self, view: &EngineView<'_>, from: NodeId, dir: Direction) -> FocusStep {
        let Some((c, row)) = view.window_of(from).and_then(|w| self.position(w)) else {
            return FocusStep::Edge;
        };
        let target = match dir {
            Direction::Left => c.checked_sub(1).and_then(|c| self.focus_target(view, c)),
            Direction::Right => self.focus_target(view, c + 1),
            Direction::Up => row
                .checked_sub(1)
                .and_then(|r| self.columns[c].windows.get(r))
                .and_then(|w| view.node_of(*w)),
            Direction::Down => self.columns[c]
                .windows
                .get(row + 1)
                .and_then(|w| view.node_of(*w)),
        };
        target.map_or(FocusStep::Edge, FocusStep::To)
    }

    fn move_window(&mut self, view: &EngineView<'_>, id: NodeId, dir: Direction) -> MoveStep {
        let Some((c, row)) = view.window_of(id).and_then(|w| self.position(w)) else {
            return MoveStep::Edge;
        };
        match dir {
            Direction::Left if c > 0 => self.columns.swap(c, c - 1),
            Direction::Right if c + 1 < self.columns.len() => self.columns.swap(c, c + 1),
            Direction::Up if row > 0 => {
                self.columns[c].windows.swap(row, row - 1);
                self.columns[c].active = row - 1;
            }
            Direction::Down if row + 1 < self.columns[c].windows.len() => {
                self.columns[c].windows.swap(row, row + 1);
                self.columns[c].active = row + 1;
            }
            _ => return MoveStep::Edge,
        }
        MoveStep::Moved
    }

    /// Left and right of a window is a column of its own, above and below it the same column.
    fn place_window(
        &mut self,
        view: &EngineView<'_>,
        id: NodeId,
        next_to: NodeId,
        side: Direction,
    ) -> bool {
        let (Some(window), Some(fixed)) = (view.window_of(id), view.window_of(next_to)) else {
            return false;
        };
        if self.position(fixed).is_none() || window == fixed {
            return false;
        }
        // A window that was alone in its column keeps the width of that.
        let mut alone = None;
        if let Some((c, row)) = self.position(window) {
            if self.columns[c].windows.len() == 1 {
                alone = Some(self.columns.remove(c));
            } else {
                let col = &mut self.columns[c];
                col.windows.remove(row);
                col.active = col.active.min(col.windows.len() - 1);
            }
        }
        let Some((c, row)) = self.position(fixed) else {
            return false;
        };
        let after = usize::from(side.is_forward());
        if side.is_horizontal() {
            let column = alone.unwrap_or_else(|| Column::new(window, self.default_width));
            self.columns.insert(c + after, column);
        } else {
            self.columns[c].windows.insert(row + after, window);
            self.columns[c].active = row + after;
        }
        true
    }

    /// Left and right are the ends of the strip. From above or below it opens as a new one does.
    fn enter(&mut self, view: &EngineView<'_>, id: NodeId, dir: Direction) {
        let new = view.window_of(id).filter(|w| self.position(*w).is_none());
        let Some(window) = new.filter(|_| dir.is_horizontal()) else {
            return;
        };
        let at = if dir.is_forward() {
            0
        } else {
            self.columns.len()
        };
        self.columns
            .insert(at, Column::new(window, self.default_width));
    }

    fn swap_windows(&mut self, view: &EngineView<'_>, a: NodeId, b: NodeId) -> bool {
        let (Some(a), Some(b)) = (view.window_of(a), view.window_of(b)) else {
            return false;
        };
        let mut swapped = false;
        for window in self.columns.iter_mut().flat_map(|c| &mut c.windows) {
            if *window == a || *window == b {
                *window = if *window == a { b } else { a };
                swapped = true;
            }
        }
        swapped
    }

    fn is_beside(
        &self,
        view: &EngineView<'_>,
        id: NodeId,
        next_to: NodeId,
        side: Direction,
    ) -> bool {
        let at = |id: NodeId| view.window_of(id).and_then(|w| self.position(w));
        let (Some((c, row)), Some((fixed, fixed_row))) = (at(id), at(next_to)) else {
            return false;
        };
        match side {
            Direction::Left => c + 1 == fixed && self.columns[c].windows.len() == 1,
            Direction::Right => c == fixed + 1 && self.columns[c].windows.len() == 1,
            Direction::Up => c == fixed && row + 1 == fixed_row,
            Direction::Down => c == fixed && row == fixed_row + 1,
        }
    }

    fn resize(
        &mut self,
        view: &EngineView<'_>,
        id: NodeId,
        edge: ResizeEdge,
        ppt: f32,
    ) -> ResizeStep {
        let Some((c, _)) = view.window_of(id).and_then(|w| self.position(w)) else {
            return ResizeStep::Refused("The window is not in the strip");
        };
        match edge {
            ResizeEdge::Width | ResizeEdge::Left | ResizeEdge::Right => {
                let area_w = self.area.w;
                self.change_width(c, |width| width.grow(ppt, area_w));
                ResizeStep::Done
            }
            ResizeEdge::Height | ResizeEdge::Up | ResizeEdge::Down => {
                ResizeStep::Refused("The scrolling layout gives the windows of a column one height")
            }
        }
    }

    /// The one right of each column but the last. It changes the column left of it alone, and the
    /// others move along.
    fn seams(&self, view: &EngineView<'_>) -> Vec<Seam> {
        let share = |c: usize| self.column_span(c).1 / self.area.w.max(1.0);
        (1..self.columns.len())
            .filter_map(|next| {
                let window = *self.columns[next - 1].windows.first()?;
                let (x, w) = self.column_span(next - 1);
                Some(Seam {
                    before: view.node_of(window)?,
                    upright: true,
                    rect: Rect::new(self.area.x + x + w, self.area.y, self.gap, self.area.h),
                    shares: [share(next - 1), share(next)],
                })
            })
            .collect()
    }

    fn even_seam(&mut self, view: &EngineView<'_>, before: NodeId, _upright: bool) {
        let at = view.window_of(before).and_then(|w| self.position(w));
        let Some((c, _)) = at.filter(|(c, _)| c + 1 < self.columns.len()) else {
            return;
        };
        let half = (self.column_span(c).1 + self.column_span(c + 1).1) * 0.5;
        let width = ColumnWidth::Proportion(half / self.area.w.max(1.0));
        self.change_width(c, |_| width);
        self.change_width(c + 1, |_| width);
    }

    fn pin_viewport(&mut self, pinned: bool) -> bool {
        std::mem::replace(&mut self.pinned, pinned) != pinned
    }

    fn focus_changed(&mut self, view: &EngineView<'_>, focused: NodeId) {
        let Some(window) = view.window_of(focused) else {
            return;
        };
        if self.position(window).is_none() {
            self.insert(window);
        }
        self.focus = Some(window);
        if let Some((c, row)) = self.position(window) {
            self.columns[c].active = row;
            if !self.held && !self.pinned {
                self.show_column(c);
            }
        }
    }

    fn command(
        &mut self,
        view: &EngineView<'_>,
        cmd: &EngineCommand,
    ) -> Result<EngineOutcome, String> {
        let focused = view.focused.and_then(|n| view.window_of(n));
        let column = focused.and_then(|w| self.position(w));
        match cmd {
            EngineCommand::Scroll(scroll) => Ok(self.scroll(view, *scroll)),
            EngineCommand::ColumnWidth(change) => {
                let (c, _) = column.ok_or("No column is focused")?;
                let area_w = self.area.w;
                match *change {
                    WidthChange::Cycle => self.change_width(c, |width| width.cycle(area_w)),
                    WidthChange::Grow(ppt) => self.change_width(c, |width| width.grow(ppt, area_w)),
                    // Asked for by value, so it is kept also when it is what is shown.
                    WidthChange::Set(width) => {
                        self.columns[c].width = width;
                        self.columns[c].by_hand = true;
                    }
                }
                Ok(EngineOutcome::relayout())
            }
            EngineCommand::Consume(dir) => {
                let (c, row) = column.ok_or("No column is focused")?;
                let window = self.columns[c].windows[row];
                let into = match dir {
                    Direction::Left => c.checked_sub(1),
                    Direction::Right => (c + 1 < self.columns.len()).then_some(c + 1),
                    Direction::Up | Direction::Down => {
                        return Err("Windows join a column to the left or the right".into());
                    }
                }
                .ok_or("There is no column there")?;
                self.columns[c].windows.remove(row);
                let target = &mut self.columns[into];
                target.windows.push(window);
                target.active = target.windows.len() - 1;
                if self.columns[c].windows.is_empty() {
                    self.columns.remove(c);
                } else {
                    let col = &mut self.columns[c];
                    col.active = col.active.min(col.windows.len() - 1);
                }
                Ok(EngineOutcome::relayout())
            }
            EngineCommand::Expel => {
                let (c, row) = column.ok_or("No column is focused")?;
                if self.columns[c].windows.len() < 2 {
                    return Ok(EngineOutcome::default());
                }
                let window = self.columns[c].windows.remove(row);
                let col = &mut self.columns[c];
                col.active = col.active.min(col.windows.len() - 1);
                let expelled = Column {
                    by_hand: col.by_hand,
                    ..Column::new(window, col.width)
                };
                self.columns.insert(c + 1, expelled);
                Ok(EngineOutcome::relayout())
            }
            _ => Err(format!("The {} layout has no such command", self.name())),
        }
    }

    fn viewport(&self) -> Option<Viewport> {
        Some(Viewport {
            x: self.viewport,
            max: self.max_viewport(),
            held: self.held,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strip(widths: &[f32]) -> ScrollingLayout {
        ScrollingLayout {
            columns: widths
                .iter()
                .enumerate()
                .map(|(i, w)| Column::new(WindowId(i as u64 + 1), ColumnWidth::Proportion(*w)))
                .collect(),
            area: Rect::new(0.0, 0.0, 1000.0, 500.0),
            gap: 10.0,
            ..ScrollingLayout::default()
        }
    }

    #[test]
    fn columns_lie_side_by_side_with_gaps() {
        let s = strip(&[0.5, 0.5, 1.0]);
        assert_eq!(s.column_span(0), (0.0, 500.0));
        assert_eq!(s.column_span(1), (510.0, 500.0));
        assert_eq!(s.column_span(2), (1020.0, 1000.0));
        assert_eq!(s.strip_width(), 2020.0);
    }

    #[test]
    fn showing_a_column_scrolls_as_little_as_it_takes() {
        let mut s = strip(&[0.5, 0.5, 1.0]);
        s.show_column(1);
        assert_eq!(s.viewport, 10.0);
        s.show_column(2);
        assert_eq!(s.viewport, 1020.0);
        s.show_column(0);
        assert_eq!(s.viewport, 0.0);
    }

    #[test]
    fn the_viewport_stays_on_the_strip() {
        let mut s = strip(&[0.5]);
        s.viewport = 300.0;
        s.clamp_viewport();
        assert_eq!(s.viewport, 0.0);
    }

    #[test]
    fn new_windows_open_right_of_the_focused_column() {
        let mut s = strip(&[0.5, 0.5]);
        s.focus = Some(WindowId(1));
        s.reconcile(&[WindowId(1), WindowId(2), WindowId(9)]);
        let order: Vec<_> = s.columns.iter().map(|c| c.windows[0]).collect();
        assert_eq!(order, [WindowId(1), WindowId(9), WindowId(2)]);
        s.reconcile(&[WindowId(9)]);
        assert_eq!(s.columns.len(), 1);
        assert_eq!(s.focus, None);
    }

    #[test]
    fn widths_cycle_through_the_presets() {
        let w = ColumnWidth::Proportion(0.5);
        assert_eq!(w.cycle(1000.0), ColumnWidth::Proportion(2.0 / 3.0));
        assert_eq!(
            ColumnWidth::Proportion(2.0 / 3.0).cycle(1000.0),
            ColumnWidth::Proportion(1.0 / 3.0)
        );
        assert_eq!(ColumnWidth::Fixed(5000.0).resolve(1000.0), 1000.0);
        assert_eq!(ColumnWidth::Fixed(10.0).resolve(1000.0), MIN_WIDTH);
    }
}
