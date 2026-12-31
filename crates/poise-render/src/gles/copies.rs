//! Small copies of windows, for the overview.

use std::collections::HashMap;

use poise_math::{ColorPrimaries, Mat4};
use poise_types::OutputTransform;
use smithay::backend::renderer::Texture;
use smithay::backend::renderer::gles::ffi;
use tracing::warn;

use super::ImportedTexture;
use super::pipeline::GlesPipeline;
use super::pool::MipmapPyramid;
use super::state_cache::CachedGl;
use crate::OutputPoolKey;
use crate::backend::FrameStats;
use crate::copies::{self, Wanted};
use crate::geometry::QuadShape;
use crate::graph::RenderGraph;

impl GlesPipeline {
    /// Makes the small copies `graph` draws from, as many as one frame may (`copies.rs`). With
    /// `once` no frame comes after this one, so none waits for its textures.
    pub(super) fn make_copies(
        &mut self,
        gl: &CachedGl<'_>,
        (graph, pool_key, once, uploaded): (&RenderGraph, OutputPoolKey, bool, u64),
        textures: &HashMap<u64, ImportedTexture>,
        working_prim: &ColorPrimaries,
        stats: &mut FrameStats,
    ) {
        let mut missing = copies::wanted(graph);
        let pool = self.output_pools.get_mut(&pool_key).expect("pool");
        let shown = missing.iter().map(|w| w.of).collect();
        let shown = std::mem::replace(&mut pool.copies_shown, shown);
        let has_room = std::mem::take(&mut pool.copies_next);
        let held = copies::hold_back(uploaded, &mut pool.copies_held);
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
        let was_shown = |of| shown.contains(&of) && self.mipmap_cache.contains_key(&of);
        let has_room = |of| once || (!held && has_room.contains(&of));
        let chosen = copies::choose(missing, graph.output_rect, was_shown, has_room);
        stats.copies_wait_at = chosen.wait.iter().map(|w| w.at).collect();
        self.next_copies = chosen.next().to_vec();
        let pool = self.output_pools.get_mut(&pool_key).expect("pool");
        pool.copies_next = self.next_copies.iter().map(|w| w.of).collect();
        pool.copies_shown.retain(|of| !chosen.waits(*of));
        for want in chosen.make {
            if let Some(texture) = textures.get(&want.picture.0)
                && self.make_copy(gl, want, texture, working_prim)
            {
                stats.mipmap_builds += 1;
            }
        }
    }

    /// Makes the textures of the next frame's copies. After a frame, while the GPU draws it.
    pub(super) fn make_room_for_copies(&mut self, gl: &CachedGl<'_>) {
        let next = std::mem::take(&mut self.next_copies);
        let of = |want: &Wanted| {
            let last = self.mipmap_cache.get(&want.of).map(|p| p.sizes());
            copies::own_sizes(want.size, last.unwrap_or_default())
        };
        let own: Vec<_> = next.iter().flat_map(of).collect();
        let sizes = own.into_iter().chain(copies::between_sizes(&next));
        if let Err(err) = self
            .spare
            .make_room(gl, (sizes, self.scene_format), self.now)
        {
            warn!("no textures for small copies: {err}");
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
        let (half_size, more) = copies::steps((src_w as u32, src_h as u32));
        let (mut cur_w, mut cur_h) = (half_size.0 as i32, half_size.1 as i32);
        // The old copy's textures hold the new one.
        if let Some(old) = self.mipmap_cache.remove(&want.of) {
            self.spare.give(old.levels, self.now);
        }
        let Ok(half) = self.spare.take(gl, (cur_w, cur_h), self.scene_format) else {
            return false;
        };
        let xform = copies::decoding(working_prim);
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
            // As it is stored: it is turned when it is drawn.
            (None, OutputTransform::Normal),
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

        for step in more {
            let (next_w, next_h) = (step.size.0 as i32, step.size.1 as i32);
            let Ok(horiz_tmp) = self.spare.take(gl, (next_w, cur_h), self.scene_format) else {
                break;
            };
            let Ok(next_lvl) = self.spare.take(gl, (next_w, next_h), self.scene_format) else {
                horiz_tmp.destroy(gl);
                break;
            };

            let prog = &self.lanczos_prog;
            let filter = |from: i32, to: i32| {
                let (middle, taps) = copies::lanczos2(from as u32, to as u32);
                // SAFETY: the program is in use, and the array has as many elements as the shader's.
                unsafe {
                    gl.Uniform1f(prog.u_middle, middle);
                    gl.Uniform4fv(prog.u_taps, taps.len() as i32, taps.as_ptr().cast());
                }
            };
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
                filter(cur_w, next_w);
                gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);

                // Vertical Lanczos-2 pass: (next_w, cur_h) -> (next_w, next_h)
                gl.BindFramebuffer(ffi::FRAMEBUFFER, next_lvl.fbo);
                gl.Viewport(0, 0, next_w, next_h);
                gl.BindTexture(ffi::TEXTURE_2D, horiz_tmp.tex);
                gl.Uniform2f(self.lanczos_prog.u_texel_step, 0.0, 1.0 / cur_h as f32);
                filter(cur_h, next_h);
                gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
            }

            self.spare.give([horiz_tmp], self.now);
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
        self.mipmap_cache.insert(want.of, copy);
        true
    }
}
