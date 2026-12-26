//! One frame: the passes of a render graph in their order, and which program draws each operation.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use poise_math::{
    ColorDescription, ColorPrimaries, LinearRgba, Mat3, Mat4, Rect, RenderingIntent, Squircle,
    SurfaceColorTransform, TransferFunction, gamut_conversion_matrix,
};
use poise_scene::HeavySides;
use poise_types::FontFamily;
use smithay::backend::renderer::Texture;
use smithay::backend::renderer::gles::ffi;
use smithay::backend::renderer::gles::ffi::types::{GLint, GLuint};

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
use crate::edge_fill::edge_fill_texel;
use crate::geometry::{
    Outline, QuadShape, clipped_scissor, compute_scene_peak_ref, op_physical_bounds,
    quad_local_units, quad_transform, rect_to_gl_scissor, shown_size, snap_to_pixels,
    texture_quad_transform, whole_shown,
};
use crate::graph::{CursorPlanePlan, DrawOp, PassId, PassKind, RenderGraph, SceneSpace};
use crate::targets::RELEASE_AFTER;

impl GlesRenderBackend {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn execute_in_gl(
        &mut self,
        gl: &CachedGl<'_>,
        out_w: i32,
        out_h: i32,
        scale: f32,
        flip_y_on_present: bool,
        clear_color: LinearRgba,
        graph: &RenderGraph,
        textures: &HashMap<u64, ImportedTexture>,
        software_cursor_texture: Option<&ImportedTexture>,
        stats: &mut FrameStats,
        readback_out: Option<&mut Vec<u8>>,
        buffer_age: u8,
        is_10bit_target: bool,
    ) -> Result<(), RenderError> {
        let saved = unsafe { SavedGlState::capture(gl) };
        let origin_x = graph.output_rect.x;
        let origin_y = graph.output_rect.y;
        let wallpaper_tex = self.wallpaper_texture.clone();
        let wallpaper_gl_id = wallpaper_tex.as_ref().map(|t| t.texture.tex_id());
        let mut lap = Instant::now();

        let result = (|| -> Result<(), RenderError> {
            if self.pipeline.is_none() {
                // New programs: what the cache knew belonged to the last pipeline's.
                self.gl_cache.forget_all();
                self.pipeline = Some(GlesPipeline::init(gl)?);
            }
            let pipe = self.pipeline.as_mut().expect("pipeline initialized");
            pipe.frame_seq = pipe.frame_seq.saturating_add(1);
            let frame_seq = pipe.frame_seq;

            let now = self.fixed_now.unwrap_or_else(Instant::now);
            let needs_float = graph.needs_float_scene();
            let scene_format = pipe.scene_formats.choose(
                graph,
                needs_float,
                (out_w, out_h),
                now,
                self.scene_format,
            );
            pipe.space = graph.scene_space();
            pipe.scene_format = scene_format;
            let half_frost = self.half_frost;
            let pool_key =
                OutputPoolKey::from_output(graph.output_rect, out_w, out_h, scene_format);
            pipe.now = now;
            pipe.ensure_output_pool(gl, pool_key, frame_seq, now)?;

            let working_prim = pipe.space.primaries;
            let space = (working_prim, pipe.space.display_curve && needs_float);
            let srgb_to_working =
                gamut_conversion_matrix(&ColorPrimaries::SRGB, &working_prim, true);
            let scene_peak_ref = compute_scene_peak_ref(graph);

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
            let needs_xray = graph
                .passes
                .iter()
                .any(|p| matches!(p.kind, PassKind::BackdropBlur { xray: true, .. }));
            {
                if needs_blur {
                    let need = backdrop_need(graph, origin_x, origin_y, scale, (out_w, out_h))
                        .unwrap_or((out_w, out_h));
                    let missed = pipe.blur_need_missed.take();
                    let need = (need.0.max(missed.0), need.1.max(missed.1));
                    let pool = pipe.output_pools.get_mut(&pool_key).expect("pool");
                    pool.ensure_blur_fbos(gl, needs_wide_frost, half_frost, need, now)?;
                }
                let pool = pipe.output_pools.get_mut(&pool_key).expect("pool");
                if needs_xray {
                    pool.ensure_xray_fbo(gl, now)?;
                }
            }
            // After this frame has marked what it needs, so nothing it uses is freed and made
            // again.
            pipe.release_idle(gl, Some(pool_key), now, RELEASE_AFTER);
            stats.cpu.setup = lap_time(&mut lap);

            // ── Pre-passes: Lanczos-2 MipmapDownscale & OffscreenGroup ──
            let mut offscreen_group_slots: HashMap<PassId, usize> = HashMap::new();
            let mut next_group_slot = 0usize;
            pipe.make_copies(gl, graph, textures, &working_prim, stats);
            for pass in &graph.passes {
                match &pass.kind {
                    PassKind::MipmapDownscale { .. } => {
                        stats.mipmap_passes += 1;
                    }
                    PassKind::OffscreenGroup { bounds, ops, .. } => {
                        stats.offscreen_group_passes += 1;
                        if !bounds.is_empty() {
                            // Where and how large its composite quad snaps to, so it is drawn
                            // 1:1. Its pixel (0, 0) is that output pixel: the group's contents
                            // snap exactly as they would straight on the output, so a window
                            // looks the same with a subsurface as without (a fractional origin
                            // snapped them differently, and a buffer a pixel wider than its
                            // quad went from squeezed to cropped when Chrome's dropdown came).
                            let (gx, gw) =
                                crate::graph::snap_span(bounds.x - origin_x, bounds.w, scale);
                            let (gy, gh) =
                                crate::graph::snap_span(bounds.y - origin_y, bounds.h, scale);
                            let group_origin_x = origin_x + gx / scale;
                            let group_origin_y = origin_y + gy / scale;
                            let gw = gw.max(1.0) as i32;
                            let gh = gh.max(1.0) as i32;
                            let slot = next_group_slot;
                            next_group_slot += 1;
                            pipe.ensure_offscreen_group_fbo(gl, slot, gw, gh, now)?;
                            let group_fbo_id = pipe.offscreen_group_fbos[slot].fbo;
                            unsafe {
                                gl.Disable(ffi::SCISSOR_TEST);
                                gl.Disable(ffi::DEPTH_TEST);
                                gl.Disable(ffi::CULL_FACE);
                                gl.BindFramebuffer(ffi::FRAMEBUFFER, group_fbo_id);
                                gl.Viewport(0, 0, gw, gh);
                                gl.ClearColor(0.0, 0.0, 0.0, 0.0);
                                gl.Clear(ffi::COLOR_BUFFER_BIT);
                                gl.Enable(ffi::BLEND);
                                gl.BlendFunc(ffi::ONE, ffi::ONE_MINUS_SRC_ALPHA);
                                gl.BindVertexArray(pipe.vao);
                            }
                            for op in ops {
                                pipe.execute_op(
                                    gl,
                                    pool_key,
                                    op,
                                    textures,
                                    &offscreen_group_slots,
                                    group_origin_x,
                                    group_origin_y,
                                    scale,
                                    None,
                                    *bounds,
                                    gw,
                                    gh,
                                    &working_prim,
                                    &srgb_to_working,
                                    None,
                                    None,
                                    stats,
                                );
                            }
                            offscreen_group_slots.insert(pass.id, slot);
                        }
                    }
                    PassKind::DirectScanout { .. }
                    | PassKind::BackdropBlur { .. }
                    | PassKind::LiquidGlass { .. }
                    | PassKind::MainComposite { .. } => {}
                }
            }

            stats.cpu.prepasses = lap_time(&mut lap);

            // ── Compute partial-damage scissor rects & check scene validity ──
            let full_phys = Rect::new(0.0, 0.0, out_w as f32, out_h as f32);
            let cur_sw_cursor_rect = match graph.kms_plan.cursor {
                CursorPlanePlan::SoftwareComposite {
                    logical_x,
                    logical_y,
                    width,
                    height,
                    ..
                } => Some(Rect::new(
                    (logical_x - origin_x) * scale,
                    (logical_y - origin_y) * scale,
                    width.max(1) as f32,
                    height.max(1) as f32,
                )),
                CursorPlanePlan::Hidden | CursorPlanePlan::HardwarePlane { .. } => None,
            };

            let mut scene_damage = physical_damage_rects(
                &graph.expanded_damage,
                graph.output_rect,
                scale,
                out_w,
                out_h,
            );
            let mut scene_full = {
                let pool = pipe.output_pools.get(&pool_key).expect("pool");
                let env_changed = !pool.scene_valid
                    || pool.last_clear_color != Some(clear_color)
                    || pool.last_wallpaper_tex != wallpaper_gl_id
                    || pool.last_space != Some(space)
                    || pool.last_direct_scanout != graph.direct_scanout;
                if let Some(prev_cur) = pool.prev_sw_cursor_rect
                    && let Some(c) = prev_cur.expand(2.0).intersection(full_phys)
                {
                    scene_damage.push(c);
                }
                if let Some(cur) = cur_sw_cursor_rect
                    && let Some(c) = cur.expand(2.0).intersection(full_phys)
                {
                    scene_damage.push(c);
                }
                env_changed || damage_covers_full_output(&scene_damage, out_w, out_h)
            };

            // If an XrayBlur needs to recompute (cache miss), render the full scene so XrayBlur
            // captures the entire unclipped backdrop underneath all windows.
            if !scene_full && needs_xray {
                let xray_would_miss =
                    pipe.xray_would_miss(pool_key, graph, scale, clear_color, wallpaper_gl_id);
                if xray_would_miss {
                    scene_full = true;
                }
            }

            // Pre-sample DMA-BUF dominant edge colors (32x32 scratch FBO) before entering scissor loops.
            for pass in &graph.passes {
                if let PassKind::MainComposite { ops } = &pass.kind {
                    for op in ops {
                        if let DrawOp::CrossfadeSurface {
                            old_buffer,
                            old_src_rect,
                            edge_fill_color: None,
                            edge_fill_alpha,
                            ..
                        } = op
                            && *edge_fill_alpha > 0.001
                            && let Some(tex_old) = textures.get(&old_buffer.id)
                        {
                            pipe.ensure_edge_color_cached(
                                gl,
                                pool_key,
                                old_buffer.id,
                                tex_old,
                                *old_src_rect,
                                tex_old.opaque || old_buffer.opaque,
                                out_w,
                                out_h,
                            );
                        }
                    }
                }
            }

            let clear_working =
                srgb_to_working.mul_vec3([clear_color.r, clear_color.g, clear_color.b]);
            let clear_rgb = [
                clear_working[0].max(0.0),
                clear_working[1].max(0.0),
                clear_working[2].max(0.0),
            ];

            let scissor_slices: Vec<Option<Rect>> = if scene_full {
                vec![None]
            } else if scene_damage.is_empty() {
                Vec::new()
            } else {
                stats.partial_damage_active = true;
                scene_damage.iter().copied().map(Some).collect()
            };

            // A blur or glass in a partial frame reads the scene beyond the slice it draws, where
            // the scene still holds the finished last frame (that glass included). Such a slice is
            // drawn grown by the reach of what reads it, so the reads see a fresh backdrop, and the
            // pixels between the slice and the grown rectangle are put back afterwards.
            let backdrop_reads = if scene_full {
                Vec::new()
            } else {
                partial_backdrop_reads(graph, origin_x, origin_y, scale)
            };
            let bands: Vec<Option<(Rect, Rect)>> = scissor_slices
                .iter()
                .map(|s| s.and_then(|s| blur_band(s, &backdrop_reads, out_w, out_h)))
                .collect();
            let band_need = bands.iter().flatten().fold((0, 0), |n, (_, grown)| {
                (
                    n.0.max(grown.w.ceil() as i32),
                    n.1.max(grown.h.ceil() as i32),
                )
            });
            if band_need != (0, 0) {
                pipe.output_pools
                    .get_mut(&pool_key)
                    .expect("pool")
                    .ensure_band_save_fbo(gl, band_need, now)?;
            }

            // Count pass/op stats once per frame (independent of scissor slice count).
            let mut counted_main_ops = false;
            let background_covers = wallpaper_tex.is_none()
                && starts_with_a_background(graph, (origin_x, origin_y), scale, out_w, out_h);
            for (damage_slice, band) in scissor_slices.iter().zip(bands) {
                let slice = &band.map(|(_, grown)| grown).or(*damage_slice);
                if let Some((_, grown)) = band {
                    pipe.save_band(gl, pool_key, grown);
                    stats.blur_band_slices += 1;
                }
                let scene_fbo_id = pipe.output_pools[&pool_key].scene_fbo.fbo;
                let active_scissor = slice.and_then(|r| rect_to_gl_scissor(r, out_w, out_h, false));
                if slice.is_some() && active_scissor.is_none() {
                    continue;
                }

                unsafe {
                    gl.Disable(ffi::DEPTH_TEST);
                    gl.Disable(ffi::CULL_FACE);
                    gl.BindFramebuffer(ffi::FRAMEBUFFER, scene_fbo_id);
                    gl.Viewport(0, 0, out_w, out_h);
                    if let Some((sx, sy, sw, sh)) = active_scissor {
                        gl.Enable(ffi::SCISSOR_TEST);
                        gl.Scissor(sx, sy, sw, sh);
                    } else {
                        gl.Disable(ffi::SCISSOR_TEST);
                    }
                    // Under a background of one opaque colour on every pixel, a clear shows
                    // nowhere; on Intel's Xe2 it also makes the draw that follows dearer.
                    if !background_covers {
                        gl.ClearColor(clear_rgb[0], clear_rgb[1], clear_rgb[2], clear_color.a);
                        gl.Clear(ffi::COLOR_BUFFER_BIT);
                    }
                    gl.Enable(ffi::BLEND);
                    gl.BlendFunc(ffi::ONE, ffi::ONE_MINUS_SRC_ALPHA);
                    gl.BindVertexArray(pipe.vao);
                }

                // Optional aspect-fill desktop wallpaper rendered in linear F16 space.
                if let Some(wp) = wallpaper_tex.as_ref() {
                    pipe.draw_wallpaper(gl, wp, 1.0, &working_prim, out_w, out_h);
                }

                for pass in &graph.passes {
                    match &pass.kind {
                        PassKind::DirectScanout { buffer, .. } => {
                            stats.direct_scanout = true;
                            if let Some(tex) = textures.get(&buffer.id) {
                                let xform = pipe.space.surface_transform(
                                    &graph.output_color,
                                    RenderingIntent::Perceptual,
                                );
                                pipe.draw_surface(
                                    gl,
                                    Mat4::IDENTITY,
                                    (out_w as f32, out_h as f32),
                                    tex,
                                    tex.opaque || buffer.opaque,
                                    None,
                                    1.0,
                                    QuadShape::whole((out_w as f32, out_h as f32), None),
                                    None,
                                    false,
                                    &xform,
                                    out_w,
                                    out_h,
                                );
                            }
                        }
                        PassKind::MipmapDownscale { .. }
                        | PassKind::OffscreenGroup { .. }
                        | PassKind::BackdropBlur { .. } => {}
                        PassKind::LiquidGlass { .. } => {
                            if !counted_main_ops {
                                stats.liquid_glass_passes += 1;
                            }
                        }
                        PassKind::MainComposite { ops } => {
                            if !counted_main_ops {
                                stats.draw_op_count += ops.len();
                            }
                            // A scene clip_rect, snapped to whole physical pixels, narrows the
                            // slice's scissor for the ops under it.
                            let mut clip_box: Option<Rect> = None;
                            let mut op_scissor = active_scissor;
                            for (index, op) in ops.iter().enumerate() {
                                if let DrawOp::Clip { rect } = op {
                                    clip_box = rect.map(|r| {
                                        snap_to_pixels(Rect::new(
                                            (r.x - origin_x) * scale,
                                            (r.y - origin_y) * scale,
                                            r.w * scale,
                                            r.h * scale,
                                        ))
                                    });
                                    op_scissor = clipped_scissor(*slice, clip_box, out_w, out_h);
                                    apply_scissor(gl, op_scissor);
                                    continue;
                                }
                                if let Some(cb) = clip_box
                                    && let Some(op_phys) =
                                        op_physical_bounds(op, origin_x, origin_y, scale)
                                    && !op_phys.expand(2.0).intersects(cb)
                                {
                                    continue;
                                }
                                if let DrawOp::XrayBlur { blur } = op {
                                    let below = &ops[..index];
                                    let complete = below.iter().all(|op| match op {
                                        DrawOp::Surface { buffer, .. } => {
                                            textures.contains_key(&buffer.id)
                                        }
                                        DrawOp::CrossfadeSurface {
                                            old_buffer,
                                            new_buffer,
                                            ..
                                        } => {
                                            textures.contains_key(&old_buffer.id)
                                                && textures.contains_key(&new_buffer.id)
                                        }
                                        _ => true,
                                    });
                                    let key = XrayKey {
                                        blur: *blur,
                                        below: below.to_vec(),
                                        output_rect: graph.output_rect,
                                        scale,
                                        clear_color,
                                        wallpaper: wallpaper_gl_id,
                                    };
                                    let ran = pipe.update_xray(gl, pool_key, key, complete);
                                    if !counted_main_ops {
                                        stats.blur_passes += usize::from(ran);
                                    }
                                    if op_scissor.is_some() {
                                        apply_scissor(gl, op_scissor);
                                    }
                                    continue;
                                }
                                if !counted_main_ops
                                    && matches!(op, DrawOp::BackdropBlurOverlay { xray: false, .. })
                                {
                                    stats.blur_passes += 1;
                                }
                                if !counted_main_ops
                                    && let DrawOp::Surface {
                                        buffer,
                                        world_bounds,
                                        opacity,
                                        ..
                                    } = op
                                    && !world_bounds.is_empty()
                                    && *opacity > 0.001
                                    && !textures.contains_key(&buffer.id)
                                {
                                    stats.missing_textures += 1;
                                }

                                // Skip ops whose physical footprint does not intersect this scissor slice.
                                if let Some(slice_rect) = *slice
                                    && let Some(op_phys) =
                                        op_physical_bounds(op, origin_x, origin_y, scale)
                                    && !op_phys.expand(2.0).intersects(slice_rect)
                                {
                                    continue;
                                }

                                pipe.execute_op(
                                    gl,
                                    pool_key,
                                    op,
                                    textures,
                                    &offscreen_group_slots,
                                    origin_x,
                                    origin_y,
                                    scale,
                                    wallpaper_tex.as_ref(),
                                    graph.output_rect,
                                    out_w,
                                    out_h,
                                    &working_prim,
                                    &srgb_to_working,
                                    op_scissor,
                                    clip_box,
                                    stats,
                                );
                            }
                            if clip_box.is_some() {
                                apply_scissor(gl, active_scissor);
                            }
                        }
                    }
                }
                counted_main_ops = true;

                // Software cursor fallback when KMS hardware cursor plane is unavailable/disabled.
                if let Some(cursor_rect) = cur_sw_cursor_rect
                    && let CursorPlanePlan::SoftwareComposite { buffer, .. } = graph.kms_plan.cursor
                {
                    let cursor_tex = buffer
                        .and_then(|b| textures.get(&b.id))
                        .or(software_cursor_texture);
                    if let Some(tex) = cursor_tex {
                        let xform = SurfaceColorTransform::new(
                            &ColorDescription::srgb(),
                            &working_prim,
                            RenderingIntent::Perceptual,
                        );
                        pipe.draw_surface(
                            gl,
                            Mat4::translation(cursor_rect.x, cursor_rect.y, 0.0),
                            (cursor_rect.w, cursor_rect.h),
                            tex,
                            false,
                            None,
                            1.0,
                            QuadShape::whole((cursor_rect.w, cursor_rect.h), None),
                            None,
                            false,
                            &xform,
                            out_w,
                            out_h,
                        );
                    } else {
                        let fallback_w = (14.0 * scale).max(6.0);
                        let fallback_h = (20.0 * scale).max(8.0);
                        pipe.draw_solid_squircle(
                            gl,
                            Mat4::translation(cursor_rect.x, cursor_rect.y, 0.0),
                            (fallback_w, fallback_h),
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
                if let Some((inner, grown)) = band {
                    pipe.restore_band(gl, pool_key, inner, grown);
                }
            }

            stats.cpu.passes = lap_time(&mut lap);

            // ── Final pass: Linear F16 scene -> output OETF + BT.2408 + IGN dithering ──
            let present_damage = {
                let pool = pipe.output_pools.get(&pool_key).expect("pool");
                pool.damage_history
                    .present_damage(&scene_damage, buffer_age, scene_full)
            };
            let present_full = match &present_damage {
                None => true,
                Some(rects) => damage_covers_full_output(rects, out_w, out_h),
            };
            let scene_tex = pipe.output_pools[&pool_key].scene_fbo.tex;
            let output_xform = graph.output_transform(scene_peak_ref);
            let ramp_size = pipe.bind_ramp(gl, graph.ramp());
            let quant_steps =
                if matches!(output_xform.dst_transfer, TransferFunction::ExtendedLinear) {
                    0.0
                } else if is_10bit_target {
                    1023.0
                } else {
                    255.0
                };
            let gamut_cols = output_xform.gamut_matrix.to_cols_array();

            unsafe {
                gl.BindFramebuffer(ffi::FRAMEBUFFER, saved.framebuffer as GLuint);
                gl.Viewport(0, 0, out_w, out_h);
                gl.Disable(ffi::BLEND);
                gl.UseProgram(pipe.present_prog.id);
                gl.ActiveTexture(ffi::TEXTURE0);
                gl.BindTexture(ffi::TEXTURE_2D, scene_tex);
                gl.Uniform1i(pipe.present_prog.u_scene_tex, 0);
                gl.Uniform1i(pipe.present_prog.u_flip_y, i32::from(flip_y_on_present));
                gl.Uniform1i(
                    pipe.present_prog.u_dst_tf,
                    output_xform.dst_transfer.shader_code() as GLint,
                );
                gl.Uniform1f(
                    pipe.present_prog.u_power_exp,
                    output_xform.dst_transfer.power_exponent(),
                );
                gl.Uniform1i(pipe.present_prog.u_is_sdr, i32::from(output_xform.is_sdr));
                gl.Uniform1f(pipe.present_prog.u_src_peak_ref, output_xform.src_peak_ref);
                gl.Uniform1f(pipe.present_prog.u_dst_peak_ref, output_xform.dst_peak_ref);
                gl.Uniform1f(pipe.present_prog.u_encode_scale, output_xform.encode_scale);
                gl.UniformMatrix3fv(
                    pipe.present_prog.u_gamut_mat,
                    1,
                    ffi::FALSE,
                    gamut_cols.as_ptr(),
                );
                gl.Uniform1i(
                    pipe.present_prog.u_display_curve,
                    i32::from(output_xform.display_curve),
                );
                gl.Uniform1i(pipe.present_prog.u_ramp_size, ramp_size);
                gl.Uniform1i(pipe.present_prog.u_ramp_tex, 1);
                gl.Uniform1f(pipe.present_prog.u_quant_steps, quant_steps);
                gl.BindVertexArray(pipe.vao);

                if present_full {
                    gl.Disable(ffi::SCISSOR_TEST);
                    gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
                } else if let Some(rects) = &present_damage {
                    gl.Enable(ffi::SCISSOR_TEST);
                    for &r in rects {
                        if let Some((sx, sy, sw, sh)) =
                            rect_to_gl_scissor(r, out_w, out_h, flip_y_on_present)
                        {
                            gl.Scissor(sx, sy, sw, sh);
                            gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
                        }
                    }
                    gl.Disable(ffi::SCISSOR_TEST);
                }
            }

            // Update per-output pool metadata and buffer-age damage history.
            {
                let pool = pipe.output_pools.get_mut(&pool_key).expect("pool");
                pool.scene_valid = true;
                pool.last_clear_color = Some(clear_color);
                pool.last_wallpaper_tex = wallpaper_gl_id;
                pool.last_space = Some(space);
                pool.last_direct_scanout = graph.direct_scanout;
                pool.prev_sw_cursor_rect = cur_sw_cursor_rect;
                pool.damage_history.push(if scene_full {
                    vec![full_phys]
                } else {
                    scene_damage
                });
            }

            // Optional direct top-down RGBA8 readback (for golden frames & screenshots).
            if let Some(out_buf) = readback_out {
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
            stats.cpu.present = lap_time(&mut lap);

            Ok(())
        })();

        #[cfg(debug_assertions)]
        unsafe {
            gl.verify();
        }
        unsafe { saved.restore(gl) };
        result
    }
}

impl GlesPipeline {
    #[allow(clippy::too_many_arguments)]
    fn execute_op(
        &mut self,
        gl: &CachedGl<'_>,
        pool_key: OutputPoolKey,
        op: &DrawOp,
        textures: &HashMap<u64, ImportedTexture>,
        offscreen_group_slots: &HashMap<PassId, usize>,
        origin_x: f32,
        origin_y: f32,
        scale: f32,
        wallpaper: Option<&ImportedTexture>,
        output_rect: Rect,
        out_w: i32,
        out_h: i32,
        working_prim: &ColorPrimaries,
        srgb_to_working: &Mat3,
        active_scissor: Option<(GLint, GLint, GLint, GLint)>,
        sample_box: Option<Rect>,
        stats: &mut FrameStats,
    ) {
        let to_phys = |r: Rect| -> Rect {
            Rect::new(
                (r.x - origin_x) * scale,
                (r.y - origin_y) * scale,
                r.w * scale,
                r.h * scale,
            )
        };
        let scale_clip = |clip: Option<Squircle>| -> Option<Squircle> {
            clip.map(|c| Squircle::new(c.radius * scale, c.exponent))
        };
        // Clip radius and border thickness in a DrawOp are world-scaled by the scene. A quad
        // drawn through a general transform evaluates its SDF in local units, which the
        // transform scales again; undo the scene's factor there so the shape is scaled once.
        let quad_clip = |clip: Option<Squircle>, world_transform: &Mat4| -> Option<Squircle> {
            let k = quad_local_units(world_transform);
            clip.map(|c| Squircle::new(c.radius * scale * k, c.exponent))
        };
        let map_ui_color = |c: LinearRgba| -> LinearRgba {
            let m = srgb_to_working.mul_vec3([c.r, c.g, c.b]);
            LinearRgba::new(m[0].max(0.0), m[1].max(0.0), m[2].max(0.0), c.a)
        };

        match op {
            DrawOp::Wallpaper { rect, opacity } => {
                if *opacity <= 0.001 {
                    return;
                }
                if let Some(wp) = wallpaper {
                    self.draw_wallpaper(gl, wp, *opacity, working_prim, out_w, out_h);
                } else {
                    let r = to_phys(*rect);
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
                if wallpaper.is_some()
                    && clip.is_none()
                    && world_transform.is_pure_2d_translation()
                    && *opacity >= 0.99
                    && color.a >= 0.99
                    && rect.approx_eq(output_rect, 1.0)
                {
                    return;
                }
                let (xform, qsize) = quad_transform(
                    *local_rect,
                    *rect,
                    *world_transform,
                    origin_x,
                    origin_y,
                    scale,
                );
                let phys_clip = quad_clip(*clip, world_transform);
                let rim = if phys_clip.is_some_and(|c| !c.is_sharp()) {
                    0.06
                } else {
                    0.0
                };
                self.draw_solid_squircle(
                    gl,
                    xform,
                    qsize,
                    map_ui_color(*color),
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
                    color: map_ui_color(heavy.color),
                    ..heavy
                });
                let (xform, qsize) = quad_transform(
                    *local_rect,
                    *rect,
                    *world_transform,
                    origin_x,
                    origin_y,
                    scale,
                );
                let phys_clip = quad_clip(*clip, world_transform);
                self.draw_solid_squircle(
                    gl,
                    xform,
                    qsize,
                    map_ui_color(*color),
                    *opacity,
                    phys_clip,
                    *rim_highlight,
                    Outline::of(*thickness, heavy, scale, world_transform),
                    out_w,
                    out_h,
                );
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
                let (xform, qsize) = quad_transform(
                    *local_rect,
                    *rect,
                    *world_transform,
                    origin_x,
                    origin_y,
                    scale,
                );
                // Sway's `font … <size>` wins over the size of a label in the configured font. Title
                // bars are as high as that font, so it fits.
                let configured = if font.family == FontFamily::Configured {
                    self.glyph_atlas.configured_size_px()
                } else {
                    None
                };
                let phys_size = configured.unwrap_or(*font_size) * scale;
                if self.draw_text(
                    gl,
                    xform,
                    qsize,
                    text,
                    font,
                    map_ui_color(*color),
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
                let Some(&slot) = offscreen_group_slots.get(pass_id) else {
                    return;
                };
                let Some(group_fbo) = self.offscreen_group_fbos.get(slot) else {
                    return;
                };
                let (xform, qsize) = texture_quad_transform(
                    *local_rect,
                    *bounds,
                    *world_transform,
                    origin_x,
                    origin_y,
                    scale,
                );
                let phys_clip = quad_clip(Some(*clip), world_transform);
                self.draw_linear_fbo_tex(
                    gl,
                    xform,
                    qsize,
                    group_fbo.tex,
                    [0.0, 0.0, 1.0, 1.0],
                    *opacity,
                    QuadShape::whole(qsize, phys_clip),
                    out_w,
                    out_h,
                );
            }
            DrawOp::CrossfadeSurface {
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
                edge_fill_color,
                edge_fill_alpha,
                opacity,
                clip,
                srgb_blend,
                color_description,
                rendering_intent,
                ..
            } => {
                if world_bounds.w <= 0.0 || world_bounds.h <= 0.0 || *opacity <= 0.001 {
                    return;
                }
                let (xform, qsize) = texture_quad_transform(
                    *local_rect,
                    *world_bounds,
                    *world_transform,
                    origin_x,
                    origin_y,
                    scale,
                );
                let phys_clip = quad_clip(*clip, world_transform);
                let tex_old = textures.get(&old_buffer.id);
                let tex_new = textures.get(&new_buffer.id);
                let color_xform = self
                    .space
                    .surface_transform(color_description, *rendering_intent);
                let edge_fill = edge_fill_texel(
                    edge_fill_color
                        .or_else(|| self.edge_color_cache.get(&old_buffer.id).copied())
                        .unwrap_or(LinearRgba::new(0.012, 0.016, 0.025, 1.0)),
                );
                // A frame whose texture is gone stands in for itself on both sides: still 1:1,
                // never stretched over the clip.
                let old_size = (old_logical_size.0 * scale, old_logical_size.1 * scale);
                let new_size = (new_logical_size.0 * scale, new_logical_size.1 * scale);
                let pair = match (tex_old, tex_new) {
                    (Some(o), Some(n)) => Some((
                        (o, o.opaque || old_buffer.opaque, *old_src_rect, old_size),
                        (n, n.opaque || new_buffer.opaque, *new_src_rect, new_size),
                        *blend,
                    )),
                    (Some(o), None) => {
                        let side = (o, o.opaque || old_buffer.opaque, *old_src_rect, old_size);
                        Some((side, side, 0.0))
                    }
                    (None, Some(n)) => {
                        let side = (n, n.opaque || new_buffer.opaque, *new_src_rect, new_size);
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
                            edge_fill,
                            *edge_fill_alpha,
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
                            map_ui_color(LinearRgba::new(0.012, 0.016, 0.025, 1.0)),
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
            DrawOp::Surface {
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
            } => {
                if world_bounds.w <= 0.0 || world_bounds.h <= 0.0 || *opacity <= 0.001 {
                    return;
                }
                let (xform, qsize) = texture_quad_transform(
                    *local_rect,
                    *world_bounds,
                    *world_transform,
                    origin_x,
                    origin_y,
                    scale,
                );
                let phys_clip = quad_clip(*clip, world_transform);
                if let Some(tex) = textures.get(&buffer.id) {
                    // Use Lanczos-2 downscaled linear F16 pyramid when minified & mipmapped.
                    let shape = rounded.map_or_else(
                        || QuadShape::whole(qsize, phys_clip),
                        |rounded| QuadShape::cut(rounded, *local_rect, qsize),
                    );
                    let size = (tex.texture.width() as f32, tex.texture.height() as f32);
                    let shown = whole_shown(shown_size(qsize, world_transform), *src_rect, size);
                    if *mipmapped
                        && fill_key.is_none()
                        && SceneSpace::is_sdr_light(color_description)
                        && let Some(pyramid) = self.mipmap_cache.get(surface)
                        && (shown.0 < size.0 * 0.85 || shown.1 < size.1 * 0.85)
                        && let Some(lvl) = pyramid.select_level(shown.0, shown.1)
                    {
                        let uv = tex.source_uv(*src_rect);
                        self.draw_linear_fbo_tex(
                            gl, xform, qsize, lvl.tex, uv, *opacity, shape, out_w, out_h,
                        );
                        return;
                    }
                    let color_xform = self
                        .space
                        .surface_transform(color_description, *rendering_intent);
                    let src = if world_transform.is_pure_2d_translation() {
                        let full = Rect::new(
                            0.0,
                            0.0,
                            tex.texture.width() as f32,
                            tex.texture.height() as f32,
                        );
                        Some(crate::graph::snapped_src(
                            src_rect.unwrap_or(full),
                            *world_bounds,
                            scale,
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
                        src,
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
                        map_ui_color(LinearRgba::new(0.012, 0.016, 0.025, 1.0)),
                        *opacity,
                        phys_clip,
                        0.0,
                        Outline::default(),
                        out_w,
                        out_h,
                    );
                }
            }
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
                let (xform, qsize) = quad_transform(
                    *local_rect,
                    *rect,
                    *world_transform,
                    origin_x,
                    origin_y,
                    scale,
                );
                self.draw_backdrop_blur(
                    gl,
                    pool_key,
                    to_phys(*rect),
                    xform,
                    qsize,
                    blur,
                    *xray,
                    *opacity,
                    quad_clip(*clip, world_transform),
                    sample_box,
                    active_scissor,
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
                    to_phys(*window),
                    scale_clip(*clip),
                    *color,
                    *blur_radius * scale,
                    offset.map(|o| o * scale),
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
                let surface_tex = surface_buffer.and_then(|b| textures.get(&b.id));
                let phys_origin = to_phys(*origin);
                self.draw_liquid_glass(
                    gl,
                    pool_key,
                    phys_origin,
                    scale,
                    shapes,
                    material,
                    *effective_alpha,
                    surface_tex,
                    *surface_src_rect,
                    out_w,
                    out_h,
                    sample_box,
                    active_scissor,
                );
            }
            // State, handled by the composite loop.
            DrawOp::Clip { .. } => {}
        }
    }
}

/// Whether the first thing the frame draws is one opaque colour on every pixel, as the desktop's
/// own background is: then nothing of a clear under it would show.
fn starts_with_a_background(
    graph: &RenderGraph,
    origin: (f32, f32),
    scale: f32,
    out_w: i32,
    out_h: i32,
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

fn apply_scissor(gl: &CachedGl<'_>, scissor: Option<(GLint, GLint, GLint, GLint)>) {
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
