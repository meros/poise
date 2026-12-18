//! Stage 1 GLES3 backend built on Smithay's `GlesRenderer`.

use std::collections::HashMap;

use poise_math::LinearRgba;
use smithay::backend::renderer::gles::{GlesFrame, GlesRenderer, GlesTexture};
use smithay::backend::renderer::{Color32F, Frame, Renderer, Texture};
use smithay::utils::{Physical, Rectangle, Size, Transform};

use crate::backend::{FrameStats, RenderError};
use crate::graph::{DrawOp, PassKind, RenderGraph};

/// Executes a compiled `RenderGraph` onto an active Smithay `GlesRenderer` framebuffer.
pub struct GlesRenderBackend;

impl GlesRenderBackend {
    pub fn render_into_frame(
        renderer: &mut GlesRenderer,
        target: &mut smithay::backend::renderer::gles::GlesTarget<'_>,
        graph: &RenderGraph,
        textures: &HashMap<u64, GlesTexture>,
    ) -> Result<FrameStats, RenderError> {
        let out_size = Size::<i32, Physical>::from((
            graph.output_rect.w.round().max(1.0) as i32,
            graph.output_rect.h.round().max(1.0) as i32,
        ));
        let full_damage = Rectangle::from_size(out_size);

        let mut frame: GlesFrame<'_, '_> = renderer
            .render(target, out_size, Transform::Flipped180)
            .map_err(|e| RenderError::Backend(format!("gles render start failed: {e}")))?;

        frame
            .clear(Color32F::new(0.06, 0.07, 0.10, 1.0), &[full_damage])
            .map_err(|e| RenderError::Backend(format!("gles clear failed: {e}")))?;

        let mut stats = FrameStats {
            pass_count: graph.passes.len(),
            direct_scanout: graph.direct_scanout,
            unique_surface_sources: graph.unique_surface_sources,
            ..FrameStats::default()
        };

        for pass in &graph.passes {
            match &pass.kind {
                PassKind::DirectScanout { buffer, .. } => {
                    stats.direct_scanout = true;
                    if let Some(tex) = textures.get(&buffer.id) {
                        let dst = rect_to_physical(graph.output_rect);
                        let src = Rectangle::from_size(tex.size()).to_f64();
                        let _ = frame.render_texture_from_to(
                            tex,
                            src,
                            dst,
                            &[dst],
                            &[],
                            Transform::Normal,
                            1.0,
                            None,
                            &[],
                        );
                    }
                }
                PassKind::MipmapDownscale { .. } => stats.mipmap_passes += 1,
                PassKind::OffscreenGroup { .. } => stats.offscreen_group_passes += 1,
                PassKind::BackdropBlur { .. } => stats.blur_passes += 1,
                PassKind::LiquidGlass { .. } => stats.liquid_glass_passes += 1,
                PassKind::MainComposite { ops } => {
                    stats.draw_op_count += ops.len();
                    for op in ops {
                        draw_op(&mut frame, op, textures)?;
                    }
                }
            }
        }

        let _sync_point = frame
            .finish()
            .map_err(|e| RenderError::Backend(format!("gles finish failed: {e}")))?;
        Ok(stats)
    }
}

fn draw_op(
    frame: &mut GlesFrame<'_, '_>,
    op: &DrawOp,
    textures: &HashMap<u64, GlesTexture>,
) -> Result<(), RenderError> {
    match op {
        DrawOp::SolidRect {
            rect,
            color,
            opacity,
            ..
        } => {
            let dst = rect_to_physical(*rect);
            if dst.size.w <= 0 || dst.size.h <= 0 {
                return Ok(());
            }
            let c = linear_to_color32f(*color, *opacity);
            frame
                .draw_solid(dst, &[dst], c)
                .map_err(|e| RenderError::Backend(format!("gles draw_solid failed: {e}")))?;
        }
        DrawOp::Surface {
            buffer,
            world_bounds,
            opacity,
            ..
        } => {
            let dst = rect_to_physical(*world_bounds);
            if dst.size.w <= 0 || dst.size.h <= 0 {
                return Ok(());
            }
            if let Some(tex) = textures.get(&buffer.id) {
                let src = Rectangle::from_size(tex.size()).to_f64();
                frame
                    .render_texture_from_to(
                        tex,
                        src,
                        dst,
                        &[dst],
                        &[],
                        Transform::Normal,
                        *opacity,
                        None,
                        &[],
                    )
                    .map_err(|e| {
                        RenderError::Backend(format!("gles render_texture failed: {e}"))
                    })?;
            } else {
                // Placeholder slate tile until client commits its first buffer.
                frame
                    .draw_solid(dst, &[dst], Color32F::new(0.11, 0.13, 0.17, *opacity))
                    .map_err(|e| RenderError::Backend(format!("gles placeholder failed: {e}")))?;
            }
        }
        DrawOp::LiquidGlassOverlay {
            origin,
            shapes,
            material,
            effective_alpha,
            ..
        } => {
            // Stage 1 GLES preview: tinted frosted glass backing over exact wlrfx shapes.
            let alpha = (if material.fill_alpha >= 0.0 {
                material.fill_alpha
            } else {
                0.35
            } * *effective_alpha)
                .clamp(0.0, 0.95);
            for shape in shapes {
                let dst = rect_to_physical(poise_math::Rect::new(
                    origin.x + shape.rect.x,
                    origin.y + shape.rect.y,
                    shape.rect.w,
                    shape.rect.h,
                ));
                if dst.size.w > 0 && dst.size.h > 0 {
                    let _ = frame.draw_solid(dst, &[dst], Color32F::new(0.18, 0.21, 0.27, alpha));
                }
            }
        }
    }
    Ok(())
}

fn rect_to_physical(r: poise_math::Rect) -> Rectangle<i32, Physical> {
    let (x, y, w, h) = r.to_i32_rounded();
    Rectangle::new((x, y).into(), (w, h).into())
}

fn linear_to_color32f(c: LinearRgba, opacity: f32) -> Color32F {
    let s = c.to_srgba();
    let a = (s.a * opacity).clamp(0.0, 1.0);
    Color32F::new(s.r * a, s.g * a, s.b * a, a)
}
