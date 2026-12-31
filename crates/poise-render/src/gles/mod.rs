//! Stage 1 GLES3 linear-light `F16` compositor backend built on Smithay's `GlesRenderer`.
//!
//! Pipeline per frame:
//! 1. Per-output keyed FBO pools (`OutputPoolKey`) with persistent linear `RGBA16F` scene FBOs,
//!    Dual-Kawase blur pyramids, per-output `XrayBlurCache`, and swapchain buffer-age damage history.
//! 2. Pre-passes:
//!    - `PassKind::MipmapDownscale`: linear `F16` separable Lanczos-2 downscale pyramid for
//!      alias-free Overview and PiP clone thumbnails.
//!    - `PassKind::OffscreenGroup`: renders multi-subsurface window content into a pooled linear
//!      `F16` FBO and composites once through the group's $C^2$ squircle clip.
//! 3. Partial-damage `GL_SCISSOR_TEST` rendering of `MainComposite` ops with `mat4 u_transform`,
//!    `wp-color-management-v1` `SurfaceColorTransform` decoding, batched `cosmic-text`/`swash`
//!    HiDPI typography (1 draw call per text run), and `TEXTURE_2D` + `TEXTURE_EXTERNAL_OES` Liquid
//!    Glass.
//! 4. Present linear `F16` scene to the output `GlesTarget` via `OutputColorTransform` (3×3 gamut
//!    matrix, BT.2408 tone-mapping, target OETF) and IGN triangular dithering, scissored by
//!    buffer-age damage history.

mod copies;
mod dmabufs;
mod frame;
mod glass;
mod memory;
mod pipeline;
mod pool;
mod programs;
mod shapes;
mod state_cache;
mod surfaces;
mod uploads;

use std::collections::HashMap;
use std::ptr;
use std::time::{Duration, Instant};

use poise_buffer::{Fence, Fourcc};
use poise_math::{LinearRgba, Rect};
use poise_types::Wallpaper;
use smithay::backend::renderer::gles::ffi::types::GLint;
use smithay::backend::renderer::gles::{GlesRenderer, GlesTarget, GlesTexture, ffi};
use smithay::backend::renderer::{Frame, ImportMem, Renderer, Texture};
use smithay::utils::{Physical, Size, Transform};
use tracing::warn;

use self::programs::SavedGlState;
use self::state_cache::{CachedGl, GlStateCache};
use crate::backend::{ActiveRendererKind, FrameStats, RenderError};
use crate::graph::RenderGraph;
use crate::wallpaper::WallpaperSource;
use frame::{GlesFrame, lap_time};
use pipeline::GlesPipeline;

pub use self::dmabufs::{import_dmabuf, own_copy};
pub use self::pool::target_allocations;
pub use self::uploads::{new_texture, release_uploads, trim_uploads, update_texture};
pub use crate::memory::{ClientTextureMemory, GpuMemory};
pub use crate::offscreen::OffscreenGlesRenderer;
pub use crate::targets::{FLOAT_HOLD, OutputPoolKey, TargetFormat, scene_format_for};
pub use crate::wallpaper::{WallpaperWaker, prefetch_wallpaper, wallpaper_upload_size};

/// Imported GPU texture with target-type metadata (2D vs DMA-BUF `TEXTURE_EXTERNAL_OES`).
#[derive(Debug, Clone)]
pub struct ImportedTexture {
    pub texture: GlesTexture,
    pub is_external: bool,
    pub opaque: bool,
    /// Imported from a client's DMA-BUF (shared memory), not uploaded by Poise.
    pub imported: bool,
    /// The first row in memory is the bottom one.
    y_inverted: bool,
}

impl ImportedTexture {
    #[must_use]
    pub fn from_2d(texture: GlesTexture, opaque: bool) -> Self {
        Self {
            y_inverted: texture.is_y_inverted(),
            texture,
            is_external: false,
            opaque,
            imported: false,
        }
    }

    #[must_use]
    pub fn from_dmabuf(texture: GlesTexture, is_external: bool, opaque: bool) -> Self {
        Self {
            y_inverted: texture.is_y_inverted(),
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
        Self::from_2d(texture, false)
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

/// Draw the bound quad; one that writes every pixel it covers opaquely (`over`) skips blending,
/// which would only read the old pixels.
unsafe fn draw_quad(gl: &CachedGl<'_>, over: bool) {
    unsafe {
        if over {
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

/// Floats per batched text vertex: position, atlas UV, colour-glyph flag.
const TEXT_VERTEX_FLOATS: usize = 5;

/// Stateful Stage 1 GLES3 backend executing compiled `RenderGraph`s with per-output linear `F16`
/// FBO pools, partial-damage `GL_SCISSOR_TEST` + buffer-age history, Lanczos-2 mipmap pyramids,
/// true `OffscreenGroup` clips, batched `cosmic-text` HiDPI typography, full `wp-color-management-v1`,
/// `mat4 u_transform`, Dual-Kawase blur, and Liquid Glass (2D + DMA-BUF OES).
pub struct GlesRenderBackend {
    pipeline: Option<GlesPipeline>,
    wallpaper: WallpaperSource,
    wallpaper_texture: Option<ImportedTexture>,
    /// The GL state this backend set last (`state_cache.rs`); made again with the pipeline.
    gl_cache: std::rc::Rc<GlStateCache>,
    scene_format: TargetFormat,
    /// Blurred copies at half resolution (`set_half_frost`).
    half_frost: bool,
    /// The time frames and trims see (`set_fixed_time`); `None` is the wall clock.
    fixed_now: Option<Instant>,
}

/// What every session and test draws with, so that no setting a backend forgets to call can
/// make the session differ from what the tests saw: SDR outputs keep their scene, group and blur
/// targets in `Srgb8A8` (half the bytes of `Rgba16F`; HDR outputs and HDR content still get
/// `Rgba16F`, `SceneFormats`), and the frost copies are made at half size (G2).
impl Default for GlesRenderBackend {
    fn default() -> Self {
        Self {
            pipeline: None,
            wallpaper: WallpaperSource::default(),
            wallpaper_texture: None,
            gl_cache: std::rc::Rc::default(),
            scene_format: TargetFormat::Srgb8A8,
            half_frost: true,
            fixed_now: None,
        }
    }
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

    /// The storage of the linear scene targets made from now on while an output shows only SDR
    /// content; with HDR content it is `Rgba16F` (`scene_format_for`). An output has targets of
    /// one format at a time. The default is `Srgb8A8`.
    pub fn set_scene_format(&mut self, format: TargetFormat) {
        self.scene_format = format;
    }

    /// Fix the time that frames and trims see, so tests that judge what is idle or in use do
    /// not depend on how fast the machine is; `None` goes back to the wall clock.
    pub fn set_fixed_time(&mut self, now: Option<Instant>) {
        self.fixed_now = now;
    }

    /// Make the blurred backdrop copies (frost) at half the output's width and height. On by
    /// default.
    pub fn set_half_frost(&mut self, on: bool) {
        self.half_frost = on;
    }

    /// GL calls the state cache skipped since this backend was made.
    #[must_use]
    pub fn gl_calls_skipped(&self) -> u64 {
        self.gl_cache.skipped()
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

    /// How many textures were made for small copies: none for the next picture of a window.
    #[must_use]
    pub fn copy_textures_made(&self) -> u64 {
        self.pipeline.as_ref().map_or(0, |p| p.spare.made)
    }

    /// Number of Lanczos-2 mipmap pyramids currently cached on the GPU.
    #[must_use]
    pub fn mipmap_cache_count(&self) -> usize {
        self.pipeline.as_ref().map_or(0, |p| p.mipmap_cache.len())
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
                std::mem::take(&mut pipe.spare).release_idle(gl, Instant::now(), Duration::ZERO);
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
        self.wallpaper.set_waker(waker);
    }

    /// Whether a wallpaper picture is being decoded or sized.
    #[must_use]
    pub fn wallpaper_loading(&self) -> bool {
        self.wallpaper.loading()
    }

    fn update_wallpaper(
        &mut self,
        renderer: &mut GlesRenderer,
        wanted: Option<&Wallpaper>,
        outputs: impl Iterator<Item = (u32, u32)> + Clone,
        wait: bool,
    ) {
        let Some(loaded) = self.wallpaper.update(wanted, outputs, wait) else {
            return;
        };
        self.wallpaper_texture = loaded.and_then(|loaded| {
            let uploading = Instant::now();
            let dims = Size::from((loaded.size.0 as i32, loaded.size.1 as i32));
            let tex = renderer
                .import_memory(&loaded.pixels, Fourcc::Abgr8888, dims, false)
                .map_err(|err| warn!("failed to upload wallpaper texture: {err}"))
                .ok()?;
            loaded.log_uploaded(uploading.elapsed());
            Some(ImportedTexture::from_2d(tex, true))
        });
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
        let (stats, _done) = self.render_internal(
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
    /// winit/windowed EGL), clear color, and optional software cursor texture. The fence signals when
    /// the picture is there; `None` when it is already. `buffer_age` is the swapchain buffer's
    /// age for the damage history, and `is_10bit_target` selects the dithering.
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
    ) -> Result<(FrameStats, Option<Fence>), RenderError> {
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
        let (stats, _done) = self.render_internal(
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
    ) -> Result<(FrameStats, Option<Fence>), RenderError> {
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
    ) -> Result<(FrameStats, Option<Fence>), RenderError> {
        let out_w = physical_size.w.max(1);
        let out_h = physical_size.h.max(1);
        let out_size = Size::<i32, Physical>::from((out_w, out_h));
        let scale = scale.clamp(0.25, 8.0);
        // DRM/KMS GBM scanout FBOs (Transform::Normal) scan out memory row 0 at the top of the
        // monitor, whereas winit EGL windows and flipped ReadPixels (Transform::Flipped180) treat
        // GL NDC +1 as top.
        let flip_y_on_present = matches!(output_transform, Transform::Normal);

        let uploaded = uploads::take_uploaded(renderer);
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

        let gles_frame = GlesFrame {
            graph,
            textures,
            software_cursor_texture,
            clear_color,
            size: (out_w, out_h),
            scale,
            flip_y_on_present,
            buffer_age,
            is_10bit_target,
            uploaded,
        };
        let mut render_res: Result<(), RenderError> = Ok(());
        frame
            .with_context(|gl| {
                let cache = self.gl_cache.clone();
                render_res = self.execute_in_gl(
                    &CachedGl::new(gl, &cache),
                    &gles_frame,
                    &mut stats,
                    readback_out,
                );
            })
            .map_err(|e| RenderError::Backend(format!("gles with_context failed: {e}")))?;

        lap = Instant::now();
        let done = frame
            .finish()
            .map_err(|e| RenderError::Backend(format!("gles finish failed: {e}")))?;
        stats.cpu.finish = lap_time(&mut lap);

        render_res?;
        if let Some(pipe) = self.pipeline.as_mut()
            && !pipe.next_copies.is_empty()
        {
            let cache = self.gl_cache.clone();
            renderer
                .with_context(|gl| {
                    let gl = CachedGl::new(gl, &cache);
                    // SAFETY: the renderer has made its context current.
                    let saved = unsafe { SavedGlState::capture(&gl) };
                    pipe.make_room_for_copies(&gl);
                    // SAFETY: the same.
                    unsafe { saved.restore(&gl) };
                })
                .map_err(|e| RenderError::Backend(format!("gles with_context failed: {e}")))?;
        }
        Ok((stats, done))
    }
}
