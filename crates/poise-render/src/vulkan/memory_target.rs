//! Drawing into memory instead of onto a screen: captures and tests.

use std::hash::Hash;
use std::time::Instant;

use ash::vk;
use tracing::debug;

use super::device::{Image, ImageKind};
use super::pool::Redraw;
use super::{Look, Read, Target, VulkanRenderBackend, device, frame};
use crate::backend::{FrameStats, HdrFrame, RenderError};
use crate::graph::RenderGraph;
use crate::png::RgbaFrame;
use crate::renderer::CaptureLook;

/// Which [`MemoryTarget`] a frame is drawn into.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct MemoryKey {
    /// Holds a capture, not the last frame of an output.
    pub(super) capture: bool,
    pub(super) format: vk::Format,
}

/// A target that is read back, kept for the next frame of its size and format.
pub(super) struct MemoryTarget {
    pub(super) image: Image,
    /// `None` until a frame is read back.
    pub(super) buffer: Option<device::Buffer>,
    pub(super) used: Instant,
}

impl VulkanRenderBackend {
    /// Draws all of `graph` and returns its encoded colours as floats.
    pub fn render_hdr(
        &mut self,
        graph: &RenderGraph,
    ) -> Result<(FrameStats, HdrFrame), RenderError> {
        let (stats, w, h, bytes) = {
            let format = vk::Format::R32G32B32A32_SFLOAT;
            self.render_to_memory(graph, format, 16, 0.0, Redraw::All, self.screen_look())?
        };
        let floats = bytes
            .chunks_exact(4)
            .map(|b| f32::from_ne_bytes([b[0], b[1], b[2], b[3]]))
            .collect();
        let frame = HdrFrame::from_f32(w, h, floats, graph.output_color.clone())?;
        Ok((stats, frame))
    }

    /// Draws all of `graph` and returns it as 8-bit pixels.
    pub fn render_rgba(
        &mut self,
        graph: &RenderGraph,
    ) -> Result<(FrameStats, RgbaFrame), RenderError> {
        self.render_rgba8(graph, Redraw::All, self.screen_look())
    }

    /// Draws all of `graph` as a capture, which the frames of its output do not notice. Transparent
    /// parts of the picture have premultiplied colours, as in a client's buffer.
    pub fn capture_rgba(
        &mut self,
        graph: &RenderGraph,
        look: CaptureLook,
    ) -> Result<(FrameStats, RgbaFrame), RenderError> {
        self.render_rgba8(&look.sized(graph), Redraw::All, look.into())
    }

    /// Draws the damage of `graph` and returns the whole picture. Every call draws into the same
    /// memory while the size stays, so frame after frame of one output `buffer_age` is 1; 0 writes
    /// every pixel.
    pub fn render_rgba_with_age(
        &mut self,
        graph: &RenderGraph,
        buffer_age: u8,
    ) -> Result<(FrameStats, RgbaFrame), RenderError> {
        self.render_rgba8(graph, Redraw::Damage { buffer_age }, self.screen_look())
    }

    /// Draws the damage of `graph` as a screen's frame is drawn, reads nothing back, and waits for
    /// the GPU: what [`crate::gles::GlesRenderer::render_frame`] is for GLES. For
    /// measurements.
    pub fn render_unread(&mut self, graph: &RenderGraph) -> Result<FrameStats, RenderError> {
        let (width, height, _) = frame::output_size(graph);
        let memory = MemoryKey {
            capture: false,
            format: if graph.output_color.is_hdr() {
                vk::Format::A2B10G10R10_UNORM_PACK32
            } else {
                vk::Format::R8G8B8A8_UNORM
            },
        };
        let res = self.res.as_mut().expect("resources live until drop");
        res.pipelines.add_screen_format(&self.dev, memory.format)?;
        let fresh = self.ensure_memory(memory, (width, height), Read::Never)?;
        let redraw = Redraw::Damage {
            buffer_age: u8::from(!fresh),
        };
        let target = Target::Memory(memory, Read::Never);
        let look = self.screen_look();
        let steps = if graph.output_color.is_hdr() {
            1023.0
        } else {
            255.0
        };
        let (stats, _) = self.render_frame(graph, &target, steps, redraw, Vec::new(), look)?;
        Ok(stats)
    }

    /// Times each pass of the frames that [`Self::render_unread`] draws from now on.
    ///
    /// # Errors
    /// The device has no memory for it.
    pub fn time_passes(&mut self) -> Result<(), RenderError> {
        let res = self.res.as_mut().expect("resources live until drop");
        res.recorder.time_passes(&self.dev)
    }

    /// Of the last frame: what each pass was, and when it began and ended, in microseconds.
    ///
    /// # Errors
    /// The device is lost.
    pub fn pass_times(&self) -> Result<Vec<(String, f64, f64)>, RenderError> {
        let res = self.res.as_ref().expect("resources live until drop");
        res.recorder.pass_times(&self.dev)
    }

    fn render_rgba8(
        &mut self,
        graph: &RenderGraph,
        redraw: Redraw,
        look: Look,
    ) -> Result<(FrameStats, RgbaFrame), RenderError> {
        let (stats, w, h, bytes) =
            self.render_to_memory(graph, vk::Format::R8G8B8A8_UNORM, 4, 255.0, redraw, look)?;
        let frame = RgbaFrame::from_rgba(w, h, bytes)
            .map_err(|e| RenderError::Backend(format!("rgba8 readback error: {e}")))?;
        Ok((stats, frame))
    }

    fn render_to_memory(
        &mut self,
        graph: &RenderGraph,
        format: vk::Format,
        pixel_bytes: u64,
        quant_steps: f32,
        redraw: Redraw,
        look: Look,
    ) -> Result<(FrameStats, u32, u32, Vec<u8>), RenderError> {
        let (width, height, _) = frame::output_size(graph);
        let memory = MemoryKey {
            capture: look.capture,
            format,
        };
        let fresh = self.ensure_memory(memory, (width, height), Read::Back)?;
        let redraw = match redraw {
            Redraw::Damage { .. } if fresh => Redraw::Damage { buffer_age: 0 },
            other => other,
        };
        let target = Target::Memory(memory, Read::Back);
        let (stats, _) =
            self.render_frame(graph, &target, quant_steps, redraw, Vec::new(), look)?;
        // The rows come bottom first.
        let row = (u64::from(width) * pixel_bytes) as usize;
        let size = row * height as usize;
        let drawn = self.res_mut().memory.get_mut(&memory);
        let buffer = drawn.and_then(|m| m.buffer.as_mut());
        let bytes = buffer.expect("made to be read back").bytes_mut()[..size]
            .chunks_exact(row)
            .rev()
            .flatten()
            .copied()
            .collect();
        debug!(
            width,
            height,
            draw_ops = stats.draw_op_count,
            "Vulkan frame done"
        );
        Ok((stats, width, height, bytes))
    }

    /// Makes the target `key` stands for ready for a frame of this size. Returns whether it is new
    /// and so holds no frame.
    pub(super) fn ensure_memory(
        &mut self,
        key: MemoryKey,
        (width, height): (u32, u32),
        read: Read,
    ) -> Result<bool, RenderError> {
        let now = self.now();
        let dev = &self.dev;
        let new_buffer = |image: &Image| {
            dev.create_buffer(image.bytes(), vk::BufferUsageFlags::TRANSFER_DST, true)
        };
        let memory = &mut self.res.as_mut().expect("resources live until drop").memory;
        if let Some(m) = memory.get_mut(&key)
            && (m.image.width, m.image.height) == (width, height)
        {
            m.used = now;
            if read == Read::Back && m.buffer.is_none() {
                m.buffer = Some(new_buffer(&m.image)?);
            }
            return Ok(false);
        }
        let old = memory.remove(&key);
        self.free_memory_targets(old);
        let image = self
            .dev
            .create_image(width, height, key.format, ImageKind::Target)?;
        let buffer = match read {
            Read::Back => new_buffer(&image).map(Some),
            Read::Never => Ok(None),
        };
        let buffer = match buffer {
            Ok(b) => b,
            Err(e) => {
                self.free([image]);
                return Err(e);
            }
        };
        let target = MemoryTarget {
            image,
            buffer,
            used: now,
        };
        self.res_mut().memory.insert(key, target);
        Ok(true)
    }

    pub(super) fn free_memory_targets(&self, targets: impl IntoIterator<Item = MemoryTarget>) {
        for target in targets {
            self.dev.retire_image(target.image);
            if let Some(buffer) = target.buffer {
                self.dev.retire_buffer(buffer);
            }
        }
    }
}
