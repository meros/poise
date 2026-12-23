//! Pure-Rust color management, wide-gamut colorimetry, HDR10 (ST 2084 PQ & HLG)
//! transfer functions, gamut conversion matrices, Bradford chromatic adaptation,
//! and ITU-R BT.2408 Hermite tone-mapping.
//!
//! Zero Wayland, Smithay, DRM, or GPU dependencies.

use serde::{Deserialize, Serialize};

use crate::color::{LinearRgba, Oklch};

/// Scale factor used by `wp-color-management-v1` for CIE 1931 xy chromaticity coordinates.
pub const WP_CHROMATICITY_SCALE: f64 = 1_000_000.0;
/// Scale factor used by CTA-861-G / DRM `HDR_OUTPUT_METADATA` (units of 0.00002).
pub const CEA861_CHROMATICITY_SCALE: f64 = 50_000.0;
/// Scale factor used by `wp-color-management-v1` for minimum luminance (`cd/m² * 10000`).
pub const WP_MIN_LUMINANCE_SCALE: f64 = 10_000.0;

/// CIE 1931 `(x, y)` chromaticity coordinate.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Chromaticity {
    pub x: f32,
    pub y: f32,
}

impl Chromaticity {
    #[must_use]
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    /// Decode `wp-color-management-v1` integer chromaticity (`value = coord * 1_000_000`).
    #[must_use]
    pub fn from_wp_1m(x: i32, y: i32) -> Self {
        Self {
            x: (f64::from(x) / WP_CHROMATICITY_SCALE) as f32,
            y: (f64::from(y) / WP_CHROMATICITY_SCALE) as f32,
        }
    }

    /// Encode to `wp-color-management-v1` integer chromaticity (`coord * 1_000_000`).
    #[must_use]
    pub fn to_wp_1m(self) -> (i32, i32) {
        (
            (f64::from(self.x) * WP_CHROMATICITY_SCALE).round() as i32,
            (f64::from(self.y) * WP_CHROMATICITY_SCALE).round() as i32,
        )
    }

    /// Encode to CTA-861-G / DRM `HDR_OUTPUT_METADATA` `u16` units (`0.00002` step, max `50000`).
    #[must_use]
    pub fn to_cea861_u16(self) -> (u16, u16) {
        let enc = |v: f32| -> u16 {
            (f64::from(v.clamp(0.0, 1.0)) * CEA861_CHROMATICITY_SCALE)
                .round()
                .clamp(0.0, 50_000.0) as u16
        };
        (enc(self.x), enc(self.y))
    }

    /// Convert CIE 1931 xy chromaticity to CIE XYZ tristimulus normalized to `Y = 1.0`.
    #[must_use]
    pub fn to_xyz_unit_y(self) -> [f64; 3] {
        let y = f64::from(self.y).max(1e-7);
        let x = f64::from(self.x);
        [x / y, 1.0, (1.0 - x - y) / y]
    }

    /// Returns `true` when the coordinate lies in a physically valid chromaticity domain.
    #[must_use]
    pub fn is_valid(self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.x >= 0.0
            && self.x <= 1.0
            && self.y > 1e-5
            && self.y <= 1.0
            && (self.x + self.y) <= 1.0001
    }
}

/// Complete set of RGB primaries and reference white point in CIE 1931 xy coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ColorPrimaries {
    pub red: Chromaticity,
    pub green: Chromaticity,
    pub blue: Chromaticity,
    pub white: Chromaticity,
}

impl ColorPrimaries {
    /// D65 standard illuminant white point (`0.3127, 0.3290`).
    pub const D65: Chromaticity = Chromaticity::new(0.3127, 0.3290);
    /// Illuminant C white point (`0.3100, 0.3160`).
    pub const ILLUMINANT_C: Chromaticity = Chromaticity::new(0.3100, 0.3160);
    /// Equal-energy white point E (`1/3, 1/3`).
    pub const ILLUMINANT_E: Chromaticity = Chromaticity::new(1.0 / 3.0, 1.0 / 3.0);
    /// DCI-P3 theater white point (`0.3140, 0.3510`).
    pub const DCI_WHITE: Chromaticity = Chromaticity::new(0.3140, 0.3510);

    /// Rec. ITU-R BT.709 / IEC 61966-2-1 sRGB primaries.
    pub const SRGB: Self = Self {
        red: Chromaticity::new(0.64, 0.33),
        green: Chromaticity::new(0.30, 0.60),
        blue: Chromaticity::new(0.15, 0.06),
        white: Self::D65,
    };

    /// Display P3 (SMPTE EG 432-1, D65 white point).
    pub const DISPLAY_P3: Self = Self {
        red: Chromaticity::new(0.68, 0.32),
        green: Chromaticity::new(0.265, 0.69),
        blue: Chromaticity::new(0.15, 0.06),
        white: Self::D65,
    };

    /// DCI-P3 (SMPTE RP 431-2, theater white point).
    pub const DCI_P3: Self = Self {
        red: Chromaticity::new(0.68, 0.32),
        green: Chromaticity::new(0.265, 0.69),
        blue: Chromaticity::new(0.15, 0.06),
        white: Self::DCI_WHITE,
    };

    /// Rec. ITU-R BT.2020 / BT.2100 wide-gamut primaries.
    pub const BT2020: Self = Self {
        red: Chromaticity::new(0.708, 0.292),
        green: Chromaticity::new(0.170, 0.797),
        blue: Chromaticity::new(0.131, 0.046),
        white: Self::D65,
    };

    /// Adobe RGB (1998) / ISO 12640-4 primaries.
    pub const ADOBE_RGB: Self = Self {
        red: Chromaticity::new(0.64, 0.33),
        green: Chromaticity::new(0.21, 0.71),
        blue: Chromaticity::new(0.15, 0.06),
        white: Self::D65,
    };

    /// BT.470 System M (PAL-M).
    pub const PAL_M: Self = Self {
        red: Chromaticity::new(0.67, 0.33),
        green: Chromaticity::new(0.21, 0.71),
        blue: Chromaticity::new(0.14, 0.08),
        white: Self::ILLUMINANT_C,
    };

    /// BT.601 625-line (PAL / SECAM).
    pub const PAL: Self = Self {
        red: Chromaticity::new(0.64, 0.33),
        green: Chromaticity::new(0.29, 0.60),
        blue: Chromaticity::new(0.15, 0.06),
        white: Self::D65,
    };

    /// BT.601 525-line (NTSC / SMPTE 170M).
    pub const NTSC: Self = Self {
        red: Chromaticity::new(0.63, 0.34),
        green: Chromaticity::new(0.31, 0.595),
        blue: Chromaticity::new(0.155, 0.07),
        white: Self::D65,
    };

    /// ITU-T H.273 Generic Film.
    pub const GENERIC_FILM: Self = Self {
        red: Chromaticity::new(0.681, 0.319),
        green: Chromaticity::new(0.243, 0.692),
        blue: Chromaticity::new(0.145, 0.049),
        white: Self::ILLUMINANT_C,
    };

    /// CIE 1931 XYZ primaries (SMPTE ST 428-1).
    pub const CIE1931_XYZ: Self = Self {
        red: Chromaticity::new(1.0, 0.0),
        green: Chromaticity::new(0.0, 1.0),
        blue: Chromaticity::new(0.0, 0.0),
        white: Self::ILLUMINANT_E,
    };

    /// Returns `true` if all primaries and white point form a non-degenerate triangle.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        if !self.white.is_valid() {
            return false;
        }
        // Allow CIE 1931 XYZ edge case where red.y == 0 or blue.y == 0.
        let coords_ok = |c: Chromaticity| {
            c.x.is_finite()
                && c.y.is_finite()
                && c.x >= 0.0
                && c.x <= 1.0
                && c.y >= 0.0
                && c.y <= 1.0
        };
        if !(coords_ok(self.red) && coords_ok(self.green) && coords_ok(self.blue)) {
            return false;
        }
        // Signed area of the RGB triangle must be non-zero.
        let det = (self.red.x - self.blue.x) * (self.green.y - self.blue.y)
            - (self.green.x - self.blue.x) * (self.red.y - self.blue.y);
        det.abs() > 1e-4
    }

    /// Approximate equality check (within `1e-4` chromaticity tolerance).
    #[must_use]
    pub fn approx_eq(&self, other: &Self, eps: f32) -> bool {
        (self.red.x - other.red.x).abs() <= eps
            && (self.red.y - other.red.y).abs() <= eps
            && (self.green.x - other.green.x).abs() <= eps
            && (self.green.y - other.green.y).abs() <= eps
            && (self.blue.x - other.blue.x).abs() <= eps
            && (self.blue.y - other.blue.y).abs() <= eps
            && (self.white.x - other.white.x).abs() <= eps
            && (self.white.y - other.white.y).abs() <= eps
    }

    /// Derive the 3×3 linear RGB -> CIE XYZ matrix for these primaries.
    #[must_use]
    pub fn rgb_to_xyz_matrix(&self) -> Mat3 {
        // Special case: CIE 1931 XYZ identity.
        if self.approx_eq(&Self::CIE1931_XYZ, 1e-4) {
            return Mat3::IDENTITY;
        }
        let xr = f64::from(self.red.x);
        let yr = f64::from(self.red.y);
        let xg = f64::from(self.green.x);
        let yg = f64::from(self.green.y);
        let xb = f64::from(self.blue.x);
        let yb = f64::from(self.blue.y);

        // Matrix M_prim with columns [x_i, y_i, 1 - x_i - y_i].
        let m = [
            [xr, xg, xb],
            [yr, yg, yb],
            [1.0 - xr - yr, 1.0 - xg - yg, 1.0 - xb - yb],
        ];
        let Some(m_inv) = invert_3x3_f64(m) else {
            return Mat3::IDENTITY;
        };
        let w = self.white.to_xyz_unit_y();
        let s = mul_mat3_vec3_f64(m_inv, w);
        let out = [
            [m[0][0] * s[0], m[0][1] * s[1], m[0][2] * s[2]],
            [m[1][0] * s[0], m[1][1] * s[1], m[1][2] * s[2]],
            [m[2][0] * s[0], m[2][1] * s[1], m[2][2] * s[2]],
        ];
        Mat3::from_f64_rows(out)
    }

    /// Derive the 3×3 CIE XYZ -> linear RGB matrix for these primaries.
    #[must_use]
    pub fn xyz_to_rgb_matrix(&self) -> Mat3 {
        self.rgb_to_xyz_matrix().invert().unwrap_or(Mat3::IDENTITY)
    }
}

/// Named standard color primaries matching `wp_color_manager_v1::primaries`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NamedPrimaries {
    #[default]
    Srgb,
    PalM,
    Pal,
    Ntsc,
    GenericFilm,
    Bt2020,
    Cie1931Xyz,
    DciP3,
    DisplayP3,
    AdobeRgb,
}

impl NamedPrimaries {
    #[must_use]
    pub const fn chromaticities(self) -> ColorPrimaries {
        match self {
            Self::Srgb => ColorPrimaries::SRGB,
            Self::PalM => ColorPrimaries::PAL_M,
            Self::Pal => ColorPrimaries::PAL,
            Self::Ntsc => ColorPrimaries::NTSC,
            Self::GenericFilm => ColorPrimaries::GENERIC_FILM,
            Self::Bt2020 => ColorPrimaries::BT2020,
            Self::Cie1931Xyz => ColorPrimaries::CIE1931_XYZ,
            Self::DciP3 => ColorPrimaries::DCI_P3,
            Self::DisplayP3 => ColorPrimaries::DISPLAY_P3,
            Self::AdobeRgb => ColorPrimaries::ADOBE_RGB,
        }
    }

    #[must_use]
    pub const fn is_wide_gamut(self) -> bool {
        matches!(
            self,
            Self::DisplayP3 | Self::DciP3 | Self::Bt2020 | Self::AdobeRgb | Self::Cie1931Xyz
        )
    }
}

/// Primaries specification: either a well-known named standard or explicit CIE 1931 coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum PrimariesSpec {
    Named(NamedPrimaries),
    Custom(ColorPrimaries),
}

impl Default for PrimariesSpec {
    fn default() -> Self {
        Self::Named(NamedPrimaries::Srgb)
    }
}

impl PrimariesSpec {
    #[must_use]
    pub const fn chromaticities(self) -> ColorPrimaries {
        match self {
            Self::Named(n) => n.chromaticities(),
            Self::Custom(c) => c,
        }
    }

    #[must_use]
    pub const fn named(self) -> Option<NamedPrimaries> {
        match self {
            Self::Named(n) => Some(n),
            Self::Custom(_) => None,
        }
    }

    #[must_use]
    pub fn approx_eq(&self, other: &Self, eps: f32) -> bool {
        self.chromaticities()
            .approx_eq(&other.chromaticities(), eps)
    }
}

/// Row-major 3×3 matrix for linear color-space & chromatic-adaptation transforms.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Mat3 {
    pub rows: [[f32; 3]; 3],
}

impl Mat3 {
    pub const IDENTITY: Self = Self {
        rows: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
    };

    #[must_use]
    pub const fn from_rows(rows: [[f32; 3]; 3]) -> Self {
        Self { rows }
    }

    #[must_use]
    fn from_f64_rows(rows: [[f64; 3]; 3]) -> Self {
        Self {
            rows: [
                [rows[0][0] as f32, rows[0][1] as f32, rows[0][2] as f32],
                [rows[1][0] as f32, rows[1][1] as f32, rows[1][2] as f32],
                [rows[2][0] as f32, rows[2][1] as f32, rows[2][2] as f32],
            ],
        }
    }

    #[must_use]
    fn to_f64_rows(self) -> [[f64; 3]; 3] {
        [
            [
                f64::from(self.rows[0][0]),
                f64::from(self.rows[0][1]),
                f64::from(self.rows[0][2]),
            ],
            [
                f64::from(self.rows[1][0]),
                f64::from(self.rows[1][1]),
                f64::from(self.rows[1][2]),
            ],
            [
                f64::from(self.rows[2][0]),
                f64::from(self.rows[2][1]),
                f64::from(self.rows[2][2]),
            ],
        ]
    }

    /// Column-major flat array suitable for GLSL / Vulkan `mat3` uniform upload (or padded `vec4[3]`).
    #[must_use]
    pub const fn to_cols_array(self) -> [f32; 9] {
        [
            self.rows[0][0],
            self.rows[1][0],
            self.rows[2][0],
            self.rows[0][1],
            self.rows[1][1],
            self.rows[2][1],
            self.rows[0][2],
            self.rows[1][2],
            self.rows[2][2],
        ]
    }

    /// Row-major `[[f32; 4]; 3]` layout for Vulkan `std140`/`std430` push constants & UBOs.
    #[must_use]
    pub const fn to_std140_rows(self) -> [[f32; 4]; 3] {
        [
            [self.rows[0][0], self.rows[0][1], self.rows[0][2], 0.0],
            [self.rows[1][0], self.rows[1][1], self.rows[1][2], 0.0],
            [self.rows[2][0], self.rows[2][1], self.rows[2][2], 0.0],
        ]
    }

    #[must_use]
    pub fn mul_vec3(self, v: [f32; 3]) -> [f32; 3] {
        [
            self.rows[0][0] * v[0] + self.rows[0][1] * v[1] + self.rows[0][2] * v[2],
            self.rows[1][0] * v[0] + self.rows[1][1] * v[1] + self.rows[1][2] * v[2],
            self.rows[2][0] * v[0] + self.rows[2][1] * v[1] + self.rows[2][2] * v[2],
        ]
    }

    #[must_use]
    pub fn mul_mat3(self, rhs: Self) -> Self {
        let a = self.to_f64_rows();
        let b = rhs.to_f64_rows();
        Self::from_f64_rows(mul_mat3_f64(a, b))
    }

    #[must_use]
    pub fn invert(self) -> Option<Self> {
        invert_3x3_f64(self.to_f64_rows()).map(Self::from_f64_rows)
    }

    #[must_use]
    pub fn is_identity(&self, eps: f32) -> bool {
        for r in 0..3 {
            for c in 0..3 {
                let want = if r == c { 1.0 } else { 0.0 };
                if (self.rows[r][c] - want).abs() > eps {
                    return false;
                }
            }
        }
        true
    }
}

/// Bradford chromatic adaptation matrix from `src_white` to `dst_white` in CIE XYZ.
#[must_use]
pub fn bradford_adaptation_matrix(src_white: Chromaticity, dst_white: Chromaticity) -> Mat3 {
    if (src_white.x - dst_white.x).abs() < 1e-6 && (src_white.y - dst_white.y).abs() < 1e-6 {
        return Mat3::IDENTITY;
    }
    const M_BRADFORD: [[f64; 3]; 3] = [
        [0.8951, 0.2664, -0.1614],
        [-0.7502, 1.7135, 0.0367],
        [0.0389, -0.0685, 1.0296],
    ];
    let Some(m_inv) = invert_3x3_f64(M_BRADFORD) else {
        return Mat3::IDENTITY;
    };
    let src_cone = mul_mat3_vec3_f64(M_BRADFORD, src_white.to_xyz_unit_y());
    let dst_cone = mul_mat3_vec3_f64(M_BRADFORD, dst_white.to_xyz_unit_y());
    let diag = [
        [dst_cone[0] / src_cone[0].max(1e-7), 0.0, 0.0],
        [0.0, dst_cone[1] / src_cone[1].max(1e-7), 0.0],
        [0.0, 0.0, dst_cone[2] / src_cone[2].max(1e-7)],
    ];
    Mat3::from_f64_rows(mul_mat3_f64(mul_mat3_f64(m_inv, diag), M_BRADFORD))
}

/// Compute the 3×3 linear RGB conversion matrix from `src` primaries to `dst` primaries.
///
/// When `adapt_white_point` is `true`, applies Bradford chromatic adaptation between white points.
#[must_use]
pub fn gamut_conversion_matrix(
    src: &ColorPrimaries,
    dst: &ColorPrimaries,
    adapt_white_point: bool,
) -> Mat3 {
    if src.approx_eq(dst, 1e-5) {
        return Mat3::IDENTITY;
    }
    let to_xyz = src.rgb_to_xyz_matrix();
    let from_xyz = dst.xyz_to_rgb_matrix();
    if adapt_white_point {
        let adapt = bradford_adaptation_matrix(src.white, dst.white);
        from_xyz.mul_mat3(adapt.mul_mat3(to_xyz))
    } else {
        from_xyz.mul_mat3(to_xyz)
    }
}

/// Electro-Optical Transfer Function (EOTF) / OETF specification.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferFunction {
    /// IEC 61966-2-1 piece-wise sRGB (`compound_power_2_4` / `srgb`).
    #[default]
    Srgb,
    /// Pure display power curve `x^2.2`.
    Gamma22,
    /// Pure display power curve `x^2.8`.
    Gamma28,
    /// Rec. ITU-R BT.1886 display power curve (`x^2.4`).
    Bt1886,
    /// SMPTE ST 2084 / Rec. ITU-R BT.2100 Perceptual Quantizer (HDR10, 0..10000 cd/m²).
    St2084Pq,
    /// ARIB STD-B67 / Rec. ITU-R BT.2100 Hybrid Log-Gamma (1000 cd/m² reference).
    Hlg,
    /// Extended linear light (`y = x`, defined across all finite reals including negative & >1.0).
    ExtendedLinear,
    /// Arbitrary mirrored power curve `sign(x) * |x|^exponent`, `exponent` in `[1.0, 10.0]`.
    Power(f32),
}

/// Luminance range and reference white anchor in `cd/m²` (nits).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LuminanceRange {
    pub min_nits: f32,
    pub max_nits: f32,
    pub reference_white_nits: f32,
}

impl Default for LuminanceRange {
    fn default() -> Self {
        Self::SRGB
    }
}

impl LuminanceRange {
    /// Default sRGB / IEC 61966-2-1 viewing environment (`0.2 .. 80 cd/m²`, ref white `80 cd/m²`).
    pub const SRGB: Self = Self {
        min_nits: 0.2,
        max_nits: 80.0,
        reference_white_nits: 80.0,
    };

    /// Rec. ITU-R BT.2035 / BT.1886 reference (`0.01 .. 100 cd/m²`, ref white `100 cd/m²`).
    pub const BT1886: Self = Self {
        min_nits: 0.01,
        max_nits: 100.0,
        reference_white_nits: 100.0,
    };

    /// SMPTE ST 2084 PQ default (`0.005 .. 10000 cd/m²`, BT.2408 ref white `203 cd/m²`).
    pub const PQ_DEFAULT: Self = Self {
        min_nits: 0.005,
        max_nits: 10_000.0,
        reference_white_nits: 203.0,
    };

    /// ARIB STD-B67 HLG default (`0.005 .. 1000 cd/m²`, BT.2408 ref white `203 cd/m²`).
    pub const HLG_DEFAULT: Self = Self {
        min_nits: 0.005,
        max_nits: 1_000.0,
        reference_white_nits: 203.0,
    };

    /// Windows-scRGB convention (`1.0 = 80 cd/m²`, max `125.0 = 10000 cd/m²`, ref white `203 cd/m²`).
    pub const WINDOWS_SCRGB: Self = Self {
        min_nits: 0.0,
        max_nits: 10_000.0,
        reference_white_nits: 203.0,
    };

    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.min_nits.is_finite()
            && self.max_nits.is_finite()
            && self.reference_white_nits.is_finite()
            && self.min_nits >= 0.0
            && self.max_nits > self.min_nits
            && self.reference_white_nits > self.min_nits
    }
}

impl TransferFunction {
    /// Protocol-defined default luminance range for this transfer function.
    #[must_use]
    pub const fn default_luminances(self) -> LuminanceRange {
        match self {
            Self::Bt1886 => LuminanceRange::BT1886,
            Self::St2084Pq => LuminanceRange::PQ_DEFAULT,
            Self::Hlg => LuminanceRange::HLG_DEFAULT,
            Self::Srgb | Self::Gamma22 | Self::Gamma28 | Self::ExtendedLinear | Self::Power(_) => {
                LuminanceRange::SRGB
            }
        }
    }

    /// Returns `true` if this transfer function encodes HDR / extended-range stimulus.
    #[must_use]
    pub const fn is_hdr(self) -> bool {
        matches!(self, Self::St2084Pq | Self::Hlg | Self::ExtendedLinear)
    }

    /// Shader-uniform integer code matching Poise's GLES3 & Vulkan SPIR-V transfer functions.
    #[must_use]
    pub const fn shader_code(self) -> u32 {
        match self {
            Self::Srgb => 0,
            Self::Gamma22 => 1,
            Self::Gamma28 => 2,
            Self::Bt1886 => 3,
            Self::St2084Pq => 4,
            Self::Hlg => 5,
            Self::ExtendedLinear => 6,
            Self::Power(_) => 7,
        }
    }

    /// Exponent parameter when `TransferFunction::Power(exp)` is used (defaults to `2.2` otherwise).
    #[must_use]
    pub const fn power_exponent(self) -> f32 {
        match self {
            Self::Power(e) => e,
            Self::Gamma22 => 2.2,
            Self::Gamma28 => 2.8,
            Self::Bt1886 => 2.4,
            _ => 2.2,
        }
    }

    /// Decode one normalized electrical signal channel into normalized optical linear light.
    ///
    /// - For `Srgb`, `Gamma22`, `Gamma28`, `Bt1886`, `Power`: `[0, 1] -> [0, 1]` (mirrored for `<0`).
    /// - For `St2084Pq`: `[0, 1] -> [0, 1]` where `1.0` represents `10_000 cd/m²`.
    /// - For `Hlg`: `[0, 1] -> [0, 1]` via inverse HLG OETF (scene-relative optical `[0, 1]`).
    /// - For `ExtendedLinear`: identity (`v -> v`).
    #[must_use]
    pub fn decode_channel(self, v: f32) -> f32 {
        if !v.is_finite() {
            return 0.0;
        }
        match self {
            Self::Srgb => srgb_eotf_extended(v),
            Self::Gamma22 => mirrored_pow(v, 2.2),
            Self::Gamma28 => mirrored_pow(v, 2.8),
            Self::Bt1886 => mirrored_pow(v, 2.4),
            Self::St2084Pq => pq_eotf(v),
            Self::Hlg => hlg_oetf_inv(v),
            Self::ExtendedLinear => v,
            Self::Power(exp) => mirrored_pow(v, exp.clamp(1.0, 10.0)),
        }
    }

    /// Encode one normalized optical linear light channel into an electrical signal.
    #[must_use]
    pub fn encode_channel(self, v: f32) -> f32 {
        if !v.is_finite() {
            return 0.0;
        }
        match self {
            Self::Srgb => srgb_oetf_extended(v),
            Self::Gamma22 => mirrored_pow(v, 1.0 / 2.2),
            Self::Gamma28 => mirrored_pow(v, 1.0 / 2.8),
            Self::Bt1886 => mirrored_pow(v, 1.0 / 2.4),
            Self::St2084Pq => pq_oetf(v),
            Self::Hlg => hlg_oetf(v),
            Self::ExtendedLinear => v,
            Self::Power(exp) => mirrored_pow(v, 1.0 / exp.clamp(1.0, 10.0)),
        }
    }

    #[must_use]
    pub fn decode_rgb(self, rgb: [f32; 3]) -> [f32; 3] {
        [
            self.decode_channel(rgb[0]),
            self.decode_channel(rgb[1]),
            self.decode_channel(rgb[2]),
        ]
    }

    #[must_use]
    pub fn encode_rgb(self, rgb: [f32; 3]) -> [f32; 3] {
        [
            self.encode_channel(rgb[0]),
            self.encode_channel(rgb[1]),
            self.encode_channel(rgb[2]),
        ]
    }
}

/// Rendering intent matching `wp_color_manager_v1::render_intent` / ICC.1:2022.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RenderingIntent {
    #[default]
    Perceptual,
    Relative,
    Saturation,
    Absolute,
    RelativeBpc,
    AbsoluteNoAdaptation,
}

impl RenderingIntent {
    /// Whether this intent performs Bradford white-point chromatic adaptation.
    #[must_use]
    pub const fn adapts_white_point(self) -> bool {
        !matches!(self, Self::AbsoluteNoAdaptation)
    }
}

/// SMPTE ST 2086 mastering display metadata (target color volume).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MasteringDisplayMetadata {
    pub primaries: ColorPrimaries,
    pub min_luminance_nits: f32,
    pub max_luminance_nits: f32,
}

/// CTA-861-H content light level metadata (`MaxCLL` / `MaxFALL`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentLightLevel {
    pub max_cll_nits: Option<u32>,
    pub max_fall_nits: Option<u32>,
}

/// Immutable per-surface or per-output colorimetric description (`wp_image_description_v1`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColorDescription {
    pub primaries: PrimariesSpec,
    pub transfer: TransferFunction,
    pub luminances: LuminanceRange,
    pub mastering_display: Option<MasteringDisplayMetadata>,
    pub content_light_level: ContentLightLevel,
    /// When `true`, uses Windows-scRGB scaling where linear `1.0 == 80 cd/m²` and reference white
    /// is `203 cd/m²` (`2.5375`), while `max_nits == 10000 cd/m²` (`125.0`).
    pub windows_scrgb: bool,
}

impl Default for ColorDescription {
    fn default() -> Self {
        Self::srgb()
    }
}

impl ColorDescription {
    /// Standard SDR sRGB image description.
    #[must_use]
    pub const fn srgb() -> Self {
        Self {
            primaries: PrimariesSpec::Named(NamedPrimaries::Srgb),
            transfer: TransferFunction::Srgb,
            luminances: LuminanceRange::SRGB,
            mastering_display: None,
            content_light_level: ContentLightLevel {
                max_cll_nits: None,
                max_fall_nits: None,
            },
            windows_scrgb: false,
        }
    }

    /// Wide-gamut SDR Display-P3 image description.
    #[must_use]
    pub const fn display_p3() -> Self {
        Self {
            primaries: PrimariesSpec::Named(NamedPrimaries::DisplayP3),
            transfer: TransferFunction::Srgb,
            luminances: LuminanceRange::SRGB,
            mastering_display: None,
            content_light_level: ContentLightLevel {
                max_cll_nits: None,
                max_fall_nits: None,
            },
            windows_scrgb: false,
        }
    }

    /// HDR10 BT.2020 + SMPTE ST 2084 PQ image description with target display peak luminance.
    #[must_use]
    pub fn hdr10_bt2020_pq(max_display_nits: f32, reference_white_nits: f32) -> Self {
        let peak = max_display_nits.clamp(250.0, 10_000.0);
        let ref_white = reference_white_nits.clamp(80.0, peak);
        Self {
            primaries: PrimariesSpec::Named(NamedPrimaries::Bt2020),
            transfer: TransferFunction::St2084Pq,
            luminances: LuminanceRange {
                min_nits: 0.005,
                max_nits: 10_000.0,
                reference_white_nits: ref_white,
            },
            mastering_display: Some(MasteringDisplayMetadata {
                primaries: ColorPrimaries::BT2020,
                min_luminance_nits: 0.005,
                max_luminance_nits: peak,
            }),
            content_light_level: ContentLightLevel {
                max_cll_nits: Some(peak.round() as u32),
                max_fall_nits: Some((peak * 0.4).round().max(ref_white) as u32),
            },
            windows_scrgb: false,
        }
    }

    /// HDR10 for one real display: `peak`, `frame_average` and `min` in cd/m² and `primaries` are
    /// the display's own (from its EDID), `reference_white_nits` is what SDR white shows as.
    #[must_use]
    pub fn hdr10_for_display(
        peak_nits: f32,
        frame_average_nits: Option<f32>,
        min_nits: f32,
        primaries: ColorPrimaries,
        reference_white_nits: f32,
    ) -> Self {
        let peak = peak_nits.clamp(100.0, 10_000.0);
        let min = min_nits.clamp(0.0, 1.0);
        let average = frame_average_nits.unwrap_or(peak * 0.5).clamp(1.0, peak);
        Self {
            primaries: PrimariesSpec::Named(NamedPrimaries::Bt2020),
            transfer: TransferFunction::St2084Pq,
            luminances: LuminanceRange {
                min_nits: min,
                max_nits: 10_000.0,
                reference_white_nits: reference_white_nits.clamp(2.0, peak),
            },
            mastering_display: Some(MasteringDisplayMetadata {
                primaries,
                min_luminance_nits: min,
                max_luminance_nits: peak,
            }),
            content_light_level: ContentLightLevel {
                max_cll_nits: Some(peak.round() as u32),
                max_fall_nits: Some(average.round() as u32),
            },
            windows_scrgb: false,
        }
    }

    /// HDR BT.2020 + ARIB STD-B67 HLG image description.
    #[must_use]
    pub fn hdr_hlg(max_display_nits: f32) -> Self {
        let peak = max_display_nits.clamp(250.0, 4_000.0);
        Self {
            primaries: PrimariesSpec::Named(NamedPrimaries::Bt2020),
            transfer: TransferFunction::Hlg,
            luminances: LuminanceRange {
                min_nits: 0.005,
                max_nits: peak,
                reference_white_nits: 203.0_f32.min(peak),
            },
            mastering_display: Some(MasteringDisplayMetadata {
                primaries: ColorPrimaries::BT2020,
                min_luminance_nits: 0.005,
                max_luminance_nits: peak,
            }),
            content_light_level: ContentLightLevel::default(),
            windows_scrgb: false,
        }
    }

    /// Windows-scRGB pre-defined image description (`wp_color_manager_v1.create_windows_scrgb`).
    #[must_use]
    pub const fn windows_scrgb() -> Self {
        Self {
            primaries: PrimariesSpec::Named(NamedPrimaries::Srgb),
            transfer: TransferFunction::ExtendedLinear,
            luminances: LuminanceRange::WINDOWS_SCRGB,
            mastering_display: None,
            content_light_level: ContentLightLevel {
                max_cll_nits: None,
                max_fall_nits: None,
            },
            windows_scrgb: true,
        }
    }

    /// Effective target primaries (mastering display primaries if set, else container primaries).
    #[must_use]
    pub fn target_primaries(&self) -> ColorPrimaries {
        self.mastering_display
            .map_or_else(|| self.primaries.chromaticities(), |m| m.primaries)
    }

    /// Effective target luminance range `(min_nits, max_nits)`.
    #[must_use]
    pub fn target_luminance_range(&self) -> (f32, f32) {
        self.mastering_display
            .map_or((self.luminances.min_nits, self.luminances.max_nits), |m| {
                (m.min_luminance_nits, m.max_luminance_nits)
            })
    }

    /// Effective peak luminance in `cd/m²` (nits) used for tone-mapping decisions.
    #[must_use]
    pub fn effective_peak_nits(&self) -> f32 {
        if let Some(cll) = self.content_light_level.max_cll_nits
            && cll > 0
        {
            return cll as f32;
        }
        if let Some(m) = self.mastering_display {
            return m.max_luminance_nits;
        }
        self.luminances.max_nits
    }

    /// Returns `true` when this description represents HDR content or an HDR display mode.
    #[must_use]
    pub fn is_hdr(&self) -> bool {
        self.windows_scrgb
            || matches!(
                self.transfer,
                TransferFunction::St2084Pq | TransferFunction::Hlg
            )
            || self.effective_peak_nits() > self.luminances.reference_white_nits * 1.1
    }

    /// Returns `true` when primaries exceed standard sRGB/BT.709 gamut.
    #[must_use]
    pub fn is_wide_gamut(&self) -> bool {
        match self.primaries {
            PrimariesSpec::Named(n) => n.is_wide_gamut(),
            PrimariesSpec::Custom(c) => !c.approx_eq(&ColorPrimaries::SRGB, 1e-3),
        }
    }

    /// Scale factor mapping normalized decoded linear channel `1.0` to reference-white-relative
    /// linear light (where `1.0` == compositor reference white, i.e., SDR paper white).
    ///
    /// Anchoring all surfaces to `1.0 = reference_white` guarantees that SDR white (`1.0` in sRGB)
    /// and HDR reference white (`203 nits` in PQ, `2.5375` in Windows-scRGB) composite at identical
    /// perceptual brightness in Poise's linear `F16` scene buffer!
    #[must_use]
    pub fn decoded_to_ref_white_scale(&self) -> f32 {
        let ref_white = self.luminances.reference_white_nits.max(1.0);
        if self.windows_scrgb {
            // Windows-scRGB: linear 1.0 == 80 cd/m², reference white == 203 cd/m².
            80.0 / ref_white
        } else {
            match self.transfer {
                TransferFunction::St2084Pq => 10_000.0 / ref_white,
                TransferFunction::Hlg => self.luminances.max_nits / ref_white,
                _ => self.luminances.max_nits / ref_white,
            }
        }
    }

    /// Inverse scale factor mapping reference-white-relative linear light (`1.0 = reference white`)
    /// into the normalized linear domain expected by `self.transfer.encode_channel`.
    #[must_use]
    pub fn ref_white_to_encoded_scale(&self) -> f32 {
        1.0 / self.decoded_to_ref_white_scale().max(1e-6)
    }

    /// Peak luminance expressed in reference-white-relative linear units (`1.0` for SDR,
    /// e.g. `1000 / 203 ≈ 4.926` for a 1000-nit HDR10 display).
    #[must_use]
    pub fn peak_in_ref_white_units(&self) -> f32 {
        let ref_white = self.luminances.reference_white_nits.max(1.0);
        (self.effective_peak_nits() / ref_white).max(1.0)
    }

    /// True if `self` and `other` have identical encoding, primaries, and luminance ranges so a
    /// surface can be scanned out directly onto an output without color conversion.
    #[must_use]
    pub fn scanout_compatible_with(&self, other: &Self) -> bool {
        self.transfer == other.transfer
            && self.windows_scrgb == other.windows_scrgb
            && self.primaries.approx_eq(&other.primaries, 1e-4)
            && (self.luminances.reference_white_nits - other.luminances.reference_white_nits).abs()
                <= 1.0
            && (self.effective_peak_nits() - other.effective_peak_nits()).abs() <= 1.0
    }
}

/// Precomputed GPU/CPU parameters for converting a surface from `src` into linear working space
/// (with `working_primaries`, anchored at `1.0 = reference white`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceColorTransform {
    pub src_transfer: TransferFunction,
    /// Multiply decoded linear RGB by this scalar to obtain reference-white-relative linear light.
    pub decode_scale: f32,
    /// 3×3 matrix mapping `src` linear primaries to `working_primaries`.
    pub gamut_matrix: Mat3,
    /// Source peak in reference-white units (used for per-surface tone mapping if needed).
    pub src_peak_ref: f32,
    /// HDR content for a scene whose last pass applies [`sdr_display_light`]: undo it first.
    pub undo_display_curve: bool,
}

impl SurfaceColorTransform {
    #[must_use]
    pub fn new(
        src: &ColorDescription,
        working_primaries: &ColorPrimaries,
        intent: RenderingIntent,
    ) -> Self {
        let src_prim = src.primaries.chromaticities();
        Self {
            src_transfer: src.transfer,
            decode_scale: src.decoded_to_ref_white_scale(),
            gamut_matrix: gamut_conversion_matrix(
                &src_prim,
                working_primaries,
                intent.adapts_white_point(),
            ),
            src_peak_ref: src.peak_in_ref_white_units(),
            undo_display_curve: false,
        }
    }

    #[must_use]
    pub const fn undoing_display_curve(mut self, undo: bool) -> Self {
        self.undo_display_curve = undo;
        self
    }

    /// Transform one electrical RGB pixel into working-space linear RGB (`1.0 = reference white`).
    #[must_use]
    pub fn apply(&self, electrical_rgb: [f32; 3]) -> [f32; 3] {
        let dec = self.src_transfer.decode_rgb(electrical_rgb);
        let scaled = [
            dec[0] * self.decode_scale,
            dec[1] * self.decode_scale,
            dec[2] * self.decode_scale,
        ];
        let working = self.gamut_matrix.mul_vec3(scaled);
        if self.undo_display_curve {
            working.map(sdr_display_light_inverse)
        } else {
            working
        }
    }
}

/// Precomputed GPU/CPU parameters for tone-mapping & encoding the linear `F16` scene buffer
/// (`working_primaries`, `1.0 = reference white`) into the destination output `ColorDescription`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OutputColorTransform {
    pub dst_transfer: TransferFunction,
    /// 3×3 matrix from `working_primaries` to `dst` primaries.
    pub gamut_matrix: Mat3,
    /// Peak scene luminance (in reference-white units) to compress from when tone-mapping.
    pub src_peak_ref: f32,
    /// Target output peak luminance (in reference-white units; `1.0` for SDR).
    pub dst_peak_ref: f32,
    /// Multiply tone-mapped reference-white linear light by this before applying `dst_transfer` OETF.
    pub encode_scale: f32,
    /// True when the destination is SDR: SDR content shows as it is, and light above SDR white
    /// clips per channel.
    pub is_sdr: bool,
    /// Show the scene's SDR light as an SDR screen would ([`sdr_display_light`]).
    pub display_curve: bool,
}

impl OutputColorTransform {
    #[must_use]
    pub fn new(
        working_primaries: &ColorPrimaries,
        dst: &ColorDescription,
        scene_peak_ref: f32,
    ) -> Self {
        let dst_prim = dst.primaries.chromaticities();
        let dst_peak_ref = dst.peak_in_ref_white_units();
        Self {
            dst_transfer: dst.transfer,
            gamut_matrix: gamut_conversion_matrix(working_primaries, &dst_prim, true),
            src_peak_ref: scene_peak_ref.max(dst_peak_ref),
            dst_peak_ref,
            encode_scale: dst.ref_white_to_encoded_scale(),
            is_sdr: !dst.is_hdr(),
            display_curve: false,
        }
    }

    #[must_use]
    pub const fn with_display_curve(mut self, on: bool) -> Self {
        self.display_curve = on;
        self
    }

    /// Tone-map and encode one working-space linear RGB pixel for the destination display.
    #[must_use]
    pub fn apply(&self, linear_working_rgb: [f32; 3]) -> [f32; 3] {
        let light = if self.display_curve {
            linear_working_rgb.map(sdr_display_light)
        } else {
            linear_working_rgb
        };
        let mut rgb = self.gamut_matrix.mul_vec3(light);
        // Clamp negative out-of-gamut excursions unless targeting ExtendedLinear (scRGB).
        if !matches!(self.dst_transfer, TransferFunction::ExtendedLinear) {
            rgb = [rgb[0].max(0.0), rgb[1].max(0.0), rgb[2].max(0.0)];
        }
        let mapped = if self.src_peak_ref > self.dst_peak_ref * 1.001 {
            tonemap_bt2408_rgb(rgb, self.src_peak_ref, self.dst_peak_ref)
        } else {
            // SDR content shows as it is, as SwayFX does (a client's full white is 255);
            // light above SDR white clips per channel in the encode.
            rgb
        };
        let scaled = [
            mapped[0] * self.encode_scale,
            mapped[1] * self.encode_scale,
            mapped[2] * self.encode_scale,
        ];
        self.dst_transfer.encode_rgb(scaled)
    }
}

/// The gamma of an SDR screen. Its sRGB pixels show as `code^2.2`, not as the sRGB curve.
pub const SDR_DISPLAY_GAMMA: f32 = 2.2;

/// Scene light (`1.0` = SDR white, decoded with the sRGB curve) as an SDR screen shows it.
///
/// An SDR output gets the sRGB code back and the screen applies [`SDR_DISPLAY_GAMMA`]. A PQ output
/// is told absolute light, so this step is Poise's there: without it dark greys come out lighter
/// than on the same screen in SDR. Light above SDR white stays as it is.
#[must_use]
pub fn sdr_display_light(x: f32) -> f32 {
    let a = x.abs();
    if a >= 1.0 {
        return x;
    }
    x.signum() * srgb_oetf_extended(a).powf(SDR_DISPLAY_GAMMA)
}

/// Inverse of [`sdr_display_light`]: HDR content on a PQ output goes through it on the way into the
/// scene, so that the output pass gives its light back unchanged.
#[must_use]
pub fn sdr_display_light_inverse(y: f32) -> f32 {
    let a = y.abs();
    if a >= 1.0 {
        return y;
    }
    y.signum() * srgb_eotf_extended(a.powf(1.0 / SDR_DISPLAY_GAMMA))
}

/// Turns premultiplied sRGB pixels into premultiplied pixels for a PQ output, for planes that no
/// shader draws (the cursor plane).
#[derive(Debug, Clone)]
pub struct SdrPlaneEncoder {
    /// Display light of each 8-bit sRGB code, per channel (they differ under a gamma ramp).
    light: [[f32; 256]; 3],
    gamut: Mat3,
    scale: f32,
}

impl SdrPlaneEncoder {
    /// `ramp` is a gamma-control table (`size` red entries, then green, then blue), if one is set.
    #[must_use]
    pub fn new(output: &ColorDescription, ramp: Option<&[u16]>) -> Self {
        let mut light = [[0.0; 256]; 3];
        for (channel, table) in light.iter_mut().enumerate() {
            for (code, out) in table.iter_mut().enumerate() {
                let code = code as f32 / 255.0;
                let code = ramp.map_or(code, |r| sample_ramp(r, channel, code));
                *out = code.powf(SDR_DISPLAY_GAMMA);
            }
        }
        Self {
            light,
            gamut: gamut_conversion_matrix(
                &ColorPrimaries::SRGB,
                &output.primaries.chromaticities(),
                true,
            ),
            scale: output.ref_white_to_encoded_scale(),
        }
    }

    /// Convert `ARGB8888` pixels (little-endian: B, G, R, A) in place.
    pub fn encode_argb8888(&self, pixels: &mut [u8]) {
        for px in pixels.chunks_exact_mut(4) {
            let a = u32::from(px[3]);
            if a == 0 {
                px.fill(0);
                continue;
            }
            let straight = |c: u8| ((u32::from(c) * 255 + a / 2) / a).min(255) as usize;
            let lin = self.gamut.mul_vec3([
                self.light[0][straight(px[2])],
                self.light[1][straight(px[1])],
                self.light[2][straight(px[0])],
            ]);
            let encode = |v: f32| (pq_oetf(v.max(0.0) * self.scale) * a as f32).round() as u8;
            (px[2], px[1], px[0]) = (encode(lin[0]), encode(lin[1]), encode(lin[2]));
        }
    }
}

/// Channel `channel` of a gamma-control table at `x` in `0..=1`, interpolated.
fn sample_ramp(ramp: &[u16], channel: usize, x: f32) -> f32 {
    let size = ramp.len() / 3;
    if size < 2 {
        return x;
    }
    let part = &ramp[channel * size..(channel + 1) * size];
    let at = x.clamp(0.0, 1.0) * (size - 1) as f32;
    let i = (at as usize).min(size - 2);
    let (lo, hi) = (f32::from(part[i]), f32::from(part[i + 1]));
    (lo + (hi - lo) * (at - i as f32)) / f32::from(u16::MAX)
}

/// Complete reference end-to-end pixel transformation from `src` to `dst` via linear light.
#[must_use]
pub fn transform_pixel(
    electrical_rgb: [f32; 3],
    src: &ColorDescription,
    dst: &ColorDescription,
    intent: RenderingIntent,
) -> [f32; 3] {
    let working_prim = dst.primaries.chromaticities();
    let s = SurfaceColorTransform::new(src, &working_prim, intent);
    let o = OutputColorTransform::new(&working_prim, dst, s.src_peak_ref);
    o.apply(s.apply(electrical_rgb))
}

/// Convert a perceptually uniform `Oklch` color (such as Poise's focused borders or AI status
/// halos) directly into linear RGB in `dst_primaries`, preserving perceptual hue and chroma.
#[must_use]
pub fn oklch_to_working_linear(color: Oklch, dst_primaries: &ColorPrimaries) -> LinearRgba {
    let srgb_lin = color.to_linear_rgba();
    let mat = gamut_conversion_matrix(&ColorPrimaries::SRGB, dst_primaries, true);
    let mapped = mat.mul_vec3([srgb_lin.r, srgb_lin.g, srgb_lin.b]);
    LinearRgba::new(
        mapped[0].max(0.0),
        mapped[1].max(0.0),
        mapped[2].max(0.0),
        srgb_lin.a,
    )
}

// ---------------------------------------------------------------------------
// Transfer functions (exact SMPTE ST 2084 PQ, ARIB STD-B67 HLG, IEC sRGB)
// ---------------------------------------------------------------------------

// SMPTE ST 2084 / Rec. ITU-R BT.2100 PQ constants.
const PQ_M1: f64 = 2610.0 / 16384.0;
const PQ_M2: f64 = (2523.0 / 4096.0) * 128.0;
const PQ_C1: f64 = 3424.0 / 4096.0;
const PQ_C2: f64 = (2413.0 / 4096.0) * 32.0;
const PQ_C3: f64 = (2392.0 / 4096.0) * 32.0;

/// SMPTE ST 2084 / BT.2100 PQ EOTF: electrical `[0, 1]` -> normalized optical `[0, 1]` (`1.0 = 10000 cd/m²`).
#[must_use]
pub fn pq_eotf(e: f32) -> f32 {
    let e = f64::from(e.clamp(0.0, 1.0));
    if e <= 0.0 {
        return 0.0;
    }
    let e_pow = e.powf(1.0 / PQ_M2);
    let num = (e_pow - PQ_C1).max(0.0);
    let den = (PQ_C2 - PQ_C3 * e_pow).max(1e-12);
    (num / den).powf(1.0 / PQ_M1) as f32
}

/// SMPTE ST 2084 / BT.2100 PQ inverse EOTF (OETF): normalized optical `[0, 1]` (`1.0 = 10000 cd/m²`) -> electrical `[0, 1]`.
#[must_use]
pub fn pq_oetf(y: f32) -> f32 {
    let y = f64::from(y.clamp(0.0, 1.0));
    if y <= 0.0 {
        return 0.0;
    }
    let y_pow = y.powf(PQ_M1);
    let num = PQ_C1 + PQ_C2 * y_pow;
    let den = 1.0 + PQ_C3 * y_pow;
    (num / den).powf(PQ_M2) as f32
}

/// Convert absolute luminance in `cd/m²` (nits, `0..=10000`) to a PQ electrical code value `[0, 1]`.
#[must_use]
pub fn nits_to_pq(nits: f32) -> f32 {
    pq_oetf((nits / 10_000.0).clamp(0.0, 1.0))
}

/// Convert a PQ electrical code value `[0, 1]` to absolute luminance in `cd/m²` (nits).
#[must_use]
pub fn pq_to_nits(pq: f32) -> f32 {
    pq_eotf(pq) * 10_000.0
}

// ARIB STD-B67 / BT.2100 HLG constants.
const HLG_A: f64 = 0.178_832_77;
const HLG_B: f64 = 1.0 - 4.0 * HLG_A;
const HLG_C: f64 = 0.559_910_73; // 0.5 - HLG_A * ln(4 * HLG_A)

/// ARIB STD-B67 / BT.2100 HLG OETF: normalized scene linear `[0, 1]` -> electrical `[0, 1]`.
#[must_use]
pub fn hlg_oetf(e: f32) -> f32 {
    let e = f64::from(e.clamp(0.0, 1.0));
    if e <= 1.0 / 12.0 {
        (3.0 * e).sqrt() as f32
    } else {
        (HLG_A * (12.0 * e - HLG_B).ln() + HLG_C) as f32
    }
}

/// ARIB STD-B67 / BT.2100 HLG inverse OETF: electrical `[0, 1]` -> normalized scene linear `[0, 1]`.
#[must_use]
pub fn hlg_oetf_inv(v: f32) -> f32 {
    let v = f64::from(v.clamp(0.0, 1.0));
    if v <= 0.5 {
        ((v * v) / 3.0) as f32
    } else {
        ((((v - HLG_C) / HLG_A).exp() + HLG_B) / 12.0) as f32
    }
}

/// Sign-preserving IEC 61966-2-1 sRGB EOTF (supports extended scRGB values).
#[must_use]
pub fn srgb_eotf_extended(c: f32) -> f32 {
    let sign = c.signum();
    let a = c.abs();
    let out = if a <= 0.040_45 {
        a / 12.92
    } else {
        ((a + 0.055) / 1.055).powf(2.4)
    };
    sign * out
}

/// Sign-preserving IEC 61966-2-1 sRGB OETF (supports extended scRGB values).
#[must_use]
pub fn srgb_oetf_extended(c: f32) -> f32 {
    let sign = c.signum();
    let a = c.abs();
    let out = if a <= 0.003_130_8 {
        a * 12.92
    } else {
        1.055 * a.powf(1.0 / 2.4) - 0.055
    };
    sign * out
}

#[inline]
fn mirrored_pow(v: f32, exp: f32) -> f32 {
    if v == 0.0 {
        0.0
    } else {
        v.signum() * v.abs().powf(exp)
    }
}

// ---------------------------------------------------------------------------
// ITU-R BT.2408-7 / Hermite spline luminance-preserving HDR tone-mapping
// ---------------------------------------------------------------------------

/// Scalar ITU-R BT.2408 Hermite knee roll-off mapping `[0, src_peak]` -> `[0, dst_peak]`.
///
/// Below the knee point `ks`, the curve is strictly linear (`y == x`) so SDR content and
/// mid-tones (including Oklch halos and UI elements) remain untouched; above `ks`, a $C^1$
/// cubic Hermite spline smoothly compresses highlights to `dst_peak`.
#[must_use]
pub fn tonemap_bt2408_scalar(x: f32, src_peak: f32, dst_peak: f32) -> f32 {
    let x = x.max(0.0);
    if src_peak <= dst_peak * 1.0001 || dst_peak <= 0.0 {
        return x.min(dst_peak.max(0.0));
    }
    // Work in PQ-like perceptual units or normalized ratio; BT.2408 knee `ks = 1.5 * max_lum - 0.5`
    // in normalized space where `src_peak -> 1.0`.
    let max_lum = (dst_peak / src_peak).clamp(0.01, 1.0);
    let mut ks = (1.5 * max_lum - 0.5).clamp(0.0, max_lum * 0.85);
    if dst_peak > 1.001 {
        // With headroom above SDR white, SDR content next to a highlight keeps its brightness.
        ks = ks.max((1.0 / src_peak).min(max_lum * 0.95));
    }
    let e = (x / src_peak).clamp(0.0, 1.0);
    let mapped_norm = if e <= ks {
        e
    } else {
        let t = ((e - ks) / (1.0 - ks).max(1e-6)).clamp(0.0, 1.0);
        let t2 = t * t;
        let t3 = t2 * t;
        // Cubic Hermite: P(0) = ks, P'(0) = 1 - ks, P(1) = max_lum, P'(1) = 0.
        let h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
        let h10 = t3 - 2.0 * t2 + t;
        let h01 = -2.0 * t3 + 3.0 * t2;
        (h00 * ks + h10 * (1.0 - ks) + h01 * max_lum).clamp(ks, max_lum)
    };
    mapped_norm * src_peak
}

/// Hue-preserving luminance-based BT.2408 HDR tone-mapping for linear RGB.
#[must_use]
pub fn tonemap_bt2408_rgb(rgb: [f32; 3], src_peak: f32, dst_peak: f32) -> [f32; 3] {
    let max_c = rgb[0].max(rgb[1]).max(rgb[2]);
    if max_c <= 1e-6 {
        return [0.0, 0.0, 0.0];
    }
    let mapped_max = tonemap_bt2408_scalar(max_c, src_peak, dst_peak);
    let scale = mapped_max / max_c;
    [
        (rgb[0] * scale).max(0.0),
        (rgb[1] * scale).max(0.0),
        (rgb[2] * scale).max(0.0),
    ]
}

// ---------------------------------------------------------------------------
// Internal 3×3 f64 matrix helpers
// ---------------------------------------------------------------------------

fn mul_mat3_f64(a: [[f64; 3]; 3], b: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let mut out = [[0.0; 3]; 3];
    for r in 0..3 {
        for c in 0..3 {
            out[r][c] = a[r][0] * b[0][c] + a[r][1] * b[1][c] + a[r][2] * b[2][c];
        }
    }
    out
}

fn mul_mat3_vec3_f64(m: [[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

fn invert_3x3_f64(m: [[f64; 3]; 3]) -> Option<[[f64; 3]; 3]> {
    let c00 = m[1][1] * m[2][2] - m[1][2] * m[2][1];
    let c01 = -(m[1][0] * m[2][2] - m[1][2] * m[2][0]);
    let c02 = m[1][0] * m[2][1] - m[1][1] * m[2][0];
    let det = m[0][0] * c00 + m[0][1] * c01 + m[0][2] * c02;
    if det.abs() < 1e-12 {
        return None;
    }
    let inv = 1.0 / det;
    let c10 = -(m[0][1] * m[2][2] - m[0][2] * m[2][1]);
    let c11 = m[0][0] * m[2][2] - m[0][2] * m[2][0];
    let c12 = -(m[0][0] * m[2][1] - m[0][1] * m[2][0]);
    let c20 = m[0][1] * m[1][2] - m[0][2] * m[1][1];
    let c21 = -(m[0][0] * m[1][2] - m[0][2] * m[1][0]);
    let c22 = m[0][0] * m[1][1] - m[0][1] * m[1][0];
    Some([
        [c00 * inv, c10 * inv, c20 * inv],
        [c01 * inv, c11 * inv, c21 * inv],
        [c02 * inv, c12 * inv, c22 * inv],
    ])
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn pq_eotf_oetf_reference_checkpoints() {
        // Known SMPTE ST 2084 / BT.2408 reference code values:
        // 0 nits -> 0.0, 100 nits -> ~0.5081, 203 nits -> ~0.5807, 1000 nits -> ~0.7518, 10000 nits -> 1.0.
        assert_eq!(nits_to_pq(0.0), 0.0);
        assert!((nits_to_pq(100.0) - 0.508_078).abs() < 1e-3);
        assert!((nits_to_pq(203.0) - 0.580_689).abs() < 1e-3);
        assert!((nits_to_pq(1_000.0) - 0.751_827).abs() < 1e-3);
        assert!((nits_to_pq(10_000.0) - 1.0).abs() < 1e-5);

        for &nits in &[
            0.0_f32, 0.005, 1.0, 80.0, 100.0, 203.0, 1000.0, 4000.0, 10000.0,
        ] {
            let pq = nits_to_pq(nits);
            let back = pq_to_nits(pq);
            assert!(
                (back - nits).abs() < 0.05,
                "PQ roundtrip mismatch at {nits} nits: got {back}"
            );
        }
    }

    #[test]
    fn sdr_display_light_is_gamma_22_and_undone_exactly() {
        for code in 0..=255 {
            let code = code as f32 / 255.0;
            let shown = sdr_display_light(srgb_eotf_extended(code));
            assert!((shown - code.powf(2.2)).abs() < 1e-5, "code {code}");
        }
        for i in -300..=300 {
            let y = i as f32 / 100.0;
            let back = sdr_display_light(sdr_display_light_inverse(y));
            assert!((back - y).abs() < 1e-4, "{y} came back as {back}");
        }
    }

    #[test]
    fn cursor_pixels_for_pq_show_white_at_reference_white() {
        let oled = ColorDescription::hdr10_for_display(
            993.0,
            Some(497.0),
            0.000_2,
            ColorPrimaries::DISPLAY_P3,
            496.0,
        );
        let enc = SdrPlaneEncoder::new(&oled, None);
        let white = (nits_to_pq(496.0) * 255.0).round() as u8;
        let mut px = [
            255, 255, 255, 255, 0, 0, 0, 255, 9, 9, 9, 0, 128, 128, 128, 128,
        ];
        enc.encode_argb8888(&mut px);
        assert_eq!(px[..4], [white, white, white, 255]);
        assert_eq!(px[4..8], [0, 0, 0, 255]);
        assert_eq!(px[8..12], [0, 0, 0, 0]);
        // Half-transparent white stays premultiplied white.
        let half = (nits_to_pq(496.0) * 128.0).round() as u8;
        assert_eq!(px[12..], [half, half, half, 128]);

        // A warm ramp (blue to half) takes blue away and leaves red.
        let ramp: Vec<u16> = [65535.0_f32, 65535.0, 32767.0]
            .iter()
            .flat_map(|top| (0..256).map(move |i| (top * i as f32 / 255.0) as u16))
            .collect();
        let mut warm = [255; 4];
        SdrPlaneEncoder::new(&oled, Some(&ramp)).encode_argb8888(&mut warm);
        assert!(warm[0] < white - 20 && warm[2] > white - 4, "{warm:?}");
    }

    #[test]
    fn a_display_description_carries_the_displays_own_numbers() {
        let d = ColorDescription::hdr10_for_display(
            993.4,
            Some(496.7),
            0.000_15,
            ColorPrimaries::DISPLAY_P3,
            40.0,
        );
        assert!(d.is_hdr());
        assert_eq!(d.content_light_level.max_cll_nits, Some(993));
        assert_eq!(d.content_light_level.max_fall_nits, Some(497));
        assert_eq!(d.target_primaries(), ColorPrimaries::DISPLAY_P3);
        // A dim setting is kept, not raised to some minimum white.
        assert_eq!(d.luminances.reference_white_nits, 40.0);
    }

    #[test]
    fn hlg_oetf_roundtrip() {
        for i in 0..=100 {
            let x = i as f32 / 100.0;
            let enc = hlg_oetf(x);
            let dec = hlg_oetf_inv(enc);
            assert!(
                (dec - x).abs() < 1e-5,
                "HLG roundtrip failed at {x}: enc={enc}, dec={dec}"
            );
        }
    }

    #[test]
    fn gamut_matrices_preserve_white_and_roundtrip() {
        for &(src, dst) in &[
            (&ColorPrimaries::SRGB, &ColorPrimaries::DISPLAY_P3),
            (&ColorPrimaries::SRGB, &ColorPrimaries::BT2020),
            (&ColorPrimaries::DISPLAY_P3, &ColorPrimaries::BT2020),
            (&ColorPrimaries::DCI_P3, &ColorPrimaries::SRGB),
            (&ColorPrimaries::ADOBE_RGB, &ColorPrimaries::BT2020),
        ] {
            let fwd = gamut_conversion_matrix(src, dst, true);
            let inv = gamut_conversion_matrix(dst, src, true);
            // Reference white [1, 1, 1] maps to [1, 1, 1] under Bradford adaptation.
            let white = fwd.mul_vec3([1.0, 1.0, 1.0]);
            for c in white {
                assert!((c - 1.0).abs() < 1e-4, "white not preserved: {white:?}");
            }
            // Forward * Inverse == Identity.
            let prod = inv.mul_mat3(fwd);
            assert!(prod.is_identity(1e-4), "roundtrip not identity: {prod:?}");
        }
    }

    #[test]
    fn sdr_to_hdr10_anchors_reference_white_at_203_nits() {
        let sdr = ColorDescription::srgb();
        let hdr10 = ColorDescription::hdr10_bt2020_pq(1000.0, 203.0);

        // SDR white [1, 1, 1] should encode to ~203 nits in PQ (~0.5807)!
        let out = transform_pixel([1.0, 1.0, 1.0], &sdr, &hdr10, RenderingIntent::Perceptual);
        let want = nits_to_pq(203.0);
        for c in out {
            assert!(
                (c - want).abs() < 2e-3,
                "expected SDR white anchored at 203 nits PQ ({want:.4}), got {out:?}"
            );
        }
    }

    #[test]
    fn hdr10_to_sdr_tonemapping_bounds_peaks_and_preserves_black() {
        let hdr10 = ColorDescription::hdr10_bt2020_pq(4000.0, 203.0);
        let sdr = ColorDescription::srgb();

        let black = transform_pixel([0.0, 0.0, 0.0], &hdr10, &sdr, RenderingIntent::Perceptual);
        assert_eq!(black, [0.0, 0.0, 0.0]);

        let peak_pq = nits_to_pq(4000.0);
        let peak_sdr = transform_pixel(
            [peak_pq, peak_pq, peak_pq],
            &hdr10,
            &sdr,
            RenderingIntent::Perceptual,
        );
        for c in peak_sdr {
            assert!(
                (0.95..=1.001).contains(&c),
                "peak should map near 1.0: {peak_sdr:?}"
            );
        }
    }

    #[test]
    fn oklch_halo_converts_cleanly_into_bt2020_linear() {
        let sky = Oklch::new(0.74, 0.14, 235.0, 1.0);
        let srgb_lin = oklch_to_working_linear(sky, &ColorPrimaries::SRGB);
        let bt2020_lin = oklch_to_working_linear(sky, &ColorPrimaries::BT2020);
        // Converting BT.2020 linear back to sRGB linear must match exactly.
        let back = gamut_conversion_matrix(&ColorPrimaries::BT2020, &ColorPrimaries::SRGB, true)
            .mul_vec3([bt2020_lin.r, bt2020_lin.g, bt2020_lin.b]);
        assert!((back[0] - srgb_lin.r).abs() < 1e-4);
        assert!((back[1] - srgb_lin.g).abs() < 1e-4);
        assert!((back[2] - srgb_lin.b).abs() < 1e-4);
    }

    #[test]
    fn chromaticity_encoding_matches_wayland_and_cea861() {
        let d65 = ColorPrimaries::D65;
        assert_eq!(d65.to_wp_1m(), (312_700, 329_000));
        let back = Chromaticity::from_wp_1m(312_700, 329_000);
        assert!((back.x - d65.x).abs() < 1e-6);
        assert!((back.y - d65.y).abs() < 1e-6);
        // 0.3127 * 50000 = 15635, 0.3290 * 50000 = 16450
        assert_eq!(d65.to_cea861_u16(), (15_635, 16_450));
    }

    proptest! {
        #[test]
        fn pq_monotonic_and_invertible(v in 0.0_f32..=1.0_f32, delta in 0.001_f32..=0.5_f32) {
            let v2 = (v + delta).min(1.0);
            prop_assert!(pq_eotf(v2) >= pq_eotf(v));
            prop_assert!(pq_oetf(v2) >= pq_oetf(v));
            let rt = pq_oetf(pq_eotf(v));
            prop_assert!((rt - v).abs() < 1e-4, "v={v} rt={rt}");
        }

        #[test]
        fn bt2408_tonemap_is_monotonic_and_bounded(
            x1 in 0.0_f32..=50.0_f32,
            dx in 0.0_f32..=10.0_f32,
            src_peak in 2.0_f32..=50.0_f32,
            dst_peak in 0.5_f32..=5.0_f32,
        ) {
            let src_peak = src_peak.max(dst_peak + 0.1);
            let x1 = x1.min(src_peak);
            let x2 = (x1 + dx).min(src_peak);
            let y1 = tonemap_bt2408_scalar(x1, src_peak, dst_peak);
            let y2 = tonemap_bt2408_scalar(x2, src_peak, dst_peak);
            prop_assert!(y1 >= 0.0 && y1 <= dst_peak + 1e-4);
            prop_assert!(y2 >= y1 - 1e-5, "non-monotonic: x1={x1}->y1={y1}, x2={x2}->y2={y2}");
        }

        #[test]
        fn transfer_functions_roundtrip_unit_interval(v in 0.0_f32..=1.0_f32) {
            for tf in [
                TransferFunction::Srgb,
                TransferFunction::Gamma22,
                TransferFunction::Gamma28,
                TransferFunction::Bt1886,
                TransferFunction::St2084Pq,
                TransferFunction::Hlg,
                TransferFunction::ExtendedLinear,
                TransferFunction::Power(2.6),
            ] {
                let back = tf.encode_channel(tf.decode_channel(v));
                prop_assert!((back - v).abs() < 1e-4, "tf={tf:?} v={v} back={back}");
            }
        }
    }
}
