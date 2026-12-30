//! What the backends ask of a renderer, for GLES and for Vulkan: take the clients' buffers, draw a
//! frame, draw a capture.
//!
//! GLES keeps the clients' textures in [`PoiseState::gles_textures`]. The Vulkan renderer keeps its
//! own, and [`PoiseState::vulkan_textures`] says which of them are still wanted.
//!
//! `auto` is Vulkan on a real GPU, unless something speaks against it ([`crate::auto_renderer`]).
//! Vulkan is used only after it has drawn a frame. Otherwise GLES draws, and the log and the debug
//! dump say why ([`start_vulkan`]).

use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use poise_buffer::{Format as DrmFormat, FormatSet, Fourcc, Modifier};
use poise_math::{LinearRgba, Rect, YuvCoding};
use poise_render::gles::{
    CaptureParams, DEFAULT_CLEAR_LINEAR, GlesRenderBackend, OffscreenGlesRenderer,
};
use poise_render::wallpaper::{WallpaperSource, WallpaperWaker};
use poise_render::{
    ActiveRendererKind, CaptureLook, DmabufDesc, DmabufPlane, FrameStats, RenderError, RenderGraph,
    RendererPreference, RendererSelectionReport, RgbaFrame, VulkanDevicePreference,
    VulkanRenderBackend,
};
use poise_scene::SceneGraph;
use smithay::backend::allocator::Buffer as AllocatorBuffer;
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::sync::{Fence, Interrupted, SyncPoint};
use smithay::backend::renderer::utils::Buffer as RendererBuffer;
use smithay::backend::renderer::{Bind, Offscreen as _};
use smithay::reexports::wayland_server::protocol::wl_shm;
use smithay::utils::{Rectangle, Size, Transform};
use smithay::wayland::shm::with_buffer_contents;
use tracing::{info, warn};

use crate::memory_pressure::memory_pressure;
use crate::nested::{
    collect_graph_buffer_ids, collect_graph_buffers, ensure_graph_dmabufs_imported,
    flush_pending_shm_uploads_gles,
};
use crate::protocols::screencopy::{CaptureTextures, service_captures};
use crate::state::{PendingShmUpload, PoiseState, decode_shm_buffer_rgba};

/// Makes Vulkan fail for tests: `start` as if there were no device, `frame` as if its first frame
/// had failed, `lost` as if the device were lost now and then ([`LOST_IN_FRAME`]). What takes the
/// whole process down is in [`crate::auto_renderer`].
pub(crate) const FAIL_VARIABLE: &str = "POISE_VULKAN_FAIL";

/// Lets `auto` take a software Vulkan, so that tests without a GPU can go its way.
const AUTO_SOFTWARE_VARIABLE: &str = "POISE_TEST_AUTO_SOFTWARE";

/// With `POISE_VULKAN_FAIL=lost` every renderer loses its device in this frame of a screen: the
/// first loss makes a new one, the second goes over to GLES.
const LOST_IN_FRAME: u32 = 30;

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

/// Calls `f` with `dmabuf` as the Vulkan renderer wants it. `coding` is for video buffers.
pub(crate) fn with_desc<T>(
    dmabuf: &Dmabuf,
    coding: YuvCoding,
    f: impl FnOnce(&DmabufDesc<'_>) -> T,
) -> T {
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
        coding,
    })
}

/// The Vulkan renderer with the clients' buffers and the wallpaper.
pub struct VulkanScene {
    pub vk: VulkanRenderBackend,
    wallpaper: WallpaperSource,
    /// Which themed pointer the renderer has.
    cursor: Option<u64>,
    /// A frame for a screen failed, and why. Whatever it was, this renderer is not used again.
    pub(crate) failed: Option<String>,
    /// Frames until the device is lost, in a test.
    until_lost: Option<u32>,
    /// When it last looked for buffers that no frame shows.
    looked_for_unshown: Instant,
}

/// In milliseconds; not 0 in a test that cannot wait as long as [`unshown_kept`] says.
#[doc(hidden)]
pub static TEST_UNSHOWN_KEPT_MS: AtomicU64 = AtomicU64::new(0);

/// How often [`VulkanScene::forget_unshown`] looks.
const LOOK_FOR_UNSHOWN: Duration = Duration::from_secs(2);

/// How long the buffers of a window that no frame shows stay imported. While they do, its program
/// can hold up every frame (`VulkanRenderBackend::forget_unshown_dmabufs`), which happens when
/// memory is short. Otherwise a window that comes back soon costs nothing.
fn unshown_kept(memory_pressure: Option<f32>) -> Duration {
    const SHORT_OF_MEMORY: f32 = 1.0;
    if memory_pressure.is_some_and(|p| p >= SHORT_OF_MEMORY) {
        Duration::from_secs(10)
    } else {
        Duration::from_secs(5 * 60)
    }
}

/// Where a frame of a screen goes and what is behind it.
pub(crate) struct ScreenFrame<'a> {
    pub buffer: &'a Dmabuf,
    /// How many frames ago the buffer was drawn; 0 for a new one.
    pub age: u8,
    pub clear: LinearRgba,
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
            cursor: None,
            failed: None,
            until_lost: (fail == "lost").then_some(LOST_IN_FRAME),
            looked_for_unshown: Instant::now(),
        })
    }

    /// Draws a test frame into `buffer`, which is made as those of the screens are.
    pub(crate) fn prove(&mut self, buffer: &Dmabuf) -> Result<(), String> {
        let size = buffer.size();
        let output = Rect::new(0.0, 0.0, size.w as f32, size.h as f32);
        let graph = RenderGraph::compile(&SceneGraph::new(), output, vec![output]);
        let (_, fence) = with_desc(buffer, YuvCoding::default(), |desc| {
            self.vk.render_to_dmabuf(&graph, desc, 0, Vec::new())
        })
        .map_err(|e| format!("the first frame into a screen's buffer failed: {e}"))?;
        let _ = sync_point(fence).wait();
        self.vk.release_rebuildable();
        Ok(())
    }

    /// Draws `graph` into a screen's buffer. The answer signals when the picture is there. After an
    /// error [`Self::failed`] says why, and the caller goes on without this renderer.
    pub(crate) fn draw_screen(
        &mut self,
        graph: &RenderGraph,
        frame: &ScreenFrame<'_>,
    ) -> Result<(FrameStats, SyncPoint), String> {
        self.vk.clear_color = frame.clear;
        let lost = match &mut self.until_lost {
            Some(0) => true,
            Some(left) => {
                *left -= 1;
                false
            }
            None => false,
        };
        let drawn = if lost {
            Err(RenderError::Backend(format!("{FAIL_VARIABLE}=lost")))
        } else {
            with_desc(frame.buffer, YuvCoding::default(), |desc| {
                self.vk.render_to_dmabuf(graph, desc, frame.age, Vec::new())
            })
        };
        match drawn {
            Ok((stats, fence)) => Ok((stats, sync_point(fence))),
            Err(err) => {
                let why = err.to_string();
                self.failed = Some(why.clone());
                Err(why)
            }
        }
    }

    /// Gives the renderer the themed pointer `signature` stands for, unless it has it.
    pub(crate) fn set_cursor(
        &mut self,
        signature: u64,
        load: impl FnOnce() -> (u32, u32, Vec<u8>),
    ) {
        if self.cursor == Some(signature) {
            return;
        }
        let (w, h, rgba) = load();
        match self.vk.set_cursor_rgba(Some((w, h, &rgba))) {
            Ok(()) => self.cursor = Some(signature),
            Err(err) => warn!("failed to upload the software cursor: {err}"),
        }
    }

    /// Called from another thread when a wallpaper is ready to be drawn.
    pub(crate) fn set_wallpaper_waker(&mut self, waker: WallpaperWaker) {
        self.wallpaper.set_waker(waker);
    }

    /// The formats clients may send, and those captures can be drawn into.
    pub(crate) fn formats(&self) -> (FormatSet, FormatSet) {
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

    /// The debug dump's `gpu_memory` when this renderer draws.
    pub(crate) fn memory_json(&self) -> serde_json::Value {
        serde_json::json!({
            "renderer": self.vk.gpu_memory(),
            "client_textures": self.vk.client_texture_memory(),
            "allocated": self.vk.allocated_bytes(),
            "waiting_for_the_gpu": self.vk.retired_count(),
        })
    }

    /// Draws the damage of the next frame of the output for nobody to see, and waits for the GPU.
    pub(crate) fn draw_unread(
        &mut self,
        state: &mut PoiseState,
        graph: &RenderGraph,
    ) -> Result<FrameStats, RenderError> {
        self.import_dmabufs(state, graph);
        // Held until the GPU has read them.
        let shown = collect_graph_buffers(graph, state);
        let drawn = self.vk.render_unread(graph);
        drop(shown);
        drawn
    }

    /// Imports the dmabufs of `graph` that are not here yet. Returns the one that took longest.
    pub(crate) fn import_and_time(
        &mut self,
        state: &mut PoiseState,
        graph: &RenderGraph,
    ) -> Option<(u64, Duration)> {
        let mut slowest: Option<(u64, Duration)> = None;
        let mut needed = Vec::new();
        collect_graph_buffer_ids(graph, &mut needed);
        for id in needed {
            if state.vulkan_textures.contains(&id) {
                continue;
            }
            let Some((dmabuf, coding, opaque)) = state
                .committed_buffers
                .get(&id)
                .and_then(|rec| rec.dmabuf.clone().map(|d| (d, rec.coding, rec.opaque)))
            else {
                continue;
            };
            let started = Instant::now();
            let imported = with_desc(&dmabuf, coding, |desc| {
                self.vk.import_dmabuf(id, desc, opaque)
            });
            let took = started.elapsed();
            if slowest.is_none_or(|(_, longest)| took > longest) {
                slowest = Some((id, took));
            }
            match imported {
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
        self.forget_unshown(state, graph);
        slowest
    }

    /// Lets go of buffers that no frame has shown for a while, but those of `graph`.
    fn forget_unshown(&mut self, state: &mut PoiseState, graph: &RenderGraph) {
        if self.looked_for_unshown.elapsed() < LOOK_FOR_UNSHOWN {
            return;
        }
        self.looked_for_unshown = Instant::now();
        let mut keep = Vec::new();
        collect_graph_buffer_ids(graph, &mut keep);
        let after = match TEST_UNSHOWN_KEPT_MS.load(Ordering::Relaxed) {
            0 => unshown_kept(memory_pressure()),
            ms => Duration::from_millis(ms),
        };
        for id in self.vk.forget_unshown_dmabufs(after, &keep) {
            state.vulkan_textures.remove(&id);
        }
    }

    /// Gives back the memory of uploads while nothing is drawn.
    pub(crate) fn release_uploads(&mut self) {
        if let Err(err) = self.vk.release_uploads() {
            warn!("freeing upload memory failed: {err}");
        }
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

    /// Takes over the wallpaper that is due. With `wait` a new one is there afterwards; else the
    /// last one stays until it is ready ([`Self::set_wallpaper_waker`]).
    pub(crate) fn ensure_wallpaper(&mut self, state: &PoiseState, wait: bool) {
        let sizes = state.wallpaper_output_sizes();
        let Some(loaded) = self.wallpaper.update(state.wallpaper.as_ref(), sizes, wait) else {
            return;
        };
        let uploading = Instant::now();
        let pixels = loaded
            .as_ref()
            .map(|l| (l.size.0, l.size.1, l.pixels.as_slice()));
        match (self.vk.set_wallpaper_rgba(pixels), &loaded) {
            (Ok(()), Some(loaded)) => loaded.log_uploaded(uploading.elapsed()),
            (Ok(()), None) => {}
            (Err(err), _) => warn!("failed to upload the wallpaper: {err}"),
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
        let _ = self.import_and_time(state, graph);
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
                let drawn = with_desc(&dmabuf, YuvCoding::default(), |desc| {
                    self.vk.capture_to_dmabuf(shot.graph, look, desc)
                });
                let (_, fence) = drawn.map_err(|e| format!("dmabuf capture failed: {e}"))?;
                Ok(sync_point(fence))
            }
        }
    }
}

/// Whether `auto` may take a Vulkan that is not a real GPU.
pub(crate) fn auto_takes_software() -> bool {
    std::env::var_os(AUTO_SOFTWARE_VARIABLE).is_some()
}

/// Why `auto` is GLES on `device`, as far as that can be told without the Vulkan loader.
fn auto_refuses(device: VulkanDevicePreference) -> Option<String> {
    crate::auto_renderer::forbidden_by_file().or_else(|| {
        (device == VulkanDevicePreference::Software && !auto_takes_software())
            .then(|| "no GPU here, and `auto` takes no software Vulkan".to_string())
    })
}

/// The Vulkan renderer when `requested` allows it and it works, and what to tell about it. With
/// `None` the caller draws with GLES and completes the report.
pub(crate) fn start_vulkan(
    requested: RendererPreference,
    device: VulkanDevicePreference,
) -> (Option<VulkanScene>, RendererSelectionReport) {
    let mut report = report_gles(requested, "", None);
    // Not even looked for otherwise: the loader and the drivers it maps are not free.
    let device = match requested {
        RendererPreference::Gles => return (None, report),
        RendererPreference::Vulkan => device,
        RendererPreference::Auto => {
            if let Some(why) = auto_refuses(device) {
                info!("drawing with GLES: {why}");
                report.fallback_reason = Some(why);
                return (None, report);
            }
            match device {
                VulkanDevicePreference::Auto if !auto_takes_software() => {
                    VulkanDevicePreference::HardwareOnly
                }
                other => other,
            }
        }
    };
    let started = VulkanScene::start(device).and_then(|scene| {
        let caps = scene.vk.capabilities();
        let real = !caps.is_software && !caps.is_virtual;
        if requested == RendererPreference::Auto && !real && !auto_takes_software() {
            return Err(format!("{} is not a real GPU", caps.device_name));
        }
        Ok(scene)
    });
    match started {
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

/// The report of a renderer that GLES stands in for.
pub(crate) fn report_gles(
    requested: RendererPreference,
    device_name: &str,
    why: Option<String>,
) -> RendererSelectionReport {
    RendererSelectionReport {
        requested,
        active: ActiveRendererKind::Gles,
        device_name: device_name.to_string(),
        fallback_reason: why,
        supports_hdr10: false,
    }
}

/// What draws the screens.
pub(crate) enum ScreenRenderer<'a> {
    Gles {
        renderer: &'a mut GlesRenderer,
        backend: &'a mut GlesRenderBackend,
    },
    Vulkan(&'a mut VulkanScene),
}

impl<'a> ScreenRenderer<'a> {
    /// Vulkan where there is one, else GLES.
    pub fn new(
        vulkan: &'a mut Option<Box<VulkanScene>>,
        renderer: &'a mut GlesRenderer,
        backend: &'a mut GlesRenderBackend,
    ) -> Self {
        match vulkan {
            Some(scene) => Self::Vulkan(scene),
            None => Self::Gles { renderer, backend },
        }
    }

    /// This renderer is of no use any more.
    pub fn failed(&self) -> bool {
        matches!(self, Self::Vulkan(scene) if scene.failed.is_some())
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

    /// Gives back the memory of uploads while nothing is drawn.
    pub(crate) fn release_uploads(&mut self) {
        match self {
            Self::Gles(gles) => poise_render::gles::release_uploads(&mut gles.renderer),
            Self::Vulkan(scene) => scene.release_uploads(),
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
            Self::Vulkan(scene) => scene.ensure_wallpaper(state, true),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffers_nobody_sees_go_sooner_when_memory_is_short() {
        assert_eq!(unshown_kept(Some(4.5)), Duration::from_secs(10));
        assert_eq!(unshown_kept(Some(0.2)), Duration::from_secs(300));
        assert_eq!(unshown_kept(None), Duration::from_secs(300));
    }
}
