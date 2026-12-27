//! The shape of a round corner, and how far a point is from it.

use serde::{Deserialize, Serialize};

use crate::geom::{Point, Rect};

/// Continuous rounded-rect / $C^2$ squircle clip shape for SDF evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Squircle {
    pub radius: f32,
    /// Superellipse exponent: `2.0` is a circular corner, `~3.0-4.0` gives a smooth $C^2$ squircle.
    pub exponent: f32,
    /// Which corners are round.
    #[serde(default)]
    pub corners: Corners,
}

/// The round corners of a [`Squircle`]: all of them, or those that a window keeps above or below
/// a straight cut.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Corners {
    #[default]
    All,
    Top,
    Bottom,
}

impl Squircle {
    #[must_use]
    pub const fn new(radius: f32, exponent: f32) -> Self {
        Self {
            radius,
            exponent,
            corners: Corners::All,
        }
    }

    /// The same with only these corners round.
    #[must_use]
    pub const fn only(self, corners: Corners) -> Self {
        Self { corners, ..self }
    }

    /// The same shape, `k` times as large.
    #[must_use]
    pub fn scaled(self, k: f32) -> Self {
        Self {
            radius: self.radius * k,
            ..self
        }
    }

    /// Radius and exponent as the shaders take them: a negative radius leaves the top corners
    /// square, a negative exponent the bottom ones.
    #[must_use]
    pub fn signed(self) -> (f32, f32) {
        match self.corners {
            Corners::All => (self.radius, self.exponent),
            Corners::Top => (self.radius, -self.exponent),
            Corners::Bottom => (-self.radius, self.exponent),
        }
    }

    /// Standard Poise $C^2$-feel squircle with given corner radius.
    #[must_use]
    pub const fn smooth(radius: f32) -> Self {
        Self {
            radius,
            exponent: 3.2,
            corners: Corners::All,
        }
    }

    #[must_use]
    pub fn is_sharp(self) -> bool {
        self.radius <= 0.0
    }

    /// Signed distance to the shape boundary in local coordinates (`< 0` inside, `> 0` outside).
    #[must_use]
    pub fn signed_distance(self, p: Point, rect: Rect) -> f32 {
        // Corners that stay square are those of a shape that goes on past them.
        let more = self.radius.max(0.0);
        let rect = match self.corners {
            Corners::All => rect,
            Corners::Top => Rect::new(rect.x, rect.y, rect.w, rect.h + more),
            Corners::Bottom => Rect::new(rect.x, rect.y - more, rect.w, rect.h + more),
        };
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
        (self.corners == Corners::All || rect.contains(p)) && self.signed_distance(p, rect) <= 0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shape_can_be_round_on_one_side_only() {
        let rect = Rect::new(10.0, 10.0, 100.0, 40.0);
        let at = |c: Corners, x: f32, y: f32| {
            Squircle::new(12.0, 2.0)
                .only(c)
                .contains(Point::new(x, y), rect)
        };
        for (corners, top, bottom) in [
            (Corners::All, false, false),
            (Corners::Top, false, true),
            (Corners::Bottom, true, false),
        ] {
            assert_eq!(at(corners, 11.0, 11.0), top, "{corners:?}");
            assert_eq!(at(corners, 109.0, 11.0), top, "{corners:?}");
            assert_eq!(at(corners, 11.0, 49.0), bottom, "{corners:?}");
            assert_eq!(at(corners, 109.0, 49.0), bottom, "{corners:?}");
            assert!(!at(corners, 60.0, 5.0) && !at(corners, 60.0, 55.0));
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
