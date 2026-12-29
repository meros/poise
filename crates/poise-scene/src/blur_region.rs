//! From the `wl_region` a client wants blurred to the few rounded rects that the renderer draws.
//!
//! A `wl_region` has only whole rects, so a client that wants round corners sends its shape in
//! rows. Drawn as they are they would be stairs at any scale but 1, and more rects than
//! [`MAX_EFFECT_SHAPES`]. So the round rects are found again first; what is left over is drawn as
//! plain rects, the most alike of them put together when there are too many.

use poise_math::Rect;

use crate::surface::{EffectShape, InputRegionOp, MAX_EFFECT_SHAPES};

/// More rects than this are taken as the one rect around them all: the work grows with the square
/// of their number, and the client chooses it.
const MAX_OPS: usize = 2048;
/// More spans than this are taken as the one rect around them all.
const MAX_SPANS: usize = 4096;
/// How far a row may be from the circle that it is taken for. Clients round to a pixel, or down to
/// the pixel that is all inside.
const ROW_SLACK: f32 = 1.05;
/// No corner is looked for on a rect smaller than this.
const SMALLEST_ROUND: f32 = 8.0;
const LARGEST_RADIUS: usize = 512;

/// The rows from `y0` to `y1`, which all cover the same `spans`, from left to right.
#[derive(Debug, Clone)]
struct Band {
    y0: f32,
    y1: f32,
    spans: Vec<(f32, f32)>,
}

/// The shapes for the region that `ops` make, in the coordinates of the region.
#[must_use]
pub fn blur_shapes(ops: &[InputRegionOp]) -> Vec<EffectShape> {
    let around = || {
        ops.iter()
            .filter_map(|op| match op {
                InputRegionOp::Add(r) if !r.is_empty() => Some(*r),
                _ => None,
            })
            .reduce(Rect::union)
            .map(sharp)
            .into_iter()
            .collect()
    };
    if ops.len() > MAX_OPS {
        return around();
    }
    let Some(whole) = bands(ops) else {
        return around();
    };
    let mut left = whole.clone();
    let mut shapes = Vec::new();
    while shapes.len() < MAX_EFFECT_SHAPES {
        let Some(shape) = largest_shape(&left).filter(|s| s.rect.w.min(s.rect.h) >= SMALLEST_ROUND)
        else {
            break;
        };
        take(&mut left, shape.rect);
        shapes.push(shape);
    }
    let mut rest = rects(&left);
    // The last one found may have to give its place to what is left.
    if !rest.is_empty() && shapes.len() == MAX_EFFECT_SHAPES {
        rest.extend(shapes.pop().map(|s| s.rect));
    }
    join_most_alike(&mut rest, MAX_EFFECT_SHAPES - shapes.len());
    shapes.extend(rest.into_iter().map(sharp));
    for shape in &mut shapes {
        if shape.radii == [0.0; 4] {
            shape.rect = over_seams(&whole, shape.rect);
        }
    }
    shapes
}

/// `shapes`, moved by `-offset` and cut to `bounds`. A corner that is cut away is square.
/// `corner` is the radius of the corners of `bounds` themselves.
#[must_use]
pub(crate) fn shapes_within(
    shapes: &[EffectShape],
    offset: (f32, f32),
    bounds: (f32, f32),
    corner: f32,
) -> Vec<EffectShape> {
    let bounds = Rect::new(0.0, 0.0, bounds.0, bounds.1);
    shapes
        .iter()
        .filter_map(|shape| {
            let r = shape.rect;
            let r = Rect::new(r.x - offset.0, r.y - offset.1, r.w, r.h);
            let cut = r.intersection(bounds).filter(|c| !c.is_empty())?;
            let (left, top) = (cut.x - r.x, cut.y - r.y);
            let (right, bottom) = (r.right() - cut.right(), r.bottom() - cut.bottom());
            let (to_left, to_top) = (cut.x, cut.y);
            let (to_right, to_bottom) = (bounds.w - cut.right(), bounds.h - cut.bottom());
            let sides = [
                (left.max(top), to_left.max(to_top)),
                (right.max(top), to_right.max(to_top)),
                (right.max(bottom), to_right.max(to_bottom)),
                (left.max(bottom), to_left.max(to_bottom)),
            ];
            let mut radii = shape.radii;
            for (radius, (lost, away)) in radii.iter_mut().zip(sides) {
                *radius = (*radius - lost).max(0.0).max(corner - away);
            }
            Some(EffectShape {
                rect: cut,
                radii,
                feather: shape.feather,
            })
        })
        .collect()
}

const fn sharp(rect: Rect) -> EffectShape {
    EffectShape {
        rect,
        radii: [0.0; 4],
        feather: 0.0,
    }
}

/// The region in rows, or `None` when it has too many spans.
fn bands(ops: &[InputRegionOp]) -> Option<Vec<Band>> {
    let rect_of = |op: &InputRegionOp| match op {
        InputRegionOp::Add(r) | InputRegionOp::Subtract(r) => *r,
    };
    let mut edges: Vec<f32> = ops
        .iter()
        .map(rect_of)
        .filter(|r| !r.is_empty())
        .flat_map(|r| [r.y, r.bottom()])
        .collect();
    edges.sort_by(f32::total_cmp);
    edges.dedup();
    let mut bands: Vec<Band> = Vec::new();
    let mut count = 0;
    for pair in edges.windows(2) {
        let (y0, y1) = (pair[0], pair[1]);
        let mut spans: Vec<(f32, f32)> = Vec::new();
        for op in ops {
            let r = rect_of(op);
            if r.is_empty() || r.y > y0 || r.bottom() < y1 {
                continue;
            }
            let span = (r.x, r.right());
            match op {
                InputRegionOp::Add(_) => add_span(&mut spans, span),
                InputRegionOp::Subtract(_) => cut_span(&mut spans, span),
            }
        }
        if spans.is_empty() {
            continue;
        }
        match bands.last_mut() {
            Some(last) if last.y1 >= y0 && last.spans == spans => last.y1 = y1,
            _ => {
                count += spans.len();
                if count > MAX_SPANS {
                    return None;
                }
                bands.push(Band { y0, y1, spans });
            }
        }
    }
    Some(bands)
}

/// `spans` stays sorted, and none touches another.
fn add_span(spans: &mut Vec<(f32, f32)>, mut new: (f32, f32)) {
    let from = spans.partition_point(|s| s.1 < new.0);
    let to = spans.partition_point(|s| s.0 <= new.1);
    for s in &spans[from..to] {
        new = (new.0.min(s.0), new.1.max(s.1));
    }
    spans.splice(from..to, [new]);
}

fn cut_span(spans: &mut Vec<(f32, f32)>, hole: (f32, f32)) {
    let from = spans.partition_point(|s| s.1 <= hole.0);
    let to = spans.partition_point(|s| s.0 < hole.1);
    if from >= to {
        return;
    }
    let ends = [(spans[from].0, hole.0), (hole.1, spans[to - 1].1)];
    spans.splice(from..to, ends.into_iter().filter(|s| s.1 > s.0));
}

/// The span of `band` that `x0` to `x1` lies in.
fn span_around(band: &Band, x0: f32, x1: f32) -> Option<(f32, f32)> {
    let at = band.spans.partition_point(|s| s.1 < x1);
    band.spans.get(at).copied().filter(|s| s.0 <= x0)
}

/// The span from `x0` to `x1` of the band at `at`, as high as the region is there.
fn as_high_as_it_goes(bands: &[Band], at: usize, (x0, x1): (f32, f32)) -> Rect {
    let (mut top, mut bottom) = (bands[at].y0, bands[at].y1);
    for above in bands[..at].iter().rev() {
        if above.y1 < top || span_around(above, x0, x1).is_none() {
            break;
        }
        top = above.y0;
    }
    for below in &bands[at + 1..] {
        if below.y0 > bottom || span_around(below, x0, x1).is_none() {
            break;
        }
        bottom = below.y1;
    }
    Rect::new(x0, top, x1 - x0, bottom - top)
}

/// The largest rect in the region, or a larger round one around it.
fn largest_shape(bands: &[Band]) -> Option<EffectShape> {
    let area = |r: Rect| r.w * r.h;
    let rect = bands
        .iter()
        .enumerate()
        .flat_map(|(at, band)| band.spans.iter().map(move |span| (at, *span)))
        .map(|(at, span)| as_high_as_it_goes(bands, at, span))
        .max_by(|a, b| area(*a).total_cmp(&area(*b)))?;
    // The rect goes from the top to the bottom, between the corners. A round shape is found from
    // the rows between its corners, which are wider.
    let mut widths = Vec::new();
    let mut best = with_corners(bands, rect);
    for (at, band) in bands.iter().enumerate() {
        if band.y0 < rect.y || band.y1 > rect.bottom() {
            continue;
        }
        let Some(span) = span_around(band, rect.x, rect.right()) else {
            continue;
        };
        if widths.contains(&span) {
            continue;
        }
        widths.push(span);
        let shape = with_corners(bands, as_high_as_it_goes(bands, at, span));
        if area(shape.rect) > area(best.rect) {
            best = shape;
        }
    }
    Some(best)
}

/// `core` with the rows above and below it, when those make round corners.
fn with_corners(bands: &[Band], core: Rect) -> EffectShape {
    let above = rows_out(
        bands.iter().rev().filter(|b| b.y1 <= core.y),
        core,
        |b| (b.y1, b.y0),
        core.y,
    );
    let below = rows_out(
        bands.iter().filter(|b| b.y0 >= core.bottom()),
        core,
        |b| (b.y0, b.y1),
        core.bottom(),
    );
    let top = corner_radii(&above, core);
    let bottom = corner_radii(&below, core);
    let (up, tl, tr) = top.map_or((0.0, 0.0, 0.0), |(l, r)| (above.len() as f32, l, r));
    let (down, bl, br) = bottom.map_or((0.0, 0.0, 0.0), |(l, r)| (below.len() as f32, l, r));
    EffectShape {
        rect: Rect::new(core.x, core.y - up, core.w, core.h + up + down),
        radii: [tl, tr, br, bl],
        feather: 0.0,
    }
}

/// How far each row outside of `core` stands in from its left and right side, from the core out,
/// while the rows only get shorter.
fn rows_out<'a>(
    bands: impl Iterator<Item = &'a Band>,
    core: Rect,
    near_far: impl Fn(&Band) -> (f32, f32),
    mut edge: f32,
) -> Vec<(f32, f32)> {
    let mut rows: Vec<(f32, f32)> = Vec::new();
    for band in bands {
        let (near, far) = near_far(band);
        let mut inside = band
            .spans
            .iter()
            .filter(|s| s.1 > core.x && s.0 < core.right());
        let (Some(span), None) = (inside.next(), inside.next()) else {
            break;
        };
        let inset = (span.0 - core.x, core.right() - span.1);
        let last = rows.last().copied().unwrap_or((0.0, 0.0));
        let height = (far - near).abs();
        if near != edge
            || inset.0 < last.0
            || inset.1 < last.1
            || rows.len() as f32 + height > LARGEST_RADIUS as f32
        {
            break;
        }
        rows.extend(std::iter::repeat_n(inset, height as usize));
        edge = far;
    }
    rows
}

/// The radii of the left and the right corner that `rows` make, when they do.
fn corner_radii(rows: &[(f32, f32)], core: Rect) -> Option<(f32, f32)> {
    if rows.is_empty() {
        return None;
    }
    let most = 0.5 * core.w.min(core.h + 2.0 * rows.len() as f32);
    let left: Vec<f32> = rows.iter().rev().map(|r| r.0).collect();
    let right: Vec<f32> = rows.iter().rev().map(|r| r.1).collect();
    Some((radius_of(&left, most)?, radius_of(&right, most)?))
}

/// The radius of the circle that `insets` follow, from the outermost row in.
fn radius_of(insets: &[f32], most: f32) -> Option<f32> {
    if insets.iter().all(|i| *i <= 0.0) {
        return Some(0.0);
    }
    // The rows next to the core can round to no inset at all, and count as the core.
    let rows = insets.len() as f32;
    let first = insets.iter().filter(|i| **i > 0.0).count() as f32;
    let last = (rows + 2.0 * rows.sqrt() + 4.0).min(most + 0.5);
    let mut best: Option<(f32, f32)> = None;
    let mut radius = first;
    while radius <= last {
        let mut sum = 0.0;
        let mut worst: f32 = 0.0;
        for (at, inset) in insets.iter().enumerate() {
            let up = (radius - at as f32 - 0.5).max(0.0);
            let miss = radius - (radius * radius - up * up).max(0.0).sqrt() - inset;
            sum += miss * miss;
            worst = worst.max(miss.abs());
            if worst > ROW_SLACK {
                break;
            }
        }
        if worst <= ROW_SLACK && best.is_none_or(|b| sum < b.0) {
            best = Some((sum, radius));
        }
        radius += 0.5;
    }
    best.map(|b| b.1)
}

/// Take all that lies in `whole` out of `bands`.
fn take(bands: &mut Vec<Band>, whole: Rect) {
    let mut left = Vec::with_capacity(bands.len() + 2);
    for band in bands.drain(..) {
        let (from, to) = (band.y0.max(whole.y), band.y1.min(whole.bottom()));
        if from >= to {
            left.push(band);
            continue;
        }
        let mut cut = band.spans.clone();
        cut_span(&mut cut, (whole.x, whole.right()));
        let parts = [
            (band.y0, from, band.spans.clone()),
            (from, to, cut),
            (to, band.y1, band.spans),
        ];
        left.extend(
            parts
                .into_iter()
                .filter(|(y0, y1, spans)| y1 > y0 && !spans.is_empty())
                .map(|(y0, y1, spans)| Band { y0, y1, spans }),
        );
    }
    *bands = left;
}

/// A rect for each span, as high as the span stays the same.
fn rects(bands: &[Band]) -> Vec<Rect> {
    let mut out: Vec<Rect> = Vec::new();
    // Where the rects of the band before start.
    let mut before = 0;
    for band in bands {
        let from = out.len();
        for &(x0, x1) in &band.spans {
            let same = out[before..from]
                .iter()
                .position(|r| r.x == x0 && r.right() == x1 && r.bottom() == band.y0);
            let mut rect = Rect::new(x0, band.y0, x1 - x0, band.y1 - band.y0);
            if let Some(at) = same {
                let old = out[before + at];
                rect = Rect::new(old.x, old.y, old.w, band.y1 - old.y);
                out[before + at].h = 0.0;
            }
            out.push(rect);
        }
        before = from;
    }
    out.retain(|r| r.h > 0.0);
    out
}

/// Put rects together until `most` are left, those first that add the least to the region.
fn join_most_alike(rects: &mut Vec<Rect>, most: usize) {
    /// A rect is compared with this many after it: the next row, and the other parts of its own.
    const NEAR: usize = 4;
    while rects.len() > most.max(1) {
        let mut best = (f32::INFINITY, 0, 1);
        for a in 0..rects.len() {
            for b in a + 1..rects.len().min(a + 1 + NEAR) {
                let (ra, rb) = (rects[a], rects[b]);
                let both = ra.union(rb);
                let more = both.w * both.h - ra.w * ra.h - rb.w * rb.h;
                if more < best.0 {
                    best = (more, a, b);
                }
            }
        }
        let (_, a, b) = best;
        rects[b] = rects[a].union(rects[b]);
        rects.remove(a);
    }
}

/// `rect`, one pixel larger on each side where the region goes on: at a fractional scale the edge
/// between two shapes lies inside a pixel, and both would cover it only in part.
fn over_seams(bands: &[Band], rect: Rect) -> Rect {
    let covered = |r: Rect| {
        let mut y = r.y;
        for band in bands {
            if band.y1 <= y {
                continue;
            }
            if band.y0 > y || span_around(band, r.x, r.right()).is_none() {
                return false;
            }
            y = band.y1;
            if y >= r.bottom() {
                return true;
            }
        }
        false
    };
    let mut out = rect;
    if covered(Rect::new(out.x - 1.0, out.y, 1.0, out.h)) {
        out = Rect::new(out.x - 1.0, out.y, out.w + 1.0, out.h);
    }
    if covered(Rect::new(out.right(), out.y, 1.0, out.h)) {
        out.w += 1.0;
    }
    if covered(Rect::new(out.x, out.y - 1.0, out.w, 1.0)) {
        out = Rect::new(out.x, out.y - 1.0, out.w, out.h + 1.0);
    }
    if covered(Rect::new(out.x, out.bottom(), out.w, 1.0)) {
        out.h += 1.0;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add(x: f32, y: f32, w: f32, h: f32) -> InputRegionOp {
        InputRegionOp::Add(Rect::new(x, y, w, h))
    }

    /// The rows that a client makes of a round rect: `round` turns an inset into whole pixels.
    fn rows(rect: Rect, radii: [f32; 4], round: fn(f32) -> f32) -> Vec<InputRegionOp> {
        let inset = |r: f32, from_edge: f32| {
            let up = (r - from_edge).max(0.0);
            round(r - (r * r - up * up).max(0.0).sqrt())
        };
        (0..rect.h as usize)
            .map(|row| {
                let (top, bottom) = (row as f32 + 0.5, rect.h - row as f32 - 0.5);
                let left = inset(radii[0], top).max(inset(radii[3], bottom));
                let right = inset(radii[1], top).max(inset(radii[2], bottom));
                add(
                    rect.x + left,
                    rect.y + row as f32,
                    rect.w - left - right,
                    1.0,
                )
            })
            .collect()
    }

    fn near(found: &EffectShape, rect: Rect, radii: [f32; 4]) {
        assert_eq!(found.rect, rect);
        for (a, b) in found.radii.iter().zip(radii) {
            // The rows of a large circle say less of its radius than those of a small one.
            assert!((a - b).abs() <= 1.0 + b * 0.05, "{found:?} for {radii:?}");
        }
    }

    #[test]
    fn plain_rects_stay_as_they_are() {
        let found = blur_shapes(&[add(0.0, 0.0, 400.0, 40.0), add(100.0, 60.0, 50.0, 50.0)]);
        assert_eq!(
            found,
            [
                sharp(Rect::new(0.0, 0.0, 400.0, 40.0)),
                sharp(Rect::new(100.0, 60.0, 50.0, 50.0)),
            ]
        );
        assert!(blur_shapes(&[]).is_empty());
        assert!(blur_shapes(&[add(3.0, 3.0, 0.0, 9.0)]).is_empty());
    }

    #[test]
    fn rows_become_one_round_rect_again() {
        for round in [f32::round, f32::ceil, f32::floor] {
            for radii in [
                [4.0; 4],
                [12.0; 4],
                [20.0; 4],
                [48.0; 4],
                [0.0, 0.0, 24.0, 24.0],
                [16.0, 0.0, 16.0, 0.0],
                [8.0, 30.0, 16.0, 22.0],
            ] {
                let rect = Rect::new(10.0, 7.0, 300.0, 120.0);
                let found = blur_shapes(&rows(rect, radii, round));
                assert_eq!(found.len(), 1, "{radii:?}: {found:?}");
                near(&found[0], rect, radii);
            }
        }
    }

    #[test]
    fn a_pill_and_a_circle_are_found() {
        for (w, h) in [(200.0, 40.0), (41.0, 41.0), (300.0, 300.0)] {
            let rect = Rect::new(0.0, 0.0, w, h);
            let found = blur_shapes(&rows(rect, [h * 0.5; 4], f32::round));
            assert_eq!(found.len(), 1, "{found:?}");
            near(&found[0], rect, [h * 0.5; 4]);
        }
    }

    #[test]
    fn two_cards_keep_their_corners() {
        let cards = [
            Rect::new(0.0, 0.0, 200.0, 100.0),
            Rect::new(220.0, 20.0, 90.0, 60.0),
        ];
        let ops: Vec<_> = cards
            .iter()
            .flat_map(|card| rows(*card, [14.0; 4], f32::round))
            .collect();
        let found = blur_shapes(&ops);
        assert_eq!(found.len(), 2, "{found:?}");
        near(&found[0], cards[0], [14.0; 4]);
        near(&found[1], cards[1], [14.0; 4]);
    }

    fn covers(shapes: &[EffectShape], x: f32, y: f32) -> bool {
        shapes
            .iter()
            .any(|s| s.rect.contains(poise_math::Point::new(x, y)))
    }

    #[test]
    fn a_hole_stays_open() {
        let hole = Rect::new(20.0, 20.0, 60.0, 60.0);
        let found = blur_shapes(&[add(0.0, 0.0, 100.0, 100.0), InputRegionOp::Subtract(hole)]);
        for y in 0..100 {
            for x in 0..100 {
                let (x, y) = (x as f32 + 0.5, y as f32 + 0.5);
                let inside = hole.contains(poise_math::Point::new(x, y));
                assert_eq!(covers(&found, x, y), !inside, "{x} {y}: {found:?}");
            }
        }
    }

    /// A panel that grows out of a bar: its upper corners bend outwards.
    #[test]
    fn corners_that_bend_outwards_are_nearly_right() {
        let r = 24.0_f32;
        let mut ops = Vec::new();
        for row in 0..200 {
            let at = row as f32 + 0.5;
            let out = if at < r {
                (r - (r * r - (r - at) * (r - at)).sqrt()).floor()
            } else {
                0.0
            };
            // Most at the top, none from `r` down.
            ops.push(add(50.0 - out, row as f32, 300.0 + 2.0 * out, 1.0));
        }
        let found = blur_shapes(&ops);
        assert!(found.len() <= MAX_EFFECT_SHAPES);
        let region = crate::InputRegion::Ops(ops);
        let mut wrong = 0;
        for y in 0..200 {
            for x in 0..400 {
                let (x, y) = (x as f32 + 0.5, y as f32 + 0.5);
                let wanted = region.contains(poise_math::Point::new(x, y));
                wrong += usize::from(covers(&found, x, y) != wanted);
            }
        }
        assert!(wrong < 60, "{wrong} pixels: {found:?}");
    }

    #[test]
    fn shapes_that_touch_lap_over_each_other() {
        let found = blur_shapes(&[add(0.0, 0.0, 100.0, 40.0), add(20.0, 40.0, 30.0, 40.0)]);
        assert_eq!(found.len(), 2);
        assert!(found[0].rect.intersection(found[1].rect).is_some());
        assert!(!covers(&found, 60.0, 41.0));
    }

    /// Whatever a client sends, it is answered at once and with few enough shapes.
    #[test]
    fn too_many_rects_are_taken_as_one() {
        let dots: Vec<_> = (0..MAX_OPS + 1)
            .map(|n| add((n % 64) as f32 * 3.0, (n / 64) as f32 * 3.0, 1.0, 1.0))
            .collect();
        assert_eq!(blur_shapes(&dots).len(), 1);
        let few = blur_shapes(&dots[..600]);
        assert!(!few.is_empty() && few.len() <= MAX_EFFECT_SHAPES);
        let all = blur_shapes(&[add(0.0, 0.0, i32::MAX as f32, i32::MAX as f32)]);
        assert_eq!(all.len(), 1);
    }

    #[test]
    fn shapes_end_at_the_surface_and_at_its_corners() {
        let round = EffectShape {
            rect: Rect::new(10.0, 10.0, 200.0, 100.0),
            radii: [20.0; 4],
            feather: 0.0,
        };
        let cut = shapes_within(&[round], (10.0, 40.0), (150.0, 70.0), 0.0);
        assert_eq!(cut.len(), 1);
        assert_eq!(cut[0].rect, Rect::new(0.0, 0.0, 150.0, 70.0));
        assert_eq!(cut[0].radii, [0.0, 0.0, 0.0, 20.0]);

        let all = sharp(Rect::new(0.0, 0.0, 1e9, 1e9));
        let window = shapes_within(&[all], (0.0, 0.0), (300.0, 200.0), 12.0);
        assert_eq!(window[0].rect, Rect::new(0.0, 0.0, 300.0, 200.0));
        assert_eq!(window[0].radii, [12.0; 4]);
        let inner = sharp(Rect::new(50.0, 50.0, 20.0, 20.0));
        let inner = shapes_within(&[inner], (0.0, 0.0), (300.0, 200.0), 12.0);
        assert_eq!(inner[0].radii, [0.0; 4]);
        assert!(shapes_within(&[round], (500.0, 0.0), (300.0, 200.0), 0.0).is_empty());
    }
}
