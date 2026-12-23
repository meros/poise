//! Stage 1 GLES3 linear-light `F16` compositor backend built on Smithay's `GlesRenderer`.
//!
//! Pipeline per frame:
//! 1. Per-output keyed FBO pools (`OutputPoolKey`) with persistent linear `RGBA16F` scene FBOs,
//!    Dual-Kawase blur pyramids, per-output `XrayBlurCache`, and swapchain buffer-age damage history.
//! 2. Pre-passes:
//!    - `PassKind::MipmapDownscale`: linear `F16` separable Lanczos-2 downscale pyramid for
//!      alias-free Overview, Peek, and PiP clone thumbnails.
//!    - `PassKind::OffscreenGroup`: renders multi-subsurface window content into a pooled linear
//!      `F16` FBO and composites once through the group's $C^2$ squircle clip.
//! 3. Partial-damage `GL_SCISSOR_TEST` rendering of `MainComposite` ops with `mat4 u_transform`,
//!    `wp-color-management-v1` `SurfaceColorTransform` decoding, batched `cosmic-text`/`swash`
//!    HiDPI typography (1 draw call per text run), `TEXTURE_2D` + `TEXTURE_EXTERNAL_OES` Liquid
//!    Glass, and extensible `PassKind::CustomPass` fragment shader hooks.
//! 4. Present linear `F16` scene to the output `GlesTarget` via `OutputColorTransform` (3×3 gamut
//!    matrix, BT.2408 tone-mapping, target OETF) and IGN triangular dithering, scissored by
//!    buffer-age damage history.

mod memory;
mod pool;
mod programs;
mod state_cache;
mod wallpaper;

use std::collections::HashMap;
use std::ptr;
use std::time::{Duration, Instant};

use poise_math::{
    ColorDescription, ColorPrimaries, LinearRgba, Mat3, Mat4, OutputColorTransform, Rect,
    RenderingIntent, Squircle, Srgba, SurfaceColorTransform, TransferFunction,
    gamut_conversion_matrix,
};
use poise_scene::{EffectShape, MAX_EFFECT_SHAPES};
use poise_types::{FontFamily, GlassSurfaceKind, LayerEffects, TextFont, Wallpaper, WindowBlur};
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::gles::ffi::types::{GLenum, GLint, GLsizei, GLuint};
use smithay::backend::renderer::gles::{GlesRenderer, GlesTarget, GlesTexture, ffi};
use smithay::backend::renderer::sync::SyncPoint;
use smithay::backend::renderer::{Frame, ImportMem, Renderer, Texture};
use smithay::utils::{Physical, Size, Transform};
use tracing::{debug, info, warn};

pub use self::memory::{ClientTextureMemory, GpuMemory};
use self::pool::{
    FboTarget, MAX_KAWASE_LEVELS, MAX_MIPMAP_CACHES, MAX_OUTPUT_POOLS, MIPMAP_BUDGET_BYTES,
    MIPMAP_IN_USE, MipmapPyramid, OutputFboPool, POOL_RELEASE_AFTER, RELEASE_AFTER, XrayKey,
    create_fbo, damage_covers_full_output, idle_since, physical_damage_rects, rect_to_gl_scissor,
};
pub use self::pool::{OutputPoolKey, TargetFormat, scene_format_for, target_allocations};
use self::programs::{
    BackdropBlurProgram, CompiledCustomProgram, CrossfadeProgram, EncodeProgram, KawaseProgram,
    LanczosProgram, LiquidGlassProgram, PresentProgram, SavedGlState, ShadowProgram, SolidProgram,
    SurfaceTexProgram, TextProgram, build_crossfade_program, build_liquid_glass_program,
    build_solid_program, build_surface_tex_program, hash_str, link_program, parse_hex_linear_rgb,
    uniform_loc,
};
use self::state_cache::{CachedGl, GlStateCache};
use self::wallpaper::{LoadedWallpaper, WallpaperJob};
pub use self::wallpaper::{WallpaperWaker, prefetch_wallpaper};
use crate::backend::{ActiveRendererKind, FrameStats, RenderError};
use crate::edge_fill::{EDGE_SAMPLE, edge_fill_texel, sampled_edge_color};
use crate::font::GlyphAtlas;
use crate::graph::{
    CursorPlanePlan, CustomPassSpec, CustomUniformValue, DrawOp, PassId, PassKind, RenderGraph,
};
pub use crate::offscreen::OffscreenGlesRenderer;
use crate::shaders::{
    BACKDROP_BLUR_FRAG_SHADER, COPY_LINEAR_FRAG_SHADER, CROSSFADE_2D_2D_FRAG_SHADER,
    CROSSFADE_2D_EXT_FRAG_SHADER, CROSSFADE_EXT_2D_FRAG_SHADER, CROSSFADE_EXT_EXT_FRAG_SHADER,
    CROSSFADE_FETCH_FRAG_SHADERS, CROSSFADE_FETCH_NC_FRAG_SHADERS, ENCODE_SRGB_FRAG_SHADER,
    FULLSCREEN_VERT_SHADER, KAWASE_DOWN_FRAG_SHADER, KAWASE_UP_FRAG_SHADER,
    LANCZOS2_DOWNSCALE_FRAG_SHADER, LIQUID_GLASS_EXT_FRAG_SHADER, LIQUID_GLASS_FRAG_SHADER,
    QUAD_VERT_SHADER, SOLID_FETCH_FRAG_SHADER, SOLID_FETCH_NC_FRAG_SHADER,
    SOLID_SQUIRCLE_FRAG_SHADER, SURFACE_TEX_2D_FETCH_FRAG_SHADER,
    SURFACE_TEX_2D_FETCH_NC_FRAG_SHADER, SURFACE_TEX_2D_FRAG_SHADER,
    SURFACE_TEX_EXT_FETCH_FRAG_SHADER, SURFACE_TEX_EXT_FETCH_NC_FRAG_SHADER,
    SURFACE_TEX_EXT_FRAG_SHADER, TEXT_BATCH_VERT_SHADER, TEXT_GLYPH_FRAG_SHADER,
    TONEMAP_PRESENT_FRAG_SHADER, WINDOW_SHADOW_FRAG_SHADER,
};

/// Imported GPU texture with target-type metadata (2D vs DMA-BUF `TEXTURE_EXTERNAL_OES`).
#[derive(Debug, Clone)]
pub struct ImportedTexture {
    pub texture: GlesTexture,
    pub is_external: bool,
    pub opaque: bool,
    /// Imported from a client's DMA-BUF (shared memory), not uploaded by Poise.
    pub imported: bool,
}

impl ImportedTexture {
    #[must_use]
    pub fn from_2d(texture: GlesTexture, opaque: bool) -> Self {
        Self {
            texture,
            is_external: false,
            opaque,
            imported: false,
        }
    }

    #[must_use]
    pub fn from_dmabuf(texture: GlesTexture, is_external: bool, opaque: bool) -> Self {
        Self {
            texture,
            is_external,
            opaque,
            imported: true,
        }
    }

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
            imported: false,
        }
    }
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

/// Make Mesa give freed buffers back to the kernel. It keeps them for a second to use them again,
/// and only looks at them when another buffer is freed (a real one, not a piece of a shared slab,
/// so the texture here is not tiny). Nothing is submitted to the GPU, so this
/// does not bring back memory that was pushed out.
///
/// # Safety
///
/// The context of `gl` must be current on this thread.
pub unsafe fn trim_freed_buffers(gl: &ffi::Gles2) {
    let mut tex = 0;
    // SAFETY: the caller keeps the context current.
    unsafe {
        gl.GenTextures(1, &mut tex);
        gl.BindTexture(ffi::TEXTURE_2D, tex);
        gl.TexImage2D(
            ffi::TEXTURE_2D,
            0,
            ffi::RGBA8 as GLint,
            1024,
            1024,
            0,
            ffi::RGBA,
            ffi::UNSIGNED_BYTE,
            ptr::null(),
        );
        gl.BindTexture(ffi::TEXTURE_2D, 0);
        gl.DeleteTextures(1, &tex);
    }
}

/// `glFramebufferFetchBarrierEXT`.
type FetchBarrierFn = unsafe extern "system" fn();

/// Surface programs with framebuffer fetch (`GL_EXT_shader_framebuffer_fetch` or its
/// `_non_coherent` form): a translucent pixel of an sRGB client is blended in sRGB against the
/// destination it reads, as SwayFX and every gamma-space compositor blend it. The linear scene
/// buffer cannot do that with fixed-function blending (a white menu fading in over a white page
/// turned grey halfway). Off with `POISE_GLES_NO_FETCH=1`.
struct SurfaceFetch {
    tex_2d: SurfaceTexProgram,
    tex_ext: Option<SurfaceTexProgram>,
    /// A window's outline fading with the window.
    solid: Option<SolidProgram>,
    /// Resize crossfades, `[2D/2D, EXT/EXT, 2D/EXT, EXT/2D]` as in `draw_crossfade_surface`.
    crossfade: [Option<CrossfadeProgram>; 4],
    /// Set for the non-coherent extension: called before each draw, so it reads what the
    /// draws before it wrote.
    barrier: Option<FetchBarrierFn>,
}

impl SurfaceFetch {
    fn init(gl: &CachedGl<'_>, external: bool) -> Option<Self> {
        if std::env::var_os("POISE_GLES_NO_FETCH").is_some_and(|v| v != "0") {
            return None;
        }
        let extensions = unsafe {
            let ptr = gl.GetString(ffi::EXTENSIONS);
            if ptr.is_null() {
                return None;
            }
            std::ffi::CStr::from_ptr(ptr.cast())
                .to_string_lossy()
                .into_owned()
        };
        let has = |name: &str| extensions.split_ascii_whitespace().any(|e| e == name);
        let (frag_2d, frag_ext, frag_solid, frag_crossfade, barrier) =
            if has("GL_EXT_shader_framebuffer_fetch") {
                (
                    SURFACE_TEX_2D_FETCH_FRAG_SHADER,
                    SURFACE_TEX_EXT_FETCH_FRAG_SHADER,
                    SOLID_FETCH_FRAG_SHADER,
                    CROSSFADE_FETCH_FRAG_SHADERS,
                    None,
                )
            } else if has("GL_EXT_shader_framebuffer_fetch_non_coherent") {
                let ptr = unsafe {
                    smithay::backend::egl::get_proc_address("glFramebufferFetchBarrierEXT")
                };
                if ptr.is_null() {
                    return None;
                }
                // SAFETY: the driver exports this entry point with this signature.
                let barrier: FetchBarrierFn = unsafe { std::mem::transmute(ptr) };
                (
                    SURFACE_TEX_2D_FETCH_NC_FRAG_SHADER,
                    SURFACE_TEX_EXT_FETCH_NC_FRAG_SHADER,
                    SOLID_FETCH_NC_FRAG_SHADER,
                    CROSSFADE_FETCH_NC_FRAG_SHADERS,
                    Some(barrier),
                )
            } else {
                return None;
            };
        let tex_2d = match link_program(gl, QUAD_VERT_SHADER, frag_2d) {
            Ok(id) => build_surface_tex_program(gl, id),
            Err(err) => {
                warn!("framebuffer-fetch surface shader failed ({err}); blending approximately");
                return None;
            }
        };
        let tex_ext = external
            .then(|| link_program(gl, QUAD_VERT_SHADER, frag_ext).ok())
            .flatten()
            .map(|id| build_surface_tex_program(gl, id));
        let solid = match link_program(gl, QUAD_VERT_SHADER, frag_solid) {
            Ok(id) => Some(build_solid_program(gl, id)),
            Err(err) => {
                warn!("framebuffer-fetch outline shader failed ({err}); blending approximately");
                None
            }
        };
        let crossfade = std::array::from_fn(|i| {
            // Index 0 samples two 2D textures; the rest need external textures.
            (i == 0 || external)
                .then(|| link_program(gl, QUAD_VERT_SHADER, frag_crossfade[i]).ok())
                .flatten()
                .map(|id| build_crossfade_program(gl, id))
        });
        debug!(
            coherent = barrier.is_none(),
            "surfaces blend translucent sRGB pixels exactly (framebuffer fetch)"
        );
        Some(Self {
            tex_2d,
            tex_ext,
            solid,
            crossfade,
            barrier,
        })
    }
}

struct GlesPipeline {
    vao: GLuint,
    _vbo: GLuint,
    text_vao: GLuint,
    text_vbo: GLuint,
    text_verts: Vec<f32>,

    solid_prog: SolidProgram,
    tex_2d_prog: SurfaceTexProgram,
    tex_ext_prog: Option<SurfaceTexProgram>,
    /// Surface programs that blend translucent sRGB pixels exactly, when the driver can fetch.
    surface_fetch: Option<SurfaceFetch>,
    crossfade_2d_2d_prog: CrossfadeProgram,
    crossfade_ext_ext_prog: Option<CrossfadeProgram>,
    crossfade_2d_ext_prog: Option<CrossfadeProgram>,
    crossfade_ext_2d_prog: Option<CrossfadeProgram>,
    lanczos_prog: LanczosProgram,
    kawase_down_prog: KawaseProgram,
    kawase_up_prog: KawaseProgram,
    backdrop_blur_prog: BackdropBlurProgram,
    shadow_prog: ShadowProgram,
    liquid_glass_prog: LiquidGlassProgram,
    liquid_glass_ext_prog: Option<LiquidGlassProgram>,
    encode_prog: EncodeProgram,
    copy_linear_prog: EncodeProgram,
    text_prog: TextProgram,
    present_prog: PresentProgram,

    glyph_atlas: GlyphAtlas,
    font_atlas_tex: GLuint,

    /// Per-output FBO pools keyed by `(origin, width, height, format)`.
    output_pools: HashMap<OutputPoolKey, OutputFboPool>,
    /// Reusable linear `F16` FBO slots for `PassKind::OffscreenGroup` within a frame.
    offscreen_group_fbos: Vec<FboTarget>,
    /// When a frame last used each slot of `offscreen_group_fbos`.
    offscreen_group_used: Vec<Instant>,
    /// Cached Lanczos-2 downscale mipmap pyramids keyed by `BufferHandle::id`.
    mipmap_cache: HashMap<u64, MipmapPyramid>,
    /// Compiled custom fragment shaders keyed by `effect_id`.
    custom_programs: HashMap<String, CompiledCustomProgram>,

    /// Tiny 32x32 scratch FBO for one-shot DMA-BUF edge-color sampling on grow animations.
    edge_sample_fbo: Option<FboTarget>,
    /// Cached dominant linear edge color per `BufferHandle::id` for DMA-BUF grow animations.
    edge_color_cache: HashMap<u64, LinearRgba>,

    /// The format of new scene, group and blur targets (`GlesRenderBackend::set_scene_format`).
    scene_format: TargetFormat,
    /// The time of the frame being drawn.
    now: Instant,
    frame_seq: u64,
    pool_allocations: u64,
    xray_cache_hits: u64,
    xray_cache_misses: u64,
}

/// Floats per batched text vertex: position, atlas UV, colour-glyph flag.
const TEXT_VERTEX_FLOATS: usize = 5;

/// Stateful Stage 1 GLES3 backend executing compiled `RenderGraph`s with per-output linear `F16`
/// FBO pools, partial-damage `GL_SCISSOR_TEST` + buffer-age history, Lanczos-2 mipmap pyramids,
/// true `OffscreenGroup` clips, batched `cosmic-text` HiDPI typography, full `wp-color-management-v1`,
/// `mat4 u_transform`, Dual-Kawase blur, Liquid Glass (2D + DMA-BUF OES), and `CustomPass` hooks.
#[derive(Default)]
pub struct GlesRenderBackend {
    pipeline: Option<GlesPipeline>,
    wallpaper: Option<Wallpaper>,
    wallpaper_texture: Option<ImportedTexture>,
    /// The wallpaper picture's own size and the size it was uploaded at.
    wallpaper_size: Option<WallpaperSize>,
    /// A picture being decoded and sized on its own thread (`ensure_wallpaper_in_background`).
    wallpaper_job: Option<WallpaperJob>,
    /// Called when that picture is ready (`set_wallpaper_waker`).
    wallpaper_waker: Option<WallpaperWaker>,
    /// Registered custom GLSL ES 3.00 fragment shaders keyed by `effect_id`.
    custom_shaders: HashMap<String, String>,
    /// Pending output eviction threshold (`None` = default 600 frames).
    pending_evict_idle_frames: Option<u64>,
    /// The GL state this backend set last (`state_cache.rs`); made again with the pipeline.
    gl_cache: std::rc::Rc<GlStateCache>,
    scene_format: TargetFormat,
    /// Blurred copies at half resolution (`set_half_frost`).
    half_frost: bool,
    /// The time frames and trims see (`set_fixed_time`); `None` is the wall clock.
    fixed_now: Option<Instant>,
}

impl GlesRenderBackend {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Turns the GL state cache (`gles/state_cache.rs`) off or on again, for pixel tests that
    /// compare a cached frame with an uncached one. It is on by default.
    pub fn set_gl_state_cache(&mut self, on: bool) {
        self.gl_cache.set_enabled(on);
    }

    /// The storage of the linear scene targets of SDR outputs made from now on; HDR outputs
    /// always use `Rgba16F` (`scene_format_for`). Pools of another format are left to the idle
    /// eviction. The default is `Rgba16F`.
    pub fn set_scene_format(&mut self, format: TargetFormat) {
        self.scene_format = format;
    }

    /// Fix the time that frames and trims see, so tests that judge what is idle or in use do
    /// not depend on how fast the machine is; `None` goes back to the wall clock.
    pub fn set_fixed_time(&mut self, now: Option<Instant>) {
        self.fixed_now = now;
    }

    /// Make the blurred backdrop copies (frost) at half the output's width and height. Off by
    /// default.
    pub fn set_half_frost(&mut self, on: bool) {
        self.half_frost = on;
    }

    /// GL calls the state cache skipped since this backend was made.
    #[must_use]
    pub fn gl_calls_skipped(&self) -> u64 {
        self.gl_cache.skipped()
    }

    /// Register or replace an extensible GLSL ES 3.00 fragment shader for `PassKind::CustomPass`.
    ///
    /// The vertex shader is [`QUAD_VERT_SHADER`] providing `in vec2 v_uv`, `in vec2 v_local_px`,
    /// `in vec2 v_screen_uv`. When `CustomPassSpec::reads_scene` is `true`, `uniform sampler2D u_scene_tex`
    /// is bound on texture unit `0` with a snapshot of the linear `F16` scene FBO.
    pub fn register_custom_fragment_shader(
        &mut self,
        effect_id: impl Into<String>,
        frag_glsl: impl Into<String>,
    ) {
        self.custom_shaders
            .insert(effect_id.into(), frag_glsl.into());
    }

    /// Unregister a previously registered custom fragment shader.
    pub fn unregister_custom_shader(&mut self, effect_id: &str) -> bool {
        self.custom_shaders.remove(effect_id).is_some()
    }

    #[must_use]
    pub fn has_custom_shader(&self, effect_id: &str) -> bool {
        self.custom_shaders.contains_key(effect_id)
    }

    /// Number of active per-output FBO pools currently cached on the GPU.
    #[must_use]
    pub fn output_pool_count(&self) -> usize {
        self.pipeline.as_ref().map_or(0, |p| p.output_pools.len())
    }

    /// Total number of per-output FBO pool allocations performed (monotonic; stays constant when
    /// alternating across heterogeneous outputs with zero FBO thrashing).
    #[must_use]
    pub fn output_pool_allocations(&self) -> u64 {
        self.pipeline.as_ref().map_or(0, |p| p.pool_allocations)
    }

    /// Diagnostic counters for per-output `XrayBlurCache` hits and misses.
    #[must_use]
    pub fn xray_cache_stats(&self) -> (u64, u64) {
        self.pipeline
            .as_ref()
            .map_or((0, 0), |p| (p.xray_cache_hits, p.xray_cache_misses))
    }

    /// Number of Lanczos-2 mipmap pyramids currently cached on the GPU.
    #[must_use]
    pub fn mipmap_cache_count(&self) -> usize {
        self.pipeline.as_ref().map_or(0, |p| p.mipmap_cache.len())
    }

    /// Schedule eviction of per-output FBO pools that have been idle for more than `max_idle_frames`
    /// frames on the next GL pass (cleanly freeing GL textures/FBOs for unplugged monitors).
    pub fn schedule_output_eviction(&mut self, max_idle_frames: u64) {
        self.pending_evict_idle_frames = Some(max_idle_frames);
    }

    /// Free the GPU targets that no frame has needed for `idle_for`: blur, glass, x-ray, snapshot
    /// and band targets, offscreen group slots and mipmap pyramids. Frames do this themselves
    /// with a 10 s limit; this is for an idle compositor and for tests. Output pools stay.
    pub fn trim(
        &mut self,
        renderer: &mut GlesRenderer,
        idle_for: Duration,
    ) -> Result<(), RenderError> {
        let cache = self.gl_cache.clone();
        let now = self.fixed_now.unwrap_or_else(Instant::now);
        let Some(pipe) = self.pipeline.as_mut() else {
            return Ok(());
        };
        renderer
            .with_context(|gl| {
                pipe.release_idle(&CachedGl::new(gl, &cache), None, now, idle_for);
            })
            .map_err(|e| RenderError::Backend(format!("trim GPU targets: {e}")))
    }

    /// Free the GPU memory that the next frame can make again: effect targets, downscaled copies
    /// and group targets of every output. For a session in the background, where it would only be
    /// pushed out to the swap disk and read back.
    pub fn release_rebuildable(&mut self, renderer: &mut GlesRenderer) -> Result<(), RenderError> {
        let Some(pipe) = self.pipeline.as_mut() else {
            return Ok(());
        };
        renderer
            .with_context(|gl| {
                for (_, pool) in pipe.output_pools.drain() {
                    pool.destroy(gl);
                }
                for fbo in pipe.offscreen_group_fbos.drain(..) {
                    fbo.destroy(gl);
                }
                pipe.offscreen_group_used.clear();
                for (_, pyramid) in pipe.mipmap_cache.drain() {
                    pyramid.destroy(gl);
                }
                // Deleted textures are freed once the GPU is done with them.
                unsafe { gl.Finish() };
            })
            .map_err(|e| RenderError::Backend(format!("releasing effect memory failed: {e}")))
    }

    /// Lazily load and upload the wallpaper: an image (`PNG`/`JPEG`/`WebP`), or a colour as a
    /// single texel. `outputs` are the drawn sizes in pixels of the outputs it fills: a picture
    /// is uploaded only as large as the largest of them samples it (`wallpaper_upload_size`),
    /// and loaded again when a larger output appears. With no outputs it keeps its own size.
    /// Waits until the picture is decoded: for captures and tests, whose frame must show it.
    pub fn ensure_wallpaper(
        &mut self,
        renderer: &mut GlesRenderer,
        wanted: Option<&Wallpaper>,
        outputs: impl Iterator<Item = (u32, u32)> + Clone,
    ) {
        self.update_wallpaper(renderer, wanted, outputs, true);
    }

    /// As `ensure_wallpaper`, for the screen: a picture is decoded and sized on its own
    /// thread, the picture shown so far stays until the new one is ready, and the waker
    /// (`set_wallpaper_waker`) asks for the frame that shows it. With no picture shown yet (the
    /// start of a session, a live switch) this waits, so that no frame shows the clear colour
    /// where a picture belongs; `prefetch_wallpaper` has usually decoded it by then.
    pub fn ensure_wallpaper_in_background(
        &mut self,
        renderer: &mut GlesRenderer,
        wanted: Option<&Wallpaper>,
        outputs: impl Iterator<Item = (u32, u32)> + Clone,
    ) {
        self.update_wallpaper(renderer, wanted, outputs, false);
    }

    /// Called from another thread when a picture `ensure_wallpaper_in_background` waits for
    /// is ready to upload; the caller should then draw a frame.
    pub fn set_wallpaper_waker(&mut self, waker: WallpaperWaker) {
        self.wallpaper_waker = Some(waker);
    }

    /// Whether a wallpaper picture is being decoded or sized.
    #[must_use]
    pub fn wallpaper_loading(&self) -> bool {
        self.wallpaper_job.is_some()
    }

    fn update_wallpaper(
        &mut self,
        renderer: &mut GlesRenderer,
        wanted: Option<&Wallpaper>,
        outputs: impl Iterator<Item = (u32, u32)> + Clone,
        wait: bool,
    ) {
        // A job for a picture no longer wanted is dropped; its thread ends by itself.
        if self
            .wallpaper_job
            .as_ref()
            .is_some_and(|job| !matches!(wanted, Some(Wallpaper::Image(path)) if *path == job.path))
        {
            self.wallpaper_job = None;
        }
        if self.wallpaper_job.is_none() && self.wallpaper.as_ref() == wanted {
            // The same picture: only an output larger than it was sized for loads it again.
            let Some(size) = self.wallpaper_size else {
                return;
            };
            let need = wallpaper_upload_size(size.native, outputs.clone());
            if size.uploaded == size.native
                || (need.0 <= size.uploaded.0 && need.1 <= size.uploaded.1)
            {
                return;
            }
        }
        let path = match wanted {
            None => {
                self.show_wallpaper(None, None, None);
                return;
            }
            Some(Wallpaper::Color([r, g, b])) => {
                let texel = [*r, *g, *b, 255];
                let tex = renderer
                    .import_memory(&texel, Fourcc::Abgr8888, Size::from((1, 1)), false)
                    .map_err(|err| warn!("failed to upload wallpaper texture: {err}"))
                    .ok();
                let size = WallpaperSize {
                    native: (1, 1),
                    uploaded: (1, 1),
                };
                self.show_wallpaper(wanted, tex, Some(size));
                return;
            }
            Some(Wallpaper::Image(path)) => path,
        };
        let job = self.wallpaper_job.get_or_insert_with(|| {
            WallpaperJob::start(path, outputs.collect(), self.wallpaper_waker.clone())
        });
        let done = if wait || self.wallpaper_texture.is_none() {
            Some(job.wait())
        } else {
            job.poll()
        };
        // Not ready: the picture shown so far stays.
        let Some(done) = done else {
            return;
        };
        let started = job.started;
        self.wallpaper_job = None;
        match done {
            Ok(loaded) => self.upload_wallpaper(renderer, wanted, path, loaded, started),
            Err(err) => {
                warn!("failed to load wallpaper {}: {err}", path.display());
                self.show_wallpaper(wanted, None, None);
            }
        }
    }

    fn upload_wallpaper(
        &mut self,
        renderer: &mut GlesRenderer,
        wanted: Option<&Wallpaper>,
        path: &std::path::Path,
        loaded: LoadedWallpaper,
        started: Instant,
    ) {
        let uploading = Instant::now();
        let dims = Size::from((loaded.size.0 as i32, loaded.size.1 as i32));
        let tex = match renderer.import_memory(&loaded.pixels, Fourcc::Abgr8888, dims, false) {
            Ok(tex) => Some(tex),
            Err(err) => {
                warn!("failed to upload wallpaper texture: {err}");
                None
            }
        };
        let size = tex.is_some().then_some(WallpaperSize {
            native: loaded.native,
            uploaded: loaded.size,
        });
        let uploaded = tex.is_some();
        self.show_wallpaper(wanted, tex, size);
        if uploaded {
            info!(
                path = %path.display(),
                native_w = loaded.native.0,
                native_h = loaded.native.1,
                w = loaded.size.0,
                h = loaded.size.1,
                took_ms = started.elapsed().as_millis() as u64,
                decode_wait_ms = loaded.decode_wait.as_millis() as u64,
                resize_ms = loaded.resize.as_millis() as u64,
                upload_ms = uploading.elapsed().as_millis() as u64,
                "wallpaper loaded"
            );
        }
    }

    /// Show `tex` as the wallpaper from the next frame on.
    fn show_wallpaper(
        &mut self,
        wanted: Option<&Wallpaper>,
        tex: Option<GlesTexture>,
        size: Option<WallpaperSize>,
    ) {
        self.wallpaper_job = None;
        self.wallpaper = wanted.cloned();
        self.wallpaper_texture = tex.map(|tex| ImportedTexture::from_2d(tex, true));
        self.wallpaper_size = size;
        if let Some(pipe) = self.pipeline.as_mut() {
            for pool in pipe.output_pools.values_mut() {
                pool.invalidate_scene();
            }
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
            0,
            false,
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
        self.render_output_frame_with_options(
            renderer,
            target,
            graph,
            textures,
            physical_size,
            scale,
            output_transform,
            clear_color,
            software_cursor_texture,
            0,
            false,
        )
    }

    /// Execute `graph` onto `target` with swapchain `buffer_age` damage-history tracking and
    /// 8-bit vs 10-bit quantization dithering selection.
    #[allow(clippy::too_many_arguments)]
    pub fn render_output_frame_with_options(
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
        buffer_age: u8,
        is_10bit_target: bool,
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
            buffer_age,
            is_10bit_target,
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
        self.render_into_frame_with_readback_and_age(renderer, target, graph, textures, 1)
    }

    /// Execute `graph` onto `target` with explicit swapchain `buffer_age` and read back top-down
    /// `RGBA8` pixels directly from GL.
    pub fn render_into_frame_with_readback_and_age(
        &mut self,
        renderer: &mut GlesRenderer,
        target: &mut GlesTarget<'_>,
        graph: &RenderGraph,
        textures: &HashMap<u64, ImportedTexture>,
        buffer_age: u8,
    ) -> Result<(FrameStats, Vec<u8>), RenderError> {
        let scale = graph.kms_plan.scale.clamp(0.25, 8.0);
        let out_w = (graph.output_rect.w * scale).round().max(1.0) as i32;
        let out_h = (graph.output_rect.h * scale).round().max(1.0) as i32;
        let mut rgba = Vec::new();
        let (stats, _sync) = self.render_internal(
            renderer,
            target,
            graph,
            textures,
            Size::from((out_w, out_h)),
            scale,
            Transform::Flipped180,
            DEFAULT_CLEAR_LINEAR,
            None,
            Some(&mut rgba),
            buffer_age,
            false,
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
            0,
            false,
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
        buffer_age: u8,
        is_10bit_target: bool,
    ) -> Result<(FrameStats, SyncPoint), RenderError> {
        let out_w = physical_size.w.max(1);
        let out_h = physical_size.h.max(1);
        let out_size = Size::<i32, Physical>::from((out_w, out_h));
        let scale = scale.clamp(0.25, 8.0);
        // DRM/KMS GBM scanout FBOs (Transform::Normal) scan out memory row 0 at the top of the
        // monitor, whereas winit EGL windows and flipped ReadPixels (Transform::Flipped180) treat
        // GL NDC +1 as top.
        let flip_y_on_present = matches!(output_transform, Transform::Normal);

        let mut lap = Instant::now();
        let mut frame = renderer
            .render(target, out_size, Transform::Normal)
            .map_err(|e| RenderError::Backend(format!("gles render start failed: {e}")))?;
        let start = lap_time(&mut lap);

        let mut stats = FrameStats {
            pass_count: graph.passes.len(),
            direct_scanout: graph.direct_scanout,
            hardware_cursor_plane: graph.kms_plan.uses_hardware_cursor(),
            unique_surface_sources: graph.unique_surface_sources,
            culled_nodes: graph.culled_nodes,
            overlay_planes: graph.kms_plan.overlays.len(),
            hdr_active: graph.output_color.is_hdr(),
            renderer_kind: ActiveRendererKind::Gles,
            ..FrameStats::default()
        };
        stats.cpu.start = start;

        let mut render_res: Result<(), RenderError> = Ok(());
        frame
            .with_context(|gl| {
                let cache = self.gl_cache.clone();
                render_res = self.execute_in_gl(
                    &CachedGl::new(gl, &cache),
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
                    buffer_age,
                    is_10bit_target,
                );
            })
            .map_err(|e| RenderError::Backend(format!("gles with_context failed: {e}")))?;

        lap = Instant::now();
        let sync = frame
            .finish()
            .map_err(|e| RenderError::Backend(format!("gles finish failed: {e}")))?;
        stats.cpu.finish = lap_time(&mut lap);

        render_res?;
        Ok((stats, sync))
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_in_gl(
        &mut self,
        gl: &CachedGl<'_>,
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
        buffer_age: u8,
        is_10bit_target: bool,
    ) -> Result<(), RenderError> {
        let saved = unsafe { SavedGlState::capture(gl) };
        let origin_x = graph.output_rect.x;
        let origin_y = graph.output_rect.y;
        let wallpaper_tex = self.wallpaper_texture.clone();
        let wallpaper_gl_id = wallpaper_tex.as_ref().map(|t| t.texture.tex_id());
        let custom_shaders = &self.custom_shaders;
        let pending_evict = self.pending_evict_idle_frames.take();
        let mut lap = Instant::now();

        let result = (|| -> Result<(), RenderError> {
            if self.pipeline.is_none() {
                // New programs: what the cache knew belonged to the last pipeline's.
                self.gl_cache.forget_all();
                self.pipeline = Some(GlesPipeline::init(gl)?);
            }
            let pipe = self.pipeline.as_mut().expect("pipeline initialized");
            pipe.frame_seq = pipe.frame_seq.saturating_add(1);
            let frame_seq = pipe.frame_seq;

            let scene_format = scene_format_for(&graph.output_color, self.scene_format);
            pipe.scene_format = scene_format;
            let half_frost = self.half_frost;
            let fixed_now = self.fixed_now;
            let pool_key =
                OutputPoolKey::from_output(graph.output_rect, out_w, out_h, scene_format);
            let now = fixed_now.unwrap_or_else(Instant::now);
            pipe.now = now;
            pipe.ensure_output_pool(gl, pool_key, frame_seq, now)?;
            if let Some(max_idle) = pending_evict {
                pipe.evict_stale_pools(gl, pool_key, max_idle);
            }

            let working_prim = graph.output_color.primaries.chromaticities();
            let srgb_to_working =
                gamut_conversion_matrix(&ColorPrimaries::SRGB, &working_prim, true);
            let scene_peak_ref = compute_scene_peak_ref(graph);

            // Lazily allocate glass / xray / snapshot FBOs on the active output pool only when needed.
            let needs_blur = graph.passes.iter().any(|p| {
                matches!(
                    p.kind,
                    PassKind::LiquidGlass { .. } | PassKind::BackdropBlur { .. }
                )
            });
            let needs_wide_frost = graph
                .passes
                .iter()
                .any(|p| matches!(p.kind, PassKind::LiquidGlass { .. }));
            let needs_xray = graph
                .passes
                .iter()
                .any(|p| matches!(p.kind, PassKind::BackdropBlur { xray: true, .. }));
            let has_custom_pass = graph
                .passes
                .iter()
                .any(|p| matches!(p.kind, PassKind::CustomPass(_)));
            let needs_snapshot = graph
                .passes
                .iter()
                .any(|p| matches!(&p.kind, PassKind::CustomPass(spec) if spec.reads_scene));
            {
                let pool = pipe.output_pools.get_mut(&pool_key).expect("pool");
                if needs_blur {
                    pool.ensure_blur_fbos(gl, needs_wide_frost, half_frost, now)?;
                }
                if needs_xray {
                    pool.ensure_xray_fbo(gl, now)?;
                }
                if needs_snapshot {
                    pool.ensure_scene_snapshot_fbo(gl, now)?;
                }
            }
            // After this frame has marked what it needs, so nothing it uses is freed and made
            // again.
            pipe.release_idle(gl, Some(pool_key), now, RELEASE_AFTER);
            stats.cpu.setup = lap_time(&mut lap);

            // ── Pre-passes: Lanczos-2 MipmapDownscale & OffscreenGroup ──
            let mut offscreen_group_slots: HashMap<PassId, usize> = HashMap::new();
            let mut next_group_slot = 0usize;
            for pass in &graph.passes {
                match &pass.kind {
                    PassKind::MipmapDownscale { buffer, .. } => {
                        stats.mipmap_passes += 1;
                        if let Some(tex) = textures.get(&buffer.id)
                            && pipe.ensure_mipmap_pyramid(
                                gl,
                                buffer.id,
                                tex,
                                tex.opaque || buffer.opaque,
                                &ColorDescription::srgb(),
                                &working_prim,
                                RenderingIntent::Perceptual,
                            )
                        {
                            stats.mipmap_builds += 1;
                        }
                    }
                    PassKind::OffscreenGroup { bounds, ops, .. } => {
                        stats.offscreen_group_passes += 1;
                        if !bounds.is_empty() {
                            // Where and how large its composite quad snaps to, so it is drawn
                            // 1:1. Its pixel (0, 0) is that output pixel: the group's contents
                            // snap exactly as they would straight on the output, so a window
                            // looks the same with a subsurface as without (a fractional origin
                            // snapped them differently, and a buffer a pixel wider than its
                            // quad went from squeezed to cropped when Chrome's dropdown came).
                            let (gx, gw) =
                                crate::graph::snap_span(bounds.x - origin_x, bounds.w, scale);
                            let (gy, gh) =
                                crate::graph::snap_span(bounds.y - origin_y, bounds.h, scale);
                            let group_origin_x = origin_x + gx / scale;
                            let group_origin_y = origin_y + gy / scale;
                            let gw = gw.max(1.0) as i32;
                            let gh = gh.max(1.0) as i32;
                            let slot = next_group_slot;
                            next_group_slot += 1;
                            pipe.ensure_offscreen_group_fbo(gl, slot, gw, gh, now)?;
                            let group_fbo_id = pipe.offscreen_group_fbos[slot].fbo;
                            unsafe {
                                gl.Disable(ffi::SCISSOR_TEST);
                                gl.Disable(ffi::DEPTH_TEST);
                                gl.Disable(ffi::CULL_FACE);
                                gl.BindFramebuffer(ffi::FRAMEBUFFER, group_fbo_id);
                                gl.Viewport(0, 0, gw, gh);
                                gl.ClearColor(0.0, 0.0, 0.0, 0.0);
                                gl.Clear(ffi::COLOR_BUFFER_BIT);
                                gl.Enable(ffi::BLEND);
                                gl.BlendFunc(ffi::ONE, ffi::ONE_MINUS_SRC_ALPHA);
                                gl.BindVertexArray(pipe.vao);
                            }
                            for op in ops {
                                pipe.execute_op(
                                    gl,
                                    pool_key,
                                    op,
                                    textures,
                                    &offscreen_group_slots,
                                    group_origin_x,
                                    group_origin_y,
                                    scale,
                                    None,
                                    *bounds,
                                    gw,
                                    gh,
                                    &working_prim,
                                    &srgb_to_working,
                                    None,
                                    None,
                                    stats,
                                );
                            }
                            offscreen_group_slots.insert(pass.id, slot);
                        }
                    }
                    PassKind::DirectScanout { .. }
                    | PassKind::BackdropBlur { .. }
                    | PassKind::LiquidGlass { .. }
                    | PassKind::CustomPass(_)
                    | PassKind::MainComposite { .. } => {}
                }
            }

            stats.cpu.prepasses = lap_time(&mut lap);

            // ── Compute partial-damage scissor rects & check scene validity ──
            let full_phys = Rect::new(0.0, 0.0, out_w as f32, out_h as f32);
            let cur_sw_cursor_rect = match graph.kms_plan.cursor {
                CursorPlanePlan::SoftwareComposite {
                    logical_x,
                    logical_y,
                    width,
                    height,
                    ..
                } => Some(Rect::new(
                    (logical_x - origin_x) * scale,
                    (logical_y - origin_y) * scale,
                    width.max(1) as f32,
                    height.max(1) as f32,
                )),
                CursorPlanePlan::Hidden | CursorPlanePlan::HardwarePlane { .. } => None,
            };

            let mut scene_damage = physical_damage_rects(
                &graph.expanded_damage,
                graph.output_rect,
                scale,
                out_w,
                out_h,
            );
            let mut scene_full = {
                let pool = pipe.output_pools.get(&pool_key).expect("pool");
                let env_changed = !pool.scene_valid
                    || pool.last_clear_color != Some(clear_color)
                    || pool.last_wallpaper_tex != wallpaper_gl_id
                    || pool.last_output_color.as_ref() != Some(&graph.output_color)
                    || pool.last_direct_scanout != graph.direct_scanout
                    || has_custom_pass;
                if let Some(prev_cur) = pool.prev_sw_cursor_rect
                    && let Some(c) = prev_cur.expand(2.0).intersection(full_phys)
                {
                    scene_damage.push(c);
                }
                if let Some(cur) = cur_sw_cursor_rect
                    && let Some(c) = cur.expand(2.0).intersection(full_phys)
                {
                    scene_damage.push(c);
                }
                env_changed || damage_covers_full_output(&scene_damage, out_w, out_h)
            };

            // If an XrayBlur needs to recompute (cache miss), render the full scene so XrayBlur
            // captures the entire unclipped backdrop underneath all windows.
            if !scene_full && needs_xray {
                let xray_would_miss =
                    pipe.xray_would_miss(pool_key, graph, scale, clear_color, wallpaper_gl_id);
                if xray_would_miss {
                    scene_full = true;
                }
            }

            // Pre-sample DMA-BUF dominant edge colors (32x32 scratch FBO) before entering scissor loops.
            for pass in &graph.passes {
                if let PassKind::MainComposite { ops } = &pass.kind {
                    for op in ops {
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
                                pool_key,
                                old_buffer.id,
                                tex_old,
                                *old_src_rect,
                                tex_old.opaque || old_buffer.opaque,
                                out_w,
                                out_h,
                            );
                        }
                    }
                }
            }

            let clear_working =
                srgb_to_working.mul_vec3([clear_color.r, clear_color.g, clear_color.b]);
            let clear_rgb = [
                clear_working[0].max(0.0),
                clear_working[1].max(0.0),
                clear_working[2].max(0.0),
            ];

            let scissor_slices: Vec<Option<Rect>> = if scene_full {
                vec![None]
            } else if scene_damage.is_empty() {
                Vec::new()
            } else {
                stats.partial_damage_active = true;
                scene_damage.iter().copied().map(Some).collect()
            };

            // A blur or glass in a partial frame reads the scene beyond the slice it draws, where
            // the scene still holds the finished last frame (that glass included). Such a slice is
            // drawn grown by the reach of what reads it, so the reads see a fresh backdrop, and the
            // pixels between the slice and the grown rectangle are put back afterwards.
            let backdrop_reads = if scene_full {
                Vec::new()
            } else {
                partial_backdrop_reads(graph, origin_x, origin_y, scale)
            };
            if !backdrop_reads.is_empty() {
                pipe.output_pools
                    .get_mut(&pool_key)
                    .expect("pool")
                    .ensure_band_save_fbo(gl, now)?;
            }

            // Count pass/op stats once per frame (independent of scissor slice count).
            let mut counted_main_ops = false;
            for damage_slice in &scissor_slices {
                let band = damage_slice.and_then(|s| blur_band(s, &backdrop_reads, out_w, out_h));
                let slice = &band.map(|(_, grown)| grown).or(*damage_slice);
                if let Some((_, grown)) = band {
                    pipe.save_band(gl, pool_key, grown);
                    stats.blur_band_slices += 1;
                }
                let scene_fbo_id = pipe.output_pools[&pool_key].scene_fbo.fbo;
                let active_scissor = slice.and_then(|r| rect_to_gl_scissor(r, out_w, out_h, false));
                if slice.is_some() && active_scissor.is_none() {
                    continue;
                }

                unsafe {
                    gl.Disable(ffi::DEPTH_TEST);
                    gl.Disable(ffi::CULL_FACE);
                    gl.BindFramebuffer(ffi::FRAMEBUFFER, scene_fbo_id);
                    gl.Viewport(0, 0, out_w, out_h);
                    if let Some((sx, sy, sw, sh)) = active_scissor {
                        gl.Enable(ffi::SCISSOR_TEST);
                        gl.Scissor(sx, sy, sw, sh);
                    } else {
                        gl.Disable(ffi::SCISSOR_TEST);
                    }
                    gl.ClearColor(clear_rgb[0], clear_rgb[1], clear_rgb[2], clear_color.a);
                    gl.Clear(ffi::COLOR_BUFFER_BIT);
                    gl.Enable(ffi::BLEND);
                    gl.BlendFunc(ffi::ONE, ffi::ONE_MINUS_SRC_ALPHA);
                    gl.BindVertexArray(pipe.vao);
                }

                // Optional aspect-fill desktop wallpaper rendered in linear F16 space.
                if let Some(wp) = wallpaper_tex.as_ref() {
                    pipe.draw_wallpaper(gl, wp, 1.0, &working_prim, out_w, out_h);
                }

                for pass in &graph.passes {
                    match &pass.kind {
                        PassKind::DirectScanout { buffer, .. } => {
                            stats.direct_scanout = true;
                            if let Some(tex) = textures.get(&buffer.id) {
                                let xform = SurfaceColorTransform::new(
                                    &graph.output_color,
                                    &working_prim,
                                    RenderingIntent::Perceptual,
                                );
                                pipe.draw_surface(
                                    gl,
                                    Mat4::IDENTITY,
                                    (out_w as f32, out_h as f32),
                                    tex,
                                    tex.opaque || buffer.opaque,
                                    None,
                                    1.0,
                                    None,
                                    None,
                                    false,
                                    &xform,
                                    out_w,
                                    out_h,
                                );
                            }
                        }
                        PassKind::MipmapDownscale { .. }
                        | PassKind::OffscreenGroup { .. }
                        | PassKind::BackdropBlur { .. } => {}
                        PassKind::LiquidGlass { .. } => {
                            if !counted_main_ops {
                                stats.liquid_glass_passes += 1;
                            }
                        }
                        PassKind::CustomPass(spec) => {
                            if !counted_main_ops {
                                stats.custom_passes += 1;
                            }
                            pipe.execute_custom_pass(
                                gl,
                                pool_key,
                                spec,
                                custom_shaders,
                                origin_x,
                                origin_y,
                                scale,
                                out_w,
                                out_h,
                                active_scissor,
                            )?;
                        }
                        PassKind::MainComposite { ops } => {
                            if !counted_main_ops {
                                stats.draw_op_count += ops.len();
                            }
                            // A scene clip_rect, snapped to whole physical pixels, narrows the
                            // slice's scissor for the ops under it.
                            let mut clip_box: Option<Rect> = None;
                            let mut op_scissor = active_scissor;
                            for (index, op) in ops.iter().enumerate() {
                                if let DrawOp::Clip { rect } = op {
                                    clip_box = rect.map(|r| {
                                        snap_to_pixels(Rect::new(
                                            (r.x - origin_x) * scale,
                                            (r.y - origin_y) * scale,
                                            r.w * scale,
                                            r.h * scale,
                                        ))
                                    });
                                    op_scissor = clipped_scissor(*slice, clip_box, out_w, out_h);
                                    apply_scissor(gl, op_scissor);
                                    continue;
                                }
                                if let Some(cb) = clip_box
                                    && let Some(op_phys) =
                                        op_physical_bounds(op, origin_x, origin_y, scale)
                                    && !op_phys.expand(2.0).intersects(cb)
                                {
                                    continue;
                                }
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
                                        wallpaper: wallpaper_gl_id,
                                    };
                                    let ran = pipe.update_xray(gl, pool_key, key, complete);
                                    if !counted_main_ops {
                                        stats.blur_passes += usize::from(ran);
                                    }
                                    if op_scissor.is_some() {
                                        apply_scissor(gl, op_scissor);
                                    }
                                    continue;
                                }
                                if !counted_main_ops
                                    && matches!(op, DrawOp::BackdropBlurOverlay { xray: false, .. })
                                {
                                    stats.blur_passes += 1;
                                }
                                if !counted_main_ops
                                    && let DrawOp::Surface {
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

                                // Skip ops whose physical footprint does not intersect this scissor slice.
                                if let Some(slice_rect) = *slice
                                    && let Some(op_phys) =
                                        op_physical_bounds(op, origin_x, origin_y, scale)
                                    && !op_phys.expand(2.0).intersects(slice_rect)
                                {
                                    continue;
                                }

                                pipe.execute_op(
                                    gl,
                                    pool_key,
                                    op,
                                    textures,
                                    &offscreen_group_slots,
                                    origin_x,
                                    origin_y,
                                    scale,
                                    wallpaper_tex.as_ref(),
                                    graph.output_rect,
                                    out_w,
                                    out_h,
                                    &working_prim,
                                    &srgb_to_working,
                                    op_scissor,
                                    clip_box,
                                    stats,
                                );
                            }
                            if clip_box.is_some() {
                                apply_scissor(gl, active_scissor);
                            }
                        }
                    }
                }
                counted_main_ops = true;

                // Software cursor fallback when KMS hardware cursor plane is unavailable/disabled.
                if let Some(cursor_rect) = cur_sw_cursor_rect
                    && let CursorPlanePlan::SoftwareComposite { buffer, .. } = graph.kms_plan.cursor
                {
                    let cursor_tex = buffer
                        .and_then(|b| textures.get(&b.id))
                        .or(software_cursor_texture);
                    if let Some(tex) = cursor_tex {
                        let xform = SurfaceColorTransform::new(
                            &ColorDescription::srgb(),
                            &working_prim,
                            RenderingIntent::Perceptual,
                        );
                        pipe.draw_surface(
                            gl,
                            Mat4::translation(cursor_rect.x, cursor_rect.y, 0.0),
                            (cursor_rect.w, cursor_rect.h),
                            tex,
                            false,
                            None,
                            1.0,
                            None,
                            None,
                            false,
                            &xform,
                            out_w,
                            out_h,
                        );
                    } else {
                        let fallback_w = (14.0 * scale).max(6.0);
                        let fallback_h = (20.0 * scale).max(8.0);
                        pipe.draw_solid_squircle(
                            gl,
                            Mat4::translation(cursor_rect.x, cursor_rect.y, 0.0),
                            (fallback_w, fallback_h),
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
                if let Some((inner, grown)) = band {
                    pipe.restore_band(gl, pool_key, inner, grown);
                }
            }

            stats.cpu.passes = lap_time(&mut lap);

            // ── Final pass: Linear F16 scene -> output OETF + BT.2408 + IGN dithering ──
            let present_damage = {
                let pool = pipe.output_pools.get(&pool_key).expect("pool");
                pool.present_damage_for_age(&scene_damage, buffer_age, scene_full)
            };
            let present_full = match &present_damage {
                None => true,
                Some(rects) => damage_covers_full_output(rects, out_w, out_h),
            };
            let scene_tex = pipe.output_pools[&pool_key].scene_fbo.tex;
            let output_xform =
                OutputColorTransform::new(&working_prim, &graph.output_color, scene_peak_ref);
            let quant_steps =
                if matches!(output_xform.dst_transfer, TransferFunction::ExtendedLinear) {
                    0.0
                } else if is_10bit_target {
                    1023.0
                } else {
                    255.0
                };
            let gamut_cols = output_xform.gamut_matrix.to_cols_array();

            unsafe {
                gl.BindFramebuffer(ffi::FRAMEBUFFER, saved.framebuffer as GLuint);
                gl.Viewport(0, 0, out_w, out_h);
                gl.Disable(ffi::BLEND);
                gl.UseProgram(pipe.present_prog.id);
                gl.ActiveTexture(ffi::TEXTURE0);
                gl.BindTexture(ffi::TEXTURE_2D, scene_tex);
                gl.Uniform1i(pipe.present_prog.u_scene_tex, 0);
                gl.Uniform1i(pipe.present_prog.u_flip_y, i32::from(flip_y_on_present));
                gl.Uniform1i(
                    pipe.present_prog.u_dst_tf,
                    output_xform.dst_transfer.shader_code() as GLint,
                );
                gl.Uniform1f(
                    pipe.present_prog.u_power_exp,
                    output_xform.dst_transfer.power_exponent(),
                );
                gl.Uniform1i(pipe.present_prog.u_is_sdr, i32::from(output_xform.is_sdr));
                gl.Uniform1f(pipe.present_prog.u_src_peak_ref, output_xform.src_peak_ref);
                gl.Uniform1f(pipe.present_prog.u_dst_peak_ref, output_xform.dst_peak_ref);
                gl.Uniform1f(pipe.present_prog.u_encode_scale, output_xform.encode_scale);
                gl.UniformMatrix3fv(
                    pipe.present_prog.u_gamut_mat,
                    1,
                    ffi::FALSE,
                    gamut_cols.as_ptr(),
                );
                gl.Uniform1f(pipe.present_prog.u_quant_steps, quant_steps);
                gl.BindVertexArray(pipe.vao);

                if present_full {
                    gl.Disable(ffi::SCISSOR_TEST);
                    gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
                } else if let Some(rects) = &present_damage {
                    gl.Enable(ffi::SCISSOR_TEST);
                    for &r in rects {
                        if let Some((sx, sy, sw, sh)) =
                            rect_to_gl_scissor(r, out_w, out_h, flip_y_on_present)
                        {
                            gl.Scissor(sx, sy, sw, sh);
                            gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
                        }
                    }
                    gl.Disable(ffi::SCISSOR_TEST);
                }
            }

            // Update per-output pool metadata and buffer-age damage history.
            {
                let pool = pipe.output_pools.get_mut(&pool_key).expect("pool");
                pool.scene_valid = true;
                pool.last_clear_color = Some(clear_color);
                pool.last_wallpaper_tex = wallpaper_gl_id;
                pool.last_output_color = Some(graph.output_color.clone());
                pool.last_direct_scanout = graph.direct_scanout;
                pool.prev_sw_cursor_rect = cur_sw_cursor_rect;
                pool.push_damage_history(if scene_full {
                    vec![full_phys]
                } else {
                    scene_damage
                });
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
            stats.cpu.present = lap_time(&mut lap);

            Ok(())
        })();

        #[cfg(debug_assertions)]
        unsafe {
            gl.verify();
        }
        unsafe { saved.restore(gl) };
        result
    }
}

impl GlesPipeline {
    fn init(gl: &CachedGl<'_>) -> Result<Self, RenderError> {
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
        let lanczos_id = link_program(gl, FULLSCREEN_VERT_SHADER, LANCZOS2_DOWNSCALE_FRAG_SHADER)?;
        let kawase_down_id = link_program(gl, FULLSCREEN_VERT_SHADER, KAWASE_DOWN_FRAG_SHADER)?;
        let kawase_up_id = link_program(gl, FULLSCREEN_VERT_SHADER, KAWASE_UP_FRAG_SHADER)?;
        let backdrop_blur_id = link_program(gl, QUAD_VERT_SHADER, BACKDROP_BLUR_FRAG_SHADER)?;
        let shadow_id = link_program(gl, QUAD_VERT_SHADER, WINDOW_SHADOW_FRAG_SHADER)?;
        let liquid_glass_id = link_program(gl, QUAD_VERT_SHADER, LIQUID_GLASS_FRAG_SHADER)?;
        let liquid_glass_ext_id = tex_ext_id
            .and_then(|_| link_program(gl, QUAD_VERT_SHADER, LIQUID_GLASS_EXT_FRAG_SHADER).ok());
        let encode_id = link_program(gl, FULLSCREEN_VERT_SHADER, ENCODE_SRGB_FRAG_SHADER)?;
        let copy_linear_id = link_program(gl, FULLSCREEN_VERT_SHADER, COPY_LINEAR_FRAG_SHADER)?;
        let text_id = link_program(gl, TEXT_BATCH_VERT_SHADER, TEXT_GLYPH_FRAG_SHADER)?;
        let present_id = link_program(gl, FULLSCREEN_VERT_SHADER, TONEMAP_PRESENT_FRAG_SHADER)?;

        let mut glyph_atlas = GlyphAtlas::new();
        let _ = glyph_atlas.take_dirty_rect();
        let mut font_atlas_tex = 0;
        unsafe {
            gl.GenTextures(1, &mut font_atlas_tex);
            gl.BindTexture(ffi::TEXTURE_2D, font_atlas_tex);
            gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_MIN_FILTER, ffi::LINEAR as i32);
            gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_MAG_FILTER, ffi::LINEAR as i32);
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
                glyph_atlas.width() as i32,
                glyph_atlas.height() as i32,
                0,
                ffi::RGBA,
                ffi::UNSIGNED_BYTE,
                glyph_atlas.pixels().as_ptr().cast(),
            );
            gl.BindTexture(ffi::TEXTURE_2D, 0);
        }

        // Unit quad VAO/VBO.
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

        // Batched text VAO/VBO: interleaved (x, y, u, v, color) = 20 bytes per vertex.
        let mut text_vao = 0;
        let mut text_vbo = 0;
        unsafe {
            gl.GenVertexArrays(1, &mut text_vao);
            gl.GenBuffers(1, &mut text_vbo);
            gl.BindVertexArray(text_vao);
            gl.BindBuffer(ffi::ARRAY_BUFFER, text_vbo);
            let stride = (TEXT_VERTEX_FLOATS * std::mem::size_of::<f32>()) as GLsizei;
            gl.EnableVertexAttribArray(0);
            gl.VertexAttribPointer(0, 2, ffi::FLOAT, ffi::FALSE, stride, ptr::null());
            gl.EnableVertexAttribArray(1);
            gl.VertexAttribPointer(
                1,
                2,
                ffi::FLOAT,
                ffi::FALSE,
                stride,
                (2 * std::mem::size_of::<f32>()) as *const _,
            );
            gl.EnableVertexAttribArray(2);
            gl.VertexAttribPointer(
                2,
                1,
                ffi::FLOAT,
                ffi::FALSE,
                stride,
                (4 * std::mem::size_of::<f32>()) as *const _,
            );
            gl.BindBuffer(ffi::ARRAY_BUFFER, 0);
            gl.BindVertexArray(0);
        }

        Ok(Self {
            vao,
            _vbo: vbo,
            text_vao,
            text_vbo,
            text_verts: Vec::with_capacity(1024),
            solid_prog: build_solid_program(gl, solid_prog_id),
            tex_2d_prog: build_surface_tex_program(gl, tex_2d_id),
            tex_ext_prog: tex_ext_id.map(|id| build_surface_tex_program(gl, id)),
            surface_fetch: SurfaceFetch::init(gl, tex_ext_id.is_some()),
            crossfade_2d_2d_prog: build_crossfade_program(gl, crossfade_2d_2d_id),
            crossfade_ext_ext_prog: crossfade_ext_ext_id.map(|id| build_crossfade_program(gl, id)),
            crossfade_2d_ext_prog: crossfade_2d_ext_id.map(|id| build_crossfade_program(gl, id)),
            crossfade_ext_2d_prog: crossfade_ext_2d_id.map(|id| build_crossfade_program(gl, id)),
            lanczos_prog: LanczosProgram {
                id: lanczos_id,
                u_tex: uniform_loc(gl, lanczos_id, "u_tex"),
                u_texel_step: uniform_loc(gl, lanczos_id, "u_texel_step"),
                u_support: uniform_loc(gl, lanczos_id, "u_support"),
            },
            kawase_down_prog: KawaseProgram {
                id: kawase_down_id,
                u_tex: uniform_loc(gl, kawase_down_id, "u_tex"),
                u_halfpixel: uniform_loc(gl, kawase_down_id, "u_halfpixel"),
                u_offset: uniform_loc(gl, kawase_down_id, "u_offset"),
                u_uv_min: uniform_loc(gl, kawase_down_id, "u_uv_min"),
                u_uv_max: uniform_loc(gl, kawase_down_id, "u_uv_max"),
            },
            kawase_up_prog: KawaseProgram {
                id: kawase_up_id,
                u_tex: uniform_loc(gl, kawase_up_id, "u_tex"),
                u_halfpixel: uniform_loc(gl, kawase_up_id, "u_halfpixel"),
                u_offset: uniform_loc(gl, kawase_up_id, "u_offset"),
                u_uv_min: uniform_loc(gl, kawase_up_id, "u_uv_min"),
                u_uv_max: uniform_loc(gl, kawase_up_id, "u_uv_max"),
            },
            backdrop_blur_prog: BackdropBlurProgram {
                id: backdrop_blur_id,
                u_transform: uniform_loc(gl, backdrop_blur_id, "u_transform"),
                u_quad_size: uniform_loc(gl, backdrop_blur_id, "u_quad_size"),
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
                u_transform: uniform_loc(gl, shadow_id, "u_transform"),
                u_quad_size: uniform_loc(gl, shadow_id, "u_quad_size"),
                u_output_size: uniform_loc(gl, shadow_id, "u_output_size"),
                u_color: uniform_loc(gl, shadow_id, "u_color"),
                u_window_size: uniform_loc(gl, shadow_id, "u_window_size"),
                u_offset: uniform_loc(gl, shadow_id, "u_offset"),
                u_blur_radius: uniform_loc(gl, shadow_id, "u_blur_radius"),
                u_corner_radius: uniform_loc(gl, shadow_id, "u_corner_radius"),
                u_squircle_exp: uniform_loc(gl, shadow_id, "u_squircle_exp"),
            },
            liquid_glass_prog: build_liquid_glass_program(gl, liquid_glass_id),
            liquid_glass_ext_prog: liquid_glass_ext_id.map(|id| build_liquid_glass_program(gl, id)),
            encode_prog: EncodeProgram {
                id: encode_id,
                u_tex: uniform_loc(gl, encode_id, "u_tex"),
            },
            copy_linear_prog: EncodeProgram {
                id: copy_linear_id,
                u_tex: uniform_loc(gl, copy_linear_id, "u_tex"),
            },
            text_prog: TextProgram {
                id: text_id,
                u_transform: uniform_loc(gl, text_id, "u_transform"),
                u_output_size: uniform_loc(gl, text_id, "u_output_size"),
                u_atlas: uniform_loc(gl, text_id, "u_atlas"),
                u_color: uniform_loc(gl, text_id, "u_color"),
                u_opacity: uniform_loc(gl, text_id, "u_opacity"),
            },
            present_prog: PresentProgram {
                id: present_id,
                u_scene_tex: uniform_loc(gl, present_id, "u_scene_tex"),
                u_flip_y: uniform_loc(gl, present_id, "u_flip_y"),
                u_dst_tf: uniform_loc(gl, present_id, "u_dst_tf"),
                u_power_exp: uniform_loc(gl, present_id, "u_power_exp"),
                u_is_sdr: uniform_loc(gl, present_id, "u_is_sdr"),
                u_src_peak_ref: uniform_loc(gl, present_id, "u_src_peak_ref"),
                u_dst_peak_ref: uniform_loc(gl, present_id, "u_dst_peak_ref"),
                u_encode_scale: uniform_loc(gl, present_id, "u_encode_scale"),
                u_gamut_mat: uniform_loc(gl, present_id, "u_gamut_mat"),
                u_quant_steps: uniform_loc(gl, present_id, "u_quant_steps"),
            },
            glyph_atlas,
            font_atlas_tex,
            output_pools: HashMap::new(),
            offscreen_group_fbos: Vec::new(),
            offscreen_group_used: Vec::new(),
            mipmap_cache: HashMap::new(),
            custom_programs: HashMap::new(),
            edge_sample_fbo: None,
            edge_color_cache: HashMap::new(),
            scene_format: TargetFormat::default(),
            now: Instant::now(),
            frame_seq: 0,
            pool_allocations: 0,
            xray_cache_hits: 0,
            xray_cache_misses: 0,
        })
    }

    fn ensure_output_pool(
        &mut self,
        gl: &CachedGl<'_>,
        key: OutputPoolKey,
        frame_seq: u64,
        now: Instant,
    ) -> Result<(), RenderError> {
        if let Some(pool) = self.output_pools.get_mut(&key) {
            pool.last_used_frame = frame_seq;
            pool.last_used = now;
            return Ok(());
        }
        // Evict oldest unused output pool when pool count hits the upper cap.
        while self.output_pools.len() >= MAX_OUTPUT_POOLS {
            let oldest = self
                .output_pools
                .iter()
                .min_by_key(|(_, p)| p.last_used_frame)
                .map(|(k, _)| *k);
            if let Some(evict_key) = oldest
                && let Some(evicted) = self.output_pools.remove(&evict_key)
            {
                evicted.destroy(gl);
            } else {
                break;
            }
        }
        let pool = OutputFboPool::create(gl, key.width, key.height, key.format, frame_seq, now)?;
        self.output_pools.insert(key, pool);
        self.pool_allocations = self.pool_allocations.saturating_add(1);
        Ok(())
    }

    fn evict_stale_pools(
        &mut self,
        gl: &CachedGl<'_>,
        keep_key: OutputPoolKey,
        max_idle_frames: u64,
    ) {
        let now = self.frame_seq;
        let stale_keys: Vec<OutputPoolKey> = self
            .output_pools
            .iter()
            .filter(|(k, p)| {
                **k != keep_key && now.saturating_sub(p.last_used_frame) > max_idle_frames
            })
            .map(|(k, _)| *k)
            .collect();
        for k in stale_keys {
            if let Some(pool) = self.output_pools.remove(&k) {
                pool.destroy(gl);
            }
        }
    }

    /// Free what no frame has needed for `after`: the idle targets of every pool, offscreen group
    /// slots at the end of the list, and mipmap pyramids (by age, and by the byte budget). With
    /// `keep`, also whole pools other than `keep` that no frame has drawn into for
    /// [`POOL_RELEASE_AFTER`].
    fn release_idle(
        &mut self,
        gl: &CachedGl<'_>,
        keep: Option<OutputPoolKey>,
        now: Instant,
        after: Duration,
    ) {
        for pool in self.output_pools.values_mut() {
            pool.release_idle(gl, now, after);
        }
        if let Some(keep) = keep {
            let stale: Vec<OutputPoolKey> = self
                .output_pools
                .iter()
                .filter(|(k, p)| {
                    **k != keep && idle_since(Some(p.last_used), now, POOL_RELEASE_AFTER)
                })
                .map(|(k, _)| *k)
                .collect();
            for key in stale {
                if let Some(pool) = self.output_pools.remove(&key) {
                    pool.destroy(gl);
                }
            }
        }
        while self
            .offscreen_group_used
            .last()
            .is_some_and(|used| idle_since(Some(*used), now, after))
        {
            self.offscreen_group_used.pop();
            if let Some(fbo) = self.offscreen_group_fbos.pop() {
                fbo.destroy(gl);
            }
        }
        let old: Vec<u64> = self
            .mipmap_cache
            .iter()
            .filter(|(_, p)| idle_since(Some(p.last_used), now, after))
            .map(|(k, _)| *k)
            .collect();
        for key in old {
            if let Some(pyramid) = self.mipmap_cache.remove(&key) {
                pyramid.destroy(gl);
            }
        }
        self.trim_mipmaps(gl, MIPMAP_BUDGET_BYTES, now);
    }

    /// Free the least recently used mipmap pyramids until they hold at most `budget` bytes. A
    /// pyramid some output drew in its last frame, or in the last [`MIPMAP_IN_USE`], is kept over
    /// the budget: an overview
    /// of large windows on two outputs would otherwise evict what the other output's next frame
    /// draws, and every frame would build its pyramids again.
    fn trim_mipmaps(&mut self, gl: &CachedGl<'_>, budget: u64, now: Instant) {
        let mut total: u64 = self.mipmap_cache.values().map(MipmapPyramid::bytes).sum();
        // The last frame of every output: what each output drew last time.
        let recent_frames = self.output_pools.len().max(1) as u64;
        let frame_seq = self.frame_seq;
        while total > budget {
            let Some(oldest) = self
                .mipmap_cache
                .iter()
                .filter(|(_, p)| {
                    frame_seq.saturating_sub(p.last_used_frame) > recent_frames
                        && idle_since(Some(p.last_used), now, MIPMAP_IN_USE)
                })
                .min_by_key(|(_, p)| p.last_used_frame)
                .map(|(k, _)| *k)
            else {
                break;
            };
            if let Some(pyramid) = self.mipmap_cache.remove(&oldest) {
                total = total.saturating_sub(pyramid.bytes());
                pyramid.destroy(gl);
            }
        }
    }

    fn ensure_offscreen_group_fbo(
        &mut self,
        gl: &CachedGl<'_>,
        slot: usize,
        w: i32,
        h: i32,
        now: Instant,
    ) -> Result<(), RenderError> {
        let w = w.max(1);
        let h = h.max(1);
        self.offscreen_group_used
            .resize(self.offscreen_group_used.len().max(slot + 1), now);
        self.offscreen_group_used[slot] = now;
        if slot < self.offscreen_group_fbos.len() {
            let cur = &self.offscreen_group_fbos[slot];
            if cur.width == w && cur.height == h && cur.format == self.scene_format {
                return Ok(());
            }
            let fresh = create_fbo(gl, w, h, self.scene_format)?;
            let old = std::mem::replace(&mut self.offscreen_group_fbos[slot], fresh);
            old.destroy(gl);
            return Ok(());
        }
        while self.offscreen_group_fbos.len() <= slot {
            self.offscreen_group_fbos
                .push(create_fbo(gl, w, h, self.scene_format)?);
        }
        Ok(())
    }

    /// Build or reuse a linear `F16` separable Lanczos-2 downscale mipmap pyramid for `buffer_id`.
    #[allow(clippy::too_many_arguments)]
    fn ensure_mipmap_pyramid(
        &mut self,
        gl: &CachedGl<'_>,
        buffer_id: u64,
        imported: &ImportedTexture,
        opaque: bool,
        color_desc: &ColorDescription,
        working_prim: &ColorPrimaries,
        intent: RenderingIntent,
    ) -> bool {
        let tex_id = imported.texture.tex_id();
        if let Some(entry) = self.mipmap_cache.get_mut(&buffer_id)
            && entry.tex_id == tex_id
        {
            entry.last_used_frame = self.frame_seq;
            entry.last_used = self.now;
            return false;
        }
        if let Some(old) = self.mipmap_cache.remove(&buffer_id) {
            old.destroy(gl);
        }
        while self.mipmap_cache.len() >= MAX_MIPMAP_CACHES {
            let oldest = self
                .mipmap_cache
                .iter()
                .min_by_key(|(_, p)| p.last_used_frame)
                .map(|(k, _)| *k);
            if let Some(k) = oldest
                && let Some(evicted) = self.mipmap_cache.remove(&k)
            {
                evicted.destroy(gl);
            } else {
                break;
            }
        }

        let src_w = imported.texture.width().max(1) as i32;
        let src_h = imported.texture.height().max(1) as i32;
        if src_w <= 2 && src_h <= 2 {
            return false;
        }

        // Step 0: Decode source surface (2D or External OES) into a base linear F16 FBO.
        let Ok(base_fbo) = create_fbo(gl, src_w, src_h, self.scene_format) else {
            return false;
        };
        let xform = SurfaceColorTransform::new(color_desc, working_prim, intent);
        unsafe {
            gl.Disable(ffi::SCISSOR_TEST);
            gl.Disable(ffi::BLEND);
            gl.BindFramebuffer(ffi::FRAMEBUFFER, base_fbo.fbo);
            gl.Viewport(0, 0, src_w, src_h);
            gl.ClearColor(0.0, 0.0, 0.0, 0.0);
            gl.Clear(ffi::COLOR_BUFFER_BIT);
        }
        self.draw_surface(
            gl,
            Mat4::IDENTITY,
            (src_w as f32, src_h as f32),
            imported,
            opaque,
            None,
            1.0,
            None,
            None,
            false,
            &xform,
            src_w,
            src_h,
        );

        // Step 1..N: Separable 2-pass Lanczos-2 halving pyramid in linear F16 space.
        let mut levels = Vec::new();
        let mut cur_tex = base_fbo.tex;
        let mut cur_w = src_w;
        let mut cur_h = src_h;

        while (cur_w > 32 || cur_h > 32) && levels.len() < 6 {
            let next_w = (cur_w / 2).max(1);
            let next_h = (cur_h / 2).max(1);
            let Ok(horiz_tmp) = create_fbo(gl, next_w, cur_h, self.scene_format) else {
                break;
            };
            let Ok(next_lvl) = create_fbo(gl, next_w, next_h, self.scene_format) else {
                horiz_tmp.destroy(gl);
                break;
            };

            let ratio_x = (cur_w as f32 / next_w as f32).max(1.0);
            let ratio_y = (cur_h as f32 / next_h as f32).max(1.0);
            unsafe {
                gl.Disable(ffi::SCISSOR_TEST);
                gl.Disable(ffi::BLEND);
                gl.UseProgram(self.lanczos_prog.id);
                gl.BindVertexArray(self.vao);
                gl.ActiveTexture(ffi::TEXTURE0);
                gl.Uniform1i(self.lanczos_prog.u_tex, 0);

                // Horizontal Lanczos-2 pass: (cur_w, cur_h) -> (next_w, cur_h)
                gl.BindFramebuffer(ffi::FRAMEBUFFER, horiz_tmp.fbo);
                gl.Viewport(0, 0, next_w, cur_h);
                gl.BindTexture(ffi::TEXTURE_2D, cur_tex);
                gl.Uniform2f(self.lanczos_prog.u_texel_step, 1.0 / cur_w as f32, 0.0);
                gl.Uniform1f(self.lanczos_prog.u_support, ratio_x);
                gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);

                // Vertical Lanczos-2 pass: (next_w, cur_h) -> (next_w, next_h)
                gl.BindFramebuffer(ffi::FRAMEBUFFER, next_lvl.fbo);
                gl.Viewport(0, 0, next_w, next_h);
                gl.BindTexture(ffi::TEXTURE_2D, horiz_tmp.tex);
                gl.Uniform2f(self.lanczos_prog.u_texel_step, 0.0, 1.0 / cur_h as f32);
                gl.Uniform1f(self.lanczos_prog.u_support, ratio_y);
                gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
            }

            horiz_tmp.destroy(gl);
            cur_tex = next_lvl.tex;
            cur_w = next_w;
            cur_h = next_h;
            levels.push(next_lvl);
        }

        base_fbo.destroy(gl);

        if levels.is_empty() {
            return false;
        }
        {
            self.mipmap_cache.insert(
                buffer_id,
                MipmapPyramid {
                    tex_id,
                    levels,
                    last_used_frame: self.frame_seq,
                    last_used: self.now,
                },
            );
        }
        true
    }

    fn xray_would_miss(
        &self,
        pool_key: OutputPoolKey,
        graph: &RenderGraph,
        scale: f32,
        clear_color: LinearRgba,
        wallpaper: Option<GLuint>,
    ) -> bool {
        let Some(pool) = self.output_pools.get(&pool_key) else {
            return true;
        };
        let Some(xray) = pool.xray.as_ref() else {
            return true;
        };
        for pass in &graph.passes {
            if let PassKind::MainComposite { ops } = &pass.kind {
                for (index, op) in ops.iter().enumerate() {
                    if let DrawOp::XrayBlur { blur } = op {
                        let key = XrayKey {
                            blur: *blur,
                            below: ops[..index].to_vec(),
                            output_rect: graph.output_rect,
                            scale,
                            clear_color,
                            wallpaper,
                        };
                        return xray.key.as_ref() != Some(&key);
                    }
                }
            }
        }
        false
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_custom_pass(
        &mut self,
        gl: &CachedGl<'_>,
        pool_key: OutputPoolKey,
        spec: &CustomPassSpec,
        custom_shaders: &HashMap<String, String>,
        origin_x: f32,
        origin_y: f32,
        scale: f32,
        out_w: i32,
        out_h: i32,
        active_scissor: Option<(GLint, GLint, GLint, GLint)>,
    ) -> Result<(), RenderError> {
        let Some(frag_src) = custom_shaders.get(&spec.effect_id) else {
            warn!(
                effect_id = %spec.effect_id,
                "PassKind::CustomPass references unregistered custom shader; skipping"
            );
            return Ok(());
        };
        let src_hash = hash_str(frag_src);
        let need_compile = self
            .custom_programs
            .get(&spec.effect_id)
            .is_none_or(|p| p.source_hash != src_hash);
        if need_compile {
            let id = link_program(gl, QUAD_VERT_SHADER, frag_src)?;
            let compiled = CompiledCustomProgram {
                id,
                u_transform: uniform_loc(gl, id, "u_transform"),
                u_quad_size: uniform_loc(gl, id, "u_quad_size"),
                u_output_size: uniform_loc(gl, id, "u_output_size"),
                u_scene_tex: uniform_loc(gl, id, "u_scene_tex"),
                source_hash: src_hash,
            };
            if let Some(old) = self
                .custom_programs
                .insert(spec.effect_id.clone(), compiled)
            {
                unsafe { gl.DeleteProgram(old.id) };
            }
        }

        let scene_fbo_id = self.output_pools[&pool_key].scene_fbo.fbo;
        let scene_tex_id = self.output_pools[&pool_key].scene_fbo.tex;
        let snapshot_tex = if spec.reads_scene {
            let snap_fbo = self.output_pools[&pool_key]
                .scene_snapshot_fbo
                .as_ref()
                .expect("scene_snapshot_fbo");
            unsafe {
                gl.Disable(ffi::SCISSOR_TEST);
                gl.Disable(ffi::BLEND);
                gl.BindFramebuffer(ffi::FRAMEBUFFER, snap_fbo.fbo);
                gl.Viewport(0, 0, snap_fbo.width, snap_fbo.height);
                gl.UseProgram(self.copy_linear_prog.id);
                gl.ActiveTexture(ffi::TEXTURE0);
                gl.BindTexture(ffi::TEXTURE_2D, scene_tex_id);
                gl.Uniform1i(self.copy_linear_prog.u_tex, 0);
                gl.BindVertexArray(self.vao);
                gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
            }
            Some(snap_fbo.tex)
        } else {
            None
        };

        let phys_rect = match spec.region {
            Some(r) => Rect::new(
                (r.x - origin_x) * scale,
                (r.y - origin_y) * scale,
                r.w * scale,
                r.h * scale,
            ),
            None => Rect::new(0.0, 0.0, out_w as f32, out_h as f32),
        };
        if phys_rect.w <= 0.0 || phys_rect.h <= 0.0 {
            return Ok(());
        }
        let transform = Mat4::translation(phys_rect.x, phys_rect.y, 0.0);
        let prog = &self.custom_programs[&spec.effect_id];

        unsafe {
            gl.BindFramebuffer(ffi::FRAMEBUFFER, scene_fbo_id);
            gl.Viewport(0, 0, out_w, out_h);
            if let Some((sx, sy, sw, sh)) = active_scissor {
                gl.Enable(ffi::SCISSOR_TEST);
                gl.Scissor(sx, sy, sw, sh);
            } else {
                gl.Disable(ffi::SCISSOR_TEST);
            }
            gl.Enable(ffi::BLEND);
            gl.BlendFunc(ffi::ONE, ffi::ONE_MINUS_SRC_ALPHA);
            gl.UseProgram(prog.id);
            if prog.u_transform >= 0 {
                gl.UniformMatrix4fv(
                    prog.u_transform,
                    1,
                    ffi::FALSE,
                    transform.cols.as_flattened().as_ptr(),
                );
            }
            if prog.u_quad_size >= 0 {
                gl.Uniform2f(prog.u_quad_size, phys_rect.w, phys_rect.h);
            }
            if prog.u_output_size >= 0 {
                gl.Uniform2f(prog.u_output_size, out_w as f32, out_h as f32);
            }
            if let Some(stex) = snapshot_tex {
                gl.ActiveTexture(ffi::TEXTURE0);
                gl.BindTexture(ffi::TEXTURE_2D, stex);
                if prog.u_scene_tex >= 0 {
                    gl.Uniform1i(prog.u_scene_tex, 0);
                }
            }
            for (name, val) in &spec.uniforms {
                let loc = uniform_loc(gl, prog.id, name);
                if loc < 0 {
                    continue;
                }
                match val {
                    CustomUniformValue::Float(v) => gl.Uniform1f(loc, *v),
                    CustomUniformValue::Vec2([x, y]) => gl.Uniform2f(loc, *x, *y),
                    CustomUniformValue::Vec4([x, y, z, w]) => gl.Uniform4f(loc, *x, *y, *z, *w),
                    CustomUniformValue::Int(i) => gl.Uniform1i(loc, *i),
                }
            }
            gl.BindVertexArray(self.vao);
            gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
        }
        Ok(())
    }

    /// Draw the wallpaper aspect-filled over the whole output, in linear F16 space.
    fn draw_wallpaper(
        &mut self,
        gl: &CachedGl<'_>,
        wp: &ImportedTexture,
        opacity: f32,
        working_prim: &ColorPrimaries,
        out_w: i32,
        out_h: i32,
    ) {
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
        let xform = SurfaceColorTransform::new(
            &ColorDescription::srgb(),
            working_prim,
            RenderingIntent::Perceptual,
        );
        self.draw_surface(
            gl,
            Mat4::IDENTITY,
            (dst_w, dst_h),
            wp,
            true,
            Some(src_crop),
            opacity,
            None,
            None,
            false,
            &xform,
            out_w,
            out_h,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_op(
        &mut self,
        gl: &CachedGl<'_>,
        pool_key: OutputPoolKey,
        op: &DrawOp,
        textures: &HashMap<u64, ImportedTexture>,
        offscreen_group_slots: &HashMap<PassId, usize>,
        origin_x: f32,
        origin_y: f32,
        scale: f32,
        wallpaper: Option<&ImportedTexture>,
        output_rect: Rect,
        out_w: i32,
        out_h: i32,
        working_prim: &ColorPrimaries,
        srgb_to_working: &Mat3,
        active_scissor: Option<(GLint, GLint, GLint, GLint)>,
        sample_box: Option<Rect>,
        stats: &mut FrameStats,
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
        // Clip radius and border thickness in a DrawOp are world-scaled by the scene. A quad
        // drawn through a general transform evaluates its SDF in local units, which the
        // transform scales again; undo the scene's factor there so the shape is scaled once.
        let quad_clip = |clip: Option<Squircle>, world_transform: &Mat4| -> Option<Squircle> {
            let k = quad_local_units(world_transform);
            clip.map(|c| Squircle::new(c.radius * scale * k, c.exponent))
        };
        let map_ui_color = |c: LinearRgba| -> LinearRgba {
            let m = srgb_to_working.mul_vec3([c.r, c.g, c.b]);
            LinearRgba::new(m[0].max(0.0), m[1].max(0.0), m[2].max(0.0), c.a)
        };

        match op {
            DrawOp::Wallpaper { rect, opacity } => {
                if *opacity <= 0.001 {
                    return;
                }
                if let Some(wp) = wallpaper {
                    self.draw_wallpaper(gl, wp, *opacity, working_prim, out_w, out_h);
                } else {
                    let r = to_phys(*rect);
                    self.draw_solid_squircle(
                        gl,
                        Mat4::translation(r.x, r.y, 0.0),
                        (r.w, r.h),
                        LinearRgba::BLACK,
                        *opacity,
                        None,
                        0.0,
                        0.0,
                        out_w,
                        out_h,
                    );
                }
            }
            DrawOp::SolidRect {
                rect,
                local_rect,
                world_transform,
                color,
                opacity,
                clip,
            } => {
                if rect.w <= 0.0 || rect.h <= 0.0 || *opacity <= 0.001 {
                    return;
                }
                if wallpaper.is_some()
                    && clip.is_none()
                    && world_transform.is_pure_2d_translation()
                    && *opacity >= 0.99
                    && color.a >= 0.99
                    && rect.approx_eq(output_rect, 1.0)
                {
                    return;
                }
                let (xform, qsize) = quad_transform(
                    *local_rect,
                    *rect,
                    *world_transform,
                    origin_x,
                    origin_y,
                    scale,
                );
                let phys_clip = quad_clip(*clip, world_transform);
                let rim = if phys_clip.is_some_and(|c| !c.is_sharp()) {
                    0.06
                } else {
                    0.0
                };
                self.draw_solid_squircle(
                    gl,
                    xform,
                    qsize,
                    map_ui_color(*color),
                    *opacity,
                    phys_clip,
                    rim,
                    0.0,
                    out_w,
                    out_h,
                );
            }
            DrawOp::HaloOutline {
                rect,
                local_rect,
                world_transform,
                color,
                thickness,
                opacity,
                clip,
                rim_highlight,
            } => {
                if rect.w <= 0.0 || rect.h <= 0.0 || *opacity <= 0.001 || *thickness <= 0.001 {
                    return;
                }
                let (xform, qsize) = quad_transform(
                    *local_rect,
                    *rect,
                    *world_transform,
                    origin_x,
                    origin_y,
                    scale,
                );
                let phys_clip = quad_clip(*clip, world_transform);
                self.draw_solid_squircle(
                    gl,
                    xform,
                    qsize,
                    map_ui_color(*color),
                    *opacity,
                    phys_clip,
                    *rim_highlight,
                    {
                        let k = quad_local_units(world_transform);
                        (*thickness * scale * k).max(k)
                    },
                    out_w,
                    out_h,
                );
            }
            DrawOp::Text {
                rect,
                local_rect,
                world_transform,
                text,
                color,
                font_size,
                font,
                opacity,
            } => {
                if rect.w <= 0.0 || rect.h <= 0.0 || *opacity <= 0.001 || text.is_empty() {
                    return;
                }
                let (xform, qsize) = quad_transform(
                    *local_rect,
                    *rect,
                    *world_transform,
                    origin_x,
                    origin_y,
                    scale,
                );
                // Sway's `font … <size>` wins over the size of a label in the configured font. Title
                // bars are as high as that font, so it fits.
                let configured = if font.family == FontFamily::Configured {
                    self.glyph_atlas.configured_size_px()
                } else {
                    None
                };
                let phys_size = configured.unwrap_or(*font_size) * scale;
                if self.draw_text(
                    gl,
                    xform,
                    qsize,
                    text,
                    font,
                    map_ui_color(*color),
                    phys_size,
                    *opacity,
                    out_w,
                    out_h,
                ) {
                    stats.text_draw_calls += 1;
                }
            }
            DrawOp::OffscreenGroup {
                pass_id,
                bounds,
                local_rect,
                world_transform,
                clip,
                opacity,
            } => {
                if bounds.is_empty() || *opacity <= 0.001 {
                    return;
                }
                let Some(&slot) = offscreen_group_slots.get(pass_id) else {
                    return;
                };
                let Some(group_fbo) = self.offscreen_group_fbos.get(slot) else {
                    return;
                };
                let (xform, qsize) = texture_quad_transform(
                    *local_rect,
                    *bounds,
                    *world_transform,
                    origin_x,
                    origin_y,
                    scale,
                );
                let phys_clip = quad_clip(Some(*clip), world_transform);
                self.draw_linear_fbo_tex(
                    gl,
                    xform,
                    qsize,
                    group_fbo.tex,
                    [0.0, 0.0, 1.0, 1.0],
                    *opacity,
                    phys_clip,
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
                local_rect,
                world_transform,
                world_bounds,
                blend,
                edge_fill_color,
                edge_fill_alpha,
                opacity,
                clip,
                srgb_blend,
                color_description,
                rendering_intent,
                ..
            } => {
                if world_bounds.w <= 0.0 || world_bounds.h <= 0.0 || *opacity <= 0.001 {
                    return;
                }
                let (xform, qsize) = texture_quad_transform(
                    *local_rect,
                    *world_bounds,
                    *world_transform,
                    origin_x,
                    origin_y,
                    scale,
                );
                let phys_clip = quad_clip(*clip, world_transform);
                let tex_old = textures.get(&old_buffer.id);
                let tex_new = textures.get(&new_buffer.id);
                let color_xform =
                    SurfaceColorTransform::new(color_description, working_prim, *rendering_intent);
                let edge_fill = edge_fill_texel(
                    edge_fill_color
                        .or_else(|| self.edge_color_cache.get(&old_buffer.id).copied())
                        .unwrap_or(LinearRgba::new(0.012, 0.016, 0.025, 1.0)),
                );
                // A frame whose texture is gone stands in for itself on both sides: still 1:1,
                // never stretched over the clip.
                let old_size = (old_logical_size.0 * scale, old_logical_size.1 * scale);
                let new_size = (new_logical_size.0 * scale, new_logical_size.1 * scale);
                let pair = match (tex_old, tex_new) {
                    (Some(o), Some(n)) => Some((
                        (o, o.opaque || old_buffer.opaque, *old_src_rect, old_size),
                        (n, n.opaque || new_buffer.opaque, *new_src_rect, new_size),
                        *blend,
                    )),
                    (Some(o), None) => {
                        let side = (o, o.opaque || old_buffer.opaque, *old_src_rect, old_size);
                        Some((side, side, 0.0))
                    }
                    (None, Some(n)) => {
                        let side = (n, n.opaque || new_buffer.opaque, *new_src_rect, new_size);
                        Some((side, side, 1.0))
                    }
                    (None, None) => None,
                };
                match pair {
                    Some((old, new, blend)) => {
                        self.draw_crossfade_surface(
                            gl,
                            xform,
                            qsize,
                            old.0,
                            old.1,
                            old.2,
                            old.3,
                            new.0,
                            new.1,
                            new.2,
                            new.3,
                            blend,
                            edge_fill,
                            *edge_fill_alpha,
                            *opacity,
                            phys_clip,
                            *srgb_blend,
                            &color_xform,
                            out_w,
                            out_h,
                        );
                    }
                    None => {
                        self.draw_solid_squircle(
                            gl,
                            xform,
                            qsize,
                            map_ui_color(LinearRgba::new(0.012, 0.016, 0.025, 1.0)),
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
                local_rect,
                world_transform,
                world_bounds,
                opacity,
                clip,
                fill_key,
                srgb_blend,
                mipmapped,
                color_description,
                rendering_intent,
                ..
            } => {
                if world_bounds.w <= 0.0 || world_bounds.h <= 0.0 || *opacity <= 0.001 {
                    return;
                }
                let (xform, qsize) = texture_quad_transform(
                    *local_rect,
                    *world_bounds,
                    *world_transform,
                    origin_x,
                    origin_y,
                    scale,
                );
                let phys_clip = quad_clip(*clip, world_transform);
                if let Some(tex) = textures.get(&buffer.id) {
                    // Use Lanczos-2 downscaled linear F16 pyramid when minified & mipmapped.
                    if *mipmapped
                        && fill_key.is_none()
                        && let Some(pyramid) = self.mipmap_cache.get(&buffer.id)
                        && pyramid.tex_id == tex.texture.tex_id()
                        && (qsize.0 < tex.texture.width() as f32 * 0.85
                            || qsize.1 < tex.texture.height() as f32 * 0.85)
                        && let Some(lvl) = pyramid.select_level(qsize.0, qsize.1)
                    {
                        let uv = tex.source_uv(*src_rect);
                        self.draw_linear_fbo_tex(
                            gl, xform, qsize, lvl.tex, uv, *opacity, phys_clip, out_w, out_h,
                        );
                        return;
                    }
                    let color_xform = SurfaceColorTransform::new(
                        color_description,
                        working_prim,
                        *rendering_intent,
                    );
                    let src = if world_transform.is_pure_2d_translation() {
                        let full = Rect::new(
                            0.0,
                            0.0,
                            tex.texture.width() as f32,
                            tex.texture.height() as f32,
                        );
                        Some(crate::graph::snapped_src(
                            src_rect.unwrap_or(full),
                            *world_bounds,
                            scale,
                            qsize,
                        ))
                    } else {
                        *src_rect
                    };
                    self.draw_surface(
                        gl,
                        xform,
                        qsize,
                        tex,
                        tex.opaque || buffer.opaque,
                        src,
                        *opacity,
                        phys_clip,
                        *fill_key,
                        *srgb_blend,
                        &color_xform,
                        out_w,
                        out_h,
                    );
                } else {
                    self.draw_solid_squircle(
                        gl,
                        xform,
                        qsize,
                        map_ui_color(LinearRgba::new(0.012, 0.016, 0.025, 1.0)),
                        *opacity,
                        phys_clip,
                        0.0,
                        0.0,
                        out_w,
                        out_h,
                    );
                }
            }
            DrawOp::XrayBlur { .. } => {}
            DrawOp::BackdropBlurOverlay {
                rect,
                local_rect,
                world_transform,
                blur,
                xray,
                opacity,
                clip,
                ..
            } => {
                if rect.is_empty() || *opacity <= 0.001 {
                    return;
                }
                let (xform, qsize) = quad_transform(
                    *local_rect,
                    *rect,
                    *world_transform,
                    origin_x,
                    origin_y,
                    scale,
                );
                self.draw_backdrop_blur(
                    gl,
                    pool_key,
                    to_phys(*rect),
                    xform,
                    qsize,
                    blur,
                    *xray,
                    *opacity,
                    quad_clip(*clip, world_transform),
                    sample_box,
                    active_scissor,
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
                    out_w,
                    out_h,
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
                if material.liquid_glass && (material.bezel <= 0.0 || material.thickness <= 0.0) {
                    return;
                }
                // Support BOTH `TEXTURE_2D` (SHM) and `TEXTURE_EXTERNAL_OES` (DMA-BUF) layer surfaces!
                let surface_tex = surface_buffer.and_then(|b| textures.get(&b.id));
                let phys_origin = to_phys(*origin);
                self.draw_liquid_glass(
                    gl,
                    pool_key,
                    phys_origin,
                    scale,
                    shapes,
                    material,
                    *effective_alpha,
                    surface_tex,
                    *surface_src_rect,
                    out_w,
                    out_h,
                    sample_box,
                    active_scissor,
                );
            }
            // State, handled by the composite loop.
            DrawOp::Clip { .. } => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_solid_squircle(
        &self,
        gl: &CachedGl<'_>,
        transform: Mat4,
        quad_size: (f32, f32),
        color: LinearRgba,
        opacity: f32,
        clip: Option<Squircle>,
        rim_highlight: f32,
        border_thickness: f32,
        out_w: i32,
        out_h: i32,
    ) {
        let (radius, exp) = clip.map_or((0.0, 2.0), |c| (c.radius, c.exponent));
        // An unrounded rect that stays axis-aligned on screen gets exact box-filter coverage:
        // sharp on whole pixels, the covered fraction on a fractional edge. The quad grows by one
        // screen pixel on each side so the pixels a fractional edge half covers are shaded.
        let sharp = clip.is_none_or(Squircle::is_sharp) && transform.is_axis_aligned_2d();
        let (draw_transform, draw_size, offset) = if sharp {
            let pad_x = 1.0 / transform.cols[0][0].abs().max(1e-4);
            let pad_y = 1.0 / transform.cols[1][1].abs().max(1e-4);
            (
                transform * Mat4::translation(-pad_x, -pad_y, 0.0),
                (quad_size.0 + 2.0 * pad_x, quad_size.1 + 2.0 * pad_y),
                (pad_x, pad_y),
            )
        } else {
            (transform, quad_size, (0.0, 0.0))
        };
        // An outline fades as the client content inside it does, which blends in sRGB.
        let fades = border_thickness > 0.0 && opacity < 0.999;
        let fetch = self
            .surface_fetch
            .as_ref()
            .filter(|_| fades)
            .and_then(|f| Some((f.solid.as_ref()?, f.barrier)));
        let prog = fetch.map_or(&self.solid_prog, |(p, _)| p);
        let (color, opacity) = if fades && fetch.is_none() {
            fade_without_fetch(color, opacity)
        } else {
            (color, opacity)
        };
        unsafe {
            gl.UseProgram(prog.id);
            gl.UniformMatrix4fv(
                prog.u_transform,
                1,
                ffi::FALSE,
                draw_transform.cols.as_flattened().as_ptr(),
            );
            gl.Uniform2f(prog.u_quad_size, draw_size.0, draw_size.1);
            gl.Uniform2f(prog.u_output_size, out_w as f32, out_h as f32);
            gl.Uniform4f(prog.u_color, color.r, color.g, color.b, color.a);
            gl.Uniform2f(prog.u_rect_size, quad_size.0, quad_size.1);
            gl.Uniform2f(prog.u_rect_offset, offset.0, offset.1);
            gl.Uniform1i(prog.u_sharp, i32::from(sharp));
            gl.Uniform1f(prog.u_corner_radius, radius);
            gl.Uniform1f(prog.u_squircle_exp, exp);
            gl.Uniform1f(prog.u_opacity, opacity);
            gl.Uniform1f(prog.u_rim_highlight, rim_highlight);
            gl.Uniform1f(prog.u_border_thickness, border_thickness);
            gl.BindVertexArray(self.vao);
            if let Some((_, barrier)) = fetch {
                if let Some(barrier) = barrier {
                    barrier();
                }
                let blending = gl.IsEnabled(ffi::BLEND) == ffi::TRUE;
                gl.Disable(ffi::BLEND);
                gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
                if blending {
                    gl.Enable(ffi::BLEND);
                }
            } else {
                gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
            }
        }
    }

    /// Composite a linear premultiplied `F16` 2D FBO texture (e.g. `OffscreenGroup` or Lanczos-2
    /// `MipmapDownscale` level) through `$C^2$` squircle clip and `mat4 u_transform`.
    #[allow(clippy::too_many_arguments)]
    fn draw_linear_fbo_tex(
        &self,
        gl: &CachedGl<'_>,
        transform: Mat4,
        quad_size: (f32, f32),
        tex_id: GLuint,
        src_uv: [f32; 4],
        opacity: f32,
        clip: Option<Squircle>,
        out_w: i32,
        out_h: i32,
    ) {
        let prog = &self.tex_2d_prog;
        let (radius, exp) = clip.map_or((0.0, 2.0), |c| (c.radius, c.exponent));
        let identity = Mat3::IDENTITY.to_cols_array();
        unsafe {
            gl.UseProgram(prog.id);
            gl.UniformMatrix4fv(
                prog.u_transform,
                1,
                ffi::FALSE,
                transform.cols.as_flattened().as_ptr(),
            );
            gl.Uniform2f(prog.u_quad_size, quad_size.0, quad_size.1);
            gl.Uniform2f(prog.u_output_size, out_w as f32, out_h as f32);
            gl.ActiveTexture(ffi::TEXTURE0);
            gl.BindTexture(ffi::TEXTURE_2D, tex_id);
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
            gl.Uniform1i(prog.u_tex, 0);
            gl.Uniform4f(prog.u_src_uv, src_uv[0], src_uv[1], src_uv[2], src_uv[3]);
            gl.Uniform1i(prog.u_y_inverted, 1);
            gl.Uniform1i(prog.u_opaque, 0);
            gl.Uniform1i(prog.u_srgb_blend, 0);
            gl.Uniform2f(prog.u_rect_size, quad_size.0, quad_size.1);
            gl.Uniform1f(prog.u_corner_radius, radius);
            gl.Uniform1f(prog.u_squircle_exp, exp);
            gl.Uniform1f(prog.u_opacity, opacity);
            gl.Uniform1i(
                prog.u_src_tf,
                TransferFunction::ExtendedLinear.shader_code() as GLint,
            );
            gl.Uniform1f(prog.u_power_exp, 2.2);
            gl.Uniform1f(prog.u_decode_scale, 1.0);
            gl.UniformMatrix3fv(prog.u_gamut_mat, 1, ffi::FALSE, identity.as_ptr());
            gl.Uniform4f(prog.u_fill_key, 0.0, 0.0, 0.0, 0.0);
            gl.Uniform1f(prog.u_fill_key_tolerance, 0.0);
            gl.Uniform1f(prog.u_fill_key_ramp, 0.0);
            gl.BindVertexArray(self.vao);
            gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_surface(
        &self,
        gl: &CachedGl<'_>,
        transform: Mat4,
        quad_size: (f32, f32),
        imported: &ImportedTexture,
        opaque: bool,
        src_rect: Option<Rect>,
        opacity: f32,
        clip: Option<Squircle>,
        fill_key: Option<poise_types::FillKey>,
        srgb_blend: bool,
        color_xform: &SurfaceColorTransform,
        out_w: i32,
        out_h: i32,
    ) {
        // Only a translucent sRGB client blends differently, so the rest keeps fixed-function
        // blending.
        let fetch = self
            .surface_fetch
            .as_ref()
            .filter(|_| srgb_blend && (!opaque || opacity < 0.999))
            .and_then(|f| {
                let prog = if imported.is_external {
                    f.tex_ext.as_ref()?
                } else {
                    &f.tex_2d
                };
                Some((prog, f.barrier))
            });
        let prog = if let Some((p, _)) = fetch {
            p
        } else if imported.is_external {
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
        let gamut_cols = color_xform.gamut_matrix.to_cols_array();

        unsafe {
            gl.UseProgram(prog.id);
            gl.UniformMatrix4fv(
                prog.u_transform,
                1,
                ffi::FALSE,
                transform.cols.as_flattened().as_ptr(),
            );
            gl.Uniform2f(prog.u_quad_size, quad_size.0, quad_size.1);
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
            gl.Uniform2f(prog.u_rect_size, quad_size.0, quad_size.1);
            gl.Uniform1f(prog.u_corner_radius, radius);
            gl.Uniform1f(prog.u_squircle_exp, exp);
            gl.Uniform1f(prog.u_opacity, opacity);
            gl.Uniform1i(
                prog.u_src_tf,
                color_xform.src_transfer.shader_code() as GLint,
            );
            gl.Uniform1f(prog.u_power_exp, color_xform.src_transfer.power_exponent());
            gl.Uniform1f(prog.u_decode_scale, color_xform.decode_scale);
            gl.UniformMatrix3fv(prog.u_gamut_mat, 1, ffi::FALSE, gamut_cols.as_ptr());
            let (key, tolerance, ramp) = fill_key.map_or(([0.0; 4], 0.0, 0.0), |k| {
                let [r, g, b] = k.color;
                ([r, g, b, k.alpha], k.tolerance, k.ramp)
            });
            gl.Uniform4f(prog.u_fill_key, key[0], key[1], key[2], key[3]);
            gl.Uniform1f(prog.u_fill_key_tolerance, tolerance);
            gl.Uniform1f(prog.u_fill_key_ramp, ramp);
            gl.BindVertexArray(self.vao);
            if let Some((_, barrier)) = fetch {
                if let Some(barrier) = barrier {
                    barrier();
                }
                let blending = gl.IsEnabled(ffi::BLEND) == ffi::TRUE;
                gl.Disable(ffi::BLEND);
                gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
                if blending {
                    gl.Enable(ffi::BLEND);
                }
            } else {
                gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn ensure_edge_color_cached(
        &mut self,
        gl: &CachedGl<'_>,
        pool_key: OutputPoolKey,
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
        const SAMPLE_SZ: i32 = EDGE_SAMPLE as i32;
        if self.edge_sample_fbo.is_none() {
            self.edge_sample_fbo = create_fbo(gl, SAMPLE_SZ, SAMPLE_SZ, TargetFormat::Rgba16F).ok();
        }
        let Some(fbo) = &self.edge_sample_fbo else {
            return;
        };
        let scene_fbo_id = self
            .output_pools
            .get(&pool_key)
            .map_or(0, |p| p.scene_fbo.fbo);
        let identity_xform = SurfaceColorTransform::new(
            &ColorDescription::srgb(),
            &ColorPrimaries::SRGB,
            RenderingIntent::Perceptual,
        );

        unsafe {
            gl.Disable(ffi::SCISSOR_TEST);
            gl.BindFramebuffer(ffi::FRAMEBUFFER, fbo.fbo);
            gl.Viewport(0, 0, SAMPLE_SZ, SAMPLE_SZ);
            gl.Disable(ffi::BLEND);
            gl.ClearColor(0.0, 0.0, 0.0, 0.0);
            gl.Clear(ffi::COLOR_BUFFER_BIT);
        }
        self.draw_surface(
            gl,
            Mat4::IDENTITY,
            (SAMPLE_SZ as f32, SAMPLE_SZ as f32),
            imported,
            opaque,
            src_rect,
            1.0,
            None,
            None,
            false,
            &identity_xform,
            SAMPLE_SZ,
            SAMPLE_SZ,
        );

        let mut pixels = vec![[0f32; 4]; (SAMPLE_SZ * SAMPLE_SZ) as usize];
        unsafe {
            gl.PixelStorei(ffi::PACK_ALIGNMENT, 1);
            gl.ReadPixels(
                0,
                0,
                SAMPLE_SZ,
                SAMPLE_SZ,
                ffi::RGBA,
                ffi::FLOAT,
                pixels.as_mut_ptr().cast(),
            );
            gl.BindFramebuffer(ffi::FRAMEBUFFER, scene_fbo_id);
            gl.Viewport(0, 0, out_w, out_h);
            gl.Enable(ffi::BLEND);
            gl.BlendFunc(ffi::ONE, ffi::ONE_MINUS_SRC_ALPHA);
        }
        if let Some(color) = sampled_edge_color(&pixels) {
            if self.edge_color_cache.len() >= 64 {
                self.edge_color_cache.clear();
            }
            self.edge_color_cache.insert(buffer_id, color);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_crossfade_surface(
        &self,
        gl: &CachedGl<'_>,
        transform: Mat4,
        quad_size: (f32, f32),
        old_tex: &ImportedTexture,
        old_opaque: bool,
        old_src_rect: Option<Rect>,
        old_size_px: (f32, f32),
        new_tex: &ImportedTexture,
        new_opaque: bool,
        new_src_rect: Option<Rect>,
        new_size_px: (f32, f32),
        blend: f32,
        edge_fill: [f32; 4],
        edge_fill_alpha: f32,
        opacity: f32,
        clip: Option<Squircle>,
        srgb_blend: bool,
        color_xform: &SurfaceColorTransform,
        out_w: i32,
        out_h: i32,
    ) {
        let variant = match (old_tex.is_external, new_tex.is_external) {
            (false, false) => 0,
            (true, true) => 1,
            (false, true) => 2,
            (true, false) => 3,
        };
        // As in `draw_surface`: only translucent sRGB pixels composite through fetch.
        let fetch = self
            .surface_fetch
            .as_ref()
            .filter(|_| {
                srgb_blend
                    && (!old_opaque || !new_opaque || opacity < 0.999 || edge_fill_alpha > 0.001)
            })
            .and_then(|f| Some((f.crossfade[variant].as_ref()?, f.barrier)));
        let prog = if let Some((p, _)) = fetch {
            p
        } else {
            let prog = match variant {
                0 => Some(&self.crossfade_2d_2d_prog),
                1 => self.crossfade_ext_ext_prog.as_ref(),
                2 => self.crossfade_2d_ext_prog.as_ref(),
                _ => self.crossfade_ext_2d_prog.as_ref(),
            };
            match prog {
                Some(p) => p,
                None => return,
            }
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
        let gamut_cols = color_xform.gamut_matrix.to_cols_array();

        unsafe {
            gl.UseProgram(prog.id);
            gl.UniformMatrix4fv(
                prog.u_transform,
                1,
                ffi::FALSE,
                transform.cols.as_flattened().as_ptr(),
            );
            gl.Uniform2f(prog.u_quad_size, quad_size.0, quad_size.1);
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
            gl.Uniform4f(
                prog.u_edge_fill_color,
                edge_fill[0],
                edge_fill[1],
                edge_fill[2],
                edge_fill[3],
            );
            gl.Uniform1f(prog.u_edge_fill_alpha, edge_fill_alpha.clamp(0.0, 1.0));
            gl.Uniform1i(prog.u_srgb_blend, i32::from(srgb_blend));
            gl.Uniform2f(prog.u_rect_size, quad_size.0, quad_size.1);
            gl.Uniform1f(prog.u_corner_radius, radius);
            gl.Uniform1f(prog.u_squircle_exp, exp);
            gl.Uniform1f(prog.u_opacity, opacity);
            gl.Uniform1i(
                prog.u_src_tf,
                color_xform.src_transfer.shader_code() as GLint,
            );
            gl.Uniform1f(prog.u_power_exp, color_xform.src_transfer.power_exponent());
            gl.Uniform1f(prog.u_decode_scale, color_xform.decode_scale);
            gl.UniformMatrix3fv(prog.u_gamut_mat, 1, ffi::FALSE, gamut_cols.as_ptr());

            gl.BindVertexArray(self.vao);
            if let Some((_, barrier)) = fetch {
                if let Some(barrier) = barrier {
                    barrier();
                }
                let blend_on = gl.IsEnabled(ffi::BLEND) != 0;
                gl.Disable(ffi::BLEND);
                gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
                if blend_on {
                    gl.Enable(ffi::BLEND);
                }
            } else {
                gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
            }
            gl.ActiveTexture(ffi::TEXTURE0);
        }
    }

    /// Shape and draw an entire HiDPI vector text run in **one single batched `glDrawArrays` call**.
    #[allow(clippy::too_many_arguments)]
    fn draw_text(
        &mut self,
        gl: &CachedGl<'_>,
        transform: Mat4,
        quad_size: (f32, f32),
        text: &str,
        font: &TextFont,
        color: LinearRgba,
        phys_font_size: f32,
        opacity: f32,
        out_w: i32,
        out_h: i32,
    ) -> bool {
        let clamped_size = phys_font_size.clamp(6.0, quad_size.1.max(6.0));
        let (glyphs, _total_w, line_h) =
            self.glyph_atlas
                .layout_text_line(text, font, quad_size.0, clamped_size);
        if glyphs.is_empty() {
            return false;
        }

        // Upload only the newly packed dirty sub-rectangle into the GPU glyph atlas texture.
        if let Some(dirty) = self.glyph_atlas.take_dirty_rect() {
            let sub = self.glyph_atlas.extract_subrect_rgba8(dirty);
            unsafe {
                gl.ActiveTexture(ffi::TEXTURE0);
                gl.BindTexture(ffi::TEXTURE_2D, self.font_atlas_tex);
                gl.PixelStorei(ffi::UNPACK_ALIGNMENT, 4);
                gl.TexSubImage2D(
                    ffi::TEXTURE_2D,
                    0,
                    dirty.x as GLint,
                    dirty.y as GLint,
                    dirty.width as GLsizei,
                    dirty.height as GLsizei,
                    ffi::RGBA,
                    ffi::UNSIGNED_BYTE,
                    sub.as_ptr().cast(),
                );
            }
        }

        let base_y = ((quad_size.1 - line_h) * 0.5).round();
        self.text_verts.clear();
        self.text_verts
            .reserve(glyphs.len() * 6 * TEXT_VERTEX_FLOATS);
        for g in &glyphs {
            let x0 = g.x;
            let y0 = base_y + g.y;
            let x1 = x0 + g.w;
            let y1 = y0 + g.h;
            let u0 = g.uv[0];
            let v0 = g.uv[1];
            let u1 = u0 + g.uv[2];
            let v1 = v0 + g.uv[3];
            let c = if g.color { 1.0 } else { 0.0 };
            self.text_verts.extend_from_slice(&[
                x0, y0, u0, v0, c, x1, y0, u1, v0, c, x0, y1, u0, v1, c, x1, y0, u1, v0, c, x1, y1,
                u1, v1, c, x0, y1, u0, v1, c,
            ]);
        }
        let vert_count = (glyphs.len() * 6) as GLsizei;

        unsafe {
            gl.UseProgram(self.text_prog.id);
            gl.UniformMatrix4fv(
                self.text_prog.u_transform,
                1,
                ffi::FALSE,
                transform.cols.as_flattened().as_ptr(),
            );
            gl.Uniform2f(self.text_prog.u_output_size, out_w as f32, out_h as f32);
            gl.ActiveTexture(ffi::TEXTURE0);
            gl.BindTexture(ffi::TEXTURE_2D, self.font_atlas_tex);
            gl.Uniform1i(self.text_prog.u_atlas, 0);
            gl.Uniform4f(self.text_prog.u_color, color.r, color.g, color.b, color.a);
            gl.Uniform1f(self.text_prog.u_opacity, opacity);
            gl.BindVertexArray(self.text_vao);
            gl.BindBuffer(ffi::ARRAY_BUFFER, self.text_vbo);
            gl.BufferData(
                ffi::ARRAY_BUFFER,
                (self.text_verts.len() * std::mem::size_of::<f32>()) as isize,
                self.text_verts.as_ptr().cast(),
                ffi::STREAM_DRAW,
            );
            gl.DrawArrays(ffi::TRIANGLES, 0, vert_count);
            gl.BindBuffer(ffi::ARRAY_BUFFER, 0);
            gl.BindVertexArray(self.vao);
        }
        true
    }

    /// Copy `region` of the linear scene, encoded as sRGB, to where the glass material samples it.
    fn encode_backdrop(&self, gl: &CachedGl<'_>, pool_key: OutputPoolKey, region: Rect) {
        let pool = &self.output_pools[&pool_key];
        let glass = pool.glass_fbos.as_ref().expect("glass_fbos");
        unsafe {
            gl.Disable(ffi::BLEND);
            gl.BindVertexArray(self.vao);
            gl.UseProgram(self.encode_prog.id);
            gl.ActiveTexture(ffi::TEXTURE0);
            gl.Uniform1i(self.encode_prog.u_tex, 0);
            self.region_pass(
                gl,
                pool.width,
                pool.height,
                pool.scene_fbo.tex,
                &glass.sharp,
                region,
            );
        }
    }

    /// Blur the encoded backdrop into `dst` over `region`: SceneFX's two-pass dual kawase.
    fn frost_backdrop(
        &self,
        gl: &CachedGl<'_>,
        pool_key: OutputPoolKey,
        radius: f32,
        dst: &FboTarget,
        region: Rect,
        sample_box: Option<Rect>,
    ) {
        self.kawase_blur(
            gl,
            pool_key,
            2,
            (radius / 4.0).max(1.0),
            dst,
            region,
            sample_box,
        );
    }

    /// Blur the encoded backdrop into `dst` over `region`: `levels` halvings and back up.
    #[allow(clippy::too_many_arguments)]
    fn kawase_blur(
        &self,
        gl: &CachedGl<'_>,
        pool_key: OutputPoolKey,
        levels: usize,
        offset: f32,
        dst: &FboTarget,
        region: Rect,
        sample_box: Option<Rect>,
    ) {
        let pool = &self.output_pools[&pool_key];
        let glass = pool.glass_fbos.as_ref().expect("glass_fbos");
        let levels = levels.clamp(1, MAX_KAWASE_LEVELS);
        let (down, up) = (&pool.kawase_down_fbos, &pool.kawase_up_fbos);
        let (ow, oh) = (pool.width, pool.height);
        // Under a clip, every tap of every level stays a whole source texel inside it, so the
        // blur never reads what the clip hides (a neighbouring space, the next output).
        let uv_box = |src_w: i32, src_h: i32| -> ([f32; 2], [f32; 2]) {
            let Some(b) = sample_box else {
                return ([0.0, 0.0], [1.0, 1.0]);
            };
            let (tx, ty) = (1.0 / src_w.max(1) as f32, 1.0 / src_h.max(1) as f32);
            let (fw, fh) = (ow.max(1) as f32, oh.max(1) as f32);
            let axis = |lo: f32, hi: f32, t: f32| {
                let (a, b) = (lo + t, hi - t);
                if a <= b {
                    (a, b)
                } else {
                    ((lo + hi) * 0.5, (lo + hi) * 0.5)
                }
            };
            let (u0, u1) = axis(b.x / fw, b.right() / fw, tx);
            let (v0, v1) = axis(1.0 - b.bottom() / fh, 1.0 - b.y / fh, ty);
            ([u0, v0], [u1, v1])
        };
        let pass = |prog: &KawaseProgram, src: GLuint, src_size: (i32, i32), target: &FboTarget| unsafe {
            gl.UseProgram(prog.id);
            gl.Uniform1i(prog.u_tex, 0);
            gl.Uniform1f(prog.u_offset, offset);
            gl.Uniform2f(
                prog.u_halfpixel,
                0.5 / target.width.max(1) as f32,
                0.5 / target.height.max(1) as f32,
            );
            let (lo, hi) = uv_box(src_size.0, src_size.1);
            gl.Uniform2f(prog.u_uv_min, lo[0], lo[1]);
            gl.Uniform2f(prog.u_uv_max, hi[0], hi[1]);
            self.region_pass(gl, ow, oh, src, target, region);
        };
        unsafe {
            gl.Disable(ffi::BLEND);
            gl.BindVertexArray(self.vao);
            gl.ActiveTexture(ffi::TEXTURE0);
        }
        let mut src = (glass.sharp.tex, (glass.sharp.width, glass.sharp.height));
        for target in &down[..levels] {
            pass(&self.kawase_down_prog, src.0, src.1, target);
            src = (target.tex, (target.width, target.height));
        }
        for target in up[..levels - 1].iter().rev() {
            pass(&self.kawase_up_prog, src.0, src.1, target);
            src = (target.tex, (target.width, target.height));
        }
        pass(&self.kawase_up_prog, src.0, src.1, dst);
    }

    /// Blur the scene as drawn so far into the output pool's `xray`, reusing cached blur whenever
    /// everything below the windows on this output is unchanged.
    fn update_xray(
        &mut self,
        gl: &CachedGl<'_>,
        pool_key: OutputPoolKey,
        key: XrayKey,
        cacheable: bool,
    ) -> bool {
        let is_hit = self.output_pools[&pool_key]
            .xray
            .as_ref()
            .expect("xray")
            .key
            .as_ref()
            == Some(&key);
        if is_hit {
            self.xray_cache_hits = self.xray_cache_hits.saturating_add(1);
            return false;
        }
        self.xray_cache_misses = self.xray_cache_misses.saturating_add(1);
        let (ow, oh) = {
            let pool = &self.output_pools[&pool_key];
            (pool.width, pool.height)
        };
        let all = Rect::new(0.0, 0.0, ow as f32, oh as f32);
        self.encode_backdrop(gl, pool_key, all);
        // Copy xray FBO handle out so `kawase_blur` can borrow `self` cleanly.
        let xray_fbo = {
            let x = &self.output_pools[&pool_key]
                .xray
                .as_ref()
                .expect("xray")
                .fbo;
            FboTarget {
                fbo: x.fbo,
                tex: x.tex,
                width: x.width,
                height: x.height,
                format: x.format,
            }
        };
        self.kawase_blur(
            gl,
            pool_key,
            key.blur.passes as usize,
            key.blur.radius,
            &xray_fbo,
            all,
            None,
        );
        self.bind_scene(gl, pool_key, None);
        self.output_pools
            .get_mut(&pool_key)
            .expect("pool")
            .xray
            .as_mut()
            .expect("xray")
            .key = cacheable.then_some(key);
        true
    }

    /// Keep the scene's pixels in `grown` (top-left physical pixels) before a slice draws there.
    fn save_band(&self, gl: &CachedGl<'_>, pool_key: OutputPoolKey, grown: Rect) {
        let pool = &self.output_pools[&pool_key];
        let save = pool.band_save_fbo.as_ref().expect("band_save_fbo");
        // SAFETY: the compositor's GL context is current for the whole frame.
        unsafe {
            gl.Disable(ffi::BLEND);
            gl.BindVertexArray(self.vao);
            gl.UseProgram(self.copy_linear_prog.id);
            gl.ActiveTexture(ffi::TEXTURE0);
            gl.Uniform1i(self.copy_linear_prog.u_tex, 0);
            self.region_pass(gl, pool.width, pool.height, pool.scene_fbo.tex, save, grown);
        }
    }

    /// Put back the pixels of `grown` outside `inner` that [`Self::save_band`] kept: there the
    /// slice only drew a backdrop for the blur, and what it drew on top read beyond `grown`.
    fn restore_band(&self, gl: &CachedGl<'_>, pool_key: OutputPoolKey, inner: Rect, grown: Rect) {
        let pool = &self.output_pools[&pool_key];
        let save = pool.band_save_fbo.as_ref().expect("band_save_fbo");
        // SAFETY: the compositor's GL context is current for the whole frame.
        unsafe {
            gl.Disable(ffi::BLEND);
            gl.BindVertexArray(self.vao);
            gl.UseProgram(self.copy_linear_prog.id);
            gl.ActiveTexture(ffi::TEXTURE0);
            gl.Uniform1i(self.copy_linear_prog.u_tex, 0);
            for strip in band_strips(inner, grown) {
                self.region_pass(
                    gl,
                    pool.width,
                    pool.height,
                    save.tex,
                    &pool.scene_fbo,
                    strip,
                );
            }
        }
    }

    fn bind_scene(
        &self,
        gl: &CachedGl<'_>,
        pool_key: OutputPoolKey,
        active_scissor: Option<(GLint, GLint, GLint, GLint)>,
    ) {
        let scene = &self.output_pools[&pool_key].scene_fbo;
        unsafe {
            gl.BindFramebuffer(ffi::FRAMEBUFFER, scene.fbo);
            gl.Viewport(0, 0, scene.width, scene.height);
            if let Some((sx, sy, sw, sh)) = active_scissor {
                gl.Enable(ffi::SCISSOR_TEST);
                gl.Scissor(sx, sy, sw, sh);
            } else {
                gl.Disable(ffi::SCISSOR_TEST);
            }
            gl.Enable(ffi::BLEND);
            gl.BlendFunc(ffi::ONE, ffi::ONE_MINUS_SRC_ALPHA);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_backdrop_blur(
        &self,
        gl: &CachedGl<'_>,
        pool_key: OutputPoolKey,
        rect: Rect,
        transform: Mat4,
        quad_size: (f32, f32),
        blur: &WindowBlur,
        xray: bool,
        opacity: f32,
        clip: Option<Squircle>,
        sample_box: Option<Rect>,
        active_scissor: Option<(GLint, GLint, GLint, GLint)>,
    ) {
        let pool = &self.output_pools[&pool_key];
        let blurred_tex = if xray {
            pool.xray.as_ref().expect("xray").fbo.tex
        } else {
            let mut region = rect.expand(blur.reach() + 16.0);
            if let Some((sx, sy, sw, sh)) = active_scissor {
                let sc_rect = Rect::new(
                    sx as f32,
                    (pool.height - (sy + sh)) as f32,
                    sw as f32,
                    sh as f32,
                );
                if let Some(clipped) = region.intersection(sc_rect.expand(blur.reach() + 16.0)) {
                    region = clipped;
                }
            }
            let dst = &pool.glass_fbos.as_ref().expect("glass_fbos").frost;
            self.encode_backdrop(gl, pool_key, region);
            self.kawase_blur(
                gl,
                pool_key,
                blur.passes as usize,
                blur.radius,
                dst,
                region,
                sample_box,
            );
            self.bind_scene(gl, pool_key, active_scissor);
            dst.tex
        };
        let (radius, exp) = clip.map_or((0.0, 2.0), |c| (c.radius, c.exponent));
        let p = &self.backdrop_blur_prog;
        unsafe {
            gl.UseProgram(p.id);
            gl.UniformMatrix4fv(
                p.u_transform,
                1,
                ffi::FALSE,
                transform.cols.as_flattened().as_ptr(),
            );
            gl.Uniform2f(p.u_quad_size, quad_size.0, quad_size.1);
            gl.Uniform2f(p.u_output_size, pool.width as f32, pool.height as f32);
            gl.ActiveTexture(ffi::TEXTURE0);
            gl.BindTexture(ffi::TEXTURE_2D, blurred_tex);
            gl.Uniform1i(p.u_blur_tex, 0);
            gl.Uniform1f(p.u_opacity, opacity);
            gl.Uniform2f(p.u_rect_size, quad_size.0, quad_size.1);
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

    #[allow(clippy::too_many_arguments)]
    fn draw_window_shadow(
        &self,
        gl: &CachedGl<'_>,
        window: Rect,
        clip: Option<Squircle>,
        color: Srgba,
        blur_radius: f32,
        offset: [f32; 2],
        opacity: f32,
        out_w: i32,
        out_h: i32,
    ) {
        let (radius, exp) = clip.map_or((0.0, 2.0), |c| (c.radius, c.exponent));
        let quad = window.expand(blur_radius);
        let transform = Mat4::translation(quad.x + offset[0], quad.y + offset[1], 0.0);
        let p = &self.shadow_prog;
        unsafe {
            gl.UseProgram(p.id);
            gl.UniformMatrix4fv(
                p.u_transform,
                1,
                ffi::FALSE,
                transform.cols.as_flattened().as_ptr(),
            );
            gl.Uniform2f(p.u_quad_size, quad.w, quad.h);
            gl.Uniform2f(p.u_output_size, out_w as f32, out_h as f32);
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

    /// Draw `src` over `dst` with the current program, limited to `region` (top-left output pixels).
    unsafe fn region_pass(
        &self,
        gl: &CachedGl<'_>,
        out_w: i32,
        out_h: i32,
        src: GLuint,
        dst: &FboTarget,
        region: Rect,
    ) {
        let sx = dst.width as f32 / out_w.max(1) as f32;
        let sy = dst.height as f32 / out_h.max(1) as f32;
        let x0 = (region.x * sx).floor().max(0.0) as GLint;
        let x1 = ((region.right() * sx).ceil() as GLint).min(dst.width);
        let y0 = ((out_h as f32 - region.bottom()) * sy).floor().max(0.0) as GLint;
        let y1 = (((out_h as f32 - region.y) * sy).ceil() as GLint).min(dst.height);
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
        gl: &CachedGl<'_>,
        pool_key: OutputPoolKey,
        origin: Rect,
        scale: f32,
        shapes: &[EffectShape],
        material: &LayerEffects,
        effective_alpha: f32,
        surface_tex: Option<&ImportedTexture>,
        surface_src_rect: Option<Rect>,
        out_w: i32,
        out_h: i32,
        sample_box: Option<Rect>,
        active_scissor: Option<(GLint, GLint, GLint, GLint)>,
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

        // Select `samplerExternalOES` Liquid Glass program for DMA-BUF layer surfaces, falling back
        // gracefully to `sampler2D` without surface sampling if OES external isn't supported.
        let (p, effective_surface_tex, surface_is_ext) = match surface_tex {
            Some(stex) if stex.is_external => match &self.liquid_glass_ext_prog {
                Some(ext_p) => (ext_p, Some(stex), true),
                None => (&self.liquid_glass_prog, None, false),
            },
            other => (&self.liquid_glass_prog, other, false),
        };

        let (has_fill_color, fill_rgb) = parse_hex_linear_rgb(&material.fill_color);
        let pool = &self.output_pools[&pool_key];
        let glass = pool.glass_fbos.as_ref().expect("glass_fbos");
        let reach_px = material.backdrop_reach() * scale + 16.0;
        let mut region = bounds.expand(reach_px);
        if let Some((sx, sy, sw, sh)) = active_scissor {
            let sc_rect = Rect::new(sx as f32, (out_h - (sy + sh)) as f32, sw as f32, sh as f32);
            if let Some(clipped) = region.intersection(sc_rect.expand(reach_px)) {
                region = clipped;
            }
        }

        self.encode_backdrop(gl, pool_key, region);
        let (want, wide) = if material.liquid_glass {
            let want = material.frost_radius * scale * material.frost;
            (want, (material.frost_radius * scale).max(want * 1.6))
        } else {
            (material.effective_blur_radius() * scale, 0.0)
        };
        let has_frost = !material.liquid_glass || material.frost > 0.001;
        if has_frost {
            self.frost_backdrop(gl, pool_key, want, &glass.frost, region, sample_box);
            if wide > 0.0 {
                let frost_wide = glass.frost_wide.as_ref().expect("frost_wide");
                self.frost_backdrop(gl, pool_key, wide, frost_wide, region, sample_box);
            }
        }

        self.bind_scene(gl, pool_key, active_scissor);
        let transform = Mat4::translation(bounds.x, bounds.y, 0.0);

        unsafe {
            gl.UseProgram(p.id);
            gl.UniformMatrix4fv(
                p.u_transform,
                1,
                ffi::FALSE,
                transform.cols.as_flattened().as_ptr(),
            );
            gl.Uniform2f(p.u_quad_size, bounds.w, bounds.h);
            gl.Uniform2f(p.u_output_size, out_w as f32, out_h as f32);
            let sb = sample_box.unwrap_or(Rect::new(0.0, 0.0, out_w as f32, out_h as f32));
            gl.Uniform4f(p.u_sample_box, sb.x, sb.y, sb.right(), sb.bottom());

            for (unit, (tex, loc)) in [
                (glass.sharp.tex, p.u_backdrop_tex),
                (glass.frost.tex, p.u_frost_tex),
                (
                    glass.frost_wide.as_ref().expect("frost_wide").tex,
                    p.u_frost_wide_tex,
                ),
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

            if let Some(stex) = effective_surface_tex {
                let target = if surface_is_ext {
                    ffi::TEXTURE_EXTERNAL_OES
                } else {
                    ffi::TEXTURE_2D
                };
                gl.ActiveTexture(ffi::TEXTURE3);
                gl.BindTexture(target, stex.texture.tex_id());
                gl.TexParameteri(target, ffi::TEXTURE_MIN_FILTER, ffi::LINEAR as GLint);
                gl.TexParameteri(target, ffi::TEXTURE_MAG_FILTER, ffi::LINEAR as GLint);
                gl.TexParameteri(target, ffi::TEXTURE_WRAP_S, ffi::CLAMP_TO_EDGE as GLint);
                gl.TexParameteri(target, ffi::TEXTURE_WRAP_T, ffi::CLAMP_TO_EDGE as GLint);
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
                // Samplers on different targets must never share a texture unit; use unit 3 cleanly.
                gl.Uniform1i(p.u_surface_tex, if surface_is_ext { 3 } else { 0 });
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
            gl.ActiveTexture(ffi::TEXTURE0);
        }
    }
}

/// [`quad_transform`] for a quad that samples a texture (a surface, a crossfade, an offscreen
/// group): a pure translation is snapped to whole physical pixels, as on wlroots, so a buffer
/// drawn at the output's scale reaches the screen 1:1 at a fractional scale too (see
/// `crate::graph::snap_span`). Solid quads keep their exact fractional coverage.
fn texture_quad_transform(
    local_rect: Rect,
    world_bounds: Rect,
    world_transform: Mat4,
    origin_x: f32,
    origin_y: f32,
    scale: f32,
) -> (Mat4, (f32, f32)) {
    if world_transform.is_pure_2d_translation() {
        let (px, pw) = crate::graph::snap_span(world_bounds.x - origin_x, world_bounds.w, scale);
        let (py, ph) = crate::graph::snap_span(world_bounds.y - origin_y, world_bounds.h, scale);
        return (Mat4::translation(px, py, 0.0), (pw, ph));
    }
    quad_transform(
        local_rect,
        world_bounds,
        world_transform,
        origin_x,
        origin_y,
        scale,
    )
}

/// Build the GPU `(u_transform, u_quad_size)` mapping local quad pixel coords `[0..w, 0..h]` to
/// output-relative physical screen pixels.
///
/// For pure 2D translation transforms, uses `world_bounds` directly so cropped surfaces keep
/// exact 1:1 bounds; for general `Mat4` transforms (rotation, scale, skew, perspective), lifts
/// `world_transform` natively into physical screen coordinates.
fn quad_transform(
    local_rect: Rect,
    world_bounds: Rect,
    world_transform: Mat4,
    origin_x: f32,
    origin_y: f32,
    scale: f32,
) -> (Mat4, (f32, f32)) {
    if world_transform.is_pure_2d_translation() {
        let px = (world_bounds.x - origin_x) * scale;
        let py = (world_bounds.y - origin_y) * scale;
        let pw = world_bounds.w * scale;
        let ph = world_bounds.h * scale;
        (Mat4::translation(px, py, 0.0), (pw, ph))
    } else {
        let inv_scale = 1.0 / scale.max(1e-4);
        let qsize = (local_rect.w * scale, local_rect.h * scale);
        let u_transform = Mat4::scale(scale, scale, 1.0)
            * Mat4::translation(-origin_x, -origin_y, 0.0)
            * world_transform
            * Mat4::translation(local_rect.x, local_rect.y, 0.0)
            * Mat4::scale(inv_scale, inv_scale, 1.0);
        (u_transform, qsize)
    }
}

/// The colour and opacity with which fixed-function blending in linear light fades `color` as the
/// surface shader fades a client's pixels when it cannot fetch: exact over black.
fn fade_without_fetch(color: LinearRgba, opacity: f32) -> (LinearRgba, f32) {
    let o = opacity.clamp(0.0, 1.0);
    let c = color.to_srgba();
    let premul = Srgba::new(c.r * o, c.g * o, c.b * o, 1.0).to_linear();
    let cover = (1.0 - Srgba::new(1.0 - o, 0.0, 0.0, 1.0).to_linear().r).max(1e-4);
    (
        LinearRgba::new(
            premul.r / cover,
            premul.g / cover,
            premul.b / cover,
            color.a,
        ),
        cover,
    )
}

/// Local units per world unit of a quad drawn by [`quad_transform`]: 1 for a pure translation
/// (the quad is drawn in world units), else the inverse of the world scale the scene folded into
/// clip radii and border thickness (`min(sx, sy)`, as in poise-scene's `scale_squircle`).
fn quad_local_units(world_transform: &Mat4) -> f32 {
    if world_transform.is_pure_2d_translation() {
        return 1.0;
    }
    let (sx, sy) = world_transform.approx_2d_scale();
    let s = sx.min(sy).max(1e-4);
    if (s - 1.0).abs() <= 1e-4 {
        1.0
    } else {
        1.0 / s
    }
}

/// Compute the maximum scene peak luminance in reference-white units across the output and all
/// color-managed surfaces in `graph`.
fn compute_scene_peak_ref(graph: &RenderGraph) -> f32 {
    let mut peak = graph.output_color.peak_in_ref_white_units().max(1.0);
    for pass in &graph.passes {
        match &pass.kind {
            PassKind::MainComposite { ops } | PassKind::OffscreenGroup { ops, .. } => {
                for op in ops {
                    match op {
                        DrawOp::Surface {
                            color_description, ..
                        }
                        | DrawOp::CrossfadeSurface {
                            color_description, ..
                        } => {
                            peak = peak.max(color_description.peak_in_ref_white_units());
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    peak
}

/// Round each edge of a physical rect to the nearest whole pixel.
/// Each blur or glass of a frame that reads the scene around where it draws: its physical
/// footprint and how far beyond it the read reaches, as `draw_backdrop_blur` and
/// `draw_liquid_glass` grow their regions. The xray blur reads a cache made from a full frame.
fn partial_backdrop_reads(
    graph: &RenderGraph,
    origin_x: f32,
    origin_y: f32,
    scale: f32,
) -> Vec<(Rect, f32)> {
    let mut reads = Vec::new();
    for pass in &graph.passes {
        let PassKind::MainComposite { ops } = &pass.kind else {
            continue;
        };
        for op in ops {
            let reach = match op {
                DrawOp::BackdropBlurOverlay {
                    blur,
                    xray: false,
                    opacity,
                    ..
                } if *opacity > 0.001 => blur.reach() + 16.0,
                DrawOp::LiquidGlassOverlay { material, .. } => {
                    material.backdrop_reach() * scale + 16.0
                }
                _ => continue,
            };
            if let Some(footprint) = op_physical_bounds(op, origin_x, origin_y, scale)
                && !footprint.is_empty()
            {
                reads.push((footprint, reach));
            }
        }
    }
    reads
}

/// The damage `slice` snapped out to whole pixels, and that grown by the reach of every read
/// that meets it, when any does. A read is counted once the grown rectangle meets it, and its
/// reach adds to the others', since a blur above a blur reads what the lower one drew.
fn blur_band(slice: Rect, reads: &[(Rect, f32)], out_w: i32, out_h: i32) -> Option<(Rect, Rect)> {
    if reads.is_empty() {
        return None;
    }
    let full = Rect::new(0.0, 0.0, out_w as f32, out_h as f32);
    let snap_out = |r: Rect| -> Option<Rect> {
        let (x0, y0) = (r.x.floor().max(0.0), r.y.floor().max(0.0));
        let (x1, y1) = (r.right().ceil().min(full.w), r.bottom().ceil().min(full.h));
        (x1 > x0 && y1 > y0).then(|| Rect::new(x0, y0, x1 - x0, y1 - y0))
    };
    let inner = snap_out(slice)?;
    let mut counted = vec![false; reads.len()];
    let mut margin = 0.0f32;
    loop {
        let grown = inner.expand(margin);
        let mut added = false;
        for (i, (footprint, reach)) in reads.iter().enumerate() {
            if !counted[i] && footprint.expand(*reach).intersects(grown) {
                counted[i] = true;
                margin += *reach;
                added = true;
            }
        }
        if !added {
            break;
        }
    }
    if margin <= 0.0 {
        return None;
    }
    let grown = snap_out(inner.expand(margin.ceil()))?;
    (grown != inner).then_some((inner, grown))
}

/// `grown` without `inner` as at most four rectangles: the rows above and below, then the
/// columns left and right of `inner`.
fn band_strips(inner: Rect, grown: Rect) -> impl Iterator<Item = Rect> {
    let top = Rect::new(grown.x, grown.y, grown.w, inner.y - grown.y);
    let bottom = Rect::new(
        grown.x,
        inner.bottom(),
        grown.w,
        grown.bottom() - inner.bottom(),
    );
    let left = Rect::new(grown.x, inner.y, inner.x - grown.x, inner.h);
    let right = Rect::new(
        inner.right(),
        inner.y,
        grown.right() - inner.right(),
        inner.h,
    );
    [top, bottom, left, right]
        .into_iter()
        .filter(|r| r.w > 0.0 && r.h > 0.0)
}

fn snap_to_pixels(r: Rect) -> Rect {
    let (x0, y0) = (r.x.round(), r.y.round());
    let (x1, y1) = (r.right().round(), r.bottom().round());
    Rect::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
}

/// The GL scissor for ops under `clip` (top-left physical pixels) inside the damage `slice`
/// (`None`: the whole output). `None` means no scissor at all; an empty intersection is a
/// zero-sized scissor that draws nothing.
fn clipped_scissor(
    slice: Option<Rect>,
    clip: Option<Rect>,
    out_w: i32,
    out_h: i32,
) -> Option<(GLint, GLint, GLint, GLint)> {
    let area = match (slice, clip) {
        (None, None) => return None,
        (Some(s), None) => s,
        (None, Some(c)) => c,
        (Some(s), Some(c)) => match s.intersection(c) {
            Some(i) => i,
            None => return Some((0, 0, 0, 0)),
        },
    };
    Some(rect_to_gl_scissor(area, out_w, out_h, false).unwrap_or((0, 0, 0, 0)))
}

fn apply_scissor(gl: &CachedGl<'_>, scissor: Option<(GLint, GLint, GLint, GLint)>) {
    // SAFETY: called with the scene FBO's GL context current.
    unsafe {
        if let Some((sx, sy, sw, sh)) = scissor {
            gl.Enable(ffi::SCISSOR_TEST);
            gl.Scissor(sx, sy, sw, sh);
        } else {
            gl.Disable(ffi::SCISSOR_TEST);
        }
    }
}

/// Conservative output-relative physical bounding box of `op` for scissor-slice culling.
fn op_physical_bounds(op: &DrawOp, origin_x: f32, origin_y: f32, scale: f32) -> Option<Rect> {
    let to_phys = |r: Rect| -> Rect {
        Rect::new(
            (r.x - origin_x) * scale,
            (r.y - origin_y) * scale,
            r.w * scale,
            r.h * scale,
        )
    };
    match op {
        DrawOp::Clip { .. } => None,
        DrawOp::Wallpaper { rect, .. }
        | DrawOp::SolidRect { rect, .. }
        | DrawOp::HaloOutline { rect, .. }
        | DrawOp::Text { rect, .. }
        | DrawOp::BackdropBlurOverlay { rect, .. } => Some(to_phys(*rect)),
        DrawOp::Surface { world_bounds, .. } | DrawOp::CrossfadeSurface { world_bounds, .. } => {
            Some(to_phys(*world_bounds))
        }
        DrawOp::OffscreenGroup { bounds, .. } => Some(to_phys(*bounds)),
        DrawOp::WindowShadow {
            window,
            blur_radius,
            offset,
            ..
        } => {
            let expanded = window.expand(*blur_radius);
            Some(to_phys(Rect::new(
                expanded.x + offset[0],
                expanded.y + offset[1],
                expanded.w,
                expanded.h,
            )))
        }
        DrawOp::LiquidGlassOverlay { origin, shapes, .. } => {
            let mut acc: Option<Rect> = None;
            for s in shapes {
                let r = Rect::new(origin.x + s.rect.x, origin.y + s.rect.y, s.rect.w, s.rect.h);
                acc = Some(match acc {
                    Some(prev) => prev.union(r),
                    None => r,
                });
            }
            acc.map(to_phys)
        }
        DrawOp::XrayBlur { .. } => None,
    }
}

/// The time since `lap`, which then starts again now.
fn lap_time(lap: &mut Instant) -> Duration {
    let now = Instant::now();
    let took = now - *lap;
    *lap = now;
    took
}

/// A wallpaper picture's own size and the size it was uploaded at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WallpaperSize {
    native: (u32, u32),
    uploaded: (u32, u32),
}

/// The size to upload a wallpaper picture of `native` pixels at, so that it fills each of
/// `outputs` (their drawn sizes in pixels) by aspect-fill, as the wallpaper is drawn, with no
/// output sampling it finer than 1:1. The largest need wins; a picture is never enlarged, and
/// with no outputs it keeps its size.
#[must_use]
pub fn wallpaper_upload_size(
    native: (u32, u32),
    outputs: impl Iterator<Item = (u32, u32)>,
) -> (u32, u32) {
    let (w, h) = (native.0.max(1) as f64, native.1.max(1) as f64);
    let scale = outputs
        .map(|(ow, oh)| (f64::from(ow) / w).max(f64::from(oh) / h))
        .fold(None, |most: Option<f64>, s| {
            Some(most.map_or(s, |m| m.max(s)))
        });
    match scale {
        Some(s) if s < 1.0 => (
            ((w * s).ceil() as u32).clamp(1, native.0.max(1)),
            ((h * s).ceil() as u32).clamp(1, native.1.max(1)),
        ),
        _ => native,
    }
}

#[cfg(test)]
mod band_tests {
    use super::{Rect, band_strips, blur_band, wallpaper_upload_size};

    #[test]
    fn a_slice_far_from_every_blur_is_drawn_as_it_is() {
        let reads = [(Rect::new(500.0, 500.0, 100.0, 100.0), 40.0)];
        assert_eq!(
            blur_band(Rect::new(10.0, 10.0, 20.0, 20.0), &reads, 1000, 800),
            None
        );
        assert_eq!(
            blur_band(Rect::new(10.0, 10.0, 20.0, 20.0), &[], 1000, 800),
            None
        );
    }

    #[test]
    fn a_slice_a_blur_reads_grows_by_its_reach_snapped_out_and_clamped() {
        let reads = [(Rect::new(100.0, 30.0, 300.0, 300.0), 40.0)];
        let (inner, grown) =
            blur_band(Rect::new(110.5, 20.25, 20.0, 20.0), &reads, 1000, 800).unwrap();
        assert_eq!(inner, Rect::new(110.0, 20.0, 21.0, 21.0));
        assert_eq!(grown, Rect::new(70.0, 0.0, 101.0, 81.0));
    }

    #[test]
    fn stacked_blurs_add_their_reach_once_the_grown_slice_meets_them() {
        // The second read is out of reach of the slice, but within reach of it grown by the first.
        let reads = [
            (Rect::new(100.0, 100.0, 50.0, 50.0), 30.0),
            (Rect::new(195.0, 100.0, 50.0, 50.0), 20.0),
        ];
        let (_, grown) = blur_band(Rect::new(140.0, 120.0, 10.0, 10.0), &reads, 1000, 800).unwrap();
        assert_eq!(grown, Rect::new(90.0, 70.0, 110.0, 110.0));
    }

    #[test]
    fn a_wallpaper_is_uploaded_as_large_as_its_largest_cover_needs() {
        let outputs = [(2880, 1800), (3840, 2160)];
        // 6240x4160 covering 3840x2160 is scaled by 3840 / 6240: wide enough, and taller.
        assert_eq!(
            wallpaper_upload_size((6240, 4160), outputs.into_iter()),
            (3840, 2560)
        );
        // Cover takes the larger of the two ratios: a tall picture is limited by the width.
        assert_eq!(
            wallpaper_upload_size((4000, 8000), [(2000, 1000)].into_iter()),
            (2000, 4000)
        );
    }

    #[test]
    fn a_wallpaper_is_never_enlarged_and_keeps_its_size_without_outputs() {
        assert_eq!(
            wallpaper_upload_size((3840, 2160), [(3840, 2160)].into_iter()),
            (3840, 2160)
        );
        assert_eq!(
            wallpaper_upload_size((1920, 1080), [(3840, 2160)].into_iter()),
            (1920, 1080)
        );
        assert_eq!(
            wallpaper_upload_size((6240, 4160), std::iter::empty()),
            (6240, 4160)
        );
    }

    #[test]
    fn strips_tile_the_band_exactly() {
        let inner = Rect::new(50.0, 40.0, 20.0, 10.0);
        let grown = Rect::new(30.0, 30.0, 60.0, 40.0);
        let strips: Vec<Rect> = band_strips(inner, grown).collect();
        let area: f32 = strips.iter().map(|r| r.w * r.h).sum();
        assert_eq!(area, grown.w * grown.h - inner.w * inner.h);
        for (i, a) in strips.iter().enumerate() {
            assert!(a.intersection(inner).is_none(), "{a:?} overlaps the slice");
            for b in &strips[i + 1..] {
                assert!(a.intersection(*b).is_none(), "{a:?} overlaps {b:?}");
            }
        }
        // A slice at the output's edge leaves no strip on that side.
        assert_eq!(band_strips(grown, grown).count(), 0);
    }
}
