//! The arrangement of the overview: every workspace of an output as a picture, in rows on it.
//!
//! It depends on the output and on how wide each place is, so a place stays where it is while the
//! workspaces before it stay as they are. A picture is scaled evenly, never stretched. Most have
//! the shape of the output. A strip that is wider than the output is shown whole, so its picture
//! is wider too, and it takes that much more of its row. All pictures have one scale, but for a
//! strip that is too long for a row at that scale: it has a row of its own and is smaller.
//!
//! Opening looks as if the eye steps back: at the start the grid is so near that the picture of
//! one workspace fills the output, and the others lie beyond its edges ([`Grid::near`]). A view
//! part of the way between that and the grid is the same grid from part of the distance.

use poise_desktop::{Motion, View};
use poise_math::{Point, Rect};

/// Free around the grid, and between its pictures.
const MARGIN: f32 = 40.0;
pub const GAP: f32 = 32.0;
/// Below each picture, for its key, name and title.
const LABEL: f32 = 40.0;
/// Between a picture and its label.
const LABEL_GAP: f32 = 8.0;
/// No picture is larger than this part of the output, also when a long strip leaves room for it.
const LARGEST: f32 = 0.5;
const SMALLEST: f32 = 0.01;

/// What a place shows of its workspace, in the workspace's own pixels.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Extent {
    /// How much wider than the output it is: how far its strip can scroll.
    pub more: f32,
    /// How far its strip is scrolled: where the output is on it.
    pub scroll: f32,
}

/// The places on one output.
#[derive(Debug, Clone, PartialEq)]
pub struct Grid {
    output: Rect,
    /// Where each picture is, in the order of the places.
    pub pictures: Vec<Rect>,
    extents: Vec<Extent>,
}

impl Grid {
    /// Places for `extents` on `output`, in `usable`, what the panels leave of it.
    #[must_use]
    pub fn new(output: Rect, usable: Rect, extents: Vec<Extent>) -> Self {
        let area = Rect::new(
            usable.x + MARGIN,
            usable.y + MARGIN,
            (usable.w - 2.0 * MARGIN).max(1.0),
            (usable.h - 2.0 * MARGIN).max(1.0),
        );
        // The largest scale at which the rows fit below each other.
        let fits = |scale: f32, width: f32| {
            Rows::new(output, &extents, scale, (area.w, width)).height <= area.h
        };
        let largest = if extents.len() > 1 { LARGEST } else { 1.0 };
        let scale = largest_that(SMALLEST, largest, |scale| fits(scale, area.w));
        // Then the shortest rows that still do, so that they are about equally long.
        let shorter = largest_that(0.0, area.w, |less| fits(scale, area.w - less));
        let rows = Rows::new(output, &extents, scale, (area.w, area.w - shorter));
        let left = area.x + (area.w - rows.width) / 2.0;
        let top = area.y + (area.h - rows.height) / 2.0;
        let pictures = rows.pictures.iter().map(|p| p.translate(left, top));
        Self {
            output,
            pictures: pictures.collect(),
            extents,
        }
    }

    /// Where the label of place `i` is.
    #[must_use]
    pub fn label(&self, i: usize) -> Rect {
        let p = self.pictures[i];
        Rect::new(p.x, p.bottom() + LABEL_GAP, p.w, LABEL)
    }

    /// How much smaller than the workspace the picture at place `i` is.
    fn scale(&self, i: usize) -> f32 {
        self.pictures[i].h / self.output.h
    }

    /// Where the output is on the picture at place `i`: all of it, but for a strip.
    fn window(&self, i: usize) -> Rect {
        let (p, scale) = (self.pictures[i], self.scale(i));
        let x = p.x + self.extents[i].scroll * scale;
        Rect::new(x, p.y, self.output.w * scale, p.h)
    }

    /// How a workspace is shown at place `i`, a strip as if it were not scrolled. The view scales
    /// around the middle of the output.
    #[must_use]
    pub fn far(&self, i: usize) -> View {
        let (p, middle, scale) = (self.pictures[i], self.output.center(), self.scale(i));
        View {
            offset: Point::new(
                p.x + self.output.w * scale / 2.0 - middle.x,
                p.center().y - middle.y,
            ),
            scale,
            opacity: 1.0,
            motion: Motion::Settle,
        }
    }

    /// How the grid itself is shown from there: what is drawn in it at rest, such as a label,
    /// moves with the pictures. Out of sight, as it is not part of the workspace in front.
    #[must_use]
    pub fn camera(&self, front: usize) -> View {
        let (p, middle) = (self.window(front), self.output.center());
        let scale = 1.0 / self.scale(front);
        View {
            offset: Point::new(
                (middle.x - p.center().x) * scale,
                (middle.y - p.center().y) * scale,
            ),
            scale,
            opacity: 0.0,
            motion: Motion::Settle,
        }
    }

    /// How a workspace at place `i` is shown when the grid is so near that place `front` fills
    /// the output. A strip is not scrolled here either: its place is.
    #[must_use]
    pub fn near(&self, i: usize, front: usize) -> View {
        let (far, camera) = (self.far(i), self.camera(front));
        View {
            offset: Point::new(
                far.offset.x * camera.scale + camera.offset.x,
                far.offset.y * camera.scale + camera.offset.y,
            ),
            scale: far.scale * camera.scale,
            opacity: 1.0,
            motion: Motion::Settle,
        }
    }
}

/// Pictures in rows, from 0, 0.
struct Rows {
    pictures: Vec<Rect>,
    width: f32,
    height: f32,
}

impl Rows {
    /// One after the other at `scale`, in a new row when the last one gets longer than `row`. A
    /// picture wider than `widest` is scaled down to that.
    fn new(output: Rect, extents: &[Extent], scale: f32, (widest, row): (f32, f32)) -> Self {
        let (mut x, mut y, mut width, mut bottom) = (0.0_f32, 0.0, 0.0_f32, 0.0_f32);
        let mut pictures = Vec::with_capacity(extents.len());
        for extent in extents {
            let whole = output.w + extent.more;
            let scale = scale.min(widest / whole);
            let (w, h) = (whole * scale, output.h * scale);
            if x > 0.0 && x + w > row {
                x = 0.0;
                y = bottom + GAP;
            }
            pictures.push(Rect::new(x, y, w, h));
            width = width.max(x + w);
            bottom = bottom.max(y + h + LABEL_GAP + LABEL);
            x += w + GAP;
        }
        Self {
            pictures,
            width,
            height: bottom,
        }
    }
}

/// The largest number from `low` to `high` that is `good`, when all below a good one are. `low`
/// when none is.
fn largest_that(low: f32, high: f32, good: impl Fn(f32) -> bool) -> f32 {
    if good(high) {
        return high;
    }
    let (mut low, mut high) = (low, high);
    for _ in 0..24 {
        let middle = f32::midpoint(low, high);
        if good(middle) {
            low = middle;
        } else {
            high = middle;
        }
    }
    low
}

/// The view `t` of the way from `a` to `b`, moving as `motion`.
#[must_use]
pub fn between(a: View, b: View, t: f32, motion: Motion) -> View {
    let mix = |a: f32, b: f32| a + (b - a) * t;
    View {
        offset: Point::new(mix(a.offset.x, b.offset.x), mix(a.offset.y, b.offset.y)),
        scale: mix(a.scale, b.scale),
        opacity: mix(a.opacity, b.opacity),
        motion,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUT: Rect = Rect::new(100.0, 0.0, 1440.0, 900.0);

    fn plain(usable: Rect, count: usize) -> Grid {
        Grid::new(OUT, usable, vec![Extent::default(); count])
    }

    /// Strips this many outputs wide, scrolled halfway.
    fn strips(wide: &[f32]) -> Grid {
        let extent = |w: &f32| Extent {
            more: OUT.w * (w - 1.0),
            scroll: OUT.w * (w - 1.0) / 2.0,
        };
        Grid::new(OUT, OUT, wide.iter().map(extent).collect())
    }

    fn shown(view: View) -> Rect {
        let (w, h) = (OUT.w * view.scale, OUT.h * view.scale);
        let c = OUT.center();
        Rect::new(
            c.x + view.offset.x - w / 2.0,
            c.y + view.offset.y - h / 2.0,
            w,
            h,
        )
    }

    #[test]
    fn the_places_have_the_shape_of_the_output_and_do_not_overlap() {
        let usable = Rect::new(100.0, 32.0, 1440.0, 868.0);
        for count in 1..=23 {
            let grid = plain(usable, count);
            assert_eq!(grid.pictures.len(), count);
            let all: Vec<Rect> = (0..count)
                .flat_map(|i| [grid.pictures[i], grid.label(i)])
                .collect();
            for (i, a) in all.iter().enumerate() {
                assert!(
                    a.x >= usable.x && a.right() <= usable.right(),
                    "{count}: {a:?}"
                );
                assert!(
                    a.y >= usable.y && a.bottom() <= usable.bottom(),
                    "{count}: {a:?}"
                );
                for b in &all[i + 1..] {
                    assert!(!a.intersects(*b), "{count}: {a:?} {b:?}");
                }
            }
            for p in &grid.pictures {
                assert!((p.w / p.h - OUT.w / OUT.h).abs() < 1e-3);
            }
        }
    }

    #[test]
    fn the_views_put_a_workspace_on_its_place() {
        let grid = plain(OUT, 7);
        for i in 0..7 {
            assert!(shown(grid.far(i)).approx_eq(grid.pictures[i], 0.01));
        }
        // Near, the front one fills the output and no other is in sight.
        for front in 0..7 {
            for i in 0..7 {
                let near = shown(grid.near(i, front));
                if i == front {
                    assert!(near.approx_eq(OUT, 0.01));
                } else {
                    assert!(!near.inset(0.5).intersects(OUT), "{i} by {front}");
                }
            }
        }
    }

    /// On the way the pictures keep the distances of the grid, seen from one point: the gap
    /// between two of them grows with their size.
    #[test]
    fn on_the_way_it_is_one_grid() {
        let grid = plain(OUT, 6);
        for t in [0.1, 0.5, 0.9] {
            let at = |i| shown(between(grid.near(i, 4), grid.far(i), t, Motion::Follow));
            let (a, b) = (at(0), at(1));
            assert!((a.w - b.w).abs() < 0.01);
            // The labels go with them.
            let camera = between(grid.camera(4), View::REST, t, Motion::Follow);
            let at_label = OUT.center().x
                + camera.offset.x
                + (grid.pictures[0].x - OUT.center().x) * camera.scale;
            assert!((at_label - a.x).abs() < 0.1, "{at_label} {a:?}");
            let gap = (b.x - a.right()) / a.w;
            let rest = (grid.pictures[1].x - grid.pictures[0].right()) / grid.pictures[0].w;
            assert!((gap - rest).abs() < 1e-3, "{gap} {rest}");
        }
    }

    /// From one strip a little too wide to many long ones: each is whole, in its row and apart
    /// from the others.
    #[test]
    fn strips_are_shown_whole() {
        let many = [5.0; 12];
        let cases: [&[f32]; 7] = [
            &[1.5, 1.0],
            &[3.0, 1.0, 1.0],
            &[1.0, 10.0, 1.0],
            &[20.0, 1.0],
            &[1.0, 2.0, 1.0, 5.0, 1.0, 1.0, 3.0, 1.0],
            &[5.0, 5.0, 5.0, 5.0, 1.0],
            &many,
        ];
        for wide in cases {
            let grid = strips(wide);
            for (i, p) in grid.pictures.iter().enumerate() {
                let label = grid.label(i);
                assert!(p.x >= OUT.x && p.right() <= OUT.right(), "{wide:?}: {p:?}");
                assert!(p.y >= OUT.y && label.bottom() <= OUT.bottom(), "{wide:?}");
                assert!((p.w / p.h - wide[i] * OUT.w / OUT.h).abs() < 0.01);
                for q in &grid.pictures[i + 1..] {
                    assert!(!p.union(label).intersects(*q), "{wide:?}: {p:?} {q:?}");
                }
            }
        }
        // Three columns of half an output on the strip, or twenty: still windows, not lines.
        assert!(strips(&[1.5, 1.0]).pictures[0].h > 300.0);
        assert!(strips(&[1.0, 10.0, 1.0]).pictures[1].h > 80.0);
    }

    /// A long strip has a row of its own, and does not make the others as small as it is.
    #[test]
    fn a_long_strip_leaves_the_others_large() {
        let grid = strips(&[1.0, 8.0, 1.0]);
        assert!(grid.pictures[0].h > 2.0 * grid.pictures[1].h);
        assert_eq!(grid.pictures[0].h, grid.pictures[2].h);
    }

    /// Near, the output shows the part of the strip that it is scrolled to, and nothing else.
    #[test]
    fn from_a_strip_the_grid_starts_where_it_is_scrolled_to() {
        let grid = strips(&[1.0, 6.0, 1.0, 2.0]);
        for front in 0..4 {
            let scroll = grid.extents[front].scroll;
            let near = shown(grid.near(front, front));
            assert!(near.approx_eq(OUT.translate(-scroll, 0.0), 0.1), "{near:?}");
            for i in (0..4).filter(|i| *i != front) {
                let near = shown(grid.near(i, front));
                let whole = Rect::new(
                    near.x,
                    near.y,
                    near.w * (1.0 + grid.extents[i].more / OUT.w),
                    near.h,
                );
                assert!(
                    !whole.inset(0.5).intersects(OUT),
                    "{i} by {front}: {whole:?}"
                );
            }
        }
    }
}
