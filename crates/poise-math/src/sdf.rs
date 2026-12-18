use serde::{Deserialize, Serialize};

use crate::geom::{Point, Rect};

/// Continuous rounded-rect / $C^2$ squircle clip shape for SDF evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Squircle {
    pub radius: f32,
    /// Superellipse exponent: `2.0` is a circular corner, `~3.0-4.0` gives a smooth $C^2$ squircle.
    pub exponent: f32,
}

impl Squircle {
    pub const SHARP: Self = Self {
        radius: 0.0,
        exponent: 2.0,
    };

    #[must_use]
    pub const fn new(radius: f32, exponent: f32) -> Self {
        Self { radius, exponent }
    }

    /// Standard Poise $C^2$-feel squircle with given corner radius.
    #[must_use]
    pub const fn smooth(radius: f32) -> Self {
        Self {
            radius,
            exponent: 3.2,
        }
    }

    #[must_use]
    pub fn is_sharp(self) -> bool {
        self.radius <= 0.0
    }

    /// Signed distance to the shape boundary in local coordinates (`< 0` inside, `> 0` outside).
    #[must_use]
    pub fn signed_distance(self, p: Point, rect: Rect) -> f32 {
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
        self.signed_distance(p, rect) <= 0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
