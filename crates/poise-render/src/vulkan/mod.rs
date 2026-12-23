//! Stage 2 renderer on Vulkan 1.3: the GLES renderer's picture from the GLES renderer's shaders.
//!
//! `build.rs` compiles `src/shaders.rs` to SPIR-V, and [`frame`] draws a `RenderGraph` with graphics
//! pipelines step by step as `gles/mod.rs` does. `tests/vulkan_parity.rs` compares the two pixel by
//! pixel. The plan, and what is still missing, is in `docs/VULKAN.md`.
//!
//! Each output keeps its scene and effect targets between frames ([`pool`]), so a frame draws only what
//! changed. This stage draws into memory and waits for every frame; dmabufs and fences come next (V3).

mod device;
mod frame;
mod geometry;
mod pipelines;
mod pool;
mod recorder;
mod shaders;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ash::vk;
use poise_math::{ColorPrimaries, LinearRgba, Rect};
use poise_scene::sample_dominant_edge_color;
use tracing::{debug, info};

use crate::backend::{ActiveRendererKind, FrameStats, HdrFrame, RenderError};
use crate::font::GlyphAtlas;
use crate::graph::{DrawOp, PassKind, RenderGraph, ramp_texels};
use crate::png::RgbaFrame;
use crate::targets::{
    MAX_MIPMAP_CACHES, MAX_OUTPUT_POOLS, MIPMAP_BUDGET_BYTES, MIPMAP_IN_USE, OutputPoolKey,
    POOL_RELEASE_AFTER, RELEASE_AFTER, SceneFormats, TargetFormat, idle_since,
};
use device::{Device, Image, ImageKind};
use frame::{FrameContext, Output, Pyramid};
use pipelines::{EFFECT_FORMAT, Pipelines, Program};
use pool::{Environment, FramePlan, OutputPool, Redraw, vk_format};
use recorder::Recorder;

/// Default clear colour, the same as the GLES renderer's.
pub const DEFAULT_VK_CLEAR_LINEAR: LinearRgba = LinearRgba::new(0.005, 0.006, 0.011, 1.0);

/// Holds any light, whatever format the scene has: HDR scenes and edge colour samples.
const HALF_FLOAT: vk::Format = vk::Format::R16G16B16A16_SFLOAT;

/// Floats per text vertex: position, atlas UV, colour-glyph flag.
const TEXT_VERTEX_FLOATS: usize = 5;

/// Side of the target that a buffer's edge colour is sampled from.
const EDGE_SAMPLE: u32 = 32;

/// What the chosen Vulkan device offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VulkanCapabilities {
    pub device_name: String,
    pub api_version: (u32, u32, u32),
    pub is_software: bool,
    pub supports_f16_target: bool,
    pub supports_hdr10_format: bool,
    pub supports_dmabuf_import: bool,
    pub supports_sync_file: bool,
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
}

/// A client buffer on the GPU.
struct Texture {
    image: Image,
    opaque: bool,
}

impl Texture {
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
    /// Where frames for the CPU are drawn, by format.
    memory: Vec<MemoryTarget>,
    pyramids: HashMap<u64, Pyramid>,
    textures: HashMap<u64, Texture>,
    wallpaper: Option<Texture>,
    /// Tells one wallpaper upload from the next.
    wallpaper_id: u64,
    /// The last gamma-control ramp, one row, and what it was made from. It is kept while outputs
    /// without one draw, since an SDR output may take turns with an HDR one.
    ramp: Option<(Arc<[u16]>, Image)>,
}

/// A target that is read back, kept for the next frame of its size and format.
struct MemoryTarget {
    image: Image,
    buffer: device::Buffer,
    used: Instant,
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
    /// What the preferred device offers, without keeping it open.
    #[must_use]
    pub fn probe_capabilities(pref: VulkanDevicePreference) -> Option<VulkanCapabilities> {
        Device::new(pref, false)
            .ok()
            .map(|d| d.capabilities.clone())
    }

    /// A GPU, or Lavapipe when there is none.
    pub fn new_auto() -> Result<Self, RenderError> {
        Self::new(VulkanDevicePreference::Auto)
    }

    pub fn new_hardware_only() -> Result<Self, RenderError> {
        Self::new(VulkanDevicePreference::HardwareOnly)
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
        let mut pipelines = match Pipelines::new(&dev, HALF_FLOAT) {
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
                memory: Vec::new(),
                pyramids: HashMap::new(),
                textures: HashMap::new(),
                wallpaper: None,
                wallpaper_id: 0,
                ramp: None,
            }),
            atlas,
            upload_whole_atlas: false,
            edge_colors: HashMap::new(),
            scene_format: TargetFormat::default(),
            scene_formats: SceneFormats::default(),
            half_frost: false,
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
    /// `Rgba16F`.
    pub fn set_scene_format(&mut self, format: TargetFormat) -> Result<(), RenderError> {
        let res = self.res.as_mut().expect("resources live until drop");
        res.pipelines
            .add_scene_format(&self.dev, vk_format(format))?;
        self.scene_format = format;
        Ok(())
    }

    /// Makes the blurred backdrop copies at half the output's width and height. Off by default.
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

    #[must_use]
    pub fn output_pool_count(&self) -> usize {
        self.res.as_ref().map_or(0, |r| r.pools.len())
    }

    /// Frees what no frame has needed for `idle_for`, for when no frame comes that would do it.
    pub fn trim(&mut self, idle_for: Duration) {
        let now = self.now();
        self.release_idle(None, now, idle_for);
    }

    /// Frees all that the next frame can make again: output targets, thumbnails and the memory
    /// frames are read back through.
    pub fn release_rebuildable(&mut self) {
        let res = self.res_mut();
        let images: Vec<Image> = res
            .pools
            .drain(..)
            .flat_map(OutputPool::into_images)
            .chain(res.pyramids.drain().flat_map(|(_, p)| p.levels))
            .collect();
        let memory = std::mem::take(&mut res.memory);
        self.free(images);
        self.free_memory_targets(memory);
    }

    fn now(&self) -> Instant {
        self.fixed_now.unwrap_or_else(Instant::now)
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
        self.set_texture(buffer_id, Texture { image, opaque });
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
        self.set_texture(buffer_id, Texture { image, opaque });
        Ok(())
    }

    /// The picture behind all windows, as RGBA pixels, or none.
    pub fn set_wallpaper_rgba(
        &mut self,
        wallpaper: Option<(u32, u32, &[u8])>,
    ) -> Result<(), RenderError> {
        let texture = match wallpaper {
            None => None,
            Some((w, h, rgba)) => Some(Texture {
                image: self.upload(w, h, vk::Format::R8G8B8A8_UNORM, 4, rgba)?,
                opaque: true,
            }),
        };
        let res = self.res_mut();
        res.wallpaper_id += 1;
        let old = std::mem::replace(&mut res.wallpaper, texture);
        self.free(old.map(|t| t.image));
        Ok(())
    }

    pub fn remove_texture(&mut self, buffer_id: u64) {
        self.edge_colors.remove(&buffer_id);
        let res = self.res_mut();
        let old = res.textures.remove(&buffer_id).map(|t| t.image);
        let levels = res.pyramids.remove(&buffer_id).map(|p| p.levels);
        self.free(old.into_iter().chain(levels.into_iter().flatten()));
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
        let (stats, w, h, bytes) =
            self.render_to_memory(graph, vk::Format::R32G32B32A32_SFLOAT, 16, 0.0, Redraw::All)?;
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
        self.render_rgba8(graph, Redraw::All)
    }

    /// Draws the damage of `graph` and returns the whole picture. Every call draws into the same
    /// memory while the size stays, so frame after frame of one output `buffer_age` is 1; 0 writes
    /// every pixel.
    pub fn render_rgba_with_age(
        &mut self,
        graph: &RenderGraph,
        buffer_age: u8,
    ) -> Result<(FrameStats, RgbaFrame), RenderError> {
        self.render_rgba8(graph, Redraw::Damage { buffer_age })
    }

    fn render_rgba8(
        &mut self,
        graph: &RenderGraph,
        redraw: Redraw,
    ) -> Result<(FrameStats, RgbaFrame), RenderError> {
        let (stats, w, h, bytes) =
            self.render_to_memory(graph, vk::Format::R8G8B8A8_UNORM, 4, 255.0, redraw)?;
        let frame = RgbaFrame::from_rgba(w, h, bytes)
            .map_err(|e| RenderError::Backend(format!("rgba8 readback error: {e}")))?;
        Ok((stats, frame))
    }

    /// Draws `graph` and packs it as `A2B10G10R10`.
    pub fn render_abgr2101010(
        &mut self,
        graph: &RenderGraph,
    ) -> Result<(FrameStats, Vec<u32>), RenderError> {
        let (stats, hdr) = self.render_hdr(graph)?;
        Ok((stats, hdr.pack_abgr2101010()))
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

    /// Frees images. Every submission is waited for before control leaves this backend, so the GPU
    /// uses none of them.
    fn free(&self, images: impl IntoIterator<Item = Image>) {
        for image in images {
            // SAFETY: see above.
            unsafe { self.dev.destroy_image(image) };
        }
    }

    fn render_to_memory(
        &mut self,
        graph: &RenderGraph,
        format: vk::Format,
        pixel_bytes: u64,
        quant_steps: f32,
        redraw: Redraw,
    ) -> Result<(FrameStats, u32, u32, Vec<u8>), RenderError> {
        for pass in &graph.passes {
            if let PassKind::CustomPass(spec) = &pass.kind {
                return Err(RenderError::Backend(format!(
                    "the Vulkan renderer cannot run the custom shader `{}`",
                    spec.effect_id
                )));
            }
        }
        let (width, height, _) = frame::output_size(graph);
        let now = self.now();
        self.frame_seq += 1;
        let (memory, fresh) = self.ensure_memory(width, height, format, pixel_bytes, now)?;
        let redraw = match redraw {
            Redraw::Damage { .. } if fresh => Redraw::Damage { buffer_age: 0 },
            other => other,
        };
        let pool = self.ensure_pool(graph, now)?;
        let key = self.res_mut().pools[pool].key;
        // After this frame has marked what it needs, so nothing it uses is freed and made again.
        self.release_idle(Some(key), now, RELEASE_AFTER);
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
        stats.mipmap_builds = self.build_pyramids(graph, key.format, now)?;

        let drawn = self.record_and_wait(graph, key, memory, quant_steps, redraw, &mut stats);
        match drawn {
            Ok(plan) => {
                match plan.draws_xray() {
                    Some(true) => self.xray_misses += 1,
                    Some(false) if !plan.slices.is_empty() => self.xray_hits += 1,
                    _ => {}
                }
                if let Some(pool) = self.pool_mut(key) {
                    pool.finish(plan);
                }
            }
            Err(e) => {
                self.forget_unfinished_frame(key);
                return Err(e);
            }
        }
        // The rows come bottom first.
        let row = (u64::from(width) * pixel_bytes) as usize;
        let size = row * height as usize;
        let bytes = self.res_mut().memory[memory].buffer.bytes_mut()[..size]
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

    /// The index of the target frames of this size and format are read back from, and whether it
    /// is new and so holds no frame.
    fn ensure_memory(
        &mut self,
        width: u32,
        height: u32,
        format: vk::Format,
        pixel_bytes: u64,
        now: Instant,
    ) -> Result<(usize, bool), RenderError> {
        let memory = &mut self.res.as_mut().expect("resources live until drop").memory;
        let at = memory.iter().position(|m| m.image.format == format);
        if let Some(at) = at {
            let m = &mut memory[at];
            if (m.image.width, m.image.height) == (width, height) {
                m.used = now;
                return Ok((at, false));
            }
            let old = memory.swap_remove(at);
            self.free_memory_targets([old]);
        }
        let image = self
            .dev
            .create_image(width, height, format, ImageKind::Target)?;
        let size = u64::from(width) * u64::from(height) * pixel_bytes;
        let buffer = self
            .dev
            .create_buffer(size, vk::BufferUsageFlags::TRANSFER_DST, true);
        let buffer = match buffer {
            Ok(b) => b,
            Err(e) => {
                self.free([image]);
                return Err(e);
            }
        };
        let memory = &mut self.res_mut().memory;
        memory.push(MemoryTarget {
            image,
            buffer,
            used: now,
        });
        Ok((memory.len() - 1, true))
    }

    fn free_memory_targets(&self, targets: impl IntoIterator<Item = MemoryTarget>) {
        for target in targets {
            // SAFETY: as in `free`.
            unsafe {
                self.dev.destroy_image(target.image);
                self.dev.destroy_buffer(target.buffer);
            }
        }
    }

    fn pool_mut(&mut self, key: OutputPoolKey) -> Option<&mut OutputPool> {
        self.res_mut().pools.iter_mut().find(|p| p.key == key)
    }

    /// The index of the pool of `graph`'s output, with every target the frame needs.
    fn ensure_pool(&mut self, graph: &RenderGraph, now: Instant) -> Result<usize, RenderError> {
        let (width, height, _) = frame::output_size(graph);
        let (w, h) = (width as i32, height as i32);
        let format = self.scene_formats.choose(
            graph,
            graph.needs_float_scene(),
            (w, h),
            now,
            self.scene_format,
        );
        let key = OutputPoolKey::from_output(graph.output_rect, w, h, format);
        let dev = &self.dev;
        let pools = &mut self.res.as_mut().expect("resources live until drop").pools;
        let mut stale: Vec<Image> = Vec::new();
        let at = pools.iter().position(|p| p.key == key);
        let made = match at {
            Some(at) => Ok(at),
            None => {
                // The output's pool in another format holds an old picture from now on.
                let elsewhere = |p: &OutputPool| OutputPoolKey { format, ..p.key } != key;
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

    /// Frees targets no frame has needed for `after`. `keep` is the output being drawn; without one
    /// no output loses its scene.
    fn release_idle(&mut self, keep: Option<OutputPoolKey>, now: Instant, after: Duration) {
        let frame_seq = self.frame_seq;
        let res = self.res_mut();
        let mut freed: Vec<Image> = Vec::new();
        for pool in &mut res.pools {
            pool.release_idle(now, after, &mut freed);
        }
        if let Some(keep) = keep {
            while let Some(old) = res.pools.iter().position(|p| {
                p.key != keep && idle_since(Some(p.last_used), now, POOL_RELEASE_AFTER)
            }) {
                freed.extend(res.pools.swap_remove(old).into_images());
            }
        }
        // The last frame of every output: what each output drew last time.
        let recent_frames = res.pools.len().max(1) as u64;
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
        let mut memory = Vec::new();
        while let Some(old) = res
            .memory
            .iter()
            .position(|m| idle_since(Some(m.used), now, after))
        {
            memory.push(res.memory.swap_remove(old));
        }
        self.free(freed);
        self.free_memory_targets(memory);
    }

    fn record_and_wait(
        &mut self,
        graph: &RenderGraph,
        key: OutputPoolKey,
        memory: usize,
        quant_steps: f32,
        redraw: Redraw,
        stats: &mut FrameStats,
    ) -> Result<FramePlan, RenderError> {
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
            wallpaper,
            wallpaper_id,
            ramp,
        } = self.res.as_mut().expect("resources live until drop");
        let pool = pools
            .iter_mut()
            .find(|p| p.key == key)
            .expect("made by ensure_pool");
        let space = graph.scene_space();
        let env = Environment {
            clear_color: self.clear_color,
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
        let ctx = FrameContext {
            dev,
            pipelines,
            textures,
            wallpaper: wallpaper.as_ref(),
            pool,
            pyramids,
            edge_colors: &self.edge_colors,
            atlas: atlas_image,
            ramp: graph.ramp().and(ramp.as_ref()).map(|(_, image)| image),
            text: &text,
        };
        let target = &targets[memory];
        let output = Output {
            image: &target.image,
            quant_steps,
        };
        ctx.render(rec, graph, self.clear_color, &output, &plan, stats)?;
        rec.read_back(dev, &target.image, &target.buffer);
        rec.submit_and_wait(dev)?;
        self.upload_whole_atlas = false;
        Ok(plan)
    }

    /// After a frame that was recorded in part and never ran: what the images' tracked states and
    /// the glyph atlas say has not happened. The output's targets are made again, and the atlas is
    /// uploaded whole. Client textures are left as they were: a frame only samples them.
    fn forget_unfinished_frame(&mut self, key: OutputPoolKey) {
        self.upload_whole_atlas = true;
        let res = self.res_mut();
        let images: Vec<Image> = match res.pools.iter().position(|p| p.key == key) {
            Some(at) => res.pools.swap_remove(at).into_images().collect(),
            None => Vec::new(),
        };
        let memory = std::mem::take(&mut res.memory);
        self.free(images);
        self.free_memory_targets(memory);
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
        for (id, src, opaque) in wanted {
            let texture = &res.textures[&id];
            let color = sample_edge_color(
                &self.dev,
                &res.pipelines,
                &mut res.recorder,
                texture,
                opaque || texture.opaque,
                src,
            )?;
            if let Some(color) = color {
                self.edge_colors.insert(id, color);
            }
        }
        Ok(())
    }

    /// Makes the halved copies this frame's thumbnails lack. They stay for the next frames;
    /// [`Self::release_idle`] keeps them within a budget. Returns how many buffers were halved.
    fn build_pyramids(
        &mut self,
        graph: &RenderGraph,
        format: TargetFormat,
        now: Instant,
    ) -> Result<usize, RenderError> {
        let primaries = graph.working_primaries();
        let mut builds = 0;
        for pass in &graph.passes {
            let PassKind::MipmapDownscale { buffer, .. } = &pass.kind else {
                continue;
            };
            let frame_seq = self.frame_seq;
            let res = self.res.as_mut().expect("resources live until drop");
            let known = res.pyramids.get_mut(&buffer.id);
            if let Some(pyramid) = known
                && pyramid.primaries == primaries
            {
                pyramid.last_used = now;
                pyramid.last_used_frame = frame_seq;
                continue;
            }
            let Some(texture) = res.textures.get(&buffer.id) else {
                continue;
            };
            let opaque = texture.opaque || buffer.opaque;
            let mut unused = Vec::new();
            let mut levels = Vec::new();
            let made = build_pyramid(
                &self.dev,
                &res.pipelines,
                &mut res.recorder,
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
                let old = res.pyramids.remove(&buffer.id);
                unused.extend(old.into_iter().flat_map(|p| p.levels));
                while res.pyramids.len() >= MAX_MIPMAP_CACHES {
                    let oldest = res
                        .pyramids
                        .iter()
                        .min_by_key(|(_, p)| p.last_used_frame)
                        .map(|(id, _)| *id);
                    let Some(old) = oldest.and_then(|id| res.pyramids.remove(&id)) else {
                        break;
                    };
                    unused.extend(old.levels);
                }
                res.pyramids.insert(
                    buffer.id,
                    Pyramid {
                        levels,
                        primaries,
                        last_used: now,
                        last_used_frame: frame_seq,
                    },
                );
                builds += 1;
            }
            self.free(unused);
            made?;
        }
        Ok(builds)
    }
}

impl Drop for VulkanRenderBackend {
    fn drop(&mut self) {
        let Some(res) = self.res.take() else {
            return;
        };
        // SAFETY: once the device is idle nothing uses these, and the device is dropped after.
        unsafe {
            let _ = self.dev.raw.device_wait_idle();
            let textures = res
                .textures
                .into_values()
                .chain(res.wallpaper)
                .map(|t| t.image);
            for image in textures
                .chain(res.pyramids.into_values().flat_map(|p| p.levels))
                .chain(res.pools.into_iter().flat_map(OutputPool::into_images))
                .chain(res.ramp.map(|(_, image)| image))
                .chain([res.atlas_image])
            {
                self.dev.destroy_image(image);
            }
            for target in res.memory {
                self.dev.destroy_image(target.image);
                self.dev.destroy_buffer(target.buffer);
            }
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

/// A new texture with `pixels`, uploaded before this returns.
fn upload_new(
    dev: &Device,
    rec: &mut Recorder,
    (width, height): (u32, u32),
    format: vk::Format,
    pixels: &[u8],
) -> Result<Image, RenderError> {
    let image = dev.create_image(width, height, format, ImageKind::Texture)?;
    let done = rec
        .begin(dev)
        .and_then(|()| rec.upload(dev, &image, (0, 0, width, height), pixels))
        .and_then(|()| rec.submit_and_wait(dev));
    match done {
        Ok(()) => Ok(image),
        Err(e) => {
            // SAFETY: the upload was waited for, or never submitted.
            unsafe { dev.destroy_image(image) };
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
    scratch.push(dev.create_image(w, h, format, ImageKind::Scene)?);
    frame::decode_texture(
        dev,
        pipelines,
        rec,
        texture,
        opaque,
        None,
        working,
        &scratch[0],
    )?;
    while (w > 32 || h > 32) && levels.len() < 6 {
        let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
        scratch.push(dev.create_image(nw, h, format, ImageKind::Target)?);
        levels.push(dev.create_image(nw, nh, format, ImageKind::Target)?);
        let n = levels.len();
        let from = if n == 1 { &scratch[0] } else { &levels[n - 2] };
        let across = &scratch[n];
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
    rec.submit_and_wait(dev)
}

fn sample_edge_color(
    dev: &Device,
    pipelines: &Pipelines,
    rec: &mut Recorder,
    texture: &Texture,
    opaque: bool,
    src: Option<Rect>,
) -> Result<Option<LinearRgba>, RenderError> {
    let side = EDGE_SAMPLE;
    let linear = dev.create_image(side, side, HALF_FLOAT, ImageKind::Scene)?;
    let encoded = dev.create_image(side, side, EFFECT_FORMAT, ImageKind::Target);
    let bytes = u64::from(side * side * 4);
    let buffer = dev.create_buffer(bytes, vk::BufferUsageFlags::TRANSFER_DST, true);
    let mut result = Ok(None);
    let (encoded, buffer) = match (encoded, buffer) {
        (Ok(e), Ok(b)) => (Some(e), Some(b)),
        (e, b) => {
            let (e, b) = match (e, b) {
                (Err(err), b) => {
                    result = Err(err);
                    (None, b.ok())
                }
                (e, Err(err)) => {
                    result = Err(err);
                    (e.ok(), None)
                }
                (e, b) => (e.ok(), b.ok()),
            };
            (e, b)
        }
    };
    let mut buffer = buffer;
    if let (Some(encoded), Some(buffer)) = (&encoded, &mut buffer) {
        let drawn = rec
            .begin(dev)
            .and_then(|()| {
                frame::decode_texture(
                    dev,
                    pipelines,
                    rec,
                    texture,
                    opaque,
                    src,
                    &ColorPrimaries::SRGB,
                    &linear,
                )
            })
            .and_then(|()| {
                frame::fill_from(
                    dev,
                    pipelines,
                    rec,
                    Program::EncodeSrgb,
                    &shaders::NoParams,
                    &linear,
                    encoded,
                )
            })
            .and_then(|()| {
                rec.read_back(dev, encoded, buffer);
                rec.submit_and_wait(dev)
            });
        result = drawn.map(|()| {
            let rows: Vec<u8> = buffer.bytes_mut()[..bytes as usize]
                .chunks_exact(side as usize * 4)
                .rev()
                .flatten()
                .copied()
                .collect();
            sample_dominant_edge_color(&rows, side, side)
        });
    }
    // SAFETY: the pass was waited for, or never submitted.
    unsafe {
        dev.destroy_image(linear);
        if let Some(e) = encoded {
            dev.destroy_image(e);
        }
        if let Some(b) = buffer {
            dev.destroy_buffer(b);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::unit_half;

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
}
