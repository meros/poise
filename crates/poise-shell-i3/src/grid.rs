//! The arrangement of the overview: every workspace of an output as a picture in a grid on it.
//!
//! It depends on the output and the number of places alone, so a place stays where it is while
//! the workspaces before it stay. A picture is the output scaled evenly, never stretched.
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

/// The places on one output.
#[derive(Debug, Clone, PartialEq)]
pub struct Grid {
    output: Rect,
    /// Where each picture is, in the order of the places. All have the shape of the output.
    pub pictures: Vec<Rect>,
    pub columns: usize,
}

impl Grid {
    /// `count` places on `output`, in `usable`, what the panels leave of it.
    #[must_use]
    pub fn new(output: Rect, usable: Rect, count: usize) -> Self {
        let area = Rect::new(
            usable.x + MARGIN,
            usable.y + MARGIN,
            (usable.w - 2.0 * MARGIN).max(1.0),
            (usable.h - 2.0 * MARGIN).max(1.0),
        );
        let rows_of = |columns: usize| count.div_ceil(columns).max(1);
        // The scale at which that many columns fit.
        let scale_of = |columns: usize| {
            let (columns, rows) = (columns as f32, rows_of(columns) as f32);
            let w = (area.w - GAP * (columns - 1.0)) / columns;
            let h = (area.h - GAP * (rows - 1.0)) / rows - LABEL - LABEL_GAP;
            (w / output.w).min(h / output.h).clamp(0.01, 1.0)
        };
        // The fewest columns of those that show the pictures largest.
        let columns = (1..=count.max(1))
            .rev()
            .max_by(|&a, &b| scale_of(a).total_cmp(&scale_of(b)))
            .unwrap_or(1);
        let (rows, scale) = (rows_of(columns), scale_of(columns));
        let (w, h) = (output.w * scale, output.h * scale);
        let step = (w + GAP, h + LABEL_GAP + LABEL + GAP);
        let left = area.x + (area.w - (step.0 * columns as f32 - GAP)) / 2.0;
        let top = area.y + (area.h - (step.1 * rows as f32 - GAP)) / 2.0;
        let pictures = (0..count).map(|i| {
            Rect::new(
                left + step.0 * (i % columns) as f32,
                top + step.1 * (i / columns) as f32,
                w,
                h,
            )
        });
        Self {
            output,
            pictures: pictures.collect(),
            columns,
        }
    }

    /// Where the label of place `i` is.
    #[must_use]
    pub fn label(&self, i: usize) -> Rect {
        let p = self.pictures[i];
        Rect::new(p.x, p.bottom() + LABEL_GAP, p.w, LABEL)
    }

    /// How a workspace is shown at place `i`. The view scales around the middle of the output.
    #[must_use]
    pub fn far(&self, i: usize) -> View {
        let (p, middle) = (self.pictures[i].center(), self.output.center());
        View {
            offset: Point::new(p.x - middle.x, p.y - middle.y),
            scale: self.pictures[i].w / self.output.w,
            opacity: 1.0,
            motion: Motion::Settle,
        }
    }

    /// How the grid itself is shown from there: what is drawn in it at rest, such as a label,
    /// moves with the pictures. Out of sight, as it is not part of the workspace in front.
    #[must_use]
    pub fn camera(&self, front: usize) -> View {
        let (p, middle) = (self.pictures[front], self.output.center());
        let scale = self.output.w / p.w;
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
    /// the output.
    #[must_use]
    pub fn near(&self, i: usize, front: usize) -> View {
        let (p, front) = (self.pictures[i], self.pictures[front]);
        let scale = self.output.w / front.w;
        View {
            offset: Point::new(
                (p.center().x - front.center().x) * scale,
                (p.center().y - front.center().y) * scale,
            ),
            scale: 1.0,
            opacity: 1.0,
            motion: Motion::Settle,
        }
    }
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
            let grid = Grid::new(OUT, usable, count);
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
        let grid = Grid::new(OUT, OUT, 7);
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
        let grid = Grid::new(OUT, OUT, 6);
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
}
