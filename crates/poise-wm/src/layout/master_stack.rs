//! Master-stack: the first windows in one column on the left, the rest stacked on the right
//! (dwm, xmonad). Its state is the order of the windows, how many of them the master column holds,
//! how wide that is, and how far the stack is zoomed out.

use poise_math::Rect;
use serde::{Deserialize, Serialize};

use super::questions::neighbour;
use super::{
    APART, Edge, EngineCommand, Layout, LayoutEngineKind, NO_ROOM, NOT_HERE, Outcome, Placed, Put,
    Spot, TilePlace, View, ZoomChange, unknown_word,
};
use crate::command::{Direction, ResizeEdge};
use crate::id::WindowId;

const MIN_RATIO: f32 = 0.2;
const MAX_RATIO: f32 = 0.8;
/// Below this, text cannot be read and clients are told huge sizes.
const MIN_ZOOM: f32 = 0.25;

/// Master column on the left, stack column on the right.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MasterStackLayout {
    /// The part of the width that the master column gets.
    pub master_ratio: f32,
    /// How many windows the master column holds, at least one.
    pub master_count: u32,
    /// Whether the stack is shown zoomed out.
    pub stack_zoomed: bool,
    /// How large the stack's windows are shown while it is, below 1. Kept while it is not.
    pub stack_zoom: f32,
    /// The masters, then the stack from top to bottom. An older Poise took it from the tree.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub order: Vec<WindowId>,
}

impl Default for MasterStackLayout {
    fn default() -> Self {
        Self {
            master_ratio: 0.55,
            master_count: 1,
            stack_zoomed: false,
            stack_zoom: 0.5,
            order: Vec::new(),
        }
    }
}

impl MasterStackLayout {
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    fn set_ratio(&mut self, ratio: f32) {
        self.master_ratio = ratio.clamp(MIN_RATIO, MAX_RATIO);
    }

    fn masters(&self) -> usize {
        self.master_count.max(1) as usize
    }

    fn has_stack(&self) -> bool {
        self.order.len() > self.masters()
    }

    fn position(&self, window: WindowId) -> Option<usize> {
        self.order.iter().position(|w| *w == window)
    }

    /// How large the windows of the stack are shown.
    fn stack_scale(&self) -> f32 {
        if self.stack_zoomed {
            self.stack_zoom.clamp(MIN_ZOOM, 1.0)
        } else {
            1.0
        }
    }

    /// The block `what` and `other` change places. Windows that are not here take the place of
    /// `other`, which leaves.
    fn trade(&mut self, what: &[WindowId], other: WindowId) -> Put {
        if self.position(other).is_none() {
            return NOT_HERE;
        }
        let at = what.first().and_then(|w| self.position(*w));
        if at.is_some_and(|at| self.order.get(at..at + what.len()) != Some(what)) {
            return APART;
        }
        let first = what.first().copied();
        let old = std::mem::take(&mut self.order);
        for window in old {
            if window == other {
                self.order.extend(what);
            } else if Some(window) == first {
                self.order.push(other);
            } else if !what.contains(&window) {
                self.order.push(window);
            }
        }
        Put::Done
    }

    fn insert(&mut self, at: usize, what: &[WindowId]) {
        self.order.splice(at..at, what.iter().copied());
    }

    fn change_zoom(&mut self, change: ZoomChange) {
        match change {
            ZoomChange::Toggle => self.stack_zoomed = !self.stack_zoomed,
            ZoomChange::On => self.stack_zoomed = true,
            ZoomChange::Off => self.stack_zoomed = false,
            ZoomChange::To(adjust) => {
                let shown = self.stack_scale();
                let zoom = adjust.apply(shown * 100.0) / 100.0;
                self.stack_zoomed = zoom < 0.995;
                if self.stack_zoomed {
                    self.stack_zoom = zoom.max(MIN_ZOOM);
                }
            }
        }
    }
}

/// `n` cells of equal height in `x, w` and the rows of `area`, top to bottom.
fn column(area: Rect, x: f32, w: f32, n: usize, gap: f32) -> Vec<Rect> {
    let usable = (area.h - gap * n.saturating_sub(1) as f32).max(0.0);
    let mut y = area.y;
    (0..n)
        .map(|i| {
            let h = if i + 1 == n {
                (area.bottom() - y).max(0.0)
            } else {
                usable / n as f32
            };
            let rect = Rect::new(x, y, w, h);
            y += h + gap;
            rect
        })
        .collect()
}

impl Layout for MasterStackLayout {
    fn place(&self, v: &View) -> Placed {
        let (area, gap) = (v.area, v.gap);
        let masters = self.masters().min(self.order.len());
        let stack = self.order.len() - masters;
        let ratio = self.master_ratio.clamp(MIN_RATIO, MAX_RATIO);
        // One master keeps the exact height of the area.
        let master_column = |w: f32| {
            if masters == 1 {
                vec![Rect::new(area.x, area.y, w, area.h)]
            } else {
                column(area, area.x, w, masters, gap)
            }
        };
        let mut edges = Vec::new();
        let rects = if stack == 0 {
            master_column(area.w)
        } else {
            let usable_w = (area.w - gap).max(0.0);
            let master_w = usable_w * ratio;
            let stack_x = area.x + master_w + gap;
            let stack_w = (usable_w - master_w).max(0.0);
            // The one between the columns; the heights are the layout's.
            edges.push(Edge {
                before: self.order[0],
                upright: true,
                rect: Rect::new(area.x + master_w, area.y, gap, area.h),
                shares: [ratio, 1.0 - ratio],
            });
            let mut rects = master_column(master_w);
            rects.extend(column(area, stack_x, stack_w, stack, gap));
            rects
        };
        let tiles = self.order.iter().zip(rects).enumerate();
        Placed {
            tiles: tiles
                .map(|(i, (window, rect))| TilePlace {
                    window: *window,
                    rect,
                    zoom: if i < masters { 1.0 } else { self.stack_scale() },
                })
                .collect(),
            scroll: None,
            edges,
            // The windows of a column lie below each other, nothing else.
            sides: &[Direction::Up, Direction::Down],
            opens: None,
        }
    }

    fn order(&self) -> Vec<WindowId> {
        self.order.clone()
    }

    fn put(&mut self, v: &View, what: &[WindowId], to: Spot) -> Put {
        let was = self.order.clone();
        let others = |order: &[WindowId]| -> Vec<WindowId> {
            order
                .iter()
                .copied()
                .filter(|w| !what.contains(w))
                .collect()
        };
        let put = match to {
            Spot::New => {
                self.order = others(&was);
                let beside = v.last_used(self.order.iter().copied());
                let at = beside.and_then(|w| self.position(w));
                self.insert(at.map_or(self.order.len(), |at| at + 1), what);
                Put::Done
            }
            Spot::Beside(next_to, side) => {
                self.order = others(&was);
                match self.position(next_to) {
                    Some(at) => {
                        self.insert(at + usize::from(side.is_forward()), what);
                        Put::Done
                    }
                    None => NOT_HERE,
                }
            }
            Spot::Entering(dir) => {
                self.order = others(&was);
                let at = if dir.is_forward() {
                    0
                } else {
                    self.order.len()
                };
                self.insert(at, what);
                Put::Done
            }
            Spot::Instead(other) => self.trade(what, other),
            Spot::Toward(dir) => match neighbour(&self.place(v), v, what, dir) {
                Some(other) => self.trade(what, other),
                None => Put::Edge,
            },
        };
        match put {
            Put::Done if self.order == was => Put::Same,
            Put::Done => Put::Done,
            other => {
                self.order = was;
                other
            }
        }
    }

    fn remove(&mut self, _v: &View, gone: &[WindowId]) {
        self.order.retain(|w| !gone.contains(w));
    }

    /// The width of a master window is the master column's; that of a stack window is the rest.
    fn resize(&mut self, v: &View, id: WindowId, edge: ResizeEdge, px: f32) -> Put {
        let Some(at) = self.position(id) else {
            return NOT_HERE;
        };
        if !self.has_stack() {
            return Put::Refused("All windows are in the master column");
        }
        match edge {
            ResizeEdge::Width | ResizeEdge::Left | ResizeEdge::Right => {
                let sign = if at < self.masters() { 1.0 } else { -1.0 };
                let before = self.master_ratio;
                self.set_ratio(before + sign * px / (v.area.w - v.gap).max(1.0));
                if (self.master_ratio - before).abs() < f32::EPSILON {
                    NO_ROOM
                } else {
                    Put::Done
                }
            }
            ResizeEdge::Height | ResizeEdge::Up | ResizeEdge::Down => {
                Put::Refused("The master-stack layout sets the heights of its windows")
            }
        }
    }

    fn even(&mut self, _v: &View, _id: WindowId, _edge: ResizeEdge) -> Put {
        self.set_ratio(0.5);
        Put::Done
    }

    fn settle(&mut self, _v: &View) {}

    fn say(&mut self, v: &View, word: &EngineCommand) -> Result<Outcome, String> {
        match *word {
            EngineCommand::MasterCount(adjust) => {
                let now = self.master_count.max(1) as f32;
                self.master_count = adjust.apply(now).round().clamp(1.0, 64.0) as u32;
            }
            EngineCommand::MasterRatio(adjust) => {
                self.set_ratio(adjust.apply(self.master_ratio * 100.0) / 100.0);
            }
            EngineCommand::StackZoom(change) => self.change_zoom(change),
            EngineCommand::Promote => {
                let focused = v.focused()?;
                let master = self.order.first().copied().filter(|m| *m != focused);
                let Some(master) = master else {
                    return Ok(Outcome::default());
                };
                self.trade(&[focused], master);
                return Ok(Outcome {
                    traded: Some(master),
                    ..Outcome::RELAYOUT
                });
            }
            _ => return Err(unknown_word(LayoutEngineKind::MasterStack)),
        }
        Ok(Outcome::RELAYOUT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Adjust;

    #[test]
    fn cells_fill_their_column() {
        let cells = column(Rect::new(0.0, 0.0, 100.0, 310.0), 0.0, 100.0, 3, 5.0);
        assert_eq!(cells[0], Rect::new(0.0, 0.0, 100.0, 100.0));
        assert_eq!(cells[1], Rect::new(0.0, 105.0, 100.0, 100.0));
        assert_eq!(cells[2], Rect::new(0.0, 210.0, 100.0, 100.0));
    }

    #[test]
    fn the_ratio_stays_in_bounds() {
        let mut m = MasterStackLayout::default();
        m.set_ratio(0.95);
        assert_eq!(m.master_ratio, MAX_RATIO);
        m.set_ratio(-1.0);
        assert_eq!(m.master_ratio, MIN_RATIO);
    }

    #[test]
    fn a_zoom_is_kept_while_it_is_off() {
        let mut m = MasterStackLayout::default();
        assert_eq!(m.stack_scale(), 1.0);
        let mut shown = |change| {
            m.change_zoom(change);
            (m.stack_scale() * 100.0).round()
        };
        assert_eq!(shown(ZoomChange::Toggle), 50.0);
        assert_eq!(shown(ZoomChange::To(Adjust::By(10.0))), 60.0);
        assert_eq!(shown(ZoomChange::Toggle), 100.0);
        assert_eq!(shown(ZoomChange::On), 60.0);
        assert_eq!(shown(ZoomChange::To(Adjust::By(40.0))), 100.0);
        assert_eq!(shown(ZoomChange::To(Adjust::By(-10.0))), 90.0);
        assert_eq!(shown(ZoomChange::To(Adjust::Set(1.0))), 25.0);
        assert_eq!(shown(ZoomChange::Off), 100.0);
    }
}
