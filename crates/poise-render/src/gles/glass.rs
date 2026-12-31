//! Blur and glass: the picture behind a window, made soft, and what is drawn from it.

use poise_math::{LinearRgba, Mat4, Rect, Squircle};
use poise_scene::{EffectShape, MAX_EFFECT_SHAPES};
use poise_types::OutputTransform;
use poise_types::{GlassSurfaceKind, LayerEffects, WindowBlur};
use smithay::backend::renderer::gles::ffi;
use smithay::backend::renderer::gles::ffi::types::{GLenum, GLint, GLsizei, GLuint};
use tracing::debug;

use super::ImportedTexture;
use super::pipeline::GlesPipeline;
use super::pool::{FboTarget, View, XrayKey};
use super::programs::{KawaseProgram, parse_hex_linear_rgb};
use super::state_cache::CachedGl;
use crate::OutputPoolKey;
use crate::damage::band_strips;
use crate::geometry::plain_blur;
use crate::graph::{DrawOp, PassKind, RenderGraph};
use crate::spectrum::spectral_taps;
use crate::targets::{MAX_KAWASE_LEVELS, fit_region, kawase_full};

impl GlesPipeline {
    /// Copy `region` of the linear scene, encoded as sRGB, to where the glass material samples it.
    fn encode_backdrop(&self, gl: &CachedGl<'_>, pool_key: OutputPoolKey, region: Rect) {
        let pool = &self.output_pools[&pool_key];
        let glass = pool.glass_fbos.as_ref().expect("glass_fbos");
        let out = (pool.width, pool.height);
        let sharp = View::at(&glass.sharp, out, out, region);
        unsafe {
            gl.Disable(ffi::BLEND);
            gl.BindVertexArray(self.vao);
            gl.UseProgram(self.encode_prog.id);
            gl.ActiveTexture(ffi::TEXTURE0);
            gl.Uniform1i(self.encode_prog.u_tex, 0);
            self.view_pass(
                gl,
                self.encode_prog.u_uv_window,
                out,
                &View::whole(&pool.scene_fbo),
                &sharp,
                region,
            );
        }
    }

    /// `region` (top-left output pixels) on the output, cut to the size the blur targets hold.
    /// A frame makes them large enough for every region it draws (`backdrop_need`); one that is
    /// not keeps the part around its middle, and the next frame makes them larger.
    fn fit_blur_region(&self, pool_key: OutputPoolKey, region: Rect) -> Rect {
        let pool = &self.output_pools[&pool_key];
        let size = pool.blur_size();
        let (fitted, whole) = fit_region(region, size, (pool.width, pool.height));
        if !whole {
            let missed = self.blur_need_missed.get();
            self.blur_need_missed.set((
                missed.0.max(region.w.ceil() as i32),
                missed.1.max(region.h.ceil() as i32),
            ));
            debug!(?region, ?size, "a blur region is larger than its targets");
        }
        fitted
    }

    /// The frost copy (`wide`: the wide one) as the part of its grid that holds `region`.
    fn frost_view(&self, pool_key: OutputPoolKey, region: Rect, wide: bool) -> View {
        let pool = &self.output_pools[&pool_key];
        let glass = pool.glass_fbos.as_ref().expect("glass_fbos");
        let target = if wide {
            glass.frost_wide.as_ref().expect("frost_wide")
        } else {
            &glass.frost
        };
        View::at(target, glass.frost_full, (pool.width, pool.height), region)
    }

    /// Blur the encoded backdrop into `dst` over `region`: SceneFX's two-pass dual kawase.
    fn frost_backdrop(
        &self,
        gl: &CachedGl<'_>,
        pool_key: OutputPoolKey,
        radius: f32,
        dst: &View,
        region: Rect,
        sample_box: Option<Rect>,
    ) {
        self.kawase_blur(
            gl,
            pool_key,
            2,
            (radius / 4.0).max(1.0),
            dst,
            region,
            sample_box,
        );
    }

    /// Blur the encoded backdrop into `dst` over `region`: `levels` halvings and back up. Every
    /// target holds only `region` (`View`), each texel the one a target over the whole output
    /// would have, so the blur is the same wherever the region is.
    #[allow(clippy::too_many_arguments)]
    fn kawase_blur(
        &self,
        gl: &CachedGl<'_>,
        pool_key: OutputPoolKey,
        levels: usize,
        offset: f32,
        dst: &View,
        region: Rect,
        sample_box: Option<Rect>,
    ) {
        let pool = &self.output_pools[&pool_key];
        let glass = pool.glass_fbos.as_ref().expect("glass_fbos");
        let levels = levels.clamp(1, MAX_KAWASE_LEVELS);
        let out = (pool.width, pool.height);
        let (ow, oh) = out;
        let level =
            |chain: &[FboTarget], k: usize| View::at(&chain[k], kawase_full(out, k), out, region);
        // Under a clip, every tap of every level stays a whole source texel inside it, so the
        // blur never reads what the clip hides (a neighbouring space, the next output). Over the
        // whole output it is the whole grid. In the source's own texture coordinates.
        let uv_box = |src: &View| -> ([f32; 2], [f32; 2]) {
            let (full_lo, full_hi) = match sample_box {
                None => ([0.0, 0.0], [1.0, 1.0]),
                Some(b) => {
                    let (tx, ty) = (
                        1.0 / src.win.full.0.max(1) as f32,
                        1.0 / src.win.full.1.max(1) as f32,
                    );
                    let (fw, fh) = (ow.max(1) as f32, oh.max(1) as f32);
                    let axis = |lo: f32, hi: f32, t: f32| {
                        let (a, b) = (lo + t, hi - t);
                        if a <= b {
                            (a, b)
                        } else {
                            ((lo + hi) * 0.5, (lo + hi) * 0.5)
                        }
                    };
                    let (u0, u1) = axis(b.x / fw, b.right() / fw, tx);
                    let (v0, v1) = axis(1.0 - b.bottom() / fh, 1.0 - b.y / fh, ty);
                    ([u0, v0], [u1, v1])
                }
            };
            // Nor beyond the texels of the region drawn into this source.
            let [su, sv, ou, ov] = src.win.uv_map();
            let (aw, ah) = (src.win.alloc.0.max(1) as f32, src.win.alloc.1.max(1) as f32);
            let (x0, y0, x1, y1) = src.win.texels(out, region);
            let axis = |lo: f32, hi: f32, written: (i32, i32), n: f32| {
                let lo = lo.max((written.0 as f32 + 0.5) / n);
                let hi = hi.min((written.1 as f32 - 0.5) / n);
                if lo <= hi {
                    (lo, hi)
                } else {
                    ((lo + hi) * 0.5, (lo + hi) * 0.5)
                }
            };
            let (u0, u1) = axis(full_lo[0] * su + ou, full_hi[0] * su + ou, (x0, x1), aw);
            let (v0, v1) = axis(full_lo[1] * sv + ov, full_hi[1] * sv + ov, (y0, y1), ah);
            ([u0, v0], [u1, v1])
        };
        let pass = |prog: &KawaseProgram, src: &View, target: &View| unsafe {
            gl.UseProgram(prog.id);
            gl.Uniform1i(prog.u_tex, 0);
            gl.Uniform1f(prog.u_offset, offset);
            // Half a target texel, in the source's texture coordinates.
            let [su, sv, _, _] = src.win.uv_map();
            gl.Uniform2f(
                prog.u_halfpixel,
                0.5 / target.win.full.0.max(1) as f32 * su,
                0.5 / target.win.full.1.max(1) as f32 * sv,
            );
            let (lo, hi) = uv_box(src);
            gl.Uniform2f(prog.u_uv_min, lo[0], lo[1]);
            gl.Uniform2f(prog.u_uv_max, hi[0], hi[1]);
            self.view_pass(gl, prog.u_uv_window, out, src, target, region);
        };
        unsafe {
            gl.Disable(ffi::BLEND);
            gl.BindVertexArray(self.vao);
            gl.ActiveTexture(ffi::TEXTURE0);
        }
        let mut src = View::at(&glass.sharp, out, out, region);
        for k in 0..levels {
            let target = level(&pool.kawase_down_fbos, k);
            pass(&self.kawase_down_prog, &src, &target);
            src = target;
        }
        for k in (0..levels - 1).rev() {
            let target = level(&pool.kawase_up_fbos, k);
            pass(&self.kawase_up_prog, &src, &target);
            src = target;
        }
        pass(&self.kawase_up_prog, &src, dst);
    }

    pub(super) fn xray_would_miss(
        &self,
        pool_key: OutputPoolKey,
        graph: &RenderGraph,
        scale: f32,
        clear_color: LinearRgba,
        wallpaper: Option<GLuint>,
    ) -> bool {
        let Some(pool) = self.output_pools.get(&pool_key) else {
            return true;
        };
        let Some(xray) = pool.xray.as_ref() else {
            return true;
        };
        for pass in &graph.passes {
            if let PassKind::MainComposite { ops } = &pass.kind {
                for (index, op) in ops.iter().enumerate() {
                    if let DrawOp::XrayBlur { blur } = op {
                        let key = XrayKey {
                            blur: *blur,
                            below: ops[..index].to_vec(),
                            output_rect: graph.output_rect,
                            scale,
                            clear_color,
                            wallpaper,
                        };
                        return xray.key.as_ref() != Some(&key);
                    }
                }
            }
        }
        false
    }

    /// Blur the scene as drawn so far into the output pool's `xray`, reusing cached blur whenever
    /// everything below the windows on this output is unchanged.
    pub(super) fn update_xray(
        &mut self,
        gl: &CachedGl<'_>,
        pool_key: OutputPoolKey,
        key: XrayKey,
        cacheable: bool,
    ) -> bool {
        let is_hit = self.output_pools[&pool_key]
            .xray
            .as_ref()
            .expect("xray")
            .key
            .as_ref()
            == Some(&key);
        if is_hit {
            self.xray_cache_hits = self.xray_cache_hits.saturating_add(1);
            return false;
        }
        self.xray_cache_misses = self.xray_cache_misses.saturating_add(1);
        let (ow, oh) = {
            let pool = &self.output_pools[&pool_key];
            (pool.width, pool.height)
        };
        let all = Rect::new(0.0, 0.0, ow as f32, oh as f32);
        self.encode_backdrop(gl, pool_key, all);
        // Copy xray FBO handle out so `kawase_blur` can borrow `self` cleanly.
        let xray_fbo = {
            let x = &self.output_pools[&pool_key]
                .xray
                .as_ref()
                .expect("xray")
                .fbo;
            FboTarget {
                fbo: x.fbo,
                tex: x.tex,
                width: x.width,
                height: x.height,
                format: x.format,
            }
        };
        self.kawase_blur(
            gl,
            pool_key,
            key.blur.passes as usize,
            key.blur.radius,
            &View::whole(&xray_fbo),
            all,
            None,
        );
        self.bind_scene(gl, pool_key, None);
        self.output_pools
            .get_mut(&pool_key)
            .expect("pool")
            .xray
            .as_mut()
            .expect("xray")
            .key = cacheable.then_some(key);
        true
    }

    /// Keep the scene's pixels in `grown` (top-left physical pixels) before a slice draws there.
    pub(super) fn save_band(&self, gl: &CachedGl<'_>, pool_key: OutputPoolKey, grown: Rect) {
        let pool = &self.output_pools[&pool_key];
        let band = pool.band_view(grown);
        // SAFETY: the compositor's GL context is current for the whole frame.
        unsafe {
            gl.Disable(ffi::BLEND);
            gl.BindVertexArray(self.vao);
            gl.UseProgram(self.copy_linear_prog.id);
            gl.ActiveTexture(ffi::TEXTURE0);
            gl.Uniform1i(self.copy_linear_prog.u_tex, 0);
            self.view_pass(
                gl,
                self.copy_linear_prog.u_uv_window,
                (pool.width, pool.height),
                &View::whole(&pool.scene_fbo),
                &band,
                grown,
            );
        }
    }

    /// Put back the pixels of `grown` outside `inner` that [`Self::save_band`] kept: there the
    /// slice only drew a backdrop for the blur, and what it drew on top read beyond `grown`.
    pub(super) fn restore_band(
        &self,
        gl: &CachedGl<'_>,
        pool_key: OutputPoolKey,
        inner: Rect,
        grown: Rect,
    ) {
        let pool = &self.output_pools[&pool_key];
        let band = pool.band_view(grown);
        let scene = View::whole(&pool.scene_fbo);
        // SAFETY: the compositor's GL context is current for the whole frame.
        unsafe {
            gl.Disable(ffi::BLEND);
            gl.BindVertexArray(self.vao);
            gl.UseProgram(self.copy_linear_prog.id);
            gl.ActiveTexture(ffi::TEXTURE0);
            gl.Uniform1i(self.copy_linear_prog.u_tex, 0);
            let out = (pool.width, pool.height);
            for strip in band_strips(inner, grown) {
                self.view_pass(
                    gl,
                    self.copy_linear_prog.u_uv_window,
                    out,
                    &band,
                    &scene,
                    strip,
                );
            }
        }
    }

    fn bind_scene(
        &self,
        gl: &CachedGl<'_>,
        pool_key: OutputPoolKey,
        active_scissor: Option<(GLint, GLint, GLint, GLint)>,
    ) {
        let scene = &self.output_pools[&pool_key].scene_fbo;
        unsafe {
            gl.BindFramebuffer(ffi::FRAMEBUFFER, scene.fbo);
            gl.Viewport(0, 0, scene.width, scene.height);
            if let Some((sx, sy, sw, sh)) = active_scissor {
                gl.Enable(ffi::SCISSOR_TEST);
                gl.Scissor(sx, sy, sw, sh);
            } else {
                gl.Disable(ffi::SCISSOR_TEST);
            }
            gl.Enable(ffi::BLEND);
            gl.BlendFunc(ffi::ONE, ffi::ONE_MINUS_SRC_ALPHA);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_backdrop_blur(
        &self,
        gl: &CachedGl<'_>,
        pool_key: OutputPoolKey,
        rect: Rect,
        transform: Mat4,
        quad_size: (f32, f32),
        blur: &WindowBlur,
        xray: bool,
        opacity: f32,
        clip: Option<Squircle>,
        sample_box: Option<Rect>,
        active_scissor: Option<(GLint, GLint, GLint, GLint)>,
    ) {
        let pool = &self.output_pools[&pool_key];
        let blurred = if xray {
            View::whole(&pool.xray.as_ref().expect("xray").fbo)
        } else {
            let mut region = rect.expand(blur.reach() + 16.0);
            if let Some((sx, sy, sw, sh)) = active_scissor {
                let sc_rect = Rect::new(
                    sx as f32,
                    (pool.height - (sy + sh)) as f32,
                    sw as f32,
                    sh as f32,
                );
                if let Some(clipped) = region.intersection(sc_rect.expand(blur.reach() + 16.0)) {
                    region = clipped;
                }
            }
            let region = self.fit_blur_region(pool_key, region);
            let dst = self.frost_view(pool_key, region, false);
            self.encode_backdrop(gl, pool_key, region);
            self.kawase_blur(
                gl,
                pool_key,
                blur.passes as usize,
                blur.radius,
                &dst,
                region,
                sample_box,
            );
            self.bind_scene(gl, pool_key, active_scissor);
            dst
        };
        let shape = clip.unwrap_or(Squircle::SHARP);
        let p = &self.backdrop_blur_prog;
        unsafe {
            gl.UseProgram(p.id);
            gl.UniformMatrix4fv(
                p.u_transform,
                1,
                ffi::FALSE,
                transform.cols.as_flattened().as_ptr(),
            );
            gl.Uniform2f(p.u_quad_size, quad_size.0, quad_size.1);
            gl.Uniform2f(p.u_output_size, pool.width as f32, pool.height as f32);
            gl.ActiveTexture(ffi::TEXTURE0);
            gl.BindTexture(ffi::TEXTURE_2D, blurred.tex);
            gl.Uniform1i(p.u_blur_tex, 0);
            let [su, sv, ou, ov] = blurred.win.uv_map();
            gl.Uniform4f(p.u_blur_uv, su, sv, ou, ov);
            gl.Uniform1f(p.u_opacity, opacity);
            gl.Uniform2f(p.u_rect_size, quad_size.0, quad_size.1);
            gl.Uniform1f(p.u_corner_radius, shape.radius);
            gl.Uniform1f(p.u_squircle_exp, shape.exponent);
            gl.Uniform2f(p.u_past, shape.past[0], shape.past[1]);
            gl.Uniform4f(
                p.u_effects,
                blur.brightness,
                blur.contrast,
                blur.saturation,
                blur.noise,
            );
            gl.BindVertexArray(self.vao);
            gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
        }
    }

    /// Draw `src` into `dst` with the current program, limited to `region` (top-left pixels of an
    /// output of `out`): each texel of `dst` reads the point of `src` that targets over the whole
    /// output would (`View`). `uv_window` is the program's `u_uv_window`.
    unsafe fn view_pass(
        &self,
        gl: &CachedGl<'_>,
        uv_window: GLint,
        out: (i32, i32),
        src: &View,
        dst: &View,
        region: Rect,
    ) {
        let [ou, ov, su, sv] = dst.win.read_map(&src.win);
        let (x0, y0, x1, y1) = dst.win.texels(out, region);
        unsafe {
            gl.Uniform4f(uv_window, ou, ov, su, sv);
            gl.BindFramebuffer(ffi::FRAMEBUFFER, dst.fbo);
            gl.Viewport(0, 0, dst.win.alloc.0, dst.win.alloc.1);
            gl.Enable(ffi::SCISSOR_TEST);
            gl.Scissor(x0, y0, (x1 - x0).max(0), (y1 - y0).max(0));
            gl.BindTexture(ffi::TEXTURE_2D, src.tex);
            gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
            gl.Disable(ffi::SCISSOR_TEST);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_liquid_glass(
        &self,
        gl: &CachedGl<'_>,
        pool_key: OutputPoolKey,
        origin: Rect,
        scale: f32,
        shapes: &[EffectShape],
        material: &LayerEffects,
        effective_alpha: f32,
        surface_tex: Option<&ImportedTexture>,
        (surface_src_rect, surface_turn): (Option<Rect>, OutputTransform),
        out_w: i32,
        out_h: i32,
        sample_box: Option<Rect>,
        active_scissor: Option<(GLint, GLint, GLint, GLint)>,
    ) {
        let count = shapes.len().min(MAX_EFFECT_SHAPES);
        if count == 0 {
            return;
        }

        let mut shape_rects = [0.0f32; MAX_EFFECT_SHAPES * 4];
        let mut shape_radii = [0.0f32; MAX_EFFECT_SHAPES * 4];
        let mut shape_feathers = [0.0f32; MAX_EFFECT_SHAPES];

        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;

        for (i, s) in shapes.iter().take(count).enumerate() {
            let wx = origin.x + s.rect.x * scale;
            let wy = origin.y + s.rect.y * scale;
            let ww = s.rect.w * scale;
            let wh = s.rect.h * scale;
            shape_rects[i * 4] = wx;
            shape_rects[i * 4 + 1] = wy;
            shape_rects[i * 4 + 2] = wx + ww;
            shape_rects[i * 4 + 3] = wy + wh;
            let max_radius = 0.5 * ww.min(wh).max(0.0);
            for (c, r) in s.radii.iter().enumerate() {
                shape_radii[i * 4 + c] = (r * scale).clamp(0.0, max_radius);
            }
            shape_feathers[i] = s.feather * scale;

            min_x = min_x.min(wx - 2.0);
            min_y = min_y.min(wy - 2.0);
            max_x = max_x.max(wx + ww + 2.0);
            max_y = max_y.max(wy + wh + 2.0);
        }

        let bounds = Rect::new(
            min_x.max(0.0),
            min_y.max(0.0),
            (max_x.min(out_w as f32) - min_x.max(0.0)).max(0.0),
            (max_y.min(out_h as f32) - min_y.max(0.0)).max(0.0),
        );
        if bounds.w <= 0.0 || bounds.h <= 0.0 {
            return;
        }

        // Select `samplerExternalOES` Liquid Glass program for DMA-BUF layer surfaces, falling back
        // gracefully to `sampler2D` without surface sampling if OES external isn't supported.
        let (p, effective_surface_tex, surface_is_ext) = match surface_tex {
            Some(stex) if stex.is_external => match &self.liquid_glass_ext_prog {
                Some(ext_p) => (ext_p, Some(stex), true),
                None => (&self.liquid_glass_prog, None, false),
            },
            other => (&self.liquid_glass_prog, other, false),
        };

        let (has_fill_color, fill_rgb) = parse_hex_linear_rgb(&material.fill_color);
        let (taps, spectrum) = spectral_taps(material);
        let pool = &self.output_pools[&pool_key];
        let glass = pool.glass_fbos.as_ref().expect("glass_fbos");
        let reach_px = material.backdrop_reach() * scale + 16.0;
        let mut region = bounds.expand(material.backdrop_margin() * scale + 16.0);
        if let Some((sx, sy, sw, sh)) = active_scissor {
            let sc_rect = Rect::new(sx as f32, (out_h - (sy + sh)) as f32, sw as f32, sh as f32);
            if let Some(clipped) = region.intersection(sc_rect.expand(reach_px)) {
                region = clipped;
            }
        }
        let region = self.fit_blur_region(pool_key, region);
        let sharp_view = View::at(&glass.sharp, (out_w, out_h), (out_w, out_h), region);
        let frost_view = self.frost_view(pool_key, region, false);

        self.encode_backdrop(gl, pool_key, region);
        let (want, wide) = if material.liquid_glass {
            let want = material.frost_radius * scale * material.frost;
            (want, (material.frost_radius * scale).max(want * 1.6))
        } else {
            (material.effective_blur_radius() * scale, 0.0)
        };
        let has_frost = !material.liquid_glass || material.frost > 0.001;
        if has_frost {
            self.frost_backdrop(gl, pool_key, want, &frost_view, region, sample_box);
            if wide > 0.0 {
                let frost_wide = self.frost_view(pool_key, region, true);
                self.frost_backdrop(gl, pool_key, wide, &frost_wide, region, sample_box);
            }
        }

        self.bind_scene(gl, pool_key, active_scissor);
        let transform = Mat4::translation(bounds.x, bounds.y, 0.0);

        unsafe {
            gl.UseProgram(p.id);
            gl.UniformMatrix4fv(
                p.u_transform,
                1,
                ffi::FALSE,
                transform.cols.as_flattened().as_ptr(),
            );
            gl.Uniform2f(p.u_quad_size, bounds.w, bounds.h);
            gl.Uniform2f(p.u_output_size, out_w as f32, out_h as f32);
            let sb = sample_box.unwrap_or(Rect::new(0.0, 0.0, out_w as f32, out_h as f32));
            gl.Uniform4f(p.u_sample_box, sb.x, sb.y, sb.right(), sb.bottom());
            let [su, sv, ou, ov] = sharp_view.win.uv_map();
            gl.Uniform4f(p.u_sharp_uv, su, sv, ou, ov);
            let [su, sv, ou, ov] = frost_view.win.uv_map();
            gl.Uniform4f(p.u_frost_uv, su, sv, ou, ov);

            for (unit, (tex, loc)) in [
                (glass.sharp.tex, p.u_backdrop_tex),
                (glass.frost.tex, p.u_frost_tex),
                (
                    glass.frost_wide.as_ref().expect("frost_wide").tex,
                    p.u_frost_wide_tex,
                ),
            ]
            .into_iter()
            .enumerate()
            {
                gl.ActiveTexture(ffi::TEXTURE0 + unit as GLenum);
                gl.BindTexture(ffi::TEXTURE_2D, tex);
                gl.Uniform1i(loc, unit as GLint);
            }
            gl.Uniform1i(
                p.u_plain_blur,
                plain_blur(material, effective_surface_tex.is_some()),
            );
            gl.Uniform1i(p.u_has_frost, i32::from(has_frost));
            gl.Uniform1f(p.u_frost_reach, want.min(1.0));

            if let Some(stex) = effective_surface_tex {
                let target = if surface_is_ext {
                    ffi::TEXTURE_EXTERNAL_OES
                } else {
                    ffi::TEXTURE_2D
                };
                gl.ActiveTexture(ffi::TEXTURE3);
                gl.BindTexture(target, stex.texture.tex_id());
                gl.TexParameteri(target, ffi::TEXTURE_MIN_FILTER, ffi::LINEAR as GLint);
                gl.TexParameteri(target, ffi::TEXTURE_MAG_FILTER, ffi::LINEAR as GLint);
                gl.TexParameteri(target, ffi::TEXTURE_WRAP_S, ffi::CLAMP_TO_EDGE as GLint);
                gl.TexParameteri(target, ffi::TEXTURE_WRAP_T, ffi::CLAMP_TO_EDGE as GLint);
                gl.Uniform1i(p.u_surface_tex, 3);
                let src = stex.sampling(surface_src_rect, surface_turn);
                let [u0, v0, du, dv] = src.uv;
                gl.Uniform4f(p.u_surface_src_uv, u0, v0, du, dv);
                gl.Uniform1i(p.u_has_surface_tex, 1);
                gl.Uniform1i(p.u_surface_swapped, src.swapped);
                gl.Uniform4f(p.u_surface_rect, origin.x, origin.y, origin.w, origin.h);
            } else {
                // Samplers on different targets must never share a texture unit; use unit 3 cleanly.
                gl.Uniform1i(p.u_surface_tex, if surface_is_ext { 3 } else { 0 });
                gl.Uniform1i(p.u_has_surface_tex, 0);
                gl.Uniform1i(p.u_surface_swapped, 0);
                gl.Uniform4f(p.u_surface_rect, origin.x, origin.y, origin.w, origin.h);
            }

            gl.Uniform1i(p.u_shape_count, count as GLint);
            gl.Uniform4fv(p.u_shape_rects, count as GLsizei, shape_rects.as_ptr());
            gl.Uniform4fv(p.u_shape_radii, count as GLsizei, shape_radii.as_ptr());
            gl.Uniform1fv(
                p.u_shape_feathers,
                count as GLsizei,
                shape_feathers.as_ptr(),
            );

            let surface_kind = match material.surface {
                GlassSurfaceKind::ConvexSquircle => 0,
                GlassSurfaceKind::Droplet => 1,
            };
            gl.Uniform1i(p.u_surface_kind, surface_kind);
            gl.Uniform1f(p.u_refraction, material.refraction);
            gl.Uniform1i(p.u_samples, taps as GLint);
            gl.Uniform4fv(p.u_spectrum, taps as GLint, spectrum.as_ptr().cast());
            gl.Uniform1f(p.u_reflection, material.reflection);
            gl.Uniform1f(p.u_reflect_blur, material.reflect_blur);
            gl.Uniform1f(p.u_lensing, material.lensing);
            gl.Uniform1f(p.u_frost, material.frost);
            gl.Uniform1f(p.u_absorb, material.absorb);
            gl.Uniform1f(p.u_photochromic, material.photochromic);
            gl.Uniform1f(p.u_specular, material.specular);
            gl.Uniform1f(p.u_shine, material.shine);
            gl.Uniform1f(p.u_contact_angle, material.contact_angle);
            gl.Uniform1f(p.u_tail, material.tail);
            gl.Uniform1f(p.u_tail_length, material.tail_length);
            gl.Uniform1f(p.u_bezel, material.bezel * scale);
            gl.Uniform1f(p.u_thickness, material.thickness * scale);
            gl.Uniform1f(p.u_mask_threshold, material.mask_threshold);
            gl.Uniform3f(p.u_fill_color, fill_rgb[0], fill_rgb[1], fill_rgb[2]);
            gl.Uniform1f(p.u_fill_alpha, material.fill_alpha);
            gl.Uniform1i(p.u_has_fill_color, i32::from(has_fill_color));
            gl.Uniform1f(p.u_effective_alpha, effective_alpha);

            gl.BindVertexArray(self.vao);
            gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
            gl.ActiveTexture(ffi::TEXTURE0);
        }
    }
}
