//! Stage 2 renderer on Vulkan 1.3: the GLES renderer's picture from the GLES renderer's shaders.
//!
//! `build.rs` compiles `src/shaders.rs` to SPIR-V, and [`frame`] draws a `RenderGraph` with graphics
//! pipelines step by step as `gles/mod.rs` does. `tests/vulkan_parity.rs` compares the two pixel by
//! pixel. What it draws with, and what is still missing, is in `docs/internals/RENDERING.md`.
//!
//! Each output keeps its scene and effect targets between frames ([`pool`]), so a frame draws only what
//! changed. It draws into a screen's dmabuf and returns a fence, or into memory and waits. Client
//! buffers are sampled where they are when they are dmabufs ([`dmabuf`]). The CPU waits for the GPU
//! only when it reads a picture back, or when too many frames are in flight ([`recorder`]).

mod device;
mod dmabuf;
mod frame;
mod geometry;
mod memory_target;
mod pipelines;
mod pool;
mod pyramids;
mod recorder;
mod shaders;
mod textures;

use std::collections::HashMap;
use std::os::fd::AsFd;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ash::vk;
use poise_buffer::{Dmabuf, Fence, FormatSet, WeakDmabuf};
use poise_math::{LinearRgba, YuvCoding};
use poise_scene::SurfaceId;
use tracing::info;

use crate::backend::{ActiveRendererKind, FrameStats, RenderError};
use crate::copies::Wanted;
use crate::font::GlyphAtlas;
use crate::graph::{RenderGraph, ramp_texels};
use crate::memory::GpuMemory;
use crate::targets::{
    MAX_OUTPUT_POOLS, MIPMAP_BUDGET_BYTES, MIPMAP_IN_USE, OutputPoolKey, POOL_RELEASE_AFTER,
    RELEASE_AFTER, SPARE_KEPT, SceneFormats, TargetFormat, UPLOAD_RELEASE_AFTER, idle_since,
};
use device::{Device, Image, ImageKind, ImageState};
use dmabuf::Use;
use frame::{FrameContext, Output, Pyramid};
use memory_target::{MemoryKey, MemoryTarget};
use pipelines::Pipelines;
use pool::{Environment, FramePlan, OutputPool, PoolKey, Redraw, vk_format};
use recorder::Recorder;
use textures::{SpareImages, Texture, take_where, upload_new};

pub use device::GpuWaker;

/// Default clear colour, the same as the GLES renderer's.
pub const DEFAULT_VK_CLEAR_LINEAR: LinearRgba = LinearRgba::new(0.005, 0.006, 0.011, 1.0);

/// Holds any light, whatever format the scene has: HDR scenes and edge colour samples.
const HALF_FLOAT: vk::Format = vk::Format::R16G16B16A16_SFLOAT;

/// Floats per text vertex: position, atlas UV, colour-glyph flag.
const TEXT_VERTEX_FLOATS: usize = 5;

/// What the chosen Vulkan device offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VulkanCapabilities {
    pub device_name: String,
    pub api_version: (u32, u32, u32),
    pub is_software: bool,
    /// A GPU that a virtual machine passes on. What really draws is not known.
    pub is_virtual: bool,
    pub supports_f16_target: bool,
    pub supports_hdr10_format: bool,
    pub supports_dmabuf_import: bool,
    pub supports_sync_file: bool,
    /// The device number of its DRM render node, as `stat` gives it.
    pub render_node: Option<u64>,
}

impl VulkanCapabilities {
    #[must_use]
    pub fn api_version_string(&self) -> String {
        format!(
            "{}.{}.{}",
            self.api_version.0, self.api_version.1, self.api_version.2
        )
    }
}

/// Which device [`VulkanRenderBackend`] opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VulkanDevicePreference {
    /// A GPU, or Lavapipe when there is none.
    Auto,
    /// Only a GPU.
    HardwareOnly,
    /// Lavapipe, for tests that must not depend on the machine.
    Software,
    /// The GPU with this DRM render node, by its device number.
    RenderNode(u64),
}

/// How a capture differs from a frame for the screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CaptureLook {
    pub clear_color: LinearRgba,
    pub wallpaper: bool,
    /// The picture's size in pixels.
    pub size: (u32, u32),
}

impl CaptureLook {
    /// `graph` with an output that rounds to exactly this size: a window's capture has the size of
    /// its buffer, whose height need not follow from the width and the scale.
    fn sized(&self, graph: &RenderGraph) -> RenderGraph {
        let scale = frame::output_size(graph).2;
        let mut graph = graph.clone();
        graph.output_rect.w = self.size.0 as f32 / scale;
        graph.output_rect.h = self.size.1 as f32 / scale;
        graph
    }
}

/// What a frame has behind its scene, and whose targets it uses.
#[derive(Clone, Copy)]
struct Look {
    clear_color: LinearRgba,
    wallpaper: bool,
    capture: bool,
}

impl From<CaptureLook> for Look {
    fn from(c: CaptureLook) -> Self {
        Self {
            clear_color: c.clear_color,
            wallpaper: c.wallpaper,
            capture: true,
        }
    }
}

/// Everything made from the device. It is taken apart in `Drop`, before the device.
struct Resources {
    recorder: Recorder,
    pipelines: Pipelines,
    atlas_image: Image,
    /// One for each output drawn lately.
    pools: Vec<OutputPool>,
    /// Where frames for the CPU are drawn.
    memory: HashMap<MemoryKey, MemoryTarget>,
    pyramids: HashMap<SurfaceId, Pyramid>,
    spare: SpareImages,
    /// The copies whose images are made after this frame.
    next_copies: Vec<Wanted>,
    textures: HashMap<u64, Texture>,
    /// Client dmabufs seen lately. A client draws into a few buffers in turn, and each commit gives
    /// one of them a new id. A video that says another coding is another picture.
    dmabufs: HashMap<(WeakDmabuf, YuvCoding), ClientBuffer>,
    /// The screens' buffers.
    screens: HashMap<WeakDmabuf, ScreenBuffer>,
    wallpaper: Option<Texture>,
    /// The pointer of a screen without a cursor plane, when no client's buffer is it.
    cursor: Option<Texture>,
    /// Tells one wallpaper upload from the next.
    wallpaper_id: u64,
    /// The last gamma-control ramp, one row, and what it was made from. It is kept while outputs
    /// without one draw, since an SDR output may take turns with an HDR one.
    ramp: Option<(Arc<[u16]>, Image)>,
}

struct ClientBuffer {
    image: Rc<Image>,
    used: Instant,
}

struct ScreenBuffer {
    image: Image,
    used: Instant,
}

/// Where a frame goes.
enum Target<'a> {
    /// The key in `Resources::memory`, and whether the picture is read back from there.
    Memory(MemoryKey, Read),
    Screen(&'a WeakDmabuf),
}

/// What becomes of a picture in [`MemoryTarget`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Read {
    Back,
    /// Nobody looks at it: a measurement.
    Never,
}

/// Draws compiled `RenderGraph`s with Vulkan.
pub struct VulkanRenderBackend {
    /// `Some` until `Drop`.
    res: Option<Resources>,
    atlas: GlyphAtlas,
    /// The atlas texture may lack glyphs that [`GlyphAtlas`] no longer calls dirty.
    upload_whole_atlas: bool,
    scene_format: TargetFormat,
    scene_formats: SceneFormats,
    half_frost: bool,
    draws_hidden: bool,
    blurs_all: bool,
    fixed_now: Option<Instant>,
    /// Pixels that apps had uploaded since the last frame.
    uploaded: u64,
    frame_seq: u64,
    xray_hits: u64,
    xray_misses: u64,
    pub clear_color: LinearRgba,
    /// Last: everything above is made from it.
    dev: Device,
}

fn vk_err(what: &str, err: vk::Result) -> RenderError {
    RenderError::Backend(format!("{what} failed: {err:?}"))
}

impl VulkanRenderBackend {
    /// A GPU, or Lavapipe when there is none.
    pub fn new_auto() -> Result<Self, RenderError> {
        Self::new(VulkanDevicePreference::Auto)
    }

    pub fn new_software() -> Result<Self, RenderError> {
        Self::new(VulkanDevicePreference::Software)
    }

    pub fn new(pref: VulkanDevicePreference) -> Result<Self, RenderError> {
        Self::open(pref, false)
    }

    /// With the Khronos validation layer, for tests. Fails when the layer is not installed.
    pub fn new_validated(pref: VulkanDevicePreference) -> Result<Self, RenderError> {
        Self::open(pref, true)
    }

    /// How many errors and warnings the validation layer reported; `None` when it is off.
    #[must_use]
    pub fn validation_messages(&self) -> Option<usize> {
        self.dev.validation_messages()
    }

    fn open(pref: VulkanDevicePreference, validation: bool) -> Result<Self, RenderError> {
        let dev = Device::new(pref, validation)?;
        let mut atlas = GlyphAtlas::new();
        let _ = atlas.take_dirty_rect();
        let mut recorder = Recorder::new(&dev)?;
        // Half floats for HDR outputs and content, sRGB8 for the SDR scenes the default draws
        // (as GLES: `GlesRenderBackend::default`).
        let made = Pipelines::new(&dev, HALF_FLOAT).and_then(|mut p| {
            match p.add_scene_format(&dev, vk_format(TargetFormat::Srgb8A8)) {
                Ok(()) => Ok(p),
                Err(e) => {
                    // SAFETY: no command uses the pipelines yet.
                    unsafe { p.destroy(&dev) };
                    Err(e)
                }
            }
        });
        let mut pipelines = match made {
            Ok(p) => p,
            Err(e) => {
                // SAFETY: nothing was submitted.
                unsafe { recorder.destroy(&dev) };
                return Err(e);
            }
        };
        let atlas_image = match upload_new(
            &dev,
            &mut recorder,
            (atlas.width(), atlas.height()),
            vk::Format::R8G8B8A8_UNORM,
            atlas.pixels(),
        ) {
            Ok(i) => i,
            Err(e) => {
                // SAFETY: `upload_new` leaves no work behind.
                unsafe {
                    pipelines.destroy(&dev);
                    recorder.destroy(&dev);
                }
                return Err(e);
            }
        };
        let caps = &dev.capabilities;
        info!(
            device = %caps.device_name,
            api = %caps.api_version_string(),
            software = caps.is_software,
            hdr10 = caps.supports_hdr10_format,
            dmabuf = caps.supports_dmabuf_import,
            "Vulkan renderer ready"
        );
        Ok(Self {
            res: Some(Resources {
                recorder,
                pipelines,
                atlas_image,
                pools: Vec::new(),
                memory: HashMap::new(),
                pyramids: HashMap::new(),
                spare: SpareImages::default(),
                next_copies: Vec::new(),
                textures: HashMap::new(),
                dmabufs: HashMap::new(),
                screens: HashMap::new(),
                wallpaper: None,
                cursor: None,
                wallpaper_id: 0,
                ramp: None,
            }),
            atlas,
            upload_whole_atlas: false,
            scene_format: TargetFormat::Srgb8A8,
            scene_formats: SceneFormats::default(),
            half_frost: true,
            draws_hidden: false,
            blurs_all: false,
            fixed_now: None,
            uploaded: 0,
            frame_seq: 0,
            xray_hits: 0,
            xray_misses: 0,
            clear_color: DEFAULT_VK_CLEAR_LINEAR,
            dev,
        })
    }

    #[must_use]
    pub fn capabilities(&self) -> &VulkanCapabilities {
        &self.dev.capabilities
    }

    /// The storage of the scene while an output shows only SDR content; with HDR content it is
    /// `Rgba16F`. Makes the pipelines for it, so this is not for the frame path. The default is
    /// `Srgb8A8`, as in GLES.
    pub fn set_scene_format(&mut self, format: TargetFormat) -> Result<(), RenderError> {
        let res = self.res.as_mut().expect("resources live until drop");
        res.pipelines
            .add_scene_format(&self.dev, vk_format(format))?;
        self.scene_format = format;
        Ok(())
    }

    /// Makes the blurred backdrop copies at half the output's width and height. On by default, as
    /// in GLES.
    pub fn set_half_frost(&mut self, on: bool) {
        self.half_frost = on;
    }

    /// Draws also what windows hide, for tests: the picture must be the same.
    #[doc(hidden)]
    pub fn set_draws_hidden(&mut self, on: bool) {
        self.draws_hidden = on;
    }

    /// Blurs all of the output for glass, for tests: the picture must be the same but for rounding.
    #[doc(hidden)]
    pub fn set_blurs_all(&mut self, on: bool) {
        self.blurs_all = on;
    }

    /// Fixes the time that decides what is idle, for tests; `None` goes back to the clock.
    pub fn set_fixed_time(&mut self, now: Option<Instant>) {
        self.fixed_now = now;
    }

    /// `(hits, misses)` of the x-ray blurs kept between frames.
    #[must_use]
    pub fn xray_cache_stats(&self) -> (u64, u64) {
        (self.xray_hits, self.xray_misses)
    }

    /// Render targets made so far. A steady frame makes none.
    #[must_use]
    pub fn target_allocations(&self) -> u64 {
        self.dev.targets_made()
    }

    #[must_use]
    pub fn output_pool_count(&self) -> usize {
        self.res.as_ref().map_or(0, |r| r.pools.len())
    }

    /// What this renderer holds on the GPU now, without the screens' and the clients' buffers and
    /// what frames are read back through.
    #[must_use]
    pub fn gpu_memory(&self) -> GpuMemory {
        let Some(res) = &self.res else {
            return GpuMemory::default();
        };
        let mut memory = GpuMemory {
            glyph_atlas: res.atlas_image.bytes(),
            wallpaper: res.wallpaper.as_ref().map_or(0, |t| t.image.bytes()),
            staging: res.recorder.buffer_bytes(),
            output_pools: res.pools.len() as u64,
            mipmap_entries: res.pyramids.len() as u64,
            mipmap: res.pyramids.values().map(Pyramid::bytes).sum::<u64>()
                + res.spare.0.iter().map(|(i, _)| i.bytes()).sum::<u64>(),
            ..GpuMemory::default()
        };
        for pool in &res.pools {
            pool.add_to(&mut memory);
        }
        memory.summed()
    }

    /// Frees what no frame has needed for `idle_for`, for when no frame comes that would do it.
    pub fn trim(&mut self, idle_for: Duration) -> Result<(), RenderError> {
        let now = self.now();
        self.release_idle(None, now, idle_for);
        let res = self.res.as_mut().expect("resources live until drop");
        res.recorder.flush_uploads(&self.dev)?;
        res.recorder.trim(&self.dev)?;
        res.recorder
            .release_spares(&self.dev, now, Duration::ZERO)?;
        self.dev.collect()?;
        self.dev.release_spare_memory();
        Ok(())
    }

    /// All that this renderer has allocated for images and buffers, client textures too, as the
    /// driver rounds it.
    #[must_use]
    pub fn allocated_bytes(&self) -> u64 {
        self.dev.allocated()
    }

    /// Images and buffers that are freed once the GPU is done with them.
    #[must_use]
    pub fn retired_count(&self) -> usize {
        self.dev.retired()
    }

    /// A submission failed, or the device is lost: nothing more can be drawn. The caller makes a
    /// new renderer and imports the client buffers again.
    #[must_use]
    pub fn is_broken(&self) -> bool {
        self.dev.broken.get()
    }

    /// Brings the GPU's memory back from another thread.
    #[must_use]
    pub fn waker(&self) -> GpuWaker {
        self.dev.waker()
    }

    /// Frees all that the next frame can make again: output targets, thumbnails, the memory frames
    /// are read back through and what was imported of the screens' buffers.
    pub fn release_rebuildable(&mut self) {
        let res = self.res_mut();
        let screens = std::mem::take(&mut res.screens);
        let images: Vec<Image> = res
            .pools
            .drain(..)
            .flat_map(OutputPool::into_images)
            .chain(res.pyramids.drain().flat_map(|(_, p)| p.levels))
            .chain(res.spare.0.drain(..).map(|(image, _)| image))
            .chain(screens.into_values().map(|s| s.image))
            .collect();
        let memory = std::mem::take(&mut res.memory);
        self.free(images);
        self.free_memory_targets(memory.into_values());
        // What still waits for the GPU becomes spare when it is done. The next `release_uploads`
        // empties the list, which the loop calls once it is quiet; the backends call this one
        // without a `trim`.
        self.dev.release_spare_memory();
    }

    fn now(&self) -> Instant {
        self.fixed_now.unwrap_or_else(Instant::now)
    }

    /// The dmabufs that clients may send. Implicit modifiers are not among them.
    #[must_use]
    pub fn dmabuf_formats(&self) -> FormatSet {
        self.dmabufs_that(|f| f.sampled)
    }

    /// The dmabufs that this can draw into, such as the screens'.
    #[must_use]
    pub fn dmabuf_render_formats(&self) -> FormatSet {
        self.dmabufs_that(|f| f.target)
    }

    fn dmabufs_that(&self, can: impl Fn(&dmabuf::Importable) -> bool) -> FormatSet {
        let formats = self.dev.dmabuf_formats.iter();
        formats.filter(|f| can(f)).map(|f| f.format).collect()
    }

    fn ensure_screen(&mut self, dmabuf: &Dmabuf) -> Result<WeakDmabuf, RenderError> {
        let now = self.now();
        let key = dmabuf.weak();
        let dev = &self.dev;
        let res = self.res.as_mut().expect("resources live until drop");
        if let Some(known) = res.screens.get_mut(&key) {
            known.used = now;
            return Ok(key);
        }
        let image = dmabuf::import(dev, dmabuf, YuvCoding::default(), true)?;
        if let Err(e) = res.pipelines.add_screen_format(dev, image.format) {
            dev.retire_image(image);
            return Err(e);
        }
        res.screens
            .insert(key.clone(), ScreenBuffer { image, used: now });
        Ok(key)
    }

    /// As [`Self::capture_rgba`], into a client's dmabuf. Returns the fence as
    /// [`Self::render_to_dmabuf`] does.
    pub fn capture_to_dmabuf(
        &mut self,
        graph: &RenderGraph,
        look: CaptureLook,
        dmabuf: &Dmabuf,
    ) -> Result<(FrameStats, Option<Fence>), RenderError> {
        self.render_to_buffer(
            &look.sized(graph),
            dmabuf,
            Redraw::All,
            Vec::new(),
            look.into(),
        )
    }

    fn screen_look(&self) -> Look {
        Look {
            clear_color: self.clear_color,
            wallpaper: true,
            capture: false,
        }
    }

    fn res_mut(&mut self) -> &mut Resources {
        self.res.as_mut().expect("resources live until drop")
    }

    /// Draws the damage of `graph` into a screen's buffer, which holds the frame drawn `buffer_age`
    /// frames ago, or nothing usable for 0. The GPU starts when all of `waits` have
    /// signalled and whoever used the buffer before is done.
    ///
    /// The fence signals when the picture is there; `None` when it is already.
    pub fn render_to_dmabuf(
        &mut self,
        graph: &RenderGraph,
        dmabuf: &Dmabuf,
        buffer_age: u8,
        waits: Vec<Fence>,
    ) -> Result<(FrameStats, Option<Fence>), RenderError> {
        let redraw = Redraw::Damage { buffer_age };
        self.render_to_buffer(graph, dmabuf, redraw, waits, self.screen_look())
    }

    fn render_to_buffer(
        &mut self,
        graph: &RenderGraph,
        dmabuf: &Dmabuf,
        redraw: Redraw,
        mut waits: Vec<Fence>,
        look: Look,
    ) -> Result<(FrameStats, Option<Fence>), RenderError> {
        let (width, height, _) = frame::output_size(graph);
        let (w, h) = dmabuf.size();
        if (w, h) != (width, height) {
            return Err(RenderError::Backend(format!(
                "a {w}x{h} buffer for a {width}x{height} output"
            )));
        }
        let key = self.ensure_screen(dmabuf)?;
        let screen = &self.res_mut().screens[&key].image;
        let steps = dmabuf::quant_steps(screen.format);
        // Nothing is known of what a new image holds.
        let redraw = match redraw {
            Redraw::Damage { .. } if screen.state.get() == ImageState::Undefined => {
                Redraw::Damage { buffer_age: 0 }
            }
            other => other,
        };
        if let Some(fd) = &screen.dmabuf {
            waits.extend(dmabuf::fence_before(fd.as_fd(), Use::Write));
        }
        let target = Target::Screen(&key);
        let (stats, fence) = self.render_frame(graph, &target, steps, redraw, waits, look)?;
        // For those who read the buffer without being given the fence.
        if let Some(fence) = &fence
            && let Some(fd) = &self.res_mut().screens[&key].image.dmabuf
            && !dmabuf::fence_after(fd.as_fd(), Use::Write, fence.as_fd())
        {
            let _ = fence.wait_for(Duration::from_secs(1));
        }
        Ok((stats, fence))
    }

    /// Draws `graph` into `target`. A frame for the screen gives its fence; one for memory is done.
    fn render_frame(
        &mut self,
        graph: &RenderGraph,
        target: &Target<'_>,
        quant_steps: f32,
        redraw: Redraw,
        mut waits: Vec<Fence>,
        look: Look,
    ) -> Result<(FrameStats, Option<Fence>), RenderError> {
        self.dev.check()?;
        let now = self.now();
        self.frame_seq += 1;
        let pool = self.ensure_pool(graph, look.capture, now)?;
        let key = self.res_mut().pools[pool].key;
        // After this frame has marked what it needs, so nothing it uses is freed and made again.
        self.release_idle(Some((key, target)), now, RELEASE_AFTER);
        let res = self.res.as_mut().expect("resources live until drop");
        res.recorder
            .release_spares(&self.dev, now, UPLOAD_RELEASE_AFTER)?;
        self.ensure_ramp(graph)?;
        let mut stats = FrameStats {
            pass_count: graph.passes.len(),
            direct_scanout: graph.direct_scanout,
            hardware_cursor_plane: graph.kms_plan.uses_hardware_cursor(),
            unique_surface_sources: graph.unique_surface_sources,
            culled_nodes: graph.culled_nodes,
            overlay_planes: graph.kms_plan.overlays.len(),
            hdr_active: graph.output_color.is_hdr(),
            renderer_kind: ActiveRendererKind::Vulkan,
            ..FrameStats::default()
        };
        // No frame comes after a capture, or a picture that is read back.
        let once = look.capture || matches!(target, Target::Memory(_, Read::Back));
        self.build_pyramids(graph, (key, once), now, &mut stats)?;

        let shown = self.shown_dmabufs(graph, now);
        self.make_rgb_copies(graph)?;
        for id in &shown {
            if let Some(fence) = self.res_mut().textures[id].wait() {
                stats.unfinished_buffers.push(*id);
                waits.push(fence);
            }
        }
        let drawn = self.record(
            graph,
            key,
            target,
            &shown,
            quant_steps,
            redraw,
            waits,
            look,
            &mut stats,
        );
        match drawn {
            Ok((plan, fence)) => {
                match plan.draws_xray() {
                    Some(true) => self.xray_misses += 1,
                    Some(false) if !plan.slices.is_empty() => self.xray_hits += 1,
                    _ => {}
                }
                if let Some(pool) = self.pool_mut(key) {
                    pool.finish(plan);
                }
                self.let_go_of_copied(&shown);
                self.make_room_for_copies(key.output.format, now);
                Ok((stats, fence))
            }
            Err(e) => {
                self.forget_unfinished_frame(key, target, &shown);
                Err(e)
            }
        }
    }

    /// The buffers of `graph` that are dmabufs, each once. Notes that they are shown `now`.
    fn shown_dmabufs(&mut self, graph: &RenderGraph, now: Instant) -> Vec<u64> {
        let textures = &self.res_mut().textures;
        let mut out = Vec::new();
        frame::for_each_buffer(graph, |id, _| {
            if let Some(texture) = textures.get(&id)
                && texture.image.dmabuf.is_some()
                && !out.contains(&id)
            {
                texture.shown.set(Some(now));
                out.push(id);
            }
        });
        out
    }

    /// Makes room for the RGB copies of YUV buffers that this frame needs, and for those that take
    /// a buffer's place ([`Self::take_over`]). Drawing it fills them.
    fn make_rgb_copies(&mut self, graph: &RenderGraph) -> Result<(), RenderError> {
        let dev = &self.dev;
        let textures = &mut self
            .res
            .as_mut()
            .expect("resources live until drop")
            .textures;
        let mut done = Ok(());
        frame::for_each_buffer(graph, |id, needs_rgb| {
            if done.is_ok()
                && let Some(t) = textures.get_mut(&id)
                && t.rgb.is_none()
                && (t.takes_over || needs_rgb && t.image.chroma.is_some())
            {
                let (w, h) = (t.image.width, t.image.height);
                match dev.create_image(w, h, HALF_FLOAT, ImageKind::Target) {
                    Ok(image) => t.rgb = Some(image),
                    Err(e) => done = Err(e),
                }
            }
        });
        done
    }

    fn pool_mut(&mut self, key: PoolKey) -> Option<&mut OutputPool> {
        self.res_mut().pools.iter_mut().find(|p| p.key == key)
    }

    /// The index of the pool of `graph`'s output, with every target the frame needs.
    fn ensure_pool(
        &mut self,
        graph: &RenderGraph,
        capture: bool,
        now: Instant,
    ) -> Result<usize, RenderError> {
        let (width, height, _) = frame::output_size(graph);
        let (w, h) = (width as i32, height as i32);
        let format = self.scene_formats.choose(
            graph,
            graph.needs_float_scene(),
            (w, h),
            now,
            self.scene_format,
        );
        let key = PoolKey {
            output: OutputPoolKey::from_output(graph.output_rect, w, h, format),
            capture,
        };
        let dev = &self.dev;
        let pools = &mut self.res.as_mut().expect("resources live until drop").pools;
        let mut stale: Vec<Image> = Vec::new();
        let at = pools.iter().position(|p| p.key == key);
        let made = match at {
            Some(at) => Ok(at),
            None => {
                // The output's pool in another format holds an old picture from now on.
                let elsewhere = |p: &OutputPool| {
                    let output = OutputPoolKey {
                        format,
                        ..p.key.output
                    };
                    PoolKey { output, ..p.key } != key
                };
                while let Some(old) = pools.iter().position(|p| !elsewhere(p)) {
                    stale.extend(pools.swap_remove(old).into_images());
                }
                while pools.len() >= MAX_OUTPUT_POOLS {
                    let oldest = (0..pools.len())
                        .min_by_key(|i| pools[*i].last_used_frame)
                        .expect("there are pools");
                    stale.extend(pools.swap_remove(oldest).into_images());
                }
                OutputPool::new(dev, key, now, self.frame_seq).map(|pool| {
                    pools.push(pool);
                    pools.len() - 1
                })
            }
        };
        let ready = made.and_then(|at| {
            let pool = &mut pools[at];
            pool.last_used = now;
            pool.last_used_frame = self.frame_seq;
            pool.ensure(dev, graph, self.half_frost, now, &mut stale)
                .map(|()| at)
        });
        self.free(stale);
        ready
    }

    /// Frees targets no frame has needed for `after`. `keep` is the output being drawn and where
    /// its frame goes, which stay however long ago they were made ready; without one no output
    /// loses its scene.
    fn release_idle(
        &mut self,
        keep: Option<(PoolKey, &Target<'_>)>,
        now: Instant,
        after: Duration,
    ) {
        let frame_seq = self.frame_seq;
        let res = self.res_mut();
        let mut freed: Vec<Image> = Vec::new();
        for pool in &mut res.pools {
            pool.release_idle(now, after, &mut freed);
        }
        if let Some((keep, _)) = keep {
            while let Some(old) = res.pools.iter().position(|p| {
                p.key != keep && idle_since(Some(p.last_used), now, POOL_RELEASE_AFTER)
            }) {
                freed.extend(res.pools.swap_remove(old).into_images());
            }
        }
        // The last frame of every output: what each output drew last time.
        let recent_frames = res.pools.len().max(1) as u64;
        let kept = after.min(SPARE_KEPT);
        let spare = std::mem::take(&mut res.spare.0);
        for (image, used) in spare {
            if idle_since(Some(used), now, kept) {
                freed.push(image);
            } else {
                res.spare.0.push((image, used));
            }
        }
        let mut total = 0;
        res.pyramids.retain(|_, p| {
            let keep = !idle_since(Some(p.last_used), now, after);
            if keep {
                total += p.bytes();
            } else {
                freed.append(&mut p.levels);
            }
            keep
        });
        while total > MIPMAP_BUDGET_BYTES {
            let oldest = res
                .pyramids
                .iter()
                .filter(|(_, p)| {
                    frame_seq.saturating_sub(p.last_used_frame) > recent_frames
                        && idle_since(Some(p.last_used), now, MIPMAP_IN_USE)
                })
                .min_by_key(|(_, p)| p.last_used_frame)
                .map(|(id, _)| *id);
            let Some(pyramid) = oldest.and_then(|id| res.pyramids.remove(&id)) else {
                break;
            };
            total -= pyramid.bytes();
            freed.extend(pyramid.levels);
        }
        // A buffer that a texture shows is in use, however long ago it came.
        let old = take_where(&mut res.dmabufs, |_, b| {
            Rc::strong_count(&b.image) == 1 && idle_since(Some(b.used), now, after)
        });
        freed.extend(old.into_iter().filter_map(|b| Rc::into_inner(b.image)));
        let target = keep.map(|(_, target)| target);
        let old = take_where(&mut res.screens, |key, b| {
            !matches!(target, Some(Target::Screen(k)) if *k == key)
                && idle_since(Some(b.used), now, POOL_RELEASE_AFTER)
        });
        freed.extend(old.into_iter().map(|b| b.image));
        let memory = take_where(&mut res.memory, |key, m| {
            !matches!(target, Some(Target::Memory(k, _)) if k == key)
                && idle_since(Some(m.used), now, after)
        });
        self.free(freed);
        self.free_memory_targets(memory);
    }

    #[allow(clippy::too_many_arguments)]
    fn record(
        &mut self,
        graph: &RenderGraph,
        key: PoolKey,
        target: &Target<'_>,
        shown: &[u64],
        quant_steps: f32,
        redraw: Redraw,
        waits: Vec<Fence>,
        look: Look,
        stats: &mut FrameStats,
    ) -> Result<(FramePlan, Option<Fence>), RenderError> {
        let now = self.now();
        let dev = &self.dev;
        let Resources {
            recorder: rec,
            pipelines,
            atlas_image,
            pools,
            memory: targets,
            pyramids,
            textures,
            dmabufs: _,
            screens,
            wallpaper,
            cursor,
            wallpaper_id,
            ramp,
            spare: _,
            next_copies: _,
        } = self.res.as_mut().expect("resources live until drop");
        let pool = pools
            .iter_mut()
            .find(|p| p.key == key)
            .expect("made by ensure_pool");
        let space = graph.scene_space();
        let wallpaper = wallpaper.as_ref().filter(|_| look.wallpaper);
        let env = Environment {
            clear_color: look.clear_color,
            wallpaper: wallpaper.is_some().then_some(*wallpaper_id),
            space: (
                space.primaries,
                space.display_curve && graph.needs_float_scene(),
            ),
            direct_scanout: graph.direct_scanout,
        };
        let has_texture = |id| textures.contains_key(&id);
        let plan = pool.plan(dev, graph, env, redraw, has_texture, now)?;
        rec.begin(dev)?;
        pool.clear_new(dev, rec);
        let text = frame::lay_out_text(dev, rec, &mut self.atlas, graph)?;
        let dirty = self.atlas.take_dirty_rect();
        if self.upload_whole_atlas {
            let size = (0, 0, self.atlas.width(), self.atlas.height());
            rec.upload(dev, atlas_image, size, self.atlas.pixels())?;
        } else if let Some(dirty) = dirty {
            rec.upload(
                dev,
                atlas_image,
                (dirty.x, dirty.y, dirty.width, dirty.height),
                &self.atlas.extract_subrect_rgba8(dirty),
            )?;
        }
        for id in shown {
            let texture = &textures[id];
            rec.use_image(dev, &texture.image, ImageState::Sampled);
            if let Some(rgb) = &texture.rgb
                && rgb.state.get() == ImageState::Undefined
            {
                frame::copy_rgb(dev, pipelines, rec, texture, rgb)?;
            }
        }
        let ctx = FrameContext {
            dev,
            pipelines,
            textures,
            wallpaper,
            cursor: cursor.as_ref(),
            pool,
            pyramids,
            atlas: atlas_image,
            ramp: graph.ramp().and(ramp.as_ref()).map(|(_, image)| image),
            text: &text,
            draws_hidden: self.draws_hidden,
            blurs_all: self.blurs_all,
        };
        let output = Output {
            image: match target {
                Target::Memory(key, _) => &targets[key].image,
                Target::Screen(key) => &screens[*key].image,
            },
            quant_steps,
            top_first: matches!(target, Target::Screen(_)),
        };
        ctx.render(rec, graph, look.clear_color, &output, &plan, stats)?;
        for id in shown {
            rec.use_image(dev, &textures[id].image, ImageState::Foreign);
        }
        let fence = match target {
            Target::Memory(key, _) => {
                if let (Target::Memory(_, Read::Back), Some(buffer)) =
                    (target, &targets[key].buffer)
                {
                    rec.read_back(dev, output.image, buffer);
                }
                rec.submit_and_wait(dev, waits)?;
                None
            }
            Target::Screen(_) => {
                // Also when nothing was drawn: the buffer may have been taken over just now.
                rec.use_image(dev, output.image, ImageState::Foreign);
                rec.submit(dev, waits, true)?
            }
        };
        self.upload_whole_atlas = false;
        Ok((plan, fence))
    }

    /// After a frame that was recorded in part and never ran: what the images' tracked states and
    /// the glyph atlas say has not happened. The output's targets are made again, and the atlas is
    /// uploaded whole. Client textures are left as they were: a frame only samples them, though it
    /// takes dmabufs over and may have waited for their clients.
    fn forget_unfinished_frame(&mut self, key: PoolKey, target: &Target<'_>, shown: &[u64]) {
        self.upload_whole_atlas = true;
        let res = self.res_mut();
        let mut copies = Vec::new();
        for id in shown {
            let Some(texture) = res.textures.get_mut(id) else {
                continue;
            };
            texture.image.state.set(ImageState::Foreign);
            texture.unsynced.set(true);
            copies.extend(texture.rgb.take());
        }
        if let Target::Screen(key) = target
            && let Some(screen) = res.screens.get(*key)
        {
            screen.image.state.set(ImageState::Undefined);
        }
        let images: Vec<Image> = match res.pools.iter().position(|p| p.key == key) {
            Some(at) => res.pools.swap_remove(at).into_images().collect(),
            None => Vec::new(),
        };
        let memory = std::mem::take(&mut res.memory);
        self.free(images);
        self.free(copies);
        self.free_memory_targets(memory.into_values());
    }

    /// Uploads the graph's gamma-control ramp unless it is the one from before.
    fn ensure_ramp(&mut self, graph: &RenderGraph) -> Result<(), RenderError> {
        let Some(ramp) = graph.ramp() else {
            return Ok(());
        };
        let res = self.res.as_mut().expect("resources live until drop");
        if res.ramp.as_ref().is_some_and(|(have, _)| have == ramp) {
            return Ok(());
        }
        let texels = ramp_texels(ramp);
        let bytes: Vec<u8> = texels
            .iter()
            .flatten()
            .flat_map(|v| unit_half(*v).to_ne_bytes())
            .collect();
        // Half floats: every device filters them, which it need not do for 32-bit ones.
        let image = upload_new(
            &self.dev,
            &mut res.recorder,
            (texels.len() as u32, 1),
            vk::Format::R16G16B16A16_SFLOAT,
            &bytes,
        )?;
        let old = res.ramp.replace((Arc::clone(ramp), image));
        self.free(old.map(|(_, image)| image));
        Ok(())
    }
}

impl Drop for VulkanRenderBackend {
    fn drop(&mut self) {
        let Some(res) = self.res.take() else {
            return;
        };
        self.dev.wait_idle();
        // SAFETY: once the device is idle nothing uses these. What is freed here goes with the
        // device, which is dropped after.
        unsafe {
            // Several textures may show one image; the last hold on it frees it.
            let clients: Vec<Rc<Image>> = res.dmabufs.into_values().map(|b| b.image).collect();
            for texture in res
                .textures
                .into_values()
                .chain(res.wallpaper)
                .chain(res.cursor)
            {
                self.free_texture(Some(texture));
            }
            self.free(
                clients
                    .into_iter()
                    .filter_map(Rc::into_inner)
                    .chain(res.screens.into_values().map(|s| s.image))
                    .chain(res.pyramids.into_values().flat_map(|p| p.levels))
                    .chain(res.spare.0.into_iter().map(|(image, _)| image))
                    .chain(res.pools.into_iter().flat_map(OutputPool::into_images))
                    .chain(res.ramp.map(|(_, image)| image))
                    .chain([res.atlas_image]),
            );
            self.free_memory_targets(res.memory.into_values());
            let mut pipelines = res.pipelines;
            pipelines.destroy(&self.dev);
            res.recorder.destroy(&self.dev);
        }
    }
}

/// `v` in 0..=1 as the bits of the nearest half float.
fn unit_half(v: f32) -> u16 {
    if v < 1.0 / 16384.0 {
        // Below the normal range the value is a count of 2^-24.
        return (v * 16_777_216.0).round() as u16;
    }
    // Drop 13 mantissa bits, rounded, and move the exponent's bias from 127 to 15.
    (((v.to_bits() + 0x1000) >> 13) - (112 << 10)) as u16
}

#[cfg(test)]
mod tests;
