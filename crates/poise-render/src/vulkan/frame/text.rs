//! Text of a frame: where its glyphs go, before anything is drawn.

use std::collections::HashMap;

use poise_types::FontFamily;

use super::{Canvas, group_canvas, output_size};
use crate::backend::RenderError;
use crate::font::GlyphAtlas;
use crate::geometry::quad_transform;
use crate::graph::{DrawOp, PassKind, RenderGraph};
use crate::vulkan::TEXT_VERTEX_FLOATS;
use crate::vulkan::device::Device;
use crate::vulkan::recorder::{Recorder, Vertices};

/// Lays out every text run of `graph` and writes its vertices.
pub(in crate::vulkan) fn lay_out_text(
    dev: &Device,
    rec: &mut Recorder,
    atlas: &mut GlyphAtlas,
    graph: &RenderGraph,
) -> Result<TextRuns, RenderError> {
    let (_, _, scale) = output_size(graph);
    // A full atlas starts over, which moves the glyphs of runs laid out before. Then lay the frame
    // out again; if it does not fit at all, the last runs win, as they do in GLES.
    for last in [false, true] {
        let generation = atlas.generation();
        let mut runs = Vec::new();
        for pass in &graph.passes {
            let (ops, canvas) = match &pass.kind {
                PassKind::MainComposite { ops } => (
                    ops,
                    Canvas {
                        size: (0, 0),
                        origin: (graph.output_rect.x, graph.output_rect.y),
                        scale,
                    },
                ),
                PassKind::OffscreenGroup { bounds, ops, .. } => {
                    (ops, group_canvas(*bounds, graph.output_rect, scale))
                }
                _ => continue,
            };
            for op in ops {
                if let Some(vertices) = text_vertices(atlas, op, canvas) {
                    runs.push((&raw const *op, vertices));
                }
            }
        }
        if last || atlas.generation() == generation {
            return runs
                .into_iter()
                .map(|(op, v)| Ok((op, rec.vertices(dev, &v, TEXT_VERTEX_FLOATS)?)))
                .collect();
        }
    }
    unreachable!("the second round returns")
}

fn text_vertices(atlas: &mut GlyphAtlas, op: &DrawOp, canvas: Canvas) -> Option<Vec<f32>> {
    let DrawOp::Text {
        rect,
        local_rect,
        world_transform,
        text,
        font_size,
        font,
        opacity,
        ..
    } = op
    else {
        return None;
    };
    if rect.w <= 0.0 || rect.h <= 0.0 || *opacity <= 0.001 || text.is_empty() {
        return None;
    }
    let (_, (width, height)) = quad_transform(
        *local_rect,
        *rect,
        *world_transform,
        canvas.origin.0,
        canvas.origin.1,
        canvas.scale,
    );
    // Sway's `font … <size>` wins over the size of a label in the configured font.
    let configured = if font.family == FontFamily::Configured {
        atlas.configured_size_px()
    } else {
        None
    };
    let size = (configured.unwrap_or(*font_size) * canvas.scale).clamp(6.0, height.max(6.0));
    let (glyphs, _, line_h) = atlas.layout_text_line(text, font, width, size);
    if glyphs.is_empty() {
        return None;
    }
    let base_y = ((height - line_h) * 0.5).round();
    let mut out = Vec::with_capacity(glyphs.len() * 6 * TEXT_VERTEX_FLOATS);
    for g in &glyphs {
        let (x0, y0) = (g.x, base_y + g.y);
        let (x1, y1) = (x0 + g.w, y0 + g.h);
        let (u0, v0) = (g.uv[0], g.uv[1]);
        let (u1, v1) = (u0 + g.uv[2], v0 + g.uv[3]);
        let c = if g.color { 1.0 } else { 0.0 };
        out.extend_from_slice(&[
            x0, y0, u0, v0, c, x1, y0, u1, v0, c, x0, y1, u0, v1, c, x1, y0, u1, v0, c, x1, y1, u1,
            v1, c, x0, y1, u0, v1, c,
        ]);
    }
    Some(out)
}

/// The text runs of a frame, laid out before any of it is recorded so that the glyph atlas is
/// uploaded once.
pub(in crate::vulkan) type TextRuns = HashMap<*const DrawOp, Vertices>;
