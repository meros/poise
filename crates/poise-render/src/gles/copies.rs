//! Small copies of windows, for the overview.

use std::collections::HashMap;

use poise_math::{ColorDescription, ColorPrimaries, Mat4, RenderingIntent, SurfaceColorTransform};
use smithay::backend::renderer::Texture;
use smithay::backend::renderer::gles::ffi;

use super::ImportedTexture;
use super::pipeline::GlesPipeline;
use super::pool::{MipmapPyramid, create_fbo};
use super::state_cache::CachedGl;
use crate::backend::FrameStats;
use crate::copies::{self, Wanted};
use crate::geometry::QuadShape;
use crate::graph::RenderGraph;

impl GlesPipeline {
    /// Makes the small copies `graph` draws from, as many as one frame may (`copies.rs`).
    pub(super) fn make_copies(
        &mut self,
        gl: &CachedGl<'_>,
        graph: &RenderGraph,
        textures: &HashMap<u64, ImportedTexture>,
        working_prim: &ColorPrimaries,
        stats: &mut FrameStats,
    ) {
        let mut missing = copies::wanted(graph);
        missing.retain(|w| {
            let Some(pyramid) = self.mipmap_cache.get_mut(&w.of) else {
                return true;
            };
            pyramid.last_used_frame = self.frame_seq;
            pyramid.last_used = self.now;
            pyramid.picture != w.picture
        });
        if missing.is_empty() {
            return;
        }
        let has_one = |of| self.mipmap_cache.contains_key(&of);
        let (make, wait) = copies::choose(missing, graph.output_rect, has_one);
        stats.copies_wait_at = wait.iter().map(|w| w.at).collect();
        for want in make {
            if let Some(texture) = textures.get(&want.picture.0)
                && self.make_copy(gl, want, texture, working_prim)
            {
                stats.mipmap_builds += 1;
            }
        }
    }

    /// Build a linear separable Lanczos-2 downscale pyramid of `imported`.
    fn make_copy(
        &mut self,
        gl: &CachedGl<'_>,
        want: Wanted,
        imported: &ImportedTexture,
        working_prim: &ColorPrimaries,
    ) -> bool {
        let opaque = imported.opaque || want.opaque;
        let src_w = imported.texture.width().max(1) as i32;
        let src_h = imported.texture.height().max(1) as i32;
        if src_w <= 2 && src_h <= 2 {
            return false;
        }

        // The first copy, at half size: each of its pixels is the light of the four under it.
        let (mut cur_w, mut cur_h) = ((src_w / 2).max(1), (src_h / 2).max(1));
        let Ok(half) = create_fbo(gl, cur_w, cur_h, self.scene_format) else {
            return false;
        };
        let xform = SurfaceColorTransform::new(
            &ColorDescription::srgb(),
            working_prim,
            RenderingIntent::Perceptual,
        );
        let prog = if imported.is_external {
            self.tex_ext_prog.as_ref()
        } else {
            Some(&self.tex_2d_prog)
        };
        let halve = |x: f32, y: f32| {
            if let Some(prog) = prog {
                // SAFETY: a program of this context, which is current.
                unsafe {
                    gl.UseProgram(prog.id);
                    gl.Uniform2f(prog.u_halve, x, y);
                }
            }
        };
        unsafe {
            gl.Disable(ffi::SCISSOR_TEST);
            gl.Disable(ffi::BLEND);
            gl.BindFramebuffer(ffi::FRAMEBUFFER, half.fbo);
            gl.Viewport(0, 0, cur_w, cur_h);
            gl.ClearColor(0.0, 0.0, 0.0, 0.0);
            gl.Clear(ffi::COLOR_BUFFER_BIT);
        }
        halve(0.25 / cur_w as f32, 0.25 / cur_h as f32);
        self.draw_surface(
            gl,
            Mat4::IDENTITY,
            (cur_w as f32, cur_h as f32),
            imported,
            opaque,
            None,
            1.0,
            QuadShape::whole((cur_w as f32, cur_h as f32), None),
            None,
            false,
            &xform,
            cur_w,
            cur_h,
        );
        halve(0.0, 0.0);

        // The next ones, each half of the last: separable 2-pass Lanczos-2 in linear light.
        let mut cur_tex = half.tex;
        let mut levels = vec![half];

        while (cur_w > 32 || cur_h > 32) && levels.len() < 6 {
            let next_w = (cur_w / 2).max(1);
            let next_h = (cur_h / 2).max(1);
            let Ok(horiz_tmp) = create_fbo(gl, next_w, cur_h, self.scene_format) else {
                break;
            };
            let Ok(next_lvl) = create_fbo(gl, next_w, next_h, self.scene_format) else {
                horiz_tmp.destroy(gl);
                break;
            };

            let ratio_x = (cur_w as f32 / next_w as f32).max(1.0);
            let ratio_y = (cur_h as f32 / next_h as f32).max(1.0);
            unsafe {
                gl.Disable(ffi::SCISSOR_TEST);
                gl.Disable(ffi::BLEND);
                gl.UseProgram(self.lanczos_prog.id);
                gl.BindVertexArray(self.vao);
                gl.ActiveTexture(ffi::TEXTURE0);
                gl.Uniform1i(self.lanczos_prog.u_tex, 0);

                // Horizontal Lanczos-2 pass: (cur_w, cur_h) -> (next_w, cur_h)
                gl.BindFramebuffer(ffi::FRAMEBUFFER, horiz_tmp.fbo);
                gl.Viewport(0, 0, next_w, cur_h);
                gl.BindTexture(ffi::TEXTURE_2D, cur_tex);
                gl.Uniform2f(self.lanczos_prog.u_texel_step, 1.0 / cur_w as f32, 0.0);
                gl.Uniform1f(self.lanczos_prog.u_support, ratio_x);
                gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);

                // Vertical Lanczos-2 pass: (next_w, cur_h) -> (next_w, next_h)
                gl.BindFramebuffer(ffi::FRAMEBUFFER, next_lvl.fbo);
                gl.Viewport(0, 0, next_w, next_h);
                gl.BindTexture(ffi::TEXTURE_2D, horiz_tmp.tex);
                gl.Uniform2f(self.lanczos_prog.u_texel_step, 0.0, 1.0 / cur_h as f32);
                gl.Uniform1f(self.lanczos_prog.u_support, ratio_y);
                gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
            }

            horiz_tmp.destroy(gl);
            cur_tex = next_lvl.tex;
            cur_w = next_w;
            cur_h = next_h;
            levels.push(next_lvl);
        }

        let copy = MipmapPyramid {
            picture: want.picture,
            levels,
            last_used_frame: self.frame_seq,
            last_used: self.now,
        };
        if let Some(old) = self.mipmap_cache.insert(want.of, copy) {
            old.destroy(gl);
        }
        true
    }
}
