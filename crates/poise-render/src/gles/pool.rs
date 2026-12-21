//! Per-output FBO pools, per-output `XrayBlurCache`, Lanczos-2 mipmap pyramid cache,
//! offscreen group FBO pool, and swapchain buffer-age damage history helpers.

use std::collections::VecDeque;
use std::ptr;

use poise_math::{ColorDescription, LinearRgba, Rect};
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

pub(super) struct FboTarget {
    pub fbo: GLuint,
    pub tex: GLuint,
    pub width: i32,
    pub height: i32,
    pub is_f16: bool,
}

impl FboTarget {
    pub(super) fn destroy(self, gl: &ffi::Gles2) {
        unsafe {
            gl.DeleteFramebuffers(1, &self.fbo);
            gl.DeleteTextures(1, &self.tex);
        }
    }
}

/// sRGB-encoded copies of the scene that the glass material samples, at output size.
pub(super) struct GlassFbos {
    pub sharp: FboTarget,
    pub frost: FboTarget,
    pub frost_wide: FboTarget,
}

impl GlassFbos {
    pub(super) fn destroy(self, gl: &ffi::Gles2) {
        self.sharp.destroy(gl);
        self.frost.destroy(gl);
        self.frost_wide.destroy(gl);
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
    pub prefer_f16: bool,
}

impl OutputPoolKey {
    #[must_use]
    pub fn from_output(output_rect: Rect, width: i32, height: i32, prefer_f16: bool) -> Self {
        Self {
            origin_x: output_rect.x.round() as i32,
            origin_y: output_rect.y.round() as i32,
            width,
            height,
            prefer_f16,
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
    pub last_output_color: Option<ColorDescription>,
    pub last_direct_scanout: bool,
    pub prev_sw_cursor_rect: Option<Rect>,
    /// Most-recent-first ring buffer of physical damage rects for swapchain buffer-age union.
    pub damage_history: VecDeque<Vec<Rect>>,
    pub last_used_frame: u64,
}

impl OutputFboPool {
    pub(super) fn create(
        gl: &ffi::Gles2,
        w: i32,
        h: i32,
        prefer_f16: bool,
        frame_seq: u64,
    ) -> Result<Self, RenderError> {
        let scene_fbo = create_fbo(gl, w, h, prefer_f16)?;
        debug!(
            w,
            h,
            f16 = scene_fbo.is_f16,
            "allocated per-output Poise GLES3 linear scene + Dual-Kawase pyramid FBOs"
        );

        let mut down = Vec::with_capacity(MAX_KAWASE_LEVELS);
        let mut up = Vec::with_capacity(MAX_KAWASE_LEVELS);
        let mut lw = (w / 2).max(1);
        let mut lh = (h / 2).max(1);
        for _ in 0..MAX_KAWASE_LEVELS {
            down.push(create_fbo(gl, lw, lh, scene_fbo.is_f16)?);
            up.push(create_fbo(gl, lw, lh, scene_fbo.is_f16)?);
            lw = (lw / 2).max(1);
            lh = (lh / 2).max(1);
        }

        Ok(Self {
            width: w,
            height: h,
            scene_fbo,
            kawase_down_fbos: down,
            kawase_up_fbos: up,
            glass_fbos: None,
            xray: None,
            scene_snapshot_fbo: None,
            band_save_fbo: None,
            scene_valid: false,
            last_clear_color: None,
            last_wallpaper_tex: None,
            last_output_color: None,
            last_direct_scanout: false,
            prev_sw_cursor_rect: None,
            damage_history: VecDeque::with_capacity(MAX_DAMAGE_HISTORY),
            last_used_frame: frame_seq,
        })
    }

    pub(super) fn ensure_glass_fbos(&mut self, gl: &ffi::Gles2) -> Result<(), RenderError> {
        if self.glass_fbos.is_none() {
            self.glass_fbos = Some(GlassFbos {
                sharp: create_fbo(gl, self.width, self.height, false)?,
                frost: create_fbo(gl, self.width, self.height, false)?,
                frost_wide: create_fbo(gl, self.width, self.height, false)?,
            });
        }
        Ok(())
    }

    pub(super) fn ensure_xray_fbo(&mut self, gl: &ffi::Gles2) -> Result<(), RenderError> {
        if self.xray.is_none() {
            self.xray = Some(XrayBlurCache {
                fbo: create_fbo(gl, self.width, self.height, false)?,
                key: None,
            });
        }
        Ok(())
    }

    pub(super) fn ensure_scene_snapshot_fbo(&mut self, gl: &ffi::Gles2) -> Result<(), RenderError> {
        if self.scene_snapshot_fbo.is_none() {
            self.scene_snapshot_fbo = Some(create_fbo(
                gl,
                self.width,
                self.height,
                self.scene_fbo.is_f16,
            )?);
        }
        Ok(())
    }

    pub(super) fn ensure_band_save_fbo(&mut self, gl: &ffi::Gles2) -> Result<(), RenderError> {
        if self.band_save_fbo.is_none() {
            self.band_save_fbo = Some(create_fbo(
                gl,
                self.width,
                self.height,
                self.scene_fbo.is_f16,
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

/// Allocate a complete color-only FBO (`RGBA16F` with automatic fallback to `RGBA8`).
pub(super) fn create_fbo(
    gl: &ffi::Gles2,
    width: i32,
    height: i32,
    prefer_f16: bool,
) -> Result<FboTarget, RenderError> {
    let width = width.max(1);
    let height = height.max(1);
    let attempts: &[(GLenum, GLenum, bool)] = if prefer_f16 {
        &[
            (ffi::RGBA16F, ffi::HALF_FLOAT, true),
            (ffi::RGBA8, ffi::UNSIGNED_BYTE, false),
        ]
    } else {
        &[(ffi::RGBA8, ffi::UNSIGNED_BYTE, false)]
    };

    for &(internal_fmt, pixel_type, is_f16) in attempts {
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
            return Ok(FboTarget {
                fbo,
                tex,
                width,
                height,
                is_f16,
            });
        }
        if is_f16 {
            warn!(
                status = format_args!("{status:#x}"),
                "RGBA16F FBO incomplete; falling back to RGBA8"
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
