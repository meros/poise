//! What is kept between frames: programs, vertex buffers, the targets of each output.

use std::cell::Cell;
use std::collections::HashMap;
use std::ptr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use poise_math::ColorPrimaries;
use poise_types::SurfaceId;
use smithay::backend::renderer::gles::ffi;
use smithay::backend::renderer::gles::ffi::types::{GLint, GLsizei, GLuint};
use tracing::{debug, warn};

use super::TEXT_VERTEX_FLOATS;
use super::pool::{FboTarget, MipmapPyramid, OutputFboPool, SpareTargets, create_fbo};
use super::programs::{
    BackdropBlurProgram, CrossfadeProgram, EncodeProgram, KawaseProgram, LanczosProgram,
    LiquidGlassProgram, PresentProgram, ShadowProgram, SolidHeavyProgram, SolidProgram,
    SurfaceTexProgram, TextProgram, build_crossfade_program, build_liquid_glass_program,
    build_solid_heavy_program, build_solid_program, build_surface_tex_program, link_program,
    uniform_loc,
};
use super::state_cache::CachedGl;
use crate::backend::RenderError;
use crate::copies::Wanted;
use crate::font::GlyphAtlas;
use crate::graph::{SceneSpace, ramp_texels};
use crate::shaders::{
    BACKDROP_BLUR_FRAG_SHADER, COPY_LINEAR_FRAG_SHADER, CROSSFADE_2D_2D_FRAG_SHADER,
    CROSSFADE_2D_EXT_FRAG_SHADER, CROSSFADE_EXT_2D_FRAG_SHADER, CROSSFADE_EXT_EXT_FRAG_SHADER,
    CROSSFADE_FETCH_FRAG_SHADERS, CROSSFADE_FETCH_NC_FRAG_SHADERS, ENCODE_SRGB_FRAG_SHADER,
    FULLSCREEN_VERT_SHADER, KAWASE_DOWN_FRAG_SHADER, KAWASE_UP_FRAG_SHADER,
    LANCZOS2_DOWNSCALE_FRAG_SHADER, LIQUID_GLASS_EXT_FRAG_SHADER, LIQUID_GLASS_FRAG_SHADER,
    QUAD_VERT_SHADER, REGION_VERT_SHADER, SOLID_FETCH_FRAG_SHADER, SOLID_FETCH_NC_FRAG_SHADER,
    SOLID_HEAVY_FETCH_FRAG_SHADER, SOLID_HEAVY_FETCH_NC_FRAG_SHADER, SOLID_HEAVY_FRAG_SHADER,
    SOLID_SQUIRCLE_FRAG_SHADER, SURFACE_TEX_2D_FETCH_FRAG_SHADER,
    SURFACE_TEX_2D_FETCH_NC_FRAG_SHADER, SURFACE_TEX_2D_FRAG_SHADER,
    SURFACE_TEX_EXT_FETCH_FRAG_SHADER, SURFACE_TEX_EXT_FETCH_NC_FRAG_SHADER,
    SURFACE_TEX_EXT_FRAG_SHADER, TEXT_BATCH_VERT_SHADER, TEXT_GLYPH_FRAG_SHADER,
    TONEMAP_PRESENT_FRAG_SHADER, WINDOW_SHADOW_FRAG_SHADER,
};
use crate::targets::{
    MAX_OUTPUT_POOLS, MIPMAP_BUDGET_BYTES, MIPMAP_IN_USE, POOL_RELEASE_AFTER, SPARE_KEPT,
    SceneFormats, idle_since,
};
use crate::{OutputPoolKey, TargetFormat};

pub(super) struct GlesPipeline {
    pub(super) vao: GLuint,
    _vbo: GLuint,
    pub(super) text_vao: GLuint,
    pub(super) text_vbo: GLuint,
    pub(super) text_verts: Vec<f32>,

    pub(super) solid_prog: SolidProgram,
    pub(super) solid_heavy_prog: SolidHeavyProgram,
    pub(super) tex_2d_prog: SurfaceTexProgram,
    pub(super) tex_ext_prog: Option<SurfaceTexProgram>,
    /// Surface programs that blend translucent sRGB pixels exactly, when the driver can fetch.
    pub(super) surface_fetch: Option<SurfaceFetch>,
    pub(super) crossfade_2d_2d_prog: CrossfadeProgram,
    pub(super) crossfade_ext_ext_prog: Option<CrossfadeProgram>,
    pub(super) crossfade_2d_ext_prog: Option<CrossfadeProgram>,
    pub(super) crossfade_ext_2d_prog: Option<CrossfadeProgram>,
    pub(super) lanczos_prog: LanczosProgram,
    pub(super) kawase_down_prog: KawaseProgram,
    pub(super) kawase_up_prog: KawaseProgram,
    pub(super) backdrop_blur_prog: BackdropBlurProgram,
    pub(super) shadow_prog: ShadowProgram,
    pub(super) liquid_glass_prog: LiquidGlassProgram,
    pub(super) liquid_glass_ext_prog: Option<LiquidGlassProgram>,
    pub(super) encode_prog: EncodeProgram,
    pub(super) copy_linear_prog: EncodeProgram,
    pub(super) text_prog: TextProgram,
    pub(super) present_prog: PresentProgram,

    pub(super) glyph_atlas: GlyphAtlas,
    pub(super) font_atlas_tex: GLuint,

    /// Per-output FBO pools keyed by `(origin, width, height, format)`.
    pub(super) output_pools: HashMap<OutputPoolKey, OutputFboPool>,
    /// Reusable linear `F16` FBO slots for `PassKind::OffscreenGroup` within a frame.
    pub(super) offscreen_group_fbos: Vec<FboTarget>,
    /// When a frame last used each slot of `offscreen_group_fbos`.
    pub(super) offscreen_group_used: Vec<Instant>,
    /// Cached Lanczos-2 downscale mipmap pyramids keyed by `BufferHandle::id`.
    pub(super) mipmap_cache: HashMap<SurfaceId, MipmapPyramid>,
    pub(super) spare: SpareTargets,
    /// The copies whose textures are made after this frame.
    pub(super) next_copies: Vec<Wanted>,

    /// Tiny 32x32 scratch FBO for one-shot DMA-BUF edge-color sampling on grow animations.
    /// Cached dominant linear edge color per `BufferHandle::id` for DMA-BUF grow animations.

    /// The format of new scene, group and blur targets (`GlesRenderBackend::set_scene_format`).
    pub(super) scene_format: TargetFormat,
    pub(super) scene_formats: SceneFormats,
    /// A region larger than the blur targets held, seen by a draw (`fit_blur_region`): the next
    /// frame makes them large enough.
    pub(super) blur_need_missed: Cell<(i32, i32)>,
    /// The colours of the scene being drawn.
    pub(super) space: SceneSpace,
    /// The gamma-control ramp as a texture, and the ramp it was made from.
    ramp_tex: Option<(Arc<[u16]>, GLuint)>,
    /// The time of the frame being drawn.
    pub(super) now: Instant,
    pub(super) frame_seq: u64,
    pub(super) pool_allocations: u64,
    pub(super) xray_cache_hits: u64,
    pub(super) xray_cache_misses: u64,
}

/// Surface programs with framebuffer fetch (`GL_EXT_shader_framebuffer_fetch` or its
/// `_non_coherent` form): a translucent pixel of an sRGB client is blended in sRGB against the
/// destination it reads, as SwayFX and every gamma-space compositor blend it. The linear scene
/// buffer cannot do that with fixed-function blending (a white menu fading in over a white page
/// turned grey halfway). Off with `POISE_GLES_NO_FETCH=1`.
pub(super) struct SurfaceFetch {
    pub(super) tex_2d: SurfaceTexProgram,
    pub(super) tex_ext: Option<SurfaceTexProgram>,
    /// A window's outline fading with the window.
    pub(super) solid: Option<SolidProgram>,
    /// The same with heavier sides.
    pub(super) solid_heavy: Option<SolidHeavyProgram>,
    /// Resize crossfades, `[2D/2D, EXT/EXT, 2D/EXT, EXT/2D]` as in `draw_crossfade_surface`.
    pub(super) crossfade: [Option<CrossfadeProgram>; 4],
    /// Set for the non-coherent extension: called before each draw, so it reads what the
    /// draws before it wrote.
    pub(super) barrier: Option<FetchBarrierFn>,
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
        let (frag_2d, frag_ext, frag_solid, frag_solid_heavy, frag_crossfade, barrier) =
            if has("GL_EXT_shader_framebuffer_fetch") {
                (
                    SURFACE_TEX_2D_FETCH_FRAG_SHADER,
                    SURFACE_TEX_EXT_FETCH_FRAG_SHADER,
                    SOLID_FETCH_FRAG_SHADER,
                    SOLID_HEAVY_FETCH_FRAG_SHADER,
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
                    SOLID_HEAVY_FETCH_NC_FRAG_SHADER,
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
        let outline = |frag| match link_program(gl, QUAD_VERT_SHADER, frag) {
            Ok(id) => Some(id),
            Err(err) => {
                warn!("framebuffer-fetch outline shader failed ({err}); blending approximately");
                None
            }
        };
        let solid = outline(frag_solid).map(|id| build_solid_program(gl, id));
        let solid_heavy = outline(frag_solid_heavy).map(|id| build_solid_heavy_program(gl, id));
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
            solid_heavy,
            crossfade,
            barrier,
        })
    }
}

/// `glFramebufferFetchBarrierEXT`.
type FetchBarrierFn = unsafe extern "system" fn();

impl GlesPipeline {
    pub(super) fn init(gl: &CachedGl<'_>) -> Result<Self, RenderError> {
        let solid_prog_id = link_program(gl, QUAD_VERT_SHADER, SOLID_SQUIRCLE_FRAG_SHADER)?;
        let solid_heavy_id = link_program(gl, QUAD_VERT_SHADER, SOLID_HEAVY_FRAG_SHADER)?;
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
        let kawase_down_id = link_program(gl, REGION_VERT_SHADER, KAWASE_DOWN_FRAG_SHADER)?;
        let kawase_up_id = link_program(gl, REGION_VERT_SHADER, KAWASE_UP_FRAG_SHADER)?;
        let backdrop_blur_id = link_program(gl, QUAD_VERT_SHADER, BACKDROP_BLUR_FRAG_SHADER)?;
        let shadow_id = link_program(gl, QUAD_VERT_SHADER, WINDOW_SHADOW_FRAG_SHADER)?;
        let liquid_glass_id = link_program(gl, QUAD_VERT_SHADER, LIQUID_GLASS_FRAG_SHADER)?;
        let liquid_glass_ext_id = tex_ext_id
            .and_then(|_| link_program(gl, QUAD_VERT_SHADER, LIQUID_GLASS_EXT_FRAG_SHADER).ok());
        let encode_id = link_program(gl, REGION_VERT_SHADER, ENCODE_SRGB_FRAG_SHADER)?;
        let copy_linear_id = link_program(gl, REGION_VERT_SHADER, COPY_LINEAR_FRAG_SHADER)?;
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
            solid_heavy_prog: build_solid_heavy_program(gl, solid_heavy_id),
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
                u_middle: uniform_loc(gl, lanczos_id, "u_middle"),
                u_taps: uniform_loc(gl, lanczos_id, "u_taps"),
            },
            kawase_down_prog: KawaseProgram {
                id: kawase_down_id,
                u_tex: uniform_loc(gl, kawase_down_id, "u_tex"),
                u_uv_window: uniform_loc(gl, kawase_down_id, "u_uv_window"),
                u_halfpixel: uniform_loc(gl, kawase_down_id, "u_halfpixel"),
                u_offset: uniform_loc(gl, kawase_down_id, "u_offset"),
                u_uv_min: uniform_loc(gl, kawase_down_id, "u_uv_min"),
                u_uv_max: uniform_loc(gl, kawase_down_id, "u_uv_max"),
            },
            kawase_up_prog: KawaseProgram {
                id: kawase_up_id,
                u_tex: uniform_loc(gl, kawase_up_id, "u_tex"),
                u_uv_window: uniform_loc(gl, kawase_up_id, "u_uv_window"),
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
                u_past: uniform_loc(gl, backdrop_blur_id, "u_past"),
                u_effects: uniform_loc(gl, backdrop_blur_id, "u_effects"),
                u_blur_uv: uniform_loc(gl, backdrop_blur_id, "u_blur_uv"),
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
                u_uv_window: uniform_loc(gl, encode_id, "u_uv_window"),
            },
            copy_linear_prog: EncodeProgram {
                id: copy_linear_id,
                u_tex: uniform_loc(gl, copy_linear_id, "u_tex"),
                u_uv_window: uniform_loc(gl, copy_linear_id, "u_uv_window"),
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
                u_display_curve: uniform_loc(gl, present_id, "u_display_curve"),
                u_ramp_size: uniform_loc(gl, present_id, "u_ramp_size"),
                u_ramp_tex: uniform_loc(gl, present_id, "u_ramp_tex"),
                u_quant_steps: uniform_loc(gl, present_id, "u_quant_steps"),
            },
            glyph_atlas,
            font_atlas_tex,
            output_pools: HashMap::new(),
            offscreen_group_fbos: Vec::new(),
            offscreen_group_used: Vec::new(),
            mipmap_cache: HashMap::new(),
            spare: SpareTargets::default(),
            next_copies: Vec::new(),
            scene_format: TargetFormat::default(),
            scene_formats: SceneFormats::default(),
            blur_need_missed: Cell::new((0, 0)),
            space: SceneSpace {
                primaries: ColorPrimaries::SRGB,
                display_curve: false,
            },
            ramp_tex: None,
            now: Instant::now(),
            frame_seq: 0,
            pool_allocations: 0,
            xray_cache_hits: 0,
            xray_cache_misses: 0,
        })
    }

    /// Bind `ramp` (a gamma-control table: red, green, blue, `size` entries each) on texture unit
    /// 1 for the last pass. Returns its size, 0 without one.
    pub(super) fn bind_ramp(&mut self, gl: &CachedGl<'_>, ramp: Option<&Arc<[u16]>>) -> i32 {
        let Some(ramp) = ramp else {
            // The texture is kept: an SDR output or a capture may be drawn between two frames of
            // the HDR output that has the ramp.
            return 0;
        };
        let size = ramp.len() / 3;
        let fresh = self.ramp_tex.as_ref().is_none_or(|(r, _)| r != ramp);
        unsafe {
            gl.ActiveTexture(ffi::TEXTURE1);
            if fresh {
                if let Some((_, old)) = self.ramp_tex.take() {
                    gl.DeleteTextures(1, &old);
                }
                let texels = ramp_texels(ramp);
                let mut tex = 0;
                gl.GenTextures(1, &mut tex);
                gl.BindTexture(ffi::TEXTURE_2D, tex);
                gl.PixelStorei(ffi::UNPACK_ALIGNMENT, 4);
                gl.TexImage2D(
                    ffi::TEXTURE_2D,
                    0,
                    ffi::RGBA16F as GLint,
                    size as GLsizei,
                    1,
                    0,
                    ffi::RGBA,
                    ffi::FLOAT,
                    texels.as_ptr().cast(),
                );
                for (name, value) in [
                    (ffi::TEXTURE_MIN_FILTER, ffi::LINEAR),
                    (ffi::TEXTURE_MAG_FILTER, ffi::LINEAR),
                    (ffi::TEXTURE_WRAP_S, ffi::CLAMP_TO_EDGE),
                    (ffi::TEXTURE_WRAP_T, ffi::CLAMP_TO_EDGE),
                ] {
                    gl.TexParameteri(ffi::TEXTURE_2D, name, value as GLint);
                }
                self.ramp_tex = Some((Arc::clone(ramp), tex));
            } else if let Some((_, tex)) = &self.ramp_tex {
                gl.BindTexture(ffi::TEXTURE_2D, *tex);
            }
            gl.ActiveTexture(ffi::TEXTURE0);
        }
        size as i32
    }

    pub(super) fn ensure_output_pool(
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
        // The output changed to another scene format: its old pool misses what is drawn from now on,
        // so coming back must start with a new one.
        let place = |k: &OutputPoolKey| (k.origin_x, k.origin_y, k.width, k.height);
        let old: Vec<OutputPoolKey> = self
            .output_pools
            .keys()
            .filter(|k| place(k) == place(&key))
            .copied()
            .collect();
        for k in old {
            if let Some(pool) = self.output_pools.remove(&k) {
                pool.destroy(gl);
            }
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

    /// Free what no frame has needed for `after`: the idle targets of every pool, offscreen group
    /// slots at the end of the list, and mipmap pyramids (by age, and by the byte budget). With
    /// `keep`, also whole pools other than `keep` that no frame has drawn into for
    /// [`POOL_RELEASE_AFTER`].
    pub(super) fn release_idle(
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
        let old: Vec<SurfaceId> = self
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
        self.spare.release_idle(gl, now, after.min(SPARE_KEPT));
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

    pub(super) fn ensure_offscreen_group_fbo(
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
}
