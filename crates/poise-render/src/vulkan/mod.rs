//! Stage 2 renderer on Vulkan 1.3: the GLES renderer's picture from the GLES renderer's shaders.
//!
//! `build.rs` compiles `src/shaders.rs` to SPIR-V, and [`frame`] draws a `RenderGraph` with graphics
//! pipelines step by step as `gles/mod.rs` does. `tests/vulkan_parity.rs` compares the two pixel by
//! pixel. What it draws with, and what is still missing, is in `docs/VULKAN.md`.
//!
//! Each output keeps its scene and effect targets between frames ([`pool`]), so a frame draws only what
//! changed. It draws into a screen's dmabuf and returns a fence, or into memory and waits. Client
//! buffers are sampled where they are when they are dmabufs ([`dmabuf`]). The CPU waits for the GPU
//! only when it reads a picture back, or when too many frames are in flight ([`recorder`]).

mod device;
mod dmabuf;
mod frame;
mod geometry;
mod pipelines;
mod pool;
mod recorder;
mod shaders;

use std::cell::Cell;
use std::collections::HashMap;
use std::hash::Hash;
use std::os::fd::{AsFd, OwnedFd};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ash::vk;
use poise_math::{ColorPrimaries, LinearRgba, Rect};
use tracing::{debug, info};

use crate::backend::{ActiveRendererKind, FrameStats, HdrFrame, RenderError};
use crate::copies;
use crate::edge_fill::{EDGE_SAMPLE, half_to_f32, sampled_edge_color};
use crate::font::GlyphAtlas;
use crate::graph::{DrawOp, PassKind, RenderGraph, ramp_texels};
use crate::memory::{ClientTextureMemory, GpuMemory};
use crate::png::RgbaFrame;
use crate::targets::{
    MAX_OUTPUT_POOLS, MIPMAP_BUDGET_BYTES, MIPMAP_IN_USE, OutputPoolKey, POOL_RELEASE_AFTER,
    RELEASE_AFTER, SceneFormats, TargetFormat, UPLOAD_RELEASE_AFTER, idle_since,
};
pub use device::GpuWaker;
use device::{Device, Image, ImageKind, ImageState};
pub use dmabuf::{DmabufDesc, DmabufFormat, DmabufPlane};
use dmabuf::{DmabufKey, Use};
use frame::{FrameContext, Output, Pyramid};
use pipelines::{Pipelines, Program};
use poise_scene::SurfaceId;
use pool::{Environment, FramePlan, OutputPool, PoolKey, Redraw, vk_format};
use recorder::Recorder;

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

/// A client buffer on the GPU.
struct Texture {
    image: Rc<Image>,
    opaque: bool,
    /// The first row in memory is the bottom one.
    y_inverted: bool,
    /// A dmabuf that may still be written to: no submission has waited for its client yet.
    unsynced: Cell<bool>,
    /// An RGB copy of a YUV buffer, for the shaders that cannot sample it.
    rgb: Option<Image>,
}

impl Texture {
    fn new(image: Image, opaque: bool) -> Self {
        Self {
            image: Rc::new(image),
            opaque,
            y_inverted: false,
            unsynced: Cell::new(false),
            rgb: None,
        }
    }

    /// The image every shader can sample, and whether its first row is the bottom one.
    fn rgb(&self) -> (&Image, i32) {
        match &self.rgb {
            // Drawn here, so its rows run as those of every target.
            Some(copy) => (copy, 1),
            None => (&self.image, i32::from(self.y_inverted)),
        }
    }

    /// The fence of the client that may still draw into it. Later submissions come after the one
    /// that waits, so this is asked once.
    fn wait(&self) -> Option<OwnedFd> {
        let fd = self.image.dmabuf.as_ref()?;
        self.unsynced
            .replace(false)
            .then(|| dmabuf::fence_before(fd.as_fd(), Use::Read))
            .flatten()
    }

    /// `(u0, v0, u_span, v_span)` of a crop in buffer pixels, the whole buffer for `None`.
    fn source_uv(&self, src: Option<Rect>) -> [f32; 4] {
        let (w, h) = (self.image.width as f32, self.image.height as f32);
        match src {
            Some(r) if r.w > 0.0 && r.h > 0.0 => {
                [r.x / w, r.y / h, r.w / w, r.h / h].map(|v| v.clamp(0.0, 1.0))
            }
            _ => [0.0, 0.0, 1.0, 1.0],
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
    textures: HashMap<u64, Texture>,
    /// Client dmabufs seen lately. A client draws into a few buffers in turn, and each commit gives
    /// one of them a new id.
    dmabufs: HashMap<DmabufKey, ClientBuffer>,
    /// The screens' buffers.
    screens: HashMap<DmabufKey, ScreenBuffer>,
    wallpaper: Option<Texture>,
    /// The pointer of a screen without a cursor plane, when no client's buffer is it.
    cursor: Option<Texture>,
    /// Tells one wallpaper upload from the next.
    wallpaper_id: u64,
    /// The last gamma-control ramp, one row, and what it was made from. It is kept while outputs
    /// without one draw, since an SDR output may take turns with an HDR one.
    ramp: Option<(Arc<[u16]>, Image)>,
    edge_samples: EdgeSamples,
}

/// What edge colours are sampled in ([`VulkanRenderer::sample_edge_colors`]): an image for each
/// buffer one frame samples, and one buffer they are all read back into. They are kept, so a
/// resize that asks again at each step makes nothing new, and all of a frame's samples wait for
/// the GPU once.
#[derive(Default)]
struct EdgeSamples {
    images: Vec<Image>,
    buffer: Option<device::Buffer>,
}

/// What small copies were made with, kept for the next ones: a video needs a new copy for each of
/// its pictures, and making its images took longer than drawing them.
#[derive(Default)]
struct SpareImages(Vec<(Image, Instant)>);

/// How long a spare image waits for its next use: longer than a slow video's picture lasts.
const SPARE_IMAGE_KEPT: Duration = Duration::from_millis(500);

impl SpareImages {
    /// One with those properties. What it holds is not known.
    fn take(
        &mut self,
        dev: &Device,
        (width, height): (u32, u32),
        format: vk::Format,
        kind: ImageKind,
    ) -> Result<Image, RenderError> {
        let fits = |(i, _): &(Image, Instant)| {
            (i.width, i.height, i.format, i.kind) == (width, height, format, kind)
        };
        match self.0.iter().position(fits) {
            Some(at) => Ok(self.0.swap_remove(at).0),
            None => dev.create_image(width, height, format, kind),
        }
    }

    fn give(&mut self, images: impl IntoIterator<Item = Image>, now: Instant) {
        self.0.extend(images.into_iter().map(|image| (image, now)));
    }
}

/// Which [`MemoryTarget`] a frame is drawn into.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct MemoryKey {
    /// Holds a capture, not the last frame of an output.
    capture: bool,
    format: vk::Format,
}

/// A target that is read back, kept for the next frame of its size and format.
struct MemoryTarget {
    image: Image,
    /// `None` until a frame is read back.
    buffer: Option<device::Buffer>,
    used: Instant,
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
    Screen(&'a DmabufKey),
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
    edge_colors: HashMap<u64, LinearRgba>,
    scene_format: TargetFormat,
    scene_formats: SceneFormats,
    half_frost: bool,
    fixed_now: Option<Instant>,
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
                textures: HashMap::new(),
                dmabufs: HashMap::new(),
                screens: HashMap::new(),
                wallpaper: None,
                cursor: None,
                wallpaper_id: 0,
                ramp: None,
                edge_samples: EdgeSamples::default(),
            }),
            atlas,
            upload_whole_atlas: false,
            edge_colors: HashMap::new(),
            scene_format: TargetFormat::Srgb8A8,
            scene_formats: SceneFormats::default(),
            half_frost: true,
            fixed_now: None,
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

    /// Client dmabufs that are imported now, in use or kept for the next commit.
    #[must_use]
    pub fn client_dmabuf_count(&self) -> usize {
        self.res.as_ref().map_or(0, |r| r.dmabufs.len())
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

    /// The textures made from client buffers, each image once however many buffers show it.
    #[must_use]
    pub fn client_texture_memory(&self) -> ClientTextureMemory {
        let mut memory = ClientTextureMemory::default();
        let Some(res) = &self.res else {
            return memory;
        };
        for texture in res.textures.values() {
            // An RGB copy of a video frame is this renderer's own.
            memory.uploaded += texture.rgb.as_ref().map_or(0, Image::bytes);
            if texture.image.dmabuf.is_none() {
                memory.uploaded += texture.image.bytes();
                memory.uploaded_count += 1;
            }
        }
        for buffer in res.dmabufs.values() {
            memory.imported += buffer.image.bytes();
            memory.imported_count += 1;
        }
        memory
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
        self.retire_edge_samples();
        self.dev.collect()?;
        self.dev.release_spare_memory();
        Ok(())
    }

    /// Frees the memory of uploads and what waited for the GPU, for when no frame comes that would
    /// do it. It does not wait for the GPU: what is still in use stays.
    pub fn release_uploads(&mut self) -> Result<(), RenderError> {
        self.dev.check()?;
        let now = self.now();
        let res = self.res.as_mut().expect("resources live until drop");
        res.recorder.flush_uploads(&self.dev)?;
        res.recorder
            .release_spares(&self.dev, now, Duration::ZERO)?;
        self.retire_edge_samples();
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
        self.retire_edge_samples();
        self.free_memory_targets(memory.into_values());
        // What still waits for the GPU becomes spare when it is done. The next `release_uploads`
        // empties the list, which the loop calls once it is quiet; the backends call this one
        // without a `trim`.
        self.dev.release_spare_memory();
    }

    /// Gives back what edge colours were sampled in; the next sampling makes it again.
    fn retire_edge_samples(&mut self) {
        let edge = std::mem::take(&mut self.res_mut().edge_samples);
        self.free(edge.images);
        if let Some(buffer) = edge.buffer {
            self.dev.retire_buffer(buffer);
        }
    }

    fn now(&self) -> Instant {
        self.fixed_now.unwrap_or_else(Instant::now)
    }

    /// The dmabufs clients may send and screens may have. Implicit modifiers are not among them.
    #[must_use]
    pub fn dmabuf_formats(&self) -> &[DmabufFormat] {
        &self.dev.dmabuf_formats
    }

    /// Shows a client's dmabuf as `buffer_id`. Every commit has its own id, also of a buffer that
    /// was here before. Nothing is copied, so the client must not get the buffer back before the
    /// last frame that shows it is done.
    pub fn import_dmabuf(
        &mut self,
        buffer_id: u64,
        desc: &DmabufDesc<'_>,
        opaque: bool,
    ) -> Result<(), RenderError> {
        let now = self.now();
        let key = DmabufKey::of(desc)?;
        let dev = &self.dev;
        let res = self.res.as_mut().expect("resources live until drop");
        let image = if let Some(known) = res.dmabufs.get_mut(&key) {
            known.used = now;
            Rc::clone(&known.image)
        } else {
            let image = dmabuf::import(dev, desc, &key, false)?;
            let image = Rc::new(image);
            let buffer = ClientBuffer {
                image: Rc::clone(&image),
                used: now,
            };
            res.dmabufs.insert(key, buffer);
            image
        };
        let texture = Texture {
            image,
            opaque,
            y_inverted: desc.y_inverted,
            unsynced: Cell::new(true),
            rgb: None,
        };
        self.set_texture(buffer_id, texture);
        Ok(())
    }

    fn ensure_screen(&mut self, desc: &DmabufDesc<'_>) -> Result<DmabufKey, RenderError> {
        let now = self.now();
        let key = DmabufKey::of(desc)?;
        let dev = &self.dev;
        let res = self.res.as_mut().expect("resources live until drop");
        if let Some(known) = res.screens.get_mut(&key) {
            known.used = now;
            return Ok(key);
        }
        let image = dmabuf::import(dev, desc, &key, true)?;
        if let Err(e) = res.pipelines.add_screen_format(dev, image.format) {
            dev.retire_image(image);
            return Err(e);
        }
        res.screens
            .insert(key.clone(), ScreenBuffer { image, used: now });
        Ok(key)
    }

    /// Uploads parts of a `wl_shm` buffer, `stride` bytes a row, into the texture of `buffer_id`.
    /// Without such a texture of that size and format, or with no `damage`, it uploads all of it.
    #[allow(clippy::too_many_arguments)]
    pub fn upload_shm(
        &mut self,
        buffer_id: u64,
        fourcc: u32,
        (width, height): (u32, u32),
        stride: usize,
        pixels: &[u8],
        damage: &[(u32, u32, u32, u32)],
        opaque: bool,
    ) -> Result<(), RenderError> {
        let format = dmabuf::shm_format(fourcc).ok_or_else(|| {
            RenderError::Backend(format!("no upload for the pixel format {fourcc:#x}"))
        })?;
        let row = width as usize * 4;
        let needed = stride
            .checked_mul((height as usize).saturating_sub(1))
            .and_then(|n| n.checked_add(row));
        if width == 0 || height == 0 || stride < row || needed.is_none_or(|n| pixels.len() < n) {
            return Err(RenderError::Backend(format!(
                "{} bytes are too few for {width}x{height} with {stride} bytes a row",
                pixels.len()
            )));
        }
        let have = self.res_mut().textures.get(&buffer_id).is_some_and(|t| {
            (t.image.width, t.image.height, t.image.format) == (width, height, format)
                && t.image.dmabuf.is_none()
        });
        let parts = if have && !damage.is_empty() {
            disjoint(damage, (width, height))
        } else {
            vec![(0, 0, width, height)]
        };
        if !have {
            let image = self
                .dev
                .create_image(width, height, format, ImageKind::Texture)?;
            self.set_texture(buffer_id, Texture::new(image, opaque));
        } else if parts.is_empty() {
            return Ok(());
        } else {
            // What was made from the old picture.
            self.edge_colors.remove(&buffer_id);
        }
        let dev = &self.dev;
        let Resources {
            recorder, textures, ..
        } = self.res.as_mut().expect("resources live until drop");
        let texture = textures.get_mut(&buffer_id).expect("made above");
        texture.opaque = opaque;
        let done = recorder.with_uploads(dev, |rec| {
            rec.upload_rows(dev, &texture.image, &parts, |(x, y, w, h)| {
                let (x, w) = (x as usize * 4, w as usize * 4);
                (y as usize..(y + h) as usize)
                    .map(move |line| &pixels[line * stride + x..line * stride + x + w])
            })
        });
        if done.is_err() {
            // Half an upload must not be shown.
            self.remove_texture(buffer_id);
        }
        done
    }

    /// Uploads an 8-bit RGBA client buffer, replacing the texture `buffer_id` had.
    pub fn import_rgba8(
        &mut self,
        buffer_id: u64,
        width: u32,
        height: u32,
        rgba: &[u8],
        opaque: bool,
    ) -> Result<(), RenderError> {
        let image = self.upload(width, height, vk::Format::R8G8B8A8_UNORM, 4, rgba)?;
        self.set_texture(buffer_id, Texture::new(image, opaque));
        Ok(())
    }

    /// Uploads a float RGBA client buffer (PQ, HLG or scRGB), replacing what `buffer_id` had.
    pub fn import_rgba32f(
        &mut self,
        buffer_id: u64,
        width: u32,
        height: u32,
        rgba_f32: &[f32],
        opaque: bool,
    ) -> Result<(), RenderError> {
        let bytes: Vec<u8> = rgba_f32.iter().flat_map(|v| v.to_ne_bytes()).collect();
        let image = self.upload(width, height, vk::Format::R32G32B32A32_SFLOAT, 16, &bytes)?;
        self.set_texture(buffer_id, Texture::new(image, opaque));
        Ok(())
    }

    /// The picture behind all windows, as RGBA pixels, or none.
    pub fn set_wallpaper_rgba(
        &mut self,
        wallpaper: Option<(u32, u32, &[u8])>,
    ) -> Result<(), RenderError> {
        let texture = match wallpaper {
            None => None,
            Some((w, h, rgba)) => Some(Texture::new(
                self.upload(w, h, vk::Format::R8G8B8A8_UNORM, 4, rgba)?,
                true,
            )),
        };
        let res = self.res_mut();
        res.wallpaper_id += 1;
        let old = std::mem::replace(&mut res.wallpaper, texture);
        self.free_texture(old);
        Ok(())
    }

    /// The pointer to draw where a frame has one and no client's buffer for it: RGBA pixels with
    /// premultiplied alpha, or none.
    pub fn set_cursor_rgba(
        &mut self,
        cursor: Option<(u32, u32, &[u8])>,
    ) -> Result<(), RenderError> {
        let texture = match cursor {
            None => None,
            Some((w, h, rgba)) => Some(Texture::new(
                self.upload(w, h, vk::Format::R8G8B8A8_UNORM, 4, rgba)?,
                false,
            )),
        };
        let old = std::mem::replace(&mut self.res_mut().cursor, texture);
        self.free_texture(old);
        Ok(())
    }

    pub fn remove_texture(&mut self, buffer_id: u64) {
        self.edge_colors.remove(&buffer_id);
        let res = self.res_mut();
        let old = res.textures.remove(&buffer_id);
        self.free_texture(old);
    }

    /// Removes the client textures that `keep` says no to.
    pub fn retain_textures(&mut self, keep: impl Fn(u64) -> bool) {
        let ids: Vec<u64> = self
            .res_mut()
            .textures
            .keys()
            .copied()
            .filter(|id| !keep(*id))
            .collect();
        for id in ids {
            self.remove_texture(id);
        }
    }

    /// Client textures there are now.
    #[must_use]
    pub fn texture_count(&self) -> usize {
        self.res.as_ref().map_or(0, |r| r.textures.len())
    }

    pub fn clear_textures(&mut self) {
        let ids: Vec<u64> = self.res_mut().textures.keys().copied().collect();
        for id in ids {
            self.remove_texture(id);
        }
    }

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

    /// As [`Self::capture_rgba`], into a client's dmabuf. Returns the fence as
    /// [`Self::render_to_dmabuf`] does.
    pub fn capture_to_dmabuf(
        &mut self,
        graph: &RenderGraph,
        look: CaptureLook,
        desc: &DmabufDesc<'_>,
    ) -> Result<(FrameStats, Option<OwnedFd>), RenderError> {
        self.render_to_buffer(
            &look.sized(graph),
            desc,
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
    /// the GPU: what [`crate::offscreen::OffscreenGlesRenderer::render_frame`] is for GLES. For
    /// measurements.
    pub fn render_unread(&mut self, graph: &RenderGraph) -> Result<FrameStats, RenderError> {
        let (width, height, _) = frame::output_size(graph);
        let memory = MemoryKey {
            capture: false,
            format: vk::Format::R8G8B8A8_UNORM,
        };
        let fresh = self.ensure_memory(memory, (width, height), Read::Never)?;
        let redraw = Redraw::Damage {
            buffer_age: u8::from(!fresh),
        };
        let target = Target::Memory(memory, Read::Never);
        let look = self.screen_look();
        let (stats, _) = self.render_frame(graph, &target, 255.0, redraw, Vec::new(), look)?;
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

    fn res_mut(&mut self) -> &mut Resources {
        self.res.as_mut().expect("resources live until drop")
    }

    fn set_texture(&mut self, buffer_id: u64, texture: Texture) {
        self.remove_texture(buffer_id);
        self.res_mut().textures.insert(buffer_id, texture);
    }

    fn upload(
        &mut self,
        width: u32,
        height: u32,
        format: vk::Format,
        pixel_bytes: usize,
        pixels: &[u8],
    ) -> Result<Image, RenderError> {
        let expected = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(pixel_bytes);
        if pixels.len() != expected || expected == 0 {
            return Err(RenderError::Backend(format!(
                "a {width}x{height} buffer needs {expected} bytes, got {}",
                pixels.len()
            )));
        }
        let res = self.res.as_mut().expect("resources live until drop");
        upload_new(
            &self.dev,
            &mut res.recorder,
            (width, height),
            format,
            pixels,
        )
    }

    /// Destroys images once the GPU no longer uses them.
    fn free(&self, images: impl IntoIterator<Item = Image>) {
        for image in images {
            self.dev.retire_image(image);
        }
    }

    /// A dmabuf's image stays while [`Resources::dmabufs`] has it.
    fn free_texture(&self, texture: Option<Texture>) {
        let Some(texture) = texture else { return };
        self.free(Rc::into_inner(texture.image).into_iter().chain(texture.rgb));
    }

    /// Draws the damage of `graph` into a screen's buffer, which holds the frame drawn `buffer_age`
    /// frames ago, or nothing usable for 0. The GPU starts when the `waits` sync_files have
    /// signalled and whoever used the buffer before is done.
    ///
    /// Returns a sync_file that signals when the picture is there; `None` when it is already.
    pub fn render_to_dmabuf(
        &mut self,
        graph: &RenderGraph,
        desc: &DmabufDesc<'_>,
        buffer_age: u8,
        waits: Vec<OwnedFd>,
    ) -> Result<(FrameStats, Option<OwnedFd>), RenderError> {
        let redraw = Redraw::Damage { buffer_age };
        self.render_to_buffer(graph, desc, redraw, waits, self.screen_look())
    }

    fn render_to_buffer(
        &mut self,
        graph: &RenderGraph,
        desc: &DmabufDesc<'_>,
        redraw: Redraw,
        mut waits: Vec<OwnedFd>,
        look: Look,
    ) -> Result<(FrameStats, Option<OwnedFd>), RenderError> {
        let (width, height, _) = frame::output_size(graph);
        if (desc.width, desc.height) != (width, height) {
            return Err(RenderError::Backend(format!(
                "a {}x{} buffer for a {width}x{height} output",
                desc.width, desc.height
            )));
        }
        let key = self.ensure_screen(desc)?;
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
            dmabuf::wait(fence, libc::POLLIN, Duration::from_secs(1));
        }
        Ok((stats, fence))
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

    /// Draws `graph` into `target`. A frame for the screen gives its fence; one for memory is done.
    fn render_frame(
        &mut self,
        graph: &RenderGraph,
        target: &Target<'_>,
        quant_steps: f32,
        redraw: Redraw,
        mut waits: Vec<OwnedFd>,
        look: Look,
    ) -> Result<(FrameStats, Option<OwnedFd>), RenderError> {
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
        self.sample_edge_colors(graph)?;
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
        self.build_pyramids(graph, key.output.format, now, &mut stats)?;

        let shown = self.shown_dmabufs(graph);
        self.make_rgb_copies(graph)?;
        for id in &shown {
            waits.extend(self.res_mut().textures[id].wait());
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
                Ok((stats, fence))
            }
            Err(e) => {
                self.forget_unfinished_frame(key, target, &shown);
                Err(e)
            }
        }
    }

    /// The buffers of `graph` that are dmabufs, each once.
    fn shown_dmabufs(&mut self, graph: &RenderGraph) -> Vec<u64> {
        let textures = &self.res_mut().textures;
        let mut out = Vec::new();
        frame::for_each_buffer(graph, |id, _| {
            if textures.get(&id).is_some_and(|t| t.image.dmabuf.is_some()) && !out.contains(&id) {
                out.push(id);
            }
        });
        out
    }

    /// Makes room for the RGB copies of YUV buffers that this frame needs. Drawing it fills them.
    fn make_rgb_copies(&mut self, graph: &RenderGraph) -> Result<(), RenderError> {
        let dev = &self.dev;
        let textures = &mut self
            .res
            .as_mut()
            .expect("resources live until drop")
            .textures;
        let mut done = Ok(());
        frame::for_each_buffer(graph, |id, needs_rgb| {
            if needs_rgb
                && done.is_ok()
                && let Some(t) = textures.get_mut(&id)
                && t.rgb.is_none()
                && t.image.chroma.is_some()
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

    /// Makes the target `key` stands for ready for a frame of this size. Returns whether it is new
    /// and so holds no frame.
    fn ensure_memory(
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

    fn free_memory_targets(&self, targets: impl IntoIterator<Item = MemoryTarget>) {
        for target in targets {
            self.dev.retire_image(target.image);
            if let Some(buffer) = target.buffer {
                self.dev.retire_buffer(buffer);
            }
        }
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
        let kept = after.min(SPARE_IMAGE_KEPT);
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
        waits: Vec<OwnedFd>,
        look: Look,
        stats: &mut FrameStats,
    ) -> Result<(FramePlan, Option<OwnedFd>), RenderError> {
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
            edge_samples: _,
            spare: _,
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
            edge_colors: &self.edge_colors,
            atlas: atlas_image,
            ramp: graph.ramp().and(ramp.as_ref()).map(|(_, image)| image),
            text: &text,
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

    /// Samples the dominant edge colour of buffers whose crossfade asks for one.
    fn sample_edge_colors(&mut self, graph: &RenderGraph) -> Result<(), RenderError> {
        let mut wanted: Vec<(u64, Option<Rect>, bool)> = Vec::new();
        let known = &self.edge_colors;
        let res = self.res.as_mut().expect("resources live until drop");
        for pass in &graph.passes {
            let PassKind::MainComposite { ops } = &pass.kind else {
                continue;
            };
            for op in ops {
                if let DrawOp::CrossfadeSurface {
                    old_buffer,
                    old_src_rect,
                    edge_fill_color: None,
                    edge_fill_alpha,
                    ..
                } = op
                    && *edge_fill_alpha > 0.001
                    && res.textures.contains_key(&old_buffer.id)
                    && !known.contains_key(&old_buffer.id)
                    && !wanted.iter().any(|w| w.0 == old_buffer.id)
                {
                    wanted.push((old_buffer.id, *old_src_rect, old_buffer.opaque));
                }
            }
        }
        if wanted.is_empty() {
            return Ok(());
        }
        let colors = sample_edge_colors(
            &self.dev,
            &res.pipelines,
            &mut res.recorder,
            &mut res.edge_samples,
            wanted
                .iter()
                .map(|&(id, src, opaque)| (&res.textures[&id], opaque, src)),
        )?;
        for (&(id, ..), color) in wanted.iter().zip(colors) {
            if let Some(color) = color {
                self.edge_colors.insert(id, color);
            }
        }
        Ok(())
    }

    /// Makes the small copies `graph` draws from and lacks, as `copies.rs` says. They stay for the
    /// next frames; [`Self::release_idle`] keeps them within a budget.
    fn build_pyramids(
        &mut self,
        graph: &RenderGraph,
        format: TargetFormat,
        now: Instant,
        stats: &mut FrameStats,
    ) -> Result<(), RenderError> {
        let primaries = graph.working_primaries();
        let frame_seq = self.frame_seq;
        let res = self.res.as_mut().expect("resources live until drop");
        let mut missing = copies::wanted(graph);
        missing.retain(|w| {
            let Some(pyramid) = res.pyramids.get_mut(&w.of) else {
                return true;
            };
            pyramid.last_used = now;
            pyramid.last_used_frame = frame_seq;
            pyramid.picture != w.picture || pyramid.primaries != primaries
        });
        if missing.is_empty() {
            return Ok(());
        }
        let has_one = |of| res.pyramids.contains_key(&of);
        let (make, wait) = copies::choose(missing, graph.output_rect, has_one);
        stats.copies_wait_at = wait.iter().map(|w| w.at).collect();
        for want in make {
            let res = self.res.as_mut().expect("resources live until drop");
            let Some(texture) = res.textures.get(&want.picture.0) else {
                continue;
            };
            let opaque = texture.opaque || want.opaque;
            // The old copy's images hold the new one.
            if let Some(old) = res.pyramids.remove(&want.of) {
                res.spare.give(old.levels, now);
            }
            let mut unused = Vec::new();
            let mut levels = Vec::new();
            let made = build_pyramid(
                &self.dev,
                &res.pipelines,
                &mut res.recorder,
                &mut res.spare,
                texture,
                opaque,
                &primaries,
                vk_format(format),
                &mut unused,
                &mut levels,
            );
            if made.is_err() {
                unused.append(&mut levels);
            }
            if !levels.is_empty() {
                let pyramid = Pyramid {
                    levels,
                    picture: want.picture,
                    primaries,
                    last_used: now,
                    last_used_frame: frame_seq,
                };
                res.pyramids.insert(want.of, pyramid);
                stats.mipmap_builds += 1;
            }
            res.spare.give(unused, now);
            made?;
        }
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
                    .chain(res.edge_samples.images)
                    .chain([res.atlas_image]),
            );
            if let Some(buffer) = res.edge_samples.buffer {
                self.dev.retire_buffer(buffer);
            }
            self.free_memory_targets(res.memory.into_values());
            let mut pipelines = res.pipelines;
            pipelines.destroy(&self.dev);
            res.recorder.destroy(&self.dev);
        }
    }
}

/// Takes the values that match out of `map`.
fn take_where<K: Clone + Eq + Hash, T>(
    map: &mut HashMap<K, T>,
    matches: impl Fn(&K, &T) -> bool,
) -> Vec<T> {
    let keys: Vec<K> = map
        .iter()
        .filter(|(k, v)| matches(k, v))
        .map(|(k, _)| k.clone())
        .collect();
    keys.iter().filter_map(|k| map.remove(k)).collect()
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

/// A new texture with `pixels`, uploaded before the next submission.
fn upload_new(
    dev: &Device,
    rec: &mut Recorder,
    (width, height): (u32, u32),
    format: vk::Format,
    pixels: &[u8],
) -> Result<Image, RenderError> {
    let image = dev.create_image(width, height, format, ImageKind::Texture)?;
    let done = rec.with_uploads(dev, |rec| {
        rec.upload(dev, &image, (0, 0, width, height), pixels)
    });
    match done {
        Ok(()) => Ok(image),
        Err(e) => {
            dev.retire_image(image);
            Err(e)
        }
    }
}

/// Halves `texture` again and again with a Lanczos-2 filter in linear light, as GLES does.
#[allow(clippy::too_many_arguments)]
fn build_pyramid(
    dev: &Device,
    pipelines: &Pipelines,
    rec: &mut Recorder,
    spare: &mut SpareImages,
    texture: &Texture,
    opaque: bool,
    working: &ColorPrimaries,
    format: vk::Format,
    scratch: &mut Vec<Image>,
    levels: &mut Vec<Image>,
) -> Result<(), RenderError> {
    let (mut w, mut h) = (texture.image.width, texture.image.height);
    if w <= 32 && h <= 32 {
        return Ok(());
    }
    rec.begin(dev)?;
    (w, h) = ((w / 2).max(1), (h / 2).max(1));
    levels.push(spare.take(dev, (w, h), format, ImageKind::Target)?);
    frame::decode_texture(
        dev, pipelines, rec, texture, opaque, None, working, true, &levels[0],
    )?;
    while (w > 32 || h > 32) && levels.len() < 6 {
        let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
        scratch.push(spare.take(dev, (nw, h), format, ImageKind::Target)?);
        levels.push(spare.take(dev, (nw, nh), format, ImageKind::Target)?);
        let n = levels.len();
        let from = &levels[n - 2];
        let across = &scratch[n - 2];
        frame::fill_from(
            dev,
            pipelines,
            rec,
            Program::Lanczos,
            &shaders::lanczos::Params {
                u_texel_step: [1.0 / w as f32, 0.0],
                u_support: (w as f32 / nw as f32).max(1.0),
            },
            from,
            across,
        )?;
        frame::fill_from(
            dev,
            pipelines,
            rec,
            Program::Lanczos,
            &shaders::lanczos::Params {
                u_texel_step: [0.0, 1.0 / h as f32],
                u_support: (h as f32 / nh as f32).max(1.0),
            },
            across,
            &levels[n - 1],
        )?;
        (w, h) = (nw, nh);
    }
    rec.submit(dev, texture.wait().into_iter().collect(), false)
        .map(|_| ())
}

/// `rects` inside `size`, joined where they overlap.
fn disjoint(
    rects: &[(u32, u32, u32, u32)],
    (width, height): (u32, u32),
) -> Vec<(u32, u32, u32, u32)> {
    // As left, top, right and bottom.
    let mut out: Vec<[u32; 4]> = Vec::with_capacity(rects.len());
    for (x, y, w, h) in rects {
        let mut new = [
            *x,
            *y,
            x.saturating_add(*w).min(width),
            y.saturating_add(*h).min(height),
        ];
        if new[0] >= new[2] || new[1] >= new[3] {
            continue;
        }
        while let Some(at) = out
            .iter()
            .position(|o| o[0] < new[2] && new[0] < o[2] && o[1] < new[3] && new[1] < o[3])
        {
            let o = out.swap_remove(at);
            new = [
                new[0].min(o[0]),
                new[1].min(o[1]),
                new[2].max(o[2]),
                new[3].max(o[3]),
            ];
        }
        out.push(new);
    }
    out.into_iter()
        .map(|[l, t, r, b]| (l, t, r - l, b - t))
        .collect()
}

/// The edge colour of each of `wanted` (a texture, whether it is opaque, the crop): each is drawn
/// into an image of its own and read back, in one submission that the CPU waits for once.
fn sample_edge_colors<'a>(
    dev: &Device,
    pipelines: &Pipelines,
    rec: &mut Recorder,
    kept: &mut EdgeSamples,
    wanted: impl ExactSizeIterator<Item = (&'a Texture, bool, Option<Rect>)>,
) -> Result<Vec<Option<LinearRgba>>, RenderError> {
    let side = EDGE_SAMPLE;
    let each = u64::from(side * side) * 8;
    let count = wanted.len();
    while kept.images.len() < count {
        kept.images
            .push(dev.create_image(side, side, HALF_FLOAT, ImageKind::Scene)?);
    }
    let bytes = each * count as u64;
    if kept.buffer.as_ref().is_none_or(|b| b.size < bytes) {
        if let Some(old) = kept.buffer.take() {
            dev.retire_buffer(old);
        }
        kept.buffer = Some(dev.create_buffer(bytes, vk::BufferUsageFlags::TRANSFER_DST, true)?);
    }
    let buffer = kept.buffer.as_mut().expect("made above");
    rec.begin(dev)?;
    let mut waits = Vec::new();
    for ((texture, opaque, src), (i, image)) in wanted.zip(kept.images.iter().enumerate()) {
        // What the image was last used for ran and was waited for, or never ran, if a sampling
        // failed and its recording was dropped. It is cleared whole.
        image.state.set(ImageState::Undefined);
        frame::decode_texture(
            dev,
            pipelines,
            rec,
            texture,
            opaque || texture.opaque,
            src,
            &ColorPrimaries::SRGB,
            false,
            image,
        )?;
        rec.read_back_at(dev, image, buffer, each * i as u64);
        waits.extend(texture.wait());
    }
    rec.submit_and_wait(dev, waits)?;
    let read = &buffer.bytes_mut()[..bytes as usize];
    Ok(read
        .chunks_exact(each as usize)
        .map(|sample| {
            let pixels: Vec<[f32; 4]> = sample
                .chunks_exact(8)
                .map(|px| [0, 2, 4, 6].map(|i| half_to_f32(u16::from_ne_bytes([px[i], px[i + 1]]))))
                .collect();
            sampled_edge_color(&pixels)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use poise_scene::SceneGraph;

    use super::*;

    #[test]
    fn damage_is_joined_where_it_overlaps_and_cut_to_the_buffer() {
        let size = (100, 50);
        assert_eq!(
            disjoint(&[(90, 40, 50, u32::MAX)], size),
            [(90, 40, 10, 10)]
        );
        assert_eq!(disjoint(&[(100, 0, 5, 5), (0, 0, 0, 5)], size), []);
        assert_eq!(
            disjoint(&[(0, 0, 10, 10), (10, 0, 10, 10)], size),
            [(0, 0, 10, 10), (10, 0, 10, 10)]
        );
        // The last joins the first two.
        assert_eq!(
            disjoint(&[(0, 0, 10, 10), (20, 0, 10, 10), (5, 5, 20, 2)], size),
            [(0, 0, 30, 10)]
        );
    }

    #[test]
    fn unit_half_rounds_to_the_nearest_half_float() {
        for (v, bits) in [
            (0.0, 0),
            (1.0, 0x3c00),
            (0.5, 0x3800),
            (0.333_251_95, 0x3555),
            (1.0 / 16384.0, 0x0400),
            (1.0 / 16_777_216.0, 1),
            // Carries into the next exponent.
            (0.999_999, 0x3c00),
        ] {
            assert_eq!(unit_half(v), bits, "{v}");
        }
    }

    /// The process may stand still between making a target ready and drawing into it.
    #[test]
    fn a_frame_never_frees_the_target_it_draws_into() {
        let mut vk = VulkanRenderBackend::new(VulkanDevicePreference::Software).unwrap();
        let t0 = Instant::now();
        let much_later = t0 + POOL_RELEASE_AFTER * 2;
        let output = Rect::new(0.0, 0.0, 64.0, 64.0);
        let graph = RenderGraph::compile(&SceneGraph::new(), output, vec![output]);

        vk.set_fixed_time(Some(t0));
        let [drawn, idle] = [false, true].map(|capture| MemoryKey {
            capture,
            format: vk::Format::R8G8B8A8_UNORM,
        });
        for key in [idle, drawn] {
            vk.ensure_memory(key, (64, 64), Read::Back).unwrap();
        }
        vk.set_fixed_time(Some(much_later));
        let look = vk.screen_look();
        let target = Target::Memory(drawn, Read::Back);
        vk.render_frame(&graph, &target, 255.0, Redraw::All, Vec::new(), look)
            .unwrap();
        let left: Vec<_> = vk.res_mut().memory.keys().copied().collect();
        assert_eq!(left, [drawn]);

        // The same for the screens' buffers.
        let [drawn, idle] = [1, 2].map(|fourcc| {
            let desc = DmabufDesc {
                width: 64,
                height: 64,
                fourcc,
                modifier: 0,
                planes: Vec::new(),
                y_inverted: false,
            };
            let format = vk::Format::R8G8B8A8_UNORM;
            let image = vk.dev.create_image(64, 64, format, ImageKind::Target);
            let screen = ScreenBuffer {
                image: image.unwrap(),
                used: t0,
            };
            let key = DmabufKey::of(&desc).unwrap();
            vk.res_mut().screens.insert(key.clone(), screen);
            key
        });
        let pool = vk.res_mut().pools[0].key;
        let target = Target::Screen(&drawn);
        vk.release_idle(Some((pool, &target)), much_later, RELEASE_AFTER);
        assert!(vk.res_mut().screens.contains_key(&drawn));
        assert!(!vk.res_mut().screens.contains_key(&idle));
    }
}
