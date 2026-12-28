//! Draws every frame of a test with both renderers, GLES on llvmpipe and Vulkan on Lavapipe, and
//! fails when the two pictures differ. [`Mirror`] stands in for `OffscreenGlesRenderer`, so each
//! golden scene is also a parity check.
//!
//! The rule for a pair of frames:
//! - A channel may differ by 2 of 255, by 4 where a blur, glass or shadow is drawn.
//! - At most 0.1 % of the pixels may be beyond that, none by more than [`CEILING`], and they must
//!   be scattered: a cluster of more than [`MAX_CLUSTER`] pixels is something drawn differently.
//!
//! - On an output with a linear signal (scRGB), a channel may also differ by [`HALF_FLOAT_STEPS`]
//!   rounding steps of the pixel's brightest channel. The scene holds half floats, and light far
//!   beyond white is rounded in large steps: at 4000 nits one step is 12 of 255.
//! - On a PQ output the same bound holds in light: a channel may also differ by as many rounding steps
//!   of the pixel's brightest channel, and never by more than 1 nit or 0.1 % of that channel,
//!   whichever is more. The scene has sRGB primaries, so a channel that is almost black in BT.2020
//!   is the small rest of large terms, and PQ spreads the first nit over 38 codes.
//!
//! The Khronos validation layer watches the Vulkan side, and any message of it fails the test.
//! `POISE_PARITY_REPORT=1` prints the numbers of each frame; `POISE_FAILED_FRAMES=<dir>` saves
//! the frames that fail.

#![allow(dead_code)]

use std::collections::HashMap;
use std::ops::{Deref, DerefMut};
use std::os::fd::OwnedFd;
use std::os::unix::fs::MetadataExt;
use std::time::Instant;

use poise_math::{Rect, TransferFunction, pq_to_nits};
use poise_render::gles::{CaptureParams, ImportedTexture, OffscreenGlesRenderer, TargetFormat};
use poise_render::{
    CaptureLook, DmabufDesc, DmabufPlane, DrawOp, FrameStats, HdrFrame, PassKind, RenderError,
    RenderGraph, RgbaFrame, VulkanDevicePreference, VulkanRenderBackend,
};
use poise_types::Wallpaper;
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::allocator::gbm::GbmDevice;
use smithay::backend::allocator::{Buffer as _, Fourcc};
use smithay::backend::drm::DrmDeviceFd;
use smithay::backend::egl::EGLDisplay;
use smithay::backend::renderer::gles::GlesTexture;
use smithay::backend::renderer::{Bind, ImportDma, Offscreen};
use smithay::utils::{DeviceFd, Transform};

const TOLERANCE: u8 = 2;
const EFFECT_TOLERANCE: u8 = 4;
const MAX_OUTLIERS: f32 = 0.001;
const CEILING: u8 = 12;
const MAX_CLUSTER: usize = 4;
const HALF_FLOAT_STEPS: f32 = 3.0;
/// The most a channel may differ by on a PQ output, in nits: this, or [`MAX_SHARE`] of the pixel's
/// brightest channel where that is more.
const MAX_NITS: f32 = 1.0;
/// Half floats have 10 mantissa bits, so one rounding step of a channel is between 1/2048 and
/// 1/1024 of it. Above 1000 nits a single step can pass 1 nit, and the scene cannot hold it finer.
const MAX_SHARE: f32 = 0.001;

pub struct Mirror {
    gles: OffscreenGlesRenderer,
    /// `None` compares nothing.
    pub vulkan: Option<VulkanRenderBackend>,
    /// Share of pixels that may be beyond the tolerance. A test that raises it says why.
    pub max_outliers: f32,
    /// The most any channel may differ by.
    pub ceiling: u8,
    frames: usize,
}

impl Mirror {
    pub fn new_software() -> Result<Self, RenderError> {
        Self::around(OffscreenGlesRenderer::new_software()?)
    }

    pub fn new_software_sized(width: u32, height: u32) -> Result<Self, RenderError> {
        Self::around(OffscreenGlesRenderer::new_software_sized(width, height)?)
    }

    /// Both on the first GPU with a render node, and that node. For tests that are asked for.
    pub fn new_on_the_gpu() -> Result<(Self, DrmDeviceFd), RenderError> {
        let err = |e: &dyn std::fmt::Display| RenderError::Backend(e.to_string());
        let mut nodes: Vec<_> = std::fs::read_dir("/dev/dri")
            .map_err(|e| err(&e))?
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("renderD"))
            .map(|e| e.path())
            .collect();
        nodes.sort();
        let node = nodes.first().ok_or_else(|| err(&"no render node"))?;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(node)
            .map_err(|e| err(&e))?;
        let number = file.metadata().map_err(|e| err(&e))?.rdev();
        let fd = DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(file)));
        let gbm = GbmDevice::new(fd.clone()).map_err(|e| err(&e))?;
        // SAFETY: a valid GBM device, of which the display keeps a clone.
        let display = unsafe { EGLDisplay::new(gbm) }.map_err(|e| err(&e))?;
        let gles = OffscreenGlesRenderer::from_egl_display_sized(display, 64, 64)?;
        let device = VulkanDevicePreference::RenderNode(number);
        Ok((Self::with_vulkan(gles, device)?, fd))
    }

    fn around(gles: OffscreenGlesRenderer) -> Result<Self, RenderError> {
        Self::with_vulkan(gles, VulkanDevicePreference::Software)
    }

    fn with_vulkan(
        gles: OffscreenGlesRenderer,
        device: VulkanDevicePreference,
    ) -> Result<Self, RenderError> {
        Ok(Self {
            gles,
            vulkan: Some(VulkanRenderBackend::new_validated(device)?),
            max_outliers: MAX_OUTLIERS,
            ceiling: CEILING,
            frames: 0,
        })
    }

    /// GLES alone, on the GPU, for measurements.
    pub fn gles_only() -> Result<Self, RenderError> {
        Ok(Self {
            gles: OffscreenGlesRenderer::new_auto()?,
            vulkan: None,
            max_outliers: MAX_OUTLIERS,
            ceiling: CEILING,
            frames: 0,
        })
    }

    pub fn import_rgba(
        &mut self,
        id: u64,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<(), RenderError> {
        self.gles.import_rgba(id, width, height, rgba)?;
        match &mut self.vulkan {
            Some(vulkan) => vulkan.import_rgba8(id, width, height, rgba, false),
            None => Ok(()),
        }
    }

    pub fn vulkan(&mut self) -> &mut VulkanRenderBackend {
        self.vulkan.as_mut().expect("a mirror with Vulkan")
    }

    /// The same client dmabuf for both. GLES reads a YUV one with `samplerExternalOES`.
    pub fn import_dmabuf(
        &mut self,
        id: u64,
        dmabuf: &Dmabuf,
        external: bool,
        opaque: bool,
    ) -> Result<(), RenderError> {
        let texture = self
            .gles
            .renderer
            .import_dmabuf(dmabuf, None)
            .map_err(|e| RenderError::Backend(format!("GLES import: {e}")))?;
        let texture = ImportedTexture::from_dmabuf(texture, external, opaque);
        self.gles.textures.insert(id, texture);
        let format = dmabuf.format();
        let desc = DmabufDesc {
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
        };
        self.vulkan().import_dmabuf(id, &desc, opaque)
    }

    /// The same wallpaper for both, from an image file or a colour.
    pub fn set_wallpaper(&mut self, wallpaper: &Wallpaper) {
        self.gles.backend.ensure_wallpaper(
            &mut self.gles.renderer,
            Some(wallpaper),
            std::iter::empty(),
        );
        let Some(vulkan) = &mut self.vulkan else {
            return;
        };
        match wallpaper {
            Wallpaper::Color([r, g, b]) => {
                vulkan.set_wallpaper_rgba(Some((1, 1, &[*r, *g, *b, 255])))
            }
            Wallpaper::Image(path) => {
                let image = RgbaFrame::load_png(path).expect("a PNG wallpaper");
                vulkan.set_wallpaper_rgba(Some((image.width, image.height, &image.data)))
            }
        }
        .expect("upload the wallpaper");
    }

    /// No wallpaper for both, as while none is loaded.
    pub fn remove_wallpaper(&mut self) {
        self.gles
            .backend
            .ensure_wallpaper(&mut self.gles.renderer, None, std::iter::empty());
        if let Some(vulkan) = &mut self.vulkan {
            vulkan.set_wallpaper_rgba(None).expect("remove");
        }
    }

    pub fn release_rebuildable(&mut self) -> Result<(), RenderError> {
        if let Some(vulkan) = &mut self.vulkan {
            vulkan.release_rebuildable();
        }
        self.gles
            .backend
            .release_rebuildable(&mut self.gles.renderer)
    }

    pub fn set_scene_format(&mut self, format: TargetFormat) {
        self.gles.backend.set_scene_format(format);
        if let Some(vulkan) = &mut self.vulkan {
            vulkan.set_scene_format(format).expect("pipelines");
        }
    }

    pub fn set_half_frost(&mut self, on: bool) {
        self.gles.backend.set_half_frost(on);
        if let Some(vulkan) = &mut self.vulkan {
            vulkan.set_half_frost(on);
        }
    }

    pub fn set_fixed_time(&mut self, now: Option<Instant>) {
        self.gles.backend.set_fixed_time(now);
        if let Some(vulkan) = &mut self.vulkan {
            vulkan.set_fixed_time(now);
        }
    }

    pub fn render_graph(
        &mut self,
        graph: &RenderGraph,
    ) -> Result<(RgbaFrame, FrameStats), RenderError> {
        let (frame, stats) = self.gles.render_graph(graph)?;
        // What `OffscreenGlesRenderer::render_graph` draws with.
        self.compare(graph, &frame, 1)?;
        Ok((frame, stats))
    }

    pub fn render_rgba_with_age(
        &mut self,
        graph: &RenderGraph,
        textures: &HashMap<u64, ImportedTexture>,
        buffer_age: u8,
    ) -> Result<(FrameStats, RgbaFrame), RenderError> {
        let (stats, frame) = self
            .gles
            .render_rgba_with_age(graph, textures, buffer_age)?;
        self.compare(graph, &frame, buffer_age)?;
        Ok((stats, frame))
    }

    /// A full redraw with the buffers of [`Self::import_rgba`], at the graph's scale.
    pub fn render_uploaded(&mut self, graph: &RenderGraph) -> Result<RgbaFrame, RenderError> {
        let textures = std::mem::take(&mut self.gles.textures);
        let result = self.render_rgba_with_age(graph, &textures, 0);
        self.gles.textures = textures;
        Ok(result?.1)
    }

    /// `graph` as a screen capture of `look.size` pixels, drawn by both and compared.
    pub fn capture(&mut self, graph: &RenderGraph, look: CaptureLook) -> RgbaFrame {
        let (w, h) = look.size;
        let size = (w as i32, h as i32);
        let params = CaptureParams {
            physical_size: size.into(),
            scale: graph.kms_plan.scale,
            transform: Transform::Flipped180,
            clear_color: look.clear_color,
            draw_wallpaper: look.wallpaper,
        };
        let gles = &mut self.gles;
        let mut texture: GlesTexture = gles
            .renderer
            .create_buffer(Fourcc::Abgr8888, size.into())
            .expect("a target");
        let mut target = gles.renderer.bind(&mut texture).expect("bind");
        let mut rgba = Vec::new();
        let _done = gles
            .backend
            .render_capture(
                &mut gles.renderer,
                &mut target,
                graph,
                &gles.textures,
                params,
                Some(&mut rgba),
            )
            .expect("GLES capture");
        let gles = RgbaFrame::from_rgba(w, h, rgba).expect("GLES pixels");
        let (_, vulkan) = self.vulkan().capture_rgba(graph, look).expect("capture");
        let (diff, _) = vulkan.diff(&gles, TOLERANCE).expect("one size");
        assert_eq!(diff.differing_pixels, 0, "the captures differ: {diff:?}");
        vulkan
    }

    fn compare(
        &mut self,
        graph: &RenderGraph,
        gles: &RgbaFrame,
        buffer_age: u8,
    ) -> Result<(), RenderError> {
        let limits = (self.max_outliers, self.ceiling);
        let Some(backend) = &mut self.vulkan else {
            return Ok(());
        };
        let (_, vulkan) = backend.render_rgba_with_age(graph, buffer_age)?;
        self.frames += 1;
        let test = std::thread::current()
            .name()
            .unwrap_or("frame")
            .replace("::", "_");
        let what = format!("{test}-{}", self.frames);
        let linear = graph.output_color.transfer == TransferFunction::ExtendedLinear;
        let light = if linear {
            Some(backend.render_hdr(graph)?.1)
        } else {
            None
        };
        let report = Report::new(graph, gles, &vulkan, light.as_ref());
        if std::env::var_os("POISE_PARITY_REPORT").is_some() {
            eprintln!("PARITY {what}: {report:?}");
        }
        let failure = report.failure(limits);
        if failure.is_some()
            && let Some(dir) = std::env::var_os("POISE_FAILED_FRAMES")
        {
            let dir = std::path::PathBuf::from(dir);
            let _ = gles.save_png(dir.join(format!("{what}-gles.png")));
            let _ = vulkan.save_png(dir.join(format!("{what}-vulkan.png")));
            if let Ok((_, diff)) = vulkan.diff(gles, TOLERANCE) {
                let _ = diff.save_png(dir.join(format!("{what}-diff.png")));
            }
        }
        if std::env::var_os("POISE_PARITY_REPORT").is_none() {
            assert!(
                failure.is_none(),
                "{what}: Vulkan does not match GLES: {}\n{report:?}",
                failure.unwrap_or_default()
            );
        }
        assert_eq!(
            backend.validation_messages(),
            Some(0),
            "{what}: the validation layer complained, see the log above"
        );
        Ok(())
    }
}

impl Deref for Mirror {
    type Target = OffscreenGlesRenderer;
    fn deref(&self) -> &Self::Target {
        &self.gles
    }
}

impl DerefMut for Mirror {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.gles
    }
}

#[derive(Debug)]
struct Report {
    size: (u32, u32),
    /// Pixels that differ at all.
    unequal: usize,
    /// Pixels beyond the tolerance.
    outliers: usize,
    max_delta: u8,
    /// The largest difference that the rounding of a linear signal does not explain.
    max_beyond: u8,
    /// The largest difference in half-float steps of the pixel, on a linear output.
    max_steps: f32,
    /// Where the largest difference is, with the GLES and the Vulkan pixel.
    worst: (u32, u32, [u8; 4], [u8; 4]),
    /// Pixels in the largest connected group of outliers, and one of them.
    largest_cluster: (usize, (u32, u32)),
}

impl Report {
    fn new(
        graph: &RenderGraph,
        gles: &RgbaFrame,
        vulkan: &RgbaFrame,
        light: Option<&HdrFrame>,
    ) -> Self {
        assert_eq!((gles.width, gles.height), (vulkan.width, vulkan.height));
        let (w, h) = (gles.width, gles.height);
        let effects = effect_regions(graph, w);
        let mut out = Self {
            size: (w, h),
            unequal: 0,
            outliers: 0,
            max_delta: 0,
            max_beyond: 0,
            max_steps: 0.0,
            worst: (0, 0, [0; 4], [0; 4]),
            largest_cluster: (0, (0, 0)),
        };
        let pq = graph.output_color.transfer == TransferFunction::St2084Pq;
        let mut outlier = vec![false; (w * h) as usize];
        let row = w as usize * 4;
        for y in 0..h {
            let at = y as usize * row..(y as usize + 1) * row;
            if gles.data[at.clone()] == vulkan.data[at] {
                continue;
            }
            for x in 0..w {
                let (a, b) = (gles.pixel(x, y), vulkan.pixel(x, y));
                let delta = (0..4).map(|i| a[i].abs_diff(b[i])).max().unwrap_or(0);
                if delta == 0 {
                    continue;
                }
                out.unequal += 1;
                if delta > out.max_delta {
                    out.max_delta = delta;
                    out.worst = (x, y, a, b);
                }
                let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
                let soft = effects
                    .iter()
                    .any(|r| fx >= r.x && fy >= r.y && fx < r.right() && fy < r.bottom());
                // One rounding step of this pixel's brightest channel, in steps of 8 bits.
                let step = light.map_or(0.0, |l| {
                    let [r, g, b, _] = l.pixel(x, y);
                    r.abs().max(g.abs()).max(b.abs()) / 1024.0 * 255.0
                });
                if step > 0.0 {
                    out.max_steps = out.max_steps.max((f32::from(delta) - 1.0) / step.max(1.0));
                }
                if pq && within_light_steps(a, b) {
                    continue;
                }
                let rounding = (step * HALF_FLOAT_STEPS) as u8;
                out.max_beyond = out.max_beyond.max(delta.saturating_sub(rounding));
                let tolerance = if soft { EFFECT_TOLERANCE } else { TOLERANCE };
                if delta > tolerance.saturating_add(rounding) {
                    out.outliers += 1;
                    outlier[(y * w + x) as usize] = true;
                }
            }
        }
        out.largest_cluster = largest_cluster(&mut outlier, w as usize);
        out
    }

    fn failure(&self, (max_outliers, ceiling): (f32, u8)) -> Option<&'static str> {
        let pixels = (self.size.0 * self.size.1) as f32;
        if self.max_beyond > ceiling {
            Some("a pixel is over the ceiling")
        } else if self.largest_cluster.0 > MAX_CLUSTER {
            Some("the outliers form an area")
        } else if self.outliers as f32 > pixels * max_outliers {
            Some("too many outliers")
        } else {
            None
        }
    }
}

/// Whether every channel of two PQ pixels differs by at most [`HALF_FLOAT_STEPS`] half-float steps of
/// the brightest channel's light and within [`MAX_NITS`] or [`MAX_SHARE`], or by one code.
fn within_light_steps(a: [u8; 4], b: [u8; 4]) -> bool {
    let nits = |p: [u8; 4]| [p[0], p[1], p[2]].map(|c| pq_to_nits(f32::from(c) / 255.0));
    let (la, lb) = (nits(a), nits(b));
    let brightest = la.into_iter().chain(lb).fold(0.0, f32::max);
    let most = (brightest / 1024.0 * HALF_FLOAT_STEPS).min(MAX_NITS.max(brightest * MAX_SHARE));
    a[3] == b[3] && (0..3).all(|i| a[i].abs_diff(b[i]) <= 1 || (la[i] - lb[i]).abs() <= most)
}

/// Size and one pixel of the largest 8-connected group. Clears `set`.
fn largest_cluster(set: &mut [bool], w: usize) -> (usize, (u32, u32)) {
    let h = set.len() / w;
    let mut best = (0, (0, 0));
    for start in 0..set.len() {
        if !set[start] {
            continue;
        }
        let (mut stack, mut size) = (vec![start], 0);
        set[start] = false;
        while let Some(i) = stack.pop() {
            size += 1;
            let (x, y) = (i % w, i / w);
            for ny in y.saturating_sub(1)..(y + 2).min(h) {
                for nx in x.saturating_sub(1)..(x + 2).min(w) {
                    if std::mem::take(&mut set[ny * w + nx]) {
                        stack.push(ny * w + nx);
                    }
                }
            }
        }
        if size > best.0 {
            best = (size, ((start % w) as u32, (start / w) as u32));
        }
    }
    best
}

/// Where blurs, glass and shadows are, in pixels.
fn effect_regions(graph: &RenderGraph, width: u32) -> Vec<Rect> {
    let scale = width as f32 / graph.output_rect.w;
    let mut out = Vec::new();
    for pass in &graph.passes {
        let PassKind::MainComposite { ops } = &pass.kind else {
            continue;
        };
        for op in ops {
            let r = match op {
                DrawOp::BackdropBlurOverlay { rect, .. } => *rect,
                DrawOp::WindowShadow {
                    window,
                    blur_radius,
                    offset,
                    ..
                } => window.expand(*blur_radius + offset[0].abs().max(offset[1].abs())),
                DrawOp::LiquidGlassOverlay { origin, .. } => *origin,
                _ => continue,
            };
            out.push(
                Rect::new(
                    (r.x - graph.output_rect.x) * scale,
                    (r.y - graph.output_rect.y) * scale,
                    r.w * scale,
                    r.h * scale,
                )
                .expand(2.0),
            );
        }
    }
    out
}
