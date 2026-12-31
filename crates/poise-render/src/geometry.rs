//! Where things land on an output. Both renderers use it.
//!
//! Targets hold their bottom row first, as GL's do, and a [`Scissor`] is in those rows.

use poise_math::{Mat4, Rect, Squircle};
use poise_scene::{HeavySides, RoundedRect};
use poise_types::LayerEffects;
use poise_types::OutputTransform;

use crate::graph::{DrawOp, PassKind, RenderGraph};

/// `(x, y, w, h)` in a target's own rows.
pub type Scissor = (i32, i32, i32, i32);

/// `u_plain_blur` of the glass shader: 0 draws glass, 1 a blur in the whole shape, 2 a blur that
/// leaves out where the client's picture, which `has_picture` says is there to read, is clear.
pub fn plain_blur(material: &LayerEffects, has_picture: bool) -> i32 {
    match (
        material.liquid_glass,
        material.blur_ignore_transparent && has_picture,
    ) {
        (true, _) => 0,
        (false, false) => 1,
        (false, true) => 2,
    }
}

/// [`quad_transform`] for a quad that samples a texture (a surface, a crossfade, an offscreen
/// group): a pure translation is snapped to whole physical pixels, as on wlroots, so a buffer
/// drawn at the output's scale reaches the screen 1:1 at a fractional scale too (see
/// `crate::graph::snap_span`). Solid quads keep their exact fractional coverage.
pub fn texture_quad_transform(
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

/// How many pixels of a [`texture_quad_transform`] a picture of `size` logical pixels takes: whole
/// ones where that snaps, as its buffer has, or a fractional scale would blur it by half a pixel.
pub fn picture_size(size: (f32, f32), world_transform: &Mat4, scale: f32) -> (f32, f32) {
    let (w, h) = (size.0 * scale, size.1 * scale);
    if world_transform.is_pure_2d_translation() {
        (w.round().max(1.0), h.round().max(1.0))
    } else {
        (w, h)
    }
}

/// Build the GPU `(u_transform, u_quad_size)` mapping local quad pixel coords `[0..w, 0..h]` to
/// output-relative physical screen pixels.
///
/// For pure 2D translation transforms, uses `world_bounds` directly so cropped surfaces keep
/// exact 1:1 bounds; for general `Mat4` transforms (rotation, scale, skew, perspective), lifts
/// `world_transform` natively into physical screen coordinates.
pub fn quad_transform(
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

/// How large a quad of `size` drawn by [`quad_transform`] is on the output, in its pixels: a quad
/// that is scaled has the size it would have without.
pub fn shown_size((w, h): (f32, f32), world_transform: &Mat4) -> (f32, f32) {
    let (sx, sy) = world_transform.approx_2d_scale();
    (w * sx, h * sy)
}

/// Local units per world unit of a quad drawn by [`quad_transform`]: 1 for a pure translation
/// (the quad is drawn in world units), else the inverse of the world scale the scene folded into
/// clip radii and border thickness (`min(sx, sy)`, as in poise-scene's `scale_squircle`).
pub fn quad_local_units(world_transform: &Mat4) -> f32 {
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

/// The shape a texture is drawn through, in the units of its quad.
#[derive(Debug, Clone, Copy)]
pub struct QuadShape {
    pub rect: [f32; 4],
    /// Top left, top right, bottom right, bottom left.
    pub radii: [f32; 4],
    pub exponent: f32,
}

impl QuadShape {
    /// All of a quad of `size`, within `clip`.
    pub fn whole((w, h): (f32, f32), clip: Option<Squircle>) -> Self {
        let clip = clip.unwrap_or(Squircle::SHARP);
        // A side that the shape goes on past is no edge of it: an edge would be soft, and what is
        // below would show between two pieces of one window.
        let [above, below] = clip.past;
        Self {
            rect: [0.0, -above, w, h + above + below],
            radii: [clip.radius; 4],
            exponent: clip.exponent,
        }
    }

    /// `rounded`, in the coordinates of `local`, for a quad of `size` that draws `local`.
    pub fn cut(rounded: RoundedRect, local: Rect, size: (f32, f32)) -> Self {
        let kx = size.0 / local.w.max(1e-4);
        let ky = size.1 / local.h.max(1e-4);
        let r = rounded.rect;
        Self {
            rect: [
                (r.x - local.x) * kx,
                (r.y - local.y) * ky,
                r.w * kx,
                r.h * ky,
            ],
            radii: rounded.radii.map(|radius| radius * kx.min(ky)),
            exponent: 2.0,
        }
    }

    /// It cuts nothing off.
    pub fn is_sharp(&self) -> bool {
        self.radii.iter().all(|r| *r <= 0.001)
    }
}

/// The size on the output of all of a texture of `texture` pixels, when its part `src` is shown at
/// `shown`: what the level of a small copy is chosen by.
pub fn whole_shown(shown: (f32, f32), src: Option<Rect>, texture: (f32, f32)) -> (f32, f32) {
    match src {
        Some(src) if src.w > 0.0 && src.h > 0.0 => {
            (shown.0 * texture.0 / src.w, shown.1 * texture.1 / src.h)
        }
        _ => shown,
    }
}

/// `size` across and down in a texture that is stored with `turn`, or of the picture in it.
pub fn turned(size: (f32, f32), turn: OutputTransform) -> (f32, f32) {
    if turn.swaps_axes() {
        (size.1, size.0)
    } else {
        size
    }
}

/// Where a quad reads a texture: at `uv.xy + p * uv.zw` for the point `p` of it, `(0, 0)` at its
/// upper left. With `swapped`, across the quad is down in the texture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sampling {
    pub uv: [f32; 4],
    pub swapped: i32,
}

impl Sampling {
    /// `src`, in the pixels of the picture as it shows and all of it for `None`, of a texture of
    /// `stored` pixels that holds the picture turned by `turn`. `bottom_up`: the first row in memory
    /// is the bottom one.
    pub fn of(
        src: Option<Rect>,
        stored: (u32, u32),
        turn: OutputTransform,
        bottom_up: bool,
    ) -> Self {
        let (w, h) = turn.transformed_size(stored.0.max(1), stored.1.max(1));
        let (w, h) = (w as f32, h as f32);
        let [u, v, du, dv] = match src {
            Some(r) if r.w > 0.0 && r.h > 0.0 => {
                [r.x / w, r.y / h, r.w / w, r.h / h].map(|v| v.clamp(0.0, 1.0))
            }
            _ => [0.0, 0.0, 1.0, 1.0],
        };
        let back = |(from, span): (f32, f32)| (1.0 - from, -span);
        let (across, down) = ((u, du), (v, dv));
        let (x, y) = match turn {
            OutputTransform::Normal => (across, down),
            OutputTransform::Rotate90 => (down, back(across)),
            OutputTransform::Rotate180 => (back(across), back(down)),
            OutputTransform::Rotate270 => (back(down), across),
            OutputTransform::Flipped => (back(across), down),
            OutputTransform::Flipped90 => (down, across),
            OutputTransform::Flipped180 => (across, back(down)),
            OutputTransform::Flipped270 => (back(down), back(across)),
        };
        let y = if bottom_up { back(y) } else { y };
        Self {
            uv: [x.0, y.0, x.1, y.1],
            swapped: i32::from(turn.swaps_axes()),
        }
    }

    /// All of a target that Poise drew itself: its first row is the bottom one.
    pub const TARGET: Self = Self {
        uv: [0.0, 1.0, 1.0, -1.0],
        swapped: 0,
    };
}

/// How an outline is drawn, in the units of its quad.
#[derive(Debug, Clone, Copy, Default)]
pub struct Outline {
    /// Its width; at 0 the shape is filled.
    pub thickness: f32,
    /// Sides on which it is wider.
    pub heavy: Option<HeavySides>,
}

impl Outline {
    /// Of a [`DrawOp::HaloOutline`]: never thinner than a pixel.
    pub fn of(thickness: f32, heavy: Option<HeavySides>, scale: f32, world: &Mat4) -> Self {
        let k = quad_local_units(world);
        Self {
            thickness: (thickness * scale * k).max(k),
            heavy: heavy.map(|heavy| HeavySides {
                by: heavy.by.map(|by| by * scale * k),
                ..heavy
            }),
        }
    }

    /// The parts of the output around the empty inside of an outline, whose quad of `size` lies on it
    /// by `transform`: what is drawn has all its pixels in them. The GPU would run the shader for
    /// every pixel of a window to find that its inside stays as it is. `None` where the inside is too
    /// small for four draws to pay, or lies askew.
    pub fn around(
        &self,
        transform: &Mat4,
        size: (f32, f32),
        clip: Option<Squircle>,
    ) -> Option<[Rect; 4]> {
        const WORTH: f32 = 1_000_000.0;
        // The edges are smoothed over a pixel.
        const EDGE: f32 = 2.0;
        if self.thickness <= 0.0 || size.0 * size.1 < WORTH || !transform.is_axis_aligned_2d() {
            return None;
        }
        let heavy = self.heavy.map_or([0.0; 4], |heavy| heavy.by);
        let widest = heavy.into_iter().fold(self.thickness, f32::max);
        let wide = widest + clip.map_or(0.0, |c| c.radius);
        let outer = transform.transform_rect_aabb(Rect::new(0.0, 0.0, size.0, size.1));
        let inner = Rect::new(wide, wide, size.0 - 2.0 * wide, size.1 - 2.0 * wide);
        if inner.w <= 0.0 || inner.h <= 0.0 {
            return None;
        }
        let inner = transform.transform_rect_aabb(inner);
        let (x0, y0) = ((inner.x + EDGE).ceil(), (inner.y + EDGE).ceil());
        let (x1, y1) = (
            (inner.right() - EDGE).floor(),
            (inner.bottom() - EDGE).floor(),
        );
        if (x1 - x0) * (y1 - y0) < WORTH || x1 <= x0 {
            return None;
        }
        let outer = Rect::new(
            (outer.x - EDGE).floor(),
            (outer.y - EDGE).floor(),
            (outer.w + 2.0 * EDGE).ceil() + 1.0,
            (outer.h + 2.0 * EDGE).ceil() + 1.0,
        );
        Some([
            Rect::new(outer.x, outer.y, outer.w, y0 - outer.y),
            Rect::new(outer.x, y1, outer.w, outer.bottom() - y1),
            Rect::new(outer.x, y0, x0 - outer.x, y1 - y0),
            Rect::new(x1, y0, outer.right() - x1, y1 - y0),
        ])
    }
}

/// Round each edge of a physical rect to the nearest whole pixel.
pub fn snap_to_pixels(r: Rect) -> Rect {
    let (x0, y0) = (r.x.round(), r.y.round());
    let (x1, y1) = (r.right().round(), r.bottom().round());
    Rect::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
}

/// Conservative output-relative physical bounding box of `op` for scissor-slice culling.
pub fn op_physical_bounds(op: &DrawOp, origin_x: f32, origin_y: f32, scale: f32) -> Option<Rect> {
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

/// Compute the maximum scene peak luminance in reference-white units across the output and all
/// color-managed surfaces in `graph`.
pub fn compute_scene_peak_ref(graph: &RenderGraph) -> f32 {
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

/// Convert a top-left physical pixel rect into a GL scissor box `(x, y, w, h)` for a bottom-up
/// FBO (`flip_y == false`) or a top-down flipped scanout target (`flip_y == true`).
#[must_use]
pub fn rect_to_gl_scissor(rect: Rect, out_w: i32, out_h: i32, flip_y: bool) -> Option<Scissor> {
    let x0 = (rect.x.floor() as i32).clamp(0, out_w);
    let x1 = (rect.right().ceil() as i32).clamp(0, out_w);
    let y0_top = (rect.y.floor() as i32).clamp(0, out_h);
    let y1_top = (rect.bottom().ceil() as i32).clamp(0, out_h);
    let w = x1 - x0;
    let h = y1_top - y0_top;
    if w <= 0 || h <= 0 {
        return None;
    }
    let y = if flip_y { y0_top } else { out_h - y1_top };
    Some((x0, y, w, h))
}

/// What `part` leaves of the scissor in force. `None`: nothing.
pub fn both_scissors(part: Scissor, scissor: Option<Scissor>) -> Option<Scissor> {
    let Some(other) = scissor else {
        return Some(part);
    };
    let (x, y) = (part.0.max(other.0), part.1.max(other.1));
    let right = (part.0 + part.2).min(other.0 + other.2);
    let top = (part.1 + part.3).min(other.1 + other.3);
    (right > x && top > y).then_some((x, y, right - x, top - y))
}

/// The GL scissor for ops under `clip` (top-left physical pixels) inside the damage `slice`
/// (`None`: the whole output). `None` means no scissor at all; an empty intersection is a
/// zero-sized scissor that draws nothing.
pub fn clipped_scissor(
    slice: Option<Rect>,
    clip: Option<Rect>,
    out_w: i32,
    out_h: i32,
) -> Option<Scissor> {
    let area = match (slice, clip) {
        (None, None) => return None,
        (Some(s), None) => s,
        (None, Some(c)) => c,
        (Some(s), Some(c)) => match s.intersection(c) {
            Some(i) => i,
            None => return Some((0, 0, 0, 0)),
        },
    };
    Some(rect_to_gl_scissor(area, out_w, out_h, false).unwrap_or((0, 0, 0, 0)))
}
