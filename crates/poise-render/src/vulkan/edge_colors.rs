//! The colour at the edge of a picture, read back from the GPU: it fills what a window that
//! grows does not cover yet.

use ash::vk;
use poise_math::{ColorPrimaries, LinearRgba, Rect};

use super::device::{Device, Image, ImageKind, ImageState};
use super::pipelines::Pipelines;
use super::recorder::Recorder;
use super::textures::Texture;
use super::{HALF_FLOAT, VulkanRenderBackend, device, frame};
use crate::backend::RenderError;
use crate::edge_fill::{EDGE_SAMPLE, half_to_f32, sampled_edge_color};
use crate::graph::{DrawOp, PassKind, RenderGraph};

/// What edge colours are sampled in ([`VulkanRenderer::sample_edge_colors`]): an image for each
/// buffer one frame samples, and one buffer they are all read back into. They are kept, so a
/// resize that asks again at each step makes nothing new, and all of a frame's samples wait for
/// the GPU once.
#[derive(Default)]
pub(super) struct EdgeSamples {
    pub(super) images: Vec<Image>,
    pub(super) buffer: Option<device::Buffer>,
}

impl VulkanRenderBackend {
    /// Samples the dominant edge colour of buffers whose crossfade asks for one.
    pub(super) fn sample_edge_colors(&mut self, graph: &RenderGraph) -> Result<(), RenderError> {
        let mut wanted: Vec<(u64, Option<Rect>, bool)> = Vec::new();
        let known = &self.edge_colors;
        let res = self.res.as_mut().expect("resources live until drop");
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
                    && res.textures.contains_key(&old_buffer.id)
                    && !known.contains_key(&old_buffer.id)
                    && !wanted.iter().any(|w| w.0 == old_buffer.id)
                {
                    wanted.push((old_buffer.id, *old_src_rect, old_buffer.opaque));
                }
            }
        }
        if wanted.is_empty() {
            return Ok(());
        }
        let colors = sample_edge_colors(
            &self.dev,
            &res.pipelines,
            &mut res.recorder,
            &mut res.edge_samples,
            wanted
                .iter()
                .map(|&(id, src, opaque)| (&res.textures[&id], opaque, src)),
        )?;
        for (&(id, ..), color) in wanted.iter().zip(colors) {
            if let Some(color) = color {
                self.edge_colors.insert(id, color);
            }
        }
        Ok(())
    }

    /// Gives back what edge colours were sampled in; the next sampling makes it again.
    pub(super) fn retire_edge_samples(&mut self) {
        let edge = std::mem::take(&mut self.res_mut().edge_samples);
        self.free(edge.images);
        if let Some(buffer) = edge.buffer {
            self.dev.retire_buffer(buffer);
        }
    }
}

/// The edge colour of each of `wanted` (a texture, whether it is opaque, the crop): each is drawn
/// into an image of its own and read back, in one submission that the CPU waits for once.
fn sample_edge_colors<'a>(
    dev: &Device,
    pipelines: &Pipelines,
    rec: &mut Recorder,
    kept: &mut EdgeSamples,
    wanted: impl ExactSizeIterator<Item = (&'a Texture, bool, Option<Rect>)>,
) -> Result<Vec<Option<LinearRgba>>, RenderError> {
    let side = EDGE_SAMPLE;
    let each = u64::from(side * side) * 8;
    let count = wanted.len();
    while kept.images.len() < count {
        kept.images
            .push(dev.create_image(side, side, HALF_FLOAT, ImageKind::Scene)?);
    }
    let bytes = each * count as u64;
    if kept.buffer.as_ref().is_none_or(|b| b.size < bytes) {
        if let Some(old) = kept.buffer.take() {
            dev.retire_buffer(old);
        }
        kept.buffer = Some(dev.create_buffer(bytes, vk::BufferUsageFlags::TRANSFER_DST, true)?);
    }
    let buffer = kept.buffer.as_mut().expect("made above");
    rec.begin(dev)?;
    let mut waits = Vec::new();
    for ((texture, opaque, src), (i, image)) in wanted.zip(kept.images.iter().enumerate()) {
        // What the image was last used for ran and was waited for, or never ran, if a sampling
        // failed and its recording was dropped. It is cleared whole.
        image.state.set(ImageState::Undefined);
        frame::decode_texture(
            dev,
            pipelines,
            rec,
            texture,
            opaque || texture.opaque,
            src,
            &ColorPrimaries::SRGB,
            false,
            image,
        )?;
        rec.read_back_at(dev, image, buffer, each * i as u64);
        waits.extend(texture.wait());
    }
    rec.submit_and_wait(dev, waits)?;
    let read = &buffer.bytes_mut()[..bytes as usize];
    Ok(read
        .chunks_exact(each as usize)
        .map(|sample| {
            let pixels: Vec<[f32; 4]> = sample
                .chunks_exact(8)
                .map(|px| [0, 2, 4, 6].map(|i| half_to_f32(u16::from_ne_bytes([px[i], px[i + 1]]))))
                .collect();
            sampled_edge_color(&pixels)
        })
        .collect())
}
