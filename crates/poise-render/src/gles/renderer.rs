//! [`GlesRenderer`]: a GL context, what draws in it, and the pictures of apps.

use std::borrow::Cow;
use std::collections::HashMap;
use std::os::unix::fs::MetadataExt;
use std::time::Duration;

use poise_buffer::format::is_10bit;
use poise_buffer::{Dmabuf, Fence, FormatSet, Fourcc};
use poise_math::{LinearRgba, YuvCoding};
use tracing::{debug, info};

use super::{
    CaptureParams, DEFAULT_CLEAR_LINEAR, FirstRow, GlDevice, GlTarget, GlTexture,
    GlesRenderBackend, ImportedTexture,
};
use crate::backend::{ActiveRendererKind, FrameStats, RenderError};
use crate::graph::RenderGraph;
use crate::memory::ClientTextureMemory;
use crate::png::RgbaFrame;
use crate::renderer::{CaptureLook, PixelRect, Pixels, Renderer, RendererMemory};

/// Draws with OpenGL ES. As a [`Renderer`] it draws with [`Self::textures`]; its own functions take
/// textures of the caller too.
pub struct GlesRenderer {
    pub device: GlDevice,
    pub backend: GlesRenderBackend,
    /// What frames that are read back are drawn into.
    target_tex: Option<GlTexture>,
    /// The pictures of apps.
    pub textures: HashMap<u64, ImportedTexture>,
    cursor: Option<ImportedTexture>,
}

impl GlesRenderer {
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

    #[must_use]
    pub fn on(device: GlDevice) -> Self {
        info!(
            gl_renderer = device.name(),
            gl_version = device.version(),
            "GLES renderer ready"
        );
        Self {
            device,
            backend: GlesRenderBackend::new(),
            target_tex: None,
            textures: HashMap::new(),
            cursor: None,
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

    /// Draws all of `graph` straight into a window.
    pub fn draw_in_window(
        &mut self,
        window: &mut GlTarget<'_>,
        graph: &RenderGraph,
    ) -> Result<FrameStats, RenderError> {
        self.backend
            .render_into_frame(&mut self.device, window, graph, &self.textures)
    }

    /// `call` with the pictures of apps beside it, which drawing takes as an argument.
    fn with_textures<T>(
        &mut self,
        call: impl FnOnce(&mut Self, &HashMap<u64, ImportedTexture>) -> T,
    ) -> T {
        let textures = std::mem::take(&mut self.textures);
        let done = call(self, &textures);
        self.textures = textures;
        done
    }

    /// A picture of Poise's own, whose rows have no padding.
    fn own(
        &mut self,
        picture: Option<&Pixels<'_>>,
        opaque: bool,
    ) -> Result<Option<ImportedTexture>, RenderError> {
        let Some(p) = picture else {
            return Ok(None);
        };
        let texture = self.device.upload(p.bytes, p.fourcc, p.size)?;
        Ok(Some(ImportedTexture::from_2d(texture, opaque)))
    }
}

/// How a capture of `look` is drawn. GL reads back from the bottom row up.
fn params(graph: &RenderGraph, look: CaptureLook, first_row: FirstRow) -> CaptureParams {
    CaptureParams {
        size: look.size,
        scale: graph.kms_plan.scale,
        first_row,
        clear_color: look.clear_color,
        draw_wallpaper: look.wallpaper,
    }
}

/// The rows of `pixels` without padding.
fn tight<'a>(pixels: &Pixels<'a>) -> Cow<'a, [u8]> {
    let (row, rows) = (pixels.size.0 as usize * 4, pixels.size.1 as usize);
    if pixels.stride == row {
        return Cow::Borrowed(&pixels.bytes[..row * rows]);
    }
    let lines = pixels.bytes.chunks(pixels.stride).take(rows);
    Cow::Owned(lines.flat_map(|line| &line[..row]).copied().collect())
}

impl Renderer for GlesRenderer {
    fn kind(&self) -> ActiveRendererKind {
        ActiveRendererKind::Gles
    }

    fn device_name(&self) -> &str {
        self.device.name()
    }

    fn render_node(&self) -> Option<u64> {
        let node = std::fs::metadata(self.device.render_node()?).ok()?;
        Some(node.rdev()).filter(|&number| number != 0)
    }

    fn dmabuf_formats(&self) -> FormatSet {
        self.device.dmabuf_formats()
    }

    fn dmabuf_render_formats(&self) -> FormatSet {
        self.device.dmabuf_render_formats()
    }

    fn import(
        &mut self,
        id: u64,
        dmabuf: &Dmabuf,
        coding: YuvCoding,
        opaque: bool,
    ) -> Result<(), RenderError> {
        let texture = self.device.import(dmabuf, coding, opaque)?;
        self.textures.insert(id, texture);
        Ok(())
    }

    fn upload(
        &mut self,
        id: u64,
        pixels: &Pixels<'_>,
        damage: &[PixelRect],
        opaque: bool,
    ) -> Result<(), RenderError> {
        pixels.check()?;
        let bytes = tight(pixels);
        let fits = |t: &&mut ImportedTexture| {
            !t.imported
                && t.texture.size() == pixels.size
                && t.texture.format() == Some(pixels.fourcc)
        };
        let known = self.textures.get_mut(&id).filter(fits);
        if let Some(known) = known.filter(|_| !damage.is_empty()) {
            known.opaque = opaque;
            match self.device.update(&known.texture, &bytes, damage) {
                Ok(()) => {
                    self.device.trim_uploads();
                    return Ok(());
                }
                Err(err) => debug!("a new texture, as the old one takes no pixels: {err}"),
            }
        }
        let texture = (self.device).upload_for_app(&bytes, pixels.fourcc, pixels.size)?;
        let texture = ImportedTexture::from_2d(texture, opaque);
        self.textures.insert(id, texture);
        self.device.trim_uploads();
        Ok(())
    }

    /// At once, and only what [`GlDevice::copy_of`] can.
    fn take_over(&mut self, id: u64) -> Result<bool, RenderError> {
        let Some(of) = self.textures.get(&id) else {
            return Ok(false);
        };
        if !of.imported {
            return Ok(true);
        }
        let Some(copy) = self.device.copy_of(of)? else {
            return Ok(false);
        };
        self.textures.insert(id, copy);
        Ok(true)
    }

    fn retain(&mut self, keep: &dyn Fn(u64) -> bool) {
        self.textures.retain(|id, _| keep(*id));
    }

    fn picture_count(&self) -> usize {
        self.textures.len()
    }

    fn set_wallpaper(&mut self, wallpaper: Option<&Pixels<'_>>) -> Result<(), RenderError> {
        let texture = self.own(wallpaper, true);
        let (texture, done) = match texture {
            Ok(texture) => (texture, Ok(())),
            Err(err) => (None, Err(err)),
        };
        self.backend.set_wallpaper(texture);
        done
    }

    fn set_cursor(&mut self, cursor: Option<&Pixels<'_>>) -> Result<(), RenderError> {
        self.cursor = self.own(cursor, false)?;
        Ok(())
    }

    fn draw(
        &mut self,
        graph: &RenderGraph,
        buffer: &Dmabuf,
        age: u8,
        clear: LinearRgba,
    ) -> Result<(FrameStats, Option<Fence>), RenderError> {
        let mut buffer = buffer.clone();
        let (size, ten_bits) = (buffer.size(), is_10bit(buffer.format().code));
        let mut target = self.device.target_in(&mut buffer)?;
        self.backend.render_output_frame_with_options(
            &mut self.device,
            &mut target,
            graph,
            &self.textures,
            size,
            graph.kms_plan.scale,
            FirstRow::Top,
            clear,
            self.cursor.as_ref(),
            age,
            ten_bits,
        )
    }

    fn draw_pixels(&mut self, graph: &RenderGraph) -> Result<(FrameStats, RgbaFrame), RenderError> {
        self.with_textures(|gles, textures| gles.render_rgba(graph, textures))
    }

    fn draw_unread(&mut self, graph: &RenderGraph) -> Result<FrameStats, RenderError> {
        self.with_textures(|gles, textures| gles.render_frame(graph, textures))
    }

    fn capture(
        &mut self,
        graph: &RenderGraph,
        look: CaptureLook,
    ) -> Result<(FrameStats, RgbaFrame), RenderError> {
        let mut texture = self.device.new_target(look.size)?;
        let mut target = self.device.target(&mut texture)?;
        let mut rgba = Vec::new();
        // The pixels are here when this returns, so there is nothing to wait for.
        let (stats, _done) = self.backend.render_capture(
            &mut self.device,
            &mut target,
            graph,
            &self.textures,
            params(graph, look, FirstRow::Bottom),
            Some(&mut rgba),
        )?;
        let frame = RgbaFrame::from_rgba(look.size.0, look.size.1, rgba)
            .map_err(|e| RenderError::Backend(format!("a capture of another size: {e}")))?;
        Ok((stats, frame))
    }

    fn capture_into(
        &mut self,
        graph: &RenderGraph,
        look: CaptureLook,
        buffer: &Dmabuf,
    ) -> Result<Option<Fence>, RenderError> {
        let mut buffer = buffer.clone();
        let mut target = self.device.target_in(&mut buffer)?;
        let drawn = self.backend.render_capture(
            &mut self.device,
            &mut target,
            graph,
            &self.textures,
            params(graph, look, FirstRow::Top),
            None,
        );
        drawn.map(|(_, done)| done)
    }

    fn release_uploads(&mut self) -> Result<(), RenderError> {
        self.device.release_uploads();
        Ok(())
    }

    fn release_rebuildable(&mut self) -> Result<(), RenderError> {
        self.backend.release_rebuildable(&mut self.device)
    }

    fn trim(&mut self, idle_for: Duration) -> Result<(), RenderError> {
        self.backend.trim(&mut self.device, idle_for)?;
        self.device.free_unused()
    }

    fn memory(&self) -> RendererMemory {
        RendererMemory {
            renderer: self.backend.gpu_memory(),
            client_textures: ClientTextureMemory::of(&self.textures),
            ..RendererMemory::default()
        }
    }

    fn is_lost(&self) -> bool {
        self.device.is_lost()
    }
}

#[cfg(test)]
mod tests;
