//! Per-output FBO pools, per-output `XrayBlurCache`, Lanczos-2 mipmap pyramid cache,
//! offscreen group FBO pool, and swapchain buffer-age damage history helpers.

use std::collections::VecDeque;
use std::ptr;
use std::time::{Duration, Instant};

use poise_math::{ColorPrimaries, LinearRgba, Rect};
use poise_types::{MAX_BLUR_PASSES, WindowBlur};
use smithay::backend::renderer::gles::ffi;
use smithay::backend::renderer::gles::ffi::types::{GLenum, GLint, GLuint};
use tracing::{debug, warn};

use crate::backend::RenderError;
use crate::graph::DrawOp;

pub(super) const MAX_KAWASE_LEVELS: usize = MAX_BLUR_PASSES as usize;
pub(super) const MAX_DAMAGE_HISTORY: usize = 8;
pub(super) const MAX_OUTPUT_POOLS: usize = 16;
pub(super) const MAX_MIPMAP_CACHES: usize = 32;
/// A target no frame has needed for this long is freed: the blur, glass, x-ray, snapshot and band
/// targets of an output, offscreen group slots, and mipmap pyramids. Effects that stay on screen
/// keep theirs; one that went away gives the memory back (docs/EFFICIENCY.md, item 9).
pub(super) const RELEASE_AFTER: Duration = Duration::from_secs(10);
/// An output pool no frame has drawn into for this long is freed (an output that moved, changed
/// mode or went away keeps a pool under its old key otherwise, item 11).
pub(super) const POOL_RELEASE_AFTER: Duration = Duration::from_secs(60);
/// The most the mipmap pyramids may hold together (item 10).
pub(super) const MIPMAP_BUDGET_BYTES: u64 = 64 << 20;
/// A mipmap pyramid drawn this recently is in use and kept over the byte budget.
pub(super) const MIPMAP_IN_USE: Duration = Duration::from_secs(1);

/// Whether `used` is older than `after` at `now`.
pub(super) fn idle_since(used: Option<Instant>, now: Instant, after: Duration) -> bool {
    used.is_none_or(|t| now.saturating_duration_since(t) > after)
}

/// The storage of the linear scene targets (scene, groups, blur pyramid, snapshots).
///
/// Every format holds linear light to the shaders: `Srgb8A8` is stored sRGB-encoded and the GPU
/// decodes on sampling and encodes on writing and blending, so 8 bits a channel band no more than
/// the screen itself. `Rgba8` stores linear light in 8 bits and bands in dark gradients.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TargetFormat {
    /// Half floats: what HDR outputs need. 8 bytes a pixel.
    #[default]
    Rgba16F,
    /// 10 bits a colour channel, 2 bits of alpha. 4 bytes a pixel.
    Rgb10A2,
    /// sRGB-encoded 8 bits, linear to the shaders. 4 bytes a pixel.
    Srgb8A8,
    /// Linear 8 bits. 4 bytes a pixel.
    Rgba8,
}

impl TargetFormat {
    /// `(internal format, pixel type, bytes a pixel)` for `glTexImage2D`.
    const fn gl(self) -> (GLenum, GLenum, u64) {
        match self {
            Self::Rgba16F => (ffi::RGBA16F, ffi::HALF_FLOAT, 8),
            Self::Rgb10A2 => (ffi::RGB10_A2, ffi::UNSIGNED_INT_2_10_10_10_REV, 4),
            Self::Srgb8A8 => (ffi::SRGB8_ALPHA8, ffi::UNSIGNED_BYTE, 4),
            Self::Rgba8 => (ffi::RGBA8, ffi::UNSIGNED_BYTE, 4),
        }
    }

    #[must_use]
    pub const fn bytes_per_pixel(self) -> u64 {
        self.gl().2
    }
}

/// How long an output keeps half-float targets after the last content that needed them, so that a
/// video's overlays or a workspace switch do not make them anew each time.
pub const FLOAT_HOLD: Duration = Duration::from_secs(10);

/// The scene target format: `Rgba16F` while the output shows content that needs it
/// (`RenderGraph::needs_float_scene`) or did less than [`FLOAT_HOLD`] ago, else `sdr`.
#[must_use]
pub fn scene_format_for(
    needs_float: bool,
    float_used: Option<Instant>,
    now: Instant,
    sdr: TargetFormat,
) -> TargetFormat {
    if needs_float || !idle_since(float_used, now, FLOAT_HOLD) {
        TargetFormat::Rgba16F
    } else {
        sdr
    }
}

pub(super) struct FboTarget {
    pub fbo: GLuint,
    pub tex: GLuint,
    pub width: i32,
    pub height: i32,
    pub format: TargetFormat,
}

impl FboTarget {
    /// Bytes on the GPU.
    pub(super) fn bytes(&self) -> u64 {
        self.width.max(0) as u64 * self.height.max(0) as u64 * self.format.bytes_per_pixel()
    }

    pub(super) fn destroy(self, gl: &ffi::Gles2) {
        unsafe {
            gl.DeleteFramebuffers(1, &self.fbo);
            gl.DeleteTextures(1, &self.tex);
        }
    }
}

/// sRGB-encoded copies of the scene that blur and the glass material sample, at output size.
/// A backdrop blur uses `sharp` and `frost`; only glass needs `frost_wide`.
pub(super) struct GlassFbos {
    pub sharp: FboTarget,
    pub frost: FboTarget,
    pub frost_wide: Option<FboTarget>,
}

impl GlassFbos {
    pub(super) fn destroy(self, gl: &ffi::Gles2) {
        self.sharp.destroy(gl);
        self.frost.destroy(gl);
        if let Some(wide) = self.frost_wide {
            wide.destroy(gl);
        }
    }
}

/// Everything that `XrayBlur` depends on. Buffer ids are never reused, so equal operations draw
/// equal pixels.
#[derive(Debug, PartialEq)]
pub(super) struct XrayKey {
    pub blur: WindowBlur,
    pub below: Vec<DrawOp>,
    pub output_rect: Rect,
    pub scale: f32,
    pub clear_color: LinearRgba,
    pub wallpaper: Option<GLuint>,
}

pub(super) struct XrayBlurCache {
    pub fbo: FboTarget,
    pub key: Option<XrayKey>,
}

impl XrayBlurCache {
    pub(super) fn destroy(self, gl: &ffi::Gles2) {
        self.fbo.destroy(gl);
    }
}

/// Unique key identifying one physical output's FBO pool (position + dimensions + format).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OutputPoolKey {
    pub origin_x: i32,
    pub origin_y: i32,
    pub width: i32,
    pub height: i32,
    pub format: TargetFormat,
}

impl OutputPoolKey {
    #[must_use]
    pub fn from_output(output_rect: Rect, width: i32, height: i32, format: TargetFormat) -> Self {
        Self {
            origin_x: output_rect.x.round() as i32,
            origin_y: output_rect.y.round() as i32,
            width,
            height,
            format,
        }
    }
}

/// Per-output persistent GPU FBOs, Dual-Kawase pyramid, Liquid Glass copies, `XrayBlurCache`,
/// and swapchain buffer-age damage history.
pub(super) struct OutputFboPool {
    pub width: i32,
    pub height: i32,
    pub scene_fbo: FboTarget,
    pub kawase_down_fbos: Vec<FboTarget>,
    pub kawase_up_fbos: Vec<FboTarget>,
    pub glass_fbos: Option<GlassFbos>,
    pub xray: Option<XrayBlurCache>,
    pub scene_snapshot_fbo: Option<FboTarget>,
    /// The scene's pixels around a damage slice, kept while a partial frame draws the slice
    /// grown by the blur reach, and put back outside the slice afterwards.
    pub band_save_fbo: Option<FboTarget>,
    pub scene_valid: bool,
    pub last_clear_color: Option<LinearRgba>,
    pub last_wallpaper_tex: Option<GLuint>,
    /// The primaries the scene was drawn in, and whether it holds HDR content made for the display
    /// curve: what makes a scene of one output colour unusable for another.
    pub last_space: Option<(ColorPrimaries, bool)>,
    pub last_direct_scanout: bool,
    pub prev_sw_cursor_rect: Option<Rect>,
    /// Most-recent-first ring buffer of physical damage rects for swapchain buffer-age union.
    pub damage_history: VecDeque<Vec<Rect>>,
    pub last_used_frame: u64,
    /// When a frame last drew into this pool.
    pub last_used: Instant,
    /// When a frame last needed the blur targets (`glass_fbos` and the Kawase chains), glass's
    /// wide frost, x-ray, the snapshot and the band.
    pub blur_used: Option<Instant>,
    pub wide_used: Option<Instant>,
    pub xray_used: Option<Instant>,
    pub snapshot_used: Option<Instant>,
    pub band_used: Option<Instant>,
}

impl OutputFboPool {
    pub(super) fn create(
        gl: &ffi::Gles2,
        w: i32,
        h: i32,
        format: TargetFormat,
        frame_seq: u64,
    ) -> Result<Self, RenderError> {
        let scene_fbo = create_fbo(gl, w, h, format)?;
        debug!(
            w,
            h,
            format = ?scene_fbo.format,
            "allocated per-output Poise GLES3 linear scene FBO"
        );

        Ok(Self {
            width: w,
            height: h,
            scene_fbo,
            kawase_down_fbos: Vec::new(),
            kawase_up_fbos: Vec::new(),
            glass_fbos: None,
            xray: None,
            scene_snapshot_fbo: None,
            band_save_fbo: None,
            scene_valid: false,
            last_clear_color: None,
            last_wallpaper_tex: None,
            last_space: None,
            last_direct_scanout: false,
            prev_sw_cursor_rect: None,
            damage_history: VecDeque::with_capacity(MAX_DAMAGE_HISTORY),
            last_used_frame: frame_seq,
            last_used: Instant::now(),
            blur_used: None,
            wide_used: None,
            xray_used: None,
            snapshot_used: None,
            band_used: None,
        })
    }

    /// The targets a backdrop blur or glass draws through: the sRGB copies (`frost_wide` only for
    /// glass) and the Dual-Kawase down and up chains, made on first use.
    ///
    /// With `half_frost` the blurred copies (`frost`, `frost_wide`) are made at half the width and
    /// height: they hold nothing finer than the blur, and the shaders sample them by normalized
    /// screen position, so only the sharp copy needs every pixel.
    pub(super) fn ensure_blur_fbos(
        &mut self,
        gl: &ffi::Gles2,
        wide: bool,
        half_frost: bool,
        now: Instant,
    ) -> Result<(), RenderError> {
        self.blur_used = Some(now);
        let (fw, fh) = if half_frost {
            ((self.width + 1) / 2, (self.height + 1) / 2)
        } else {
            (self.width, self.height)
        };
        if let Some(glass) = &self.glass_fbos
            && (glass.frost.width != fw || glass.frost.height != fh)
        {
            self.glass_fbos.take().expect("glass fbos").destroy(gl);
        }
        if self.glass_fbos.is_none() {
            self.glass_fbos = Some(GlassFbos {
                sharp: create_fbo(gl, self.width, self.height, TargetFormat::Rgba8)?,
                frost: create_fbo(gl, fw, fh, TargetFormat::Rgba8)?,
                frost_wide: None,
            });
        }
        if wide {
            self.wide_used = Some(now);
            let glass = self.glass_fbos.as_mut().expect("glass fbos");
            if glass.frost_wide.is_none() {
                glass.frost_wide = Some(create_fbo(gl, fw, fh, TargetFormat::Rgba8)?);
            }
        }
        if self.kawase_down_fbos.is_empty() {
            let mut lw = (self.width / 2).max(1);
            let mut lh = (self.height / 2).max(1);
            for _ in 0..MAX_KAWASE_LEVELS {
                self.kawase_down_fbos
                    .push(create_fbo(gl, lw, lh, self.scene_fbo.format)?);
                self.kawase_up_fbos
                    .push(create_fbo(gl, lw, lh, self.scene_fbo.format)?);
                lw = (lw / 2).max(1);
                lh = (lh / 2).max(1);
            }
        }
        Ok(())
    }

    /// Free the targets no frame has needed for `after`.
    pub(super) fn release_idle(&mut self, gl: &ffi::Gles2, now: Instant, after: Duration) {
        if idle_since(self.blur_used, now, after) {
            if let Some(glass) = self.glass_fbos.take() {
                glass.destroy(gl);
            }
            for f in self
                .kawase_down_fbos
                .drain(..)
                .chain(self.kawase_up_fbos.drain(..))
            {
                f.destroy(gl);
            }
        } else if idle_since(self.wide_used, now, after)
            && let Some(wide) = self.glass_fbos.as_mut().and_then(|g| g.frost_wide.take())
        {
            wide.destroy(gl);
        }
        if idle_since(self.xray_used, now, after)
            && let Some(xray) = self.xray.take()
        {
            xray.destroy(gl);
        }
        if idle_since(self.snapshot_used, now, after)
            && let Some(snapshot) = self.scene_snapshot_fbo.take()
        {
            snapshot.destroy(gl);
        }
        if idle_since(self.band_used, now, after)
            && let Some(band) = self.band_save_fbo.take()
        {
            band.destroy(gl);
        }
    }

    pub(super) fn ensure_xray_fbo(
        &mut self,
        gl: &ffi::Gles2,
        now: Instant,
    ) -> Result<(), RenderError> {
        self.xray_used = Some(now);
        if self.xray.is_none() {
            self.xray = Some(XrayBlurCache {
                fbo: create_fbo(gl, self.width, self.height, TargetFormat::Rgba8)?,
                key: None,
            });
        }
        Ok(())
    }

    pub(super) fn ensure_scene_snapshot_fbo(
        &mut self,
        gl: &ffi::Gles2,
        now: Instant,
    ) -> Result<(), RenderError> {
        self.snapshot_used = Some(now);
        if self.scene_snapshot_fbo.is_none() {
            self.scene_snapshot_fbo = Some(create_fbo(
                gl,
                self.width,
                self.height,
                self.scene_fbo.format,
            )?);
        }
        Ok(())
    }

    pub(super) fn ensure_band_save_fbo(
        &mut self,
        gl: &ffi::Gles2,
        now: Instant,
    ) -> Result<(), RenderError> {
        self.band_used = Some(now);
        if self.band_save_fbo.is_none() {
            self.band_save_fbo = Some(create_fbo(
                gl,
                self.width,
                self.height,
                self.scene_fbo.format,
            )?);
        }
        Ok(())
    }

    /// Compute the swapchain present damage by unioning `current_damage` with the previous
    /// `buffer_age - 1` frames from `damage_history`. Returns `None` when a full present is needed.
    #[must_use]
    pub(super) fn present_damage_for_age(
        &self,
        current_damage: &[Rect],
        buffer_age: u8,
        scene_was_full: bool,
    ) -> Option<Vec<Rect>> {
        if scene_was_full || buffer_age == 0 {
            return None;
        }
        let prior_frames = usize::from(buffer_age).saturating_sub(1);
        if prior_frames > self.damage_history.len() {
            return None;
        }
        let mut combined: Vec<Rect> = current_damage.to_vec();
        for past in self.damage_history.iter().take(prior_frames) {
            combined.extend_from_slice(past);
        }
        Some(combined)
    }

    pub(super) fn push_damage_history(&mut self, rects: Vec<Rect>) {
        if self.damage_history.len() >= MAX_DAMAGE_HISTORY {
            self.damage_history.pop_back();
        }
        self.damage_history.push_front(rects);
    }

    pub(super) fn invalidate_scene(&mut self) {
        self.scene_valid = false;
        self.damage_history.clear();
        if let Some(xray) = &mut self.xray {
            xray.key = None;
        }
    }

    pub(super) fn destroy(self, gl: &ffi::Gles2) {
        if let Some(f) = self.glass_fbos {
            f.destroy(gl);
        }
        self.scene_fbo.destroy(gl);
        if let Some(x) = self.xray {
            x.destroy(gl);
        }
        if let Some(s) = self.scene_snapshot_fbo {
            s.destroy(gl);
        }
        if let Some(b) = self.band_save_fbo {
            b.destroy(gl);
        }
        for f in self.kawase_down_fbos {
            f.destroy(gl);
        }
        for f in self.kawase_up_fbos {
            f.destroy(gl);
        }
    }
}

/// Cached Lanczos-2 downscaled linear `F16` mipmap pyramid for a single surface buffer.
pub(super) struct MipmapPyramid {
    pub tex_id: GLuint,
    /// Progressively halved linear `F16` levels: `levels[0]` is 1/2x, `levels[1]` is 1/4x, etc.
    pub levels: Vec<FboTarget>,
    pub last_used_frame: u64,
    pub last_used: Instant,
}

impl MipmapPyramid {
    pub(super) fn bytes(&self) -> u64 {
        self.levels.iter().map(FboTarget::bytes).sum()
    }
}

impl MipmapPyramid {
    /// Select the coarsest mipmap level whose dimensions are still `>= target` (or the coarsest
    /// available level for heavily minified thumbnails).
    #[must_use]
    pub(super) fn select_level(&self, target_w: f32, target_h: f32) -> Option<&FboTarget> {
        if self.levels.is_empty() {
            return None;
        }
        let tw = target_w.max(1.0);
        let th = target_h.max(1.0);
        let mut best = &self.levels[0];
        for lvl in &self.levels {
            if (lvl.width as f32) >= tw * 0.9 && (lvl.height as f32) >= th * 0.9 {
                best = lvl;
            } else {
                break;
            }
        }
        Some(best)
    }

    pub(super) fn destroy(self, gl: &ffi::Gles2) {
        for lvl in self.levels {
            lvl.destroy(gl);
        }
    }
}

/// Tiny 32x32 scratch FBOs for one-shot DMA-BUF edge-color sampling on grow animations.
pub(super) struct EdgeSampleFbos {
    pub linear: FboTarget,
    pub srgb: FboTarget,
}

impl EdgeSampleFbos {
    #[allow(dead_code)]
    pub(super) fn destroy(self, gl: &ffi::Gles2) {
        self.linear.destroy(gl);
        self.srgb.destroy(gl);
    }
}

/// Render targets made since the process started, by every backend in it.
static TARGET_ALLOCATIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many render targets (scene, frost, pyramid, group, band targets) every GLES backend in
/// this process has allocated so far. A steady frame allocates none.
#[must_use]
pub fn target_allocations() -> u64 {
    TARGET_ALLOCATIONS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Allocate a complete color-only FBO in `format`, falling back to `RGBA8`.
pub(super) fn create_fbo(
    gl: &ffi::Gles2,
    width: i32,
    height: i32,
    format: TargetFormat,
) -> Result<FboTarget, RenderError> {
    let width = width.max(1);
    let height = height.max(1);
    let attempts: &[TargetFormat] = if format == TargetFormat::Rgba8 {
        &[TargetFormat::Rgba8]
    } else {
        &[format, TargetFormat::Rgba8]
    };

    for &attempt in attempts {
        let (internal_fmt, pixel_type, _) = attempt.gl();
        let mut fbo = 0;
        let mut tex = 0;
        let status = unsafe {
            gl.GetError();
            gl.GenTextures(1, &mut tex);
            gl.BindTexture(ffi::TEXTURE_2D, tex);
            gl.TexParameteri(
                ffi::TEXTURE_2D,
                ffi::TEXTURE_MIN_FILTER,
                ffi::LINEAR as GLint,
            );
            gl.TexParameteri(
                ffi::TEXTURE_2D,
                ffi::TEXTURE_MAG_FILTER,
                ffi::LINEAR as GLint,
            );
            gl.TexParameteri(
                ffi::TEXTURE_2D,
                ffi::TEXTURE_WRAP_S,
                ffi::CLAMP_TO_EDGE as GLint,
            );
            gl.TexParameteri(
                ffi::TEXTURE_2D,
                ffi::TEXTURE_WRAP_T,
                ffi::CLAMP_TO_EDGE as GLint,
            );
            gl.TexImage2D(
                ffi::TEXTURE_2D,
                0,
                internal_fmt as GLint,
                width,
                height,
                0,
                ffi::RGBA,
                pixel_type,
                ptr::null(),
            );
            gl.GenFramebuffers(1, &mut fbo);
            gl.BindFramebuffer(ffi::FRAMEBUFFER, fbo);
            gl.FramebufferTexture2D(
                ffi::FRAMEBUFFER,
                ffi::COLOR_ATTACHMENT0,
                ffi::TEXTURE_2D,
                tex,
                0,
            );
            let status = gl.CheckFramebufferStatus(ffi::FRAMEBUFFER);
            gl.BindTexture(ffi::TEXTURE_2D, 0);
            status
        };
        if status == ffi::FRAMEBUFFER_COMPLETE {
            TARGET_ALLOCATIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return Ok(FboTarget {
                fbo,
                tex,
                width,
                height,
                format: attempt,
            });
        }
        if attempt != TargetFormat::Rgba8 {
            warn!(
                status = format_args!("{status:#x}"),
                ?attempt,
                "scene target format incomplete; falling back to RGBA8"
            );
        }
        unsafe {
            gl.DeleteFramebuffers(1, &fbo);
            gl.DeleteTextures(1, &tex);
        }
    }

    Err(RenderError::Backend(format!(
        "failed to create complete FBO ({width}x{height})"
    )))
}

/// Convert a top-left physical pixel rect into a GL scissor box `(x, y, w, h)` for a bottom-up
/// FBO (`flip_y == false`) or a top-down flipped scanout target (`flip_y == true`).
#[must_use]
pub(super) fn rect_to_gl_scissor(
    rect: Rect,
    out_w: i32,
    out_h: i32,
    flip_y: bool,
) -> Option<(GLint, GLint, GLint, GLint)> {
    let x0 = (rect.x.floor() as GLint).clamp(0, out_w);
    let x1 = (rect.right().ceil() as GLint).clamp(0, out_w);
    let y0_top = (rect.y.floor() as GLint).clamp(0, out_h);
    let y1_top = (rect.bottom().ceil() as GLint).clamp(0, out_h);
    let w = x1 - x0;
    let h = y1_top - y0_top;
    if w <= 0 || h <= 0 {
        return None;
    }
    let y = if flip_y { y0_top } else { out_h - y1_top };
    Some((x0, y, w, h))
}

/// Clamp logical damage rects into output-relative physical pixel rects, merging into a bounded
/// list (`<= 8` rects; if more than 8, collapses to their bounding union to avoid draw-call fanout).
#[must_use]
pub(super) fn physical_damage_rects(
    logical_damage: &[Rect],
    output_rect: Rect,
    scale: f32,
    out_w: i32,
    out_h: i32,
) -> Vec<Rect> {
    let full = Rect::new(0.0, 0.0, out_w as f32, out_h as f32);
    let mut rects = Vec::with_capacity(logical_damage.len());
    for d in logical_damage {
        let Some(clipped) = d.intersection(output_rect) else {
            continue;
        };
        // Round each edge outward on its own: flooring the origin and ceiling the size apart
        // would drop the last pixel of a damage rect whose far edge is fractional.
        let x0 = ((clipped.x - output_rect.x) * scale).floor();
        let y0 = ((clipped.y - output_rect.y) * scale).floor();
        let x1 = ((clipped.right() - output_rect.x) * scale).ceil();
        let y1 = ((clipped.bottom() - output_rect.y) * scale).ceil();
        let phys = Rect::new(x0, y0, x1 - x0, y1 - y0);
        if let Some(bounded) = phys.intersection(full)
            && !bounded.is_empty()
        {
            rects.push(bounded);
        }
    }
    if rects.len() > 8 {
        let mut union = rects[0];
        for r in &rects[1..] {
            union = union.union(*r);
        }
        return vec![union];
    }
    rects
}

/// Returns `true` if `rects` effectively covers the entire `(out_w, out_h)` output.
#[must_use]
pub(super) fn damage_covers_full_output(rects: &[Rect], out_w: i32, out_h: i32) -> bool {
    let full = Rect::new(0.0, 0.0, out_w as f32, out_h as f32);
    rects.iter().any(|r| {
        r.x <= 0.5 && r.y <= 0.5 && r.right() >= full.w - 0.5 && r.bottom() >= full.h - 0.5
    })
}
