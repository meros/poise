//! What a partial frame draws again: damage in physical pixels, the band around it that a blur
//! reads, and the damage of earlier frames for swapchain buffer ages. Both renderers use it.

use std::collections::VecDeque;

use poise_math::Rect;

use crate::geometry::op_physical_bounds;
use crate::graph::{DrawOp, PassKind, RenderGraph};

/// Each blur or glass of a frame that reads the scene around where it draws: its physical
/// footprint and how far beyond it the read reaches, as `draw_backdrop_blur` and
/// `draw_liquid_glass` grow their regions. The xray blur reads a cache made from a full frame.
pub fn partial_backdrop_reads(
    graph: &RenderGraph,
    origin_x: f32,
    origin_y: f32,
    scale: f32,
) -> Vec<(Rect, f32)> {
    let mut reads = Vec::new();
    for pass in &graph.passes {
        let PassKind::MainComposite { ops } = &pass.kind else {
            continue;
        };
        for op in ops {
            let reach = match op {
                DrawOp::BackdropBlurOverlay {
                    blur,
                    xray: false,
                    opacity,
                    ..
                } if *opacity > 0.001 => blur.reach() + 16.0,
                DrawOp::LiquidGlassOverlay { material, .. } => {
                    material.backdrop_reach() * scale + 16.0
                }
                _ => continue,
            };
            if let Some(footprint) = op_physical_bounds(op, origin_x, origin_y, scale)
                && !footprint.is_empty()
            {
                reads.push((footprint, reach));
            }
        }
    }
    reads
}

/// The size, in whole output pixels, of the largest region a blur or glass of this frame reads:
/// what the blur and glass targets must hold (`targets::RegionSize`). The whole output when an
/// x-ray blur is drawn, whose cache is made from all of it; `None` when nothing reads.
pub fn backdrop_need(
    graph: &RenderGraph,
    origin_x: f32,
    origin_y: f32,
    scale: f32,
    (out_w, out_h): (i32, i32),
) -> Option<(i32, i32)> {
    let full = Rect::new(0.0, 0.0, out_w as f32, out_h as f32);
    let mut need: Option<(i32, i32)> = None;
    for pass in &graph.passes {
        let (PassKind::MainComposite { ops } | PassKind::OffscreenGroup { ops, .. }) = &pass.kind
        else {
            continue;
        };
        for op in ops {
            let reach = match op {
                DrawOp::BackdropBlurOverlay { xray: true, .. } => return Some((out_w, out_h)),
                DrawOp::BackdropBlurOverlay { blur, .. } => blur.reach() + 16.0,
                DrawOp::LiquidGlassOverlay { material, .. } => {
                    material.backdrop_margin() * scale + 16.0
                }
                _ => continue,
            };
            // A little more than the draws grow their regions by: they round outwards.
            if let Some(footprint) = op_physical_bounds(op, origin_x, origin_y, scale)
                && let Some(region) = footprint.expand(reach + 4.0).intersection(full)
            {
                let size = (region.w.ceil() as i32 + 1, region.h.ceil() as i32 + 1);
                need = Some(need.map_or(size, |n| (n.0.max(size.0), n.1.max(size.1))));
            }
        }
    }
    need
}

/// The damage `slice` snapped out to whole pixels, and that grown by the reach of every read
/// that meets it, when any does. A read is counted once the grown rectangle meets it, and its
/// reach adds to the others', since a blur above a blur reads what the lower one drew.
pub fn blur_band(
    slice: Rect,
    reads: &[(Rect, f32)],
    out_w: i32,
    out_h: i32,
) -> Option<(Rect, Rect)> {
    if reads.is_empty() {
        return None;
    }
    let full = Rect::new(0.0, 0.0, out_w as f32, out_h as f32);
    let snap_out = |r: Rect| -> Option<Rect> {
        let (x0, y0) = (r.x.floor().max(0.0), r.y.floor().max(0.0));
        let (x1, y1) = (r.right().ceil().min(full.w), r.bottom().ceil().min(full.h));
        (x1 > x0 && y1 > y0).then(|| Rect::new(x0, y0, x1 - x0, y1 - y0))
    };
    let inner = snap_out(slice)?;
    let mut counted = vec![false; reads.len()];
    let mut margin = 0.0f32;
    loop {
        let grown = inner.expand(margin);
        let mut added = false;
        for (i, (footprint, reach)) in reads.iter().enumerate() {
            if !counted[i] && footprint.expand(*reach).intersects(grown) {
                counted[i] = true;
                margin += *reach;
                added = true;
            }
        }
        if !added {
            break;
        }
    }
    if margin <= 0.0 {
        return None;
    }
    let grown = snap_out(inner.expand(margin.ceil()))?;
    (grown != inner).then_some((inner, grown))
}

/// `grown` without `inner` as at most four rectangles: the rows above and below, then the
/// columns left and right of `inner`.
pub fn band_strips(inner: Rect, grown: Rect) -> impl Iterator<Item = Rect> {
    let top = Rect::new(grown.x, grown.y, grown.w, inner.y - grown.y);
    let bottom = Rect::new(
        grown.x,
        inner.bottom(),
        grown.w,
        grown.bottom() - inner.bottom(),
    );
    let left = Rect::new(grown.x, inner.y, inner.x - grown.x, inner.h);
    let right = Rect::new(
        inner.right(),
        inner.y,
        grown.right() - inner.right(),
        inner.h,
    );
    [top, bottom, left, right]
        .into_iter()
        .filter(|r| r.w > 0.0 && r.h > 0.0)
}

/// Clamp logical damage rects into output-relative physical pixel rects, joining those that cost
/// few more pixels joined ([`join_slices`]), into a bounded list (`<= 8` rects; if more than
/// 8, collapses to their bounding union to avoid draw-call fanout).
#[must_use]
pub fn physical_damage_rects(
    logical_damage: &[Rect],
    output_rect: Rect,
    scale: f32,
    out_w: i32,
    out_h: i32,
) -> Vec<Rect> {
    let full = Rect::new(0.0, 0.0, out_w as f32, out_h as f32);
    let mut rects = Vec::with_capacity(logical_damage.len());
    for d in logical_damage {
        let Some(clipped) = d.intersection(output_rect) else {
            continue;
        };
        // Round each edge outward on its own: flooring the origin and ceiling the size apart
        // would drop the last pixel of a damage rect whose far edge is fractional.
        let x0 = ((clipped.x - output_rect.x) * scale).floor();
        let y0 = ((clipped.y - output_rect.y) * scale).floor();
        let x1 = ((clipped.right() - output_rect.x) * scale).ceil();
        let y1 = ((clipped.bottom() - output_rect.y) * scale).ceil();
        let phys = Rect::new(x0, y0, x1 - x0, y1 - y0);
        if let Some(bounded) = phys.intersection(full)
            && !bounded.is_empty()
        {
            rects.push(bounded);
        }
    }
    join_slices(&mut rects);
    if rects.len() > 8 {
        let mut union = rects[0];
        for r in &rects[1..] {
            union = union.union(*r);
        }
        return vec![union];
    }
    rects
}

/// Most pixels a join may add, as a share of what the two rectangles cover apart.
const JOIN_SLACK: f32 = 1.25;

/// Join two rectangles while their bounding box covers at most [`JOIN_SLACK`] times the pixels
/// they cover together (nested, mostly overlapping or touching ones), until none do. A renderer
/// draws each rectangle as its own slice and runs every op under it again, so overlapping slices
/// cost the CPU twice and the GPU the overlap twice; thin strips that cross or meet in an L stay
/// apart, since their bounding box would draw and blur much more than they do.
fn join_slices(rects: &mut Vec<Rect>) {
    let area = |r: Rect| r.w * r.h;
    let mut i = 0;
    while i < rects.len() {
        let mut joined = false;
        let mut j = i + 1;
        while j < rects.len() {
            let (a, b) = (rects[i], rects[j]);
            let both = a.union(b);
            let overlap = a.intersection(b).map_or(0.0, area);
            if area(both) <= JOIN_SLACK * (area(a) + area(b) - overlap) {
                rects[i] = both;
                rects.swap_remove(j);
                joined = true;
            } else {
                j += 1;
            }
        }
        // A grown rectangle may now meet one it was tested against before.
        i = if joined { 0 } else { i + 1 };
    }
}

/// Returns `true` if `rects` effectively covers the entire `(out_w, out_h)` output.
#[must_use]
pub fn damage_covers_full_output(rects: &[Rect], out_w: i32, out_h: i32) -> bool {
    let full = Rect::new(0.0, 0.0, out_w as f32, out_h as f32);
    rects.iter().any(|r| {
        r.x <= 0.5 && r.y <= 0.5 && r.right() >= full.w - 0.5 && r.bottom() >= full.h - 0.5
    })
}

const MAX_DAMAGE_HISTORY: usize = 8;

/// The physical damage of an output's last frames, newest first, for swapchain buffer ages.
#[derive(Debug, Default)]
pub struct DamageHistory(VecDeque<Vec<Rect>>);

impl DamageHistory {
    /// Compute the swapchain present damage by unioning `current_damage` with the previous
    /// `buffer_age - 1` frames. Returns `None` when a full present is needed.
    #[must_use]
    pub fn present_damage(
        &self,
        current_damage: &[Rect],
        buffer_age: u8,
        scene_was_full: bool,
    ) -> Option<Vec<Rect>> {
        if scene_was_full || buffer_age == 0 {
            return None;
        }
        let prior_frames = usize::from(buffer_age).saturating_sub(1);
        if prior_frames > self.0.len() {
            return None;
        }
        let mut combined: Vec<Rect> = current_damage.to_vec();
        for past in self.0.iter().take(prior_frames) {
            combined.extend_from_slice(past);
        }
        Some(combined)
    }

    pub fn push(&mut self, rects: Vec<Rect>) {
        if self.0.len() >= MAX_DAMAGE_HISTORY {
            self.0.pop_back();
        }
        self.0.push_front(rects);
    }
}

#[cfg(test)]
mod tests {
    use super::{Rect, band_strips, blur_band, physical_damage_rects};

    /// Overlapping slices each run every op under them again: they are drawn as one, and a slice
    /// inside another, or the same one twice, adds no slice.
    #[test]
    fn overlapping_and_nested_slices_are_joined() {
        let output = Rect::new(0.0, 0.0, 1000.0, 800.0);
        let damage = [
            Rect::new(0.0, 0.0, 400.0, 300.0),
            Rect::new(300.0, 0.0, 400.0, 300.0),
            Rect::new(50.0, 50.0, 10.0, 10.0),
            Rect::new(50.0, 50.0, 10.0, 10.0),
        ];
        let slices = physical_damage_rects(&damage, output, 1.0, 1000, 800);
        assert_eq!(slices, vec![Rect::new(0.0, 0.0, 700.0, 300.0)]);
    }

    /// Two slices far apart stay two: joined they would draw the empty space between them.
    #[test]
    fn distant_slices_stay_apart() {
        let output = Rect::new(0.0, 0.0, 1000.0, 800.0);
        let damage = [
            Rect::new(0.0, 0.0, 100.0, 100.0),
            Rect::new(800.0, 600.0, 100.0, 100.0),
        ];
        let slices = physical_damage_rects(&damage, output, 1.0, 1000, 800);
        assert_eq!(slices.len(), 2, "{slices:?}");
    }

    /// Thin strips that cross, or meet in an L (a large window's border at a focus change), stay
    /// apart: their bounding box would draw and blur most of the output.
    #[test]
    fn crossing_and_corner_strips_stay_apart() {
        let output = Rect::new(0.0, 0.0, 1920.0, 1080.0);
        let cross = [
            Rect::new(0.0, 500.0, 1920.0, 20.0),
            Rect::new(900.0, 0.0, 20.0, 1080.0),
        ];
        let slices = physical_damage_rects(&cross, output, 1.0, 1920, 1080);
        assert_eq!(slices.len(), 2, "{slices:?}");

        // The four border strips of a window over most of the output.
        let border = [
            Rect::new(10.0, 10.0, 1900.0, 4.0),
            Rect::new(10.0, 1066.0, 1900.0, 4.0),
            Rect::new(10.0, 10.0, 4.0, 1060.0),
            Rect::new(1906.0, 10.0, 4.0, 1060.0),
        ];
        let slices = physical_damage_rects(&border, output, 1.0, 1920, 1080);
        let drawn: f32 = slices.iter().map(|r| r.w * r.h).sum();
        assert_eq!(slices.len(), 4, "{slices:?}");
        let strips: f32 = border.iter().map(|r| r.w * r.h).sum();
        assert!(drawn <= strips, "{drawn} pixels for strips of {strips}");
    }

    /// Two slices that share an edge cost no more pixels as one.
    #[test]
    fn touching_slices_are_joined() {
        let output = Rect::new(0.0, 0.0, 1000.0, 800.0);
        let damage = [
            Rect::new(0.0, 0.0, 100.0, 100.0),
            Rect::new(100.0, 0.0, 100.0, 100.0),
        ];
        let slices = physical_damage_rects(&damage, output, 1.0, 1000, 800);
        assert_eq!(slices, vec![Rect::new(0.0, 0.0, 200.0, 100.0)]);
    }

    /// A join that grows a slice into one tested before is joined with it too.
    #[test]
    fn a_grown_slice_joins_an_earlier_one() {
        let output = Rect::new(0.0, 0.0, 1000.0, 800.0);
        let damage = [
            Rect::new(0.0, 200.0, 100.0, 100.0),
            Rect::new(400.0, 0.0, 100.0, 100.0),
            Rect::new(0.0, 0.0, 450.0, 250.0),
        ];
        let slices = physical_damage_rects(&damage, output, 1.0, 1000, 800);
        assert_eq!(slices, vec![Rect::new(0.0, 0.0, 500.0, 300.0)]);
    }

    #[test]
    fn a_slice_far_from_every_blur_is_drawn_as_it_is() {
        let reads = [(Rect::new(500.0, 500.0, 100.0, 100.0), 40.0)];
        assert_eq!(
            blur_band(Rect::new(10.0, 10.0, 20.0, 20.0), &reads, 1000, 800),
            None
        );
        assert_eq!(
            blur_band(Rect::new(10.0, 10.0, 20.0, 20.0), &[], 1000, 800),
            None
        );
    }

    #[test]
    fn a_slice_a_blur_reads_grows_by_its_reach_snapped_out_and_clamped() {
        let reads = [(Rect::new(100.0, 30.0, 300.0, 300.0), 40.0)];
        let (inner, grown) =
            blur_band(Rect::new(110.5, 20.25, 20.0, 20.0), &reads, 1000, 800).unwrap();
        assert_eq!(inner, Rect::new(110.0, 20.0, 21.0, 21.0));
        assert_eq!(grown, Rect::new(70.0, 0.0, 101.0, 81.0));
    }

    #[test]
    fn stacked_blurs_add_their_reach_once_the_grown_slice_meets_them() {
        // The second read is out of reach of the slice, but within reach of it grown by the first.
        let reads = [
            (Rect::new(100.0, 100.0, 50.0, 50.0), 30.0),
            (Rect::new(195.0, 100.0, 50.0, 50.0), 20.0),
        ];
        let (_, grown) = blur_band(Rect::new(140.0, 120.0, 10.0, 10.0), &reads, 1000, 800).unwrap();
        assert_eq!(grown, Rect::new(90.0, 70.0, 110.0, 110.0));
    }

    #[test]
    fn strips_tile_the_band_exactly() {
        let inner = Rect::new(50.0, 40.0, 20.0, 10.0);
        let grown = Rect::new(30.0, 30.0, 60.0, 40.0);
        let strips: Vec<Rect> = band_strips(inner, grown).collect();
        let area: f32 = strips.iter().map(|r| r.w * r.h).sum();
        assert_eq!(area, grown.w * grown.h - inner.w * inner.h);
        for (i, a) in strips.iter().enumerate() {
            assert!(a.intersection(inner).is_none(), "{a:?} overlaps the slice");
            for b in &strips[i + 1..] {
                assert!(a.intersection(*b).is_none(), "{a:?} overlaps {b:?}");
            }
        }
        // A slice at the output's edge leaves no strip on that side.
        assert_eq!(band_strips(grown, grown).count(), 0);
    }
}
