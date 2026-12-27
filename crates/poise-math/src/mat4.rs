//! Transforms: in the plane, and as 4x4 matrices for the renderers.

use serde::{Deserialize, Serialize};

use crate::geom::{Point, Rect};

/// Compact 2D affine transformation matrix:
/// ```text
/// [ a  c  tx ]
/// [ b  d  ty ]
/// [ 0  0   1 ]
/// ```
/// Used as a fast path for 2D scene-graph nodes without perspective or 3D tilt.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Affine2D {
    pub a: f32,
    pub b: f32,
    pub c: f32,
    pub d: f32,
    pub tx: f32,
    pub ty: f32,
}

impl Default for Affine2D {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Affine2D {
    pub const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        tx: 0.0,
        ty: 0.0,
    };

    #[must_use]
    pub const fn translation(tx: f32, ty: f32) -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            tx,
            ty,
        }
    }

    #[must_use]
    pub const fn scale(sx: f32, sy: f32) -> Self {
        Self {
            a: sx,
            b: 0.0,
            c: 0.0,
            d: sy,
            tx: 0.0,
            ty: 0.0,
        }
    }

    #[must_use]
    pub fn scale_around(sx: f32, sy: f32, pivot: Point) -> Self {
        Self::translation(pivot.x, pivot.y)
            * Self::scale(sx, sy)
            * Self::translation(-pivot.x, -pivot.y)
    }

    #[must_use]
    pub fn rotation(radians: f32) -> Self {
        let (s, c) = radians.sin_cos();
        Self {
            a: c,
            b: s,
            c: -s,
            d: c,
            tx: 0.0,
            ty: 0.0,
        }
    }

    #[must_use]
    pub const fn to_mat4(self) -> Mat4 {
        Mat4 {
            cols: [
                [self.a, self.b, 0.0, 0.0],
                [self.c, self.d, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [self.tx, self.ty, 0.0, 1.0],
            ],
        }
    }

    #[must_use]
    pub fn mul_affine(self, rhs: Self) -> Self {
        Self {
            a: self.a * rhs.a + self.c * rhs.b,
            b: self.b * rhs.a + self.d * rhs.b,
            c: self.a * rhs.c + self.c * rhs.d,
            d: self.b * rhs.c + self.d * rhs.d,
            tx: self.a * rhs.tx + self.c * rhs.ty + self.tx,
            ty: self.b * rhs.tx + self.d * rhs.ty + self.ty,
        }
    }

    #[must_use]
    pub fn transform_point(self, p: Point) -> Point {
        Point::new(
            self.a * p.x + self.c * p.y + self.tx,
            self.b * p.x + self.d * p.y + self.ty,
        )
    }

    /// Analytic 2×2 affine inverse computed in `f64` for numerical stability.
    #[must_use]
    pub fn inverse(self) -> Option<Self> {
        let a = f64::from(self.a);
        let b = f64::from(self.b);
        let c = f64::from(self.c);
        let d = f64::from(self.d);
        let tx = f64::from(self.tx);
        let ty = f64::from(self.ty);
        let det = a * d - b * c;
        if !det.is_finite() || det.abs() < 1e-12 {
            return None;
        }
        let inv_det = 1.0 / det;
        let ia = d * inv_det;
        let ib = -b * inv_det;
        let ic = -c * inv_det;
        let id = a * inv_det;
        let itx = -(ia * tx + ic * ty);
        let ity = -(ib * tx + id * ty);
        Some(Self {
            a: ia as f32,
            b: ib as f32,
            c: ic as f32,
            d: id as f32,
            tx: itx as f32,
            ty: ity as f32,
        })
    }

    #[must_use]
    pub fn inverse_transform_point(self, p: Point) -> Option<Point> {
        let a = f64::from(self.a);
        let b = f64::from(self.b);
        let c = f64::from(self.c);
        let d = f64::from(self.d);
        let det = a * d - b * c;
        if !det.is_finite() || det.abs() < 1e-12 {
            return None;
        }
        let dx = f64::from(p.x) - f64::from(self.tx);
        let dy = f64::from(p.y) - f64::from(self.ty);
        let inv_det = 1.0 / det;
        let u = (d * dx - c * dy) * inv_det;
        let v = (-b * dx + a * dy) * inv_det;
        if u.is_finite() && v.is_finite() {
            Some(Point::new(u as f32, v as f32))
        } else {
            None
        }
    }

    /// Exact axis-aligned bounding box of `rect` after this 2D affine transform.
    #[must_use]
    pub fn transform_rect_aabb(self, rect: Rect) -> Rect {
        let corners = [
            self.transform_point(Point::new(rect.x, rect.y)),
            self.transform_point(Point::new(rect.right(), rect.y)),
            self.transform_point(Point::new(rect.right(), rect.bottom())),
            self.transform_point(Point::new(rect.x, rect.bottom())),
        ];
        aabb_of_points(&corners)
    }

    /// Magnitudes of the transformed local X and Y basis vectors `(sx, sy)`.
    #[must_use]
    pub fn approx_scale(self) -> (f32, f32) {
        (self.a.hypot(self.b), self.c.hypot(self.d))
    }

    #[must_use]
    pub fn approx_eq(self, other: Self, eps: f32) -> bool {
        (self.a - other.a).abs() <= eps
            && (self.b - other.b).abs() <= eps
            && (self.c - other.c).abs() <= eps
            && (self.d - other.d).abs() <= eps
            && (self.tx - other.tx).abs() <= eps
            && (self.ty - other.ty).abs() <= eps
    }
}

impl std::ops::Mul for Affine2D {
    type Output = Self;

    fn mul(self, rhs: Self) -> Self::Output {
        self.mul_affine(rhs)
    }
}

/// Column-major 4x4 transformation matrix.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Mat4 {
    pub cols: [[f32; 4]; 4],
}

impl Default for Mat4 {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Mat4 {
    pub const IDENTITY: Self = Self {
        cols: [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ],
    };

    #[must_use]
    pub const fn translation(tx: f32, ty: f32, tz: f32) -> Self {
        Self {
            cols: [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [tx, ty, tz, 1.0],
            ],
        }
    }

    #[must_use]
    pub const fn scale(sx: f32, sy: f32, sz: f32) -> Self {
        Self {
            cols: [
                [sx, 0.0, 0.0, 0.0],
                [0.0, sy, 0.0, 0.0],
                [0.0, 0.0, sz, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ],
        }
    }

    #[must_use]
    pub fn rotation_x(radians: f32) -> Self {
        let (s, c) = radians.sin_cos();
        Self {
            cols: [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, c, s, 0.0],
                [0.0, -s, c, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ],
        }
    }

    #[must_use]
    pub fn rotation_y(radians: f32) -> Self {
        let (s, c) = radians.sin_cos();
        Self {
            cols: [
                [c, 0.0, -s, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [s, 0.0, c, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ],
        }
    }

    #[must_use]
    pub fn rotation_z(radians: f32) -> Self {
        let (s, c) = radians.sin_cos();
        Self {
            cols: [
                [c, s, 0.0, 0.0],
                [-s, c, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ],
        }
    }

    /// CSS/compositor perspective projection along the Z axis with focal distance `distance`.
    #[must_use]
    pub fn perspective_z(distance: f32) -> Self {
        let inv_d = if distance.abs() > 1e-6 {
            -1.0 / distance
        } else {
            0.0
        };
        Self {
            cols: [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, inv_d],
                [0.0, 0.0, 0.0, 1.0],
            ],
        }
    }

    /// Scale around an arbitrary 2D pivot point.
    #[must_use]
    pub fn scale_around(sx: f32, sy: f32, pivot: Point) -> Self {
        Self::translation(pivot.x, pivot.y, 0.0)
            * Self::scale(sx, sy, 1.0)
            * Self::translation(-pivot.x, -pivot.y, 0.0)
    }

    #[must_use]
    pub fn mul_mat4(self, rhs: Self) -> Self {
        let mut out = [[0.0_f32; 4]; 4];
        for (c, out_col) in out.iter_mut().enumerate() {
            for (r, cell) in out_col.iter_mut().enumerate() {
                *cell = self.cols[0][r] * rhs.cols[c][0]
                    + self.cols[1][r] * rhs.cols[c][1]
                    + self.cols[2][r] * rhs.cols[c][2]
                    + self.cols[3][r] * rhs.cols[c][3];
            }
        }
        Self { cols: out }
    }

    /// Extract a 2D affine fast-path representation when this matrix has no perspective
    /// projection (`[0, 0, *, 1]` bottom row on the $z=0$ plane).
    #[must_use]
    pub fn to_affine_2d(self) -> Option<Affine2D> {
        // Leaving out a perspective term moves a point by the term times the square of its distance
        // from the origin: 1e-6 is 4 px at 2000 px, this is 0.01 px at 10000.
        let perspective = 1e-10;
        if self.cols[0][3].abs() <= perspective
            && self.cols[1][3].abs() <= perspective
            && (self.cols[3][3] - 1.0).abs() <= 1e-6
        {
            Some(Affine2D {
                a: self.cols[0][0],
                b: self.cols[0][1],
                c: self.cols[1][0],
                d: self.cols[1][1],
                tx: self.cols[3][0],
                ty: self.cols[3][1],
            })
        } else {
            None
        }
    }

    /// Approximate 2D presentation scale factors `(sx, sy)` of the local X and Y basis vectors
    /// at the origin on the $z = 0$ plane.
    #[must_use]
    pub fn approx_2d_scale(&self) -> (f32, f32) {
        if let Some(aff) = self.to_affine_2d() {
            return aff.approx_scale();
        }
        let o = self.transform_point_2d(Point::ZERO);
        let px = self.transform_point_2d(Point::new(1.0, 0.0));
        let py = self.transform_point_2d(Point::new(0.0, 1.0));
        (o.distance_to(px), o.distance_to(py))
    }

    #[must_use]
    pub fn transform_point_2d(self, p: Point) -> Point {
        let x = self.cols[0][0] * p.x + self.cols[1][0] * p.y + self.cols[3][0];
        let y = self.cols[0][1] * p.x + self.cols[1][1] * p.y + self.cols[3][1];
        let w = self.cols[0][3] * p.x + self.cols[1][3] * p.y + self.cols[3][3];
        if w.abs() > 1e-6 && (w - 1.0).abs() > 1e-6 {
            Point::new(x / w, y / w)
        } else {
            Point::new(x, y)
        }
    }

    /// Exact 3D ray-plane unprojection onto the local $z = 0$ surface plane.
    ///
    /// Given a 2D world/screen point `(world.x, world.y)`, finds the exact local point
    /// `(u, v, 0, 1)` whose projective image `M * (u, v, 0, 1)^T` divides to `(world.x, world.y)`.
    ///
    /// Handles:
    /// - 2D affine transforms (fast path via `Affine2D`)
    /// - Arbitrary 3D rotations (X/Y/Z) where the surface tilts out of $z_{\text{world}} = 0$
    /// - Perspective projections (rejecting singular horizons and behind-camera $w \le 0$)
    /// - Orthographic flattening matrices that are singular as 4×4 matrices yet invertible on $z = 0$
    #[must_use]
    pub fn unproject_to_z0(&self, world: Point) -> Option<Point> {
        if let Some(aff) = self.to_affine_2d() {
            return aff.inverse_transform_point(world);
        }

        // Solve the exact 2x2 planar homography system in f64:
        //   (m00 - x*m03)*u + (m10 - x*m13)*v = x*m33 - m30
        //   (m01 - y*m03)*u + (m11 - y*m13)*v = y*m33 - m31
        let x = f64::from(world.x);
        let y = f64::from(world.y);
        let m00 = f64::from(self.cols[0][0]);
        let m01 = f64::from(self.cols[0][1]);
        let m03 = f64::from(self.cols[0][3]);
        let m10 = f64::from(self.cols[1][0]);
        let m11 = f64::from(self.cols[1][1]);
        let m13 = f64::from(self.cols[1][3]);
        let m30 = f64::from(self.cols[3][0]);
        let m31 = f64::from(self.cols[3][1]);
        let m33 = f64::from(self.cols[3][3]);

        let a11 = m00 - x * m03;
        let a12 = m10 - x * m13;
        let b1 = x * m33 - m30;
        let a21 = m01 - y * m03;
        let a22 = m11 - y * m13;
        let b2 = y * m33 - m31;

        let det = a11 * a22 - a12 * a21;
        if !det.is_finite() || det.abs() < 1e-12 {
            return None;
        }
        let inv_det = 1.0 / det;
        let u = (b1 * a22 - a12 * b2) * inv_det;
        let v = (a11 * b2 - b1 * a21) * inv_det;
        if !u.is_finite() || !v.is_finite() {
            return None;
        }

        // Verify the unprojected point sits in front of the projective camera (positive w).
        let w = m03 * u + m13 * v + m33;
        if !w.is_finite() || w <= 1e-6 {
            return None;
        }

        Some(Point::new(u as f32, v as f32))
    }

    /// Compute the exact world-space axis-aligned bounding box of `rect` on the $z = 0$ plane.
    #[must_use]
    pub fn transform_rect_aabb(&self, rect: Rect) -> Rect {
        if self.is_pure_2d_translation() {
            return Rect::new(
                rect.x + self.cols[3][0],
                rect.y + self.cols[3][1],
                rect.w.max(0.0),
                rect.h.max(0.0),
            );
        }
        if let Some(aff) = self.to_affine_2d() {
            return aff.transform_rect_aabb(rect);
        }
        let corners = [
            self.transform_point_2d(Point::new(rect.x, rect.y)),
            self.transform_point_2d(Point::new(rect.right(), rect.y)),
            self.transform_point_2d(Point::new(rect.right(), rect.bottom())),
            self.transform_point_2d(Point::new(rect.x, rect.bottom())),
        ];
        aabb_of_points(&corners)
    }

    /// General 4x4 matrix inversion via Gauss-Jordan elimination.
    #[must_use]
    pub fn inverse(self) -> Option<Self> {
        // Convert column-major to row-major augmented [A | I].
        let mut a = [[0.0_f64; 8]; 4];
        for (r, row) in a.iter_mut().enumerate() {
            for (c, col_arr) in self.cols.iter().enumerate() {
                row[c] = f64::from(col_arr[r]);
            }
            row[4 + r] = 1.0;
        }

        for col in 0..4 {
            let mut pivot_row = col;
            let mut max_val = a[col][col].abs();
            for (r, row) in a.iter().enumerate().skip(col + 1) {
                let v = row[col].abs();
                if v > max_val {
                    max_val = v;
                    pivot_row = r;
                }
            }
            if max_val < 1e-10 {
                return None;
            }
            if pivot_row != col {
                a.swap(col, pivot_row);
            }
            let pivot = a[col][col];
            for cell in &mut a[col] {
                *cell /= pivot;
            }
            for r in 0..4 {
                if r == col {
                    continue;
                }
                let factor = a[r][col];
                if factor != 0.0 {
                    let pivot_vals = a[col];
                    for (dst, pv) in a[r].iter_mut().zip(pivot_vals.iter()) {
                        *dst -= factor * *pv;
                    }
                }
            }
        }

        let mut cols = [[0.0_f32; 4]; 4];
        for (r, row) in a.iter().enumerate() {
            for (c, col_arr) in cols.iter_mut().enumerate() {
                col_arr[r] = row[4 + c] as f32;
            }
        }
        Some(Self { cols })
    }

    #[must_use]
    pub fn inverse_transform_point_2d(self, p: Point) -> Option<Point> {
        self.unproject_to_z0(p)
    }

    #[must_use]
    pub fn is_identity(self) -> bool {
        self.approx_eq(Self::IDENTITY, 1e-5)
    }

    /// True if this matrix maps the z = 0 plane by a 2D scale and translation only: edges that
    /// are axis-aligned stay axis-aligned on screen (no rotation, skew or perspective).
    #[must_use]
    pub fn is_axis_aligned_2d(self) -> bool {
        let eps = 1e-5;
        self.cols[0][1].abs() <= eps
            && self.cols[1][0].abs() <= eps
            && self.cols[0][3].abs() <= eps
            && self.cols[1][3].abs() <= eps
            && (self.cols[3][3] - 1.0).abs() <= eps
            && self.cols[0][0].abs() > eps
            && self.cols[1][1].abs() > eps
    }

    /// True if this matrix is strictly a 2D translation (no scale, rotation, skew, or perspective).
    #[must_use]
    pub fn is_pure_2d_translation(self) -> bool {
        let eps = 1e-5;
        (self.cols[0][0] - 1.0).abs() <= eps
            && self.cols[0][1].abs() <= eps
            && self.cols[0][2].abs() <= eps
            && self.cols[0][3].abs() <= eps
            && self.cols[1][0].abs() <= eps
            && (self.cols[1][1] - 1.0).abs() <= eps
            && self.cols[1][2].abs() <= eps
            && self.cols[1][3].abs() <= eps
            && self.cols[2][0].abs() <= eps
            && self.cols[2][1].abs() <= eps
            && (self.cols[2][2] - 1.0).abs() <= eps
            && self.cols[2][3].abs() <= eps
            && self.cols[3][2].abs() <= eps
            && (self.cols[3][3] - 1.0).abs() <= eps
    }

    #[must_use]
    pub fn approx_eq(self, other: Self, eps: f32) -> bool {
        self.cols
            .iter()
            .zip(other.cols.iter())
            .all(|(a, b)| a.iter().zip(b.iter()).all(|(x, y)| (x - y).abs() <= eps))
    }
}

impl std::ops::Mul for Mat4 {
    type Output = Self;

    fn mul(self, rhs: Self) -> Self::Output {
        self.mul_mat4(rhs)
    }
}

fn aabb_of_points(points: &[Point]) -> Rect {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for &c in points {
        min_x = min_x.min(c.x);
        min_y = min_y.min(c.y);
        max_x = max_x.max(c.x);
        max_y = max_y.max(c.y);
    }
    if min_x.is_finite() && min_y.is_finite() && max_x.is_finite() && max_y.is_finite() {
        Rect::new(
            min_x,
            min_y,
            (max_x - min_x).max(0.0),
            (max_y - min_y).max(0.0),
        )
    } else {
        Rect::ZERO
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::{FRAC_PI_4, FRAC_PI_6, PI};

    use proptest::prelude::*;

    use super::*;

    #[test]
    fn axis_aligned_2d_accepts_scale_and_translation_only() {
        assert!(Mat4::IDENTITY.is_axis_aligned_2d());
        assert!(
            (Mat4::translation(3.5, -2.0, 0.0) * Mat4::scale(1.5, 0.5, 1.0)).is_axis_aligned_2d()
        );
        assert!(Mat4::scale(-1.0, 1.0, 1.0).is_axis_aligned_2d());
        assert!(!Mat4::rotation_z(FRAC_PI_6).is_axis_aligned_2d());
        // Perspective alone leaves the z = 0 plane as it is.
        assert!(Mat4::perspective_z(800.0).is_axis_aligned_2d());
        assert!(!(Mat4::perspective_z(800.0) * Mat4::rotation_y(FRAC_PI_6)).is_axis_aligned_2d());
        assert!(!Mat4::scale(0.0, 1.0, 1.0).is_axis_aligned_2d());
    }

    #[test]
    fn transform_and_inverse_roundtrip() {
        let m = Mat4::translation(120.0, -45.0, 0.0)
            * Mat4::rotation_z(FRAC_PI_4)
            * Mat4::scale(0.5, 0.75, 1.0);
        let p = Point::new(34.0, 89.0);
        let world = m.transform_point_2d(p);
        let back = m.unproject_to_z0(world).expect("invertible");
        assert!((back.x - p.x).abs() < 1e-4);
        assert!((back.y - p.y).abs() < 1e-4);
    }

    #[test]
    fn unproject_to_z0_handles_3d_perspective_card_tilt() {
        // Simulate a window card tilted 30 degrees around Y with perspective camera at d = 1000px.
        let pivot = Point::new(640.0, 360.0);
        let m = Mat4::translation(pivot.x, pivot.y, 0.0)
            * Mat4::perspective_z(1000.0)
            * Mat4::rotation_y(FRAC_PI_6)
            * Mat4::rotation_x(0.25)
            * Mat4::translation(-pivot.x, -pivot.y, 0.0);

        for local in [
            Point::new(200.0, 150.0),
            Point::new(640.0, 360.0),
            Point::new(1080.0, 620.0),
        ] {
            let world = m.transform_point_2d(local);
            let recovered = m
                .unproject_to_z0(world)
                .expect("unproject perspective tilt");
            assert!(
                (recovered.x - local.x).abs() < 1e-3 && (recovered.y - local.y).abs() < 1e-3,
                "expected {local:?}, got {recovered:?} from world {world:?}"
            );
        }
    }

    /// The perspective of a card that has all but stopped tilting is a millionth, and still moves a
    /// far corner by pixels.
    #[test]
    fn the_last_of_a_tilt_is_no_flat_transform() {
        let m = Mat4::perspective_z(1500.0)
            * Mat4::rotation_x(0.001_531_918_3)
            * Mat4::scale(0.25, 0.876_317_1, 1.0);
        for y in [155.705_98, 2000.0] {
            let local = Point::new(0.0, y);
            let world = m.transform_point_2d(local);
            let back = m.unproject_to_z0(world).expect("invertible");
            assert!((back.y - y).abs() < 1e-2, "{} vs {y}", back.y);
        }
    }

    #[test]
    fn singular_matrix_has_no_inverse() {
        let singular = Mat4::scale(0.0, 1.0, 1.0);
        assert!(singular.inverse().is_none());
        assert!(singular.unproject_to_z0(Point::new(10.0, 20.0)).is_none());
    }

    #[test]
    fn pure_translation_check() {
        assert!(Mat4::IDENTITY.is_pure_2d_translation());
        assert!(Mat4::translation(12.0, -8.0, 0.0).is_pure_2d_translation());
        assert!(!Mat4::scale(0.5, 0.5, 1.0).is_pure_2d_translation());
        assert!(!Mat4::rotation_z(0.2).is_pure_2d_translation());
    }

    #[test]
    fn affine2d_matches_mat4() {
        let aff = Affine2D::translation(40.0, -15.0)
            * Affine2D::rotation(FRAC_PI_4)
            * Affine2D::scale(0.8, 1.25);
        let m = aff.to_mat4();
        let extracted = m.to_affine_2d().expect("pure 2D affine");
        assert!(aff.approx_eq(extracted, 1e-6));

        let rect = Rect::new(10.0, 20.0, 200.0, 100.0);
        assert!(
            aff.transform_rect_aabb(rect)
                .approx_eq(m.transform_rect_aabb(rect), 1e-4)
        );

        let inv = aff.inverse().expect("invertible");
        let p = Point::new(77.0, 42.0);
        let roundtrip = inv.transform_point(aff.transform_point(p));
        assert!((roundtrip.x - p.x).abs() < 1e-4);
        assert!((roundtrip.y - p.y).abs() < 1e-4);
    }

    proptest! {
        #[test]
        fn unproject_to_z0_roundtrips_3d_perspective_transforms(
            tx in -400.0_f32..400.0,
            ty in -400.0_f32..400.0,
            rx in -0.5_f32..0.5,
            ry in -0.5_f32..0.5,
            rz in -PI..PI,
            sx in 0.25_f32..2.5,
            sy in 0.25_f32..2.5,
            px in -200.0_f32..200.0,
            py in -200.0_f32..200.0,
        ) {
            let m = Mat4::translation(tx, ty, 0.0)
                * Mat4::perspective_z(1500.0)
                * Mat4::rotation_z(rz)
                * Mat4::rotation_y(ry)
                * Mat4::rotation_x(rx)
                * Mat4::scale(sx, sy, 1.0);
            let local = Point::new(px, py);
            let world = m.transform_point_2d(local);
            let back = m.unproject_to_z0(world).expect("non-singular perspective transform");
            prop_assert!((back.x - local.x).abs() < 1e-2, "x mismatch: {} vs {}", back.x, local.x);
            prop_assert!((back.y - local.y).abs() < 1e-2, "y mismatch: {} vs {}", back.y, local.y);
        }

        #[test]
        fn transform_rect_aabb_contains_all_sampled_interior_points(
            x in -300.0_f32..300.0,
            y in -300.0_f32..300.0,
            w in 1.0_f32..500.0,
            h in 1.0_f32..500.0,
            tx in -300.0_f32..300.0,
            ty in -300.0_f32..300.0,
            rz in -PI..PI,
            sx in 0.2_f32..2.5,
            sy in 0.2_f32..2.5,
            u in 0.0_f32..=1.0,
            v in 0.0_f32..=1.0,
        ) {
            let rect = Rect::new(x, y, w, h);
            let m = Mat4::translation(tx, ty, 0.0)
                * Mat4::rotation_z(rz)
                * Mat4::scale(sx, sy, 1.0);
            let aabb = m.transform_rect_aabb(rect);
            let sample = m.transform_point_2d(Point::new(x + w * u, y + h * v));
            let eps = 1e-3;
            prop_assert!(sample.x >= aabb.x - eps && sample.x <= aabb.right() + eps);
            prop_assert!(sample.y >= aabb.y - eps && sample.y <= aabb.bottom() + eps);
        }
    }
}
