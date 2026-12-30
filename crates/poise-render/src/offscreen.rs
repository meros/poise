//! Headless offscreen GLES3 renderer (Mesa `llvmpipe` / surfaceless EGL) backed by Poise's
//! linear `F16` Dual-Kawase `GlesRenderBackend` and `RgbaFrame` PNG readback.

use std::collections::HashMap;
use std::ffi::CStr;

use poise_buffer::Fourcc;
use smithay::backend::egl::native::EGLSurfacelessDisplay;
use smithay::backend::egl::{EGLContext, EGLDevice, EGLDisplay};
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture, ffi};
use smithay::backend::renderer::{Bind, ImportMem, Offscreen};
use smithay::utils::{Buffer as BufferCoord, Size, Transform};
use tracing::info;

use crate::backend::{FrameStats, RenderError};
use crate::gles::{DEFAULT_CLEAR_LINEAR, GlesRenderBackend, ImportedTexture};
use crate::graph::RenderGraph;
use crate::png::RgbaFrame;

/// Offscreen GLES3 compositor renderer backed by Mesa `llvmpipe` (or EGL surfaceless fallback).
///
/// Supports both dynamic target resizing with an internal texture cache (for Tier 2 golden-frame
/// tests and Tier 3 headless PNG capture) and caller-managed texture maps (`render_rgba`).
pub struct OffscreenGlesRenderer {
    pub renderer: GlesRenderer,
    pub backend: GlesRenderBackend,
    target_tex: Option<(Size<i32, BufferCoord>, GlesTexture)>,
    /// Internal texture cache used by [`Self::render_graph`] (headless Tier 3 capture).
    pub textures: HashMap<u64, ImportedTexture>,
    gl_renderer_name: String,
    gl_version_name: String,
}

impl OffscreenGlesRenderer {
    /// Initialize a deterministic software (`llvmpipe`) offscreen GLES3 renderer with dynamic
    /// target sizing.
    pub fn new_software() -> Result<Self, RenderError> {
        let display = create_software_egl_display()?;
        Self::from_display(display, None)
    }

    /// Initialize a deterministic software (`llvmpipe`) offscreen GLES3 renderer with an initial
    /// pre-allocated target size.
    pub fn new_software_sized(width: u32, height: u32) -> Result<Self, RenderError> {
        let display = create_software_egl_display()?;
        Self::from_display(display, Some((width, height)))
    }

    /// Initialize an offscreen GLES3 renderer preferring hardware EGL device when available,
    /// falling back to software `llvmpipe` / surfaceless EGL.
    pub fn new_auto() -> Result<Self, RenderError> {
        let display = create_auto_egl_display()?;
        Self::from_display(display, None)
    }

    /// Initialize an offscreen GLES3 renderer preferring hardware EGL with an initial target size.
    pub fn new_auto_sized(width: u32, height: u32) -> Result<Self, RenderError> {
        let display = create_auto_egl_display()?;
        Self::from_display(display, Some((width, height)))
    }

    /// Initialize on an EGL display the caller made (for example on GBM of a render node, the
    /// way the DRM backend does), with a target of `width` x `height`.
    pub fn from_egl_display_sized(
        display: EGLDisplay,
        width: u32,
        height: u32,
    ) -> Result<Self, RenderError> {
        Self::from_display(display, Some((width, height)))
    }

    fn from_display(
        display: EGLDisplay,
        initial_size: Option<(u32, u32)>,
    ) -> Result<Self, RenderError> {
        let context = EGLContext::new(&display)
            .map_err(|e| RenderError::Backend(format!("EGLContext::new failed: {e}")))?;
        // SAFETY: `context` is freshly created from our headless `EGLDisplay` and uniquely owned
        // by this `GlesRenderer`.
        let mut renderer = unsafe { GlesRenderer::new(context) }
            .map_err(|e| RenderError::Backend(format!("GlesRenderer::new failed: {e}")))?;

        let (gl_renderer_name, gl_version_name) = renderer
            .with_context(|gl| {
                // SAFETY: GL context is current inside `with_context`.
                unsafe {
                    let r_ptr = gl.GetString(ffi::RENDERER);
                    let v_ptr = gl.GetString(ffi::VERSION);
                    let r = if r_ptr.is_null() {
                        "unknown".to_string()
                    } else {
                        CStr::from_ptr(r_ptr.cast()).to_string_lossy().into_owned()
                    };
                    let v = if v_ptr.is_null() {
                        "unknown".to_string()
                    } else {
                        CStr::from_ptr(v_ptr.cast()).to_string_lossy().into_owned()
                    };
                    (r, v)
                }
            })
            .unwrap_or_else(|_| ("unknown".to_string(), "unknown".to_string()));

        info!(
            gl_renderer = %gl_renderer_name,
            gl_version = %gl_version_name,
            "initialized offscreen headless GLES3 renderer"
        );

        let target_tex = if let Some((w, h)) = initial_size {
            let size = Size::<i32, BufferCoord>::from((w.max(1) as i32, h.max(1) as i32));
            let tex: GlesTexture = renderer
                .create_buffer(Fourcc::Abgr8888, size)
                .map_err(|e| {
                    RenderError::Backend(format!("create offscreen target failed: {e}"))
                })?;
            Some((size, tex))
        } else {
            None
        };

        Ok(Self {
            renderer,
            backend: GlesRenderBackend::new(),
            target_tex,
            textures: HashMap::new(),
            gl_renderer_name,
            gl_version_name,
        })
    }

    #[must_use]
    pub fn gl_renderer_name(&self) -> &str {
        &self.gl_renderer_name
    }

    #[must_use]
    pub fn gl_version_name(&self) -> &str {
        &self.gl_version_name
    }

    #[must_use]
    pub fn backend(&self) -> &GlesRenderBackend {
        &self.backend
    }

    pub fn backend_mut(&mut self) -> &mut GlesRenderBackend {
        &mut self.backend
    }

    /// Upload an RGBA8 pixel buffer into the internal texture cache keyed by `buffer_id`.
    ///
    /// Opacity is respected per draw op from `BufferHandle::opaque`.
    pub fn import_rgba(
        &mut self,
        buffer_id: u64,
        width: u32,
        height: u32,
        rgba_bytes: &[u8],
    ) -> Result<(), RenderError> {
        let tex = self.import_texture(rgba_bytes, width, height, false)?;
        self.textures.insert(buffer_id, tex);
        Ok(())
    }

    /// Upload an RGBA8 pixel buffer and return a standalone 2D `ImportedTexture`.
    pub fn import_texture(
        &mut self,
        rgba: &[u8],
        width: u32,
        height: u32,
        opaque: bool,
    ) -> Result<ImportedTexture, RenderError> {
        let tex = self
            .renderer
            .import_memory(
                rgba,
                Fourcc::Abgr8888,
                Size::from((width as i32, height as i32)),
                false,
            )
            .map_err(|e| RenderError::Backend(format!("import_memory failed: {e}")))?;
        Ok(ImportedTexture::from_2d(tex, opaque))
    }

    pub fn remove_texture(&mut self, buffer_id: u64) {
        self.textures.remove(&buffer_id);
    }

    fn ensure_target(&mut self, width: u32, height: u32) -> Result<&mut GlesTexture, RenderError> {
        let want = Size::<i32, BufferCoord>::from((width.max(1) as i32, height.max(1) as i32));
        let recreate = self.target_tex.as_ref().is_none_or(|(sz, _)| *sz != want);
        if recreate {
            let tex: GlesTexture = self
                .renderer
                .create_buffer(Fourcc::Abgr8888, want)
                .map_err(|e| {
                    RenderError::Backend(format!("create offscreen target failed: {e}"))
                })?;
            self.target_tex = Some((want, tex));
        }
        Ok(&mut self.target_tex.as_mut().expect("target_tex allocated").1)
    }

    /// Render `graph` using the internal texture cache and return `(RgbaFrame, FrameStats)`.
    pub fn render_graph(
        &mut self,
        graph: &RenderGraph,
    ) -> Result<(RgbaFrame, FrameStats), RenderError> {
        let w = graph.output_rect.w.round().max(1.0) as u32;
        let h = graph.output_rect.h.round().max(1.0) as u32;
        self.ensure_target(w, h)?;
        let target_tex = &mut self.target_tex.as_mut().expect("target_tex").1;
        let mut target = self
            .renderer
            .bind(target_tex)
            .map_err(|e| RenderError::Backend(format!("bind offscreen target failed: {e}")))?;
        let (stats, pixels) = self.backend.render_into_frame_with_readback(
            &mut self.renderer,
            &mut target,
            graph,
            &self.textures,
        )?;
        let frame = RgbaFrame::from_rgba(w, h, pixels)
            .map_err(|e| RenderError::Backend(format!("rgba readback size mismatch: {e}")))?;
        Ok((frame, stats))
    }

    /// Render `graph` the way the DRM backend does a frame: into the target, with no readback,
    /// waiting for the GPU at the end as DRM does without an explicit fence.
    pub fn render_frame(
        &mut self,
        graph: &RenderGraph,
        textures: &HashMap<u64, ImportedTexture>,
    ) -> Result<FrameStats, RenderError> {
        let scale = graph.kms_plan.scale.clamp(0.25, 8.0);
        let w = (graph.output_rect.w * scale).round().max(1.0) as u32;
        let h = (graph.output_rect.h * scale).round().max(1.0) as u32;
        self.ensure_target(w, h)?;
        let target_tex = &mut self.target_tex.as_mut().expect("target_tex").1;
        let mut target = self
            .renderer
            .bind(target_tex)
            .map_err(|e| RenderError::Backend(format!("bind offscreen target failed: {e}")))?;
        let (stats, done) = self.backend.render_output_frame_with_options(
            &mut self.renderer,
            &mut target,
            graph,
            textures,
            Size::from((w as i32, h as i32)),
            scale,
            Transform::Normal,
            DEFAULT_CLEAR_LINEAR,
            None,
            1,
            false,
        )?;
        drop(target);
        let _ = done.map(|fence| fence.wait());
        Ok(stats)
    }

    /// Render `graph` with an external texture map and return `(FrameStats, RgbaFrame)`.
    pub fn render_rgba(
        &mut self,
        graph: &RenderGraph,
        textures: &HashMap<u64, ImportedTexture>,
    ) -> Result<(FrameStats, RgbaFrame), RenderError> {
        self.render_rgba_with_age(graph, textures, 1)
    }

    /// Render `graph` with an explicit swapchain `buffer_age` (`0` = fresh/unknown, `1` = last
    /// frame, `2` = double-buffered, `3` = triple-buffered) and return `(FrameStats, RgbaFrame)`.
    pub fn render_rgba_with_age(
        &mut self,
        graph: &RenderGraph,
        textures: &HashMap<u64, ImportedTexture>,
        buffer_age: u8,
    ) -> Result<(FrameStats, RgbaFrame), RenderError> {
        let scale = graph.kms_plan.scale.clamp(0.25, 8.0);
        let w = (graph.output_rect.w * scale).round().max(1.0) as u32;
        let h = (graph.output_rect.h * scale).round().max(1.0) as u32;
        self.ensure_target(w, h)?;
        let target_tex = &mut self.target_tex.as_mut().expect("target_tex").1;
        let mut target = self
            .renderer
            .bind(target_tex)
            .map_err(|e| RenderError::Backend(format!("bind offscreen target failed: {e}")))?;
        let (stats, pixels) = self.backend.render_into_frame_with_readback_and_age(
            &mut self.renderer,
            &mut target,
            graph,
            textures,
            buffer_age,
        )?;
        let frame = RgbaFrame::from_rgba(w, h, pixels)
            .map_err(|e| RenderError::Backend(format!("rgba readback size mismatch: {e}")))?;
        Ok((stats, frame))
    }
}

fn create_software_egl_display() -> Result<EGLDisplay, RenderError> {
    if let Ok(devices) = EGLDevice::enumerate() {
        for dev in devices {
            if dev.is_software()
                && let Ok(disp) = unsafe { EGLDisplay::new(dev) }
            {
                return Ok(disp);
            }
        }
    }
    unsafe { EGLDisplay::new(EGLSurfacelessDisplay) }
        .map_err(|e| RenderError::Backend(format!("software EGLDisplay init failed: {e}")))
}

fn create_auto_egl_display() -> Result<EGLDisplay, RenderError> {
    if let Ok(devices) = EGLDevice::enumerate() {
        let devs: Vec<EGLDevice> = devices.collect();
        // Prefer hardware render device if accessible, else software llvmpipe.
        for dev in devs.iter().filter(|d| !d.is_software()) {
            if let Ok(disp) = unsafe { EGLDisplay::new(dev.clone()) } {
                return Ok(disp);
            }
        }
        for dev in devs.into_iter().filter(EGLDevice::is_software) {
            if let Ok(disp) = unsafe { EGLDisplay::new(dev) } {
                return Ok(disp);
            }
        }
    }
    unsafe { EGLDisplay::new(EGLSurfacelessDisplay) }
        .map_err(|e| RenderError::Backend(format!("EGLDisplay init failed: {e}")))
}

#[cfg(test)]
mod tests;
