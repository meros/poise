//! How a plane is seen: the one place that turns its coordinates into those of the screen and
//! back.

use poise_math::{Point, Rect};

use crate::{Motion, Space, View};

/// Where a camera shows a plane such as a workspace: scaled around `pivot`, then moved.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera {
    /// The point that `scale` scales around: the middle of the output ([`Space::pivot`]).
    pub pivot: Point,
    pub offset: Point,
    pub scale: f32,
    /// How far the plane is scrolled to the left, in its own pixels.
    pub scroll: f32,
}

impl Camera {
    /// The camera that shows `from` on `on`, which has the same shape or shares its left edge.
    #[must_use]
    pub fn showing(from: Rect, on: Rect, pivot: Point) -> Self {
        let scale = on.h / from.h;
        Self {
            pivot,
            offset: Point::new(
                on.x - pivot.x - (from.x - pivot.x) * scale,
                on.y - pivot.y - (from.y - pivot.y) * scale,
            ),
            scale,
            scroll: 0.0,
        }
    }

    /// The same with the plane scrolled to the left by `scroll`.
    #[must_use]
    pub const fn scrolled(self, scroll: f32) -> Self {
        Self { scroll, ..self }
    }

    #[must_use]
    pub fn to_screen(&self, p: Point) -> Point {
        Point::new(
            self.pivot.x + self.offset.x + (p.x - self.scroll - self.pivot.x) * self.scale,
            self.pivot.y + self.offset.y + (p.y - self.pivot.y) * self.scale,
        )
    }

    #[must_use]
    pub fn to_canvas(&self, p: Point) -> Point {
        Point::new(
            (p.x - self.offset.x - self.pivot.x) / self.scale + self.pivot.x + self.scroll,
            (p.y - self.offset.y - self.pivot.y) / self.scale + self.pivot.y,
        )
    }

    #[must_use]
    pub fn rect_to_screen(&self, r: Rect) -> Rect {
        let at = self.to_screen(r.origin());
        Rect::new(at.x, at.y, r.w * self.scale, r.h * self.scale)
    }

    /// What this shows, seen by `next`, which has the same pivot.
    #[must_use]
    pub fn then(&self, next: &Self) -> Self {
        let scrolled = self.offset.x - next.scroll;
        Self {
            offset: Point::new(
                scrolled * next.scale + next.offset.x,
                self.offset.y * next.scale + next.offset.y,
            ),
            scale: self.scale * next.scale,
            ..*self
        }
    }

    /// The view of a space around the same pivot.
    #[must_use]
    pub fn view(&self, opacity: f32, motion: Motion) -> View {
        View {
            offset: Point::new(self.offset.x - self.scroll * self.scale, self.offset.y),
            scale: self.scale,
            opacity,
            motion,
        }
    }
}

impl View {
    /// The camera of this view around `pivot`. A scroll is part of the offset.
    #[must_use]
    pub const fn camera(&self, pivot: Point) -> Camera {
        Camera {
            pivot,
            offset: self.offset,
            scale: self.scale,
            scroll: 0.0,
        }
    }
}

impl Space {
    #[must_use]
    pub const fn camera(&self) -> Camera {
        self.view.camera(self.pivot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUT: Rect = Rect::new(100.0, 50.0, 1200.0, 800.0);

    fn near(a: Point, b: Point) -> bool {
        (a.x - b.x).abs() < 0.01 && (a.y - b.y).abs() < 0.01
    }

    fn some() -> [Camera; 3] {
        let picture = Rect::new(300.0, 200.0, 300.0, 200.0);
        let small = Camera::showing(OUT, picture, OUT.center());
        let moved = Camera {
            offset: Point::new(-400.0, 30.0),
            ..Camera::showing(OUT, OUT, OUT.center())
        };
        [small, small.scrolled(250.0), moved]
    }

    #[test]
    fn a_picture_shows_the_output() {
        let picture = Rect::new(300.0, 200.0, 300.0, 200.0);
        let camera = Camera::showing(OUT, picture, OUT.center());
        assert!(camera.rect_to_screen(OUT).approx_eq(picture, 0.01));
        // Scrolled, what lies to the right comes there.
        let next = OUT.translate(OUT.w, 0.0);
        assert!((camera.scrolled(OUT.w).rect_to_screen(next)).approx_eq(picture, 0.01));
    }

    #[test]
    fn a_point_comes_back() {
        for camera in some() {
            for p in [OUT.origin(), Point::new(-20.0, 900.0), OUT.center()] {
                assert!(near(camera.to_canvas(camera.to_screen(p)), p));
            }
        }
    }

    #[test]
    fn two_cameras_are_one_and_a_view_is_the_same_camera() {
        let p = Point::new(333.0, 444.0);
        for a in some() {
            let view = a.view(1.0, Motion::Settle).camera(a.pivot);
            assert!(near(view.to_screen(p), a.to_screen(p)));
            for b in some() {
                assert!(near(a.then(&b).to_screen(p), b.to_screen(a.to_screen(p))));
            }
        }
    }
}
