//! [`VulkanRenderBackend`] as a [`Renderer`].

use std::time::Duration;

use poise_buffer::{Dmabuf, Fence, FormatSet};
use poise_math::{LinearRgba, YuvCoding};

use super::VulkanRenderBackend;
use crate::backend::{ActiveRendererKind, FrameStats, RenderError};
use crate::graph::RenderGraph;
use crate::png::RgbaFrame;
use crate::renderer::{CaptureLook, PixelRect, Pixels, Renderer, RendererMemory};

/// A picture of Poise's own, as its size and its bytes.
fn own<'a>(picture: Option<&Pixels<'a>>) -> Option<(u32, u32, &'a [u8])> {
    picture.map(|p| (p.size.0, p.size.1, p.bytes))
}

impl Renderer for VulkanRenderBackend {
    fn kind(&self) -> ActiveRendererKind {
        ActiveRendererKind::Vulkan
    }

    fn device_name(&self) -> &str {
        &self.capabilities().device_name
    }

    fn render_node(&self) -> Option<u64> {
        self.capabilities().render_node
    }

    fn dmabuf_formats(&self) -> FormatSet {
        self.dmabuf_formats()
    }

    fn dmabuf_render_formats(&self) -> FormatSet {
        self.dmabuf_render_formats()
    }

    fn import(
        &mut self,
        id: u64,
        dmabuf: &Dmabuf,
        coding: YuvCoding,
        opaque: bool,
    ) -> Result<(), RenderError> {
        self.import_dmabuf(id, dmabuf, coding, opaque)
    }

    fn upload(
        &mut self,
        id: u64,
        pixels: &Pixels<'_>,
        damage: &[PixelRect],
        opaque: bool,
    ) -> Result<(), RenderError> {
        self.upload_shm(id, pixels, damage, opaque)
    }

    fn take_over(&mut self, id: u64) -> Result<bool, RenderError> {
        Ok(self.take_over(id))
    }

    fn retain(&mut self, keep: &dyn Fn(u64) -> bool) {
        self.retain_textures(keep);
    }

    fn picture_count(&self) -> usize {
        self.texture_count()
    }

    fn forget_unshown(&mut self, after: Duration, keep: &[u64]) -> Vec<u64> {
        self.forget_unshown_dmabufs(after, keep)
    }

    fn set_wallpaper(&mut self, wallpaper: Option<&Pixels<'_>>) -> Result<(), RenderError> {
        self.set_wallpaper_rgba(own(wallpaper))
    }

    fn set_cursor(&mut self, cursor: Option<&Pixels<'_>>) -> Result<(), RenderError> {
        self.set_cursor_rgba(own(cursor))
    }

    fn draw(
        &mut self,
        graph: &RenderGraph,
        buffer: &Dmabuf,
        age: u8,
        clear: LinearRgba,
    ) -> Result<(FrameStats, Option<Fence>), RenderError> {
        self.clear_color = clear;
        self.render_to_dmabuf(graph, buffer, age, Vec::new())
    }

    fn draw_pixels(&mut self, graph: &RenderGraph) -> Result<(FrameStats, RgbaFrame), RenderError> {
        self.render_rgba_with_age(graph, 1)
    }

    fn draw_unread(&mut self, graph: &RenderGraph) -> Result<FrameStats, RenderError> {
        self.render_unread(graph)
    }

    fn capture(
        &mut self,
        graph: &RenderGraph,
        look: CaptureLook,
    ) -> Result<(FrameStats, RgbaFrame), RenderError> {
        self.capture_rgba(graph, look)
    }

    fn capture_into(
        &mut self,
        graph: &RenderGraph,
        look: CaptureLook,
        buffer: &Dmabuf,
    ) -> Result<Option<Fence>, RenderError> {
        self.capture_to_dmabuf(graph, look, buffer)
            .map(|(_, done)| done)
    }

    fn release_uploads(&mut self) -> Result<(), RenderError> {
        self.release_uploads()
    }

    fn release_rebuildable(&mut self) -> Result<(), RenderError> {
        self.release_rebuildable();
        Ok(())
    }

    fn trim(&mut self, idle_for: Duration) -> Result<(), RenderError> {
        self.trim(idle_for)
    }

    fn memory(&self) -> RendererMemory {
        RendererMemory {
            renderer: self.gpu_memory(),
            client_textures: self.client_texture_memory(),
            allocated: Some(self.allocated_bytes()),
            waiting_for_the_gpu: Some(self.retired_count()),
        }
    }

    fn is_lost(&self) -> bool {
        self.is_broken()
    }
}
