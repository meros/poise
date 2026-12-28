//! What follows from the places, for every flat layout alike.

use poise_math::{Point, Rect};

use super::{Layout, Placed, Spot, TilePlace, View};
use crate::command::Direction;
use crate::id::WindowId;

/// How deep the edges of a tile go, as a part of its shorter side; the rest is its centre.
const TILE_EDGE_PART: f32 = 0.3;
/// Places that differ by less are the same: rounding.
const SLACK: f32 = 1.0;

/// How far `to` begins beyond the `dir` edge of `from`; less than 0 when it begins before that.
fn beyond(from: Rect, to: Rect, dir: Direction) -> f32 {
    match dir {
        Direction::Left => from.x - to.right(),
        Direction::Right => to.x - from.right(),
        Direction::Up => from.y - to.bottom(),
        Direction::Down => to.y - from.bottom(),
    }
}

/// How much of the edge of `from` in direction `dir` lies along `to`.
fn along(from: Rect, to: Rect, dir: Direction) -> f32 {
    if dir.is_horizontal() {
        from.bottom().min(to.bottom()) - from.y.max(to.y)
    } else {
        from.right().min(to.right()) - from.x.max(to.x)
    }
}

/// The nearest of `tiles`, which come with their distance. Of several, the one that had the focus
/// last.
fn nearest(v: &View, tiles: impl Iterator<Item = (WindowId, f32)> + Clone) -> Option<WindowId> {
    let least = tiles.clone().map(|t| t.1).fold(f32::MAX, f32::min);
    v.last_used(tiles.filter(|t| t.1 < least + SLACK).map(|t| t.0))
}

/// The window across the `dir` edge of `from`, a window or a group that lies together.
pub(crate) fn neighbour(
    placed: &Placed,
    v: &View,
    from: &[WindowId],
    dir: Direction,
) -> Option<WindowId> {
    let (own, others): (Vec<&TilePlace>, Vec<&TilePlace>) =
        (placed.tiles.iter()).partition(|t| from.contains(&t.window));
    let edge = own.iter().fold(Rect::ZERO, |all, t| all.union(t.rect));
    if own.is_empty() {
        return None;
    }
    // Of two tiles with next to no size at one place, each begins beyond the other whichever way one
    // goes. There the order says which comes first, or the two would trade places forever.
    let at = |t: &TilePlace| placed.tiles.iter().position(|p| p.window == t.window);
    let comes_next = |t: &TilePlace| {
        if dir.is_forward() {
            at(t) > own.last().and_then(|o| at(o))
        } else {
            at(t) < own.first().and_then(|o| at(o))
        }
    };
    let there = (others.iter())
        .filter(|t| along(edge, t.rect, dir) > SLACK)
        .filter(|t| beyond(edge, t.rect, dir.opposite()) <= -SLACK || comes_next(t))
        .map(|t| (t.window, beyond(edge, t.rect, dir)))
        .filter(|(_, away)| *away > -SLACK);
    nearest(v, there)
}

/// The window that is seen nearest to the edge that the focus comes in at, going `dir`.
pub(crate) fn entry(placed: &Placed, v: &View, dir: Direction) -> Option<WindowId> {
    // Beyond that edge, at no distance, is all of the outside.
    let (dx, dy) = match dir {
        Direction::Left => (v.area.w, 0.0),
        Direction::Right => (-v.area.w, 0.0),
        Direction::Up => (0.0, v.area.h),
        Direction::Down => (0.0, -v.area.h),
    };
    let outside = v.area.translate(dx, dy);
    let seen = placed.tiles.iter().filter_map(|t| {
        let on_screen = t.rect.translate(-placed.scrolled(), 0.0);
        Some((t.window, on_screen.intersection(v.area)?))
    });
    nearest(v, seen.map(|(w, r)| (w, beyond(outside, r, dir))))
        .or_else(|| v.last_used(placed.tiles.iter().map(|t| t.window)))
}

/// The window after or before `from`, a window or a group, in the order of the layout. Past the end
/// it starts again when `around` says so.
pub(crate) fn next_in_order(
    layout: &dyn Layout,
    from: &[WindowId],
    forward: bool,
    around: bool,
) -> Option<WindowId> {
    let mut order = layout.order();
    if !forward {
        order.reverse();
    }
    let last = order.iter().rposition(|w| from.contains(w))?;
    let mut rest = order[last + 1..].iter();
    let next = rest.next().or_else(|| order.first().filter(|_| around));
    next.copied().filter(|w| !from.contains(w))
}

/// From `p` to `rect`, squared; 0 inside.
pub(crate) fn distance(rect: Rect, p: Point) -> f32 {
    let dx = (rect.x - p.x).max(p.x - rect.right()).max(0.0);
    let dy = (rect.y - p.y).max(p.y - rect.bottom()).max(0.0);
    dx * dx + dy * dy
}

/// From `p` to the side of `rect`; less than 0 beyond it.
pub(crate) fn depth(rect: Rect, p: Point, side: Direction) -> f32 {
    match side {
        Direction::Left => p.x - rect.x,
        Direction::Right => rect.right() - p.x,
        Direction::Up => p.y - rect.y,
        Direction::Down => rect.bottom() - p.y,
    }
}

/// The one of `sides` of the tile at `rect` that `p` means, or `None` for its centre.
pub(crate) fn side_at(rect: Rect, p: Point, sides: &[Direction]) -> Option<Direction> {
    (sides.iter())
        .map(|side| (depth(rect, p, *side), *side))
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .filter(|(depth, _)| *depth <= rect.w.min(rect.h) * TILE_EDGE_PART)
        .map(|(_, side)| side)
}

/// Where `window` goes when it is dropped at `p`, a point of the layout: beside the tile there, or in
/// its place. `None` over its own.
pub(crate) fn spot_at(placed: &Placed, window: WindowId, p: Point) -> Option<Spot> {
    let to = |t: &&TilePlace| distance(t.rect, p);
    let tile = (placed.tiles.iter())
        .min_by(|a, b| to(a).total_cmp(&to(b)))
        .filter(|t| t.window != window)?;
    Some(match side_at(tile.rect, p, placed.sides) {
        Some(side) => Spot::Beside(tile.window, side),
        None => Spot::Instead(tile.window),
    })
}

/// Take in who is there now: forget the windows that went, and add those that came where a window
/// opens, in the order of `arrivals`. `except` comes by itself.
pub(crate) fn take_in(
    layout: &mut dyn Layout,
    v: &View,
    arrivals: impl IntoIterator<Item = WindowId>,
    except: &[WindowId],
) {
    let has = layout.order();
    let here = |w: &WindowId| v.tiles.iter().any(|t| t.window == *w);
    let gone: Vec<WindowId> = has.iter().copied().filter(|w| !here(w)).collect();
    if !gone.is_empty() {
        layout.remove(v, &gone);
    }
    let came: Vec<WindowId> = (arrivals.into_iter())
        .filter(|w| here(w) && !has.contains(w) && !except.contains(w))
        .collect();
    if !came.is_empty() {
        layout.put(v, &came, Spot::New);
    }
}
