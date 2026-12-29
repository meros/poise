//! Drawing what has no picture: areas, outlines, shadows and text.

use poise_math::{LinearRgba, Mat4, Rect, Squircle, Srgba};
use poise_types::TextFont;
use smithay::backend::renderer::gles::ffi;
use smithay::backend::renderer::gles::ffi::types::{GLint, GLsizei};

use super::frame::covers_output;
use super::pipeline::GlesPipeline;
use super::state_cache::CachedGl;
use super::surfaces::fade_without_fetch;
use super::{TEXT_VERTEX_FLOATS, draw_quad};
use crate::geometry::Outline;

impl GlesPipeline {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_solid_squircle(
        &self,
        gl: &CachedGl<'_>,
        transform: Mat4,
        quad_size: (f32, f32),
        color: LinearRgba,
        opacity: f32,
        clip: Option<Squircle>,
        rim_highlight: f32,
        outline: Outline,
        out_w: i32,
        out_h: i32,
    ) {
        let shape = clip.unwrap_or(Squircle::SHARP);
        // An unrounded rect that stays axis-aligned on screen gets exact box-filter coverage:
        // sharp on whole pixels, the covered fraction on a fractional edge. The quad grows by one
        // screen pixel on each side so the pixels a fractional edge half covers are shaded.
        let sharp = clip.is_none_or(Squircle::is_sharp) && transform.is_axis_aligned_2d();
        let (draw_transform, draw_size, offset) = if sharp {
            let pad_x = 1.0 / transform.cols[0][0].abs().max(1e-4);
            let pad_y = 1.0 / transform.cols[1][1].abs().max(1e-4);
            (
                transform * Mat4::translation(-pad_x, -pad_y, 0.0),
                (quad_size.0 + 2.0 * pad_x, quad_size.1 + 2.0 * pad_y),
                (pad_x, pad_y),
            )
        } else {
            (transform, quad_size, (0.0, 0.0))
        };
        // An outline fades as the client content inside it does, which blends in sRGB.
        let thickness = outline.thickness;
        let fades = thickness > 0.0 && opacity < 0.999;
        let fetch = self.surface_fetch.as_ref().filter(|_| fades).and_then(|f| {
            let ready = match outline.heavy {
                Some(_) => f.solid_heavy.is_some(),
                None => f.solid.is_some(),
            };
            ready.then_some(f)
        });
        let heavy = outline.heavy.map(|heavy| {
            let of_fetch = fetch.and_then(|f| f.solid_heavy.as_ref());
            (heavy, of_fetch.unwrap_or(&self.solid_heavy_prog))
        });
        let prog = match heavy {
            Some((_, prog)) => &prog.solid,
            None => (fetch.and_then(|f| f.solid.as_ref())).unwrap_or(&self.solid_prog),
        };
        let faded = |color| {
            if fades && fetch.is_none() {
                fade_without_fetch(color, opacity)
            } else {
                (color, opacity)
            }
        };
        let (color, opacity) = faded(color);
        unsafe {
            gl.UseProgram(prog.id);
            gl.UniformMatrix4fv(
                prog.u_transform,
                1,
                ffi::FALSE,
                draw_transform.cols.as_flattened().as_ptr(),
            );
            gl.Uniform2f(prog.u_quad_size, draw_size.0, draw_size.1);
            gl.Uniform2f(prog.u_output_size, out_w as f32, out_h as f32);
            gl.Uniform4f(prog.u_color, color.r, color.g, color.b, color.a);
            gl.Uniform2f(prog.u_rect_size, quad_size.0, quad_size.1);
            gl.Uniform2f(prog.u_rect_offset, offset.0, offset.1);
            gl.Uniform1i(prog.u_sharp, i32::from(sharp));
            gl.Uniform1f(prog.u_corner_radius, shape.radius);
            gl.Uniform1f(prog.u_squircle_exp, shape.exponent);
            gl.Uniform2f(prog.u_past, shape.past[0], shape.past[1]);
            gl.Uniform1f(prog.u_opacity, opacity);
            gl.Uniform1f(prog.u_rim_highlight, rim_highlight);
            gl.Uniform1f(prog.u_border_thickness, thickness);
            if let Some((heavy, prog)) = heavy {
                let [left, top, right, bottom] = heavy.by;
                gl.Uniform4f(prog.u_heavy, left, top, right, bottom);
                let (c, _) = faded(heavy.color);
                gl.Uniform4f(prog.u_heavy_color, c.r, c.g, c.b, c.a);
            }
            gl.BindVertexArray(self.vao);
            if let Some(fetch) = fetch {
                if let Some(barrier) = fetch.barrier {
                    barrier();
                }
                draw_quad(gl, true);
            } else {
                // One opaque colour on every pixel blends with nothing.
                let over = sharp
                    && thickness <= 0.0
                    && opacity >= 1.0
                    && color.a >= 1.0
                    && covers_output(transform, quad_size, out_w, out_h);
                draw_quad(gl, over);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_window_shadow(
        &self,
        gl: &CachedGl<'_>,
        window: Rect,
        clip: Option<Squircle>,
        color: Srgba,
        blur_radius: f32,
        offset: [f32; 2],
        opacity: f32,
        out_w: i32,
        out_h: i32,
    ) {
        let shape = clip.unwrap_or(Squircle::SHARP);
        let quad = window.expand(blur_radius);
        let transform = Mat4::translation(quad.x + offset[0], quad.y + offset[1], 0.0);
        let p = &self.shadow_prog;
        unsafe {
            gl.UseProgram(p.id);
            gl.UniformMatrix4fv(
                p.u_transform,
                1,
                ffi::FALSE,
                transform.cols.as_flattened().as_ptr(),
            );
            gl.Uniform2f(p.u_quad_size, quad.w, quad.h);
            gl.Uniform2f(p.u_output_size, out_w as f32, out_h as f32);
            gl.Uniform4f(p.u_color, color.r, color.g, color.b, color.a * opacity);
            gl.Uniform2f(p.u_window_size, window.w, window.h);
            gl.Uniform2f(p.u_offset, offset[0], offset[1]);
            gl.Uniform1f(p.u_blur_radius, blur_radius);
            gl.Uniform1f(p.u_corner_radius, shape.radius);
            gl.Uniform1f(p.u_squircle_exp, shape.exponent);
            gl.BindVertexArray(self.vao);
            gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
        }
    }

    /// Shape and draw an entire HiDPI vector text run in **one single batched `glDrawArrays` call**.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_text(
        &mut self,
        gl: &CachedGl<'_>,
        transform: Mat4,
        quad_size: (f32, f32),
        text: &str,
        font: &TextFont,
        color: LinearRgba,
        phys_font_size: f32,
        opacity: f32,
        out_w: i32,
        out_h: i32,
    ) -> bool {
        let clamped_size = phys_font_size.clamp(6.0, quad_size.1.max(6.0));
        let (glyphs, _total_w, line_h) =
            self.glyph_atlas
                .layout_text_line(text, font, quad_size.0, clamped_size);
        if glyphs.is_empty() {
            return false;
        }

        // Upload only the newly packed dirty sub-rectangle into the GPU glyph atlas texture.
        if let Some(dirty) = self.glyph_atlas.take_dirty_rect() {
            let sub = self.glyph_atlas.extract_subrect_rgba8(dirty);
            unsafe {
                gl.ActiveTexture(ffi::TEXTURE0);
                gl.BindTexture(ffi::TEXTURE_2D, self.font_atlas_tex);
                gl.PixelStorei(ffi::UNPACK_ALIGNMENT, 4);
                gl.TexSubImage2D(
                    ffi::TEXTURE_2D,
                    0,
                    dirty.x as GLint,
                    dirty.y as GLint,
                    dirty.width as GLsizei,
                    dirty.height as GLsizei,
                    ffi::RGBA,
                    ffi::UNSIGNED_BYTE,
                    sub.as_ptr().cast(),
                );
            }
        }

        let base_y = ((quad_size.1 - line_h) * 0.5).round();
        self.text_verts.clear();
        self.text_verts
            .reserve(glyphs.len() * 6 * TEXT_VERTEX_FLOATS);
        for g in &glyphs {
            let x0 = g.x;
            let y0 = base_y + g.y;
            let x1 = x0 + g.w;
            let y1 = y0 + g.h;
            let u0 = g.uv[0];
            let v0 = g.uv[1];
            let u1 = u0 + g.uv[2];
            let v1 = v0 + g.uv[3];
            let c = if g.color { 1.0 } else { 0.0 };
            self.text_verts.extend_from_slice(&[
                x0, y0, u0, v0, c, x1, y0, u1, v0, c, x0, y1, u0, v1, c, x1, y0, u1, v0, c, x1, y1,
                u1, v1, c, x0, y1, u0, v1, c,
            ]);
        }
        let vert_count = (glyphs.len() * 6) as GLsizei;

        unsafe {
            gl.UseProgram(self.text_prog.id);
            gl.UniformMatrix4fv(
                self.text_prog.u_transform,
                1,
                ffi::FALSE,
                transform.cols.as_flattened().as_ptr(),
            );
            gl.Uniform2f(self.text_prog.u_output_size, out_w as f32, out_h as f32);
            gl.ActiveTexture(ffi::TEXTURE0);
            gl.BindTexture(ffi::TEXTURE_2D, self.font_atlas_tex);
            gl.Uniform1i(self.text_prog.u_atlas, 0);
            gl.Uniform4f(self.text_prog.u_color, color.r, color.g, color.b, color.a);
            gl.Uniform1f(self.text_prog.u_opacity, opacity);
            gl.BindVertexArray(self.text_vao);
            gl.BindBuffer(ffi::ARRAY_BUFFER, self.text_vbo);
            gl.BufferData(
                ffi::ARRAY_BUFFER,
                (self.text_verts.len() * std::mem::size_of::<f32>()) as isize,
                self.text_verts.as_ptr().cast(),
                ffi::STREAM_DRAW,
            );
            gl.DrawArrays(ffi::TRIANGLES, 0, vert_count);
            gl.BindBuffer(ffi::ARRAY_BUFFER, 0);
            gl.BindVertexArray(self.vao);
        }
        true
    }
}
