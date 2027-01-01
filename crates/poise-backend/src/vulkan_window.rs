//! A nested Poise that draws with Vulkan. Vulkan draws into buffers from GBM, as it does for a
//! screen, and the window's GLES context copies them to the window. Without a GPU the frames go
//! through memory.

use std::os::fd::OwnedFd;

use poise_buffer::{
    CardFile, Fence, Fourcc, GbmAllocator, GbmBuffer, GbmBufferFlags, GbmDevice, Layouts, Slot,
    Swapchain,
};
use poise_math::YuvCoding;
use poise_render::VulkanDevicePreference;
use poise_render::gles::{GlDevice, GlTarget, GlTexture};
use poise_render::{RenderGraph, RendererPreference, RendererSelectionReport};
use smithay::backend::winit::WinitGraphicsBackend;
use tracing::{info, warn};

use crate::nested::collect_graph_buffers;
use crate::renderer::{CaptureRenderer, VulkanScene, start_vulkan};
use crate::state::PoiseState;

const FORMAT: Fourcc = Fourcc::Xrgb8888;

type Buffers = Swapchain<GbmAllocator>;

pub(crate) struct VulkanWindow {
    pub scene: VulkanScene,
    /// `None`: frames go through memory.
    buffers: Option<Buffers>,
    /// What the window shows, which must not be drawn to.
    shown: Option<Slot<GbmBuffer>>,
}

impl VulkanWindow {
    /// The Vulkan renderer on the GPU that `device` draws the window with, when it is asked for
    /// and works.
    pub fn start(
        requested: RendererPreference,
        device: &GlDevice,
    ) -> (Option<Self>, RendererSelectionReport) {
        let node = device.render_node();
        let number = node
            .as_ref()
            .and_then(|path| std::fs::metadata(path).ok())
            .map(|meta| std::os::unix::fs::MetadataExt::rdev(&meta));
        let gpu = number.map_or(
            VulkanDevicePreference::Software,
            VulkanDevicePreference::RenderNode,
        );
        let (scene, report) = start_vulkan(requested, gpu);
        let window = scene.map(|scene| {
            let buffers = match node.map(|path| buffers(&path, &scene, device)) {
                Some(Ok(buffers)) => Some(buffers),
                Some(Err(err)) => {
                    warn!("no buffers that Vulkan and the window share, using memory: {err}");
                    None
                }
                None => None,
            };
            info!(shared = buffers.is_some(), "Vulkan frames for the window");
            Self {
                scene,
                buffers,
                shown: None,
            }
        });
        (window, report)
    }

    /// Draws `graph` and copies it to the window, which the caller then submits.
    pub fn draw(
        &mut self,
        window: &mut WinitGraphicsBackend<GlDevice>,
        state: &mut PoiseState,
        graph: &RenderGraph,
    ) -> Result<(), String> {
        self.scene.import_dmabufs(state, graph);
        let sampled = collect_graph_buffers(graph, state);
        let (picture, done) = if let Some(buffers) = &mut self.buffers {
            let scale = graph.kms_plan.scale;
            let pixels = |v: f32| (v * scale).round().max(1.0) as u32;
            buffers.resize((pixels(graph.output_rect.w), pixels(graph.output_rect.h)));
            let slot = buffers
                .acquire()
                .map_err(|e| format!("no buffer for the window: {e}"))?
                .ok_or("every buffer of the window is in use")?;
            let dmabuf = slot
                .export()
                .map_err(|e| format!("the window's buffer has no dmabuf: {e}"))?;
            let age = buffers.begin(&slot);
            let (stats, fence) = self
                .scene
                .vk
                .render_to_dmabuf(graph, &dmabuf, age, Vec::new())
                .map_err(|e| e.to_string())?;
            buffers.submitted(&slot);
            state.scene.damage.add_rects(stats.copies_wait_at);
            self.shown = Some(slot);
            let picture = window
                .renderer()
                .import(&dmabuf, YuvCoding::default(), true)
                .map_err(|e| format!("the window cannot read the frame: {e}"))?
                .texture;
            (picture, fence)
        } else {
            let (stats, frame) = self
                .scene
                .vk
                .render_rgba_with_age(graph, 1)
                .map_err(|e| e.to_string())?;
            state.scene.damage.add_rects(stats.copies_wait_at);
            let size = (frame.width, frame.height);
            let picture = window
                .renderer()
                .upload(&frame.data, Fourcc::Abgr8888, size)
                .map_err(|e| format!("the window cannot take the frame: {e}"))?;
            (picture, None)
        };
        let copied = copy_to_window(window, &picture, done.as_ref());
        // The clients get their buffers back when Vulkan has read them.
        state.retain_buffers_until_fence(sampled, done.as_ref());
        copied
    }
}

fn copy_to_window(
    window: &mut WinitGraphicsBackend<GlDevice>,
    picture: &GlTexture,
    done: Option<&Fence>,
) -> Result<(), String> {
    // Before the window is bound: the wait makes the context current without the window's surface.
    if let Some(done) = done {
        let waited = window.renderer().wait(done);
        waited.map_err(|e| e.to_string())?;
    }
    let size = window.window_size();
    let size = (size.w.max(0) as u32, size.h.max(0) as u32);
    let (device, target) = window.bind().map_err(|e| format!("window: {e}"))?;
    let shown = device.show(&mut GlTarget::from(target), size, picture);
    shown.map_err(|e| e.to_string())
}

/// Buffers on the GPU at `node` that Vulkan can draw into and `device` can read.
fn buffers(
    node: &std::path::Path,
    scene: &VulkanScene,
    device: &GlDevice,
) -> Result<Buffers, String> {
    let layouts = Layouts::for_format(FORMAT, &device.dmabuf_formats(), &scene.formats().1)
        .ok_or_else(|| format!("no common modifier for {FORMAT:?}"))?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(node)
        .map_err(|e| format!("{}: {e}", node.display()))?;
    let fd = CardFile::new(OwnedFd::from(file));
    let gbm = GbmDevice::new(fd).map_err(|e| format!("GBM: {e}"))?;
    let allocator = GbmAllocator::new(gbm, GbmBufferFlags::RENDERING);
    Ok(Swapchain::new(allocator, (1, 1), layouts))
}
