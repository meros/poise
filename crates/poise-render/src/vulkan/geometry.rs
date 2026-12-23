//! Where things land on the output, in the GLES renderer's terms.
//!
//! These are copies of private helpers in `gles/mod.rs` and `gles/pool.rs`, which other branches are
//! changing. The pixel comparison in `tests/vulkan_parity.rs` catches a copy that falls behind.
//!
//! Targets hold their bottom row first, as GL's do. A Vulkan viewport with a positive height maps
//! clip space to memory exactly as GL does, so transforms, scissors and derivatives are the same.

use poise_math::{Mat4, Rect, Squircle, Srgba};
use poise_types::parse_hex_rgb;

use super::recorder::Scissor;
use crate::graph::{DrawOp, PassKind, RenderGraph};

/// [`quad_transform`] for a quad that samples a texture (a surface, a crossfade, an offscreen
/// group): a pure translation is snapped to whole physical pixels, as on wlroots, so a buffer
/// drawn at the output's scale reaches the screen 1:1 at a fractional scale too (see
/// `crate::graph::snap_span`). Solid quads keep their exact fractional coverage.
pub(super) fn texture_quad_transform(
    local_rect: Rect,
    world_bounds: Rect,
    world_transform: Mat4,
    origin_x: f32,
    origin_y: f32,
    scale: f32,
) -> (Mat4, (f32, f32)) {
    if world_transform.is_pure_2d_translation() {
        let (px, pw) = crate::graph::snap_span(world_bounds.x - origin_x, world_bounds.w, scale);
        let (py, ph) = crate::graph::snap_span(world_bounds.y - origin_y, world_bounds.h, scale);
        return (Mat4::translation(px, py, 0.0), (pw, ph));
    }
    quad_transform(
        local_rect,
        world_bounds,
        world_transform,
        origin_x,
        origin_y,
        scale,
    )
}

/// Build the GPU `(u_transform, u_quad_size)` mapping local quad pixel coords `[0..w, 0..h]` to
/// output-relative physical screen pixels.
///
/// For pure 2D translation transforms, uses `world_bounds` directly so cropped surfaces keep
/// exact 1:1 bounds; for general `Mat4` transforms (rotation, scale, skew, perspective), lifts
/// `world_transform` natively into physical screen coordinates.
pub(super) fn quad_transform(
    local_rect: Rect,
    world_bounds: Rect,
    world_transform: Mat4,
    origin_x: f32,
    origin_y: f32,
    scale: f32,
) -> (Mat4, (f32, f32)) {
    if world_transform.is_pure_2d_translation() {
        let px = (world_bounds.x - origin_x) * scale;
        let py = (world_bounds.y - origin_y) * scale;
        let pw = world_bounds.w * scale;
        let ph = world_bounds.h * scale;
        (Mat4::translation(px, py, 0.0), (pw, ph))
    } else {
        let inv_scale = 1.0 / scale.max(1e-4);
        let qsize = (local_rect.w * scale, local_rect.h * scale);
        let u_transform = Mat4::scale(scale, scale, 1.0)
            * Mat4::translation(-origin_x, -origin_y, 0.0)
            * world_transform
            * Mat4::translation(local_rect.x, local_rect.y, 0.0)
            * Mat4::scale(inv_scale, inv_scale, 1.0);
        (u_transform, qsize)
    }
}

/// Local units per world unit of a quad drawn by [`quad_transform`]: 1 for a pure translation
/// (the quad is drawn in world units), else the inverse of the world scale the scene folded into
/// clip radii and border thickness (`min(sx, sy)`, as in poise-scene's `scale_squircle`).
pub(super) fn quad_local_units(world_transform: &Mat4) -> f32 {
    if world_transform.is_pure_2d_translation() {
        return 1.0;
    }
    let (sx, sy) = world_transform.approx_2d_scale();
    let s = sx.min(sy).max(1e-4);
    if (s - 1.0).abs() <= 1e-4 {
        1.0
    } else {
        1.0 / s
    }
}

/// Compute the maximum scene peak luminance in reference-white units across the output and all
/// color-managed surfaces in `graph`.
pub(super) fn compute_scene_peak_ref(graph: &RenderGraph) -> f32 {
    let mut peak = graph.output_color.peak_in_ref_white_units().max(1.0);
    for pass in &graph.passes {
        match &pass.kind {
            PassKind::MainComposite { ops } | PassKind::OffscreenGroup { ops, .. } => {
                for op in ops {
                    match op {
                        DrawOp::Surface {
                            color_description, ..
                        }
                        | DrawOp::CrossfadeSurface {
                            color_description, ..
                        } => {
                            peak = peak.max(color_description.peak_in_ref_white_units());
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    peak
}

pub(super) fn snap_to_pixels(r: Rect) -> Rect {
    let (x0, y0) = (r.x.round(), r.y.round());
    let (x1, y1) = (r.right().round(), r.bottom().round());
    Rect::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
}

/// Conservative output-relative physical bounding box of `op` for scissor-slice culling.
pub(super) fn op_physical_bounds(
    op: &DrawOp,
    origin_x: f32,
    origin_y: f32,
    scale: f32,
) -> Option<Rect> {
    let to_phys = |r: Rect| -> Rect {
        Rect::new(
            (r.x - origin_x) * scale,
            (r.y - origin_y) * scale,
            r.w * scale,
            r.h * scale,
        )
    };
    match op {
        DrawOp::Clip { .. } => None,
        DrawOp::Wallpaper { rect, .. }
        | DrawOp::SolidRect { rect, .. }
        | DrawOp::HaloOutline { rect, .. }
        | DrawOp::Text { rect, .. }
        | DrawOp::BackdropBlurOverlay { rect, .. } => Some(to_phys(*rect)),
        DrawOp::Surface { world_bounds, .. } | DrawOp::CrossfadeSurface { world_bounds, .. } => {
            Some(to_phys(*world_bounds))
        }
        DrawOp::OffscreenGroup { bounds, .. } => Some(to_phys(*bounds)),
        DrawOp::WindowShadow {
            window,
            blur_radius,
            offset,
            ..
        } => {
            let expanded = window.expand(*blur_radius);
            Some(to_phys(Rect::new(
                expanded.x + offset[0],
                expanded.y + offset[1],
                expanded.w,
                expanded.h,
            )))
        }
        DrawOp::LiquidGlassOverlay { origin, shapes, .. } => {
            let mut acc: Option<Rect> = None;
            for s in shapes {
                let r = Rect::new(origin.x + s.rect.x, origin.y + s.rect.y, s.rect.w, s.rect.h);
                acc = Some(match acc {
                    Some(prev) => prev.union(r),
                    None => r,
                });
            }
            acc.map(to_phys)
        }
        DrawOp::XrayBlur { .. } => None,
    }
}

/// A top-left physical rectangle as a scissor in the target's rows.
fn rect_scissor(rect: Rect, out_w: i32, out_h: i32) -> Option<Scissor> {
    let x0 = (rect.x.floor() as i32).clamp(0, out_w);
    let x1 = (rect.right().ceil() as i32).clamp(0, out_w);
    let y0 = (rect.y.floor() as i32).clamp(0, out_h);
    let y1 = (rect.bottom().ceil() as i32).clamp(0, out_h);
    (x1 > x0 && y1 > y0).then_some((x0, out_h - y1, x1 - x0, y1 - y0))
}

/// The scissor of a scene clip; an empty one draws nothing.
pub(super) fn clip_scissor(clip: Option<Rect>, out_w: i32, out_h: i32) -> Option<Scissor> {
    clip.map(|c| rect_scissor(c, out_w, out_h).unwrap_or((0, 0, 0, 0)))
}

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
