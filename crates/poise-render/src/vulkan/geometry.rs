//! What the Vulkan renderer needs beyond `crate::geometry`.
//!
//! Targets hold their bottom row first, as GL's do. A Vulkan viewport with a positive height maps
//! clip space to memory exactly as GL does, so transforms, scissors and derivatives are the same.

use poise_math::{Squircle, Srgba};
use poise_types::parse_hex_rgb;

pub(super) fn parse_hex_linear_rgb(spec: &str) -> (bool, [f32; 3]) {
    let Some([r, g, b]) = parse_hex_rgb(spec.trim()) else {
        return (false, [0.0; 3]);
    };
    let lin = Srgba::from_u8(r, g, b, 255).to_linear();
    (true, [lin.r, lin.g, lin.b])
}

pub(super) fn scale_clip(clip: Option<Squircle>, k: f32) -> Option<Squircle> {
    clip.map(|c| Squircle::new(c.radius * k, c.exponent))
}
