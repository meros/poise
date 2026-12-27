//! Drawing the pictures of clients, and the cross-fade between two of them.

use poise_math::{
    ColorDescription, ColorPrimaries, LinearRgba, Mat3, Mat4, Rect, RenderingIntent, Squircle,
    Srgba, SurfaceColorTransform, TransferFunction,
};
use smithay::backend::renderer::Texture;
use smithay::backend::renderer::gles::ffi;
use smithay::backend::renderer::gles::ffi::types::{GLint, GLuint};

use super::frame::covers_output;
use super::pipeline::GlesPipeline;
use super::pool::create_fbo;
use super::state_cache::CachedGl;
use super::{ImportedTexture, draw_quad};
use crate::edge_fill::{EDGE_SAMPLE, sampled_edge_color};
use crate::geometry::QuadShape;
use crate::{OutputPoolKey, TargetFormat};

impl GlesPipeline {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_surface(
        &self,
        gl: &CachedGl<'_>,
        transform: Mat4,
        quad_size: (f32, f32),
        imported: &ImportedTexture,
        opaque: bool,
        src_rect: Option<Rect>,
        opacity: f32,
        shape: QuadShape,
        fill_key: Option<poise_types::FillKey>,
        srgb_blend: bool,
        color_xform: &SurfaceColorTransform,
        out_w: i32,
        out_h: i32,
    ) {
        // Only a translucent sRGB client blends differently, so the rest keeps fixed-function
        // blending.
        let fetch = self
            .surface_fetch
            .as_ref()
            .filter(|_| srgb_blend && (!opaque || opacity < 0.999))
            .and_then(|f| {
                let prog = if imported.is_external {
                    f.tex_ext.as_ref()?
                } else {
                    &f.tex_2d
                };
                Some((prog, f.barrier))
            });
        let prog = if let Some((p, _)) = fetch {
            p
        } else if imported.is_external {
            match &self.tex_ext_prog {
                Some(p) => p,
                None => return,
            }
        } else {
            &self.tex_2d_prog
        };
        let target = if imported.is_external {
            ffi::TEXTURE_EXTERNAL_OES
        } else {
            ffi::TEXTURE_2D
        };

        let [u0, v0, du, dv] = imported.source_uv(src_rect);
        let [x, y, w, h] = shape.rect;
        let [top_left, top_right, bottom_right, bottom_left] = shape.radii;
        let gamut_cols = color_xform.gamut_matrix.to_cols_array();

        unsafe {
            gl.UseProgram(prog.id);
            gl.UniformMatrix4fv(
                prog.u_transform,
                1,
                ffi::FALSE,
                transform.cols.as_flattened().as_ptr(),
            );
            gl.Uniform2f(prog.u_quad_size, quad_size.0, quad_size.1);
            gl.Uniform2f(prog.u_output_size, out_w as f32, out_h as f32);
            gl.ActiveTexture(ffi::TEXTURE0);
            gl.BindTexture(target, imported.texture.tex_id());
            gl.TexParameteri(target, ffi::TEXTURE_MIN_FILTER, ffi::LINEAR as GLint);
            gl.TexParameteri(target, ffi::TEXTURE_MAG_FILTER, ffi::LINEAR as GLint);
            gl.TexParameteri(target, ffi::TEXTURE_WRAP_S, ffi::CLAMP_TO_EDGE as GLint);
            gl.TexParameteri(target, ffi::TEXTURE_WRAP_T, ffi::CLAMP_TO_EDGE as GLint);
            gl.Uniform1i(prog.u_tex, 0);
            gl.Uniform4f(prog.u_src_uv, u0, v0, du, dv);
            gl.Uniform1i(
                prog.u_y_inverted,
                i32::from(imported.texture.is_y_inverted()),
            );
            gl.Uniform1i(prog.u_opaque, i32::from(opaque));
            gl.Uniform1i(prog.u_srgb_blend, i32::from(srgb_blend));
            gl.Uniform4f(prog.u_shape, x, y, w, h);
            gl.Uniform4f(
                prog.u_corner_radii,
                top_left,
                top_right,
                bottom_right,
                bottom_left,
            );
            gl.Uniform1f(prog.u_squircle_exp, shape.exponent);
            gl.Uniform1f(prog.u_opacity, opacity);
            gl.Uniform1i(
                prog.u_src_tf,
                color_xform.src_transfer.shader_code() as GLint,
            );
            gl.Uniform1f(prog.u_power_exp, color_xform.src_transfer.power_exponent());
            gl.Uniform1f(prog.u_decode_scale, color_xform.decode_scale);
            gl.Uniform1i(
                prog.u_undo_display_curve,
                i32::from(color_xform.undo_display_curve),
            );
            gl.UniformMatrix3fv(prog.u_gamut_mat, 1, ffi::FALSE, gamut_cols.as_ptr());
            let (key, tolerance, ramp) = fill_key.map_or(([0.0; 4], 0.0, 0.0), |k| {
                let [r, g, b] = k.color;
                ([r, g, b, k.alpha], k.tolerance, k.ramp)
            });
            gl.Uniform4f(prog.u_fill_key, key[0], key[1], key[2], key[3]);
            gl.Uniform1f(prog.u_fill_key_tolerance, tolerance);
            gl.Uniform1f(prog.u_fill_key_ramp, ramp);
            gl.BindVertexArray(self.vao);
            if let Some((_, barrier)) = fetch {
                if let Some(barrier) = barrier {
                    barrier();
                }
                draw_quad(gl, true);
            } else {
                // An opaque picture on every pixel (the wallpaper) blends with nothing.
                let over = opaque
                    && opacity >= 1.0
                    && shape.is_sharp()
                    && fill_key.is_none()
                    && covers_output(transform, quad_size, out_w, out_h);
                draw_quad(gl, over);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn ensure_edge_color_cached(
        &mut self,
        gl: &CachedGl<'_>,
        pool_key: OutputPoolKey,
        buffer_id: u64,
        imported: &ImportedTexture,
        src_rect: Option<Rect>,
        opaque: bool,
        out_w: i32,
        out_h: i32,
    ) {
        if self.edge_color_cache.contains_key(&buffer_id) {
            return;
        }
        const SAMPLE_SZ: i32 = EDGE_SAMPLE as i32;
        if self.edge_sample_fbo.is_none() {
            self.edge_sample_fbo = create_fbo(gl, SAMPLE_SZ, SAMPLE_SZ, TargetFormat::Rgba16F).ok();
        }
        let Some(fbo) = &self.edge_sample_fbo else {
            return;
        };
        let scene_fbo_id = self
            .output_pools
            .get(&pool_key)
            .map_or(0, |p| p.scene_fbo.fbo);
        let identity_xform = SurfaceColorTransform::new(
            &ColorDescription::srgb(),
            &ColorPrimaries::SRGB,
            RenderingIntent::Perceptual,
        );

        unsafe {
            gl.Disable(ffi::SCISSOR_TEST);
            gl.BindFramebuffer(ffi::FRAMEBUFFER, fbo.fbo);
            gl.Viewport(0, 0, SAMPLE_SZ, SAMPLE_SZ);
            gl.Disable(ffi::BLEND);
            gl.ClearColor(0.0, 0.0, 0.0, 0.0);
            gl.Clear(ffi::COLOR_BUFFER_BIT);
        }
        self.draw_surface(
            gl,
            Mat4::IDENTITY,
            (SAMPLE_SZ as f32, SAMPLE_SZ as f32),
            imported,
            opaque,
            src_rect,
            1.0,
            QuadShape::whole((SAMPLE_SZ as f32, SAMPLE_SZ as f32), None),
            None,
            false,
            &identity_xform,
            SAMPLE_SZ,
            SAMPLE_SZ,
        );

        let mut pixels = vec![[0f32; 4]; (SAMPLE_SZ * SAMPLE_SZ) as usize];
        unsafe {
            gl.PixelStorei(ffi::PACK_ALIGNMENT, 1);
            gl.ReadPixels(
                0,
                0,
                SAMPLE_SZ,
                SAMPLE_SZ,
                ffi::RGBA,
                ffi::FLOAT,
                pixels.as_mut_ptr().cast(),
            );
            gl.BindFramebuffer(ffi::FRAMEBUFFER, scene_fbo_id);
            gl.Viewport(0, 0, out_w, out_h);
            gl.Enable(ffi::BLEND);
            gl.BlendFunc(ffi::ONE, ffi::ONE_MINUS_SRC_ALPHA);
        }
        if let Some(color) = sampled_edge_color(&pixels) {
            if self.edge_color_cache.len() >= 64 {
                self.edge_color_cache.clear();
            }
            self.edge_color_cache.insert(buffer_id, color);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_crossfade_surface(
        &self,
        gl: &CachedGl<'_>,
        transform: Mat4,
        quad_size: (f32, f32),
        old_tex: &ImportedTexture,
        old_opaque: bool,
        old_src_rect: Option<Rect>,
        old_size_px: (f32, f32),
        new_tex: &ImportedTexture,
        new_opaque: bool,
        new_src_rect: Option<Rect>,
        new_size_px: (f32, f32),
        blend: f32,
        edge_fill: [f32; 4],
        edge_fill_alpha: f32,
        opacity: f32,
        clip: Option<Squircle>,
        srgb_blend: bool,
        color_xform: &SurfaceColorTransform,
        out_w: i32,
        out_h: i32,
    ) {
        let variant = match (old_tex.is_external, new_tex.is_external) {
            (false, false) => 0,
            (true, true) => 1,
            (false, true) => 2,
            (true, false) => 3,
        };
        // As in `draw_surface`: only translucent sRGB pixels composite through fetch.
        let fetch = self
            .surface_fetch
            .as_ref()
            .filter(|_| {
                srgb_blend
                    && (!old_opaque || !new_opaque || opacity < 0.999 || edge_fill_alpha > 0.001)
            })
            .and_then(|f| Some((f.crossfade[variant].as_ref()?, f.barrier)));
        let prog = if let Some((p, _)) = fetch {
            p
        } else {
            let prog = match variant {
                0 => Some(&self.crossfade_2d_2d_prog),
                1 => self.crossfade_ext_ext_prog.as_ref(),
                2 => self.crossfade_2d_ext_prog.as_ref(),
                _ => self.crossfade_ext_2d_prog.as_ref(),
            };
            match prog {
                Some(p) => p,
                None => return,
            }
        };
        let old_target = if old_tex.is_external {
            ffi::TEXTURE_EXTERNAL_OES
        } else {
            ffi::TEXTURE_2D
        };
        let new_target = if new_tex.is_external {
            ffi::TEXTURE_EXTERNAL_OES
        } else {
            ffi::TEXTURE_2D
        };
        let [ou0, ov0, odu, odv] = old_tex.source_uv(old_src_rect);
        let [nu0, nv0, ndu, ndv] = new_tex.source_uv(new_src_rect);
        let (radius, exp) = clip.map_or((0.0, 2.0), |c| (c.radius, c.exponent));
        let gamut_cols = color_xform.gamut_matrix.to_cols_array();

        unsafe {
            gl.UseProgram(prog.id);
            gl.UniformMatrix4fv(
                prog.u_transform,
                1,
                ffi::FALSE,
                transform.cols.as_flattened().as_ptr(),
            );
            gl.Uniform2f(prog.u_quad_size, quad_size.0, quad_size.1);
            gl.Uniform2f(prog.u_output_size, out_w as f32, out_h as f32);

            gl.ActiveTexture(ffi::TEXTURE0);
            gl.BindTexture(old_target, old_tex.texture.tex_id());
            gl.TexParameteri(old_target, ffi::TEXTURE_MIN_FILTER, ffi::LINEAR as GLint);
            gl.TexParameteri(old_target, ffi::TEXTURE_MAG_FILTER, ffi::LINEAR as GLint);
            gl.TexParameteri(old_target, ffi::TEXTURE_WRAP_S, ffi::CLAMP_TO_EDGE as GLint);
            gl.TexParameteri(old_target, ffi::TEXTURE_WRAP_T, ffi::CLAMP_TO_EDGE as GLint);
            gl.Uniform1i(prog.u_tex_old, 0);
            gl.Uniform4f(prog.u_old_src_uv, ou0, ov0, odu, odv);
            gl.Uniform1i(
                prog.u_old_y_inverted,
                i32::from(old_tex.texture.is_y_inverted()),
            );
            gl.Uniform1i(prog.u_old_opaque, i32::from(old_opaque));
            gl.Uniform2f(
                prog.u_old_size_px,
                old_size_px.0.max(1.0),
                old_size_px.1.max(1.0),
            );

            gl.ActiveTexture(ffi::TEXTURE1);
            gl.BindTexture(new_target, new_tex.texture.tex_id());
            gl.TexParameteri(new_target, ffi::TEXTURE_MIN_FILTER, ffi::LINEAR as GLint);
            gl.TexParameteri(new_target, ffi::TEXTURE_MAG_FILTER, ffi::LINEAR as GLint);
            gl.TexParameteri(new_target, ffi::TEXTURE_WRAP_S, ffi::CLAMP_TO_EDGE as GLint);
            gl.TexParameteri(new_target, ffi::TEXTURE_WRAP_T, ffi::CLAMP_TO_EDGE as GLint);
            gl.Uniform1i(prog.u_tex_new, 1);
            gl.Uniform4f(prog.u_new_src_uv, nu0, nv0, ndu, ndv);
            gl.Uniform1i(
                prog.u_new_y_inverted,
                i32::from(new_tex.texture.is_y_inverted()),
            );
            gl.Uniform1i(prog.u_new_opaque, i32::from(new_opaque));
            gl.Uniform2f(
                prog.u_new_size_px,
                new_size_px.0.max(1.0),
                new_size_px.1.max(1.0),
            );

            gl.Uniform1f(prog.u_blend, blend.clamp(0.0, 1.0));
            gl.Uniform4f(
                prog.u_edge_fill_color,
                edge_fill[0],
                edge_fill[1],
                edge_fill[2],
                edge_fill[3],
            );
            gl.Uniform1f(prog.u_edge_fill_alpha, edge_fill_alpha.clamp(0.0, 1.0));
            gl.Uniform1i(prog.u_srgb_blend, i32::from(srgb_blend));
            gl.Uniform2f(prog.u_rect_size, quad_size.0, quad_size.1);
            gl.Uniform1f(prog.u_corner_radius, radius);
            gl.Uniform1f(prog.u_squircle_exp, exp);
            gl.Uniform1f(prog.u_opacity, opacity);
            gl.Uniform1i(
                prog.u_src_tf,
                color_xform.src_transfer.shader_code() as GLint,
            );
            gl.Uniform1f(prog.u_power_exp, color_xform.src_transfer.power_exponent());
            gl.Uniform1f(prog.u_decode_scale, color_xform.decode_scale);
            gl.Uniform1i(
                prog.u_undo_display_curve,
                i32::from(color_xform.undo_display_curve),
            );
            gl.UniformMatrix3fv(prog.u_gamut_mat, 1, ffi::FALSE, gamut_cols.as_ptr());

            gl.BindVertexArray(self.vao);
            if let Some((_, barrier)) = fetch {
                if let Some(barrier) = barrier {
                    barrier();
                }
                let blend_on = gl.IsEnabled(ffi::BLEND) != 0;
                gl.Disable(ffi::BLEND);
                gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
                if blend_on {
                    gl.Enable(ffi::BLEND);
                }
            } else {
                gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
            }
            gl.ActiveTexture(ffi::TEXTURE0);
        }
    }

    /// Composite a linear premultiplied `F16` 2D FBO texture (e.g. `OffscreenGroup` or Lanczos-2
    /// `MipmapDownscale` level) through `$C^2$` squircle clip and `mat4 u_transform`. With
    /// `srgb_blend`, how a small copy was decoded, it blends as in sRGB.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_linear_fbo_tex(
        &self,
        gl: &CachedGl<'_>,
        transform: Mat4,
        quad_size: (f32, f32),
        tex_id: GLuint,
        src_uv: [f32; 4],
        opacity: f32,
        shape: QuadShape,
        srgb_blend: Option<&SurfaceColorTransform>,
        out_w: i32,
        out_h: i32,
    ) {
        let fetch = self.surface_fetch.as_ref().filter(|_| srgb_blend.is_some());
        let prog = fetch.map_or(&self.tex_2d_prog, |f| &f.tex_2d);
        let [x, y, w, h] = shape.rect;
        let [top_left, top_right, bottom_right, bottom_left] = shape.radii;
        let gamut = srgb_blend
            .map_or(Mat3::IDENTITY, |c| c.gamut_matrix)
            .to_cols_array();
        let decode_scale = srgb_blend.map_or(1.0, |c| c.decode_scale);
        unsafe {
            gl.UseProgram(prog.id);
            gl.UniformMatrix4fv(
                prog.u_transform,
                1,
                ffi::FALSE,
                transform.cols.as_flattened().as_ptr(),
            );
            gl.Uniform2f(prog.u_quad_size, quad_size.0, quad_size.1);
            gl.Uniform2f(prog.u_output_size, out_w as f32, out_h as f32);
            gl.ActiveTexture(ffi::TEXTURE0);
            gl.BindTexture(ffi::TEXTURE_2D, tex_id);
            gl.TexParameteri(
                ffi::TEXTURE_2D,
                ffi::TEXTURE_MIN_FILTER,
                ffi::LINEAR as GLint,
            );
            gl.TexParameteri(
                ffi::TEXTURE_2D,
                ffi::TEXTURE_MAG_FILTER,
                ffi::LINEAR as GLint,
            );
            gl.TexParameteri(
                ffi::TEXTURE_2D,
                ffi::TEXTURE_WRAP_S,
                ffi::CLAMP_TO_EDGE as GLint,
            );
            gl.TexParameteri(
                ffi::TEXTURE_2D,
                ffi::TEXTURE_WRAP_T,
                ffi::CLAMP_TO_EDGE as GLint,
            );
            gl.Uniform1i(prog.u_tex, 0);
            gl.Uniform4f(prog.u_src_uv, src_uv[0], src_uv[1], src_uv[2], src_uv[3]);
            gl.Uniform1i(prog.u_y_inverted, 1);
            gl.Uniform1i(prog.u_opaque, 0);
            gl.Uniform1i(prog.u_srgb_blend, if srgb_blend.is_some() { 2 } else { 0 });
            gl.Uniform4f(prog.u_shape, x, y, w, h);
            gl.Uniform4f(
                prog.u_corner_radii,
                top_left,
                top_right,
                bottom_right,
                bottom_left,
            );
            gl.Uniform1f(prog.u_squircle_exp, shape.exponent);
            gl.Uniform1f(prog.u_opacity, opacity);
            gl.Uniform1i(
                prog.u_src_tf,
                TransferFunction::ExtendedLinear.shader_code() as GLint,
            );
            gl.Uniform1f(prog.u_power_exp, 2.2);
            gl.Uniform1f(prog.u_decode_scale, decode_scale);
            gl.Uniform1i(prog.u_undo_display_curve, 0);
            gl.UniformMatrix3fv(prog.u_gamut_mat, 1, ffi::FALSE, gamut.as_ptr());
            gl.Uniform4f(prog.u_fill_key, 0.0, 0.0, 0.0, 0.0);
            gl.Uniform1f(prog.u_fill_key_tolerance, 0.0);
            gl.Uniform1f(prog.u_fill_key_ramp, 0.0);
            gl.BindVertexArray(self.vao);
            if let Some(barrier) = fetch.and_then(|f| f.barrier) {
                barrier();
            }
            draw_quad(gl, fetch.is_some());
        }
    }

    /// Draw the wallpaper aspect-filled over the whole output, in linear F16 space.
    pub(super) fn draw_wallpaper(
        &mut self,
        gl: &CachedGl<'_>,
        wp: &ImportedTexture,
        opacity: f32,
        working_prim: &ColorPrimaries,
        out_w: i32,
        out_h: i32,
    ) {
        let wp_w = wp.texture.width().max(1) as f32;
        let wp_h = wp.texture.height().max(1) as f32;
        let dst_w = out_w as f32;
        let dst_h = out_h as f32;
        let src_aspect = wp_w / wp_h;
        let dst_aspect = dst_w / dst_h;
        let src_crop = if src_aspect > dst_aspect {
            let crop_w = wp_h * dst_aspect;
            Rect::new((wp_w - crop_w) * 0.5, 0.0, crop_w, wp_h)
        } else {
            let crop_h = wp_w / dst_aspect;
            Rect::new(0.0, (wp_h - crop_h) * 0.5, wp_w, crop_h)
        };
        let xform = SurfaceColorTransform::new(
            &ColorDescription::srgb(),
            working_prim,
            RenderingIntent::Perceptual,
        );
        self.draw_surface(
            gl,
            Mat4::IDENTITY,
            (dst_w, dst_h),
            wp,
            true,
            Some(src_crop),
            opacity,
            QuadShape::whole((dst_w, dst_h), None),
            None,
            false,
            &xform,
            out_w,
            out_h,
        );
    }
}

/// The colour and opacity with which fixed-function blending in linear light fades `color` as the
/// surface shader fades a client's pixels when it cannot fetch: exact over black.
pub(super) fn fade_without_fetch(color: LinearRgba, opacity: f32) -> (LinearRgba, f32) {
    let o = opacity.clamp(0.0, 1.0);
    let c = color.to_srgba();
    let premul = Srgba::new(c.r * o, c.g * o, c.b * o, 1.0).to_linear();
    let cover = (1.0 - Srgba::new(1.0 - o, 0.0, 0.0, 1.0).to_linear().r).max(1e-4);
    (
        LinearRgba::new(
            premul.r / cover,
            premul.g / cover,
            premul.b / cover,
            color.a,
        ),
        cover,
    )
}
