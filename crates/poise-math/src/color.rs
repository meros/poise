//! Colours in linear light, in sRGB and in Oklab, and the way between them.

use serde::{Deserialize, Serialize};

/// Linear-light RGBA color (suitable for F16 composition, blending, and blur).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct LinearRgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl LinearRgba {
    pub const BLACK: Self = Self::new(0.0, 0.0, 0.0, 1.0);
    pub const WHITE: Self = Self::new(1.0, 1.0, 1.0, 1.0);

    #[must_use]
    pub const fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    #[must_use]
    pub fn to_array(self) -> [f32; 4] {
        [self.r, self.g, self.b, self.a]
    }

    #[must_use]
    pub fn to_srgba(self) -> Srgba {
        Srgba {
            r: linear_to_srgb_channel(self.r),
            g: linear_to_srgb_channel(self.g),
            b: linear_to_srgb_channel(self.b),
            a: self.a.clamp(0.0, 1.0),
        }
    }

    #[must_use]
    pub fn to_oklab(self) -> Oklab {
        let l = 0.412_221_47 * self.r + 0.536_332_55 * self.g + 0.051_445_995 * self.b;
        let m = 0.211_903_5 * self.r + 0.680_699_5 * self.g + 0.107_396_96 * self.b;
        let s = 0.088_302_46 * self.r + 0.281_718_85 * self.g + 0.629_978_7 * self.b;

        let l_ = l.cbrt();
        let m_ = m.cbrt();
        let s_ = s.cbrt();

        Oklab {
            l: 0.210_454_26 * l_ + 0.793_617_8 * m_ - 0.004_072_047 * s_,
            a: 1.977_998_5 * l_ - 2.428_592_2 * m_ + 0.450_593_7 * s_,
            b: 0.025_904_037 * l_ + 0.782_771_77 * m_ - 0.808_675_77 * s_,
            alpha: self.a,
        }
    }
}

/// sRGB-encoded RGBA color in `[0.0, 1.0]`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Srgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Srgba {
    #[must_use]
    pub const fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    #[must_use]
    pub fn from_u8(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self {
            r: f32::from(r) / 255.0,
            g: f32::from(g) / 255.0,
            b: f32::from(b) / 255.0,
            a: f32::from(a) / 255.0,
        }
    }

    #[must_use]
    pub fn to_linear(self) -> LinearRgba {
        LinearRgba {
            r: srgb_to_linear_channel(self.r),
            g: srgb_to_linear_channel(self.g),
            b: srgb_to_linear_channel(self.b),
            a: self.a.clamp(0.0, 1.0),
        }
    }
}

/// Perceptual Oklab color space (Björn Ottosson).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Oklab {
    pub l: f32,
    pub a: f32,
    pub b: f32,
    pub alpha: f32,
}

impl Oklab {
    #[must_use]
    pub fn to_linear_rgba(self) -> LinearRgba {
        let l_ = self.l + 0.396_337_78 * self.a + 0.215_803_76 * self.b;
        let m_ = self.l - 0.105_561_346 * self.a - 0.063_854_17 * self.b;
        let s_ = self.l - 0.089_484_18 * self.a - 1.291_485_5 * self.b;

        let l = l_ * l_ * l_;
        let m = m_ * m_ * m_;
        let s = s_ * s_ * s_;

        LinearRgba {
            r: 4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_94 * s,
            g: -1.268_438 * l + 2.609_757_4 * m - 0.341_319_38 * s,
            b: -0.004_196_086_3 * l - 0.703_418_6 * m + 1.707_614_7 * s,
            a: self.alpha,
        }
    }

    #[must_use]
    pub fn to_oklch(self) -> Oklch {
        let c = self.a.hypot(self.b);
        let h = self.b.atan2(self.a).to_degrees().rem_euclid(360.0);
        Oklch {
            l: self.l,
            c,
            h,
            alpha: self.alpha,
        }
    }
}

/// Cylindrical Oklch color (Lightness, Chroma, Hue in degrees `[0, 360)`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Oklch {
    pub l: f32,
    pub c: f32,
    pub h: f32,
    pub alpha: f32,
}

impl Oklch {
    #[must_use]
    pub const fn new(l: f32, c: f32, h_deg: f32, alpha: f32) -> Self {
        Self {
            l,
            c,
            h: h_deg,
            alpha,
        }
    }

    #[must_use]
    pub fn to_oklab(self) -> Oklab {
        let rad = self.h.to_radians();
        Oklab {
            l: self.l,
            a: self.c * rad.cos(),
            b: self.c * rad.sin(),
            alpha: self.alpha,
        }
    }

    #[must_use]
    pub fn to_linear_rgba(self) -> LinearRgba {
        self.to_oklab().to_linear_rgba()
    }

    /// Shortest-arc perceptual hue interpolation for smooth focus borders & gradients.
    #[must_use]
    pub fn lerp(self, other: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        let mut dh = (other.h - self.h).rem_euclid(360.0);
        if dh > 180.0 {
            dh -= 360.0;
        }
        Self {
            l: self.l + (other.l - self.l) * t,
            c: self.c + (other.c - self.c) * t,
            h: (self.h + dh * t).rem_euclid(360.0),
            alpha: self.alpha + (other.alpha - self.alpha) * t,
        }
    }
}

fn srgb_to_linear_channel(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.040_45 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb_channel(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// A see-through fill of `color` that looks, over `backdrop`, as `alpha` does when it is blended
/// in sRGB. Fills are blended in linear light, where the same number is far stronger or weaker.
#[must_use]
pub fn fill_over(color: Srgba, alpha: f32, backdrop: Srgba) -> LinearRgba {
    let mix = |a: f32, b: f32, t: f32| a + (b - a) * t;
    let luminance = |c: Srgba| {
        let c = c.to_linear();
        0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b
    };
    let mixed = Srgba::new(
        mix(backdrop.r, color.r, alpha),
        mix(backdrop.g, color.g, alpha),
        mix(backdrop.b, color.b, alpha),
        1.0,
    );
    let (from, to) = (luminance(backdrop), luminance(color));
    let a = if (to - from).abs() < 1e-3 {
        alpha
    } else {
        ((luminance(mixed) - from) / (to - from)).clamp(0.0, 1.0)
    };
    LinearRgba {
        a,
        ..color.to_linear()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linear_oklab_oklch_roundtrip() {
        let src = Srgba::from_u8(98, 174, 239, 255).to_linear();
        let back = src.to_oklab().to_oklch().to_linear_rgba();
        assert!((src.r - back.r).abs() < 1e-4);
        assert!((src.g - back.g).abs() < 1e-4);
        assert!((src.b - back.b).abs() < 1e-4);
    }

    #[test]
    fn oklch_lerp_takes_shortest_hue_arc() {
        let a = Oklch::new(0.7, 0.15, 350.0, 1.0);
        let b = Oklch::new(0.7, 0.15, 10.0, 1.0);
        let mid = a.lerp(b, 0.5);
        assert!(mid.h.abs() < 1e-3 || (mid.h - 360.0).abs() < 1e-3);
    }
}
