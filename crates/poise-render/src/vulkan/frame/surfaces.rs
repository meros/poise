//! Drawing the pictures of clients, and the cross-fade between two of them.

use poise_math::{LinearRgba, Mat3, Mat4, Rect, Squircle, SurfaceColorTransform, TransferFunction};
use poise_types::FillKey;
use poise_types::OutputTransform;

use super::copies::srgb_to;
use super::{Canvas, Colors, FrameContext, Sampled, covers, quad_params};
use crate::backend::RenderError;
use crate::copies;
use crate::geometry::{
    Outline, QuadShape, Sampling, picture_size, quad_local_units, shown_size,
    texture_quad_transform, turned, whole_shown,
};
use crate::graph::{CursorPlanePlan, DrawOp, RenderGraph, SceneSpace, snapped_src};
use crate::vulkan::device::Image;
use crate::vulkan::geometry::scale_clip;
use crate::vulkan::pipelines::Program;
use crate::vulkan::recorder::{Recorder, Vertices};
use crate::vulkan::{Texture, shaders};

/// Drawn where a surface's buffer has no texture.
const MISSING: LinearRgba = LinearRgba::new(0.012, 0.016, 0.025, 1.0);

/// How a client surface is put on the target.
#[derive(Clone, Copy)]
pub(super) struct SurfaceDraw {
    pub(super) transform: Mat4,
    pub(super) size: (f32, f32),
    pub(super) opaque: bool,
    pub(super) src: Option<Rect>,
    /// How the texture holds the picture.
    pub(super) turn: OutputTransform,
    pub(super) opacity: f32,
    pub(super) shape: QuadShape,
    pub(super) fill_key: Option<FillKey>,
    pub(super) srgb_blend: bool,
    pub(super) color: SurfaceColorTransform,
}

impl SurfaceDraw {
    pub(super) fn plain(
        transform: Mat4,
        size: (f32, f32),
        opaque: bool,
        color: SurfaceColorTransform,
    ) -> Self {
        Self {
            transform,
            size,
            opaque,
            src: None,
            turn: OutputTransform::Normal,
            opacity: 1.0,
            shape: QuadShape::whole(size, None),
            fill_key: None,
            srgb_blend: false,
            color,
        }
    }
}

impl FrameContext<'_> {
    pub(super) fn draw_surface(
        &self,
        rec: &mut Recorder,
        canvas: Canvas,
        texture: &Texture,
        d: &SurfaceDraw,
    ) -> Result<(), RenderError> {
        // Only a translucent sRGB client blends differently.
        let program = if d.srgb_blend && (!d.opaque || d.opacity < 0.999) {
            Program::SurfaceFetch
        } else if d.opaque
            && d.opacity >= 1.0
            && d.shape.is_sharp()
            && d.fill_key.is_none()
            && covers(d.transform, d.size, canvas)
        {
            Program::SurfaceOver
        } else {
            Program::Surface
        };
        let (key, tolerance, ramp) = d.fill_key.map_or(([0.0; 4], 0.0, 0.0), |k| {
            let [r, g, b] = k.color;
            ([r, g, b, k.alpha], k.tolerance, k.ramp)
        });
        let src = texture.sampling(d.src, d.turn, texture.y_inverted);
        self.draw(
            rec,
            program,
            &quad_params(&d.transform, d.size, canvas.size_f32()),
            &shaders::surface::Params {
                u_src_uv: src.uv,
                u_swapped: src.swapped,
                u_opaque: i32::from(d.opaque),
                u_srgb_blend: i32::from(d.srgb_blend),
                u_shape: d.shape.rect,
                u_corner_radii: d.shape.radii,
                u_squircle_exp: d.shape.exponent,
                u_opacity: d.opacity,
                u_src_tf: d.color.src_transfer.shader_code() as i32,
                u_power_exp: d.color.src_transfer.power_exponent(),
                u_decode_scale: d.color.decode_scale,
                u_undo_display_curve: i32::from(d.color.undo_display_curve),
                u_gamut_mat: d.color.gamut_matrix.to_cols_array(),
                u_fill_key: key,
                u_fill_key_tolerance: tolerance,
                u_fill_key_ramp: ramp,
                u_halve: [0.0; 2],
            },
            &[&texture.image],
            Vertices::Quad,
        )
    }

    /// Draw a window ([`DrawOp::Surface`]).
    pub(super) fn draw_window(
        &self,
        rec: &mut Recorder,
        op: &DrawOp,
        canvas: Canvas,
        colors: &Colors,
    ) -> Result<(), RenderError> {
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
            return Ok(());
        };
        let Canvas {
            origin: (ox, oy),
            scale,
            ..
        } = canvas;
        if world_bounds.w <= 0.0 || world_bounds.h <= 0.0 || *opacity <= 0.001 {
            return Ok(());
        }
        let (m, size) =
            texture_quad_transform(*local_rect, *world_bounds, *world_transform, ox, oy, scale);
        let clip = scale_clip(*clip, scale * quad_local_units(world_transform));
        let Some(tex) = self.textures.get(&buffer.id) else {
            return self.draw_missing(rec, canvas, m, size, colors, *opacity, clip);
        };
        let turn = buffer.turn;
        // As it shows, like `src_rect`.
        let (tw, th) = turn.transformed_size(tex.image.width, tex.image.height);
        let (tw, th) = (tw as f32, th as f32);
        let shape = rounded.map_or_else(
            || QuadShape::whole(size, clip),
            |rounded| QuadShape::cut(rounded, *local_rect, size),
        );
        let shown = whole_shown(shown_size(size, world_transform), *src_rect, (tw, th));
        if *mipmapped
            && fill_key.is_none()
            && SceneSpace::is_sdr_light(color_description)
            && (shown.0 < tw * 0.85 || shown.1 < th * 0.85)
            && let Some(pyramid) = self.pyramids.get(surface)
            // The copy of an older picture stays until this one has its own.
            && pyramid.picture == (buffer.id, buffer.generation)
            && let Some(level) = pyramid.select(turned(shown, turn))
        {
            // The rows of a copy run as those of every target.
            let src = tex.sampling(*src_rect, turn, true);
            let opaque = tex.opaque || buffer.opaque;
            let decoding = copies::blends_in_srgb(*srgb_blend, color_description, opaque, *opacity)
                .then(|| copies::decoding(&colors.space.primaries));
            return self.draw_linear(rec, canvas, m, size, level, src, *opacity, shape, decoding);
        }
        let src = if world_transform.is_pure_2d_translation() {
            Some(snapped_src(
                src_rect.unwrap_or(Rect::new(0.0, 0.0, tw, th)),
                *world_bounds,
                scale,
                size,
            ))
        } else {
            *src_rect
        };
        self.draw_surface(
            rec,
            canvas,
            tex,
            &SurfaceDraw {
                transform: m,
                size,
                opaque: tex.opaque || buffer.opaque,
                src,
                turn,
                opacity: *opacity,
                shape,
                fill_key: *fill_key,
                srgb_blend: *srgb_blend,
                color: colors
                    .space
                    .surface_transform(color_description, *rendering_intent),
            },
        )
    }

    /// Draw a window that turns from one picture into another ([`DrawOp::CrossfadeSurface`]).
    pub(super) fn draw_crossfade(
        &self,
        rec: &mut Recorder,
        op: &DrawOp,
        canvas: Canvas,
        colors: &Colors,
    ) -> Result<(), RenderError> {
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
            return Ok(());
        };
        if world_bounds.w <= 0.0 || world_bounds.h <= 0.0 || *opacity <= 0.001 {
            return Ok(());
        }
        let scale = canvas.scale;
        let (m, size) = texture_quad_transform(
            *local_rect,
            *world_bounds,
            *world_transform,
            canvas.origin.0,
            canvas.origin.1,
            scale,
        );
        let clip = scale_clip(*clip, scale * quad_local_units(world_transform));
        let side = |buffer: &poise_scene::BufferHandle, src: Option<Rect>, size: (f32, f32)| {
            self.textures.get(&buffer.id).map(|texture| Sampled {
                texture,
                opaque: texture.opaque || buffer.opaque,
                src,
                turn: buffer.turn,
                size: picture_size(size, world_transform, scale),
            })
        };
        let old = side(old_buffer, *old_src_rect, *old_logical_size);
        let new = side(new_buffer, *new_src_rect, *new_logical_size);
        // A frame whose texture is gone stands in for itself on both sides: still 1:1, never
        // stretched over the clip.
        let (old, new, blend) = match (old, new) {
            (Some(o), Some(n)) => (o, n, *blend),
            (Some(o), None) => (o, o, 0.0),
            (None, Some(n)) => (n, n, 1.0),
            (None, None) => {
                return self.draw_missing(rec, canvas, m, size, colors, *opacity, clip);
            }
        };
        let color = colors
            .space
            .surface_transform(color_description, *rendering_intent);
        let shape = clip.unwrap_or(Squircle::SHARP);
        let (old_image, old_inverted) = old.texture.rgb();
        let (new_image, new_inverted) = new.texture.rgb();
        let old_src = old.texture.sampling(old.src, old.turn, old_inverted);
        let new_src = new.texture.sampling(new.src, new.turn, new_inverted);
        let program = if *srgb_blend && (!old.opaque || !new.opaque || *opacity < 0.999) {
            Program::CrossfadeFetch
        } else {
            Program::Crossfade
        };
        self.draw(
            rec,
            program,
            &quad_params(&m, size, canvas.size_f32()),
            &shaders::crossfade::Params {
                u_old_src_uv: old_src.uv,
                u_old_swapped: old_src.swapped,
                u_old_opaque: i32::from(old.opaque),
                u_old_size_px: [old.size.0.max(1.0), old.size.1.max(1.0)],
                u_old_texels: old.texture.texels(),
                u_new_src_uv: new_src.uv,
                u_new_swapped: new_src.swapped,
                u_new_opaque: i32::from(new.opaque),
                u_new_size_px: [new.size.0.max(1.0), new.size.1.max(1.0)],
                u_new_texels: new.texture.texels(),
                u_blend: blend.clamp(0.0, 1.0),
                u_srgb_blend: i32::from(*srgb_blend),
                u_rect_size: [size.0, size.1],
                u_corner_radius: shape.radius,
                u_squircle_exp: shape.exponent,
                u_past: shape.past,
                u_opacity: *opacity,
                u_src_tf: color.src_transfer.shader_code() as i32,
                u_power_exp: color.src_transfer.power_exponent(),
                u_decode_scale: color.decode_scale,
                u_undo_display_curve: i32::from(color.undo_display_curve),
                u_gamut_mat: color.gamut_matrix.to_cols_array(),
            },
            &[old_image, new_image],
            Vertices::Quad,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_missing(
        &self,
        rec: &mut Recorder,
        canvas: Canvas,
        transform: Mat4,
        size: (f32, f32),
        colors: &Colors,
        opacity: f32,
        clip: Option<Squircle>,
    ) -> Result<(), RenderError> {
        self.draw_solid(
            rec,
            canvas,
            transform,
            size,
            colors.ui(MISSING),
            opacity,
            clip,
            0.0,
            Outline::default(),
        )
    }

    /// Draws a linear premultiplied target (a group, a thumbnail) through a clip. With
    /// `srgb_blend`, how a thumbnail was decoded, it blends as in sRGB.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_linear(
        &self,
        rec: &mut Recorder,
        canvas: Canvas,
        transform: Mat4,
        size: (f32, f32),
        image: &Image,
        src: Sampling,
        opacity: f32,
        shape: QuadShape,
        srgb_blend: Option<SurfaceColorTransform>,
    ) -> Result<(), RenderError> {
        let program = if srgb_blend.is_some() {
            Program::SurfaceFetch
        } else {
            Program::Surface
        };
        self.draw(
            rec,
            program,
            &quad_params(&transform, size, canvas.size_f32()),
            &shaders::surface::Params {
                u_src_uv: src.uv,
                u_swapped: src.swapped,
                u_opaque: 0,
                u_srgb_blend: if srgb_blend.is_some() { 2 } else { 0 },
                u_shape: shape.rect,
                u_corner_radii: shape.radii,
                u_squircle_exp: shape.exponent,
                u_opacity: opacity,
                u_src_tf: TransferFunction::ExtendedLinear.shader_code() as i32,
                u_power_exp: 2.2,
                u_decode_scale: srgb_blend.map_or(1.0, |c| c.decode_scale),
                u_undo_display_curve: 0,
                u_gamut_mat: srgb_blend
                    .map_or(Mat3::IDENTITY, |c| c.gamut_matrix)
                    .to_cols_array(),
                u_fill_key: [0.0; 4],
                u_fill_key_tolerance: 0.0,
                u_fill_key_ramp: 0.0,
                u_halve: [0.0; 2],
            },
            &[image],
            Vertices::Quad,
        )
    }

    /// The wallpaper, cropped to fill the output.
    pub(super) fn draw_wallpaper(
        &self,
        rec: &mut Recorder,
        canvas: Canvas,
        colors: &Colors,
        wallpaper: &Texture,
        opacity: f32,
    ) -> Result<(), RenderError> {
        let (w, h) = (wallpaper.image.width as f32, wallpaper.image.height as f32);
        let [dw, dh] = canvas.size_f32();
        let aspect = dw / dh;
        let crop = if w / h > aspect {
            let cw = h * aspect;
            Rect::new((w - cw) * 0.5, 0.0, cw, h)
        } else {
            let ch = w / aspect;
            Rect::new(0.0, (h - ch) * 0.5, w, ch)
        };
        let mut draw = SurfaceDraw::plain(Mat4::IDENTITY, (dw, dh), true, srgb_to(colors));
        draw.src = Some(crop);
        draw.opacity = opacity;
        self.draw_surface(rec, canvas, wallpaper, &draw)
    }

    pub(super) fn draw_cursor(
        &self,
        rec: &mut Recorder,
        graph: &RenderGraph,
        canvas: Canvas,
        colors: &Colors,
    ) -> Result<(), RenderError> {
        let CursorPlanePlan::SoftwareComposite {
            buffer,
            logical_x,
            logical_y,
            width,
            height,
            ..
        } = &graph.kms_plan.cursor
        else {
            return Ok(());
        };
        let at = Mat4::translation(
            (logical_x - canvas.origin.0) * canvas.scale,
            (logical_y - canvas.origin.1) * canvas.scale,
            0.0,
        );
        let own = buffer.and_then(|b| Some((self.textures.get(&b.id)?, b.turn)));
        let themed = || Some((self.cursor?, OutputTransform::Normal));
        if let Some((tex, turn)) = own.or_else(themed) {
            let size = ((*width).max(1) as f32, (*height).max(1) as f32);
            let mut draw = SurfaceDraw::plain(at, size, false, srgb_to(colors));
            draw.turn = turn;
            return self.draw_surface(rec, canvas, tex, &draw);
        }
        self.draw_solid(
            rec,
            canvas,
            at,
            (
                (14.0 * canvas.scale).max(6.0),
                (20.0 * canvas.scale).max(8.0),
            ),
            LinearRgba::new(0.95, 0.96, 1.0, 0.92),
            1.0,
            None,
            0.0,
            Outline::default(),
        )
    }
}
