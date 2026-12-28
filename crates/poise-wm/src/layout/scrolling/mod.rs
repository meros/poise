//! The scrolling strip: columns side by side on a strip that may be much wider than the output,
//! and a viewport that shows part of it (niri, PaperWM).
//!
//! Windows keep their size when others open: a new window becomes a new column next to the focused
//! one instead of squeezing everything. Only a column that is alone fills the output, until a second
//! one opens, unless its width was set by hand. Places are in strip coordinates, so scrolling
//! changes no rect and sends no configure. The viewport reaches the look as `Space.view` of the
//! workspace (`crate::desktop`); a window off to the side stays in `Desktop.items` with its real
//! rect, so the engine works out output enter and frame callbacks from where it is drawn.
//!
//! Sway IPC reports the layout rects, not where a window is on screen after scrolling. That
//! differs from niri on purpose: IPC clients get the same geometry as `resize set` takes.

use poise_math::Rect;
use serde::{Deserialize, Serialize};

use super::{
    APART, Edge, EngineCommand, Layout, LayoutEngineKind, NOT_HERE, Outcome, Placed, Put,
    ScrollCommand, Spot, TilePlace, View, Viewport, WidthChange, unknown_word,
};
use crate::command::{Direction, ResizeEdge};
use crate::id::WindowId;

mod column;

pub use column::{Column, ColumnWidth};

/// How far ahead a fling looks at its speed, in seconds: where friction at a rate
/// of 5.5 a second would stop it.
const FLING_TAU_S: f32 = 1.0 / 5.5;

/// The state of the scrolling strip of one workspace.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScrollingLayout {
    /// Left to right.
    pub columns: Vec<Column>,
    /// How far the strip is scrolled: the strip's x at the left edge of the area, from the start of
    /// the strip.
    pub viewport: f32,
    /// The width that new columns get.
    pub default_width: ColumnWidth,
    /// A key or a finger moves the viewport right now. Nobody does after a live switch.
    #[serde(skip)]
    pub held: bool,
    /// Where the fingers have the viewport while held, before the rubber band at the ends.
    #[serde(skip)]
    pub drag: Option<f32>,
}

impl ScrollingLayout {
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Column and row of `window`.
    #[must_use]
    pub fn position(&self, window: WindowId) -> Option<(usize, usize)> {
        self.columns.iter().enumerate().find_map(|(c, col)| {
            let row = col.windows.iter().position(|w| *w == window)?;
            Some((c, row))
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
    fn change_width(&mut self, c: usize, change: impl FnOnce(ColumnWidth) -> ColumnWidth) -> Put {
        let shown = self.shown_width(&self.columns[c]);
        let width = change(shown);
        if width == shown {
            return Put::Same;
        }
        self.columns[c].width = width;
        self.columns[c].by_hand = true;
        Put::Done
    }

    /// Left edge and width of each column, from the start of the strip.
    fn spans(&self, v: &View) -> Vec<(f32, f32)> {
        let mut x = 0.0;
        let span = |col| {
            let w = self.shown_width(col).resolve(v.area.w);
            let at = x;
            x += w + v.gap;
            (at, w)
        };
        self.columns.iter().map(span).collect()
    }

    /// How far it can be scrolled.
    fn max_viewport(&self, v: &View) -> f32 {
        let end = self.spans(v).last().map_or(0.0, |(x, w)| x + w);
        (end - v.area.w).max(0.0)
    }

    fn scroll_to(&mut self, v: &View, x: f32) {
        self.viewport = x.clamp(0.0, self.max_viewport(v));
    }

    fn focused_column(&self, v: &View) -> Option<usize> {
        let last = v.last_used(self.order())?;
        self.position(last).map(|(c, _)| c)
    }

    fn insert(&mut self, at: usize, windows: &[WindowId]) {
        let new = |w: &WindowId| Column::new(*w, self.default_width);
        let columns: Vec<Column> = windows.iter().map(new).collect();
        self.columns.splice(at..at, columns);
    }

    /// Take `windows` out, and return the columns that had nothing else, with their widths.
    fn take(&mut self, windows: &[WindowId]) -> Vec<Column> {
        let (mut whole, mut rest) = (Vec::new(), Vec::new());
        for mut col in std::mem::take(&mut self.columns) {
            if col.windows.iter().all(|w| windows.contains(w)) {
                whole.push(col);
            } else {
                col.windows.retain(|w| !windows.contains(w));
                rest.push(col);
            }
        }
        self.columns = rest;
        whole
    }

    /// Left and right of a window is a column of its own, above and below it the same column.
    fn put_beside(&mut self, what: &[WindowId], next_to: WindowId, side: Direction) -> Put {
        let Some((fixed, fixed_row)) = self.position(next_to).filter(|_| !what.contains(&next_to))
        else {
            return NOT_HERE;
        };
        if let [window] = what
            && let Some((c, row)) = self.position(*window)
        {
            let alone = self.columns[c].windows.len() == 1;
            let there = match side {
                Direction::Left => alone && c + 1 == fixed,
                Direction::Right => alone && c == fixed + 1,
                Direction::Up => c == fixed && row + 1 == fixed_row,
                Direction::Down => c == fixed && row == fixed_row + 1,
            };
            if there {
                return Put::Same;
            }
        }
        // What was alone in its column keeps the width of that.
        let mut whole = self.take(what);
        let Some((c, row)) = self.position(next_to) else {
            return NOT_HERE;
        };
        let after = usize::from(side.is_forward());
        if side.is_horizontal() {
            let kept: Vec<WindowId> = whole.iter().flat_map(|c| c.windows.clone()).collect();
            let new = what.iter().filter(|w| !kept.contains(w));
            whole.extend(new.map(|w| Column::new(*w, self.default_width)));
            self.columns.splice(c + after..c + after, whole);
        } else {
            let at = row + after;
            (self.columns[c].windows).splice(at..at, what.iter().copied());
        }
        Put::Done
    }

    /// Sideways the columns that `what` is in go past the next one, up and down the windows go past
    /// the next one in their column.
    fn step(&mut self, what: &[WindowId], dir: Direction) -> Put {
        let mut at: Vec<(usize, usize)> = what.iter().filter_map(|w| self.position(*w)).collect();
        at.sort_unstable();
        let (Some(&first), Some(&last)) = (at.first(), at.last()) else {
            return NOT_HERE;
        };
        if dir.is_horizontal() {
            if at.windows(2).any(|p| p[1].0 > p[0].0 + 1) {
                return APART;
            }
            return pass(&mut self.columns, first.0, last.0, dir);
        }
        if first.0 != last.0 && self.are_whole(first.0, last.0, what) {
            // Nothing lies above or below a column.
            return Put::Edge;
        }
        if first.0 != last.0 || last.1 - first.1 + 1 != at.len() {
            return APART;
        }
        pass(&mut self.columns[first.0].windows, first.1, last.1, dir)
    }

    /// Whether the columns from `first` to `last` hold nothing but `what`.
    fn are_whole(&self, first: usize, last: usize, what: &[WindowId]) -> bool {
        let mut windows = self.columns[first..=last].iter().flat_map(|c| &c.windows);
        windows.all(|w| what.contains(w))
    }

    /// The group `what`, which is here, and the window at `(c, row)` change places: whole columns with
    /// a column, or what lies together in one column with a window.
    fn trade(&mut self, what: &[WindowId], (c, row): (usize, usize)) -> Put {
        let mut at: Vec<(usize, usize)> = what.iter().filter_map(|w| self.position(*w)).collect();
        at.sort_unstable();
        let (Some(&first), Some(&last)) = (at.first(), at.last()) else {
            return NOT_HERE;
        };
        if at.len() != what.len() || at.contains(&(c, row)) {
            return NOT_HERE;
        }
        if self.columns[c].windows.len() == 1
            && !(first.0..=last.0).contains(&c)
            && self.are_whole(first.0, last.0, what)
        {
            change_places(&mut self.columns, (first.0, last.0), c);
        } else if first.0 != last.0 || last.1 - first.1 + 1 != at.len() {
            return APART;
        } else if first.0 == c {
            change_places(&mut self.columns[c].windows, (first.1, last.1), row);
        } else {
            let other = self.columns[c].windows[row];
            let block = (self.columns[first.0].windows).splice(first.1..=last.1, [other]);
            let block: Vec<WindowId> = block.collect();
            self.columns[c].windows.splice(row..=row, block);
        }
        Put::Done
    }

    fn scroll(&mut self, v: &View, scroll: ScrollCommand) -> Outcome {
        let mut outcome = Outcome::default();
        match scroll {
            ScrollCommand::By(dx) => {
                self.held = true;
                // Past the ends the strip follows less and less: a rubber band.
                let raw = self.drag.unwrap_or(self.viewport) + dx;
                self.drag = Some(raw);
                self.viewport = poise_math::rubber_band_clamp(
                    f64::from(raw),
                    0.0,
                    f64::from(self.max_viewport(v)),
                    f64::from(v.area.w.max(1.0)),
                    poise_math::DEFAULT_RUBBER_BAND_RESISTANCE,
                ) as f32;
            }
            ScrollCommand::End => outcome.focus = self.let_go(v, 0.0),
            ScrollCommand::Fling(speed) => {
                outcome.focus = self.let_go(v, if speed.is_finite() { speed } else { 0.0 });
            }
            ScrollCommand::Center => {
                if let Some(c) = self.focused_column(v) {
                    let (x, w) = self.spans(v)[c];
                    self.scroll_to(v, x + w / 2.0 - v.area.w / 2.0);
                }
            }
        }
        outcome
    }

    /// Settle on the column whose left edge is nearest to where `speed` leads. Returns the window
    /// there when the focused one is not in view any more.
    fn let_go(&mut self, v: &View, speed: f32) -> Option<WindowId> {
        self.held = false;
        self.drag = None;
        let to = (self.viewport + speed * FLING_TAU_S).clamp(0.0, self.max_viewport(v));
        let spans = self.spans(v);
        let away = |c: &usize| (spans[*c].0 - to).abs();
        let nearest = (0..spans.len()).min_by(|a, b| away(a).total_cmp(&away(b)))?;
        self.scroll_to(v, spans[nearest].0);
        let in_view = self.focused_column(v).is_some_and(|c| {
            let (x, w) = spans[c];
            x >= self.viewport - 0.5 && x + w <= self.viewport + v.area.w + 0.5
        });
        let there = self.columns[nearest].windows.iter().copied();
        v.last_used(there).filter(|_| !in_view)
    }
}

/// `list[first..=last]` goes past what is next to it that way.
fn pass<T>(list: &mut [T], first: usize, last: usize, dir: Direction) -> Put {
    if dir.is_forward() {
        if last + 1 >= list.len() {
            return Put::Edge;
        }
        list[first..=last + 1].rotate_right(1);
    } else {
        if first == 0 {
            return Put::Edge;
        }
        list[first - 1..=last].rotate_left(1);
    }
    Put::Done
}

/// `list[first..=last]` and `list[other]`, which is not in it, change places.
fn change_places<T>(list: &mut [T], (first, last): (usize, usize), other: usize) {
    let block = last - first + 1;
    if other > last {
        list[first..=other].rotate_left(block);
        list[first..=other - block].rotate_right(1);
    } else {
        list[other..=last].rotate_right(block);
        list[other + block..=last].rotate_left(1);
    }
}

impl Layout for ScrollingLayout {
    fn place(&self, v: &View) -> Placed {
        let area = v.area;
        let spans = self.spans(v);
        let mut tiles = Vec::new();
        for (col, (x, w)) in self.columns.iter().zip(&spans) {
            let n = col.windows.len();
            let usable = (area.h - v.gap * n.saturating_sub(1) as f32).max(0.0);
            let mut y = area.y;
            for (row, window) in col.windows.iter().enumerate() {
                let h = if row + 1 == n {
                    (area.bottom() - y).max(0.0)
                } else {
                    usable / n as f32
                };
                tiles.push(TilePlace {
                    window: *window,
                    rect: Rect::new(area.x + x, y, *w, h),
                    zoom: 1.0,
                });
                y += h + v.gap;
            }
        }
        // The one right of each column but the last. It changes the column left of it alone, and
        // the others move along.
        let share = |w: f32| w / area.w.max(1.0);
        let pairs = self.columns.iter().zip(spans.windows(2));
        let edges = pairs.filter_map(|(col, span)| {
            let ((x, w), (_, next)) = (span[0], span[1]);
            Some(Edge {
                before: *col.windows.first()?,
                upright: true,
                rect: Rect::new(area.x + x + w, area.y, v.gap, area.h),
                shares: [share(w), share(next)],
            })
        });
        Placed {
            tiles,
            scroll: Some(Viewport {
                x: self.viewport,
                max: self.max_viewport(v),
                held: self.held,
            }),
            edges: edges.collect(),
            sides: &super::SIDES,
            opens: None,
        }
    }

    fn order(&self) -> Vec<WindowId> {
        let windows = self.columns.iter().flat_map(|c| &c.windows);
        windows.copied().collect()
    }

    fn put(&mut self, v: &View, what: &[WindowId], to: Spot) -> Put {
        match to {
            // Left and right are the ends of the strip. From above or below it opens as a new one.
            Spot::Entering(dir) if dir.is_horizontal() => {
                self.take(what);
                let at = if dir.is_forward() {
                    0
                } else {
                    self.columns.len()
                };
                self.insert(at, what);
            }
            Spot::New | Spot::Entering(_) => {
                self.take(what);
                let at = self.focused_column(v).map_or(self.columns.len(), |c| c + 1);
                self.insert(at, what);
            }
            Spot::Beside(next_to, side) => return self.put_beside(what, next_to, side),
            Spot::Instead(other) => {
                let (Some((c, row)), Some(&first)) = (self.position(other), what.first()) else {
                    return NOT_HERE;
                };
                match (self.position(first), what) {
                    (Some((from, from_row)), [_]) => {
                        self.columns[from].windows[from_row] = other;
                        self.columns[c].windows[row] = first;
                    }
                    (Some(_), _) => return self.trade(what, (c, row)),
                    (None, _) => {
                        self.columns[c].windows[row] = first;
                        self.insert(c + 1, &what[1..]);
                    }
                }
            }
            Spot::Toward(dir) => return self.step(what, dir),
        }
        Put::Done
    }

    fn remove(&mut self, _v: &View, gone: &[WindowId]) {
        self.take(gone);
    }

    fn resize(&mut self, v: &View, id: WindowId, edge: ResizeEdge, px: f32) -> Put {
        let Some((c, _)) = self.position(id) else {
            return NOT_HERE;
        };
        match edge {
            ResizeEdge::Width | ResizeEdge::Left | ResizeEdge::Right => {
                self.change_width(c, |width| width.grow(px, v.area.w))
            }
            ResizeEdge::Height | ResizeEdge::Up | ResizeEdge::Down => {
                Put::Refused("The scrolling layout gives the windows of a column one height")
            }
        }
    }

    fn even(&mut self, v: &View, id: WindowId, _edge: ResizeEdge) -> Put {
        let spans = self.spans(v);
        let at = self.position(id).map(|(c, _)| c);
        let Some(c) = at.filter(|c| c + 1 < spans.len()) else {
            return NOT_HERE;
        };
        let half = (spans[c].1 + spans[c + 1].1) * 0.5;
        let width = ColumnWidth::Proportion(half / v.area.w.max(1.0));
        self.change_width(c, |_| width);
        self.change_width(c + 1, |_| width)
    }

    /// Keep the focused column in view, scrolling as little as it takes.
    fn settle(&mut self, v: &View) {
        if v.pinned || self.held {
            return;
        }
        let mut to = self.viewport;
        if let Some(c) = self.focused_column(v) {
            let (x, w) = self.spans(v)[c];
            to = to.max(x + w - v.area.w).min(x);
        }
        self.scroll_to(v, to);
    }

    fn say(&mut self, v: &View, word: &EngineCommand) -> Result<Outcome, String> {
        let column = |layout: &Self| {
            let at = layout.position(v.focused()?);
            at.ok_or_else(|| "No column is focused".to_string())
        };
        match *word {
            EngineCommand::Scroll(scroll) => return Ok(self.scroll(v, scroll)),
            EngineCommand::ColumnWidth(change) => {
                let (c, _) = column(self)?;
                let area_w = v.area.w;
                match change {
                    WidthChange::Cycle => {
                        self.change_width(c, |width| width.cycle(area_w));
                    }
                    WidthChange::Grow(ppt) => {
                        self.change_width(c, |width| width.grow(area_w * ppt / 100.0, area_w));
                    }
                    // Asked for by value, so it is kept also when it is what is shown.
                    WidthChange::Set(width) => {
                        self.columns[c].width = width;
                        self.columns[c].by_hand = true;
                    }
                }
            }
            EngineCommand::Consume(dir) => {
                let (c, row) = column(self)?;
                let into = match dir {
                    Direction::Left => c.checked_sub(1),
                    Direction::Right => (c + 1 < self.columns.len()).then_some(c + 1),
                    Direction::Up | Direction::Down => {
                        return Err("Windows join a column to the left or the right".into());
                    }
                }
                .ok_or("There is no column there")?;
                let window = self.columns[c].windows.remove(row);
                self.columns[into].windows.push(window);
                self.columns.retain(|col| !col.windows.is_empty());
            }
            EngineCommand::Expel => {
                let (c, row) = column(self)?;
                if self.columns[c].windows.len() < 2 {
                    return Ok(Outcome::default());
                }
                let window = self.columns[c].windows.remove(row);
                let from = &self.columns[c];
                let expelled = Column {
                    by_hand: from.by_hand,
                    ..Column::new(window, from.width)
                };
                self.columns.insert(c + 1, expelled);
            }
            _ => return Err(unknown_word(LayoutEngineKind::Scrolling)),
        }
        Ok(Outcome::RELAYOUT)
    }
}

#[cfg(test)]
mod tests {
    use super::super::Tile;
    use super::*;

    fn strip(widths: &[f32]) -> ScrollingLayout {
        let columns = (1u64..).zip(widths);
        ScrollingLayout {
            columns: columns
                .map(|(i, w)| Column::new(WindowId(i), ColumnWidth::Proportion(*w)))
                .collect(),
            ..ScrollingLayout::default()
        }
    }

    /// Windows 1 to `n`, of which `last` had the focus last.
    fn view(n: u64, last: u64) -> View {
        let tile = |i| Tile {
            window: WindowId(i),
            used: u64::from(i == last),
        };
        View {
            tiles: (1..=n).map(tile).collect(),
            area: Rect::new(0.0, 0.0, 1000.0, 500.0),
            gap: 10.0,
            ..View::default()
        }
    }

    #[test]
    fn columns_lie_side_by_side_with_gaps() {
        let (s, v) = (strip(&[0.5, 0.5, 1.0]), view(3, 1));
        assert_eq!(
            s.spans(&v),
            [(0.0, 500.0), (510.0, 500.0), (1020.0, 1000.0)]
        );
        assert_eq!(s.max_viewport(&v), 1020.0);
    }

    #[test]
    fn showing_a_column_scrolls_as_little_as_it_takes() {
        let mut s = strip(&[0.5, 0.5, 1.0]);
        for (last, x) in [(2, 10.0), (3, 1020.0), (1, 0.0)] {
            s.settle(&view(3, last));
            assert_eq!(s.viewport, x);
        }
    }

    #[test]
    fn the_viewport_stays_on_the_strip() {
        let mut s = strip(&[0.5]);
        s.viewport = 300.0;
        s.settle(&view(1, 1));
        assert_eq!(s.viewport, 0.0);
    }

    #[test]
    fn it_stands_still_while_an_edge_is_held() {
        let mut s = strip(&[0.5, 0.5, 1.0]);
        let held = View {
            pinned: true,
            ..view(3, 3)
        };
        s.settle(&held);
        assert_eq!(s.viewport, 0.0);
    }

    #[test]
    fn new_windows_open_right_of_the_column_used_last() {
        let mut s = strip(&[0.5, 0.5]);
        s.put(&view(2, 1), &[WindowId(9), WindowId(8)], Spot::New);
        assert_eq!(s.order(), [1, 9, 8, 2].map(WindowId));
        s.remove(&view(2, 1), &[1, 2, 8].map(WindowId));
        assert_eq!(s.order(), [WindowId(9)]);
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
        assert_eq!(ColumnWidth::Fixed(10.0).resolve(1000.0), column::MIN_WIDTH);
    }
}
