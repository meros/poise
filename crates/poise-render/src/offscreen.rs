//! Headless offscreen GLES3 renderer (Mesa `llvmpipe` / surfaceless EGL) backed by Poise's
//! linear `F16` Dual-Kawase `GlesRenderBackend` and `RgbaFrame` PNG readback.

use std::collections::HashMap;

use poise_buffer::Fourcc;
use tracing::info;

use crate::backend::{FrameStats, RenderError};
use crate::gles::{
    DEFAULT_CLEAR_LINEAR, FirstRow, GlDevice, GlTexture, GlesRenderBackend, ImportedTexture,
};
use crate::graph::RenderGraph;
use crate::png::RgbaFrame;

/// Offscreen GLES3 compositor renderer backed by Mesa `llvmpipe` (or EGL surfaceless fallback).
///
/// Supports both dynamic target resizing with an internal texture cache (for Tier 2 golden-frame
/// tests and Tier 3 headless PNG capture) and caller-managed texture maps (`render_rgba`).
pub struct OffscreenGlesRenderer {
    pub device: GlDevice,
    pub backend: GlesRenderBackend,
    target_tex: Option<GlTexture>,
    /// Internal texture cache used by [`Self::render_graph`] (headless Tier 3 capture).
    pub textures: HashMap<u64, ImportedTexture>,
}

impl OffscreenGlesRenderer {
    /// On a software driver, with a target that has the size of each frame.
    pub fn new_software() -> Result<Self, RenderError> {
        Ok(Self::on(GlDevice::software()?))
    }

    /// The same with a first target.
    pub fn new_software_sized(width: u32, height: u32) -> Result<Self, RenderError> {
        Self::sized(GlDevice::software()?, width, height)
    }

    /// On a GPU where there is one, else on a software driver.
    pub fn new_auto() -> Result<Self, RenderError> {
        Ok(Self::on(GlDevice::auto()?))
    }

    /// The same with a first target.
    pub fn new_auto_sized(width: u32, height: u32) -> Result<Self, RenderError> {
        Self::sized(GlDevice::auto()?, width, height)
    }

    /// On `device`, with a first target of `width` x `height`.
    pub fn sized(device: GlDevice, width: u32, height: u32) -> Result<Self, RenderError> {
        let mut offscreen = Self::on(device);
        offscreen.ensure_target(width, height)?;
        Ok(offscreen)
    }

    fn on(device: GlDevice) -> Self {
        info!(
            gl_renderer = device.name(),
            gl_version = device.version(),
            "initialized offscreen headless GLES3 renderer"
        );
        Self {
            device,
            backend: GlesRenderBackend::new(),
            target_tex: None,
            textures: HashMap::new(),
        }
    }

    #[must_use]
    pub fn gl_renderer_name(&self) -> &str {
        self.device.name()
    }

    #[must_use]
    pub fn gl_version_name(&self) -> &str {
        self.device.version()
    }

    #[must_use]
    pub fn backend(&self) -> &GlesRenderBackend {
        &self.backend
    }

    pub fn backend_mut(&mut self) -> &mut GlesRenderBackend {
        &mut self.backend
    }

    /// Upload an RGBA8 pixel buffer into the internal texture cache keyed by `buffer_id`.
    ///
    /// Opacity is respected per draw op from `BufferHandle::opaque`.
    pub fn import_rgba(
        &mut self,
        buffer_id: u64,
        width: u32,
        height: u32,
        rgba_bytes: &[u8],
    ) -> Result<(), RenderError> {
        let tex = self.import_texture(rgba_bytes, width, height, false)?;
        self.textures.insert(buffer_id, tex);
        Ok(())
    }

    /// Upload an RGBA8 pixel buffer and return a standalone 2D `ImportedTexture`.
    pub fn import_texture(
        &mut self,
        rgba: &[u8],
        width: u32,
        height: u32,
        opaque: bool,
    ) -> Result<ImportedTexture, RenderError> {
        let tex = (self.device).upload_for_app(rgba, Fourcc::Abgr8888, (width, height))?;
        Ok(ImportedTexture::from_2d(tex, opaque))
    }

    pub fn remove_texture(&mut self, buffer_id: u64) {
        self.textures.remove(&buffer_id);
    }

    fn ensure_target(&mut self, width: u32, height: u32) -> Result<(), RenderError> {
        let want = (width.max(1), height.max(1));
        if self.target_tex.as_ref().is_none_or(|t| t.size() != want) {
            self.target_tex = Some(self.device.new_target(want)?);
        }
        Ok(())
    }

    /// Render `graph` using the internal texture cache and return `(RgbaFrame, FrameStats)`.
    pub fn render_graph(
        &mut self,
        graph: &RenderGraph,
    ) -> Result<(RgbaFrame, FrameStats), RenderError> {
        let w = graph.output_rect.w.round().max(1.0) as u32;
        let h = graph.output_rect.h.round().max(1.0) as u32;
        self.ensure_target(w, h)?;
        let target = self.target_tex.as_mut().expect("made above");
        let mut target = self.device.target(target)?;
        let (stats, pixels) = self.backend.render_into_frame_with_readback(
            &mut self.device,
            &mut target,
            graph,
            &self.textures,
        )?;
        let frame = RgbaFrame::from_rgba(w, h, pixels)
            .map_err(|e| RenderError::Backend(format!("rgba readback size mismatch: {e}")))?;
        Ok((frame, stats))
    }

    /// Render `graph` the way the DRM backend does a frame: into the target, with no readback,
    /// waiting for the GPU at the end as DRM does without an explicit fence.
    pub fn render_frame(
        &mut self,
        graph: &RenderGraph,
        textures: &HashMap<u64, ImportedTexture>,
    ) -> Result<FrameStats, RenderError> {
        let scale = graph.kms_plan.scale.clamp(0.25, 8.0);
        let w = (graph.output_rect.w * scale).round().max(1.0) as u32;
        let h = (graph.output_rect.h * scale).round().max(1.0) as u32;
        self.ensure_target(w, h)?;
        let target = self.target_tex.as_mut().expect("made above");
        let mut target = self.device.target(target)?;
        let (stats, done) = self.backend.render_output_frame_with_options(
            &mut self.device,
            &mut target,
            graph,
            textures,
            (w, h),
            scale,
            FirstRow::Top,
            DEFAULT_CLEAR_LINEAR,
            None,
            1,
            false,
        )?;
        drop(target);
        let _ = done.map(|fence| fence.wait());
        Ok(stats)
    }

    /// Render `graph` with an external texture map and return `(FrameStats, RgbaFrame)`.
    pub fn render_rgba(
        &mut self,
        graph: &RenderGraph,
        textures: &HashMap<u64, ImportedTexture>,
    ) -> Result<(FrameStats, RgbaFrame), RenderError> {
        self.render_rgba_with_age(graph, textures, 1)
    }

    /// Render `graph` with an explicit swapchain `buffer_age` (`0` = fresh/unknown, `1` = last
    /// frame, `2` = double-buffered, `3` = triple-buffered) and return `(FrameStats, RgbaFrame)`.
    pub fn render_rgba_with_age(
        &mut self,
        graph: &RenderGraph,
        textures: &HashMap<u64, ImportedTexture>,
        buffer_age: u8,
    ) -> Result<(FrameStats, RgbaFrame), RenderError> {
        let scale = graph.kms_plan.scale.clamp(0.25, 8.0);
        let w = (graph.output_rect.w * scale).round().max(1.0) as u32;
        let h = (graph.output_rect.h * scale).round().max(1.0) as u32;
        self.ensure_target(w, h)?;
        let target = self.target_tex.as_mut().expect("made above");
        let mut target = self.device.target(target)?;
        let (stats, pixels) = self.backend.render_into_frame_with_readback_and_age(
            &mut self.device,
            &mut target,
            graph,
            textures,
            buffer_age,
        )?;
        let frame = RgbaFrame::from_rgba(w, h, pixels)
            .map_err(|e| RenderError::Backend(format!("rgba readback size mismatch: {e}")))?;
        Ok((stats, frame))
    }
}

#[cfg(test)]
mod tests;
