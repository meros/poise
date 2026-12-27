//! One frame: the passes of a render graph in their order. `op` draws each operation.

mod op;

use std::collections::HashMap;
use std::time::{Duration, Instant};

use poise_math::{
    ColorDescription, ColorPrimaries, LinearRgba, Mat4, Rect, RenderingIntent,
    SurfaceColorTransform, TransferFunction, gamut_conversion_matrix,
};
use smithay::backend::renderer::gles::ffi;
use smithay::backend::renderer::gles::ffi::types::{GLint, GLuint};

use self::op::Canvas;
use super::pipeline::GlesPipeline;
use super::pool::XrayKey;
use super::programs::SavedGlState;
use super::state_cache::CachedGl;
use super::{GlesRenderBackend, ImportedTexture};
use crate::OutputPoolKey;
use crate::backend::{FrameStats, RenderError};
use crate::damage::{
    backdrop_need, blur_band, damage_covers_full_output, partial_backdrop_reads,
    physical_damage_rects,
};
use crate::geometry::{
    Outline, QuadShape, clipped_scissor, compute_scene_peak_ref, op_physical_bounds,
    rect_to_gl_scissor, snap_to_pixels,
};
use crate::graph::{CursorPlanePlan, DrawOp, PassId, PassKind, RenderGraph};
use crate::targets::{RELEASE_AFTER, TargetFormat};

/// What GL calls a scissor: x, y, width and height, from the bottom left.
type Scissor = (GLint, GLint, GLint, GLint);

/// What [`GlesRenderBackend::execute_in_gl`] draws, and how it is shown.
pub(super) struct GlesFrame<'a> {
    pub graph: &'a RenderGraph,
    pub textures: &'a HashMap<u64, ImportedTexture>,
    /// The pointer when the graph draws it and has no buffer for it.
    pub software_cursor_texture: Option<&'a ImportedTexture>,
    pub clear_color: LinearRgba,
    /// The output in pixels.
    pub size: (i32, i32),
    pub scale: f32,
    pub flip_y_on_present: bool,
    pub buffer_age: u8,
    pub is_10bit_target: bool,
}

/// The parts of the scene that this frame draws again, in pixels.
struct SceneDamage {
    rects: Vec<Rect>,
    /// All of it, whatever `rects` says.
    full: bool,
    /// The pointer, when it is drawn and has no plane.
    cursor: Option<Rect>,
}

/// One part of the scene that is drawn by itself; `None` is all of it.
struct Slice {
    damage: Option<Rect>,
    /// What a blur in it reads beyond it, as `(inner, grown)`: see [`GlesPipeline::slices`].
    band: Option<(Rect, Rect)>,
    /// The frame's numbers count each pass once, with the first slice that is drawn.
    counts: bool,
}

impl GlesRenderBackend {
    /// Draw `frame` into the framebuffer that is bound, and leave GL's state as it was.
    pub(super) fn execute_in_gl(
        &mut self,
        gl: &CachedGl<'_>,
        frame: &GlesFrame<'_>,
        stats: &mut FrameStats,
        readback_out: Option<&mut Vec<u8>>,
    ) -> Result<(), RenderError> {
        let saved = unsafe { SavedGlState::capture(gl) };
        let result = self.draw_frame(gl, frame, saved.framebuffer as GLuint, stats, readback_out);
        #[cfg(debug_assertions)]
        unsafe {
            gl.verify();
        }
        unsafe { saved.restore(gl) };
        result
    }

    fn draw_frame(
        &mut self,
        gl: &CachedGl<'_>,
        frame: &GlesFrame<'_>,
        onto: GLuint,
        stats: &mut FrameStats,
        readback_out: Option<&mut Vec<u8>>,
    ) -> Result<(), RenderError> {
        let graph = frame.graph;
        let wallpaper = self.wallpaper_texture.clone();
        let mut lap = Instant::now();

        if self.pipeline.is_none() {
            // New programs: what the cache knew belonged to the last pipeline's.
            self.gl_cache.forget_all();
            self.pipeline = Some(GlesPipeline::init(gl)?);
        }
        let pipe = self.pipeline.as_mut().expect("pipeline initialized");
        let now = self.fixed_now.unwrap_or_else(Instant::now);
        let needs_float = graph.needs_float_scene();
        let scene_format =
            pipe.scene_formats
                .choose(graph, needs_float, frame.size, now, self.scene_format);
        let pool_key = pipe.begin_frame(gl, frame, scene_format, self.half_frost, now)?;
        stats.cpu.setup = lap_time(&mut lap);

        let primaries = pipe.space.primaries;
        let from_srgb = gamut_conversion_matrix(&ColorPrimaries::SRGB, &primaries, true);
        let mut output = Canvas {
            pool_key,
            textures: frame.textures,
            groups: &HashMap::new(),
            wallpaper: wallpaper.as_ref(),
            shows: graph.output_rect,
            origin: (graph.output_rect.x, graph.output_rect.y),
            size: frame.size,
            scale: frame.scale,
            primaries: &primaries,
            from_srgb: &from_srgb,
        };
        pipe.make_copies(gl, graph, frame.textures, &primaries, stats);
        let groups = pipe.draw_groups(gl, graph, &output, now, stats)?;
        output.groups = &groups;
        stats.cpu.prepasses = lap_time(&mut lap);

        let space = (primaries, pipe.space.display_curve && needs_float);
        let damage = pipe.scene_damage(frame, &output, space);
        pipe.cache_edge_colors(gl, graph, &output);
        // Count pass/op stats once per frame (independent of scissor slice count).
        let mut counted = false;
        for mut slice in pipe.slices(gl, graph, &output, &damage, now, stats)? {
            slice.counts = !counted;
            counted |= pipe.draw_slice(gl, frame, &output, &slice, damage.cursor, stats);
        }
        stats.cpu.passes = lap_time(&mut lap);

        pipe.present(gl, frame, pool_key, &damage, onto);
        pipe.remember_frame(frame, &output, space, damage);
        if let Some(pixels) = readback_out {
            read_back(gl, frame.size, pixels);
        }
        stats.cpu.present = lap_time(&mut lap);
        Ok(())
    }
}

impl GlesPipeline {
    /// Choose the frame's colours, and make the targets that it draws into. Targets that were not
    /// used for a while are freed.
    fn begin_frame(
        &mut self,
        gl: &CachedGl<'_>,
        frame: &GlesFrame<'_>,
        scene_format: TargetFormat,
        half_frost: bool,
        now: Instant,
    ) -> Result<OutputPoolKey, RenderError> {
        let (graph, (out_w, out_h)) = (frame.graph, frame.size);
        self.frame_seq = self.frame_seq.saturating_add(1);
        self.space = graph.scene_space();
        self.scene_format = scene_format;
        self.now = now;
        let pool_key = OutputPoolKey::from_output(graph.output_rect, out_w, out_h, scene_format);
        self.ensure_output_pool(gl, pool_key, self.frame_seq, now)?;

        // Lazily allocate glass / xray / snapshot FBOs on the active output pool only when needed.
        let needs_blur = graph.passes.iter().any(|p| {
            matches!(
                p.kind,
                PassKind::LiquidGlass { .. } | PassKind::BackdropBlur { .. }
            )
        });
        let needs_wide_frost = graph
            .passes
            .iter()
            .any(|p| matches!(p.kind, PassKind::LiquidGlass { .. }));
        if needs_blur {
            let origin = graph.output_rect;
            let need = backdrop_need(graph, origin.x, origin.y, frame.scale, (out_w, out_h))
                .unwrap_or((out_w, out_h));
            let missed = self.blur_need_missed.take();
            let need = (need.0.max(missed.0), need.1.max(missed.1));
            let pool = self.output_pools.get_mut(&pool_key).expect("pool");
            pool.ensure_blur_fbos(gl, needs_wide_frost, half_frost, need, now)?;
        }
        if needs_xray(graph) {
            let pool = self.output_pools.get_mut(&pool_key).expect("pool");
            pool.ensure_xray_fbo(gl, now)?;
        }
        // After this frame has marked what it needs, so nothing it uses is freed and made again.
        self.release_idle(gl, Some(pool_key), now, RELEASE_AFTER);
        Ok(pool_key)
    }

    /// Draw every group of surfaces into a target of its own: the slot of each, by its pass.
    fn draw_groups(
        &mut self,
        gl: &CachedGl<'_>,
        graph: &RenderGraph,
        output: &Canvas<'_>,
        now: Instant,
        stats: &mut FrameStats,
    ) -> Result<HashMap<PassId, usize>, RenderError> {
        let mut slots: HashMap<PassId, usize> = HashMap::new();
        let mut next_slot = 0usize;
        for pass in &graph.passes {
            match &pass.kind {
                PassKind::MipmapDownscale { .. } => stats.mipmap_passes += 1,
                PassKind::OffscreenGroup { bounds, ops, .. } => {
                    stats.offscreen_group_passes += 1;
                    if bounds.is_empty() {
                        continue;
                    }
                    let group = Canvas {
                        groups: &slots,
                        ..output.of_group(*bounds)
                    };
                    let slot = next_slot;
                    next_slot += 1;
                    self.ensure_offscreen_group_fbo(gl, slot, group.size.0, group.size.1, now)?;
                    let fbo = self.offscreen_group_fbos[slot].fbo;
                    unsafe {
                        gl.Disable(ffi::SCISSOR_TEST);
                        gl.Disable(ffi::DEPTH_TEST);
                        gl.Disable(ffi::CULL_FACE);
                        gl.BindFramebuffer(ffi::FRAMEBUFFER, fbo);
                        gl.Viewport(0, 0, group.size.0, group.size.1);
                        gl.ClearColor(0.0, 0.0, 0.0, 0.0);
                        gl.Clear(ffi::COLOR_BUFFER_BIT);
                        gl.Enable(ffi::BLEND);
                        gl.BlendFunc(ffi::ONE, ffi::ONE_MINUS_SRC_ALPHA);
                        gl.BindVertexArray(self.vao);
                    }
                    for op in ops {
                        self.draw_op(gl, &group, op, None, None, stats);
                    }
                    slots.insert(pass.id, slot);
                }
                PassKind::DirectScanout { .. }
                | PassKind::BackdropBlur { .. }
                | PassKind::LiquidGlass { .. }
                | PassKind::MainComposite { .. } => {}
            }
        }
        Ok(slots)
    }

    /// What of the scene is not as this frame wants it: the graph's damage and the drawn pointer,
    /// or everything when something under it all changed.
    fn scene_damage(
        &self,
        frame: &GlesFrame<'_>,
        on: &Canvas<'_>,
        space: (ColorPrimaries, bool),
    ) -> SceneDamage {
        let (graph, (out_w, out_h)) = (frame.graph, frame.size);
        let screen = whole(frame.size);
        let cursor = match graph.kms_plan.cursor {
            CursorPlanePlan::SoftwareComposite {
                logical_x,
                logical_y,
                width,
                height,
                ..
            } => Some(Rect::new(
                (logical_x - on.origin.0) * on.scale,
                (logical_y - on.origin.1) * on.scale,
                width.max(1) as f32,
                height.max(1) as f32,
            )),
            CursorPlanePlan::Hidden | CursorPlanePlan::HardwarePlane { .. } => None,
        };
        let mut rects = physical_damage_rects(
            &graph.expanded_damage,
            graph.output_rect,
            on.scale,
            out_w,
            out_h,
        );
        let pool = self.output_pools.get(&on.pool_key).expect("pool");
        let env_changed = !pool.scene_valid
            || pool.last_clear_color != Some(frame.clear_color)
            || pool.last_wallpaper_tex != on.wallpaper_id()
            || pool.last_space != Some(space)
            || pool.last_direct_scanout != graph.direct_scanout;
        for pointer in [pool.prev_sw_cursor_rect, cursor].into_iter().flatten() {
            if let Some(c) = pointer.expand(2.0).intersection(screen) {
                rects.push(c);
            }
        }
        let mut full = env_changed || damage_covers_full_output(&rects, out_w, out_h);
        // If an XrayBlur needs to recompute (cache miss), render the full scene so XrayBlur
        // captures the entire unclipped backdrop underneath all windows.
        if !full && needs_xray(graph) {
            full = self.xray_would_miss(
                on.pool_key,
                graph,
                on.scale,
                frame.clear_color,
                on.wallpaper_id(),
            );
        }
        SceneDamage {
            rects,
            full,
            cursor,
        }
    }

    /// Pre-sample DMA-BUF dominant edge colors (32x32 scratch FBO) before entering scissor loops.
    fn cache_edge_colors(&mut self, gl: &CachedGl<'_>, graph: &RenderGraph, on: &Canvas<'_>) {
        for pass in &graph.passes {
            let PassKind::MainComposite { ops } = &pass.kind else {
                continue;
            };
            for op in ops {
                if let DrawOp::CrossfadeSurface {
                    old_buffer,
                    old_src_rect,
                    edge_fill_color: None,
                    edge_fill_alpha,
                    ..
                } = op
                    && *edge_fill_alpha > 0.001
                    && let Some(tex_old) = on.textures.get(&old_buffer.id)
                {
                    self.ensure_edge_color_cached(
                        gl,
                        on.pool_key,
                        old_buffer.id,
                        tex_old,
                        *old_src_rect,
                        tex_old.opaque || old_buffer.opaque,
                        on.size.0,
                        on.size.1,
                    );
                }
            }
        }
    }

    /// The parts to draw one after the other.
    ///
    /// A blur or glass in a partial frame reads the scene beyond the slice it draws, where the
    /// scene still holds the finished last frame (that glass included). Such a slice is drawn
    /// grown by the reach of what reads it, so the reads see a fresh backdrop, and the pixels
    /// between the slice and the grown rectangle are put back afterwards.
    fn slices(
        &mut self,
        gl: &CachedGl<'_>,
        graph: &RenderGraph,
        on: &Canvas<'_>,
        damage: &SceneDamage,
        now: Instant,
        stats: &mut FrameStats,
    ) -> Result<Vec<Slice>, RenderError> {
        if damage.full {
            return Ok(vec![Slice {
                damage: None,
                band: None,
                counts: false,
            }]);
        }
        stats.partial_damage_active |= !damage.rects.is_empty();
        let (out_w, out_h) = on.size;
        let reads = partial_backdrop_reads(graph, on.origin.0, on.origin.1, on.scale);
        let slices: Vec<Slice> = damage
            .rects
            .iter()
            .map(|&rect| Slice {
                damage: Some(rect),
                band: blur_band(rect, &reads, out_w, out_h),
                counts: false,
            })
            .collect();
        let need = slices
            .iter()
            .filter_map(|slice| slice.band)
            .fold((0, 0), |n, (_, grown)| {
                (
                    n.0.max(grown.w.ceil() as i32),
                    n.1.max(grown.h.ceil() as i32),
                )
            });
        if need != (0, 0) {
            self.output_pools
                .get_mut(&on.pool_key)
                .expect("pool")
                .ensure_band_save_fbo(gl, need, now)?;
        }
        Ok(slices)
    }

    /// Draw the scene within `slice`; `false` when none of it is on the output.
    fn draw_slice(
        &mut self,
        gl: &CachedGl<'_>,
        frame: &GlesFrame<'_>,
        on: &Canvas<'_>,
        slice: &Slice,
        cursor: Option<Rect>,
        stats: &mut FrameStats,
    ) -> bool {
        let (out_w, out_h) = on.size;
        if let Some((_, grown)) = slice.band {
            self.save_band(gl, on.pool_key, grown);
            stats.blur_band_slices += 1;
        }
        let scissor = slice
            .drawn()
            .and_then(|r| rect_to_gl_scissor(r, out_w, out_h, false));
        if slice.damage.is_some() && scissor.is_none() {
            return false;
        }
        self.begin_scene(gl, frame, on, scissor);

        // Optional aspect-fill desktop wallpaper rendered in linear F16 space.
        if let Some(wp) = on.wallpaper {
            self.draw_wallpaper(gl, wp, 1.0, on.primaries, out_w, out_h);
        }
        for pass in &frame.graph.passes {
            match &pass.kind {
                PassKind::DirectScanout { buffer, .. } => {
                    stats.direct_scanout = true;
                    if let Some(tex) = on.textures.get(&buffer.id) {
                        let opaque = tex.opaque || buffer.opaque;
                        self.draw_scanout_window(gl, frame.graph, tex, opaque, on.size);
                    }
                }
                PassKind::MipmapDownscale { .. }
                | PassKind::OffscreenGroup { .. }
                | PassKind::BackdropBlur { .. } => {}
                PassKind::LiquidGlass { .. } => {
                    stats.liquid_glass_passes += usize::from(slice.counts);
                }
                PassKind::MainComposite { ops } => {
                    self.draw_ops(gl, frame, on, ops, slice, scissor, stats);
                }
            }
        }
        if let Some(rect) = cursor {
            self.draw_cursor(gl, frame, on, rect);
        }
        if let Some((inner, grown)) = slice.band {
            self.restore_band(gl, on.pool_key, inner, grown);
        }
        true
    }

    /// Bind the scene's target and clear what `scissor` leaves of it.
    fn begin_scene(
        &self,
        gl: &CachedGl<'_>,
        frame: &GlesFrame<'_>,
        on: &Canvas<'_>,
        scissor: Option<Scissor>,
    ) {
        let background_covers = on.wallpaper.is_none()
            && starts_with_a_background(frame.graph, on.origin, on.scale, on.size);
        unsafe {
            gl.Disable(ffi::DEPTH_TEST);
            gl.Disable(ffi::CULL_FACE);
            gl.BindFramebuffer(
                ffi::FRAMEBUFFER,
                self.output_pools[&on.pool_key].scene_fbo.fbo,
            );
            gl.Viewport(0, 0, on.size.0, on.size.1);
            apply_scissor(gl, scissor);
            // Under a background of one opaque colour on every pixel, a clear shows nowhere; on
            // Intel's Xe2 it also makes the draw that follows dearer.
            if !background_covers {
                let clear = on.color(frame.clear_color);
                gl.ClearColor(clear.r, clear.g, clear.b, clear.a);
                gl.Clear(ffi::COLOR_BUFFER_BIT);
            }
            gl.Enable(ffi::BLEND);
            gl.BlendFunc(ffi::ONE, ffi::ONE_MINUS_SRC_ALPHA);
            gl.BindVertexArray(self.vao);
        }
    }

    /// Draw the one window that covers the output, when no plane took it.
    fn draw_scanout_window(
        &mut self,
        gl: &CachedGl<'_>,
        graph: &RenderGraph,
        tex: &ImportedTexture,
        opaque: bool,
        (out_w, out_h): (i32, i32),
    ) {
        let size = (out_w as f32, out_h as f32);
        let xform = self
            .space
            .surface_transform(&graph.output_color, RenderingIntent::Perceptual);
        self.draw_surface(
            gl,
            Mat4::IDENTITY,
            size,
            tex,
            opaque,
            None,
            1.0,
            QuadShape::whole(size, None),
            None,
            false,
            &xform,
            out_w,
            out_h,
        );
    }

    /// Draw the operations of the main pass that `slice` shows, in their order.
    #[allow(clippy::too_many_arguments)]
    fn draw_ops(
        &mut self,
        gl: &CachedGl<'_>,
        frame: &GlesFrame<'_>,
        on: &Canvas<'_>,
        ops: &[DrawOp],
        slice: &Slice,
        scissor: Option<Scissor>,
        stats: &mut FrameStats,
    ) {
        let (out_w, out_h) = on.size;
        if slice.counts {
            stats.draw_op_count += ops.len();
        }
        // A scene clip_rect, snapped to whole physical pixels, narrows the slice's scissor for the
        // ops under it.
        let mut clip_box: Option<Rect> = None;
        let mut op_scissor = scissor;
        for (index, op) in ops.iter().enumerate() {
            if let DrawOp::Clip { rect } = op {
                clip_box = rect.map(|r| snap_to_pixels(on.in_pixels(r)));
                op_scissor = clipped_scissor(slice.drawn(), clip_box, out_w, out_h);
                apply_scissor(gl, op_scissor);
                continue;
            }
            let shown_in = |part: Rect| {
                op_physical_bounds(op, on.origin.0, on.origin.1, on.scale)
                    .is_none_or(|bounds| bounds.expand(2.0).intersects(part))
            };
            if clip_box.is_some_and(|clip| !shown_in(clip)) {
                continue;
            }
            if let DrawOp::XrayBlur { blur } = op {
                let below = &ops[..index];
                let key = XrayKey {
                    blur: *blur,
                    below: below.to_vec(),
                    output_rect: on.shows,
                    scale: on.scale,
                    clear_color: frame.clear_color,
                    wallpaper: on.wallpaper_id(),
                };
                let ran = self.update_xray(gl, on.pool_key, key, on.has_all_textures(below));
                if slice.counts {
                    stats.blur_passes += usize::from(ran);
                }
                if op_scissor.is_some() {
                    apply_scissor(gl, op_scissor);
                }
                continue;
            }
            if slice.counts {
                on.count(op, stats);
            }
            // Skip ops whose physical footprint does not intersect this scissor slice.
            if slice.drawn().is_some_and(|slice| !shown_in(slice)) {
                continue;
            }
            self.draw_op(gl, on, op, op_scissor, clip_box, stats);
        }
        if clip_box.is_some() {
            apply_scissor(gl, scissor);
        }
    }

    /// The pointer, when the KMS cursor plane is unavailable or disabled.
    fn draw_cursor(
        &mut self,
        gl: &CachedGl<'_>,
        frame: &GlesFrame<'_>,
        on: &Canvas<'_>,
        rect: Rect,
    ) {
        let CursorPlanePlan::SoftwareComposite { buffer, .. } = frame.graph.kms_plan.cursor else {
            return;
        };
        let (out_w, out_h) = on.size;
        let at = Mat4::translation(rect.x, rect.y, 0.0);
        let cursor_tex = buffer
            .and_then(|b| on.textures.get(&b.id))
            .or(frame.software_cursor_texture);
        if let Some(tex) = cursor_tex {
            let xform = SurfaceColorTransform::new(
                &ColorDescription::srgb(),
                on.primaries,
                RenderingIntent::Perceptual,
            );
            self.draw_surface(
                gl,
                at,
                (rect.w, rect.h),
                tex,
                false,
                None,
                1.0,
                QuadShape::whole((rect.w, rect.h), None),
                None,
                false,
                &xform,
                out_w,
                out_h,
            );
        } else {
            let size = ((14.0 * on.scale).max(6.0), (20.0 * on.scale).max(8.0));
            self.draw_solid_squircle(
                gl,
                at,
                size,
                LinearRgba::new(0.95, 0.96, 1.0, 0.92),
                1.0,
                None,
                0.0,
                Outline::default(),
                out_w,
                out_h,
            );
        }
    }

    /// The last pass: the linear scene in the output's encoding (OETF, BT.2408, dithering) into
    /// the framebuffer `onto`, as far as that one is behind.
    fn present(
        &mut self,
        gl: &CachedGl<'_>,
        frame: &GlesFrame<'_>,
        pool_key: OutputPoolKey,
        damage: &SceneDamage,
        onto: GLuint,
    ) {
        let (graph, (out_w, out_h)) = (frame.graph, frame.size);
        let pool = self.output_pools.get(&pool_key).expect("pool");
        let present_damage =
            pool.damage_history
                .present_damage(&damage.rects, frame.buffer_age, damage.full);
        let present_full = match &present_damage {
            None => true,
            Some(rects) => damage_covers_full_output(rects, out_w, out_h),
        };
        let scene_tex = pool.scene_fbo.tex;
        let xform = graph.output_transform(compute_scene_peak_ref(graph));
        let ramp_size = self.bind_ramp(gl, graph.ramp());
        let quant_steps = if matches!(xform.dst_transfer, TransferFunction::ExtendedLinear) {
            0.0
        } else if frame.is_10bit_target {
            1023.0
        } else {
            255.0
        };
        let gamut_cols = xform.gamut_matrix.to_cols_array();
        let prog = &self.present_prog;

        unsafe {
            gl.BindFramebuffer(ffi::FRAMEBUFFER, onto);
            gl.Viewport(0, 0, out_w, out_h);
            gl.Disable(ffi::BLEND);
            gl.UseProgram(prog.id);
            gl.ActiveTexture(ffi::TEXTURE0);
            gl.BindTexture(ffi::TEXTURE_2D, scene_tex);
            gl.Uniform1i(prog.u_scene_tex, 0);
            gl.Uniform1i(prog.u_flip_y, i32::from(frame.flip_y_on_present));
            gl.Uniform1i(prog.u_dst_tf, xform.dst_transfer.shader_code() as GLint);
            gl.Uniform1f(prog.u_power_exp, xform.dst_transfer.power_exponent());
            gl.Uniform1i(prog.u_is_sdr, i32::from(xform.is_sdr));
            gl.Uniform1f(prog.u_src_peak_ref, xform.src_peak_ref);
            gl.Uniform1f(prog.u_dst_peak_ref, xform.dst_peak_ref);
            gl.Uniform1f(prog.u_encode_scale, xform.encode_scale);
            gl.UniformMatrix3fv(prog.u_gamut_mat, 1, ffi::FALSE, gamut_cols.as_ptr());
            gl.Uniform1i(prog.u_display_curve, i32::from(xform.display_curve));
            gl.Uniform1i(prog.u_ramp_size, ramp_size);
            gl.Uniform1i(prog.u_ramp_tex, 1);
            gl.Uniform1f(prog.u_quant_steps, quant_steps);
            gl.BindVertexArray(self.vao);

            if present_full {
                gl.Disable(ffi::SCISSOR_TEST);
                gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
            } else if let Some(rects) = &present_damage {
                gl.Enable(ffi::SCISSOR_TEST);
                for &r in rects {
                    if let Some((sx, sy, sw, sh)) =
                        rect_to_gl_scissor(r, out_w, out_h, frame.flip_y_on_present)
                    {
                        gl.Scissor(sx, sy, sw, sh);
                        gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
                    }
                }
                gl.Disable(ffi::SCISSOR_TEST);
            }
        }
    }

    /// Update per-output pool metadata and buffer-age damage history.
    fn remember_frame(
        &mut self,
        frame: &GlesFrame<'_>,
        on: &Canvas<'_>,
        space: (ColorPrimaries, bool),
        damage: SceneDamage,
    ) {
        let pool = self.output_pools.get_mut(&on.pool_key).expect("pool");
        pool.scene_valid = true;
        pool.last_clear_color = Some(frame.clear_color);
        pool.last_wallpaper_tex = on.wallpaper_id();
        pool.last_space = Some(space);
        pool.last_direct_scanout = frame.graph.direct_scanout;
        pool.prev_sw_cursor_rect = damage.cursor;
        pool.damage_history.push(if damage.full {
            vec![whole(frame.size)]
        } else {
            damage.rects
        });
    }
}

impl Slice {
    /// What is drawn for it: grown when something in it reads beyond it.
    fn drawn(&self) -> Option<Rect> {
        self.band.map(|(_, grown)| grown).or(self.damage)
    }
}

/// Whether a window of the graph shows the blurred desktop under all windows.
fn needs_xray(graph: &RenderGraph) -> bool {
    graph
        .passes
        .iter()
        .any(|p| matches!(p.kind, PassKind::BackdropBlur { xray: true, .. }))
}

/// An output of `size` pixels, from its own top left.
fn whole((out_w, out_h): (i32, i32)) -> Rect {
    Rect::new(0.0, 0.0, out_w as f32, out_h as f32)
}

/// Read the presented picture as RGBA8, top row first (for golden frames & screenshots).
fn read_back(gl: &CachedGl<'_>, (out_w, out_h): (i32, i32), out_buf: &mut Vec<u8>) {
    let row_bytes = (out_w as usize) * 4;
    let total_bytes = row_bytes * (out_h as usize);
    let mut bottom_up = vec![0u8; total_bytes];
    unsafe {
        gl.Finish();
        gl.PixelStorei(ffi::PACK_ALIGNMENT, 1);
        gl.ReadPixels(
            0,
            0,
            out_w,
            out_h,
            ffi::RGBA,
            ffi::UNSIGNED_BYTE,
            bottom_up.as_mut_ptr().cast(),
        );
    }
    out_buf.clear();
    out_buf.resize(total_bytes, 0);
    for y in 0..(out_h as usize) {
        let src_row = (out_h as usize - 1 - y) * row_bytes;
        let dst_row = y * row_bytes;
        out_buf[dst_row..dst_row + row_bytes]
            .copy_from_slice(&bottom_up[src_row..src_row + row_bytes]);
    }
}

/// Whether the first thing the frame draws is one opaque colour on every pixel, as the desktop's
/// own background is: then nothing of a clear under it would show.
fn starts_with_a_background(
    graph: &RenderGraph,
    origin: (f32, f32),
    scale: f32,
    (out_w, out_h): (i32, i32),
) -> bool {
    let first = graph.passes.iter().find_map(|pass| match &pass.kind {
        PassKind::MainComposite { ops } => Some(ops.first()),
        _ => None,
    });
    let Some(Some(DrawOp::SolidRect {
        rect,
        world_transform,
        color,
        opacity,
        clip: None,
        ..
    })) = first
    else {
        return false;
    };
    let at = Mat4::translation(
        (rect.x - origin.0) * scale,
        (rect.y - origin.1) * scale,
        0.0,
    );
    world_transform.is_pure_2d_translation()
        && *opacity >= 1.0
        && color.a >= 1.0
        && covers_output(at, (rect.w * scale, rect.h * scale), out_w, out_h)
}

/// Whether a quad of `size` pixels drawn with `transform` covers every pixel of an output of
/// `out_w` x `out_h`. At a fractional scale its edge may round to just inside the last one.
pub(super) fn covers_output(transform: Mat4, size: (f32, f32), out_w: i32, out_h: i32) -> bool {
    let at = transform.cols[3];
    let r = Rect::new(at[0], at[1], size.0, size.1).expand(1e-3);
    transform.is_pure_2d_translation()
        && r.x <= 0.0
        && r.y <= 0.0
        && r.right() >= out_w as f32
        && r.bottom() >= out_h as f32
}

fn apply_scissor(gl: &CachedGl<'_>, scissor: Option<Scissor>) {
    // SAFETY: called with the scene FBO's GL context current.
    unsafe {
        if let Some((sx, sy, sw, sh)) = scissor {
            gl.Enable(ffi::SCISSOR_TEST);
            gl.Scissor(sx, sy, sw, sh);
        } else {
            gl.Disable(ffi::SCISSOR_TEST);
        }
    }
}

/// The time since `lap`, which then starts again now.
pub(super) fn lap_time(lap: &mut Instant) -> Duration {
    let now = Instant::now();
    let took = now - *lap;
    *lap = now;
    took
}
