//! What draws for a backend: a renderer, GLES or Vulkan, with what Poise keeps beside it
//! ([`Scene`]). Nothing here asks which of the two it is.
//!
//! The renderer keeps the clients' pictures, and [`PoiseState::pictures`] says which of them are
//! still wanted.
//!
//! `auto` is Vulkan on a real GPU, unless something speaks against it ([`crate::auto_renderer`]).
//! Vulkan is used only after it has drawn a frame. On a screen [`crate::recovery`] says what draws
//! otherwise; without one GLES does, and the log and the debug
//! dump say why ([`start_vulkan`]).

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use poise_buffer::{Dmabuf, Fence, Fourcc};
use poise_math::{LinearRgba, Rect};
use poise_render::card_reader::CardReader;
use poise_render::gles::{DEFAULT_CLEAR_LINEAR, GlesRenderer};
use poise_render::wallpaper::{WallpaperSource, WallpaperWaker};
use poise_render::{
    ActiveRendererKind, CaptureLook, FrameStats, PixelRect, Pixels, RenderError, RenderGraph,
    Renderer, RendererPreference, RendererSelectionReport, RgbaFrame, VulkanDevicePreference,
    VulkanRenderBackend,
};
use poise_scene::SceneGraph;
use smithay::backend::renderer::utils::Buffer as RendererBuffer;
use smithay::reexports::wayland_server::protocol::wl_shm;
use smithay::utils::Rectangle;
use smithay::wayland::shm::with_buffer_contents;
use tracing::{info, warn};

use crate::clock;
use crate::memory_pressure::memory_pressure;
use crate::nested::collect_graph_buffers;
use crate::state::{PendingShmUpload, PoiseState, decode_shm_buffer_rgba};

/// Makes Vulkan fail for tests: `start` as if there were no device, `frame` as if its first frame
/// had failed, `lost` as if the device were lost now and then ([`LOST_IN_FRAME`]). What takes the
/// whole process down is in [`crate::auto_renderer`].
pub(crate) const FAIL_VARIABLE: &str = "POISE_VULKAN_FAIL";

/// Lets `auto` take a software Vulkan, so that tests without a GPU can go its way.
const AUTO_SOFTWARE_VARIABLE: &str = "POISE_TEST_AUTO_SOFTWARE";

/// With `POISE_VULKAN_FAIL=lost` every renderer loses its device in this frame of a screen: the
/// first loss makes a new one, the second goes over to software.
const LOST_IN_FRAME: u32 = 30;

/// A renderer with the wallpaper, the pointer and the clients' buffers that it draws.
///
/// `R` is a renderer, or any of them: a `&mut Scene<GlesRenderer>` is a `&mut AnyScene` where one is
/// asked for.
pub struct Scene<R: ?Sized> {
    wallpaper: WallpaperSource,
    /// Which themed pointer the renderer has.
    cursor: Option<u64>,
    /// Another renderer takes over when a frame for a screen fails.
    replaceable: bool,
    /// A frame for a screen failed, and why. Whatever it was, this renderer is not used again.
    pub(crate) failed: Option<String>,
    /// Frames until the device is lost, in a test.
    until_lost: Option<u32>,
    /// When it last looked for buffers that no frame shows.
    looked_for_unshown: Instant,
    /// Reads what the apps drew on the card, for a renderer that cannot read it itself.
    pub(crate) reader: Option<CardReader>,
    pub renderer: R,
}

/// A scene that either renderer draws.
pub type AnyScene = Scene<dyn Renderer>;
pub(crate) type GlesScene = Scene<GlesRenderer>;
pub(crate) type VulkanScene = Scene<VulkanRenderBackend>;

/// In milliseconds; not 0 in a test that cannot wait as long as [`unshown_kept`] says.
#[doc(hidden)]
pub static TEST_UNSHOWN_KEPT_MS: AtomicU64 = AtomicU64::new(0);

/// How often [`Scene::forget_unshown`] looks.
const LOOK_FOR_UNSHOWN: Duration = Duration::from_secs(2);

/// How long the buffers of a window that no frame shows stay imported. While they do, its program
/// can hold up every frame ([`Renderer::forget_unshown`]), which happens when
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
    /// Opens the card's device and draws a first frame, so that a driver that cannot do it is found
    /// out here and not on the screen.
    pub(crate) fn start(device: VulkanDevicePreference) -> Result<Self, String> {
        Self::start_or(device, &std::env::var(FAIL_VARIABLE).unwrap_or_default())
    }

    /// The same on the processor. This stands in for a card that fails, so no test makes it fail.
    pub(crate) fn start_software() -> Result<Self, String> {
        Self::start_or(VulkanDevicePreference::Software, "")
    }

    fn start_or(device: VulkanDevicePreference, fail: &str) -> Result<Self, String> {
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
            replaceable: true,
            until_lost: (fail == "lost").then_some(LOST_IN_FRAME),
            ..Self::new(vk)
        })
    }
}

impl<R> Scene<R> {
    pub(crate) fn new(renderer: R) -> Self {
        Self {
            wallpaper: WallpaperSource::default(),
            cursor: None,
            replaceable: false,
            failed: None,
            until_lost: None,
            looked_for_unshown: clock::now(),
            reader: None,
            renderer,
        }
    }
}

impl<R: Renderer + ?Sized> Scene<R> {
    /// Draws a test frame into `buffer`, which is made as those of the screens are.
    pub(crate) fn prove(&mut self, buffer: &Dmabuf) -> Result<(), String> {
        let size = buffer.size();
        let output = Rect::new(0.0, 0.0, size.0 as f32, size.1 as f32);
        let graph = RenderGraph::compile(&SceneGraph::new(), output, vec![output]);
        let (_, fence) = (self.renderer)
            .draw(&graph, buffer, 0, DEFAULT_CLEAR_LINEAR)
            .map_err(|e| format!("the first frame into a screen's buffer failed: {e}"))?;
        let _ = fence.map(|fence| fence.wait());
        let freed = self.renderer.release_rebuildable();
        freed.map_err(|e| e.to_string())
    }

    /// Draws `graph` into a screen's buffer. The fence signals when the picture is there; `None` when
    /// it is already. When [`Self::failed`] says why after an error, the caller goes on without this
    /// renderer.
    pub(crate) fn draw_screen(
        &mut self,
        graph: &RenderGraph,
        frame: &ScreenFrame<'_>,
    ) -> Result<(FrameStats, Option<Fence>), String> {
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
            (self.renderer).draw(graph, frame.buffer, frame.age, frame.clear)
        };
        drawn.map_err(|err| {
            let why = err.to_string();
            if self.replaceable {
                self.failed = Some(why.clone());
            }
            why
        })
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
        match self.renderer.set_cursor(Some(&Pixels::rgba((w, h), &rgba))) {
            Ok(()) => self.cursor = Some(signature),
            Err(err) => warn!("failed to upload the software cursor: {err}"),
        }
    }

    /// Called from another thread when a wallpaper is ready to be drawn.
    pub(crate) fn set_wallpaper_waker(&mut self, waker: WallpaperWaker) {
        self.wallpaper.set_waker(waker);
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
        let drawn = self.renderer.draw_unread(graph);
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
        graph.collect_buffer_ids(&mut needed);
        let fading = state.only_fading(&needed);
        for id in needed {
            if state.pictures.contains(&id) {
                continue;
            }
            let Some((dmabuf, coding, opaque)) = state
                .committed_buffers
                .get(&id)
                .and_then(|rec| rec.dmabuf.clone().map(|d| (d, rec.coding, rec.opaque)))
            else {
                continue;
            };
            let started = clock::now();
            let imported = match &self.reader {
                Some(card) => card.give(&mut self.renderer, id, &dmabuf, coding, opaque),
                None => self.renderer.import(id, &dmabuf, coding, opaque),
            };
            let took = clock::since(started);
            if slowest.is_none_or(|(_, longest)| took > longest) {
                slowest = Some((id, took));
            }
            match imported {
                Ok(()) => {
                    state.pictures.insert(id);
                    state.pending_dmabuf_imports.retain(|p| p.buffer_id != id);
                    if state.imported_dmabufs.insert(dmabuf.weak()) {
                        state.dmabuf_imports += 1;
                        state.imported_dmabufs.retain(|d| !d.is_gone());
                    }
                }
                Err(err) => warn!(id, "a client's dmabuf could not be imported: {err}"),
            }
        }
        for id in fading {
            match self.renderer.take_over(id) {
                Ok(true) => state.copied_buffers.push(id),
                // The client gets it back when the fade is over.
                Ok(false) => {}
                Err(err) => warn!(id, "a client's picture could not be copied: {err}"),
            }
        }
        self.forget_unshown(state, graph);
        slowest
    }

    /// Lets go of buffers that no frame has shown for a while, but those of `graph`.
    fn forget_unshown(&mut self, state: &mut PoiseState, graph: &RenderGraph) {
        if clock::since(self.looked_for_unshown) < LOOK_FOR_UNSHOWN {
            return;
        }
        self.looked_for_unshown = clock::now();
        let mut keep = Vec::new();
        graph.collect_buffer_ids(&mut keep);
        let after = match TEST_UNSHOWN_KEPT_MS.load(Ordering::Relaxed) {
            0 => unshown_kept(memory_pressure()),
            ms => Duration::from_millis(ms),
        };
        for id in self.renderer.forget_unshown(after, &keep) {
            state.pictures.remove(&id);
        }
    }

    /// Gives back the memory of uploads while nothing is drawn.
    pub(crate) fn release_uploads(&mut self) {
        if let Err(err) = self.renderer.release_uploads() {
            warn!("freeing upload memory failed: {err}");
        }
    }

    /// Lets go of the clients' pictures that are not wanted any more.
    fn let_go(&mut self, state: &PoiseState) {
        if self.renderer.picture_count() != state.pictures.len() {
            let wanted = &state.pictures;
            self.renderer.retain(&|id| wanted.contains(&id));
        }
    }

    /// Frees all that the next frame can make again, and the clients' pictures that are not wanted.
    pub(crate) fn release_rebuildable(&mut self, state: &PoiseState) {
        self.let_go(state);
        let freed =
            (self.renderer.release_rebuildable()).and_then(|()| self.renderer.trim(Duration::ZERO));
        if let Err(err) = freed {
            warn!("freeing render targets failed: {err}");
        }
    }

    /// Uploads what clients have committed in shared memory, and lets go of what is gone.
    pub(crate) fn flush_uploads(&mut self, state: &mut PoiseState) {
        self.let_go(state);
        if state.pending_shm_uploads.is_empty() {
            return;
        }
        for upload in std::mem::take(&mut state.pending_shm_uploads) {
            let id = upload.buffer_id();
            let done = match &upload {
                PendingShmUpload::SinglePixel { opaque, rgba, .. } => {
                    (self.renderer).upload(id, &Pixels::rgba((1, 1), rgba), &[], *opaque)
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
                    state.pictures.insert(id);
                }
                Err(err) => {
                    state.pictures.remove(&id);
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
            let damage: Vec<_> = damage.iter().map(pixel_rect).collect();
            // SAFETY: `with_buffer_contents` guarantees that `ptr` is valid for `len` bytes.
            let bytes = unsafe { std::slice::from_raw_parts(ptr.add(offset), rest) };
            let pixels = Pixels {
                fourcc,
                size: (w, h),
                stride,
                bytes,
            };
            done = Some(self.renderer.upload(id, &pixels, &damage, opaque));
        });
        match done {
            Some(Ok(())) => Ok(()),
            // Another format, or one this device cannot sample.
            other => match decode_shm_buffer_rgba(buffer) {
                Some(f) => {
                    let pixels = Pixels::rgba((f.width, f.height), &f.data);
                    self.renderer.upload(id, &pixels, &[], opaque)
                }
                None => other.unwrap_or_else(|| {
                    Err(RenderError::Backend("an unreadable shm buffer".to_string()))
                }),
            },
        }
    }

    /// Takes over the wallpaper that is due. With `wait` a new one is there afterwards; else the
    /// last one stays until it is ready ([`Self::set_wallpaper_waker`]).
    pub(crate) fn ensure_wallpaper(&mut self, state: &PoiseState, wait: bool) {
        let (wanted, sizes) = (state.wallpaper.as_ref(), state.wallpaper_output_sizes());
        (self.wallpaper).show_on(&mut self.renderer, wanted, sizes, wait);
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
        self.renderer.capture(graph, look)
    }

    /// Draws the damage of the next frame of the output, and returns the whole picture.
    pub(crate) fn draw(
        &mut self,
        state: &mut PoiseState,
        graph: &RenderGraph,
    ) -> Result<(FrameStats, RgbaFrame), RenderError> {
        self.import_dmabufs(state, graph);
        // Held until the pixels are here, which is after the GPU has read them.
        let shown = collect_graph_buffers(graph, state);
        let drawn = self.renderer.draw_pixels(graph);
        drop(shown);
        drawn
    }

    /// Makes the client DMA-BUFs in `graph` ready to be drawn.
    pub(crate) fn import_dmabufs(&mut self, state: &mut PoiseState, graph: &RenderGraph) {
        let _ = self.import_and_time(state, graph);
    }
}

/// Damage in the terms of a renderer. What lies outside of the picture is cut off there, so a corner
/// below zero needs only its own size to follow.
fn pixel_rect(r: &Rectangle<i32, smithay::utils::Buffer>) -> PixelRect {
    let from_zero = |at: i32, len: i32| (at.max(0) as u32, (len + at.min(0)).max(0) as u32);
    let ((x, w), (y, h)) = (from_zero(r.loc.x, r.size.w), from_zero(r.loc.y, r.size.h));
    (x, y, w, h)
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
        RendererPreference::Software => VulkanDevicePreference::Software,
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
        let caps = scene.renderer.capabilities();
        let real = !caps.is_software && !caps.is_virtual;
        if requested == RendererPreference::Auto && !real && !auto_takes_software() {
            return Err(format!("{} is not a real GPU", caps.device_name));
        }
        Ok(scene)
    });
    match started {
        Ok(scene) => {
            let report = report_vulkan(requested, &scene, None);
            (Some(scene), report)
        }
        Err(err) => {
            warn!("Vulkan cannot draw here, using GLES: {err}");
            report.fallback_reason = Some(err);
            (None, report)
        }
    }
}

/// The report of `scene`, which draws. `why` when it is not what was asked for.
pub(crate) fn report_vulkan(
    requested: RendererPreference,
    scene: &VulkanScene,
    why: Option<String>,
) -> RendererSelectionReport {
    let caps = scene.renderer.capabilities();
    info!(device = %caps.device_name, software = caps.is_software, "drawing with Vulkan");
    RendererSelectionReport {
        requested,
        active: ActiveRendererKind::Vulkan,
        device_name: caps.device_name.clone(),
        software: caps.is_software,
        fallback_reason: why,
        supports_hdr10: caps.supports_hdr10_format,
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
        software: crate::quirks::is_software_gl(device_name),
        fallback_reason: why,
        supports_hdr10: false,
    }
}

/// A renderer without a window or a screen: Vulkan when it is asked for and works, else what `gles`
/// makes.
pub(crate) fn start_offscreen(
    requested: RendererPreference,
    device: VulkanDevicePreference,
    gles: impl FnOnce() -> Result<GlesRenderer, RenderError>,
) -> Result<(Box<AnyScene>, RendererSelectionReport), RenderError> {
    let (vulkan, mut report) = start_vulkan(requested, device);
    if let Some(scene) = vulkan {
        return Ok((Box::new(scene), report));
    }
    let scene = Scene::new(gles()?);
    report.device_name = scene.renderer.device_name().to_string();
    Ok((Box::new(scene), report))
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
