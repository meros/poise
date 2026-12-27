//! The shape of a round corner, and how far a point is from it.

use serde::{Deserialize, Serialize};

use crate::geom::{Point, Rect};

/// Continuous rounded-rect / $C^2$ squircle clip shape for SDF evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Squircle {
    pub radius: f32,
    /// Superellipse exponent: `2.0` is a circular corner, `~3.0-4.0` gives a smooth $C^2$ squircle.
    pub exponent: f32,
    /// How far the shape goes on past the top and the bottom of what is cut by it, at most by
    /// what two corners take: then the corners there are square. For the pieces of one round shape.
    #[serde(default)]
    pub past: [f32; 2],
}

impl Squircle {
    #[must_use]
    pub const fn new(radius: f32, exponent: f32) -> Self {
        Self {
            radius,
            exponent,
            past: [0.0; 2],
        }
    }

    /// The same for a piece of a shape that goes on as far as `past` above and below it.
    #[must_use]
    pub fn going_on(self, past: [f32; 2]) -> Self {
        let past = past.map(|p| p.clamp(0.0, 2.0 * self.radius.max(0.0)));
        Self { past, ..self }
    }

    /// The same shape, `k` times as large.
    #[must_use]
    pub fn scaled(self, k: f32) -> Self {
        Self {
            radius: self.radius * k,
            exponent: self.exponent,
            past: self.past.map(|p| p * k),
        }
    }

    /// Radius and exponent as the shaders of plain shapes take them: a negative radius leaves the
    /// top corners square, a negative exponent the bottom ones. A shape that goes on only a
    /// little is taken as the nearer of the two.
    #[must_use]
    pub fn signed(self) -> (f32, f32) {
        let [top, bottom] = self.past.map(|p| p > self.radius * 0.3);
        let sign = |square, v: f32| if square { -v } else { v };
        (sign(top, self.radius), sign(bottom, self.exponent))
    }

    /// Standard Poise $C^2$-feel squircle with given corner radius.
    #[must_use]
    pub const fn smooth(radius: f32) -> Self {
        Self {
            radius,
            exponent: 3.2,
            past: [0.0; 2],
        }
    }

    #[must_use]
    pub fn is_sharp(self) -> bool {
        self.radius <= 0.0
    }

    /// Signed distance to the shape boundary in local coordinates (`< 0` inside, `> 0` outside).
    #[must_use]
    pub fn signed_distance(self, p: Point, rect: Rect) -> f32 {
        let [above, below] = self.past;
        let rect = Rect::new(rect.x, rect.y - above, rect.w, rect.h + above + below);
        let half_w = rect.w * 0.5;
        let half_h = rect.h * 0.5;
        let center = rect.center();
        let dx = (p.x - center.x).abs();
        let dy = (p.y - center.y).abs();

        let r = self.radius.clamp(0.0, half_w.min(half_h));
        if r <= 0.0 {
            let qx = dx - half_w;
            let qy = dy - half_h;
            return qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0);
        }

        let qx = dx - (half_w - r);
        let qy = dy - (half_h - r);
        let n = self.exponent.max(2.0);
        if qx > 0.0 && qy > 0.0 {
            (qx.powf(n) + qy.powf(n)).powf(1.0 / n) - r
        } else {
            qx.max(qy) - r
        }
    }

    #[must_use]
    pub fn contains(self, p: Point, rect: Rect) -> bool {
        (self.past == [0.0; 2] || rect.contains(p)) && self.signed_distance(p, rect) <= 0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shape_can_be_round_on_one_side_only() {
        let rect = Rect::new(10.0, 10.0, 100.0, 40.0);
        let at = |past, x: f32, y: f32| {
            Squircle::new(12.0, 2.0)
                .going_on(past)
                .contains(Point::new(x, y), rect)
        };
        for (corners, top, bottom) in [
            ([0.0, 0.0], false, false),
            ([0.0, 40.0], false, true),
            ([40.0, 0.0], true, false),
        ] {
            assert_eq!(at(corners, 11.0, 11.0), top, "{corners:?}");
            assert_eq!(at(corners, 109.0, 11.0), top, "{corners:?}");
            assert_eq!(at(corners, 11.0, 49.0), bottom, "{corners:?}");
            assert_eq!(at(corners, 109.0, 49.0), bottom, "{corners:?}");
            assert!(!at(corners, 60.0, 5.0) && !at(corners, 60.0, 55.0));
        }
    }

    /// A title that is still growing and the content below it are cut out of one shape.
    #[test]
    fn two_pieces_have_the_corners_of_the_whole() {
        let whole = Rect::new(10.0, 10.0, 100.0, 60.0);
        let shape = Squircle::new(12.0, 3.2);
        for high in [0.0, 2.0, 7.0, 12.0, 30.0] {
            let above = Rect::new(10.0, 10.0, 100.0, high);
            let below = Rect::new(10.0, 10.0 + high, 100.0, 60.0 - high);
            for (x, y) in (0..100).flat_map(|x| (0..60).map(move |y| (x, y))) {
                let p = Point::new(10.5 + x as f32, 10.5 + y as f32);
                let (piece, past) = if p.y < above.bottom() {
                    (above, [0.0, below.h])
                } else {
                    (below, [high, 0.0])
                };
                let cut = shape.going_on(past).contains(p, piece);
                assert_eq!(cut, shape.contains(p, whole), "{high}: {p:?}");
            }
        }
    }

    #[test]
    fn squircle_clips_corners_and_keeps_center() {
        let rect = Rect::new(0.0, 0.0, 100.0, 100.0);
        let sq = Squircle::smooth(20.0);
        assert!(sq.contains(Point::new(50.0, 50.0), rect));
        assert!(sq.contains(Point::new(50.0, 1.0), rect));
        assert!(!sq.contains(Point::new(1.0, 1.0), rect));
        assert!(sq.signed_distance(Point::new(1.0, 1.0), rect) > 0.0);
    }
}
