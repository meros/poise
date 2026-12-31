//! One operation of a frame: where it lands on its canvas, and which program draws it.

use std::collections::HashMap;

use poise_math::{ColorPrimaries, LinearRgba, Mat3, Mat4, Rect, Squircle};
use poise_scene::HeavySides;
use poise_types::FontFamily;
use poise_types::OutputTransform;
use smithay::backend::renderer::Texture;
use smithay::backend::renderer::gles::ffi::types::GLuint;

use super::{Scissor, apply_scissor};
use crate::OutputPoolKey;
use crate::backend::FrameStats;
use crate::copies;
use crate::geometry::{
    Outline, QuadShape, Sampling, both_scissors, picture_size, quad_local_units, quad_transform,
    rect_to_gl_scissor, shown_size, texture_quad_transform, turned, whole_shown,
};
use crate::gles::ImportedTexture;
use crate::gles::pipeline::GlesPipeline;
use crate::gles::state_cache::CachedGl;
use crate::graph::{DrawOp, PassId, SceneSpace, snap_span, snapped_src};

/// Shown for a window whose picture is gone.
const NO_PICTURE: LinearRgba = LinearRgba::new(0.012, 0.016, 0.025, 1.0);

/// What operations are drawn on: the output's scene, or the picture of a group of surfaces.
#[derive(Clone, Copy)]
pub(super) struct Canvas<'a> {
    pub pool_key: OutputPoolKey,
    pub textures: &'a HashMap<u64, ImportedTexture>,
    /// The slot of the picture of each group drawn so far.
    pub groups: &'a HashMap<PassId, usize>,
    /// The output's; a group has none.
    pub wallpaper: Option<&'a ImportedTexture>,
    /// The part of the desktop on it.
    pub shows: Rect,
    /// Where on the desktop its first pixel is.
    pub origin: (f32, f32),
    /// In pixels.
    pub size: (i32, i32),
    pub scale: f32,
    /// The colours it is drawn in, and sRGB in them.
    pub primaries: &'a ColorPrimaries,
    pub from_srgb: &'a Mat3,
}

impl<'a> Canvas<'a> {
    /// The canvas of a group of surfaces that covers `bounds` of this output.
    ///
    /// It is where and as large as its composite quad snaps to, so it is drawn 1:1. Its pixel
    /// (0, 0) is that output pixel: the group's contents snap exactly as they would straight on
    /// the output, so a window looks the same with a subsurface as without (a fractional origin
    /// snapped them differently, and a buffer a pixel wider than its quad went from squeezed to
    /// cropped when Chrome's dropdown came).
    pub fn of_group(&self, bounds: Rect) -> Canvas<'a> {
        let (x, w) = snap_span(bounds.x - self.origin.0, bounds.w, self.scale);
        let (y, h) = snap_span(bounds.y - self.origin.1, bounds.h, self.scale);
        Canvas {
            wallpaper: None,
            shows: bounds,
            origin: (
                self.origin.0 + x / self.scale,
                self.origin.1 + y / self.scale,
            ),
            size: (w.max(1.0) as i32, h.max(1.0) as i32),
            ..*self
        }
    }

    pub fn wallpaper_id(&self) -> Option<GLuint> {
        self.wallpaper.map(|t| t.texture.tex_id())
    }

    /// `r` of the desktop in pixels of the canvas.
    pub fn in_pixels(&self, r: Rect) -> Rect {
        Rect::new(
            (r.x - self.origin.0) * self.scale,
            (r.y - self.origin.1) * self.scale,
            r.w * self.scale,
            r.h * self.scale,
        )
    }

    /// `c`, given in sRGB, in the colours of the canvas.
    pub fn color(&self, c: LinearRgba) -> LinearRgba {
        let m = self.from_srgb.mul_vec3([c.r, c.g, c.b]);
        LinearRgba::new(m[0].max(0.0), m[1].max(0.0), m[2].max(0.0), c.a)
    }

    /// Clip radius and border thickness in a DrawOp are world-scaled by the scene. A quad drawn
    /// through a general transform evaluates its SDF in local units, which the transform scales
    /// again; undo the scene's factor there so the shape is scaled once.
    fn quad_clip(&self, clip: Option<Squircle>, world_transform: &Mat4) -> Option<Squircle> {
        let k = quad_local_units(world_transform);
        clip.map(|c| c.scaled(self.scale * k))
    }

    /// The transform and size of the quad for a shape: `local` through `world_transform`, which
    /// covers `bounds`.
    fn quad(&self, local: Rect, bounds: Rect, world_transform: Mat4) -> (Mat4, (f32, f32)) {
        let (x, y) = self.origin;
        quad_transform(local, bounds, world_transform, x, y, self.scale)
    }

    /// As [`Self::quad`], for a picture.
    fn texture_quad(&self, local: Rect, bounds: Rect, world_transform: Mat4) -> (Mat4, (f32, f32)) {
        let (x, y) = self.origin;
        texture_quad_transform(local, bounds, world_transform, x, y, self.scale)
    }

    /// Whether every window of `ops` has its picture.
    pub fn has_all_textures(&self, ops: &[DrawOp]) -> bool {
        let has = |id| self.textures.contains_key(id);
        ops.iter().all(|op| match op {
            DrawOp::Surface { buffer, .. } => has(&buffer.id),
            DrawOp::CrossfadeSurface {
                old_buffer,
                new_buffer,
                ..
            } => has(&old_buffer.id) && has(&new_buffer.id),
            _ => true,
        })
    }

    /// Count `op` in the frame's numbers.
    pub fn count(&self, op: &DrawOp, stats: &mut FrameStats) {
        match op {
            DrawOp::BackdropBlurOverlay { xray: false, .. } => stats.blur_passes += 1,
            DrawOp::Surface {
                buffer,
                world_bounds,
                opacity,
                ..
            } if !world_bounds.is_empty()
                && *opacity > 0.001
                && !self.textures.contains_key(&buffer.id) =>
            {
                stats.missing_textures += 1;
            }
            _ => {}
        }
    }
}

impl GlesPipeline {
    /// Draw `op` on the canvas `on`. `sample_box` is the scene's clip, which a blur must not read
    /// beyond.
    pub(super) fn draw_op(
        &mut self,
        gl: &CachedGl<'_>,
        on: &Canvas<'_>,
        op: &DrawOp,
        scissor: Option<Scissor>,
        sample_box: Option<Rect>,
        stats: &mut FrameStats,
    ) {
        let (out_w, out_h) = on.size;
        match op {
            DrawOp::Wallpaper { rect, opacity } => {
                if *opacity <= 0.001 {
                    return;
                }
                if let Some(wp) = on.wallpaper {
                    self.draw_wallpaper(gl, wp, *opacity, on.primaries, out_w, out_h);
                } else {
                    let r = on.in_pixels(*rect);
                    self.draw_solid_squircle(
                        gl,
                        Mat4::translation(r.x, r.y, 0.0),
                        (r.w, r.h),
                        LinearRgba::BLACK,
                        *opacity,
                        None,
                        0.0,
                        Outline::default(),
                        out_w,
                        out_h,
                    );
                }
            }
            DrawOp::SolidRect {
                rect,
                local_rect,
                world_transform,
                color,
                opacity,
                clip,
            } => {
                if rect.w <= 0.0 || rect.h <= 0.0 || *opacity <= 0.001 {
                    return;
                }
                if on.wallpaper.is_some()
                    && clip.is_none()
                    && world_transform.is_pure_2d_translation()
                    && *opacity >= 0.99
                    && color.a >= 0.99
                    && rect.approx_eq(on.shows, 1.0)
                {
                    return;
                }
                let (xform, qsize) = on.quad(*local_rect, *rect, *world_transform);
                let phys_clip = on.quad_clip(*clip, world_transform);
                let rim = if phys_clip.is_some_and(|c| !c.is_sharp()) {
                    0.06
                } else {
                    0.0
                };
                self.draw_solid_squircle(
                    gl,
                    xform,
                    qsize,
                    on.color(*color),
                    *opacity,
                    phys_clip,
                    rim,
                    Outline::default(),
                    out_w,
                    out_h,
                );
            }
            DrawOp::HaloOutline {
                rect,
                local_rect,
                world_transform,
                color,
                thickness,
                heavy,
                opacity,
                clip,
                rim_highlight,
            } => {
                if rect.w <= 0.0 || rect.h <= 0.0 || *opacity <= 0.001 || *thickness <= 0.001 {
                    return;
                }
                let heavy = heavy.map(|heavy| HeavySides {
                    color: on.color(heavy.color),
                    ..heavy
                });
                let (xform, qsize) = on.quad(*local_rect, *rect, *world_transform);
                let phys_clip = on.quad_clip(*clip, world_transform);
                let outline = Outline::of(*thickness, heavy, on.scale, world_transform);
                let draw = || {
                    self.draw_solid_squircle(
                        gl,
                        xform,
                        qsize,
                        on.color(*color),
                        *opacity,
                        phys_clip,
                        *rim_highlight,
                        outline,
                        out_w,
                        out_h,
                    );
                };
                let Some(parts) = outline.around(&xform, qsize, phys_clip) else {
                    return draw();
                };
                for part in parts {
                    let part = rect_to_gl_scissor(part, out_w, out_h, false)
                        .and_then(|part| both_scissors(part, scissor));
                    if part.is_some() {
                        apply_scissor(gl, part);
                        draw();
                    }
                }
                apply_scissor(gl, scissor);
            }
            DrawOp::Text {
                rect,
                local_rect,
                world_transform,
                text,
                color,
                font_size,
                font,
                opacity,
            } => {
                if rect.w <= 0.0 || rect.h <= 0.0 || *opacity <= 0.001 || text.is_empty() {
                    return;
                }
                let (xform, qsize) = on.quad(*local_rect, *rect, *world_transform);
                // Sway's `font … <size>` wins over the size of a label in the configured font. Title
                // bars are as high as that font, so it fits.
                let configured = if font.family == FontFamily::Configured {
                    self.glyph_atlas.configured_size_px()
                } else {
                    None
                };
                let phys_size = configured.unwrap_or(*font_size) * on.scale;
                if self.draw_text(
                    gl,
                    xform,
                    qsize,
                    text,
                    font,
                    on.color(*color),
                    phys_size,
                    *opacity,
                    out_w,
                    out_h,
                ) {
                    stats.text_draw_calls += 1;
                }
            }
            DrawOp::OffscreenGroup {
                pass_id,
                bounds,
                local_rect,
                world_transform,
                clip,
                opacity,
            } => {
                if bounds.is_empty() || *opacity <= 0.001 {
                    return;
                }
                let Some(&slot) = on.groups.get(pass_id) else {
                    return;
                };
                let Some(group_fbo) = self.offscreen_group_fbos.get(slot) else {
                    return;
                };
                let (xform, qsize) = on.texture_quad(*local_rect, *bounds, *world_transform);
                let phys_clip = on.quad_clip(Some(*clip), world_transform);
                self.draw_linear_fbo_tex(
                    gl,
                    xform,
                    qsize,
                    group_fbo.tex,
                    Sampling::TARGET,
                    *opacity,
                    QuadShape::whole(qsize, phys_clip),
                    None,
                    out_w,
                    out_h,
                );
            }
            DrawOp::CrossfadeSurface { .. } => self.draw_crossfade(gl, on, op),
            DrawOp::Surface { .. } => self.draw_window(gl, on, op),
            DrawOp::XrayBlur { .. } => {}
            DrawOp::BackdropBlurOverlay {
                rect,
                local_rect,
                world_transform,
                blur,
                xray,
                opacity,
                clip,
                ..
            } => {
                if rect.is_empty() || *opacity <= 0.001 {
                    return;
                }
                let (xform, qsize) = on.quad(*local_rect, *rect, *world_transform);
                self.draw_backdrop_blur(
                    gl,
                    on.pool_key,
                    on.in_pixels(*rect),
                    xform,
                    qsize,
                    blur,
                    *xray,
                    *opacity,
                    on.quad_clip(*clip, world_transform),
                    sample_box,
                    scissor,
                );
            }
            DrawOp::WindowShadow {
                window,
                clip,
                color,
                blur_radius,
                offset,
                opacity,
            } => {
                if window.is_empty() || *opacity <= 0.001 {
                    return;
                }
                self.draw_window_shadow(
                    gl,
                    on.in_pixels(*window),
                    clip.map(|c| c.scaled(on.scale)),
                    *color,
                    *blur_radius * on.scale,
                    offset.map(|o| o * on.scale),
                    *opacity,
                    out_w,
                    out_h,
                );
            }
            DrawOp::LiquidGlassOverlay {
                origin,
                shapes,
                material,
                effective_alpha,
                surface_buffer,
                surface_src_rect,
                ..
            } => {
                if shapes.is_empty() || *effective_alpha <= 0.001 {
                    return;
                }
                if material.liquid_glass && (material.bezel <= 0.0 || material.thickness <= 0.0) {
                    return;
                }
                // Support BOTH `TEXTURE_2D` (SHM) and `TEXTURE_EXTERNAL_OES` (DMA-BUF) layer surfaces!
                let surface_tex = surface_buffer.and_then(|b| on.textures.get(&b.id));
                let turn = surface_buffer.map_or(OutputTransform::Normal, |b| b.turn);
                let phys_origin = on.in_pixels(*origin);
                self.draw_liquid_glass(
                    gl,
                    on.pool_key,
                    phys_origin,
                    on.scale,
                    shapes,
                    material,
                    *effective_alpha,
                    surface_tex,
                    (*surface_src_rect, turn),
                    out_w,
                    out_h,
                    sample_box,
                    scissor,
                );
            }
            // State, handled by the composite loop.
            DrawOp::Clip { .. } => {}
        }
    }

    /// Draw a window that turns from one picture into another ([`DrawOp::CrossfadeSurface`]).
    fn draw_crossfade(&mut self, gl: &CachedGl<'_>, on: &Canvas<'_>, op: &DrawOp) {
        let DrawOp::CrossfadeSurface {
            old_buffer,
            old_src_rect,
            old_logical_size,
            new_buffer,
            new_src_rect,
            new_logical_size,
            local_rect,
            world_transform,
            world_bounds,
            blend,
            opacity,
            clip,
            srgb_blend,
            color_description,
            rendering_intent,
            ..
        } = op
        else {
            return;
        };
        let (out_w, out_h) = on.size;
        if world_bounds.w <= 0.0 || world_bounds.h <= 0.0 || *opacity <= 0.001 {
            return;
        }
        let (xform, qsize) = on.texture_quad(*local_rect, *world_bounds, *world_transform);
        let phys_clip = on.quad_clip(*clip, world_transform);
        let tex_old = on.textures.get(&old_buffer.id);
        let tex_new = on.textures.get(&new_buffer.id);
        let color_xform = self
            .space
            .surface_transform(color_description, *rendering_intent);
        // A frame whose texture is gone stands in for itself on both sides: still 1:1,
        // never stretched over the clip.
        let old_size = picture_size(*old_logical_size, world_transform, on.scale);
        let new_size = picture_size(*new_logical_size, world_transform, on.scale);
        let old_src = (*old_src_rect, old_buffer.turn);
        let new_src = (*new_src_rect, new_buffer.turn);
        let pair = match (tex_old, tex_new) {
            (Some(o), Some(n)) => Some((
                (o, o.opaque || old_buffer.opaque, old_src, old_size),
                (n, n.opaque || new_buffer.opaque, new_src, new_size),
                *blend,
            )),
            (Some(o), None) => {
                let side = (o, o.opaque || old_buffer.opaque, old_src, old_size);
                Some((side, side, 0.0))
            }
            (None, Some(n)) => {
                let side = (n, n.opaque || new_buffer.opaque, new_src, new_size);
                Some((side, side, 1.0))
            }
            (None, None) => None,
        };
        match pair {
            Some((old, new, blend)) => {
                self.draw_crossfade_surface(
                    gl,
                    xform,
                    qsize,
                    old.0,
                    old.1,
                    old.2,
                    old.3,
                    new.0,
                    new.1,
                    new.2,
                    new.3,
                    blend,
                    *opacity,
                    phys_clip,
                    *srgb_blend,
                    &color_xform,
                    out_w,
                    out_h,
                );
            }
            None => {
                self.draw_solid_squircle(
                    gl,
                    xform,
                    qsize,
                    on.color(NO_PICTURE),
                    *opacity,
                    phys_clip,
                    0.0,
                    Outline::default(),
                    out_w,
                    out_h,
                );
            }
        }
    }

    /// Draw a window ([`DrawOp::Surface`]).
    fn draw_window(&mut self, gl: &CachedGl<'_>, on: &Canvas<'_>, op: &DrawOp) {
        let DrawOp::Surface {
            surface,
            buffer,
            src_rect,
            local_rect,
            world_transform,
            world_bounds,
            opacity,
            clip,
            rounded,
            fill_key,
            srgb_blend,
            mipmapped,
            color_description,
            rendering_intent,
            ..
        } = op
        else {
            return;
        };
        let (out_w, out_h) = on.size;
        if world_bounds.w <= 0.0 || world_bounds.h <= 0.0 || *opacity <= 0.001 {
            return;
        }
        let (xform, qsize) = on.texture_quad(*local_rect, *world_bounds, *world_transform);
        let phys_clip = on.quad_clip(*clip, world_transform);
        if let Some(tex) = on.textures.get(&buffer.id) {
            // Use Lanczos-2 downscaled linear F16 pyramid when minified & mipmapped.
            let shape = rounded.map_or_else(
                || QuadShape::whole(qsize, phys_clip),
                |rounded| QuadShape::cut(rounded, *local_rect, qsize),
            );
            let turn = buffer.turn;
            // As it shows, like `src_rect`.
            let size = turn.transformed_size(tex.texture.width(), tex.texture.height());
            let size = (size.0 as f32, size.1 as f32);
            let shown = whole_shown(shown_size(qsize, world_transform), *src_rect, size);
            if *mipmapped
                && fill_key.is_none()
                && SceneSpace::is_sdr_light(color_description)
                && let Some(pyramid) = self.mipmap_cache.get(surface)
                // The copy of an older picture stays until this one has its own.
                && pyramid.picture == (buffer.id, buffer.generation)
                && (shown.0 < size.0 * 0.85 || shown.1 < size.1 * 0.85)
                && let Some(lvl) = pyramid.select_level(turned(shown, turn))
            {
                // The rows of a copy run as those of every target.
                let stored = (tex.texture.width(), tex.texture.height());
                let src = Sampling::of(*src_rect, stored, turn, true);
                let opaque = tex.opaque || buffer.opaque;
                let decoding =
                    copies::blends_in_srgb(*srgb_blend, color_description, opaque, *opacity)
                        .then(|| copies::decoding(&self.space.primaries));
                self.draw_linear_fbo_tex(
                    gl,
                    xform,
                    qsize,
                    lvl.tex,
                    src,
                    *opacity,
                    shape,
                    decoding.as_ref(),
                    out_w,
                    out_h,
                );
                return;
            }
            let color_xform = self
                .space
                .surface_transform(color_description, *rendering_intent);
            let src = if world_transform.is_pure_2d_translation() {
                let full = Rect::new(0.0, 0.0, size.0, size.1);
                Some(snapped_src(
                    src_rect.unwrap_or(full),
                    *world_bounds,
                    on.scale,
                    qsize,
                ))
            } else {
                *src_rect
            };
            self.draw_surface(
                gl,
                xform,
                qsize,
                tex,
                tex.opaque || buffer.opaque,
                (src, turn),
                *opacity,
                shape,
                *fill_key,
                *srgb_blend,
                &color_xform,
                out_w,
                out_h,
            );
        } else {
            self.draw_solid_squircle(
                gl,
                xform,
                qsize,
                on.color(NO_PICTURE),
                *opacity,
                phys_clip,
                0.0,
                Outline::default(),
                out_w,
                out_h,
            );
        }
    }
}
