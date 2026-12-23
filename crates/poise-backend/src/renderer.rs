//! What the backends ask of a renderer, for GLES and for Vulkan: take the clients' buffers, draw a
//! frame, draw a capture.
//!
//! GLES keeps the clients' textures in [`PoiseState::gles_textures`]. The Vulkan renderer keeps its
//! own, and [`PoiseState::vulkan_textures`] says which of them are still wanted.
//!
//! Vulkan is used only when it is asked for (`--renderer vulkan`), and only after it has drawn a
//! frame. Otherwise GLES draws, and the log and the debug dump say why ([`start_vulkan`]).

use std::os::fd::{AsRawFd, OwnedFd};

use poise_math::{LinearRgba, Rect};
use poise_render::gles::{
    CaptureParams, DEFAULT_CLEAR_LINEAR, GlesRenderBackend, OffscreenGlesRenderer,
};
use poise_render::wallpaper::{WallpaperPixels, WallpaperSource};
use poise_render::{
    ActiveRendererKind, CaptureLook, DmabufDesc, DmabufPlane, FrameStats, RenderError, RenderGraph,
    RendererPreference, RendererSelectionReport, RgbaFrame, VulkanDevicePreference,
    VulkanRenderBackend,
};
use poise_scene::SceneGraph;
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::allocator::{
    Buffer as AllocatorBuffer, Format as DrmFormat, Fourcc, Modifier,
};
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::sync::{Fence, Interrupted, SyncPoint};
use smithay::backend::renderer::utils::Buffer as RendererBuffer;
use smithay::backend::renderer::{Bind, Offscreen as _};
use smithay::reexports::wayland_server::protocol::wl_shm;
use smithay::utils::{Rectangle, Size, Transform};
use smithay::wayland::shm::with_buffer_contents;
use tracing::{info, warn};

use crate::nested::{
    collect_graph_buffer_ids, collect_graph_buffers, ensure_graph_dmabufs_imported,
    flush_pending_shm_uploads_gles,
};
use crate::protocols::screencopy::{CaptureTextures, service_captures};
use crate::state::{PendingShmUpload, PoiseState, decode_shm_buffer_rgba};

/// Makes Vulkan fail for tests: `start` as if there were no device, `frame` as if its first frame
/// had failed.
const FAIL_VARIABLE: &str = "POISE_VULKAN_FAIL";

/// A picture to draw for a screen capture.
pub struct Shot<'a> {
    pub graph: &'a RenderGraph,
    pub clear: LinearRgba,
    pub wallpaper: bool,
    pub size: (u32, u32),
    pub scale: f32,
}

/// Where a capture goes.
pub enum ShotTarget<'a> {
    /// RGBA pixels, the top row first.
    Pixels(&'a mut Vec<u8>),
    Dmabuf(Dmabuf),
}

/// Draws captures. [`service_captures`] works with either renderer through this.
pub trait CaptureRenderer {
    /// Makes the client DMA-BUFs in `graph` ready to be drawn.
    fn import_dmabufs(&mut self, state: &mut PoiseState, graph: &RenderGraph);

    /// Draws `shot`. The picture is there once the answer has signalled.
    fn capture(
        &mut self,
        state: &PoiseState,
        shot: &Shot<'_>,
        target: ShotTarget<'_>,
    ) -> Result<SyncPoint, String>;
}

/// The GLES renderer and the textures it draws with.
pub struct GlesScene<'a> {
    pub renderer: &'a mut GlesRenderer,
    pub backend: &'a mut GlesRenderBackend,
    pub textures: CaptureTextures<'a>,
}

impl CaptureRenderer for GlesScene<'_> {
    fn import_dmabufs(&mut self, state: &mut PoiseState, graph: &RenderGraph) {
        if matches!(self.textures, CaptureTextures::State) {
            ensure_graph_dmabufs_imported(self.renderer, state, graph);
        }
    }

    fn capture(
        &mut self,
        state: &PoiseState,
        shot: &Shot<'_>,
        target: ShotTarget<'_>,
    ) -> Result<SyncPoint, String> {
        let textures = match &self.textures {
            CaptureTextures::State => &state.gles_textures,
            CaptureTextures::External(map) => *map,
        };
        let size = (shot.size.0 as i32, shot.size.1 as i32);
        let params = |transform| CaptureParams {
            physical_size: size.into(),
            scale: shot.scale,
            transform,
            clear_color: shot.clear,
            draw_wallpaper: shot.wallpaper,
        };
        match target {
            ShotTarget::Pixels(rgba) => {
                let mut tex: GlesTexture = self
                    .renderer
                    .create_buffer(Fourcc::Abgr8888, Size::from(size))
                    .map_err(|e| format!("capture target alloc failed: {e}"))?;
                let mut target = self
                    .renderer
                    .bind(&mut tex)
                    .map_err(|e| format!("capture target bind failed: {e}"))?;
                // Readback already happened inside the GL context, so the fence is complete.
                let _done = self
                    .backend
                    .render_capture(
                        self.renderer,
                        &mut target,
                        shot.graph,
                        textures,
                        params(Transform::Flipped180),
                        Some(rgba),
                    )
                    .map_err(|e| format!("capture render failed: {e}"))?;
                Ok(SyncPoint::signaled())
            }
            ShotTarget::Dmabuf(mut dmabuf) => {
                let mut target = self
                    .renderer
                    .bind(&mut dmabuf)
                    .map_err(|e| format!("dmabuf capture bind failed: {e}"))?;
                self.backend
                    .render_capture(
                        self.renderer,
                        &mut target,
                        shot.graph,
                        textures,
                        params(Transform::Normal),
                        None,
                    )
                    .map(|(_, sync)| sync)
                    .map_err(|e| format!("dmabuf capture render failed: {e}"))
            }
        }
    }
}

/// A sync_file.
#[derive(Debug)]
struct FileFence(OwnedFd);

impl FileFence {
    fn poll(&self, timeout_ms: libc::c_int) -> Result<bool, Interrupted> {
        let mut poll = libc::pollfd {
            fd: self.0.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd.
        match unsafe { libc::poll(&raw mut poll, 1, timeout_ms) } {
            n if n < 0 => Err(Interrupted),
            n => Ok(n > 0),
        }
    }
}

impl Fence for FileFence {
    fn is_signaled(&self) -> bool {
        self.poll(0).unwrap_or(false)
    }

    fn wait(&self) -> Result<(), Interrupted> {
        self.poll(-1).map(|_| ())
    }

    fn is_exportable(&self) -> bool {
        true
    }

    fn export(&self) -> Option<OwnedFd> {
        self.0.try_clone().ok()
    }
}

/// What `render_to_dmabuf` and its like return, for Smithay.
pub(crate) fn sync_point(fence: Option<OwnedFd>) -> SyncPoint {
    fence.map_or_else(SyncPoint::signaled, |fd| FileFence(fd).into())
}

/// Calls `f` with `dmabuf` as the Vulkan renderer wants it.
pub(crate) fn with_desc<T>(dmabuf: &Dmabuf, f: impl FnOnce(&DmabufDesc<'_>) -> T) -> T {
    let format = dmabuf.format();
    f(&DmabufDesc {
        width: dmabuf.width(),
        height: dmabuf.height(),
        fourcc: format.code as u32,
        modifier: format.modifier.into(),
        planes: dmabuf
            .handles()
            .zip(dmabuf.offsets().zip(dmabuf.strides()))
            .map(|(fd, (offset, stride))| DmabufPlane { fd, offset, stride })
            .collect(),
        y_inverted: dmabuf.y_inverted(),
    })
}

/// The Vulkan renderer with the clients' buffers and the wallpaper.
pub struct VulkanScene {
    pub vk: VulkanRenderBackend,
    wallpaper: WallpaperSource,
}

impl VulkanScene {
    /// Opens the device and draws a first frame, so that a driver that cannot do it is found out
    /// here and not on the screen.
    fn start(device: VulkanDevicePreference) -> Result<Self, String> {
        let fail = std::env::var(FAIL_VARIABLE).unwrap_or_default();
        if fail == "start" {
            return Err(format!("{FAIL_VARIABLE}=start"));
        }
        let mut vk = VulkanRenderBackend::new(device).map_err(|e| e.to_string())?;
        let output = Rect::new(0.0, 0.0, 64.0, 64.0);
        let graph = RenderGraph::compile(&SceneGraph::new(), output, vec![output]);
        vk.render_rgba(&graph)
            .map_err(|e| format!("the first frame failed: {e}"))?;
        if fail == "frame" {
            return Err(format!("the first frame failed: {FAIL_VARIABLE}=frame"));
        }
        vk.release_rebuildable();
        Ok(Self {
            vk,
            wallpaper: WallpaperSource::default(),
        })
    }

    /// The formats clients may send, and those captures can be drawn into.
    pub(crate) fn formats(&self) -> (Vec<DrmFormat>, Vec<DrmFormat>) {
        let list = |wanted: fn(&poise_render::DmabufFormat) -> bool| {
            self.vk
                .dmabuf_formats()
                .iter()
                .filter(|f| wanted(f))
                .filter_map(|f| {
                    Some(DrmFormat {
                        code: Fourcc::try_from(f.fourcc).ok()?,
                        modifier: Modifier::from(f.modifier),
                    })
                })
                .collect()
        };
        (list(|f| f.sampled), list(|f| f.target))
    }

    /// Uploads what clients have committed in shared memory, and lets go of what is gone.
    pub(crate) fn flush_uploads(&mut self, state: &mut PoiseState) {
        if self.vk.texture_count() != state.vulkan_textures.len() {
            let wanted = &state.vulkan_textures;
            self.vk.retain_textures(|id| wanted.contains(&id));
        }
        if state.pending_shm_uploads.is_empty() {
            return;
        }
        for upload in std::mem::take(&mut state.pending_shm_uploads) {
            let id = upload.buffer_id();
            let done = match &upload {
                PendingShmUpload::SinglePixel { opaque, rgba, .. } => {
                    self.vk.import_rgba8(id, 1, 1, rgba, *opaque)
                }
                PendingShmUpload::Shm {
                    reuse_existing,
                    opaque,
                    buffer,
                    damage_rects,
                    ..
                } => {
                    let damage: &[_] = if *reuse_existing { damage_rects } else { &[] };
                    self.upload_shm(id, buffer, damage, *opaque)
                }
            };
            match done {
                Ok(()) => {
                    state.vulkan_textures.insert(id);
                }
                Err(err) => {
                    state.vulkan_textures.remove(&id);
                    warn!("a client's buffer could not be uploaded: {err}");
                }
            }
        }
        state.prune_unused_textures();
    }

    fn upload_shm(
        &mut self,
        id: u64,
        buffer: &RendererBuffer,
        damage: &[Rectangle<i32, smithay::utils::Buffer>],
        opaque: bool,
    ) -> Result<(), RenderError> {
        let mut done = None;
        let _ = with_buffer_contents(buffer, |ptr, len, spec| {
            let fourcc = match spec.format {
                wl_shm::Format::Argb8888 => Fourcc::Argb8888,
                wl_shm::Format::Xrgb8888 => Fourcc::Xrgb8888,
                wl_shm::Format::Abgr8888 => Fourcc::Abgr8888,
                wl_shm::Format::Xbgr8888 => Fourcc::Xbgr8888,
                _ => return,
            };
            let (Ok(w), Ok(h), Ok(stride), Ok(offset)) = (
                u32::try_from(spec.width),
                u32::try_from(spec.height),
                usize::try_from(spec.stride),
                usize::try_from(spec.offset),
            ) else {
                return;
            };
            let Some(rest) = len.checked_sub(offset) else {
                return;
            };
            let bounds = Rectangle::from_size((spec.width, spec.height).into());
            let damage: Vec<_> = damage
                .iter()
                .filter_map(|r| r.intersection(bounds))
                .filter(|r| r.size.w > 0 && r.size.h > 0)
                .map(|r| {
                    let (x, y, w, h) = (r.loc.x, r.loc.y, r.size.w, r.size.h);
                    (x as u32, y as u32, w as u32, h as u32)
                })
                .collect();
            // SAFETY: `with_buffer_contents` guarantees that `ptr` is valid for `len` bytes.
            let pixels = unsafe { std::slice::from_raw_parts(ptr.add(offset), rest) };
            let size = (w, h);
            done =
                Some(
                    self.vk
                        .upload_shm(id, fourcc as u32, size, stride, pixels, &damage, opaque),
                );
        });
        match done {
            Some(Ok(())) => Ok(()),
            // Another format, or one this device cannot sample.
            other => match decode_shm_buffer_rgba(buffer) {
                Some(f) => self.vk.import_rgba8(id, f.width, f.height, &f.data, opaque),
                None => other.unwrap_or_else(|| {
                    Err(RenderError::Backend("an unreadable shm buffer".to_string()))
                }),
            },
        }
    }

    pub(crate) fn ensure_wallpaper(&mut self, state: &PoiseState) {
        let sizes = state.wallpaper_output_sizes();
        let Some(change) = self.wallpaper.update(state.wallpaper.as_ref(), sizes) else {
            return;
        };
        let pixels = change
            .as_ref()
            .map(|WallpaperPixels { pixels, size }| (size.0, size.1, pixels.as_slice()));
        if let Err(err) = self.vk.set_wallpaper_rgba(pixels) {
            warn!("failed to upload the wallpaper: {err}");
        }
    }

    /// `graph` as pixels, without a trace in the frames of its output.
    pub(crate) fn picture(
        &mut self,
        graph: &RenderGraph,
    ) -> Result<(FrameStats, RgbaFrame), RenderError> {
        let scale = graph.kms_plan.scale;
        let pixels = |v: f32| (v * scale).round().max(1.0) as u32;
        let look = CaptureLook {
            clear_color: DEFAULT_CLEAR_LINEAR,
            wallpaper: true,
            size: (pixels(graph.output_rect.w), pixels(graph.output_rect.h)),
        };
        self.vk.capture_rgba(graph, look)
    }
}

impl CaptureRenderer for VulkanScene {
    fn import_dmabufs(&mut self, state: &mut PoiseState, graph: &RenderGraph) {
        let mut needed = Vec::new();
        collect_graph_buffer_ids(graph, &mut needed);
        for id in needed {
            if state.vulkan_textures.contains(&id) {
                continue;
            }
            let Some((dmabuf, opaque)) = state
                .committed_buffers
                .get(&id)
                .and_then(|rec| rec.dmabuf.clone().map(|d| (d, rec.opaque)))
            else {
                continue;
            };
            match with_desc(&dmabuf, |desc| self.vk.import_dmabuf(id, desc, opaque)) {
                Ok(()) => {
                    state.vulkan_textures.insert(id);
                    state.pending_dmabuf_imports.retain(|p| p.buffer_id != id);
                    if state.imported_dmabufs.insert(dmabuf.weak()) {
                        state.dmabuf_imports += 1;
                        state.imported_dmabufs.retain(|d| !d.is_gone());
                    }
                }
                Err(err) => warn!(id, "a client's dmabuf could not be imported: {err}"),
            }
        }
    }

    fn capture(
        &mut self,
        _state: &PoiseState,
        shot: &Shot<'_>,
        target: ShotTarget<'_>,
    ) -> Result<SyncPoint, String> {
        let look = CaptureLook {
            clear_color: shot.clear,
            wallpaper: shot.wallpaper,
            size: shot.size,
        };
        match target {
            ShotTarget::Pixels(rgba) => {
                let drawn = self.vk.capture_rgba(shot.graph, look);
                *rgba = drawn.map_err(|e| format!("capture failed: {e}"))?.1.data;
                Ok(SyncPoint::signaled())
            }
            ShotTarget::Dmabuf(dmabuf) => {
                let drawn = with_desc(&dmabuf, |desc| {
                    self.vk.capture_to_dmabuf(shot.graph, look, desc)
                });
                let (_, fence) = drawn.map_err(|e| format!("dmabuf capture failed: {e}"))?;
                Ok(sync_point(fence))
            }
        }
    }
}

/// The Vulkan renderer when `requested` asks for it and it works, and what to tell about it. With
/// `None` the caller draws with GLES and completes the report.
pub(crate) fn start_vulkan(
    requested: RendererPreference,
    device: VulkanDevicePreference,
) -> (Option<VulkanScene>, RendererSelectionReport) {
    let mut report = RendererSelectionReport {
        requested,
        active: ActiveRendererKind::Gles,
        device_name: String::new(),
        fallback_reason: None,
        supports_hdr10: false,
    };
    // Not even looked for otherwise: the loader and the drivers it maps are not free.
    if requested != RendererPreference::Vulkan {
        return (None, report);
    }
    match VulkanScene::start(device) {
        Ok(scene) => {
            let caps = scene.vk.capabilities();
            report.active = ActiveRendererKind::Vulkan;
            report.device_name.clone_from(&caps.device_name);
            report.supports_hdr10 = caps.supports_hdr10_format;
            info!(device = %report.device_name, "drawing with Vulkan");
            (Some(scene), report)
        }
        Err(err) => {
            warn!("Vulkan cannot draw here, using GLES: {err}");
            report.fallback_reason = Some(err);
            (None, report)
        }
    }
}

/// A renderer without a window or a screen.
pub enum Offscreen {
    Gles(Box<OffscreenGlesRenderer>),
    Vulkan(Box<VulkanScene>),
}

impl Offscreen {
    /// The Vulkan renderer when it is asked for and works, else what `gles` makes.
    pub(crate) fn start(
        requested: RendererPreference,
        device: VulkanDevicePreference,
        gles: impl FnOnce() -> Result<OffscreenGlesRenderer, RenderError>,
    ) -> Result<(Self, RendererSelectionReport), RenderError> {
        let (vulkan, mut report) = start_vulkan(requested, device);
        if let Some(scene) = vulkan {
            return Ok((Self::Vulkan(Box::new(scene)), report));
        }
        let gles = gles()?;
        report.device_name = gles.gl_renderer_name().to_string();
        Ok((Self::Gles(Box::new(gles)), report))
    }

    pub(crate) fn device_name(&self) -> &str {
        match self {
            Self::Gles(gles) => gles.gl_renderer_name(),
            Self::Vulkan(scene) => &scene.vk.capabilities().device_name,
        }
    }

    pub(crate) fn flush_uploads(&mut self, state: &mut PoiseState) {
        match self {
            Self::Gles(gles) => flush_pending_shm_uploads_gles(&mut gles.renderer, state),
            Self::Vulkan(scene) => scene.flush_uploads(state),
        }
    }

    pub(crate) fn ensure_wallpaper(&mut self, state: &PoiseState) {
        match self {
            Self::Gles(gles) => gles.backend.ensure_wallpaper(
                &mut gles.renderer,
                state.wallpaper.as_ref(),
                state.wallpaper_output_sizes(),
            ),
            Self::Vulkan(scene) => scene.ensure_wallpaper(state),
        }
    }

    pub(crate) fn service_captures(&mut self, state: &mut PoiseState) {
        match self {
            Self::Gles(gles) => {
                let mut scene = GlesScene {
                    renderer: &mut gles.renderer,
                    backend: &mut gles.backend,
                    textures: CaptureTextures::State,
                };
                service_captures(state, &mut scene);
            }
            Self::Vulkan(scene) => service_captures(state, &mut **scene),
        }
    }

    /// Draws the damage of the next frame of the output, and returns the whole picture.
    pub(crate) fn draw(
        &mut self,
        state: &mut PoiseState,
        graph: &RenderGraph,
    ) -> Result<(FrameStats, RgbaFrame), RenderError> {
        match self {
            Self::Gles(gles) => {
                ensure_graph_dmabufs_imported(&mut gles.renderer, state, graph);
                let shown = collect_graph_buffers(graph, state);
                let drawn = gles.render_rgba(graph, &state.gles_textures);
                drop(shown);
                drawn
            }
            Self::Vulkan(scene) => {
                scene.import_dmabufs(state, graph);
                // Held until the pixels are here, which is after the GPU has read them.
                let shown = collect_graph_buffers(graph, state);
                let drawn = scene.vk.render_rgba_with_age(graph, 1);
                drop(shown);
                drawn
            }
        }
    }
}
