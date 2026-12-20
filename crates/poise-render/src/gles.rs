//! Stage 1 GLES3 linear-light `F16` compositor backend built on Smithay's `GlesRenderer`.
//!
//! Pipeline per frame:
//! 1. Render background, Oklch $C^2$ squircle borders, and sRGB->linear client surfaces
//!    (`TEXTURE_2D` + zero-copy `TEXTURE_EXTERNAL_OES` DMA-BUFs) into an `F16` (`GL_RGBA16F`)
//!    linear scene FBO.
//! 2. Before each `LiquidGlassOverlay`, or `BackdropBlurOverlay` of a floating window, copy the
//!    scene under it sRGB-encoded, run a Dual-Kawase blur pyramid over that region, and shade
//!    `liquid_glass` optics driven by `wlrfx-background-effect-shape-v1` v2 +
//!    `wp-alpha-modifier-v1`. Tiled windows share one blur of what lies below all windows
//!    (`XrayBlur`), which is kept until that changes.
//! 3. Present the linear `F16` scene to the output `GlesTarget` via Linear -> sRGB encoding.

use std::collections::HashMap;
use std::ffi::CString;
use std::ptr;

use poise_math::{LinearRgba, Rect, Squircle, Srgba};
use poise_scene::{EffectShape, MAX_EFFECT_SHAPES, sample_dominant_edge_color};
use poise_wm::{
    FillKey, GlassSurfaceKind, LayerEffects, MAX_BLUR_PASSES, Wallpaper, WindowBlur, parse_hex_rgb,
};
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::gles::ffi::types::{GLenum, GLint, GLsizei, GLuint};
use smithay::backend::renderer::gles::{GlesRenderer, GlesTarget, GlesTexture, ffi};
use smithay::backend::renderer::sync::SyncPoint;
use smithay::backend::renderer::{Frame, ImportMem, Renderer, Texture};
use smithay::utils::{Physical, Size, Transform};
use tracing::{debug, warn};

use crate::backend::{ActiveRendererKind, FrameStats, RenderError};
use crate::font::{ATLAS_H, ATLAS_W, GLYPH_CELL_H, build_atlas_rgba8, layout_text_line};
use crate::graph::{CursorPlanePlan, DrawOp, PassKind, RenderGraph};
pub use crate::offscreen::OffscreenGlesRenderer;
use crate::shaders::{
    BACKDROP_BLUR_FRAG_SHADER, CROSSFADE_2D_2D_FRAG_SHADER, CROSSFADE_2D_EXT_FRAG_SHADER,
    CROSSFADE_EXT_2D_FRAG_SHADER, CROSSFADE_EXT_EXT_FRAG_SHADER, ENCODE_SRGB_FRAG_SHADER,
    FULLSCREEN_VERT_SHADER, KAWASE_DOWN_FRAG_SHADER, KAWASE_UP_FRAG_SHADER,
    LIQUID_GLASS_FRAG_SHADER, QUAD_VERT_SHADER, SOLID_SQUIRCLE_FRAG_SHADER,
    SURFACE_TEX_2D_FRAG_SHADER, SURFACE_TEX_EXT_FRAG_SHADER, TEXT_GLYPH_FRAG_SHADER,
    TONEMAP_PRESENT_FRAG_SHADER, WINDOW_SHADOW_FRAG_SHADER,
};

const MAX_KAWASE_LEVELS: usize = MAX_BLUR_PASSES as usize;

/// Imported GPU texture with target-type metadata (2D vs DMA-BUF `TEXTURE_EXTERNAL_OES`).
#[derive(Debug, Clone)]
pub struct ImportedTexture {
    pub texture: GlesTexture,
    pub is_external: bool,
    pub opaque: bool,
}

impl ImportedTexture {
    #[must_use]
    pub fn from_2d(texture: GlesTexture, opaque: bool) -> Self {
        Self {
            texture,
            is_external: false,
            opaque,
        }
    }

    #[must_use]
    pub fn from_dmabuf(texture: GlesTexture, is_external: bool, opaque: bool) -> Self {
        Self {
            texture,
            is_external,
            opaque,
        }
    }
}

impl ImportedTexture {
    /// `(u0, v0, u_span, v_span)` of a source crop in buffer pixels, the whole buffer for `None`.
    fn source_uv(&self, src_rect: Option<Rect>) -> [f32; 4] {
        let w = self.texture.width().max(1) as f32;
        let h = self.texture.height().max(1) as f32;
        match src_rect {
            Some(sr) if sr.w > 0.0 && sr.h > 0.0 => {
                [sr.x / w, sr.y / h, sr.w / w, sr.h / h].map(|v| v.clamp(0.0, 1.0))
            }
            _ => [0.0, 0.0, 1.0, 1.0],
        }
    }
}

impl From<GlesTexture> for ImportedTexture {
    fn from(texture: GlesTexture) -> Self {
        Self {
            texture,
            is_external: false,
            opaque: false,
        }
    }
}

struct FboTarget {
    fbo: GLuint,
    tex: GLuint,
    width: i32,
    height: i32,
    is_f16: bool,
}

struct SolidProgram {
    id: GLuint,
    u_rect: GLint,
    u_output_size: GLint,
    u_color: GLint,
    u_rect_size: GLint,
    u_corner_radius: GLint,
    u_squircle_exp: GLint,
    u_opacity: GLint,
    u_rim_highlight: GLint,
    u_border_thickness: GLint,
}

struct SurfaceTexProgram {
    id: GLuint,
    u_rect: GLint,
    u_output_size: GLint,
    u_tex: GLint,
    u_src_uv: GLint,
    u_y_inverted: GLint,
    u_opaque: GLint,
    u_srgb_blend: GLint,
    u_rect_size: GLint,
    u_corner_radius: GLint,
    u_squircle_exp: GLint,
    u_opacity: GLint,
    u_fill_key: GLint,
    u_fill_key_tolerance: GLint,
    u_fill_key_ramp: GLint,
}

struct KawaseProgram {
    id: GLuint,
    u_tex: GLint,
    u_halfpixel: GLint,
    u_offset: GLint,
}

struct BackdropBlurProgram {
    id: GLuint,
    u_rect: GLint,
    u_output_size: GLint,
    u_blur_tex: GLint,
    u_opacity: GLint,
    u_rect_size: GLint,
    u_corner_radius: GLint,
    u_squircle_exp: GLint,
    u_effects: GLint,
}

struct ShadowProgram {
    id: GLuint,
    u_rect: GLint,
    u_output_size: GLint,
    u_color: GLint,
    u_window_size: GLint,
    u_offset: GLint,
    u_blur_radius: GLint,
    u_corner_radius: GLint,
    u_squircle_exp: GLint,
}

/// Everything that `XrayBlur` depends on. Buffer ids are never reused, so equal operations draw
/// equal pixels.
#[derive(Debug, PartialEq)]
struct XrayKey {
    blur: WindowBlur,
    below: Vec<DrawOp>,
    output_rect: Rect,
    scale: f32,
    clear_color: LinearRgba,
    wallpaper: Option<GLuint>,
}

struct XrayBlurCache {
    fbo: FboTarget,
    key: Option<XrayKey>,
}

struct LiquidGlassProgram {
    id: GLuint,
    u_rect: GLint,
    u_output_size: GLint,
    u_backdrop_tex: GLint,
    u_frost_tex: GLint,
    u_frost_wide_tex: GLint,
    u_surface_src_uv: GLint,
    u_plain_blur: GLint,
    u_has_frost: GLint,
    u_frost_reach: GLint,
    u_samples: GLint,
    u_surface_tex: GLint,
    u_surface_rect: GLint,
    u_has_surface_tex: GLint,
    u_surface_y_inverted: GLint,
    u_shape_count: GLint,
    u_shape_rects: GLint,
    u_shape_radii: GLint,
    u_shape_feathers: GLint,
    u_surface_kind: GLint,
    u_refraction: GLint,
    u_dispersion: GLint,
    u_reflection: GLint,
    u_reflect_blur: GLint,
    u_lensing: GLint,
    u_frost: GLint,
    u_absorb: GLint,
    u_photochromic: GLint,
    u_specular: GLint,
    u_shine: GLint,
    u_contact_angle: GLint,
    u_tail: GLint,
    u_tail_length: GLint,
    u_bezel: GLint,
    u_thickness: GLint,
    u_mask_threshold: GLint,
    u_fill_color: GLint,
    u_fill_alpha: GLint,
    u_has_fill_color: GLint,
    u_effective_alpha: GLint,
}

struct EncodeProgram {
    id: GLuint,
    u_tex: GLint,
}

/// sRGB-encoded copies of the scene that the glass material samples, at output size.
struct GlassFbos {
    sharp: FboTarget,
    frost: FboTarget,
    frost_wide: FboTarget,
}

struct PresentProgram {
    id: GLuint,
    u_scene_tex: GLint,
    u_flip_y: GLint,
}

struct TextProgram {
    id: GLuint,
    u_rect: GLint,
    u_output_size: GLint,
    u_atlas: GLint,
    u_uv_rect: GLint,
    u_color: GLint,
    u_opacity: GLint,
}

struct CrossfadeProgram {
    id: GLuint,
    u_rect: GLint,
    u_output_size: GLint,
    u_tex_old: GLint,
    u_old_src_uv: GLint,
    u_old_y_inverted: GLint,
    u_old_opaque: GLint,
    u_old_size_px: GLint,
    u_tex_new: GLint,
    u_new_src_uv: GLint,
    u_new_y_inverted: GLint,
    u_new_opaque: GLint,
    u_new_size_px: GLint,
    u_blend: GLint,
    u_scale_both: GLint,
    u_edge_fill_color: GLint,
    u_edge_fill_alpha: GLint,
    u_srgb_blend: GLint,
    u_rect_size: GLint,
    u_corner_radius: GLint,
    u_squircle_exp: GLint,
    u_opacity: GLint,
}

struct EdgeSampleFbos {
    linear: FboTarget,
    srgb: FboTarget,
}

struct GlesPipeline {
    vao: GLuint,
    _vbo: GLuint,
    solid_prog: SolidProgram,
    tex_2d_prog: SurfaceTexProgram,
    tex_ext_prog: Option<SurfaceTexProgram>,
    crossfade_2d_2d_prog: CrossfadeProgram,
    crossfade_ext_ext_prog: Option<CrossfadeProgram>,
    crossfade_2d_ext_prog: Option<CrossfadeProgram>,
    crossfade_ext_2d_prog: Option<CrossfadeProgram>,
    kawase_down_prog: KawaseProgram,
    kawase_up_prog: KawaseProgram,
    backdrop_blur_prog: BackdropBlurProgram,
    shadow_prog: ShadowProgram,
    liquid_glass_prog: LiquidGlassProgram,
    encode_prog: EncodeProgram,
    text_prog: TextProgram,
    font_atlas_tex: GLuint,
    present_prog: PresentProgram,

    output_w: i32,
    output_h: i32,
    scene_fbo: Option<FboTarget>,
    kawase_down_fbos: Vec<FboTarget>,
    kawase_up_fbos: Vec<FboTarget>,
    /// Allocated with the first frame that shows glass or blur.
    glass_fbos: Option<GlassFbos>,
    /// Allocated with the first frame that has an `XrayBlur`.
    xray: Option<XrayBlurCache>,
    /// Tiny 32x32 scratch FBOs for one-shot DMA-BUF edge-color sampling on grow animations.
    edge_sample_fbos: Option<EdgeSampleFbos>,
    /// Cached dominant linear edge color per `BufferHandle::id` for DMA-BUF grow animations.
    edge_color_cache: HashMap<u64, LinearRgba>,
}

/// Stateful Stage 1 GLES3 backend executing compiled `RenderGraph`s with `F16` FBOs,
/// Dual-Kawase blur pyramids, `liquid_glass`, wallpaper rendering, multi-output fractional scale,
/// software cursor fallback, and $C^2$ squircle shaders.
#[derive(Default)]
pub struct GlesRenderBackend {
    pipeline: Option<GlesPipeline>,
    wallpaper: Option<Wallpaper>,
    wallpaper_texture: Option<ImportedTexture>,
}

/// Default Poise deep-slate linear clear color (~#0f121a sRGB).
pub const DEFAULT_CLEAR_LINEAR: LinearRgba = LinearRgba::new(0.005, 0.006, 0.011, 1.0);

/// Target parameters for [`GlesRenderBackend::render_capture`].
#[derive(Debug, Clone, Copy)]
pub struct CaptureParams {
    pub physical_size: Size<i32, Physical>,
    pub scale: f32,
    /// `Transform::Normal` for DMA-BUF targets (row 0 = top), `Transform::Flipped180` for readback.
    pub transform: Transform,
    pub clear_color: LinearRgba,
    pub draw_wallpaper: bool,
}

impl GlesRenderBackend {
    #[must_use]
    pub fn new() -> Self {
        Self {
            pipeline: None,
            wallpaper: None,
            wallpaper_texture: None,
        }
    }

    /// Lazily load and upload the wallpaper: an image (`PNG`/`JPEG`/`WebP`), or a colour as a
    /// single texel.
    pub fn ensure_wallpaper(&mut self, renderer: &mut GlesRenderer, wanted: Option<&Wallpaper>) {
        if self.wallpaper.as_ref() == wanted {
            return;
        }
        self.wallpaper = wanted.cloned();
        self.wallpaper_texture = None;
        // The next texture may get the name of this one.
        if let Some(xray) = self.pipeline.as_mut().and_then(|p| p.xray.as_mut()) {
            xray.key = None;
        }
        let (pixels, size) = match wanted {
            None => return,
            Some(Wallpaper::Color([r, g, b])) => (vec![*r, *g, *b, 255], (1, 1)),
            Some(Wallpaper::Image(path)) => match image::open(path) {
                Ok(img) => {
                    let rgba = img.to_rgba8();
                    let (w, h) = rgba.dimensions();
                    (rgba.into_raw(), (w as i32, h as i32))
                }
                Err(err) => {
                    warn!("failed to load wallpaper {}: {err}", path.display());
                    return;
                }
            },
        };
        match renderer.import_memory(&pixels, Fourcc::Abgr8888, Size::from(size), false) {
            Ok(tex) => self.wallpaper_texture = Some(ImportedTexture::from_2d(tex, true)),
            Err(err) => warn!("failed to upload wallpaper texture: {err}"),
        }
    }

    /// Execute `graph` onto a winit/windowed or offscreen `target` using our full linear `F16`
    /// GLES3 shader pipeline.
    pub fn render_into_frame(
        &mut self,
        renderer: &mut GlesRenderer,
        target: &mut GlesTarget<'_>,
        graph: &RenderGraph,
        textures: &HashMap<u64, ImportedTexture>,
    ) -> Result<FrameStats, RenderError> {
        let out_w = graph.output_rect.w.round().max(1.0) as i32;
        let out_h = graph.output_rect.h.round().max(1.0) as i32;
        let (stats, _sync) = self.render_internal(
            renderer,
            target,
            graph,
            textures,
            Size::from((out_w, out_h)),
            graph.kms_plan.scale,
            Transform::Flipped180,
            DEFAULT_CLEAR_LINEAR,
            None,
            None,
        )?;
        Ok(stats)
    }

    /// Execute `graph` onto `target` with explicit physical output size, fractional scale,
    /// transform (`Transform::Normal` for DRM/KMS scanout FBOs, `Transform::Flipped180` for
    /// winit/windowed EGL), clear color, and optional software cursor texture, returning a GPU
    /// `SyncPoint` for explicit KMS/atomic synchronization.
    #[allow(clippy::too_many_arguments)]
    pub fn render_output_frame(
        &mut self,
        renderer: &mut GlesRenderer,
        target: &mut GlesTarget<'_>,
        graph: &RenderGraph,
        textures: &HashMap<u64, ImportedTexture>,
        physical_size: Size<i32, Physical>,
        scale: f32,
        output_transform: Transform,
        clear_color: LinearRgba,
        software_cursor_texture: Option<&ImportedTexture>,
    ) -> Result<(FrameStats, SyncPoint), RenderError> {
        self.render_internal(
            renderer,
            target,
            graph,
            textures,
            physical_size,
            scale,
            output_transform,
            clear_color,
            software_cursor_texture,
            None,
        )
    }

    /// Execute `graph` onto `target` and read back top-down sRGB `RGBA8` pixels directly from GL.
    pub fn render_into_frame_with_readback(
        &mut self,
        renderer: &mut GlesRenderer,
        target: &mut GlesTarget<'_>,
        graph: &RenderGraph,
        textures: &HashMap<u64, ImportedTexture>,
    ) -> Result<(FrameStats, Vec<u8>), RenderError> {
        let out_w = graph.output_rect.w.round().max(1.0) as i32;
        let out_h = graph.output_rect.h.round().max(1.0) as i32;
        let mut rgba = Vec::new();
        let (stats, _sync) = self.render_internal(
            renderer,
            target,
            graph,
            textures,
            Size::from((out_w, out_h)),
            graph.kms_plan.scale,
            Transform::Flipped180,
            DEFAULT_CLEAR_LINEAR,
            None,
            Some(&mut rgba),
        )?;
        Ok((stats, rgba))
    }

    /// Render `graph` for a screen capture (`zwlr_screencopy`, `ext-image-copy-capture`) onto
    /// `target`, optionally skipping the wallpaper (toplevel captures) and optionally reading
    /// back top-down sRGB `RGBA8` pixels (requires `Transform::Flipped180`).
    pub fn render_capture(
        &mut self,
        renderer: &mut GlesRenderer,
        target: &mut GlesTarget<'_>,
        graph: &RenderGraph,
        textures: &HashMap<u64, ImportedTexture>,
        params: CaptureParams,
        readback_out: Option<&mut Vec<u8>>,
    ) -> Result<(FrameStats, SyncPoint), RenderError> {
        let hidden_wallpaper = if params.draw_wallpaper {
            None
        } else {
            Some(self.wallpaper_texture.take())
        };
        let result = self.render_internal(
            renderer,
            target,
            graph,
            textures,
            params.physical_size,
            params.scale,
            params.transform,
            params.clear_color,
            None,
            readback_out,
        );
        if let Some(wallpaper) = hidden_wallpaper {
            self.wallpaper_texture = wallpaper;
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn render_internal(
        &mut self,
        renderer: &mut GlesRenderer,
        target: &mut GlesTarget<'_>,
        graph: &RenderGraph,
        textures: &HashMap<u64, ImportedTexture>,
        physical_size: Size<i32, Physical>,
        scale: f32,
        output_transform: Transform,
        clear_color: LinearRgba,
        software_cursor_texture: Option<&ImportedTexture>,
        readback_out: Option<&mut Vec<u8>>,
    ) -> Result<(FrameStats, SyncPoint), RenderError> {
        let out_w = physical_size.w.max(1);
        let out_h = physical_size.h.max(1);
        let out_size = Size::<i32, Physical>::from((out_w, out_h));
        let scale = scale.clamp(0.25, 8.0);
        // DRM/KMS GBM scanout FBOs (Transform::Normal) scan out memory row 0 at the top of the
        // monitor, whereas winit EGL windows and flipped ReadPixels (Transform::Flipped180) treat
        // GL NDC +1 as top.
        let flip_y_on_present = matches!(output_transform, Transform::Normal);

        let mut frame = renderer
            .render(target, out_size, Transform::Normal)
            .map_err(|e| RenderError::Backend(format!("gles render start failed: {e}")))?;

        let mut stats = FrameStats {
            pass_count: graph.passes.len(),
            direct_scanout: graph.direct_scanout,
            hardware_cursor_plane: graph.kms_plan.uses_hardware_cursor(),
            unique_surface_sources: graph.unique_surface_sources,
            hdr_active: graph.output_color.is_hdr(),
            renderer_kind: ActiveRendererKind::Gles,
            ..FrameStats::default()
        };

        let mut render_res: Result<(), RenderError> = Ok(());
        frame
            .with_context(|gl| {
                render_res = self.execute_in_gl(
                    gl,
                    out_w,
                    out_h,
                    scale,
                    flip_y_on_present,
                    clear_color,
                    graph,
                    textures,
                    software_cursor_texture,
                    &mut stats,
                    readback_out,
                );
            })
            .map_err(|e| RenderError::Backend(format!("gles with_context failed: {e}")))?;

        let sync = frame
            .finish()
            .map_err(|e| RenderError::Backend(format!("gles finish failed: {e}")))?;

        render_res?;
        Ok((stats, sync))
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_in_gl(
        &mut self,
        gl: &ffi::Gles2,
        out_w: i32,
        out_h: i32,
        scale: f32,
        flip_y_on_present: bool,
        clear_color: LinearRgba,
        graph: &RenderGraph,
        textures: &HashMap<u64, ImportedTexture>,
        software_cursor_texture: Option<&ImportedTexture>,
        stats: &mut FrameStats,
        readback_out: Option<&mut Vec<u8>>,
    ) -> Result<(), RenderError> {
        let saved = unsafe { SavedGlState::capture(gl) };
        let origin_x = graph.output_rect.x;
        let origin_y = graph.output_rect.y;
        let wallpaper_tex = self.wallpaper_texture.clone();

        let result = (|| -> Result<(), RenderError> {
            if self.pipeline.is_none() {
                self.pipeline = Some(GlesPipeline::init(gl)?);
            }
            let pipe = self.pipeline.as_mut().expect("pipeline initialized");
            pipe.ensure_fbos(gl, out_w, out_h)?;
            if graph.passes.iter().any(|p| {
                matches!(
                    p.kind,
                    PassKind::LiquidGlass { .. } | PassKind::BackdropBlur { .. }
                )
            }) {
                pipe.ensure_glass_fbos(gl)?;
            }
            if graph
                .passes
                .iter()
                .any(|p| matches!(p.kind, PassKind::BackdropBlur { xray: true, .. }))
            {
                pipe.ensure_xray_fbo(gl)?;
            }

            let scene_fbo_id = pipe.scene_fbo.as_ref().expect("scene_fbo").fbo;
            unsafe {
                gl.Disable(ffi::SCISSOR_TEST);
                gl.Disable(ffi::DEPTH_TEST);
                gl.Disable(ffi::CULL_FACE);
                gl.BindFramebuffer(ffi::FRAMEBUFFER, scene_fbo_id);
                gl.Viewport(0, 0, out_w, out_h);
                gl.ClearColor(clear_color.r, clear_color.g, clear_color.b, clear_color.a);
                gl.Clear(ffi::COLOR_BUFFER_BIT);
                gl.Enable(ffi::BLEND);
                gl.BlendFunc(ffi::ONE, ffi::ONE_MINUS_SRC_ALPHA);
                gl.BindVertexArray(pipe.vao);
            }

            // Optional aspect-fill desktop wallpaper rendered in linear F16 space.
            if let Some(wp) = wallpaper_tex.as_ref() {
                let wp_w = wp.texture.width().max(1) as f32;
                let wp_h = wp.texture.height().max(1) as f32;
                let dst_w = out_w as f32;
                let dst_h = out_h as f32;
                let src_aspect = wp_w / wp_h;
                let dst_aspect = dst_w / dst_h;
                let src_crop = if src_aspect > dst_aspect {
                    let crop_w = wp_h * dst_aspect;
                    Rect::new((wp_w - crop_w) * 0.5, 0.0, crop_w, wp_h)
                } else {
                    let crop_h = wp_w / dst_aspect;
                    Rect::new(0.0, (wp_h - crop_h) * 0.5, wp_w, crop_h)
                };
                pipe.draw_surface(
                    gl,
                    Rect::new(0.0, 0.0, dst_w, dst_h),
                    wp,
                    true,
                    Some(src_crop),
                    1.0,
                    None,
                    None,
                    true,
                    out_w,
                    out_h,
                );
            }

            for pass in &graph.passes {
                match &pass.kind {
                    PassKind::DirectScanout { buffer, .. } => {
                        stats.direct_scanout = true;
                        if let Some(tex) = textures.get(&buffer.id) {
                            pipe.draw_surface(
                                gl,
                                Rect::new(0.0, 0.0, out_w as f32, out_h as f32),
                                tex,
                                tex.opaque || buffer.opaque,
                                None,
                                1.0,
                                None,
                                None,
                                true,
                                out_w,
                                out_h,
                            );
                        }
                    }
                    PassKind::MipmapDownscale { .. } => stats.mipmap_passes += 1,
                    PassKind::OffscreenGroup { .. } => stats.offscreen_group_passes += 1,
                    // Counted below, where it runs.
                    PassKind::BackdropBlur { .. } => {}
                    PassKind::LiquidGlass { .. } => stats.liquid_glass_passes += 1,
                    PassKind::MainComposite { ops } => {
                        stats.draw_op_count += ops.len();
                        for (index, op) in ops.iter().enumerate() {
                            if let DrawOp::XrayBlur { blur } = op {
                                let below = &ops[..index];
                                let complete = below.iter().all(|op| match op {
                                    DrawOp::Surface { buffer, .. } => {
                                        textures.contains_key(&buffer.id)
                                    }
                                    DrawOp::CrossfadeSurface {
                                        old_buffer,
                                        new_buffer,
                                        ..
                                    } => {
                                        textures.contains_key(&old_buffer.id)
                                            && textures.contains_key(&new_buffer.id)
                                    }
                                    _ => true,
                                });
                                let key = XrayKey {
                                    blur: *blur,
                                    below: below.to_vec(),
                                    output_rect: graph.output_rect,
                                    scale,
                                    clear_color,
                                    wallpaper: wallpaper_tex.as_ref().map(|t| t.texture.tex_id()),
                                };
                                stats.blur_passes +=
                                    usize::from(pipe.update_xray(gl, key, complete));
                                continue;
                            }
                            if matches!(op, DrawOp::BackdropBlurOverlay { xray: false, .. }) {
                                stats.blur_passes += 1;
                            }
                            if let DrawOp::Surface {
                                buffer,
                                world_bounds,
                                opacity,
                                ..
                            } = op
                                && !world_bounds.is_empty()
                                && *opacity > 0.001
                                && !textures.contains_key(&buffer.id)
                            {
                                stats.missing_textures += 1;
                            }
                            if let DrawOp::CrossfadeSurface {
                                old_buffer,
                                old_src_rect,
                                edge_fill_color: None,
                                edge_fill_alpha,
                                ..
                            } = op
                                && *edge_fill_alpha > 0.001
                                && let Some(tex_old) = textures.get(&old_buffer.id)
                            {
                                pipe.ensure_edge_color_cached(
                                    gl,
                                    old_buffer.id,
                                    tex_old,
                                    *old_src_rect,
                                    tex_old.opaque || old_buffer.opaque,
                                    out_w,
                                    out_h,
                                );
                            }
                            pipe.execute_op(
                                gl,
                                op,
                                textures,
                                origin_x,
                                origin_y,
                                scale,
                                wallpaper_tex.is_some(),
                                graph.output_rect,
                                out_w,
                                out_h,
                            );
                        }
                    }
                }
            }

            // Software cursor fallback when KMS hardware cursor plane is unavailable/disabled.
            if let CursorPlanePlan::SoftwareComposite {
                buffer,
                logical_x,
                logical_y,
                width,
                height,
                ..
            } = graph.kms_plan.cursor
            {
                let cursor_rect = Rect::new(
                    (logical_x - origin_x) * scale,
                    (logical_y - origin_y) * scale,
                    width.max(1) as f32,
                    height.max(1) as f32,
                );
                let cursor_tex = buffer
                    .and_then(|b| textures.get(&b.id))
                    .or(software_cursor_texture);
                if let Some(tex) = cursor_tex {
                    pipe.draw_surface(
                        gl,
                        cursor_rect,
                        tex,
                        false,
                        None,
                        1.0,
                        None,
                        None,
                        true,
                        out_w,
                        out_h,
                    );
                } else {
                    let fallback = Rect::new(
                        cursor_rect.x,
                        cursor_rect.y,
                        (14.0 * scale).max(6.0),
                        (20.0 * scale).max(8.0),
                    );
                    pipe.draw_solid_squircle(
                        gl,
                        fallback,
                        LinearRgba::new(0.95, 0.96, 1.0, 0.92),
                        1.0,
                        None,
                        0.0,
                        0.0,
                        out_w,
                        out_h,
                    );
                }
            }

            // Final pass: Linear F16 scene -> sRGB output framebuffer.
            let scene_tex = pipe.scene_fbo.as_ref().expect("scene_fbo").tex;
            unsafe {
                gl.BindFramebuffer(ffi::FRAMEBUFFER, saved.framebuffer as GLuint);
                gl.Viewport(0, 0, out_w, out_h);
                gl.Disable(ffi::BLEND);
                gl.UseProgram(pipe.present_prog.id);
                gl.ActiveTexture(ffi::TEXTURE0);
                gl.BindTexture(ffi::TEXTURE_2D, scene_tex);
                gl.Uniform1i(pipe.present_prog.u_scene_tex, 0);
                gl.Uniform1i(pipe.present_prog.u_flip_y, i32::from(flip_y_on_present));
                gl.BindVertexArray(pipe.vao);
                gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
            }

            // Optional direct top-down RGBA8 readback (for golden frames & screenshots).
            if let Some(out_buf) = readback_out {
                let row_bytes = (out_w as usize) * 4;
                let total_bytes = row_bytes * (out_h as usize);
                let mut bottom_up = vec![0u8; total_bytes];
                unsafe {
                    gl.Finish();
                    gl.PixelStorei(ffi::PACK_ALIGNMENT, 1);
                    gl.ReadPixels(
                        0,
                        0,
                        out_w,
                        out_h,
                        ffi::RGBA,
                        ffi::UNSIGNED_BYTE,
                        bottom_up.as_mut_ptr().cast(),
                    );
                }
                out_buf.clear();
                out_buf.resize(total_bytes, 0);
                for y in 0..(out_h as usize) {
                    let src_row = (out_h as usize - 1 - y) * row_bytes;
                    let dst_row = y * row_bytes;
                    out_buf[dst_row..dst_row + row_bytes]
                        .copy_from_slice(&bottom_up[src_row..src_row + row_bytes]);
                }
            }

            Ok(())
        })();

        unsafe { saved.restore(gl) };
        result
    }
}

impl GlesPipeline {
    fn init(gl: &ffi::Gles2) -> Result<Self, RenderError> {
        let solid_prog_id = link_program(gl, QUAD_VERT_SHADER, SOLID_SQUIRCLE_FRAG_SHADER)?;
        let tex_2d_id = link_program(gl, QUAD_VERT_SHADER, SURFACE_TEX_2D_FRAG_SHADER)?;
        let tex_ext_id = match link_program(gl, QUAD_VERT_SHADER, SURFACE_TEX_EXT_FRAG_SHADER) {
            Ok(id) => Some(id),
            Err(err) => {
                debug!("external OES shader unavailable ({err}); using 2D textures only");
                None
            }
        };
        let crossfade_2d_2d_id = link_program(gl, QUAD_VERT_SHADER, CROSSFADE_2D_2D_FRAG_SHADER)?;
        let crossfade_ext_ext_id = tex_ext_id
            .and_then(|_| link_program(gl, QUAD_VERT_SHADER, CROSSFADE_EXT_EXT_FRAG_SHADER).ok());
        let crossfade_2d_ext_id = tex_ext_id
            .and_then(|_| link_program(gl, QUAD_VERT_SHADER, CROSSFADE_2D_EXT_FRAG_SHADER).ok());
        let crossfade_ext_2d_id = tex_ext_id
            .and_then(|_| link_program(gl, QUAD_VERT_SHADER, CROSSFADE_EXT_2D_FRAG_SHADER).ok());
        let kawase_down_id = link_program(gl, FULLSCREEN_VERT_SHADER, KAWASE_DOWN_FRAG_SHADER)?;
        let kawase_up_id = link_program(gl, FULLSCREEN_VERT_SHADER, KAWASE_UP_FRAG_SHADER)?;
        let backdrop_blur_id = link_program(gl, QUAD_VERT_SHADER, BACKDROP_BLUR_FRAG_SHADER)?;
        let shadow_id = link_program(gl, QUAD_VERT_SHADER, WINDOW_SHADOW_FRAG_SHADER)?;
        let liquid_glass_id = link_program(gl, QUAD_VERT_SHADER, LIQUID_GLASS_FRAG_SHADER)?;
        let encode_id = link_program(gl, FULLSCREEN_VERT_SHADER, ENCODE_SRGB_FRAG_SHADER)?;
        let text_id = link_program(gl, QUAD_VERT_SHADER, TEXT_GLYPH_FRAG_SHADER)?;
        let present_id = link_program(gl, FULLSCREEN_VERT_SHADER, TONEMAP_PRESENT_FRAG_SHADER)?;

        let mut font_atlas_tex = 0;
        let atlas_rgba = build_atlas_rgba8();
        unsafe {
            gl.GenTextures(1, &mut font_atlas_tex);
            gl.BindTexture(ffi::TEXTURE_2D, font_atlas_tex);
            gl.TexParameteri(
                ffi::TEXTURE_2D,
                ffi::TEXTURE_MIN_FILTER,
                ffi::NEAREST as i32,
            );
            gl.TexParameteri(
                ffi::TEXTURE_2D,
                ffi::TEXTURE_MAG_FILTER,
                ffi::NEAREST as i32,
            );
            gl.TexParameteri(
                ffi::TEXTURE_2D,
                ffi::TEXTURE_WRAP_S,
                ffi::CLAMP_TO_EDGE as i32,
            );
            gl.TexParameteri(
                ffi::TEXTURE_2D,
                ffi::TEXTURE_WRAP_T,
                ffi::CLAMP_TO_EDGE as i32,
            );
            gl.PixelStorei(ffi::UNPACK_ALIGNMENT, 4);
            gl.TexImage2D(
                ffi::TEXTURE_2D,
                0,
                ffi::RGBA as i32,
                ATLAS_W as i32,
                ATLAS_H as i32,
                0,
                ffi::RGBA,
                ffi::UNSIGNED_BYTE,
                atlas_rgba.as_ptr().cast(),
            );
            gl.BindTexture(ffi::TEXTURE_2D, 0);
        }

        let mut vao = 0;
        let mut vbo = 0;
        let quad_verts: [f32; 8] = [0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0, 1.0];
        unsafe {
            gl.GenVertexArrays(1, &mut vao);
            gl.GenBuffers(1, &mut vbo);
            gl.BindVertexArray(vao);
            gl.BindBuffer(ffi::ARRAY_BUFFER, vbo);
            gl.BufferData(
                ffi::ARRAY_BUFFER,
                std::mem::size_of_val(&quad_verts) as isize,
                quad_verts.as_ptr().cast(),
                ffi::STATIC_DRAW,
            );
            gl.EnableVertexAttribArray(0);
            gl.VertexAttribPointer(0, 2, ffi::FLOAT, ffi::FALSE, 0, ptr::null());
            gl.BindBuffer(ffi::ARRAY_BUFFER, 0);
            gl.BindVertexArray(0);
        }

        Ok(Self {
            vao,
            _vbo: vbo,
            solid_prog: SolidProgram {
                id: solid_prog_id,
                u_rect: uniform_loc(gl, solid_prog_id, "u_rect"),
                u_output_size: uniform_loc(gl, solid_prog_id, "u_output_size"),
                u_color: uniform_loc(gl, solid_prog_id, "u_color"),
                u_rect_size: uniform_loc(gl, solid_prog_id, "u_rect_size"),
                u_corner_radius: uniform_loc(gl, solid_prog_id, "u_corner_radius"),
                u_squircle_exp: uniform_loc(gl, solid_prog_id, "u_squircle_exp"),
                u_opacity: uniform_loc(gl, solid_prog_id, "u_opacity"),
                u_rim_highlight: uniform_loc(gl, solid_prog_id, "u_rim_highlight"),
                u_border_thickness: uniform_loc(gl, solid_prog_id, "u_border_thickness"),
            },
            tex_2d_prog: build_surface_tex_program(gl, tex_2d_id),
            tex_ext_prog: tex_ext_id.map(|id| build_surface_tex_program(gl, id)),
            crossfade_2d_2d_prog: build_crossfade_program(gl, crossfade_2d_2d_id),
            crossfade_ext_ext_prog: crossfade_ext_ext_id.map(|id| build_crossfade_program(gl, id)),
            crossfade_2d_ext_prog: crossfade_2d_ext_id.map(|id| build_crossfade_program(gl, id)),
            crossfade_ext_2d_prog: crossfade_ext_2d_id.map(|id| build_crossfade_program(gl, id)),
            kawase_down_prog: KawaseProgram {
                id: kawase_down_id,
                u_tex: uniform_loc(gl, kawase_down_id, "u_tex"),
                u_halfpixel: uniform_loc(gl, kawase_down_id, "u_halfpixel"),
                u_offset: uniform_loc(gl, kawase_down_id, "u_offset"),
            },
            kawase_up_prog: KawaseProgram {
                id: kawase_up_id,
                u_tex: uniform_loc(gl, kawase_up_id, "u_tex"),
                u_halfpixel: uniform_loc(gl, kawase_up_id, "u_halfpixel"),
                u_offset: uniform_loc(gl, kawase_up_id, "u_offset"),
            },
            backdrop_blur_prog: BackdropBlurProgram {
                id: backdrop_blur_id,
                u_rect: uniform_loc(gl, backdrop_blur_id, "u_rect"),
                u_output_size: uniform_loc(gl, backdrop_blur_id, "u_output_size"),
                u_blur_tex: uniform_loc(gl, backdrop_blur_id, "u_blur_tex"),
                u_opacity: uniform_loc(gl, backdrop_blur_id, "u_opacity"),
                u_rect_size: uniform_loc(gl, backdrop_blur_id, "u_rect_size"),
                u_corner_radius: uniform_loc(gl, backdrop_blur_id, "u_corner_radius"),
                u_squircle_exp: uniform_loc(gl, backdrop_blur_id, "u_squircle_exp"),
                u_effects: uniform_loc(gl, backdrop_blur_id, "u_effects"),
            },
            shadow_prog: ShadowProgram {
                id: shadow_id,
                u_rect: uniform_loc(gl, shadow_id, "u_rect"),
                u_output_size: uniform_loc(gl, shadow_id, "u_output_size"),
                u_color: uniform_loc(gl, shadow_id, "u_color"),
                u_window_size: uniform_loc(gl, shadow_id, "u_window_size"),
                u_offset: uniform_loc(gl, shadow_id, "u_offset"),
                u_blur_radius: uniform_loc(gl, shadow_id, "u_blur_radius"),
                u_corner_radius: uniform_loc(gl, shadow_id, "u_corner_radius"),
                u_squircle_exp: uniform_loc(gl, shadow_id, "u_squircle_exp"),
            },
            liquid_glass_prog: LiquidGlassProgram {
                id: liquid_glass_id,
                u_rect: uniform_loc(gl, liquid_glass_id, "u_rect"),
                u_output_size: uniform_loc(gl, liquid_glass_id, "u_output_size"),
                u_backdrop_tex: uniform_loc(gl, liquid_glass_id, "u_backdrop_tex"),
                u_frost_tex: uniform_loc(gl, liquid_glass_id, "u_frost_tex"),
                u_frost_wide_tex: uniform_loc(gl, liquid_glass_id, "u_frost_wide_tex"),
                u_surface_src_uv: uniform_loc(gl, liquid_glass_id, "u_surface_src_uv"),
                u_plain_blur: uniform_loc(gl, liquid_glass_id, "u_plain_blur"),
                u_has_frost: uniform_loc(gl, liquid_glass_id, "u_has_frost"),
                u_frost_reach: uniform_loc(gl, liquid_glass_id, "u_frost_reach"),
                u_samples: uniform_loc(gl, liquid_glass_id, "u_samples"),
                u_surface_tex: uniform_loc(gl, liquid_glass_id, "u_surface_tex"),
                u_surface_rect: uniform_loc(gl, liquid_glass_id, "u_surface_rect"),
                u_has_surface_tex: uniform_loc(gl, liquid_glass_id, "u_has_surface_tex"),
                u_surface_y_inverted: uniform_loc(gl, liquid_glass_id, "u_surface_y_inverted"),
                u_shape_count: uniform_loc(gl, liquid_glass_id, "u_shape_count"),
                u_shape_rects: uniform_loc(gl, liquid_glass_id, "u_shape_rects[0]"),
                u_shape_radii: uniform_loc(gl, liquid_glass_id, "u_shape_radii[0]"),
                u_shape_feathers: uniform_loc(gl, liquid_glass_id, "u_shape_feathers[0]"),
                u_surface_kind: uniform_loc(gl, liquid_glass_id, "u_surface_kind"),
                u_refraction: uniform_loc(gl, liquid_glass_id, "u_refraction"),
                u_dispersion: uniform_loc(gl, liquid_glass_id, "u_dispersion"),
                u_reflection: uniform_loc(gl, liquid_glass_id, "u_reflection"),
                u_reflect_blur: uniform_loc(gl, liquid_glass_id, "u_reflect_blur"),
                u_lensing: uniform_loc(gl, liquid_glass_id, "u_lensing"),
                u_frost: uniform_loc(gl, liquid_glass_id, "u_frost"),
                u_absorb: uniform_loc(gl, liquid_glass_id, "u_absorb"),
                u_photochromic: uniform_loc(gl, liquid_glass_id, "u_photochromic"),
                u_specular: uniform_loc(gl, liquid_glass_id, "u_specular"),
                u_shine: uniform_loc(gl, liquid_glass_id, "u_shine"),
                u_contact_angle: uniform_loc(gl, liquid_glass_id, "u_contact_angle"),
                u_tail: uniform_loc(gl, liquid_glass_id, "u_tail"),
                u_tail_length: uniform_loc(gl, liquid_glass_id, "u_tail_length"),
                u_bezel: uniform_loc(gl, liquid_glass_id, "u_bezel"),
                u_thickness: uniform_loc(gl, liquid_glass_id, "u_thickness"),
                u_mask_threshold: uniform_loc(gl, liquid_glass_id, "u_mask_threshold"),
                u_fill_color: uniform_loc(gl, liquid_glass_id, "u_fill_color"),
                u_fill_alpha: uniform_loc(gl, liquid_glass_id, "u_fill_alpha"),
                u_has_fill_color: uniform_loc(gl, liquid_glass_id, "u_has_fill_color"),
                u_effective_alpha: uniform_loc(gl, liquid_glass_id, "u_effective_alpha"),
            },
            encode_prog: EncodeProgram {
                id: encode_id,
                u_tex: uniform_loc(gl, encode_id, "u_tex"),
            },
            text_prog: TextProgram {
                id: text_id,
                u_rect: uniform_loc(gl, text_id, "u_rect"),
                u_output_size: uniform_loc(gl, text_id, "u_output_size"),
                u_atlas: uniform_loc(gl, text_id, "u_atlas"),
                u_uv_rect: uniform_loc(gl, text_id, "u_uv_rect"),
                u_color: uniform_loc(gl, text_id, "u_color"),
                u_opacity: uniform_loc(gl, text_id, "u_opacity"),
            },
            font_atlas_tex,
            present_prog: PresentProgram {
                id: present_id,
                u_scene_tex: uniform_loc(gl, present_id, "u_scene_tex"),
                u_flip_y: uniform_loc(gl, present_id, "u_flip_y"),
            },
            output_w: 0,
            output_h: 0,
            scene_fbo: None,
            kawase_down_fbos: Vec::new(),
            kawase_up_fbos: Vec::new(),
            glass_fbos: None,
            xray: None,
            edge_sample_fbos: None,
            edge_color_cache: HashMap::new(),
        })
    }

    fn ensure_fbos(&mut self, gl: &ffi::Gles2, w: i32, h: i32) -> Result<(), RenderError> {
        if self.output_w == w && self.output_h == h && self.scene_fbo.is_some() {
            return Ok(());
        }
        self.destroy_fbos(gl);

        let scene = create_fbo(gl, w, h, true)?;
        debug!(
            w,
            h,
            f16 = scene.is_f16,
            "allocated Poise GLES3 linear scene + Dual-Kawase pyramid FBOs"
        );

        let mut down = Vec::with_capacity(MAX_KAWASE_LEVELS);
        let mut up = Vec::with_capacity(MAX_KAWASE_LEVELS);
        let mut lw = (w / 2).max(1);
        let mut lh = (h / 2).max(1);
        for _ in 0..MAX_KAWASE_LEVELS {
            down.push(create_fbo(gl, lw, lh, scene.is_f16)?);
            up.push(create_fbo(gl, lw, lh, scene.is_f16)?);
            lw = (lw / 2).max(1);
            lh = (lh / 2).max(1);
        }

        self.scene_fbo = Some(scene);
        self.kawase_down_fbos = down;
        self.kawase_up_fbos = up;
        self.output_w = w;
        self.output_h = h;
        Ok(())
    }

    fn ensure_glass_fbos(&mut self, gl: &ffi::Gles2) -> Result<(), RenderError> {
        if self.glass_fbos.is_none() {
            let (w, h) = (self.output_w, self.output_h);
            self.glass_fbos = Some(GlassFbos {
                sharp: create_fbo(gl, w, h, false)?,
                frost: create_fbo(gl, w, h, false)?,
                frost_wide: create_fbo(gl, w, h, false)?,
            });
        }
        Ok(())
    }

    fn ensure_xray_fbo(&mut self, gl: &ffi::Gles2) -> Result<(), RenderError> {
        if self.xray.is_none() {
            self.xray = Some(XrayBlurCache {
                fbo: create_fbo(gl, self.output_w, self.output_h, false)?,
                key: None,
            });
        }
        Ok(())
    }

    fn destroy_fbos(&mut self, gl: &ffi::Gles2) {
        if let Some(f) = self.glass_fbos.take() {
            f.sharp.destroy(gl);
            f.frost.destroy(gl);
            f.frost_wide.destroy(gl);
        }
        if let Some(f) = self.scene_fbo.take() {
            f.destroy(gl);
        }
        if let Some(x) = self.xray.take() {
            x.fbo.destroy(gl);
        }
        if let Some(e) = self.edge_sample_fbos.take() {
            e.linear.destroy(gl);
            e.srgb.destroy(gl);
        }
        for f in self.kawase_down_fbos.drain(..) {
            f.destroy(gl);
        }
        for f in self.kawase_up_fbos.drain(..) {
            f.destroy(gl);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_op(
        &self,
        gl: &ffi::Gles2,
        op: &DrawOp,
        textures: &HashMap<u64, ImportedTexture>,
        origin_x: f32,
        origin_y: f32,
        scale: f32,
        has_wallpaper: bool,
        output_rect: Rect,
        out_w: i32,
        out_h: i32,
    ) {
        let to_phys = |r: Rect| -> Rect {
            Rect::new(
                (r.x - origin_x) * scale,
                (r.y - origin_y) * scale,
                r.w * scale,
                r.h * scale,
            )
        };
        let scale_clip = |clip: Option<Squircle>| -> Option<Squircle> {
            clip.map(|c| Squircle::new(c.radius * scale, c.exponent))
        };
        match op {
            DrawOp::SolidRect {
                rect,
                color,
                opacity,
                clip,
            } => {
                if rect.w <= 0.0 || rect.h <= 0.0 || *opacity <= 0.001 {
                    return;
                }
                // Skip opaque fullscreen backdrop clear when a desktop wallpaper is active.
                if has_wallpaper
                    && clip.is_none()
                    && *opacity >= 0.99
                    && color.a >= 0.99
                    && rect.approx_eq(output_rect, 1.0)
                {
                    return;
                }
                let phys_rect = to_phys(*rect);
                let phys_clip = scale_clip(*clip);
                let rim = if phys_clip.is_some_and(|c| !c.is_sharp()) {
                    0.06
                } else {
                    0.0
                };
                self.draw_solid_squircle(
                    gl, phys_rect, *color, *opacity, phys_clip, rim, 0.0, out_w, out_h,
                );
            }
            DrawOp::HaloOutline {
                rect,
                color,
                thickness,
                opacity,
                clip,
                rim_highlight,
            } => {
                if rect.w <= 0.0 || rect.h <= 0.0 || *opacity <= 0.001 || *thickness <= 0.001 {
                    return;
                }
                let phys_rect = to_phys(*rect);
                let phys_clip = scale_clip(*clip);
                self.draw_solid_squircle(
                    gl,
                    phys_rect,
                    *color,
                    *opacity,
                    phys_clip,
                    *rim_highlight,
                    (*thickness * scale).max(1.0),
                    out_w,
                    out_h,
                );
            }
            DrawOp::Text {
                rect,
                text,
                color,
                font_size,
                opacity,
            } => {
                if rect.w <= 0.0 || rect.h <= 0.0 || *opacity <= 0.001 || text.is_empty() {
                    return;
                }
                let phys_rect = to_phys(*rect);
                self.draw_text(
                    gl,
                    phys_rect,
                    text,
                    *color,
                    *font_size * scale,
                    *opacity,
                    out_w,
                    out_h,
                );
            }
            DrawOp::CrossfadeSurface {
                old_buffer,
                old_src_rect,
                old_logical_size,
                new_buffer,
                new_src_rect,
                new_logical_size,
                world_bounds,
                blend,
                scale_both,
                edge_fill_color,
                edge_fill_alpha,
                opacity,
                clip,
                srgb_blend,
                ..
            } => {
                if world_bounds.w <= 0.0 || world_bounds.h <= 0.0 || *opacity <= 0.001 {
                    return;
                }
                let phys_rect = to_phys(*world_bounds);
                let phys_clip = scale_clip(*clip);
                let tex_old = textures.get(&old_buffer.id);
                let tex_new = textures.get(&new_buffer.id);
                let resolved_edge_color = edge_fill_color
                    .or_else(|| self.edge_color_cache.get(&old_buffer.id).copied())
                    .unwrap_or(LinearRgba::new(0.012, 0.016, 0.025, 1.0));
                match (tex_old, tex_new) {
                    (Some(old_t), Some(new_t)) => {
                        self.draw_crossfade_surface(
                            gl,
                            phys_rect,
                            old_t,
                            old_t.opaque || old_buffer.opaque,
                            *old_src_rect,
                            (old_logical_size.0 * scale, old_logical_size.1 * scale),
                            new_t,
                            new_t.opaque || new_buffer.opaque,
                            *new_src_rect,
                            (new_logical_size.0 * scale, new_logical_size.1 * scale),
                            *blend,
                            *scale_both,
                            resolved_edge_color,
                            *edge_fill_alpha,
                            *opacity,
                            phys_clip,
                            *srgb_blend,
                            out_w,
                            out_h,
                        );
                    }
                    (Some(t), None) => {
                        self.draw_surface(
                            gl,
                            phys_rect,
                            t,
                            t.opaque || old_buffer.opaque,
                            *old_src_rect,
                            *opacity,
                            phys_clip,
                            None,
                            *srgb_blend,
                            out_w,
                            out_h,
                        );
                    }
                    (None, Some(t)) => {
                        self.draw_surface(
                            gl,
                            phys_rect,
                            t,
                            t.opaque || new_buffer.opaque,
                            *new_src_rect,
                            *opacity,
                            phys_clip,
                            None,
                            *srgb_blend,
                            out_w,
                            out_h,
                        );
                    }
                    (None, None) => {
                        self.draw_solid_squircle(
                            gl,
                            phys_rect,
                            LinearRgba::new(0.012, 0.016, 0.025, 1.0),
                            *opacity,
                            phys_clip,
                            0.0,
                            0.0,
                            out_w,
                            out_h,
                        );
                    }
                }
            }
            DrawOp::Surface {
                buffer,
                src_rect,
                world_bounds,
                opacity,
                clip,
                fill_key,
                srgb_blend,
                ..
            } => {
                if world_bounds.w <= 0.0 || world_bounds.h <= 0.0 || *opacity <= 0.001 {
                    return;
                }
                let phys_rect = to_phys(*world_bounds);
                let phys_clip = scale_clip(*clip);
                if let Some(tex) = textures.get(&buffer.id) {
                    self.draw_surface(
                        gl,
                        phys_rect,
                        tex,
                        tex.opaque || buffer.opaque,
                        *src_rect,
                        *opacity,
                        phys_clip,
                        *fill_key,
                        *srgb_blend,
                        out_w,
                        out_h,
                    );
                } else {
                    // Subtle dark linear slate placeholder until client commits first buffer.
                    self.draw_solid_squircle(
                        gl,
                        phys_rect,
                        LinearRgba::new(0.012, 0.016, 0.025, 1.0),
                        *opacity,
                        phys_clip,
                        0.0,
                        0.0,
                        out_w,
                        out_h,
                    );
                }
            }
            // Runs in the pass loop, which may change the pipeline.
            DrawOp::XrayBlur { .. } => {}
            DrawOp::BackdropBlurOverlay {
                rect,
                blur,
                xray,
                opacity,
                clip,
                ..
            } => {
                if rect.is_empty() || *opacity <= 0.001 {
                    return;
                }
                self.draw_backdrop_blur(
                    gl,
                    to_phys(*rect),
                    blur,
                    *xray,
                    *opacity,
                    scale_clip(*clip),
                );
            }
            DrawOp::WindowShadow {
                window,
                clip,
                color,
                blur_radius,
                offset,
                opacity,
            } => {
                if window.is_empty() || *opacity <= 0.001 {
                    return;
                }
                self.draw_window_shadow(
                    gl,
                    to_phys(*window),
                    scale_clip(*clip),
                    *color,
                    *blur_radius * scale,
                    offset.map(|o| o * scale),
                    *opacity,
                );
            }
            DrawOp::LiquidGlassOverlay {
                origin,
                shapes,
                material,
                effective_alpha,
                surface_buffer,
                surface_src_rect,
                ..
            } => {
                if shapes.is_empty() || *effective_alpha <= 0.001 {
                    return;
                }
                // No rim or no height is a flat window: nothing to draw (SceneFX does the same).
                if material.liquid_glass && (material.bezel <= 0.0 || material.thickness <= 0.0) {
                    return;
                }
                let surface_tex = surface_buffer
                    .and_then(|b| textures.get(&b.id))
                    .filter(|t| !t.is_external);
                let phys_origin = to_phys(*origin);
                self.draw_liquid_glass(
                    gl,
                    phys_origin,
                    scale,
                    shapes,
                    material,
                    *effective_alpha,
                    surface_tex,
                    *surface_src_rect,
                    out_w,
                    out_h,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_solid_squircle(
        &self,
        gl: &ffi::Gles2,
        rect: Rect,
        color: LinearRgba,
        opacity: f32,
        clip: Option<Squircle>,
        rim_highlight: f32,
        border_thickness: f32,
        out_w: i32,
        out_h: i32,
    ) {
        let (radius, exp) = clip.map_or((0.0, 2.0), |c| (c.radius, c.exponent));
        unsafe {
            gl.UseProgram(self.solid_prog.id);
            gl.Uniform4f(self.solid_prog.u_rect, rect.x, rect.y, rect.w, rect.h);
            gl.Uniform2f(self.solid_prog.u_output_size, out_w as f32, out_h as f32);
            gl.Uniform4f(self.solid_prog.u_color, color.r, color.g, color.b, color.a);
            gl.Uniform2f(self.solid_prog.u_rect_size, rect.w, rect.h);
            gl.Uniform1f(self.solid_prog.u_corner_radius, radius);
            gl.Uniform1f(self.solid_prog.u_squircle_exp, exp);
            gl.Uniform1f(self.solid_prog.u_opacity, opacity);
            gl.Uniform1f(self.solid_prog.u_rim_highlight, rim_highlight);
            gl.Uniform1f(self.solid_prog.u_border_thickness, border_thickness);
            gl.BindVertexArray(self.vao);
            gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_surface(
        &self,
        gl: &ffi::Gles2,
        rect: Rect,
        imported: &ImportedTexture,
        opaque: bool,
        src_rect: Option<Rect>,
        opacity: f32,
        clip: Option<Squircle>,
        fill_key: Option<FillKey>,
        srgb_blend: bool,
        out_w: i32,
        out_h: i32,
    ) {
        let prog = if imported.is_external {
            match &self.tex_ext_prog {
                Some(p) => p,
                None => return,
            }
        } else {
            &self.tex_2d_prog
        };
        let target = if imported.is_external {
            ffi::TEXTURE_EXTERNAL_OES
        } else {
            ffi::TEXTURE_2D
        };

        let [u0, v0, du, dv] = imported.source_uv(src_rect);
        let (radius, exp) = clip.map_or((0.0, 2.0), |c| (c.radius, c.exponent));

        unsafe {
            gl.UseProgram(prog.id);
            gl.Uniform4f(prog.u_rect, rect.x, rect.y, rect.w, rect.h);
            gl.Uniform2f(prog.u_output_size, out_w as f32, out_h as f32);
            gl.ActiveTexture(ffi::TEXTURE0);
            gl.BindTexture(target, imported.texture.tex_id());
            gl.TexParameteri(target, ffi::TEXTURE_MIN_FILTER, ffi::LINEAR as GLint);
            gl.TexParameteri(target, ffi::TEXTURE_MAG_FILTER, ffi::LINEAR as GLint);
            gl.TexParameteri(target, ffi::TEXTURE_WRAP_S, ffi::CLAMP_TO_EDGE as GLint);
            gl.TexParameteri(target, ffi::TEXTURE_WRAP_T, ffi::CLAMP_TO_EDGE as GLint);
            gl.Uniform1i(prog.u_tex, 0);
            gl.Uniform4f(prog.u_src_uv, u0, v0, du, dv);
            gl.Uniform1i(
                prog.u_y_inverted,
                i32::from(imported.texture.is_y_inverted()),
            );
            gl.Uniform1i(prog.u_opaque, i32::from(opaque));
            gl.Uniform1i(prog.u_srgb_blend, i32::from(srgb_blend));
            gl.Uniform2f(prog.u_rect_size, rect.w, rect.h);
            gl.Uniform1f(prog.u_corner_radius, radius);
            gl.Uniform1f(prog.u_squircle_exp, exp);
            gl.Uniform1f(prog.u_opacity, opacity);
            let (key, tolerance, ramp) = fill_key.map_or(([0.0; 4], 0.0, 0.0), |k| {
                let [r, g, b] = k.color;
                ([r, g, b, k.alpha], k.tolerance, k.ramp)
            });
            gl.Uniform4f(prog.u_fill_key, key[0], key[1], key[2], key[3]);
            gl.Uniform1f(prog.u_fill_key_tolerance, tolerance);
            gl.Uniform1f(prog.u_fill_key_ramp, ramp);
            gl.BindVertexArray(self.vao);
            gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn ensure_edge_color_cached(
        &mut self,
        gl: &ffi::Gles2,
        buffer_id: u64,
        imported: &ImportedTexture,
        src_rect: Option<Rect>,
        opaque: bool,
        out_w: i32,
        out_h: i32,
    ) {
        if self.edge_color_cache.contains_key(&buffer_id) {
            return;
        }
        const SAMPLE_SZ: i32 = 32;
        if self.edge_sample_fbos.is_none() {
            let Ok(linear) = create_fbo(gl, SAMPLE_SZ, SAMPLE_SZ, true) else {
                return;
            };
            let Ok(srgb) = create_fbo(gl, SAMPLE_SZ, SAMPLE_SZ, false) else {
                linear.destroy(gl);
                return;
            };
            self.edge_sample_fbos = Some(EdgeSampleFbos { linear, srgb });
        }
        let Some(fbos) = &self.edge_sample_fbos else {
            return;
        };
        let scene_fbo_id = self.scene_fbo.as_ref().map_or(0, |f| f.fbo);

        // 1. Render downsampled copy of `imported` into 32x32 linear F16 FBO.
        unsafe {
            gl.BindFramebuffer(ffi::FRAMEBUFFER, fbos.linear.fbo);
            gl.Viewport(0, 0, SAMPLE_SZ, SAMPLE_SZ);
            gl.Disable(ffi::BLEND);
            gl.ClearColor(0.0, 0.0, 0.0, 0.0);
            gl.Clear(ffi::COLOR_BUFFER_BIT);
        }
        self.draw_surface(
            gl,
            Rect::new(0.0, 0.0, SAMPLE_SZ as f32, SAMPLE_SZ as f32),
            imported,
            opaque,
            src_rect,
            1.0,
            None,
            None,
            false,
            SAMPLE_SZ,
            SAMPLE_SZ,
        );

        // 2. Encode linear F16 -> sRGB RGBA8 so dark themes keep full 8-bit precision.
        unsafe {
            gl.BindFramebuffer(ffi::FRAMEBUFFER, fbos.srgb.fbo);
            gl.Viewport(0, 0, SAMPLE_SZ, SAMPLE_SZ);
            gl.UseProgram(self.encode_prog.id);
            gl.ActiveTexture(ffi::TEXTURE0);
            gl.BindTexture(ffi::TEXTURE_2D, fbos.linear.tex);
            gl.Uniform1i(self.encode_prog.u_tex, 0);
            gl.BindVertexArray(self.vao);
            gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
        }

        // 3. Read back 32x32 RGBA8 (4 KB) and run the exact SwayFX PR #54 dominant edge vote.
        let mut rgba = vec![0u8; (SAMPLE_SZ * SAMPLE_SZ * 4) as usize];
        unsafe {
            gl.PixelStorei(ffi::PACK_ALIGNMENT, 1);
            gl.ReadPixels(
                0,
                0,
                SAMPLE_SZ,
                SAMPLE_SZ,
                ffi::RGBA,
                ffi::UNSIGNED_BYTE,
                rgba.as_mut_ptr().cast(),
            );
            // Restore main scene FBO state.
            gl.BindFramebuffer(ffi::FRAMEBUFFER, scene_fbo_id);
            gl.Viewport(0, 0, out_w, out_h);
            gl.Enable(ffi::BLEND);
            gl.BlendFunc(ffi::ONE, ffi::ONE_MINUS_SRC_ALPHA);
        }
        // Flip bottom-up GL readback to top-down so "bottom edge" matches the window's bottom.
        let row_bytes = (SAMPLE_SZ as usize) * 4;
        for y in 0..(SAMPLE_SZ as usize / 2) {
            let top = y * row_bytes;
            let bot = (SAMPLE_SZ as usize - 1 - y) * row_bytes;
            for i in 0..row_bytes {
                rgba.swap(top + i, bot + i);
            }
        }
        if let Some(color) = sample_dominant_edge_color(&rgba, SAMPLE_SZ as u32, SAMPLE_SZ as u32) {
            if self.edge_color_cache.len() >= 64 {
                self.edge_color_cache.clear();
            }
            self.edge_color_cache.insert(buffer_id, color);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_crossfade_surface(
        &self,
        gl: &ffi::Gles2,
        rect: Rect,
        old_tex: &ImportedTexture,
        old_opaque: bool,
        old_src_rect: Option<Rect>,
        old_size_px: (f32, f32),
        new_tex: &ImportedTexture,
        new_opaque: bool,
        new_src_rect: Option<Rect>,
        new_size_px: (f32, f32),
        blend: f32,
        scale_both: bool,
        edge_fill_color: LinearRgba,
        edge_fill_alpha: f32,
        opacity: f32,
        clip: Option<Squircle>,
        srgb_blend: bool,
        out_w: i32,
        out_h: i32,
    ) {
        let prog = match (old_tex.is_external, new_tex.is_external) {
            (false, false) => &self.crossfade_2d_2d_prog,
            (true, true) => match &self.crossfade_ext_ext_prog {
                Some(p) => p,
                None => return,
            },
            (false, true) => match &self.crossfade_2d_ext_prog {
                Some(p) => p,
                None => return,
            },
            (true, false) => match &self.crossfade_ext_2d_prog {
                Some(p) => p,
                None => return,
            },
        };
        let old_target = if old_tex.is_external {
            ffi::TEXTURE_EXTERNAL_OES
        } else {
            ffi::TEXTURE_2D
        };
        let new_target = if new_tex.is_external {
            ffi::TEXTURE_EXTERNAL_OES
        } else {
            ffi::TEXTURE_2D
        };
        let [ou0, ov0, odu, odv] = old_tex.source_uv(old_src_rect);
        let [nu0, nv0, ndu, ndv] = new_tex.source_uv(new_src_rect);
        let (radius, exp) = clip.map_or((0.0, 2.0), |c| (c.radius, c.exponent));

        unsafe {
            gl.UseProgram(prog.id);
            gl.Uniform4f(prog.u_rect, rect.x, rect.y, rect.w, rect.h);
            gl.Uniform2f(prog.u_output_size, out_w as f32, out_h as f32);

            gl.ActiveTexture(ffi::TEXTURE0);
            gl.BindTexture(old_target, old_tex.texture.tex_id());
            gl.TexParameteri(old_target, ffi::TEXTURE_MIN_FILTER, ffi::LINEAR as GLint);
            gl.TexParameteri(old_target, ffi::TEXTURE_MAG_FILTER, ffi::LINEAR as GLint);
            gl.TexParameteri(old_target, ffi::TEXTURE_WRAP_S, ffi::CLAMP_TO_EDGE as GLint);
            gl.TexParameteri(old_target, ffi::TEXTURE_WRAP_T, ffi::CLAMP_TO_EDGE as GLint);
            gl.Uniform1i(prog.u_tex_old, 0);
            gl.Uniform4f(prog.u_old_src_uv, ou0, ov0, odu, odv);
            gl.Uniform1i(
                prog.u_old_y_inverted,
                i32::from(old_tex.texture.is_y_inverted()),
            );
            gl.Uniform1i(prog.u_old_opaque, i32::from(old_opaque));
            gl.Uniform2f(
                prog.u_old_size_px,
                old_size_px.0.max(1.0),
                old_size_px.1.max(1.0),
            );

            gl.ActiveTexture(ffi::TEXTURE1);
            gl.BindTexture(new_target, new_tex.texture.tex_id());
            gl.TexParameteri(new_target, ffi::TEXTURE_MIN_FILTER, ffi::LINEAR as GLint);
            gl.TexParameteri(new_target, ffi::TEXTURE_MAG_FILTER, ffi::LINEAR as GLint);
            gl.TexParameteri(new_target, ffi::TEXTURE_WRAP_S, ffi::CLAMP_TO_EDGE as GLint);
            gl.TexParameteri(new_target, ffi::TEXTURE_WRAP_T, ffi::CLAMP_TO_EDGE as GLint);
            gl.Uniform1i(prog.u_tex_new, 1);
            gl.Uniform4f(prog.u_new_src_uv, nu0, nv0, ndu, ndv);
            gl.Uniform1i(
                prog.u_new_y_inverted,
                i32::from(new_tex.texture.is_y_inverted()),
            );
            gl.Uniform1i(prog.u_new_opaque, i32::from(new_opaque));
            gl.Uniform2f(
                prog.u_new_size_px,
                new_size_px.0.max(1.0),
                new_size_px.1.max(1.0),
            );

            gl.Uniform1f(prog.u_blend, blend.clamp(0.0, 1.0));
            gl.Uniform1i(prog.u_scale_both, i32::from(scale_both));
            gl.Uniform4f(
                prog.u_edge_fill_color,
                edge_fill_color.r,
                edge_fill_color.g,
                edge_fill_color.b,
                edge_fill_color.a,
            );
            gl.Uniform1f(prog.u_edge_fill_alpha, edge_fill_alpha.clamp(0.0, 1.0));
            gl.Uniform1i(prog.u_srgb_blend, i32::from(srgb_blend));
            gl.Uniform2f(prog.u_rect_size, rect.w, rect.h);
            gl.Uniform1f(prog.u_corner_radius, radius);
            gl.Uniform1f(prog.u_squircle_exp, exp);
            gl.Uniform1f(prog.u_opacity, opacity);

            gl.BindVertexArray(self.vao);
            gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
            gl.ActiveTexture(ffi::TEXTURE0);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text(
        &self,
        gl: &ffi::Gles2,
        rect: Rect,
        text: &str,
        color: LinearRgba,
        phys_font_size: f32,
        opacity: f32,
        out_w: i32,
        out_h: i32,
    ) {
        let cell_h = GLYPH_CELL_H as f32;
        let max_scale = (rect.h / cell_h).floor().max(1.0);
        let px_scale = (phys_font_size / cell_h).round().clamp(1.0, max_scale);
        let (glyphs, _total_w, line_h) = layout_text_line(text, rect.w, px_scale);
        if glyphs.is_empty() {
            return;
        }
        let base_x = rect.x.round();
        let base_y = (rect.y + (rect.h - line_h) * 0.5).round();

        unsafe {
            gl.UseProgram(self.text_prog.id);
            gl.Uniform2f(self.text_prog.u_output_size, out_w as f32, out_h as f32);
            gl.ActiveTexture(ffi::TEXTURE0);
            gl.BindTexture(ffi::TEXTURE_2D, self.font_atlas_tex);
            gl.Uniform1i(self.text_prog.u_atlas, 0);
            gl.Uniform4f(self.text_prog.u_color, color.r, color.g, color.b, color.a);
            gl.Uniform1f(self.text_prog.u_opacity, opacity);
            gl.BindVertexArray(self.vao);
            for g in &glyphs {
                gl.Uniform4f(
                    self.text_prog.u_rect,
                    base_x + g.x.round(),
                    base_y,
                    g.w,
                    g.h,
                );
                gl.Uniform4f(self.text_prog.u_uv_rect, g.uv[0], g.uv[1], g.uv[2], g.uv[3]);
                gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
            }
        }
    }

    /// Copy `region` of the linear scene, encoded as sRGB, to where the glass material samples it.
    fn encode_backdrop(&self, gl: &ffi::Gles2, region: Rect) {
        let scene = self.scene_fbo.as_ref().expect("scene_fbo");
        let glass = self.glass_fbos.as_ref().expect("glass_fbos");
        unsafe {
            gl.Disable(ffi::BLEND);
            gl.BindVertexArray(self.vao);
            gl.UseProgram(self.encode_prog.id);
            gl.ActiveTexture(ffi::TEXTURE0);
            gl.Uniform1i(self.encode_prog.u_tex, 0);
            self.region_pass(gl, scene.tex, &glass.sharp, region);
        }
    }

    /// Blur the encoded backdrop into `dst` over `region`: SceneFX's two-pass dual kawase, whose
    /// footprint is four times the tap offset.
    fn frost_backdrop(&self, gl: &ffi::Gles2, radius: f32, dst: &FboTarget, region: Rect) {
        self.kawase_blur(gl, 2, (radius / 4.0).max(1.0), dst, region);
    }

    /// Blur the encoded backdrop into `dst` over `region`: `levels` halvings and back up.
    fn kawase_blur(
        &self,
        gl: &ffi::Gles2,
        levels: usize,
        offset: f32,
        dst: &FboTarget,
        region: Rect,
    ) {
        let glass = self.glass_fbos.as_ref().expect("glass_fbos");
        let levels = levels.clamp(1, MAX_KAWASE_LEVELS);
        let (down, up) = (&self.kawase_down_fbos, &self.kawase_up_fbos);
        let pass = |prog: &KawaseProgram, src: GLuint, target: &FboTarget| unsafe {
            gl.UseProgram(prog.id);
            gl.Uniform1i(prog.u_tex, 0);
            gl.Uniform1f(prog.u_offset, offset);
            gl.Uniform2f(
                prog.u_halfpixel,
                0.5 / target.width.max(1) as f32,
                0.5 / target.height.max(1) as f32,
            );
            self.region_pass(gl, src, target, region);
        };
        unsafe {
            gl.Disable(ffi::BLEND);
            gl.BindVertexArray(self.vao);
            gl.ActiveTexture(ffi::TEXTURE0);
        }
        let mut src = glass.sharp.tex;
        for target in &down[..levels] {
            pass(&self.kawase_down_prog, src, target);
            src = target.tex;
        }
        for target in up[..levels - 1].iter().rev() {
            pass(&self.kawase_up_prog, src, target);
            src = target.tex;
        }
        pass(&self.kawase_up_prog, src, dst);
    }

    /// Blur the scene as drawn so far into `xray`, unless it holds the same picture already: below
    /// the windows little changes, so most frames reuse it.
    fn update_xray(&mut self, gl: &ffi::Gles2, key: XrayKey, cacheable: bool) -> bool {
        let xray = self.xray.as_ref().expect("xray");
        if xray.key.as_ref() == Some(&key) {
            return false;
        }
        let all = Rect::new(0.0, 0.0, self.output_w as f32, self.output_h as f32);
        self.encode_backdrop(gl, all);
        self.kawase_blur(
            gl,
            key.blur.passes as usize,
            key.blur.radius,
            &xray.fbo,
            all,
        );
        self.bind_scene(gl);
        self.xray.as_mut().expect("xray").key = cacheable.then_some(key);
        true
    }

    /// Back to drawing on the scene, blended.
    fn bind_scene(&self, gl: &ffi::Gles2) {
        let scene = self.scene_fbo.as_ref().expect("scene_fbo");
        unsafe {
            gl.BindFramebuffer(ffi::FRAMEBUFFER, scene.fbo);
            gl.Viewport(0, 0, scene.width, scene.height);
            gl.Enable(ffi::BLEND);
            gl.BlendFunc(ffi::ONE, ffi::ONE_MINUS_SRC_ALPHA);
        }
    }

    fn draw_backdrop_blur(
        &self,
        gl: &ffi::Gles2,
        rect: Rect,
        blur: &WindowBlur,
        xray: bool,
        opacity: f32,
        clip: Option<Squircle>,
    ) {
        let blurred = if xray {
            &self.xray.as_ref().expect("xray").fbo
        } else {
            let region = rect.expand(blur.reach() + 16.0);
            let dst = &self.glass_fbos.as_ref().expect("glass_fbos").frost;
            self.encode_backdrop(gl, region);
            self.kawase_blur(gl, blur.passes as usize, blur.radius, dst, region);
            self.bind_scene(gl);
            dst
        };
        let (radius, exp) = clip.map_or((0.0, 2.0), |c| (c.radius, c.exponent));
        let p = &self.backdrop_blur_prog;
        unsafe {
            gl.UseProgram(p.id);
            gl.Uniform4f(p.u_rect, rect.x, rect.y, rect.w, rect.h);
            gl.Uniform2f(p.u_output_size, self.output_w as f32, self.output_h as f32);
            gl.ActiveTexture(ffi::TEXTURE0);
            gl.BindTexture(ffi::TEXTURE_2D, blurred.tex);
            gl.Uniform1i(p.u_blur_tex, 0);
            gl.Uniform1f(p.u_opacity, opacity);
            gl.Uniform2f(p.u_rect_size, rect.w, rect.h);
            gl.Uniform1f(p.u_corner_radius, radius);
            gl.Uniform1f(p.u_squircle_exp, exp);
            gl.Uniform4f(
                p.u_effects,
                blur.brightness,
                blur.contrast,
                blur.saturation,
                blur.noise,
            );
            gl.BindVertexArray(self.vao);
            gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
        }
    }

    /// `window` and `clip` in physical pixels, `blur_radius` and `offset` too.
    #[allow(clippy::too_many_arguments)]
    fn draw_window_shadow(
        &self,
        gl: &ffi::Gles2,
        window: Rect,
        clip: Option<Squircle>,
        color: Srgba,
        blur_radius: f32,
        offset: [f32; 2],
        opacity: f32,
    ) {
        let (radius, exp) = clip.map_or((0.0, 2.0), |c| (c.radius, c.exponent));
        let quad = window.expand(blur_radius);
        let p = &self.shadow_prog;
        unsafe {
            gl.UseProgram(p.id);
            gl.Uniform4f(
                p.u_rect,
                quad.x + offset[0],
                quad.y + offset[1],
                quad.w,
                quad.h,
            );
            gl.Uniform2f(p.u_output_size, self.output_w as f32, self.output_h as f32);
            gl.Uniform4f(p.u_color, color.r, color.g, color.b, color.a * opacity);
            gl.Uniform2f(p.u_window_size, window.w, window.h);
            gl.Uniform2f(p.u_offset, offset[0], offset[1]);
            gl.Uniform1f(p.u_blur_radius, blur_radius);
            gl.Uniform1f(p.u_corner_radius, radius);
            gl.Uniform1f(p.u_squircle_exp, exp);
            gl.BindVertexArray(self.vao);
            gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
        }
    }

    /// Draw `src` over `dst` with the current program, limited to `region` (top-left output
    /// pixels). `dst` may be smaller than the output.
    unsafe fn region_pass(&self, gl: &ffi::Gles2, src: GLuint, dst: &FboTarget, region: Rect) {
        let sx = dst.width as f32 / self.output_w.max(1) as f32;
        let sy = dst.height as f32 / self.output_h.max(1) as f32;
        let x0 = (region.x * sx).floor().max(0.0) as GLint;
        let x1 = ((region.right() * sx).ceil() as GLint).min(dst.width);
        let y0 = ((self.output_h as f32 - region.bottom()) * sy)
            .floor()
            .max(0.0) as GLint;
        let y1 = (((self.output_h as f32 - region.y) * sy).ceil() as GLint).min(dst.height);
        unsafe {
            gl.BindFramebuffer(ffi::FRAMEBUFFER, dst.fbo);
            gl.Viewport(0, 0, dst.width, dst.height);
            gl.Enable(ffi::SCISSOR_TEST);
            gl.Scissor(x0, y0, (x1 - x0).max(0), (y1 - y0).max(0));
            gl.BindTexture(ffi::TEXTURE_2D, src);
            gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
            gl.Disable(ffi::SCISSOR_TEST);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_liquid_glass(
        &self,
        gl: &ffi::Gles2,
        origin: Rect,
        scale: f32,
        shapes: &[EffectShape],
        material: &LayerEffects,
        effective_alpha: f32,
        surface_tex: Option<&ImportedTexture>,
        surface_src_rect: Option<Rect>,
        out_w: i32,
        out_h: i32,
    ) {
        let count = shapes.len().min(MAX_EFFECT_SHAPES);
        if count == 0 {
            return;
        }

        let mut shape_rects = [0.0f32; MAX_EFFECT_SHAPES * 4];
        let mut shape_radii = [0.0f32; MAX_EFFECT_SHAPES * 4];
        let mut shape_feathers = [0.0f32; MAX_EFFECT_SHAPES];

        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;

        for (i, s) in shapes.iter().take(count).enumerate() {
            let wx = origin.x + s.rect.x * scale;
            let wy = origin.y + s.rect.y * scale;
            let ww = s.rect.w * scale;
            let wh = s.rect.h * scale;
            shape_rects[i * 4] = wx;
            shape_rects[i * 4 + 1] = wy;
            shape_rects[i * 4 + 2] = wx + ww;
            shape_rects[i * 4 + 3] = wy + wh;
            let max_radius = 0.5 * ww.min(wh).max(0.0);
            for (c, r) in s.radii.iter().enumerate() {
                shape_radii[i * 4 + c] = (r * scale).clamp(0.0, max_radius);
            }
            shape_feathers[i] = s.feather * scale;

            min_x = min_x.min(wx - 2.0);
            min_y = min_y.min(wy - 2.0);
            max_x = max_x.max(wx + ww + 2.0);
            max_y = max_y.max(wy + wh + 2.0);
        }

        let bounds = Rect::new(
            min_x.max(0.0),
            min_y.max(0.0),
            (max_x.min(out_w as f32) - min_x.max(0.0)).max(0.0),
            (max_y.min(out_h as f32) - min_y.max(0.0)).max(0.0),
        );
        if bounds.w <= 0.0 || bounds.h <= 0.0 {
            return;
        }

        let (has_fill_color, fill_rgb) = parse_hex_linear_rgb(&material.fill_color);
        let p = &self.liquid_glass_prog;
        let glass = self.glass_fbos.as_ref().expect("glass_fbos");
        let scene_fbo = self.scene_fbo.as_ref().expect("scene_fbo").fbo;

        // The blur is run at the radius the material asks for, and once more at its full radius for
        // the thick middle of the slab and the reflection. Radii as in SceneFX's
        // `fx_render_pass_add_liquid_glass`.
        let region = bounds.expand(material.backdrop_reach() * scale + 16.0);
        self.encode_backdrop(gl, region);
        let (want, wide) = if material.liquid_glass {
            let want = material.frost_radius * scale * material.frost;
            (want, (material.frost_radius * scale).max(want * 1.6))
        } else {
            (material.effective_blur_radius() * scale, 0.0)
        };
        let has_frost = !material.liquid_glass || material.frost > 0.001;
        if has_frost {
            self.frost_backdrop(gl, want, &glass.frost, region);
            if wide > 0.0 {
                self.frost_backdrop(gl, wide, &glass.frost_wide, region);
            }
        }

        unsafe {
            gl.BindFramebuffer(ffi::FRAMEBUFFER, scene_fbo);
            gl.Viewport(0, 0, out_w, out_h);
            gl.Enable(ffi::BLEND);
            gl.BlendFunc(ffi::ONE, ffi::ONE_MINUS_SRC_ALPHA);
            gl.UseProgram(p.id);

            gl.Uniform4f(p.u_rect, bounds.x, bounds.y, bounds.w, bounds.h);
            gl.Uniform2f(p.u_output_size, out_w as f32, out_h as f32);

            for (unit, (tex, loc)) in [
                (glass.sharp.tex, p.u_backdrop_tex),
                (glass.frost.tex, p.u_frost_tex),
                (glass.frost_wide.tex, p.u_frost_wide_tex),
            ]
            .into_iter()
            .enumerate()
            {
                gl.ActiveTexture(ffi::TEXTURE0 + unit as GLenum);
                gl.BindTexture(ffi::TEXTURE_2D, tex);
                gl.Uniform1i(loc, unit as GLint);
            }
            gl.Uniform1i(p.u_plain_blur, i32::from(!material.liquid_glass));
            gl.Uniform1i(p.u_has_frost, i32::from(has_frost));
            gl.Uniform1f(p.u_frost_reach, want.min(1.0));

            if let Some(stex) = surface_tex {
                gl.ActiveTexture(ffi::TEXTURE3);
                gl.BindTexture(ffi::TEXTURE_2D, stex.texture.tex_id());
                gl.Uniform1i(p.u_surface_tex, 3);
                let [u0, v0, du, dv] = stex.source_uv(surface_src_rect);
                gl.Uniform4f(p.u_surface_src_uv, u0, v0, du, dv);
                gl.Uniform1i(p.u_has_surface_tex, 1);
                gl.Uniform1i(
                    p.u_surface_y_inverted,
                    i32::from(stex.texture.is_y_inverted()),
                );
                gl.Uniform4f(p.u_surface_rect, origin.x, origin.y, origin.w, origin.h);
            } else {
                // Samplers of one unit must not differ in use: park it on a bound texture.
                gl.Uniform1i(p.u_surface_tex, 0);
                gl.Uniform1i(p.u_has_surface_tex, 0);
                gl.Uniform1i(p.u_surface_y_inverted, 0);
                gl.Uniform4f(p.u_surface_rect, origin.x, origin.y, origin.w, origin.h);
            }

            gl.Uniform1i(p.u_shape_count, count as GLint);
            gl.Uniform4fv(p.u_shape_rects, count as GLsizei, shape_rects.as_ptr());
            gl.Uniform4fv(p.u_shape_radii, count as GLsizei, shape_radii.as_ptr());
            gl.Uniform1fv(
                p.u_shape_feathers,
                count as GLsizei,
                shape_feathers.as_ptr(),
            );

            let surface_kind = match material.surface {
                GlassSurfaceKind::ConvexSquircle => 0,
                GlassSurfaceKind::Droplet => 1,
            };
            gl.Uniform1i(p.u_surface_kind, surface_kind);
            gl.Uniform1f(p.u_refraction, material.refraction);
            gl.Uniform1f(p.u_dispersion, material.dispersion);
            gl.Uniform1i(p.u_samples, material.samples as GLint);
            gl.Uniform1f(p.u_reflection, material.reflection);
            gl.Uniform1f(p.u_reflect_blur, material.reflect_blur);
            gl.Uniform1f(p.u_lensing, material.lensing);
            gl.Uniform1f(p.u_frost, material.frost);
            gl.Uniform1f(p.u_absorb, material.absorb);
            gl.Uniform1f(p.u_photochromic, material.photochromic);
            gl.Uniform1f(p.u_specular, material.specular);
            gl.Uniform1f(p.u_shine, material.shine);
            gl.Uniform1f(p.u_contact_angle, material.contact_angle);
            gl.Uniform1f(p.u_tail, material.tail);
            gl.Uniform1f(p.u_tail_length, material.tail_length);
            gl.Uniform1f(p.u_bezel, material.bezel * scale);
            gl.Uniform1f(p.u_thickness, material.thickness * scale);
            gl.Uniform1f(p.u_mask_threshold, material.mask_threshold);
            gl.Uniform3f(p.u_fill_color, fill_rgb[0], fill_rgb[1], fill_rgb[2]);
            gl.Uniform1f(p.u_fill_alpha, material.fill_alpha);
            gl.Uniform1i(p.u_has_fill_color, i32::from(has_fill_color));
            gl.Uniform1f(p.u_effective_alpha, effective_alpha);

            gl.BindVertexArray(self.vao);
            gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
        }
    }
}

impl FboTarget {
    fn destroy(self, gl: &ffi::Gles2) {
        unsafe {
            gl.DeleteFramebuffers(1, &self.fbo);
            gl.DeleteTextures(1, &self.tex);
        }
    }
}

fn create_fbo(
    gl: &ffi::Gles2,
    width: i32,
    height: i32,
    prefer_f16: bool,
) -> Result<FboTarget, RenderError> {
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

fn build_crossfade_program(gl: &ffi::Gles2, id: GLuint) -> CrossfadeProgram {
    CrossfadeProgram {
        id,
        u_rect: uniform_loc(gl, id, "u_rect"),
        u_output_size: uniform_loc(gl, id, "u_output_size"),
        u_tex_old: uniform_loc(gl, id, "u_tex_old"),
        u_old_src_uv: uniform_loc(gl, id, "u_old_src_uv"),
        u_old_y_inverted: uniform_loc(gl, id, "u_old_y_inverted"),
        u_old_opaque: uniform_loc(gl, id, "u_old_opaque"),
        u_old_size_px: uniform_loc(gl, id, "u_old_size_px"),
        u_tex_new: uniform_loc(gl, id, "u_tex_new"),
        u_new_src_uv: uniform_loc(gl, id, "u_new_src_uv"),
        u_new_y_inverted: uniform_loc(gl, id, "u_new_y_inverted"),
        u_new_opaque: uniform_loc(gl, id, "u_new_opaque"),
        u_new_size_px: uniform_loc(gl, id, "u_new_size_px"),
        u_blend: uniform_loc(gl, id, "u_blend"),
        u_scale_both: uniform_loc(gl, id, "u_scale_both"),
        u_edge_fill_color: uniform_loc(gl, id, "u_edge_fill_color"),
        u_edge_fill_alpha: uniform_loc(gl, id, "u_edge_fill_alpha"),
        u_srgb_blend: uniform_loc(gl, id, "u_srgb_blend"),
        u_rect_size: uniform_loc(gl, id, "u_rect_size"),
        u_corner_radius: uniform_loc(gl, id, "u_corner_radius"),
        u_squircle_exp: uniform_loc(gl, id, "u_squircle_exp"),
        u_opacity: uniform_loc(gl, id, "u_opacity"),
    }
}

fn build_surface_tex_program(gl: &ffi::Gles2, id: GLuint) -> SurfaceTexProgram {
    SurfaceTexProgram {
        id,
        u_rect: uniform_loc(gl, id, "u_rect"),
        u_output_size: uniform_loc(gl, id, "u_output_size"),
        u_tex: uniform_loc(gl, id, "u_tex"),
        u_src_uv: uniform_loc(gl, id, "u_src_uv"),
        u_y_inverted: uniform_loc(gl, id, "u_y_inverted"),
        u_opaque: uniform_loc(gl, id, "u_opaque"),
        u_srgb_blend: uniform_loc(gl, id, "u_srgb_blend"),
        u_rect_size: uniform_loc(gl, id, "u_rect_size"),
        u_corner_radius: uniform_loc(gl, id, "u_corner_radius"),
        u_squircle_exp: uniform_loc(gl, id, "u_squircle_exp"),
        u_opacity: uniform_loc(gl, id, "u_opacity"),
        u_fill_key: uniform_loc(gl, id, "u_fill_key"),
        u_fill_key_tolerance: uniform_loc(gl, id, "u_fill_key_tolerance"),
        u_fill_key_ramp: uniform_loc(gl, id, "u_fill_key_ramp"),
    }
}

fn compile_shader(gl: &ffi::Gles2, stage: GLenum, src: &str) -> Result<GLuint, RenderError> {
    let c_src = CString::new(src).map_err(|_| RenderError::Backend("nul in shader".into()))?;
    unsafe {
        let shader = gl.CreateShader(stage);
        let ptr = c_src.as_ptr();
        gl.ShaderSource(shader, 1, &ptr, ptr::null());
        gl.CompileShader(shader);
        let mut ok: GLint = 0;
        gl.GetShaderiv(shader, ffi::COMPILE_STATUS, &mut ok);
        if ok == 0 {
            let mut len: GLint = 0;
            gl.GetShaderiv(shader, ffi::INFO_LOG_LENGTH, &mut len);
            let mut buf = vec![0u8; (len.max(1)) as usize];
            gl.GetShaderInfoLog(shader, len, ptr::null_mut(), buf.as_mut_ptr().cast());
            gl.DeleteShader(shader);
            let log = String::from_utf8_lossy(&buf);
            return Err(RenderError::Backend(format!(
                "GLSL compile failed: {}",
                log.trim_end_matches('\0')
            )));
        }
        Ok(shader)
    }
}

fn link_program(gl: &ffi::Gles2, vert_src: &str, frag_src: &str) -> Result<GLuint, RenderError> {
    let vs = compile_shader(gl, ffi::VERTEX_SHADER, vert_src)?;
    let fs = match compile_shader(gl, ffi::FRAGMENT_SHADER, frag_src) {
        Ok(s) => s,
        Err(err) => {
            unsafe { gl.DeleteShader(vs) };
            return Err(err);
        }
    };
    unsafe {
        let prog = gl.CreateProgram();
        gl.AttachShader(prog, vs);
        gl.AttachShader(prog, fs);
        gl.LinkProgram(prog);
        gl.DeleteShader(vs);
        gl.DeleteShader(fs);
        let mut ok: GLint = 0;
        gl.GetProgramiv(prog, ffi::LINK_STATUS, &mut ok);
        if ok == 0 {
            let mut len: GLint = 0;
            gl.GetProgramiv(prog, ffi::INFO_LOG_LENGTH, &mut len);
            let mut buf = vec![0u8; (len.max(1)) as usize];
            gl.GetProgramInfoLog(prog, len, ptr::null_mut(), buf.as_mut_ptr().cast());
            gl.DeleteProgram(prog);
            let log = String::from_utf8_lossy(&buf);
            return Err(RenderError::Backend(format!(
                "GLSL link failed: {}",
                log.trim_end_matches('\0')
            )));
        }
        Ok(prog)
    }
}

fn uniform_loc(gl: &ffi::Gles2, prog: GLuint, name: &str) -> GLint {
    let cname = CString::new(name).expect("valid uniform name");
    unsafe { gl.GetUniformLocation(prog, cname.as_ptr()) }
}

fn parse_hex_linear_rgb(spec: &str) -> (bool, [f32; 3]) {
    let Some([r, g, b]) = parse_hex_rgb(spec.trim()) else {
        return (false, [0.0; 3]);
    };
    let lin = Srgba::from_u8(r, g, b, 255).to_linear();
    (true, [lin.r, lin.g, lin.b])
}

struct SavedGlState {
    framebuffer: GLint,
    program: GLint,
    vao: GLint,
    active_tex: GLint,
    viewport: [GLint; 4],
    blend_enabled: bool,
    scissor_enabled: bool,
    blend_src_rgb: GLint,
    blend_dst_rgb: GLint,
    blend_src_alpha: GLint,
    blend_dst_alpha: GLint,
}

impl SavedGlState {
    unsafe fn capture(gl: &ffi::Gles2) -> Self {
        let mut framebuffer = 0;
        let mut program = 0;
        let mut vao = 0;
        let mut active_tex = 0;
        let mut viewport = [0; 4];
        let mut blend_src_rgb = 0;
        let mut blend_dst_rgb = 0;
        let mut blend_src_alpha = 0;
        let mut blend_dst_alpha = 0;
        unsafe {
            gl.GetIntegerv(ffi::FRAMEBUFFER_BINDING, &mut framebuffer);
            gl.GetIntegerv(ffi::CURRENT_PROGRAM, &mut program);
            gl.GetIntegerv(ffi::VERTEX_ARRAY_BINDING, &mut vao);
            gl.GetIntegerv(ffi::ACTIVE_TEXTURE, &mut active_tex);
            gl.GetIntegerv(ffi::VIEWPORT, viewport.as_mut_ptr());
            gl.GetIntegerv(ffi::BLEND_SRC_RGB, &mut blend_src_rgb);
            gl.GetIntegerv(ffi::BLEND_DST_RGB, &mut blend_dst_rgb);
            gl.GetIntegerv(ffi::BLEND_SRC_ALPHA, &mut blend_src_alpha);
            gl.GetIntegerv(ffi::BLEND_DST_ALPHA, &mut blend_dst_alpha);
            let blend_enabled = gl.IsEnabled(ffi::BLEND) != 0;
            let scissor_enabled = gl.IsEnabled(ffi::SCISSOR_TEST) != 0;
            Self {
                framebuffer,
                program,
                vao,
                active_tex,
                viewport,
                blend_enabled,
                scissor_enabled,
                blend_src_rgb,
                blend_dst_rgb,
                blend_src_alpha,
                blend_dst_alpha,
            }
        }
    }

    unsafe fn restore(&self, gl: &ffi::Gles2) {
        unsafe {
            gl.BindFramebuffer(ffi::FRAMEBUFFER, self.framebuffer as GLuint);
            gl.Viewport(
                self.viewport[0],
                self.viewport[1],
                self.viewport[2],
                self.viewport[3],
            );
            gl.UseProgram(self.program as GLuint);
            gl.BindVertexArray(self.vao as GLuint);
            gl.ActiveTexture(self.active_tex as GLenum);
            if self.blend_enabled {
                gl.Enable(ffi::BLEND);
            } else {
                gl.Disable(ffi::BLEND);
            }
            if self.scissor_enabled {
                gl.Enable(ffi::SCISSOR_TEST);
            } else {
                gl.Disable(ffi::SCISSOR_TEST);
            }
            gl.BlendFuncSeparate(
                self.blend_src_rgb as GLenum,
                self.blend_dst_rgb as GLenum,
                self.blend_src_alpha as GLenum,
                self.blend_dst_alpha as GLenum,
            );
        }
    }
}
