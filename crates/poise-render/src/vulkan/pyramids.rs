//! Smaller and smaller copies of a picture, for drawing it small.

use std::time::Instant;

use ash::vk;
use poise_math::ColorPrimaries;
use tracing::warn;

use super::device::{Device, Image, ImageKind};
use super::frame::Pyramid;
use super::pipelines::{Pipelines, Program};
use super::pool::vk_format;
use super::recorder::Recorder;
use super::textures::{SpareImages, Texture};
use super::{VulkanRenderBackend, frame, shaders};
use crate::backend::{FrameStats, RenderError};
use crate::copies::{self, Wanted};
use crate::graph::RenderGraph;
use crate::targets::OutputPoolKey;
use crate::targets::TargetFormat;

impl VulkanRenderBackend {
    /// Makes the small copies `graph` draws from and lacks, as `copies.rs` says. They stay for the
    /// next frames; [`Self::release_idle`] keeps them within a budget. With `once` no frame comes
    /// after this one, so none waits for its images.
    pub(super) fn build_pyramids(
        &mut self,
        graph: &RenderGraph,
        (key, once): (OutputPoolKey, bool),
        now: Instant,
        stats: &mut FrameStats,
    ) -> Result<(), RenderError> {
        let format = key.format;
        let primaries = graph.working_primaries();
        let frame_seq = self.frame_seq;
        let res = self.res.as_mut().expect("resources live until drop");
        let mut missing = copies::wanted(graph);
        let shown = missing.iter().map(|w| w.of).collect();
        let pool = (res.pools.iter_mut().find(|p| p.key == key)).expect("made by ensure_pool");
        let shown = std::mem::replace(&mut pool.copies_shown, shown);
        let has_room = std::mem::take(&mut pool.copies_next);
        let uploaded = std::mem::take(&mut self.uploaded);
        let held = copies::hold_back(uploaded, &mut pool.copies_held);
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
        let was_shown = |of| shown.contains(&of) && res.pyramids.contains_key(&of);
        let has_room = |of| once || (!held && has_room.contains(&of));
        let chosen = copies::choose(missing, graph.output_rect, was_shown, has_room);
        stats.copies_wait_at = chosen.wait.iter().map(|w| w.at).collect();
        pool.copies_next = chosen.next().iter().map(|w| w.of).collect();
        pool.copies_shown.retain(|of| !chosen.waits(*of));
        res.next_copies = chosen.next().to_vec();
        for want in chosen.make {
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

    /// Makes the images of the next frame's copies. After a frame, while the GPU draws it.
    pub(super) fn make_room_for_copies(&mut self, format: TargetFormat, now: Instant) {
        let res = self.res.as_mut().expect("resources live until drop");
        let next = std::mem::take(&mut res.next_copies);
        let of = |want: &Wanted| {
            let last = res.pyramids.get(&want.of).map(|p| p.levels.iter());
            let last = last.into_iter().flatten().map(|i| (i.width, i.height));
            copies::own_sizes(want.size, last.collect())
        };
        let mut sizes: Vec<_> = next.iter().flat_map(of).collect();
        sizes.extend(copies::between_sizes(&next));
        // All of them at once, as two can have the same size.
        let make = |size| {
            let kind = ImageKind::Target;
            res.spare.take(&self.dev, size, vk_format(format), kind)
        };
        let made: Result<Vec<_>, _> = sizes.into_iter().map(make).collect();
        match made {
            Ok(images) => res.spare.give(images, now),
            Err(err) => warn!("no images for small copies: {err}"),
        }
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
    let (first, more) = copies::steps((w, h));
    (w, h) = first;
    levels.push(spare.take(dev, first, format, ImageKind::Target)?);
    frame::decode_texture(
        dev, pipelines, rec, texture, opaque, None, working, true, &levels[0],
    )?;
    let params = |from, to, u_texel_step| {
        let (u_middle, u_taps) = copies::lanczos2(from, to);
        shaders::lanczos::Params {
            u_texel_step,
            u_middle,
            u_taps,
        }
    };
    for step in more {
        let (nw, nh) = step.size;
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
            &params(w, nw, [1.0 / w as f32, 0.0]),
            from,
            across,
        )?;
        frame::fill_from(
            dev,
            pipelines,
            rec,
            Program::Lanczos,
            &params(h, nh, [0.0, 1.0 / h as f32]),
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
