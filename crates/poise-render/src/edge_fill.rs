//! The colour that a resize cross-fade shows where one of its frames, or both, has no pixels.

use poise_math::LinearRgba;
use poise_scene::dominant_edge_color;

/// A frame whose edge colour the compositor did not give is drawn to a square this wide, in linear
/// premultiplied light, and its colour is sampled from that.
pub const EDGE_SAMPLE: u32 = 32;

/// `color` as a texel of the client's buffer, which the cross-fade shader decodes like one.
#[must_use]
pub fn edge_fill_texel(color: LinearRgba) -> [f32; 4] {
    let c = color.to_srgba();
    [c.r * c.a, c.g * c.a, c.b * c.a, c.a]
}

/// The dominant edge colour of a square of [`EDGE_SAMPLE`] pixels in linear premultiplied light,
/// with its bottom row first.
#[must_use]
pub fn sampled_edge_color(pixels: &[[f32; 4]]) -> Option<LinearRgba> {
    let side = EDGE_SAMPLE as usize;
    if pixels.len() < side * side {
        return None;
    }
    dominant_edge_color(EDGE_SAMPLE, EDGE_SAMPLE, |x, y| {
        let [r, g, b, a] = pixels[(side - 1 - y) * side + x];
        if a <= 0.0 {
            return [0; 4];
        }
        edge_fill_texel(LinearRgba::new(r / a, g / a, b / a, a))
            .map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8)
    })
}

/// An IEEE 754 half float, as `R16G16B16A16_SFLOAT` images hold.
#[cfg(any(feature = "vulkan", test))]
#[must_use]
pub fn half_to_f32(bits: u16) -> f32 {
    let sign = if bits & 0x8000 == 0 { 1.0 } else { -1.0 };
    let exponent = i32::from(bits >> 10 & 0x1f);
    let fraction = f32::from(bits & 0x3ff) / 1024.0;
    match exponent {
        0 => sign * fraction * 2f32.powi(-14),
        31 if fraction == 0.0 => sign * f32::INFINITY,
        31 => f32::NAN,
        e => sign * (1.0 + fraction) * 2f32.powi(e - 15),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_floats_decode() {
        for (bits, value) in [
            (0x0000, 0.0),
            (0x0001, 2f32.powi(-24)),
            (0x3800, 0.5),
            (0x3c00, 1.0),
            (0xc000, -2.0),
            (0x7bff, 65504.0),
            (0x7c00, f32::INFINITY),
        ] {
            assert_eq!(half_to_f32(bits), value, "{bits:#06x}");
        }
        assert!(half_to_f32(0x7e00).is_nan());
    }
}
