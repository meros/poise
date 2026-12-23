//! Stage 2 renderer on Vulkan 1.3: the GLES renderer's picture from the GLES renderer's shaders.
//!
//! `build.rs` compiles `src/shaders.rs` to SPIR-V, and [`frame`] draws a `RenderGraph` with graphics
//! pipelines step by step as `gles/mod.rs` does. `tests/vulkan_parity.rs` compares the two pixel by
//! pixel. The plan, and what is still missing, is in `docs/VULKAN.md`.
//!
//! This stage draws whole frames into memory and waits for them. Partial damage and several outputs
//! (V2), dmabufs and fences (V3) come next.

mod device;
mod frame;
mod geometry;
mod pipelines;
mod recorder;
mod shaders;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use ash::vk;
use poise_math::{ColorPrimaries, LinearRgba, Rect};
use poise_scene::sample_dominant_edge_color;
use tracing::{debug, info};

use crate::backend::{ActiveRendererKind, FrameStats, HdrFrame, RenderError};
use crate::font::GlyphAtlas;
use crate::graph::{DrawOp, PassId, PassKind, RenderGraph, ramp_texels};
use crate::png::RgbaFrame;
use device::{Device, Image, ImageKind};
use frame::{EffectTargets, FrameContext, MAX_KAWASE_LEVELS, Output, Pyramid};
use pipelines::{EFFECT_FORMAT, Pipelines, Program};
use recorder::Recorder;

/// Default clear colour, the same as the GLES renderer's.
pub const DEFAULT_VK_CLEAR_LINEAR: LinearRgba = LinearRgba::new(0.005, 0.006, 0.011, 1.0);

/// The linear targets: scene, groups, thumbnails and blur pyramid.
const SCENE_FORMAT: vk::Format = vk::Format::R16G16B16A16_SFLOAT;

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
    scene: Option<Image>,
    effects: Option<EffectTargets>,
    groups: HashMap<PassId, Image>,
    pyramids: HashMap<u64, Pyramid>,
    textures: HashMap<u64, Texture>,
    wallpaper: Option<Texture>,
    /// The last gamma-control ramp, one row, and what it was made from. It is kept while outputs
    /// without one draw, since an SDR output may take turns with an HDR one.
    ramp: Option<(Arc<[u16]>, Image)>,
}

/// Draws compiled `RenderGraph`s with Vulkan.
pub struct VulkanRenderBackend {
    /// `Some` until `Drop`.
    res: Option<Resources>,
    atlas: GlyphAtlas,
    /// The atlas texture may lack glyphs that [`GlyphAtlas`] no longer calls dirty.
    upload_whole_atlas: bool,
    edge_colors: HashMap<u64, LinearRgba>,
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
        let mut pipelines = match Pipelines::new(&dev) {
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
                scene: None,
                effects: None,
                groups: HashMap::new(),
                pyramids: HashMap::new(),
                textures: HashMap::new(),
                wallpaper: None,
                ramp: None,
            }),
            atlas,
            upload_whole_atlas: false,
            edge_colors: HashMap::new(),
            clear_color: DEFAULT_VK_CLEAR_LINEAR,
            dev,
        })
    }

    #[must_use]
    pub fn capabilities(&self) -> &VulkanCapabilities {
        &self.dev.capabilities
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
        let old = std::mem::replace(&mut self.res_mut().wallpaper, texture);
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

    /// Draws `graph` and returns its encoded colours as floats.
    pub fn render_hdr(
        &mut self,
        graph: &RenderGraph,
    ) -> Result<(FrameStats, HdrFrame), RenderError> {
        let (stats, w, h, bytes) =
            self.render_to_memory(graph, vk::Format::R32G32B32A32_SFLOAT, 16, 0.0)?;
        let floats = bytes
            .chunks_exact(4)
            .map(|b| f32::from_ne_bytes([b[0], b[1], b[2], b[3]]))
            .collect();
        let frame = HdrFrame::from_f32(w, h, floats, graph.output_color.clone())?;
        Ok((stats, frame))
    }

    /// Draws `graph` and returns it as 8-bit pixels.
    pub fn render_rgba(
        &mut self,
        graph: &RenderGraph,
    ) -> Result<(FrameStats, RgbaFrame), RenderError> {
        let (stats, w, h, bytes) =
            self.render_to_memory(graph, vk::Format::R8G8B8A8_UNORM, 4, 255.0)?;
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
    ) -> Result<(FrameStats, u32, u32, Vec<u8>), RenderError> {
        let (width, height, _) = frame::output_size(graph);
        self.ensure_targets(graph)?;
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
        stats.mipmap_builds = self.build_pyramids(graph)?;

        let out = self
            .dev
            .create_image(width, height, format, ImageKind::Target)?;
        let size = u64::from(width) * u64::from(height) * pixel_bytes;
        let buffer = self
            .dev
            .create_buffer(size, vk::BufferUsageFlags::TRANSFER_DST, true);
        let mut buffer = match buffer {
            Ok(b) => b,
            Err(e) => {
                self.free([out]);
                return Err(e);
            }
        };
        let drawn = self.record_and_wait(graph, &out, &buffer, quant_steps, &mut stats);
        if drawn.is_err() {
            self.forget_unfinished_frame();
        }
        let bytes = drawn.map(|()| {
            // The rows come bottom first.
            let row = (u64::from(width) * pixel_bytes) as usize;
            buffer.bytes_mut()[..size as usize]
                .chunks_exact(row)
                .rev()
                .flatten()
                .copied()
                .collect()
        });
        self.free([out]);
        // SAFETY: the frame was waited for, or never submitted.
        unsafe { self.dev.destroy_buffer(buffer) };
        debug!(
            width,
            height,
            draw_ops = stats.draw_op_count,
            "Vulkan frame done"
        );
        Ok((stats, width, height, bytes?))
    }

    fn record_and_wait(
        &mut self,
        graph: &RenderGraph,
        out: &Image,
        buffer: &device::Buffer,
        quant_steps: f32,
        stats: &mut FrameStats,
    ) -> Result<(), RenderError> {
        let dev = &self.dev;
        let Resources {
            recorder: rec,
            pipelines,
            atlas_image,
            scene,
            effects,
            groups,
            pyramids,
            textures,
            wallpaper,
            ramp,
        } = self.res.as_mut().expect("resources live until drop");
        rec.begin(dev)?;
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
            scene: scene.as_ref().expect("made by ensure_targets"),
            effects: effects.as_ref(),
            groups,
            pyramids,
            edge_colors: &self.edge_colors,
            atlas: atlas_image,
            ramp: graph.ramp().and(ramp.as_ref()).map(|(_, image)| image),
            text: &text,
        };
        let output = Output {
            image: out,
            quant_steps,
        };
        ctx.render(rec, graph, self.clear_color, &output, stats)?;
        rec.read_back(dev, out, buffer);
        rec.submit_and_wait(dev)?;
        self.upload_whole_atlas = false;
        Ok(())
    }

    /// After a frame that was recorded in part and never ran: what the images' tracked states and
    /// the glyph atlas say has not happened. Draw targets are made again, and the atlas is uploaded
    /// whole. Client textures are left as they were: a frame only samples them.
    fn forget_unfinished_frame(&mut self) {
        self.upload_whole_atlas = true;
        let res = self.res_mut();
        let effects = res.effects.take().map(EffectTargets::into_images);
        let images: Vec<Image> = res
            .scene
            .take()
            .into_iter()
            .chain(effects.into_iter().flatten())
            .chain(res.groups.drain().map(|(_, image)| image))
            .collect();
        self.free(images);
    }

    /// Makes the targets this frame needs, and frees those of another size.
    fn ensure_targets(&mut self, graph: &RenderGraph) -> Result<(), RenderError> {
        let (width, height, scale) = frame::output_size(graph);
        let dev = &self.dev;
        let res = self.res.as_mut().expect("resources live until drop");
        let mut stale = Vec::new();
        if res
            .scene
            .as_ref()
            .is_some_and(|s| (s.width, s.height) != (width, height))
        {
            stale.extend(res.scene.take());
            if let Some(e) = res.effects.take() {
                stale.extend(e.into_images());
            }
        }
        let mut wanted: HashMap<PassId, (u32, u32)> = HashMap::new();
        let (mut blur, mut glass, mut xray) = (false, false, false);
        for pass in &graph.passes {
            match &pass.kind {
                PassKind::OffscreenGroup { bounds, .. } if !bounds.is_empty() => {
                    wanted.insert(
                        pass.id,
                        frame::group_size(*bounds, graph.output_rect, scale),
                    );
                }
                PassKind::BackdropBlur { xray: x, .. } => {
                    blur = true;
                    xray |= x;
                }
                PassKind::LiquidGlass { .. } => glass = true,
                _ => {}
            }
        }
        let gone: Vec<PassId> = res
            .groups
            .iter()
            .filter(|(id, i)| wanted.get(id) != Some(&(i.width, i.height)))
            .map(|(id, _)| *id)
            .collect();
        stale.extend(gone.iter().filter_map(|id| res.groups.remove(id)));
        for image in stale {
            // SAFETY: every earlier frame was waited for.
            unsafe { dev.destroy_image(image) };
        }

        if res.scene.is_none() {
            res.scene = Some(dev.create_image(width, height, SCENE_FORMAT, ImageKind::Scene)?);
        }
        for (id, (w, h)) in wanted {
            if let std::collections::hash_map::Entry::Vacant(slot) = res.groups.entry(id) {
                slot.insert(dev.create_image(w, h, SCENE_FORMAT, ImageKind::Scene)?);
            }
        }
        if !(blur || glass) {
            return Ok(());
        }
        let rec = &mut res.recorder;
        rec.begin(dev)?;
        // A blur writes only the region it needs and may sample a little beyond it.
        let mut cleared = |w, h, format| -> Result<Image, RenderError> {
            let image = dev.create_image(w, h, format, ImageKind::Target)?;
            rec.clear(dev, &image);
            Ok(image)
        };
        let mut changed = false;
        if res.effects.is_none() {
            let level = |i: u32| ((width >> (i + 1)).max(1), (height >> (i + 1)).max(1));
            let mut pyramid = || -> Result<Vec<Image>, RenderError> {
                (0..MAX_KAWASE_LEVELS as u32)
                    .map(|i| cleared(level(i).0, level(i).1, SCENE_FORMAT))
                    .collect()
            };
            let (down, up) = (pyramid()?, pyramid()?);
            res.effects = Some(EffectTargets {
                sharp: cleared(width, height, EFFECT_FORMAT)?,
                frost: cleared(width, height, EFFECT_FORMAT)?,
                frost_wide: None,
                xray: None,
                down,
                up,
            });
            changed = true;
        }
        let effects = res.effects.as_mut().expect("just made");
        if glass && effects.frost_wide.is_none() {
            effects.frost_wide = Some(cleared(width, height, EFFECT_FORMAT)?);
            changed = true;
        }
        if xray && effects.xray.is_none() {
            effects.xray = Some(cleared(width, height, EFFECT_FORMAT)?);
            changed = true;
        }
        if changed {
            rec.submit_and_wait(dev)?;
        }
        Ok(())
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

    /// Makes the halved copies for this frame's thumbnails and frees those no thumbnail uses.
    /// Returns how many buffers were halved.
    fn build_pyramids(&mut self, graph: &RenderGraph) -> Result<usize, RenderError> {
        let dev = &self.dev;
        let working = graph.working_primaries();
        let res = self.res.as_mut().expect("resources live until drop");
        let mut seen = HashSet::new();
        let mut builds = 0;
        for pass in &graph.passes {
            let PassKind::MipmapDownscale { buffer, .. } = &pass.kind else {
                continue;
            };
            seen.insert(buffer.id);
            if res.pyramids.contains_key(&buffer.id) {
                continue;
            }
            let Some(texture) = res.textures.get(&buffer.id) else {
                continue;
            };
            let opaque = texture.opaque || buffer.opaque;
            let mut scratch = Vec::new();
            let mut levels = Vec::new();
            let made = build_pyramid(
                dev,
                &res.pipelines,
                &mut res.recorder,
                texture,
                opaque,
                &working,
                &mut scratch,
                &mut levels,
            );
            let failed = made.is_err();
            for image in scratch.into_iter().chain(if failed {
                std::mem::take(&mut levels)
            } else {
                Vec::new()
            }) {
                // SAFETY: `build_pyramid` waited, or submitted nothing.
                unsafe { dev.destroy_image(image) };
            }
            made?;
            if !levels.is_empty() {
                res.pyramids.insert(buffer.id, Pyramid { levels });
                builds += 1;
            }
        }
        let unused: Vec<u64> = res
            .pyramids
            .keys()
            .filter(|id| !seen.contains(id))
            .copied()
            .collect();
        for image in unused
            .iter()
            .filter_map(|id| res.pyramids.remove(id))
            .flat_map(|p| p.levels)
        {
            // SAFETY: every earlier frame was waited for.
            unsafe { dev.destroy_image(image) };
        }
        Ok(builds)
    }
}

impl EffectTargets {
    fn into_images(self) -> impl Iterator<Item = Image> {
        [self.sharp, self.frost]
            .into_iter()
            .chain(self.frost_wide)
            .chain(self.xray)
            .chain(self.down)
            .chain(self.up)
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
                .chain(res.groups.into_values())
                .chain(res.scene)
                .chain(res.effects.into_iter().flat_map(EffectTargets::into_images))
                .chain(res.ramp.map(|(_, image)| image))
                .chain([res.atlas_image])
            {
                self.dev.destroy_image(image);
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
    scratch: &mut Vec<Image>,
    levels: &mut Vec<Image>,
) -> Result<(), RenderError> {
    let (mut w, mut h) = (texture.image.width, texture.image.height);
    if w <= 32 && h <= 32 {
        return Ok(());
    }
    rec.begin(dev)?;
    scratch.push(dev.create_image(w, h, SCENE_FORMAT, ImageKind::Scene)?);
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
        scratch.push(dev.create_image(nw, h, SCENE_FORMAT, ImageKind::Target)?);
        levels.push(dev.create_image(nw, nh, SCENE_FORMAT, ImageKind::Target)?);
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
    let linear = dev.create_image(side, side, SCENE_FORMAT, ImageKind::Scene)?;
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
