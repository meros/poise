//! Per-output FBO pools, per-output `XrayBlurCache`, Lanczos-2 mipmap pyramid cache
//! and offscreen group FBO pool.

use crate::copies::Picture;
use std::ptr;
use std::time::{Duration, Instant};

use poise_math::{ColorPrimaries, LinearRgba, Rect};
use poise_scene::SurfaceId;
use poise_types::WindowBlur;
use smithay::backend::renderer::gles::ffi;
use smithay::backend::renderer::gles::ffi::types::{GLenum, GLint, GLuint};
use tracing::{debug, warn};

use crate::backend::RenderError;
use crate::damage::DamageHistory;
use crate::graph::DrawOp;
use crate::targets::{
    GridWindow, MAX_KAWASE_LEVELS, RegionSize, TargetFormat, frost_full, idle_since, kawase_full,
    region_alloc,
};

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

    fn size(&self) -> (u32, u32) {
        (self.width.max(0) as u32, self.height.max(0) as u32)
    }

    pub(super) fn destroy(self, gl: &ffi::Gles2) {
        unsafe {
            gl.DeleteFramebuffers(1, &self.fbo);
            gl.DeleteTextures(1, &self.tex);
        }
    }
}

/// A target as the part of its whole-output grid that a region needs (`GridWindow`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct View {
    pub fbo: GLuint,
    pub tex: GLuint,
    pub win: GridWindow,
}

impl View {
    /// All of `target`, whose grid it is.
    pub(super) fn whole(target: &FboTarget) -> Self {
        Self {
            fbo: target.fbo,
            tex: target.tex,
            win: GridWindow::whole((target.width, target.height)),
        }
    }

    /// `target` as the part of grid `full` that holds `region` (`GridWindow::at`).
    pub(super) fn at(target: &FboTarget, full: (i32, i32), out: (i32, i32), region: Rect) -> Self {
        Self {
            fbo: target.fbo,
            tex: target.tex,
            win: GridWindow::at((target.width, target.height), full, out, region),
        }
    }
}

/// sRGB-encoded copies of the scene that blur and the glass material sample, each holding a
/// region (`View`). A backdrop blur uses `sharp` and `frost`; only glass needs `frost_wide`.
pub(super) struct GlassFbos {
    pub sharp: FboTarget,
    pub frost: FboTarget,
    pub frost_wide: Option<FboTarget>,
    /// The grid of `frost` and `frost_wide`: the output's, or half of it with half frost.
    pub frost_full: (i32, i32),
    /// The region size, in output pixels, these and the Kawase chains were made for.
    pub size: (i32, i32),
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
    /// The scene's pixels around a damage slice, kept while a partial frame draws the slice
    /// grown by the blur reach, and put back outside the slice afterwards.
    pub band_save_fbo: Option<FboTarget>,
    /// The region size the blur and glass targets hold, and the band's.
    pub blur_region: RegionSize,
    pub band_region: RegionSize,
    /// The region size `band_save_fbo` was made for.
    pub band_size: (i32, i32),
    pub scene_valid: bool,
    pub last_clear_color: Option<LinearRgba>,
    pub last_wallpaper_tex: Option<GLuint>,
    /// The primaries the scene was drawn in, and whether it holds HDR content made for the display
    /// curve: what makes a scene of one output colour unusable for another.
    pub last_space: Option<(ColorPrimaries, bool)>,
    pub last_direct_scanout: bool,
    pub prev_sw_cursor_rect: Option<Rect>,
    pub damage_history: DamageHistory,
    /// The windows that the last frame drew from their small copies.
    pub copies_shown: Vec<SurfaceId>,
    /// Those for whose copies it made the textures.
    pub copies_next: Vec<SurfaceId>,
    /// Whether copies waited for uploads (`copies::hold_back`).
    pub copies_held: bool,
    pub last_used_frame: u64,
    /// When a frame last drew into this pool.
    pub last_used: Instant,
    /// When a frame last needed the blur targets (`glass_fbos` and the Kawase chains), glass's
    /// wide frost, x-ray, the snapshot and the band.
    pub blur_used: Option<Instant>,
    pub wide_used: Option<Instant>,
    pub xray_used: Option<Instant>,
    pub band_used: Option<Instant>,
}

impl OutputFboPool {
    pub(super) fn create(
        gl: &ffi::Gles2,
        w: i32,
        h: i32,
        format: TargetFormat,
        frame_seq: u64,
        now: Instant,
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
            band_save_fbo: None,
            blur_region: RegionSize::default(),
            band_region: RegionSize::default(),
            band_size: (0, 0),
            scene_valid: false,
            last_clear_color: None,
            last_wallpaper_tex: None,
            last_space: None,
            last_direct_scanout: false,
            prev_sw_cursor_rect: None,
            damage_history: DamageHistory::default(),
            copies_shown: Vec::new(),
            copies_next: Vec::new(),
            copies_held: false,
            last_used_frame: frame_seq,
            last_used: now,
            blur_used: None,
            wide_used: None,
            xray_used: None,
            band_used: None,
        })
    }

    /// The targets a backdrop blur or glass draws through: the sRGB copies (`frost_wide` only for
    /// glass) and the Dual-Kawase down and up chains, made on first use, each large enough for a
    /// region of `need` output pixels, the largest this frame reads (`RegionSize`).
    ///
    /// With `half_frost` the blurred copies (`frost`, `frost_wide`) are made at half the width and
    /// height: they hold nothing finer than the blur, and the shaders sample them by normalized
    /// screen position, so only the sharp copy needs every pixel.
    pub(super) fn ensure_blur_fbos(
        &mut self,
        gl: &ffi::Gles2,
        wide: bool,
        half_frost: bool,
        need: (i32, i32),
        now: Instant,
    ) -> Result<(), RenderError> {
        self.blur_used = Some(now);
        let out = (self.width, self.height);
        let frost_full = frost_full(out, half_frost);
        let size = self.blur_region.size_for(need, out, now);
        if let Some(glass) = &self.glass_fbos
            && (glass.frost_full != frost_full || glass.size != size)
        {
            self.glass_fbos.take().expect("glass fbos").destroy(gl);
            for f in self
                .kawase_down_fbos
                .drain(..)
                .chain(self.kawase_up_fbos.drain(..))
            {
                f.destroy(gl);
            }
        }
        if self.glass_fbos.is_none() {
            let (sw, sh) = region_alloc(size, out, out);
            let (fw, fh) = region_alloc(size, frost_full, out);
            debug!(?size, sharp = ?(sw, sh), frost = ?(fw, fh), "made blur targets for a region");
            self.glass_fbos = Some(GlassFbos {
                sharp: create_fbo(gl, sw, sh, TargetFormat::Rgba8)?,
                frost: create_fbo(gl, fw, fh, TargetFormat::Rgba8)?,
                frost_wide: None,
                frost_full,
                size,
            });
        }
        if wide {
            self.wide_used = Some(now);
            let glass = self.glass_fbos.as_mut().expect("glass fbos");
            if glass.frost_wide.is_none() {
                let (fw, fh) = (glass.frost.width, glass.frost.height);
                glass.frost_wide = Some(create_fbo(gl, fw, fh, TargetFormat::Rgba8)?);
            }
        }
        if self.kawase_down_fbos.is_empty() {
            for level in 0..MAX_KAWASE_LEVELS {
                let (lw, lh) = region_alloc(size, kawase_full(out, level), out);
                self.kawase_down_fbos
                    .push(create_fbo(gl, lw, lh, self.scene_fbo.format)?);
                self.kawase_up_fbos
                    .push(create_fbo(gl, lw, lh, self.scene_fbo.format)?);
            }
        }
        Ok(())
    }

    /// The region size the blur targets were made for (`ensure_blur_fbos`).
    pub(super) fn blur_size(&self) -> (i32, i32) {
        self.glass_fbos.as_ref().map_or((0, 0), |g| g.size)
    }

    /// Free the targets no frame has needed for `after`.
    pub(super) fn release_idle(&mut self, gl: &ffi::Gles2, now: Instant, after: Duration) {
        if idle_since(self.blur_used, now, after) {
            if let Some(glass) = self.glass_fbos.take() {
                glass.destroy(gl);
            }
            self.blur_region.reset();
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
        if idle_since(self.band_used, now, after)
            && let Some(band) = self.band_save_fbo.take()
        {
            band.destroy(gl);
            self.band_region.reset();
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

    /// The band a partial frame keeps around its slices, large enough for a grown slice of `need`
    /// output pixels, the largest this frame draws.
    pub(super) fn ensure_band_save_fbo(
        &mut self,
        gl: &ffi::Gles2,
        need: (i32, i32),
        now: Instant,
    ) -> Result<(), RenderError> {
        self.band_used = Some(now);
        let out = (self.width, self.height);
        let size = self.band_region.size_for(need, out, now);
        if self.band_size != size
            && let Some(band) = self.band_save_fbo.take()
        {
            band.destroy(gl);
        }
        if self.band_save_fbo.is_none() {
            let (w, h) = region_alloc(size, out, out);
            self.band_save_fbo = Some(create_fbo(gl, w, h, self.scene_fbo.format)?);
            self.band_size = size;
        }
        Ok(())
    }

    /// The band as the part of the scene's grid that holds `grown`.
    pub(super) fn band_view(&self, grown: Rect) -> View {
        let band = self.band_save_fbo.as_ref().expect("band_save_fbo");
        let out = (self.width, self.height);
        View::at(band, out, out, grown)
    }

    pub(super) fn invalidate_scene(&mut self) {
        self.scene_valid = false;
        self.damage_history = DamageHistory::default();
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
/// What small copies were made with, kept for the next ones. A live picture needs a new copy each
/// time its app draws, and a new texture may take the kernel longer than a whole frame, as it
/// looks for memory in one piece.
#[derive(Default)]
pub(super) struct SpareTargets {
    kept: Vec<(FboTarget, Instant)>,
    /// How many were made because none fitted.
    pub made: u64,
}

impl SpareTargets {
    /// One of that size and format. What it holds is not known.
    pub(super) fn take(
        &mut self,
        gl: &ffi::Gles2,
        (width, height): (i32, i32),
        format: TargetFormat,
    ) -> Result<FboTarget, RenderError> {
        let fits = |(t, _): &(FboTarget, Instant)| {
            (t.width, t.height, t.format) == (width, height, format)
        };
        if let Some(at) = self.kept.iter().position(fits) {
            return Ok(self.kept.swap_remove(at).0);
        }
        self.made += 1;
        create_fbo(gl, width, height, format)
    }

    pub(super) fn give(&mut self, targets: impl IntoIterator<Item = FboTarget>, now: Instant) {
        self.kept.extend(targets.into_iter().map(|t| (t, now)));
    }

    /// Have textures of all these `sizes`.
    pub(super) fn make_room(
        &mut self,
        gl: &ffi::Gles2,
        (sizes, format): (impl Iterator<Item = (u32, u32)>, TargetFormat),
        now: Instant,
    ) -> Result<(), RenderError> {
        // All of them at once, as two can have the same size.
        let mut taken = Vec::new();
        let mut done = Ok(());
        for (w, h) in sizes {
            match self.take(gl, (w as i32, h as i32), format) {
                Ok(target) => taken.push(target),
                Err(e) => {
                    done = Err(e);
                    break;
                }
            }
        }
        self.give(taken, now);
        done
    }

    /// Free those that nobody took for `after`.
    pub(super) fn release_idle(&mut self, gl: &ffi::Gles2, now: Instant, after: Duration) {
        for (target, used) in std::mem::take(&mut self.kept) {
            if idle_since(Some(used), now, after) {
                target.destroy(gl);
            } else {
                self.kept.push((target, used));
            }
        }
    }

    pub(super) fn bytes(&self) -> u64 {
        self.kept.iter().map(|(t, _)| t.bytes()).sum()
    }
}

pub(super) struct MipmapPyramid {
    /// What it is a copy of. The window can show a newer picture already.
    pub picture: Picture,
    /// Progressively halved linear `F16` levels: `levels[0]` is 1/2x, `levels[1]` is 1/4x, etc.
    pub levels: Vec<FboTarget>,
    pub last_used_frame: u64,
    pub last_used: Instant,
}

impl MipmapPyramid {
    pub(super) fn bytes(&self) -> u64 {
        self.levels.iter().map(FboTarget::bytes).sum()
    }

    pub(super) fn sizes(&self) -> Vec<(u32, u32)> {
        self.levels.iter().map(FboTarget::size).collect()
    }
}

impl MipmapPyramid {
    /// Select the coarsest mipmap level whose dimensions are still `>= target` (or the coarsest
    /// available level for heavily minified thumbnails).
    #[must_use]
    pub(super) fn select_level(&self, (target_w, target_h): (f32, f32)) -> Option<&FboTarget> {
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

/// Render targets made since the process started, by every backend in it.
static TARGET_ALLOCATIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many render targets (scene, frost, pyramid, group, band targets) every GLES backend in
/// this process has allocated so far. A steady frame allocates none.
#[must_use]
pub fn target_allocations() -> u64 {
    TARGET_ALLOCATIONS.load(std::sync::atomic::Ordering::Relaxed)
}

/// `(internal format, pixel type)` for `glTexImage2D`.
const fn gl_format(format: TargetFormat) -> (GLenum, GLenum) {
    match format {
        TargetFormat::Rgba16F => (ffi::RGBA16F, ffi::HALF_FLOAT),
        TargetFormat::Rgb10A2 => (ffi::RGB10_A2, ffi::UNSIGNED_INT_2_10_10_10_REV),
        TargetFormat::Srgb8A8 => (ffi::SRGB8_ALPHA8, ffi::UNSIGNED_BYTE),
        TargetFormat::Rgba8 => (ffi::RGBA8, ffi::UNSIGNED_BYTE),
    }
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
        let (internal_fmt, pixel_type) = gl_format(attempt);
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
