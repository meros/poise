//! A nested Poise that draws with Vulkan. Vulkan draws into buffers from GBM, as it does for a
//! screen, and the window's GLES context copies them to the window. Without a GPU the frames go
//! through memory.

use std::os::fd::OwnedFd;

use poise_buffer::{Fourcc, Modifier};
use poise_math::YuvCoding;
use poise_render::VulkanDevicePreference;
use poise_render::{RenderGraph, RendererPreference, RendererSelectionReport};
use smithay::backend::allocator::dmabuf::AsDmabuf;
use smithay::backend::allocator::gbm::{GbmAllocator, GbmBuffer, GbmBufferFlags, GbmDevice};
use smithay::backend::allocator::{Slot, Swapchain};
use smithay::backend::drm::DrmDeviceFd;
use smithay::backend::renderer::gles::{GlesError, GlesRenderer, GlesTexture};
use smithay::backend::renderer::sync::SyncPoint;
use smithay::backend::renderer::{Frame, ImportDma, ImportMem, Renderer, Texture};
use smithay::backend::winit::WinitGraphicsBackend;
use smithay::utils::{DeviceFd, Rectangle, Transform};
use tracing::{info, warn};

use crate::nested::collect_graph_buffers;
use crate::renderer::{CaptureRenderer, VulkanScene, start_vulkan, sync_point, with_desc};
use crate::state::{PoiseState, render_node_of};

const FORMAT: Fourcc = Fourcc::Xrgb8888;

type Buffers = Swapchain<GbmAllocator<DrmDeviceFd>>;

pub(crate) struct VulkanWindow {
    pub scene: VulkanScene,
    /// `None`: frames go through memory.
    buffers: Option<Buffers>,
    /// What the window shows, which must not be drawn to.
    shown: Option<Slot<GbmBuffer>>,
}

impl VulkanWindow {
    /// The Vulkan renderer on the GPU that `renderer` draws the window with, when it is asked for
    /// and works.
    pub fn start(
        requested: RendererPreference,
        renderer: &GlesRenderer,
    ) -> (Option<Self>, RendererSelectionReport) {
        let node = render_node_of(renderer);
        let number = node
            .as_ref()
            .and_then(|path| std::fs::metadata(path).ok())
            .map(|meta| std::os::unix::fs::MetadataExt::rdev(&meta));
        let device = number.map_or(
            VulkanDevicePreference::Software,
            VulkanDevicePreference::RenderNode,
        );
        let (scene, report) = start_vulkan(requested, device);
        let window = scene.map(|scene| {
            let buffers = match node.map(|path| buffers(&path, &scene, renderer)) {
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
        window: &mut WinitGraphicsBackend<GlesRenderer>,
        state: &mut PoiseState,
        graph: &RenderGraph,
    ) -> Result<(), String> {
        self.scene.import_dmabufs(state, graph);
        let sampled = collect_graph_buffers(graph, state);
        let (picture, done) = if let Some(buffers) = &mut self.buffers {
            let scale = graph.kms_plan.scale;
            let pixels = |v: f32| (v * scale).round().max(1.0) as u32;
            buffers.resize(pixels(graph.output_rect.w), pixels(graph.output_rect.h));
            let slot = buffers
                .acquire()
                .map_err(|e| format!("no buffer for the window: {e}"))?
                .ok_or("every buffer of the window is in use")?;
            let dmabuf = slot
                .export()
                .map_err(|e| format!("the window's buffer has no dmabuf: {e}"))?;
            let vk = &mut self.scene.vk;
            let (stats, fence) = with_desc(&dmabuf, YuvCoding::default(), |desc| {
                vk.render_to_dmabuf(graph, desc, slot.age(), Vec::new())
            })
            .map_err(|e| e.to_string())?;
            buffers.submitted(&slot);
            state.scene.damage.add_rects(stats.copies_wait_at);
            self.shown = Some(slot);
            let picture = window
                .renderer()
                .import_dmabuf(&dmabuf, None)
                .map_err(|e| format!("the window cannot read the frame: {e}"))?;
            (picture, sync_point(fence))
        } else {
            let (stats, frame) = self
                .scene
                .vk
                .render_rgba_with_age(graph, 1)
                .map_err(|e| e.to_string())?;
            state.scene.damage.add_rects(stats.copies_wait_at);
            let size = (frame.width as i32, frame.height as i32).into();
            let picture = window
                .renderer()
                .import_memory(&frame.data, Fourcc::Abgr8888, size, false)
                .map_err(|e| format!("the window cannot take the frame: {e}"))?;
            (picture, SyncPoint::signaled())
        };
        let copied = copy_to_window(window, &picture, &done);
        // The clients get their buffers back when Vulkan has read them.
        if !state.retain_buffers_until_fence(sampled, &done) {
            let _ = done.wait();
        }
        copied
    }
}

fn copy_to_window(
    window: &mut WinitGraphicsBackend<GlesRenderer>,
    picture: &GlesTexture,
    done: &SyncPoint,
) -> Result<(), String> {
    let failed = |e: GlesError| format!("window: {e}");
    // Before the window is bound: the wait makes the context current without the window's surface.
    window.renderer().wait(done).map_err(failed)?;
    let size = window.window_size();
    let (renderer, mut target) = window.bind().map_err(|e| format!("window: {e}"))?;
    let mut copy = || {
        let mut frame = renderer.render(&mut target, size, Transform::Flipped180)?;
        let whole = picture.size();
        let at = Rectangle::from_size((whole.w, whole.h).into());
        frame.render_texture_from_to(
            picture,
            Rectangle::from_size(whole.to_f64()),
            at,
            &[at],
            &[at],
            Transform::Normal,
            1.0,
            None,
            &[],
        )?;
        frame.finish().map(|_| ())
    };
    copy().map_err(failed)
}

/// Buffers on the GPU at `node` that Vulkan can draw into and `renderer` can read.
fn buffers(
    node: &std::path::Path,
    scene: &VulkanScene,
    renderer: &GlesRenderer,
) -> Result<Buffers, String> {
    let readable = renderer.dmabuf_formats();
    let modifiers: Vec<Modifier> = scene
        .formats()
        .1
        .into_iter()
        .filter(|f| f.code == FORMAT && readable.contains(f))
        .map(|f| f.modifier)
        .collect();
    if modifiers.is_empty() {
        return Err(format!("no common modifier for {FORMAT:?}"));
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(node)
        .map_err(|e| format!("{}: {e}", node.display()))?;
    let fd = DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(file)));
    let gbm = GbmDevice::new(fd).map_err(|e| format!("GBM: {e}"))?;
    let allocator = GbmAllocator::new(gbm, GbmBufferFlags::RENDERING);
    Ok(Swapchain::new(allocator, 1, 1, FORMAT, modifiers))
}
