use serde::{Deserialize, Serialize};

use crate::geom::Point;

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

    /// Rotation around an arbitrary 2D pivot point.
    #[must_use]
    pub fn rotation_z_around(radians: f32, pivot: Point) -> Self {
        Self::translation(pivot.x, pivot.y, 0.0)
            * Self::rotation_z(radians)
            * Self::translation(-pivot.x, -pivot.y, 0.0)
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
        Some(self.inverse()?.transform_point_2d(p))
    }

    #[must_use]
    pub fn is_identity(self) -> bool {
        self.approx_eq(Self::IDENTITY, 1e-5)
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

#[cfg(test)]
mod tests {
    use std::f32::consts::FRAC_PI_4;

    use super::*;

    #[test]
    fn transform_and_inverse_roundtrip() {
        let m = Mat4::translation(120.0, -45.0, 0.0)
            * Mat4::rotation_z(FRAC_PI_4)
            * Mat4::scale(0.5, 0.75, 1.0);
        let p = Point::new(34.0, 89.0);
        let world = m.transform_point_2d(p);
        let back = m.inverse_transform_point_2d(world).expect("invertible");
        assert!((back.x - p.x).abs() < 1e-4);
        assert!((back.y - p.y).abs() < 1e-4);
    }

    #[test]
    fn singular_matrix_has_no_inverse() {
        let singular = Mat4::scale(0.0, 1.0, 1.0);
        assert!(singular.inverse().is_none());
    }

    #[test]
    fn pure_translation_check() {
        assert!(Mat4::IDENTITY.is_pure_2d_translation());
        assert!(Mat4::translation(12.0, -8.0, 0.0).is_pure_2d_translation());
        assert!(!Mat4::scale(0.5, 0.5, 1.0).is_pure_2d_translation());
        assert!(!Mat4::rotation_z(0.2).is_pure_2d_translation());
    }
}
