//! What the Vulkan renderer needs beyond `crate::geometry`.
//!
//! Targets hold their bottom row first, as GL's do. A Vulkan viewport with a positive height maps
//! clip space to memory exactly as GL does, so transforms, scissors and derivatives are the same.

use poise_math::{Rect, Squircle, Srgba};
use poise_types::parse_hex_rgb;

use crate::geometry::Scissor;

/// `region` (top-left output pixels) in the rows of a target of another size.
pub(super) fn region_scissor(region: Rect, out: (u32, u32), dst: (u32, u32)) -> Scissor {
    let (dw, dh) = (dst.0 as i32, dst.1 as i32);
    let out_h = out.1 as f32;
    let sx = dst.0 as f32 / out.0.max(1) as f32;
    let sy = dst.1 as f32 / out.1.max(1) as f32;
    let x0 = (region.x * sx).floor().max(0.0) as i32;
    let x1 = ((region.right() * sx).ceil() as i32).min(dw);
    let y0 = ((out_h - region.bottom()) * sy).floor().max(0.0) as i32;
    let y1 = (((out_h - region.y) * sy).ceil() as i32).min(dh);
    (x0, y0, (x1 - x0).max(0), (y1 - y0).max(0))
}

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
