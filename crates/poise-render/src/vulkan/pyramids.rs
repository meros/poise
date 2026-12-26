//! Smaller and smaller copies of a picture, for drawing it small.

use std::time::Instant;

use ash::vk;
use poise_math::ColorPrimaries;

use super::device::{Device, Image, ImageKind};
use super::frame::Pyramid;
use super::pipelines::{Pipelines, Program};
use super::pool::vk_format;
use super::recorder::Recorder;
use super::textures::{SpareImages, Texture};
use super::{VulkanRenderBackend, frame, shaders};
use crate::backend::{FrameStats, RenderError};
use crate::copies;
use crate::graph::RenderGraph;
use crate::targets::TargetFormat;

impl VulkanRenderBackend {
    /// Makes the small copies `graph` draws from and lacks, as `copies.rs` says. They stay for the
    /// next frames; [`Self::release_idle`] keeps them within a budget.
    pub(super) fn build_pyramids(
        &mut self,
        graph: &RenderGraph,
        format: TargetFormat,
        now: Instant,
        stats: &mut FrameStats,
    ) -> Result<(), RenderError> {
        let primaries = graph.working_primaries();
        let frame_seq = self.frame_seq;
        let res = self.res.as_mut().expect("resources live until drop");
        let mut missing = copies::wanted(graph);
        missing.retain(|w| {
            let Some(pyramid) = res.pyramids.get_mut(&w.of) else {
                return true;
            };
            pyramid.last_used = now;
            pyramid.last_used_frame = frame_seq;
            pyramid.picture != w.picture || pyramid.primaries != primaries
        });
        if missing.is_empty() {
            return Ok(());
        }
        let has_one = |of| res.pyramids.contains_key(&of);
        let (make, wait) = copies::choose(missing, graph.output_rect, has_one);
        stats.copies_wait_at = wait.iter().map(|w| w.at).collect();
        for want in make {
            let res = self.res.as_mut().expect("resources live until drop");
            let Some(texture) = res.textures.get(&want.picture.0) else {
                continue;
            };
            let opaque = texture.opaque || want.opaque;
            // The old copy's images hold the new one.
            if let Some(old) = res.pyramids.remove(&want.of) {
                res.spare.give(old.levels, now);
            }
            let mut unused = Vec::new();
            let mut levels = Vec::new();
            let made = build_pyramid(
                &self.dev,
                &res.pipelines,
                &mut res.recorder,
                &mut res.spare,
                texture,
                opaque,
                &primaries,
                vk_format(format),
                &mut unused,
                &mut levels,
            );
            if made.is_err() {
                unused.append(&mut levels);
            }
            if !levels.is_empty() {
                let pyramid = Pyramid {
                    levels,
                    picture: want.picture,
                    primaries,
                    last_used: now,
                    last_used_frame: frame_seq,
                };
                res.pyramids.insert(want.of, pyramid);
                stats.mipmap_builds += 1;
            }
            res.spare.give(unused, now);
            made?;
        }
        Ok(())
    }
}

/// Halves `texture` again and again with a Lanczos-2 filter in linear light, as GLES does.
#[allow(clippy::too_many_arguments)]
fn build_pyramid(
    dev: &Device,
    pipelines: &Pipelines,
    rec: &mut Recorder,
    spare: &mut SpareImages,
    texture: &Texture,
    opaque: bool,
    working: &ColorPrimaries,
    format: vk::Format,
    scratch: &mut Vec<Image>,
    levels: &mut Vec<Image>,
) -> Result<(), RenderError> {
    let (mut w, mut h) = (texture.image.width, texture.image.height);
    if w <= 32 && h <= 32 {
        return Ok(());
    }
    rec.begin(dev)?;
    (w, h) = ((w / 2).max(1), (h / 2).max(1));
    levels.push(spare.take(dev, (w, h), format, ImageKind::Target)?);
    frame::decode_texture(
        dev, pipelines, rec, texture, opaque, None, working, true, &levels[0],
    )?;
    while (w > 32 || h > 32) && levels.len() < 6 {
        let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
        scratch.push(spare.take(dev, (nw, h), format, ImageKind::Target)?);
        levels.push(spare.take(dev, (nw, nh), format, ImageKind::Target)?);
        let n = levels.len();
        let from = &levels[n - 2];
        let across = &scratch[n - 2];
        frame::fill_from(
            dev,
            pipelines,
            rec,
            Program::Lanczos,
            &shaders::lanczos::Params {
                u_texel_step: [1.0 / w as f32, 0.0],
                u_support: (w as f32 / nw as f32).max(1.0),
            },
            from,
            across,
        )?;
        frame::fill_from(
            dev,
            pipelines,
            rec,
            Program::Lanczos,
            &shaders::lanczos::Params {
                u_texel_step: [0.0, 1.0 / h as f32],
                u_support: (h as f32 / nh as f32).max(1.0),
            },
            across,
            &levels[n - 1],
        )?;
        (w, h) = (nw, nh);
    }
    rec.submit(dev, texture.wait().into_iter().collect(), false)
        .map(|_| ())
}

/// `rects` inside `size`, joined where they overlap.
pub(super) fn disjoint(
    rects: &[(u32, u32, u32, u32)],
    (width, height): (u32, u32),
) -> Vec<(u32, u32, u32, u32)> {
    // As left, top, right and bottom.
    let mut out: Vec<[u32; 4]> = Vec::with_capacity(rects.len());
    for (x, y, w, h) in rects {
        let mut new = [
            *x,
            *y,
            x.saturating_add(*w).min(width),
            y.saturating_add(*h).min(height),
        ];
        if new[0] >= new[2] || new[1] >= new[3] {
            continue;
        }
        while let Some(at) = out
            .iter()
            .position(|o| o[0] < new[2] && new[0] < o[2] && o[1] < new[3] && new[1] < o[3])
        {
            let o = out.swap_remove(at);
            new = [
                new[0].min(o[0]),
                new[1].min(o[1]),
                new[2].max(o[2]),
                new[3].max(o[3]),
            ];
        }
        out.push(new);
    }
    out.into_iter()
        .map(|[l, t, r, b]| (l, t, r - l, b - t))
        .collect()
}
