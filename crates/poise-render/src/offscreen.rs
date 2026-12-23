//! Headless offscreen GLES3 renderer (Mesa `llvmpipe` / surfaceless EGL) backed by Poise's
//! linear `F16` Dual-Kawase `GlesRenderBackend` and `RgbaFrame` PNG readback.

use std::collections::HashMap;
use std::ffi::CStr;

use smithay::backend::allocator::Fourcc;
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

    /// Alias for [`Self::new_auto`] matching headless harness naming.
    pub fn new_headless() -> Result<Self, RenderError> {
        Self::new_auto()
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

    pub fn clear_textures(&mut self) {
        self.textures.clear();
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
        let (stats, sync) = self.backend.render_output_frame_with_options(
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
        let _ = sync.wait();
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
mod tests {
    use poise_math::{LinearRgba, Oklch, Rect, Squircle};
    use poise_scene::{
        BufferHandle, EffectShape, SceneGraph, SceneNodeKind, SurfaceEffectShapeState,
    };
    use poise_wm::{LayerEffects, Wallpaper};

    use super::*;

    fn make_checkerboard_rgba(width: u32, height: u32, tile: u32) -> Vec<u8> {
        let mut buf = vec![0u8; (width * height * 4) as usize];
        for y in 0..height {
            for x in 0..width {
                let dark = ((x / tile) + (y / tile)) % 2 == 0;
                let idx = ((y * width + x) * 4) as usize;
                if dark {
                    buf[idx] = 28;
                    buf[idx + 1] = 36;
                    buf[idx + 2] = 68;
                    buf[idx + 3] = 255;
                } else {
                    buf[idx] = 242;
                    buf[idx + 1] = 196;
                    buf[idx + 2] = 96;
                    buf[idx + 3] = 255;
                }
            }
        }
        buf
    }

    fn make_solid_rgba(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
        let mut buf = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..(width * height) {
            buf.extend_from_slice(&rgba);
        }
        buf
    }

    fn region_luma_mean(img: &RgbaFrame, x0: u32, y0: u32, x1: u32, y1: u32) -> f32 {
        let sum: f32 = (y0..y1)
            .flat_map(|y| (x0..x1).map(move |x| (x, y)))
            .map(|(x, y)| img.luma(x, y))
            .sum();
        sum / ((x1 - x0) * (y1 - y0)) as f32
    }

    fn region_luma_variance(img: &RgbaFrame, x0: u32, y0: u32, x1: u32, y1: u32) -> f32 {
        let mut vals = Vec::new();
        for y in y0..y1 {
            for x in x0..x1 {
                vals.push(img.luma(x, y));
            }
        }
        let mean = vals.iter().sum::<f32>() / (vals.len().max(1) as f32);
        vals.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / (vals.len().max(1) as f32)
    }

    #[test]
    fn llvmpipe_liquid_glass_blur_refraction_bezel_feather_and_alpha() {
        let width = 320u32;
        let height = 200u32;
        let output = Rect::new(0.0, 0.0, width as f32, height as f32);

        let mut offscreen =
            OffscreenGlesRenderer::new_software_sized(width, height).expect("llvmpipe EGL init");
        let checker = make_checkerboard_rgba(width, height, 8);
        let bg_tex = offscreen
            .import_texture(&checker, width, height, true)
            .expect("upload checkerboard");
        let mut textures = HashMap::new();
        textures.insert(1u64, bg_tex);

        let mut scene = SceneGraph::new();
        let bg_surf = scene.surfaces.create_surface();
        scene.surfaces.commit_buffer(
            bg_surf,
            Some(BufferHandle {
                id: 1,
                width,
                height,
                opaque: true,
                generation: 1,
            }),
            vec![],
        );
        let bg_node = scene.add_node(
            scene.root,
            SceneNodeKind::SurfaceInstance {
                surface: bg_surf,
                window: None,
                use_frozen_snapshot: false,
            },
            output,
        );
        scene.get_mut(bg_node).unwrap().z_index = 10;

        // Baseline frame with no glass overlay.
        let bare_graph = RenderGraph::compile(&scene, output, vec![output]);
        let (_, bare_img) = offscreen
            .render_rgba(&bare_graph, &textures)
            .expect("render bare backdrop");
        let bare_var = region_luma_variance(&bare_img, 120, 80, 200, 120);
        assert!(
            bare_var > 0.05,
            "checkerboard baseline should have high variance, got {bare_var}"
        );

        // Add swaypplet-style Liquid Glass layer surface.
        let mut fx = LayerEffects::default();
        fx.apply_directives(
            "liquid_glass enable; liquid_glass_surface convex_squircle; liquid_glass_refraction 1.50; \
             liquid_glass_frost 0.75; liquid_glass_frost_radius 18.0; liquid_glass_bezel 18.0; \
             liquid_glass_thickness 54.0; liquid_glass_specular 0.30; liquid_glass_shine 550; \
             liquid_glass_fill_color #32302f; liquid_glass_fill_alpha 0.30",
        )
        .expect("valid directives");
        scene.layer_effects.insert("swaypplet-bar".to_string(), fx);

        // The client's own buffer, which shows nothing: only its glass is under test.
        let clear = offscreen
            .import_texture(&[0u8; 240 * 120 * 4], 240, 120, false)
            .expect("upload clear buffer");
        textures.insert(2u64, clear);
        let glass_surf = scene.surfaces.create_surface();
        scene.surfaces.commit_buffer(
            glass_surf,
            Some(BufferHandle {
                id: 2,
                width: 240,
                height: 120,
                opaque: false,
                generation: 1,
            }),
            vec![],
        );
        scene
            .surfaces
            .set_layer_namespace(glass_surf, Some("swaypplet-bar".to_string()));
        scene.surfaces.set_effect_shape(
            glass_surf,
            SurfaceEffectShapeState::Explicit(vec![EffectShape {
                rect: Rect::new(0.0, 0.0, 240.0, 120.0),
                radii: [24.0; 4],
                feather: 0.0,
            }]),
        );
        let layer_node = scene.add_node(
            scene.root,
            SceneNodeKind::LayerSurface {
                surface: glass_surf,
                namespace: "swaypplet-bar".to_string(),
            },
            Rect::new(40.0, 40.0, 240.0, 120.0),
        );
        scene.get_mut(layer_node).unwrap().z_index = 600;

        let glass_graph = RenderGraph::compile(&scene, output, vec![output]);
        let (stats, glass_img) = offscreen
            .render_rgba(&glass_graph, &textures)
            .expect("render liquid glass");
        assert_eq!(stats.liquid_glass_passes, 1);

        // 1. Outside shape: pixel-identical crisp backdrop preserved.
        assert_eq!(glass_img.pixel(10, 10), bare_img.pixel(10, 10));
        // 2. Corner inside bounding box (42, 42) but outside r=24 rounded corner: unblurred backdrop!
        assert_eq!(glass_img.pixel(42, 42), bare_img.pixel(42, 42));

        // 3. Center interior: Dual-Kawase blur dramatically smooths checkerboard variance.
        let center_var = region_luma_variance(&glass_img, 120, 80, 200, 120);
        assert!(
            center_var < bare_var * 0.25,
            "Dual-Kawase frost should strongly smooth interior variance: bare={bare_var:.4}, glass={center_var:.4}"
        );

        // 4. `shine` is the highlight's exponent, `specular` its strength: without strength the
        // exponent changes nothing (it once drew a white outline).
        let mut with = |directives: &str| {
            let mut fx = scene.layer_effects["swaypplet-bar"].clone();
            fx.apply_directives(directives).unwrap();
            let mut scene = scene.clone();
            scene.layer_effects.insert("swaypplet-bar".to_string(), fx);
            let graph = RenderGraph::compile(&scene, output, vec![output]);
            offscreen.render_rgba(&graph, &textures).unwrap().1
        };
        let dull = with("liquid_glass_specular 0; liquid_glass_shine 1");
        let exponent_only = with("liquid_glass_specular 0; liquid_glass_shine 4096");
        assert_eq!(dull.data, exponent_only.data);
        let wide = with("liquid_glass_specular 0.3; liquid_glass_shine 20");
        let mean = |img: &RgbaFrame| region_luma_mean(img, 40, 40, 280, 160);
        assert!(mean(&wide) > mean(&dull) + 0.01, "specular adds light");
        assert!(
            mean(&wide) > mean(&glass_img) + 0.01,
            "a higher exponent makes the highlight smaller"
        );

        // 5. wlrfx v2 feathered shape: edge fades smoothly toward bare backdrop.
        scene.surfaces.set_effect_shape(
            glass_surf,
            SurfaceEffectShapeState::Explicit(vec![EffectShape {
                rect: Rect::new(0.0, 0.0, 240.0, 120.0),
                radii: [24.0; 4],
                feather: 28.0,
            }]),
        );
        let feather_graph = RenderGraph::compile(&scene, output, vec![output]);
        let (_, feather_img) = offscreen
            .render_rgba(&feather_graph, &textures)
            .expect("render feathered glass");
        // Near the outer boundary (y=42), feathered variance stays closer to crisp backdrop than interior.
        let edge_diff: f32 = (120..200)
            .map(|x| (feather_img.luma(x, 42) - bare_img.luma(x, 42)).abs())
            .sum::<f32>()
            / 80.0;
        let hard_edge_diff: f32 = (120..200)
            .map(|x| (glass_img.luma(x, 42) - bare_img.luma(x, 42)).abs())
            .sum::<f32>()
            / 80.0;
        assert!(
            edge_diff < hard_edge_diff * 0.5,
            "v2 feather should soften effect near outline: feathered_diff={edge_diff:.3}, hard_diff={hard_edge_diff:.3}"
        );

        // 6. wp_alpha_modifier_v1 = 0.0 removes glass cleanly without leaving artifacts.
        scene.surfaces.set_alpha_multiplier(glass_surf, 0.0);
        let zero_graph = RenderGraph::compile(&scene, output, vec![output]);
        let (_, zero_img) = offscreen
            .render_rgba(&zero_graph, &textures)
            .expect("render alpha=0 glass");
        assert_eq!(zero_img.data, bare_img.data);
    }

    #[test]
    fn llvmpipe_liquid_glass_photochromic_adapts_over_bright_backdrop() {
        let width = 256u32;
        let height = 128u32;
        let output = Rect::new(0.0, 0.0, width as f32, height as f32);

        let mut offscreen =
            OffscreenGlesRenderer::new_software_sized(width, height).expect("llvmpipe EGL init");
        let mut textures = HashMap::new();
        // The client's own buffer, which shows nothing: only its glass is under test.
        let clear = offscreen
            .import_texture(&[0u8; 216 * 88 * 4], 216, 88, false)
            .expect("upload clear buffer");
        textures.insert(1u64, clear);

        let render_with_photochromic = |offscreen: &mut OffscreenGlesRenderer, photo: f32| {
            let mut scene = SceneGraph::new();
            // Bright white left half, dark slate right half.
            let left = scene.add_node(
                scene.root,
                SceneNodeKind::SolidRect {
                    color: LinearRgba::WHITE,
                },
                Rect::new(0.0, 0.0, 128.0, 128.0),
            );
            scene.get_mut(left).unwrap().z_index = 10;
            let right = scene.add_node(
                scene.root,
                SceneNodeKind::SolidRect {
                    color: LinearRgba::new(0.01, 0.012, 0.018, 1.0),
                },
                Rect::new(128.0, 0.0, 128.0, 128.0),
            );
            scene.get_mut(right).unwrap().z_index = 10;

            let mut fx = LayerEffects::default();
            fx.apply_directives(&format!(
                "liquid_glass enable; liquid_glass_surface droplet; liquid_glass_photochromic {photo}; \
                 liquid_glass_frost 0.6; liquid_glass_frost_radius 12; liquid_glass_absorb 0.05; \
                 liquid_glass_fill_color none; liquid_glass_fill_alpha 0.0; liquid_glass_specular 0.2"
            ))
            .unwrap();
            scene.layer_effects.insert("swaypplet-osd".to_string(), fx);

            let surf = scene.surfaces.create_surface();
            scene.surfaces.commit_buffer(
                surf,
                Some(BufferHandle {
                    id: 1,
                    width: 216,
                    height: 88,
                    opaque: false,
                    generation: 1,
                }),
                vec![],
            );
            scene.surfaces.set_effect_shape(
                surf,
                SurfaceEffectShapeState::Explicit(vec![EffectShape {
                    rect: Rect::new(0.0, 0.0, 216.0, 88.0),
                    radii: [18.0; 4],
                    feather: 0.0,
                }]),
            );
            let node = scene.add_node(
                scene.root,
                SceneNodeKind::LayerSurface {
                    surface: surf,
                    namespace: "swaypplet-osd".to_string(),
                },
                Rect::new(20.0, 20.0, 216.0, 88.0),
            );
            scene.get_mut(node).unwrap().z_index = 600;

            let graph = RenderGraph::compile(&scene, output, vec![output]);
            offscreen
                .render_rgba(&graph, &textures)
                .expect("render droplet photochromic")
                .1
        };

        let img_off = render_with_photochromic(&mut offscreen, 0.0);
        let img_on = render_with_photochromic(&mut offscreen, 0.75);

        let bright_drop = img_off.luma(64, 64) - img_on.luma(64, 64);
        let dark_drop = (img_off.luma(192, 64) - img_on.luma(192, 64)).abs();
        assert!(
            bright_drop > 0.15,
            "photochromic glass should darken bright white backdrop: drop={bright_drop:.3}"
        );
        assert!(
            dark_drop < 0.05,
            "photochromic glass should barely touch dark backdrop: drop={dark_drop:.3}"
        );
    }

    #[test]
    fn llvmpipe_solid_color_wallpaper_fills_the_output() {
        let mut offscreen = OffscreenGlesRenderer::new_software_sized(64, 48).expect("llvmpipe");
        let scene = SceneGraph::new();
        let output = Rect::new(0.0, 0.0, 64.0, 48.0);
        let graph = RenderGraph::compile(&scene, output, vec![output]);
        let mut render = |wallpaper: Option<Wallpaper>| {
            offscreen.backend.ensure_wallpaper(
                &mut offscreen.renderer,
                wallpaper.as_ref(),
                std::iter::empty(),
            );
            offscreen.render_rgba(&graph, &HashMap::new()).unwrap().1
        };

        let teal = render(Some(Wallpaper::Color([20, 120, 110])));
        for (x, y) in [(0, 0), (63, 0), (32, 24), (0, 47), (63, 47)] {
            let [r, g, b, _] = teal.pixel(x, y);
            for (got, want) in [(r, 20u8), (g, 120), (b, 110)] {
                assert!(
                    got.abs_diff(want) <= 1,
                    "({x}, {y}): {:?}",
                    teal.pixel(x, y)
                );
            }
        }
        let black = render(Some(Wallpaper::Color([0, 0, 0])));
        assert_eq!(black.pixel(32, 24)[..3], [0, 0, 0]);
    }

    /// A card painted in the key colour with content on it: the paint goes, the content stays, and
    /// a surface without glass is left alone.
    #[test]
    fn llvmpipe_fill_key_is_taken_out_of_the_clients_buffer() {
        let output = Rect::new(0.0, 0.0, 128.0, 64.0);
        let mut offscreen = OffscreenGlesRenderer::new_software_sized(128, 64).expect("llvmpipe");
        // #32302f at alpha 0.5, premultiplied; the right half is an opaque tile over it.
        let mut card = Vec::new();
        for i in 0..128 * 64 {
            let tile = i % 128 >= 64;
            card.extend_from_slice(&if tile {
                [40, 200, 90, 255]
            } else {
                [25, 24, 24, 128]
            });
        }
        let mut textures = HashMap::new();
        textures.insert(1, offscreen.import_texture(&card, 128, 64, false).unwrap());

        let mut render = |directives: &str| {
            let mut scene = SceneGraph::new();
            let mut fx = LayerEffects::default();
            fx.apply_directives(directives).unwrap();
            scene.layer_effects.insert("card".to_string(), fx);
            let surf = scene.surfaces.create_surface();
            let buffer = BufferHandle {
                id: 1,
                width: 128,
                height: 64,
                opaque: false,
                generation: 1,
            };
            scene.surfaces.commit_buffer(surf, Some(buffer), vec![]);
            // No cards: only the client's own pixels are drawn.
            scene
                .surfaces
                .set_effect_shape(surf, SurfaceEffectShapeState::Explicit(vec![]));
            scene.add_node(
                scene.root,
                SceneNodeKind::LayerSurface {
                    surface: surf,
                    namespace: "card".to_string(),
                },
                output,
            );
            let graph = RenderGraph::compile(&scene, output, vec![output]);
            let img = offscreen.render_rgba(&graph, &textures).unwrap().1;
            (img.pixel(32, 32), img.pixel(96, 32))
        };

        let key = "liquid_glass_fill_key #32302f; liquid_glass_fill_key_alpha 0.5";
        let (keyed, tile) = render(&format!("liquid_glass enable; {key}"));
        let (painted, plain_tile) = render("liquid_glass enable");
        let (no_glass, _) = render(&format!("blur enable; {key}"));
        let bare = {
            let graph = RenderGraph::compile(&SceneGraph::new(), output, vec![output]);
            let img = offscreen.render_rgba(&graph, &textures).unwrap().1;
            img.pixel(32, 32)
        };
        assert_eq!(keyed, bare);
        assert_ne!(painted, bare);
        assert_eq!(no_glass, painted);
        assert_eq!(tile, plain_tile);
    }

    #[test]
    fn llvmpipe_c2_squircle_window_clipping_oklch_borders_and_png_encoding() {
        let width = 320u32;
        let height = 200u32;
        let output = Rect::new(0.0, 0.0, width as f32, height as f32);

        let mut offscreen =
            OffscreenGlesRenderer::new_software_sized(width, height).expect("llvmpipe EGL init");
        let client_rgba = make_solid_rgba(232, 112, [40, 210, 175, 255]);
        let client_tex = offscreen
            .import_texture(&client_rgba, 232, 112, true)
            .expect("upload client surface");
        let mut textures = HashMap::new();
        textures.insert(7u64, client_tex);

        let mut scene = SceneGraph::new();
        // Oklch focused window border (vivid sky blue)
        let border_color = Oklch::new(0.74, 0.14, 235.0, 1.0).to_linear_rgba();
        let border_node = scene.add_node(
            scene.root,
            SceneNodeKind::SolidRect {
                color: border_color,
            },
            Rect::new(40.0, 40.0, 240.0, 120.0),
        );
        {
            let bn = scene.get_mut(border_node).unwrap();
            bn.z_index = 10;
            bn.clip = Some(Squircle::smooth(24.0));
        }

        // Inset client surface with C^2 squircle clip
        let surf = scene.surfaces.create_surface();
        scene.surfaces.commit_buffer(
            surf,
            Some(BufferHandle {
                id: 7,
                width: 232,
                height: 112,
                opaque: true,
                generation: 1,
            }),
            vec![],
        );
        let surf_node = scene.add_node(
            scene.root,
            SceneNodeKind::SurfaceInstance {
                surface: surf,
                window: None,
                use_frozen_snapshot: false,
            },
            Rect::new(44.0, 44.0, 232.0, 112.0),
        );
        {
            let sn = scene.get_mut(surf_node).unwrap();
            sn.z_index = 11;
            sn.clip = Some(Squircle::smooth(20.0));
        }

        let graph = RenderGraph::compile(&scene, output, vec![output]);
        let (_, img) = offscreen
            .render_rgba(&graph, &textures)
            .expect("render squircle window");

        // Top-left corner (41, 41) inside bounding rect is clipped away to dark background!
        let corner = img.pixel(41, 41);
        assert!(
            corner[0] < 35 && corner[1] < 40 && corner[2] < 55,
            "expected clipped dark corner, got {corner:?}"
        );

        // Top border center (160, 41) renders the Oklch blue border (b > r).
        let border_px = img.pixel(160, 41);
        assert!(
            border_px[2] > 180 && border_px[2] > border_px[0] + 50,
            "expected Oklch sky-blue border, got {border_px:?}"
        );

        // Window interior (160, 100) renders the teal client buffer (g ~ 210, b ~ 175).
        let center_px = img.pixel(160, 100);
        assert!(
            center_px[1] > 195 && center_px[2] > 160 && center_px[0] < 65,
            "expected teal client interior, got {center_px:?}"
        );

        // Pure-Rust PNG encoder outputs valid PNG signature + IHDR + IDAT + IEND.
        let png = img.encode_png();
        assert_eq!(&png[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
        assert!(png.windows(4).any(|w| w == b"IHDR"));
        assert!(png.windows(4).any(|w| w == b"IDAT"));
        assert!(png.windows(4).any(|w| w == b"IEND"));
    }

    #[test]
    fn offscreen_crossfade_1to1_shrink_preserves_sharpness_overhang_and_no_double_darken() {
        let mut offscreen = OffscreenGlesRenderer::new_software_sized(320, 200)
            .expect("software EGL context available");
        let output = Rect::new(0.0, 0.0, 320.0, 200.0);
        let mut scene = SceneGraph::new();
        let mut textures = HashMap::new();

        // Bright wallpaper-like backdrop so double-darkening or wallpaper bleed is unmistakably visible.
        let bg = scene.add_node(
            scene.root,
            SceneNodeKind::SolidRect {
                color: LinearRgba::new(0.8, 0.8, 0.8, 1.0),
            },
            output,
        );
        scene.get_mut(bg).unwrap().z_index = -10;

        // Old frame (320x200): translucent 0.85-alpha blue-grey (Alacritty-like), right half bright green
        // so we can verify exact 1:1 pixels in the shrinking overhang [160..240].
        let mut old_rgba = vec![0u8; 320 * 200 * 4];
        for y in 0..200 {
            for x in 0..320 {
                let i = (y * 320 + x) * 4;
                if x < 160 {
                    // Premultiplied ~0.85 alpha dark blue
                    old_rgba[i..i + 4].copy_from_slice(&[20, 40, 120, 217]);
                } else {
                    // Premultiplied opaque emerald green in right half
                    old_rgba[i..i + 4].copy_from_slice(&[30, 210, 80, 255]);
                }
            }
        }
        // New frame (160x200): identical translucent 0.85-alpha dark blue so blending old & new at
        // blend=0.5 MUST produce the EXACT same pixel as either frame alone (zero double-darkening!).
        let mut new_rgba = vec![0u8; 160 * 200 * 4];
        for px in new_rgba.chunks_exact_mut(4) {
            px.copy_from_slice(&[20, 40, 120, 217]);
        }

        textures.insert(
            10,
            offscreen
                .import_texture(&old_rgba, 320, 200, false)
                .expect("import old"),
        );
        textures.insert(
            11,
            offscreen
                .import_texture(&new_rgba, 160, 200, false)
                .expect("import new"),
        );

        let surf = scene.surfaces.create_surface();
        let old_buf = BufferHandle {
            id: 10,
            width: 320,
            height: 200,
            opaque: false,
            generation: 1,
        };
        let new_buf = BufferHandle {
            id: 11,
            width: 160,
            height: 200,
            opaque: false,
            generation: 2,
        };
        scene.surfaces.commit_buffer(surf, Some(new_buf), vec![]);

        // Baseline: single SurfaceInstance with new_buf alone on the same bright backdrop.
        let base_node = scene.add_node(
            scene.root,
            SceneNodeKind::SurfaceInstance {
                surface: surf,
                window: None,
                use_frozen_snapshot: false,
            },
            Rect::new(0.0, 0.0, 160.0, 200.0),
        );
        let (_, baseline_img) = offscreen
            .render_rgba(
                &RenderGraph::compile(&scene, output, vec![output]),
                &textures,
            )
            .expect("render baseline");
        let expected_overlap = baseline_img.pixel(80, 100);
        scene.remove_node(base_node);

        // Mid-shrink CrossfadeSurface at 240x200, blend = 0.5.
        let node = scene.add_node(
            scene.root,
            SceneNodeKind::CrossfadeSurface {
                surface: surf,
                window: None,
                params: Box::new(poise_scene::CrossfadeParams {
                    old_buffer: old_buf,
                    old_src_rect: None,
                    old_logical_size: (320.0, 200.0),
                    blend: 0.5,
                    edge_fill_color: None,
                    edge_fill_alpha: 0.0,
                }),
            },
            Rect::new(0.0, 0.0, 240.0, 200.0),
        );
        let (_, img) = offscreen
            .render_rgba(
                &RenderGraph::compile(&scene, output, vec![output]),
                &textures,
            )
            .expect("render shrink crossfade");

        // 1. Overlap region (x=80): MUST match baseline within 2 levels (zero double-darkening!).
        let overlap_px = img.pixel(80, 100);
        for c in 0..3 {
            assert!(
                (i16::from(overlap_px[c]) - i16::from(expected_overlap[c])).abs() <= 2,
                "translucent overlap double-darkened: got {overlap_px:?}, expected {expected_overlap:?}"
            );
        }

        // 2. Shrinking overhang (x=200, outside new 160px width): before the fade starts it MUST
        // show crisp 1:1 green from old!
        if let Some(n) = scene.get_mut(node)
            && let SceneNodeKind::CrossfadeSurface { ref mut params, .. } = n.kind
        {
            params.blend = 0.0;
        }
        let (_, img) = offscreen
            .render_rgba(
                &RenderGraph::compile(&scene, output, vec![output]),
                &textures,
            )
            .expect("render shrink before the fade");
        let overhang_px = img.pixel(200, 100);
        assert!(
            overhang_px[1] > 190 && overhang_px[0] < 50 && overhang_px[2] < 100,
            "shrink overhang must draw crisp 1:1 old green pixels, got {overhang_px:?}"
        );
    }

    #[test]
    fn offscreen_crossfade_grow_fills_unpainted_white_overhang_with_gpu_sampled_edge_color() {
        let mut offscreen = OffscreenGlesRenderer::new_software_sized(320, 200)
            .expect("software EGL context available");
        let output = Rect::new(0.0, 0.0, 320.0, 200.0);
        let mut scene = SceneGraph::new();
        let mut textures = HashMap::new();

        // Old frame (160x200): Spotify-like dark slate #181c24.
        let mut old_rgba = vec![0u8; 160 * 200 * 4];
        for px in old_rgba.chunks_exact_mut(4) {
            px.copy_from_slice(&[0x18, 0x1c, 0x24, 0xff]);
        }
        // New frame (320x200): left half dark slate, right half bright white unpainted strip!
        let mut new_rgba = vec![0u8; 320 * 200 * 4];
        for y in 0..200 {
            for x in 0..320 {
                let i = (y * 320 + x) * 4;
                if x < 160 {
                    new_rgba[i..i + 4].copy_from_slice(&[0x18, 0x1c, 0x24, 0xff]);
                } else {
                    new_rgba[i..i + 4].copy_from_slice(&[255, 255, 255, 255]);
                }
            }
        }

        textures.insert(
            20,
            offscreen
                .import_texture(&old_rgba, 160, 200, true)
                .expect("import old"),
        );
        textures.insert(
            21,
            offscreen
                .import_texture(&new_rgba, 320, 200, true)
                .expect("import new"),
        );

        let surf = scene.surfaces.create_surface();
        let old_buf = BufferHandle {
            id: 20,
            width: 160,
            height: 200,
            opaque: true,
            generation: 1,
        };
        let new_buf = BufferHandle {
            id: 21,
            width: 320,
            height: 200,
            opaque: true,
            generation: 2,
        };
        scene.surfaces.commit_buffer(surf, Some(new_buf), vec![]);

        // Grow mid-flight before the new frame fades in, with `edge_fill_color: None` (forces GPU
        // 32x32 edge sampling path!) and `edge_fill_alpha: 1.0`.
        let node = scene.add_node(
            scene.root,
            SceneNodeKind::CrossfadeSurface {
                surface: surf,
                window: None,
                params: Box::new(poise_scene::CrossfadeParams {
                    old_buffer: old_buf,
                    old_src_rect: None,
                    old_logical_size: (160.0, 200.0),
                    blend: 0.0,
                    edge_fill_color: None,
                    edge_fill_alpha: 1.0,
                }),
            },
            Rect::new(0.0, 0.0, 260.0, 200.0),
        );
        let (_, img_filled) = offscreen
            .render_rgba(
                &RenderGraph::compile(&scene, output, vec![output]),
                &textures,
            )
            .expect("render grow filled");

        // Newly exposed strip at x=220 MUST be dark slate (~24, 28, 36), NOT white!
        let strip_px = img_filled.pixel(220, 100);
        assert!(
            strip_px[0] < 45 && strip_px[1] < 48 && strip_px[2] < 55,
            "grow overhang must be covered by GPU-sampled dark edge color, got {strip_px:?}"
        );

        // Once the new frame has faded in (`blend = 1.0`), the live new content shows through.
        if let Some(n) = scene.get_mut(node)
            && let SceneNodeKind::CrossfadeSurface { ref mut params, .. } = n.kind
        {
            params.blend = 1.0;
        }
        let (_, img_live) = offscreen
            .render_rgba(
                &RenderGraph::compile(&scene, output, vec![output]),
                &textures,
            )
            .expect("render grow live");
        let live_px = img_live.pixel(220, 100);
        assert!(
            live_px[0] > 240 && live_px[1] > 240 && live_px[2] > 240,
            "live new surface must show once edge fill drops, got {live_px:?}"
        );
    }

    #[test]
    fn offscreen_crossfade_mixed_sign_draws_both_one_to_one_and_fills_the_rest() {
        let mut offscreen = OffscreenGlesRenderer::new_software_sized(320, 240)
            .expect("software EGL context available");
        let output = Rect::new(0.0, 0.0, 320.0, 240.0);
        let mut scene = SceneGraph::new();
        let mut textures = HashMap::new();

        // Bright magenta background so any uncovered corner stands out immediately.
        let bg = scene.add_node(
            scene.root,
            SceneNodeKind::SolidRect {
                color: LinearRgba::new(1.0, 0.0, 1.0, 1.0),
            },
            output,
        );
        scene.get_mut(bg).unwrap().z_index = -10;

        // Wide-short old (300x100) blue with a red column at x = 10 -> narrow-tall new (120x220)
        // green, in a 210x160 clip at (20, 20).
        let mut old_rgba = [20u8, 80, 220, 255].repeat(300 * 100);
        for y in 0..100 {
            old_rgba[(y * 300 + 10) * 4..(y * 300 + 11) * 4].copy_from_slice(&[230, 20, 20, 255]);
        }
        let new_rgba = [20u8, 220, 80, 255].repeat(120 * 220);
        textures.insert(
            30,
            offscreen
                .import_texture(&old_rgba, 300, 100, true)
                .expect("import old"),
        );
        textures.insert(
            31,
            offscreen
                .import_texture(&new_rgba, 120, 220, true)
                .expect("import new"),
        );

        let surf = scene.surfaces.create_surface();
        let old_buf = BufferHandle {
            id: 30,
            width: 300,
            height: 100,
            opaque: true,
            generation: 1,
        };
        let new_buf = BufferHandle {
            id: 31,
            width: 120,
            height: 220,
            opaque: true,
            generation: 2,
        };
        scene.surfaces.commit_buffer(surf, Some(new_buf), vec![]);

        let node = scene.add_node(
            scene.root,
            SceneNodeKind::CrossfadeSurface {
                surface: surf,
                window: None,
                params: Box::new(poise_scene::CrossfadeParams {
                    old_buffer: old_buf,
                    old_src_rect: None,
                    old_logical_size: (300.0, 100.0),
                    blend: 0.0,
                    edge_fill_color: Some(LinearRgba::new(0.2, 0.2, 0.2, 1.0)),
                    edge_fill_alpha: 1.0,
                }),
            },
            Rect::new(20.0, 20.0, 210.0, 160.0),
        );
        let render = |offscreen: &mut OffscreenGlesRenderer, scene: &SceneGraph| {
            offscreen
                .render_rgba(
                    &RenderGraph::compile(scene, output, vec![output]),
                    &textures,
                )
                .expect("render mixed crossfade")
                .1
        };

        // Before the fade: the old frame at 1:1, its red column exactly at x = 20 + 10, never
        // scaled into the clip (that would put it at 20 + 7).
        let img = render(&mut offscreen, &scene);
        let red = img.pixel(30, 50);
        let beside = img.pixel(31, 50);
        assert!(
            red[0] > 200 && red[1] < 60,
            "old column at its own pixel: {red:?}"
        );
        assert!(beside[2] > 180, "old blue next to it: {beside:?}");
        // Bottom-right corner of the clip: neither frame covers it, the edge colour does (no
        // magenta, no stretched content).
        let br = img.pixel(225, 175);
        assert!(
            br[0] < 140 && br[1] < 140 && br[0].abs_diff(br[2]) < 20,
            "uncovered corner takes the edge colour, got {br:?}"
        );

        // After the fade: the new frame at 1:1, 120 px wide; right of it the edge colour.
        if let Some(n) = scene.get_mut(node)
            && let SceneNodeKind::CrossfadeSurface { ref mut params, .. } = n.kind
        {
            params.blend = 1.0;
        }
        let img = render(&mut offscreen, &scene);
        let new_px = img.pixel(20 + 119, 150);
        assert!(new_px[1] > 180 && new_px[0] < 60, "new frame: {new_px:?}");
        let past = img.pixel(20 + 121, 150);
        assert!(
            past[1] < 140 && past[0].abs_diff(past[2]) < 20,
            "past the new frame's width the edge colour, got {past:?}"
        );
    }

    #[test]
    fn offscreen_partial_damage_scissor_and_buffer_age_history() {
        let mut offscreen = OffscreenGlesRenderer::new_software_sized(320, 200)
            .expect("software EGL context available");
        let output = Rect::new(0.0, 0.0, 320.0, 200.0);
        let textures = HashMap::new();

        // Frame 1 (age 0 = full): left blue rect, right green rect.
        let mut scene = SceneGraph::new();
        let left_node = scene.add_node(
            scene.root,
            SceneNodeKind::SolidRect {
                color: LinearRgba::new(0.05, 0.2, 0.9, 1.0),
            },
            Rect::new(20.0, 40.0, 100.0, 100.0),
        );
        let right_node = scene.add_node(
            scene.root,
            SceneNodeKind::SolidRect {
                color: LinearRgba::new(0.05, 0.85, 0.15, 1.0),
            },
            Rect::new(180.0, 40.0, 100.0, 100.0),
        );
        let (stats1, img1) = offscreen
            .render_rgba_with_age(
                &RenderGraph::compile(&scene, output, vec![output]),
                &textures,
                0,
            )
            .expect("frame 1");
        assert!(
            !stats1.partial_damage_active,
            "first frame must render full"
        );
        assert!(img1.pixel(70, 90)[2] > 200, "left should be blue");
        assert!(img1.pixel(230, 90)[1] > 200, "right should be green");

        // Frame 2 (age 1 = partial): change BOTH rects in scene, but ONLY damage left rect.
        // Scissor partial rendering MUST update left to bright red while preserving green on right!
        scene.get_mut(left_node).unwrap().kind = SceneNodeKind::SolidRect {
            color: LinearRgba::new(0.95, 0.05, 0.05, 1.0),
        };
        scene.get_mut(right_node).unwrap().kind = SceneNodeKind::SolidRect {
            color: LinearRgba::new(0.95, 0.95, 0.05, 1.0),
        };
        let left_dmg = Rect::new(20.0, 40.0, 100.0, 100.0);
        let (stats2, img2) = offscreen
            .render_rgba_with_age(
                &RenderGraph::compile(&scene, output, vec![left_dmg]),
                &textures,
                1,
            )
            .expect("frame 2 partial");
        assert!(
            stats2.partial_damage_active,
            "frame 2 with sub-output damage must activate partial-damage scissor rendering"
        );
        let left_px = img2.pixel(70, 90);
        let right_px = img2.pixel(230, 90);
        assert!(
            left_px[0] > 210 && left_px[2] < 80,
            "damaged left rect must update to red, got {left_px:?}"
        );
        assert!(
            right_px[1] > 200 && right_px[0] < 90,
            "undamaged right rect must stay green under GL_SCISSOR_TEST, got {right_px:?}"
        );

        // Frame 3 (age 2 = double-buffered swapchain slot): damage right rect only; present
        // unions frame 2's left damage with frame 3's right damage so both rects are up-to-date.
        let right_dmg = Rect::new(180.0, 40.0, 100.0, 100.0);
        let (stats3, img3) = offscreen
            .render_rgba_with_age(
                &RenderGraph::compile(&scene, output, vec![right_dmg]),
                &textures,
                2,
            )
            .expect("frame 3 age 2");
        assert!(stats3.partial_damage_active);
        let left3 = img3.pixel(70, 90);
        let right3 = img3.pixel(230, 90);
        assert!(
            left3[0] > 210 && left3[2] < 80,
            "age-2 present must preserve red left rect, got {left3:?}"
        );
        assert!(
            right3[0] > 210 && right3[1] > 210,
            "damaged right rect must update to yellow, got {right3:?}"
        );
    }

    #[test]
    fn offscreen_per_output_fbo_pools_and_xray_cache_isolation() {
        let mut offscreen = OffscreenGlesRenderer::new_software_sized(320, 200)
            .expect("software EGL context available");
        let out_a = Rect::new(0.0, 0.0, 320.0, 200.0);
        let out_b = Rect::new(320.0, 0.0, 400.0, 240.0);
        let textures = HashMap::new();

        let build_scene = |out: Rect, tint: LinearRgba| {
            let mut scene = SceneGraph::new();
            let bg = scene.add_node(scene.root, SceneNodeKind::SolidRect { color: tint }, out);
            scene.get_mut(bg).unwrap().z_index = 0;
            let blur_surf = scene.surfaces.create_surface();
            scene.surfaces.commit_buffer(
                blur_surf,
                Some(BufferHandle {
                    id: 50,
                    generation: 1,
                    width: 160,
                    height: 100,
                    opaque: false,
                }),
                Vec::new(),
            );
            let blur = scene.add_node(
                scene.root,
                SceneNodeKind::BackdropBlur {
                    surface: blur_surf,
                    blur: poise_wm::WindowBlur::default(),
                    xray: true,
                },
                Rect::new(out.x + 40.0, out.y + 40.0, 160.0, 100.0),
            );
            scene.get_mut(blur).unwrap().z_index = 10;
            scene
        };

        let scene_a = build_scene(out_a, LinearRgba::new(0.8, 0.1, 0.2, 1.0));
        let scene_b = build_scene(out_b, LinearRgba::new(0.1, 0.2, 0.85, 1.0));
        let graph_a = RenderGraph::compile(&scene_a, out_a, vec![out_a]);
        let graph_b = RenderGraph::compile(&scene_b, out_b, vec![out_b]);

        // Render A, B, A, B — heterogeneous outputs must allocate ONLY 2 pools total (no thrash)
        // and hit their independent per-output XrayBlurCaches on the second pass!
        let (sa1, _) = offscreen.render_rgba(&graph_a, &textures).expect("A1");
        let (sb1, _) = offscreen.render_rgba(&graph_b, &textures).expect("B1");
        let (sa2, _) = offscreen.render_rgba(&graph_a, &textures).expect("A2");
        let (sb2, _) = offscreen.render_rgba(&graph_b, &textures).expect("B2");

        assert_eq!(sa1.blur_passes, 1, "first A frame computes xray blur");
        assert_eq!(sb1.blur_passes, 1, "first B frame computes xray blur");
        assert_eq!(
            sa2.blur_passes, 0,
            "second A frame must reuse A's cached xray blur"
        );
        assert_eq!(
            sb2.blur_passes, 0,
            "second B frame must reuse B's cached xray blur"
        );
        assert_eq!(offscreen.backend().output_pool_count(), 2);
        assert_eq!(
            offscreen.backend().output_pool_allocations(),
            2,
            "alternating heterogeneous outputs must never re-allocate FBO pools"
        );
        let (hits, misses) = offscreen.backend().xray_cache_stats();
        assert_eq!((hits, misses), (2, 2));

        // Evict idle pools after 1 idle frame when rendering A again -> B's pool is cleanly evicted.
        offscreen.backend_mut().schedule_output_eviction(0);
        let _ = offscreen
            .render_rgba(&graph_a, &textures)
            .expect("A3 evict");
        assert_eq!(
            offscreen.backend().output_pool_count(),
            1,
            "unplugged/idle output pool B must be evicted cleanly"
        );
    }

    #[test]
    fn offscreen_batched_cosmic_text_hidpi_single_draw_call() {
        let mut offscreen = OffscreenGlesRenderer::new_software_sized(480, 120)
            .expect("software EGL context available");
        let output = Rect::new(0.0, 0.0, 480.0, 120.0);
        let textures = HashMap::new();
        let mut scene = SceneGraph::new();

        scene.add_node(
            scene.root,
            SceneNodeKind::SolidRect {
                color: LinearRgba::new(0.02, 0.03, 0.05, 1.0),
            },
            output,
        );
        let text_node = scene.add_node(
            scene.root,
            SceneNodeKind::TextLabel {
                text: "Poise HiDPI Typography 12345".to_string(),
                color: LinearRgba::new(0.95, 0.98, 1.0, 1.0),
                font_size: 24.0,
                font: poise_scene::TextFont::default(),
            },
            Rect::new(20.0, 24.0, 440.0, 72.0),
        );
        scene.get_mut(text_node).unwrap().z_index = 10;

        let graph = RenderGraph::compile(&scene, output, vec![output]);
        let (stats, img) = offscreen
            .render_rgba(&graph, &textures)
            .expect("render text");
        assert_eq!(
            stats.text_draw_calls, 1,
            "entire multi-word string must render in ONE batched draw call"
        );

        let mut bright_px = 0usize;
        let mut mid_aa_px = 0usize;
        for y in 24..96 {
            for x in 20..440 {
                let p = img.pixel(x, y);
                if p[0] > 180 {
                    bright_px += 1;
                } else if p[0] > 50 && p[0] <= 180 {
                    mid_aa_px += 1;
                }
            }
        }
        assert!(
            bright_px > 250,
            "vector glyphs must produce substantial crisp foreground strokes (got {bright_px})"
        );
        assert!(
            mid_aa_px > 80,
            "vector glyphs must produce smooth anti-aliased edge pixels (got {mid_aa_px})"
        );
    }

    #[test]
    fn offscreen_group_clips_subsurface_corner_bleed_and_lanczos_mipmap_downscales() {
        let mut offscreen = OffscreenGlesRenderer::new_software_sized(320, 240)
            .expect("software EGL context available");
        let output = Rect::new(0.0, 0.0, 320.0, 240.0);
        let mut textures = HashMap::new();
        let mut scene = SceneGraph::new();

        // Dark background so any corner bleed stands out immediately.
        let bg = scene.add_node(
            scene.root,
            SceneNodeKind::SolidRect {
                color: LinearRgba::new(0.01, 0.01, 0.02, 1.0),
            },
            output,
        );
        scene.get_mut(bg).unwrap().z_index = -10;

        // Parent rounded window with a bright-red child subsurface extending right to the corner.
        let parent_surf = scene.surfaces.create_surface();
        let sub_surf = scene.surfaces.create_surface();
        let parent_rgba = [20u8, 40, 120, 255].repeat(200 * 160);
        let sub_rgba = [255u8, 20, 20, 255].repeat(200 * 160);
        textures.insert(
            60,
            offscreen
                .import_texture(&parent_rgba, 200, 160, true)
                .expect("import parent"),
        );
        textures.insert(
            61,
            offscreen
                .import_texture(&sub_rgba, 200, 160, true)
                .expect("import sub"),
        );
        scene.surfaces.commit_buffer(
            parent_surf,
            Some(BufferHandle {
                id: 60,
                generation: 1,
                width: 200,
                height: 160,
                opaque: true,
            }),
            Vec::new(),
        );
        scene.surfaces.commit_buffer(
            sub_surf,
            Some(BufferHandle {
                id: 61,
                generation: 1,
                width: 200,
                height: 160,
                opaque: true,
            }),
            Vec::new(),
        );
        scene.surfaces.attach_subsurface(parent_surf, sub_surf);

        let win_rect = Rect::new(60.0, 40.0, 200.0, 160.0);
        let parent_node = scene.add_node(
            scene.root,
            SceneNodeKind::SurfaceInstance {
                surface: parent_surf,
                window: None,
                use_frozen_snapshot: false,
            },
            win_rect,
        );
        scene.get_mut(parent_node).unwrap().clip = Some(Squircle::new(28.0, 3.2));
        scene.get_mut(parent_node).unwrap().z_index = 10;

        let sub_node = scene.add_node(
            parent_node,
            SceneNodeKind::SurfaceInstance {
                surface: sub_surf,
                window: None,
                use_frozen_snapshot: false,
            },
            Rect::new(0.0, 0.0, 200.0, 160.0),
        );
        scene.get_mut(sub_node).unwrap().z_index = 11;

        let graph = RenderGraph::compile(&scene, output, vec![output]);
        let (stats, img) = offscreen
            .render_rgba(&graph, &textures)
            .expect("render offscreen group");
        assert_eq!(
            stats.offscreen_group_passes, 1,
            "parent + subsurface with rounded clip must render via PassKind::OffscreenGroup"
        );
        // Very top-left corner pixel (61, 41) lies OUTSIDE the radius-28 squircle -> must stay dark!
        let corner = img.pixel(61, 41);
        assert!(
            corner[0] < 45,
            "OffscreenGroup must clip overflowing red subsurface at rounded corner, got {corner:?}"
        );
        // Interior center (160, 120) must show the red subsurface cleanly!
        let center = img.pixel(160, 120);
        assert!(
            center[0] > 220 && center[2] < 60,
            "OffscreenGroup interior must show child subsurface, got {center:?}"
        );

        // Now verify real Lanczos-2 MipmapDownscale on a high-frequency 2x2 checkerboard clone!
        let mut checker = vec![0u8; 256 * 256 * 4];
        for y in 0..256 {
            for x in 0..256 {
                let on = ((x / 2) + (y / 2)) % 2 == 0;
                let v = if on { 255u8 } else { 0u8 };
                let o = (y * 256 + x) * 4;
                checker[o] = v;
                checker[o + 1] = v;
                checker[o + 2] = v;
                checker[o + 3] = 255;
            }
        }
        textures.insert(
            62,
            offscreen
                .import_texture(&checker, 256, 256, true)
                .expect("import checker"),
        );
        let mut clone_scene = SceneGraph::new();
        let src_surf = clone_scene.surfaces.create_surface();
        clone_scene.surfaces.commit_buffer(
            src_surf,
            Some(BufferHandle {
                id: 62,
                generation: 1,
                width: 256,
                height: 256,
                opaque: true,
            }),
            Vec::new(),
        );
        clone_scene.add_node(
            clone_scene.root,
            SceneNodeKind::CloneNode {
                source: src_surf,
                window: None,
                prefer_mipmapped: true,
            },
            Rect::new(40.0, 40.0, 64.0, 64.0),
        );
        let clone_graph = RenderGraph::compile(&clone_scene, output, vec![output]);
        let (clone_stats, clone_img) = offscreen
            .render_rgba(&clone_graph, &textures)
            .expect("render lanczos clone");
        assert_eq!(clone_stats.mipmap_passes, 1);
        assert!(
            offscreen.backend().mipmap_cache_count() >= 1,
            "Lanczos-2 mipmap pyramid must be cached on the GLES pipeline"
        );
        // Linear average of 50% black (0.0) and 50% white (1.0) is 0.5 linear (~188 sRGB),
        // NOT harsh 0/255 aliasing!
        let sample = clone_img.pixel(72, 72);
        assert!(
            sample[0] > 140 && sample[0] < 225,
            "Lanczos-2 downscaled checkerboard must converge to smooth mid-gray (~188), got {sample:?}"
        );
    }

    #[test]
    fn offscreen_color_management_hdr_pq_and_ign_black_preservation() {
        let mut offscreen = OffscreenGlesRenderer::new_software_sized(160, 120)
            .expect("software EGL context available");
        let output = Rect::new(0.0, 0.0, 160.0, 120.0);
        let mut textures = HashMap::new();
        let mut scene = SceneGraph::new();

        // Exact pure black background must remain [0, 0, 0] even with IGN dithering active.
        scene.add_node(
            scene.root,
            SceneNodeKind::SolidRect {
                color: LinearRgba::new(0.0, 0.0, 0.0, 1.0),
            },
            output,
        );

        // BT.2020 PQ HDR10 surface (code 0.58 ~ 200 nits = 1.0 ref white, code 0.75 ~ 1000 nits).
        let pq_rgba = [192u8, 192, 192, 255].repeat(60 * 60);
        textures.insert(
            70,
            offscreen
                .import_texture(&pq_rgba, 60, 60, true)
                .expect("import pq"),
        );
        let hdr_surf = scene.surfaces.create_surface();
        scene.surfaces.commit_buffer(
            hdr_surf,
            Some(BufferHandle {
                id: 70,
                generation: 1,
                width: 60,
                height: 60,
                opaque: true,
            }),
            Vec::new(),
        );
        scene.surfaces.set_color_description(
            hdr_surf,
            Some(poise_math::ColorDescription::hdr10_bt2020_pq(1000.0, 203.0)),
            poise_math::RenderingIntent::Perceptual,
        );
        let hdr_node = scene.add_node(
            scene.root,
            SceneNodeKind::SurfaceInstance {
                surface: hdr_surf,
                window: None,
                use_frozen_snapshot: false,
            },
            Rect::new(50.0, 30.0, 60.0, 60.0),
        );
        scene.get_mut(hdr_node).unwrap().z_index = 10;

        // Render HDR10 surface onto SDR sRGB output (BT.2408 tone-mapping + sRGB OETF).
        let sdr_graph = RenderGraph::compile(&scene, output, vec![output]);
        let (_, sdr_img) = offscreen
            .render_rgba(&sdr_graph, &textures)
            .expect("render HDR->SDR");
        assert_eq!(
            sdr_img.pixel(10, 10),
            [0, 0, 0, 255],
            "IGN dithering must preserve exact [0, 0, 0] black"
        );
        let sdr_px = sdr_img.pixel(80, 60);
        assert!(
            sdr_px[0] > 235,
            "bright 1000-nit PQ patch tone-mapped to SDR should approach reference white, got {sdr_px:?}"
        );

        // Render same HDR10 surface onto an HDR10 BT.2020 PQ output (PQ OETF round-trip!).
        let hdr_graph = RenderGraph::compile_for_output(
            &scene,
            output,
            vec![output],
            crate::KmsCapabilities {
                direct_scanout_enabled: false,
                output_color: poise_math::ColorDescription::hdr10_bt2020_pq(1000.0, 203.0),
                ..crate::KmsCapabilities::default()
            },
            None,
        );
        let (_, pq_img) = offscreen
            .render_rgba(&hdr_graph, &textures)
            .expect("render HDR->PQ");
        let pq_px = pq_img.pixel(80, 60);
        assert!(
            (pq_px[0] as i32 - 192).abs() <= 4,
            "PQ->linear->PQ identity round-trip must preserve code ~192, got {pq_px:?}"
        );
    }

    #[test]
    fn offscreen_mat4_rotated_quad_and_custom_pass_hook() {
        let mut offscreen = OffscreenGlesRenderer::new_software_sized(240, 240)
            .expect("software EGL context available");
        let output = Rect::new(0.0, 0.0, 240.0, 240.0);
        let textures = HashMap::new();

        // Rotate a horizontal bar (120x24) by 90 degrees around its center (120, 120) using Mat4!
        let mut scene = SceneGraph::new();
        scene.add_node(
            scene.root,
            SceneNodeKind::SolidRect {
                color: LinearRgba::new(0.0, 0.0, 0.0, 1.0),
            },
            output,
        );
        let bar = scene.add_node(
            scene.root,
            SceneNodeKind::SolidRect {
                color: LinearRgba::new(0.0, 0.9, 0.0, 1.0),
            },
            Rect::new(0.0, 0.0, 120.0, 24.0),
        );
        let t_to_origin = poise_math::Mat4::translation(-60.0, -12.0, 0.0);
        let rot90 = poise_math::Mat4::rotation_z(std::f32::consts::FRAC_PI_2);
        let t_to_center = poise_math::Mat4::translation(120.0, 120.0, 0.0);
        scene.get_mut(bar).unwrap().transform = t_to_center * rot90 * t_to_origin;
        scene.get_mut(bar).unwrap().z_index = 10;

        let graph = RenderGraph::compile(&scene, output, vec![output]);
        let (_, rot_img) = offscreen
            .render_rgba(&graph, &textures)
            .expect("render rotated quad");
        // After 90 deg rotation around (120,120), the bar spans x=[108..132], y=[60..180]!
        let on_rotated = rot_img.pixel(120, 75);
        let off_unrotated = rot_img.pixel(75, 120);
        assert!(
            on_rotated[1] > 200 && on_rotated[0] < 30,
            "rotated 90deg bar must cover vertical arm (120, 75), got {on_rotated:?}"
        );
        assert!(
            off_unrotated[1] < 20,
            "horizontal arm (75, 120) must be black after 90deg rotation, got {off_unrotated:?}"
        );

        // Register a CustomPass fragment shader that swaps green -> red using a custom Vec4 uniform.
        offscreen.backend_mut().register_custom_fragment_shader(
            "swap_gr",
            r#"#version 300 es
precision highp float;
in vec2 v_screen_uv;
uniform sampler2D u_scene_tex;
uniform vec4 u_tint;
out vec4 frag_color;
void main() {
    vec4 c = texture(u_scene_tex, v_screen_uv);
    frag_color = vec4(c.g * u_tint.r, c.r * u_tint.g, c.b * u_tint.b, 1.0);
}
"#,
        );
        assert!(offscreen.backend().has_custom_shader("swap_gr"));

        let mut custom_graph = RenderGraph::compile(&scene, output, vec![output]);
        custom_graph.push_custom_pass(crate::graph::CustomPassSpec {
            effect_id: "swap_gr".to_string(),
            region: Some(output),
            reads_scene: true,
            uniforms: vec![(
                "u_tint".to_string(),
                crate::graph::CustomUniformValue::Vec4([1.0, 0.0, 0.0, 1.0]),
            )],
        });
        let (custom_stats, custom_img) = offscreen
            .render_rgba(&custom_graph, &textures)
            .expect("render custom pass");
        assert_eq!(custom_stats.custom_passes, 1);
        let swapped = custom_img.pixel(120, 75);
        assert!(
            swapped[0] > 200 && swapped[1] < 30,
            "CustomPass shader must transform green bar into red bar, got {swapped:?}"
        );
    }

    /// A window's outline fades as the client content in it does: at the same opacity the same
    /// colour gives the same pixel, over dark, grey and white.
    #[test]
    fn llvmpipe_an_outline_fades_as_client_content_does() {
        let output = Rect::new(0.0, 0.0, 96.0, 48.0);
        let mut offscreen = OffscreenGlesRenderer::new_software_sized(96, 48).expect("llvmpipe");
        let rgb = [104_u8, 157, 106];
        let texture = offscreen
            .import_texture(&[rgb[0], rgb[1], rgb[2], 255].repeat(256), 16, 16, true)
            .expect("texture");
        let textures = HashMap::from([(1, texture)]);
        for backdrop in [0.0, 0.2, 0.5, 1.0] {
            for opacity in [0.1, 0.35, 0.7, 1.0] {
                let mut scene = SceneGraph::new();
                let under = poise_math::Srgba::new(backdrop, backdrop, backdrop, 1.0).to_linear();
                scene.add_node(
                    scene.root,
                    SceneNodeKind::SolidRect { color: under },
                    output,
                );
                let surface = scene.surfaces.create_surface();
                let buffer = poise_scene::BufferHandle {
                    id: 1,
                    width: 16,
                    height: 16,
                    opaque: true,
                    generation: 1,
                };
                scene.surfaces.commit_buffer(surface, Some(buffer), vec![]);
                let content = SceneNodeKind::SurfaceInstance {
                    surface,
                    window: None,
                    use_frozen_snapshot: false,
                };
                let ring = SceneNodeKind::HaloOutline {
                    color: poise_math::Srgba::from_u8(rgb[0], rgb[1], rgb[2], 255).to_linear(),
                    thickness: 6.0,
                    rim_highlight: 0.0,
                };
                for (kind, x) in [(content, 8.0), (ring, 40.0)] {
                    let rect = Rect::new(x, 8.0, 16.0, 16.0);
                    let window = SceneNodeKind::Group {
                        offscreen_required: false,
                    };
                    let group = scene.add_node(scene.root, window, rect);
                    scene.add_node(group, kind, rect);
                    let group = scene.get_mut(group).unwrap();
                    group.z_index = 1;
                    group.opacity = opacity;
                }
                let graph = RenderGraph::compile(&scene, output, vec![output]);
                let (_, img) = offscreen.render_rgba(&graph, &textures).unwrap();
                let (content, ring) = (img.pixel(11, 16), img.pixel(43, 16));
                assert!(
                    (0..3).all(|c| content[c].abs_diff(ring[c]) <= 2),
                    "at {opacity} over {backdrop}: content {content:?}, outline {ring:?}"
                );
            }
        }
    }

    /// Axis-aligned, unrounded rects get exact box-filter coverage: an edge on a pixel boundary is
    /// sharp, a fractional edge covers its pixel by the covered fraction in linear light, and a
    /// scaled transform keeps both. A rotated rect stays antialiased (see the test above).
    #[test]
    fn llvmpipe_axis_aligned_rects_have_exact_pixel_coverage() {
        let output = Rect::new(0.0, 0.0, 128.0, 48.0);
        let mut offscreen = OffscreenGlesRenderer::new_software_sized(128, 48).expect("llvmpipe");
        let mut scene = SceneGraph::new();
        let black = LinearRgba::new(0.0, 0.0, 0.0, 1.0);
        let white = LinearRgba::new(0.5, 0.5, 0.5, 1.0);
        scene.add_node(
            scene.root,
            SceneNodeKind::SolidRect { color: black },
            output,
        );
        let rect = |scene: &mut SceneGraph, r: Rect| {
            let id = scene.add_node(scene.root, SceneNodeKind::SolidRect { color: white }, r);
            scene.get_mut(id).unwrap().z_index = 1;
            id
        };
        // Whole pixels: x 10..30, y 10..18.
        rect(&mut scene, Rect::new(10.0, 10.0, 20.0, 8.0));
        // A one-pixel line at x = 40.
        rect(&mut scene, Rect::new(40.0, 4.0, 1.0, 30.0));
        // Fractional edges: x 50.5..60.5, y 10.25..20.75.
        rect(&mut scene, Rect::new(50.5, 10.25, 10.0, 10.5));
        // A sharp clip changes nothing.
        let clipped = rect(&mut scene, Rect::new(70.0, 30.0, 6.0, 6.0));
        scene.get_mut(clipped).unwrap().clip = Some(Squircle::new(0.0, 2.0));
        // Scaled by 2 around the origin, then moved: covers x 90..100, y 10..20.
        let scaled = rect(&mut scene, Rect::new(0.0, 0.0, 5.0, 5.0));
        scene.get_mut(scaled).unwrap().transform =
            poise_math::Mat4::translation(90.0, 10.0, 0.0) * poise_math::Mat4::scale(2.0, 2.0, 1.0);

        // An unrounded halo is a sharp ring: x 100..102 and 110..112, y 30..32 and 38..40.
        let ring = scene.add_node(
            scene.root,
            SceneNodeKind::HaloOutline {
                color: white,
                thickness: 2.0,
                rim_highlight: 0.0,
            },
            Rect::new(100.0, 30.0, 12.0, 10.0),
        );
        scene.get_mut(ring).unwrap().z_index = 1;

        let graph = RenderGraph::compile(&scene, output, vec![output]);
        let (_, img) = offscreen.render_rgba(&graph, &HashMap::new()).unwrap();
        // Coverage of a pixel in linear light, relative to a fully covered pixel of the rect.
        let lin = |x: u32, y: u32| {
            let c = f32::from(img.pixel(x, y)[0]) / 255.0;
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        let full = lin(20, 12);
        assert!(full > 0.4, "a covered pixel is lit: {full}");
        let cov = |x: u32, y: u32, want: f32| {
            let got = lin(x, y) / full;
            assert!(
                (got - want).abs() <= 0.02,
                "({x}, {y}): coverage {got}, want {want}"
            );
        };

        for (x, y, want) in [
            (9, 12, 0.0),
            (10, 12, 1.0),
            (29, 12, 1.0),
            (30, 12, 0.0),
            (20, 9, 0.0),
            (20, 10, 1.0),
            (20, 17, 1.0),
            (20, 18, 0.0),
            (39, 20, 0.0),
            (40, 20, 1.0),
            (41, 20, 0.0),
            (69, 33, 0.0),
            (70, 33, 1.0),
            (75, 30, 1.0),
            (76, 33, 0.0),
            (89, 15, 0.0),
            (90, 15, 1.0),
            (99, 19, 1.0),
            (100, 15, 0.0),
            (95, 20, 0.0),
            // Fractional edges.
            (49, 15, 0.0),
            (50, 15, 0.5),
            (55, 15, 1.0),
            (60, 15, 0.5),
            (61, 15, 0.0),
            (55, 10, 0.75),
            (55, 20, 0.75),
            (50, 10, 0.375),
            (99, 35, 0.0),
            (100, 35, 1.0),
            (101, 35, 1.0),
            (102, 35, 0.0),
            (109, 35, 0.0),
            (110, 35, 1.0),
            (111, 35, 1.0),
            (112, 35, 0.0),
            (105, 30, 1.0),
            (105, 31, 1.0),
            (105, 32, 0.0),
        ] {
            cov(x, y, want);
        }
        // Outside the rects nothing is touched at all, not even a little.
        for (x, y) in [
            (9, 12),
            (30, 12),
            (39, 20),
            (41, 20),
            (49, 15),
            (61, 15),
            (100, 15),
        ] {
            assert_eq!(img.pixel(x, y)[..3], [0, 0, 0], "({x}, {y})");
        }
    }

    /// A node's `clip_rect` cuts it and everything under it: solids, text, a window with a
    /// subsurface (drawn through an offscreen group), and a backdrop blur, which also reads only
    /// inside the clip. A popup at the root is not under the group and stays whole.
    #[test]
    fn llvmpipe_clip_rect_cuts_everything_under_a_group() {
        let output = Rect::new(0.0, 0.0, 200.0, 160.0);
        let mut offscreen = OffscreenGlesRenderer::new_software_sized(200, 160).expect("llvmpipe");
        let mut textures = HashMap::new();

        let build = |offscreen: &mut OffscreenGlesRenderer,
                     textures: &mut HashMap<u64, ImportedTexture>,
                     clipped: bool| {
            let mut scene = SceneGraph::new();
            let solid = |scene: &mut SceneGraph, parent, color, r: Rect, z: i32| {
                let id = scene.add_node(parent, SceneNodeKind::SolidRect { color }, r);
                scene.get_mut(id).unwrap().z_index = z;
                id
            };
            let root = scene.root;
            solid(
                &mut scene,
                root,
                LinearRgba::new(0.0, 0.0, 0.0, 1.0),
                output,
                -10,
            );
            // A bright stripe just right of the clip, not under the group.
            solid(
                &mut scene,
                root,
                LinearRgba::new(1.0, 1.0, 1.0, 1.0),
                Rect::new(100.0, 0.0, 10.0, 100.0),
                -5,
            );
            let group = scene.add_node(
                root,
                SceneNodeKind::Group {
                    offscreen_required: false,
                },
                output,
            );
            if clipped {
                scene.get_mut(group).unwrap().clip_rect = Some(Rect::new(0.0, 0.0, 100.0, 160.0));
            }
            solid(
                &mut scene,
                group,
                LinearRgba::new(1.0, 0.0, 0.0, 1.0),
                Rect::new(20.0, 10.0, 120.0, 10.0),
                1,
            );
            let text = scene.add_node(
                group,
                SceneNodeKind::TextLabel {
                    text: "WWWWWWWWWWWW".into(),
                    color: LinearRgba::new(0.0, 1.0, 0.0, 1.0),
                    font_size: 16.0,
                    font: poise_scene::TextFont::default(),
                },
                Rect::new(60.0, 28.0, 120.0, 24.0),
            );
            scene.get_mut(text).unwrap().z_index = 1;
            // A blur next to the stripe, inside the clip.
            let glass_surf = scene.surfaces.create_surface();
            scene.surfaces.commit_buffer(
                glass_surf,
                Some(BufferHandle {
                    id: 70,
                    generation: 1,
                    width: 30,
                    height: 30,
                    opaque: false,
                }),
                Vec::new(),
            );
            let blur = scene.add_node(
                group,
                SceneNodeKind::BackdropBlur {
                    surface: glass_surf,
                    blur: poise_types::WindowBlur {
                        enabled: true,
                        noise: 0.0,
                        brightness: 1.0,
                        contrast: 1.0,
                        saturation: 1.0,
                        ..Default::default()
                    },
                    xray: false,
                },
                Rect::new(70.0, 60.0, 30.0, 30.0),
            );
            scene.get_mut(blur).unwrap().z_index = 2;
            // A rounded window whose subsurface overflows the clip.
            let parent_surf = scene.surfaces.create_surface();
            let sub_surf = scene.surfaces.create_surface();
            for (surf, id, rgba) in [
                (parent_surf, 71u64, [20u8, 40, 120, 255]),
                (sub_surf, 72, [255, 0, 0, 255]),
            ] {
                textures.entry(id).or_insert_with(|| {
                    offscreen
                        .import_texture(&rgba.repeat(60 * 40), 60, 40, true)
                        .expect("import")
                });
                scene.surfaces.commit_buffer(
                    surf,
                    Some(BufferHandle {
                        id,
                        generation: 1,
                        width: 60,
                        height: 40,
                        opaque: true,
                    }),
                    Vec::new(),
                );
            }
            scene.surfaces.attach_subsurface(parent_surf, sub_surf);
            let win = scene.add_node(
                group,
                SceneNodeKind::SurfaceInstance {
                    surface: parent_surf,
                    window: None,
                    use_frozen_snapshot: false,
                },
                Rect::new(70.0, 110.0, 60.0, 40.0),
            );
            scene.get_mut(win).unwrap().clip = Some(Squircle::new(6.0, 3.2));
            scene.get_mut(win).unwrap().z_index = 3;
            let sub = scene.add_node(
                win,
                SceneNodeKind::SurfaceInstance {
                    surface: sub_surf,
                    window: None,
                    use_frozen_snapshot: false,
                },
                Rect::new(70.0, 110.0, 60.0, 40.0),
            );
            scene.get_mut(sub).unwrap().z_index = 1;
            // A popup at the root, across the clip edge.
            solid(
                &mut scene,
                root,
                LinearRgba::new(0.0, 0.0, 1.0, 1.0),
                Rect::new(90.0, 150.0, 40.0, 6.0),
                5,
            );
            scene
        };

        let render = |offscreen: &mut OffscreenGlesRenderer,
                      textures: &mut HashMap<u64, ImportedTexture>,
                      clipped: bool| {
            let scene = build(offscreen, textures, clipped);
            let graph = RenderGraph::compile(&scene, output, vec![output]);
            offscreen.render_rgba(&graph, textures).unwrap()
        };
        let (stats, img) = render(&mut offscreen, &mut textures, true);
        assert_eq!(stats.offscreen_group_passes, 1);
        let (_, open) = render(&mut offscreen, &mut textures, false);

        // The solid: red up to the clip, the stripe, then nothing.
        assert!(
            img.pixel(99, 15)[0] > 200 && img.pixel(99, 15)[2] < 20,
            "{:?}",
            img.pixel(99, 15)
        );
        assert!(
            img.pixel(105, 15)[..3].iter().all(|&c| c > 240),
            "{:?}",
            img.pixel(105, 15)
        );
        assert_eq!(img.pixel(120, 15)[..3], [0, 0, 0]);
        assert!(open.pixel(120, 15)[0] > 200, "unclipped the solid goes on");
        // The text: some glyph ink left of the clip, none right of the stripe.
        let ink = |img: &RgbaFrame, x0: u32, x1: u32| {
            (x0..x1)
                .flat_map(|x| (28..52).map(move |y| (x, y)))
                .map(|(x, y)| img.pixel(x, y)[1])
                .max()
                .unwrap()
        };
        assert!(ink(&img, 60, 100) > 100, "text inside the clip is drawn");
        assert_eq!(ink(&img, 111, 180), 0, "text outside the clip is not");
        assert!(ink(&open, 111, 180) > 100, "unclipped the text goes on");
        // The window and its subsurface: red inside, nothing past the clip.
        assert!(img.pixel(90, 130)[0] > 200, "{:?}", img.pixel(90, 130));
        assert_eq!(img.pixel(120, 130)[..3], [0, 0, 0]);
        assert!(
            open.pixel(120, 130)[0] > 200,
            "unclipped the subsurface goes on"
        );
        // The blur reads only inside the clip: the stripe next to it does not bleed in.
        let glow = |img: &RgbaFrame| img.pixel(97, 75)[0];
        assert!(
            glow(&open) > 20,
            "unclipped the blur pulls in the stripe: {}",
            glow(&open)
        );
        assert!(
            glow(&img) < 8,
            "clipped the blur reads only black: {}",
            glow(&img)
        );
        // The popup is not under the group.
        assert!(img.pixel(120, 152)[2] > 200, "{:?}", img.pixel(120, 152));
    }

    /// A window scaled to 0.5 by a transform above it keeps its rounded corners and its border
    /// at half their size on screen: the scene already scales radius and thickness by the world
    /// scale, so the transformed quad must not scale them a second time.
    #[test]
    fn llvmpipe_scaled_window_keeps_corner_radius_and_border_width() {
        let output = Rect::new(0.0, 0.0, 400.0, 200.0);
        let mut offscreen = OffscreenGlesRenderer::new_software_sized(400, 200).expect("llvmpipe");
        let mut scene = SceneGraph::new();
        let root = scene.root;
        let bg = scene.add_node(
            root,
            SceneNodeKind::SolidRect {
                color: LinearRgba::new(0.0, 0.0, 0.0, 1.0),
            },
            output,
        );
        scene.get_mut(bg).unwrap().z_index = -1;
        let scaled_group = |scene: &mut SceneGraph, center: poise_math::Point| {
            let g = scene.add_node(
                root,
                SceneNodeKind::Group {
                    offscreen_required: false,
                },
                output,
            );
            scene.get_mut(g).unwrap().transform = poise_math::Mat4::scale_around(0.5, 0.5, center);
            g
        };
        // Left: a 160 px card with a 40 px circular corner -> 80 px with 20 px on screen.
        let left = scaled_group(&mut scene, poise_math::Point::new(100.0, 100.0));
        let card = scene.add_node(
            left,
            SceneNodeKind::SolidRect {
                color: LinearRgba::new(1.0, 1.0, 1.0, 1.0),
            },
            Rect::new(20.0, 20.0, 160.0, 160.0),
        );
        scene.get_mut(card).unwrap().clip = Some(Squircle::new(40.0, 2.0));
        // Right: an 8 px border -> 4 px on screen, x 260..340.
        let right = scaled_group(&mut scene, poise_math::Point::new(300.0, 100.0));
        scene.add_node(
            right,
            SceneNodeKind::HaloOutline {
                color: LinearRgba::new(1.0, 1.0, 1.0, 1.0),
                thickness: 8.0,
                rim_highlight: 0.0,
            },
            Rect::new(220.0, 20.0, 160.0, 160.0),
        );

        let graph = RenderGraph::compile(&scene, output, vec![output]);
        let (_, img) = offscreen.render_rgba(&graph, &HashMap::new()).unwrap();
        let v = |x: u32, y: u32| img.pixel(x, y)[0];
        // The card spans 60..140 on screen; its corner circle of radius 20 is centred at
        // (80, 80), so (64, 64) lies outside it (a radius of 10 would cover it).
        assert!(v(100, 100) > 200 && v(61, 100) > 200, "card drawn");
        assert!(
            v(64, 64) < 10,
            "the corner is rounded with radius 20: {}",
            v(64, 64)
        );
        assert!(v(70, 70) > 200, "inside the corner circle: {}", v(70, 70));
        // The border: 4 px on each side.
        for x in [260, 261, 262, 263] {
            assert!(v(x, 100) > 200, "border at x {x}: {}", v(x, 100));
        }
        assert!(v(264, 100) < 10, "border is 4 px wide: {}", v(264, 100));
        assert!(v(300, 100) < 10, "inside the border");
    }

    /// A label with [`poise_types::TextRender::Pixel`] draws every pixel fully or not at all;
    /// the same label antialiased has partial pixels.
    #[test]
    fn llvmpipe_pixel_text_draws_hard_edged_glyphs() {
        let output = Rect::new(0.0, 0.0, 320.0, 80.0);
        let render = |font: poise_scene::TextFont| {
            let mut offscreen =
                OffscreenGlesRenderer::new_software_sized(320, 80).expect("llvmpipe");
            let mut scene = SceneGraph::new();
            let root = scene.root;
            let bg = scene.add_node(
                root,
                SceneNodeKind::SolidRect {
                    color: LinearRgba::new(0.0, 0.0, 0.0, 1.0),
                },
                output,
            );
            scene.get_mut(bg).unwrap().z_index = -1;
            scene.add_node(
                root,
                SceneNodeKind::TextLabel {
                    text: "Program Manager 3.1".into(),
                    color: LinearRgba::new(1.0, 1.0, 1.0, 1.0),
                    font_size: 13.0,
                    font,
                },
                Rect::new(10.0, 20.0, 300.0, 24.0),
            );
            let graph = RenderGraph::compile(&scene, output, vec![output]);
            offscreen.render_rgba(&graph, &HashMap::new()).unwrap().1
        };
        let count = |img: &RgbaFrame| {
            let (mut partial, mut full) = (0, 0);
            for y in 20..44 {
                for x in 10..310 {
                    match img.pixel(x, y)[0] {
                        0..=12 => {}
                        236..=255 => full += 1,
                        _ => partial += 1,
                    }
                }
            }
            (partial, full)
        };
        let pixel =
            render(poise_scene::TextFont::default().with_render(poise_scene::TextRender::Pixel));
        let (partial, full) = count(&pixel);
        assert!(full > 50, "pixel text is drawn: {full}");
        assert_eq!(partial, 0, "pixel text has no partial pixels");
        let (partial, _) = count(&render(poise_scene::TextFont::default()));
        assert!(
            partial > 50,
            "antialiased text has partial pixels: {partial}"
        );
    }

    /// One pixel of `rgba` (`w` wide) on screen `img` at `(ox + x, oy + y)`, for every pixel: the
    /// pixels that are not there 1:1.
    fn off_grid(img: &RgbaFrame, rgba: &[u8], w: u32, h: u32, ox: u32, oy: u32) -> usize {
        let mut off = 0;
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                let got = img.pixel(ox + x, oy + y);
                if (0..3).any(|c| got[c].abs_diff(rgba[i + c]) > 2) {
                    off += 1;
                }
            }
        }
        off
    }

    /// Add a surface showing a one-pixel checkerboard `(bw, bh)` buffer at logical size `dst`.
    fn add_checker_surface(
        offscreen: &mut OffscreenGlesRenderer,
        scene: &mut SceneGraph,
        textures: &mut HashMap<u64, ImportedTexture>,
        id: u64,
        (bw, bh): (u32, u32),
        dst: (f32, f32),
    ) -> (poise_scene::SurfaceId, Vec<u8>) {
        let rgba = make_checkerboard_rgba(bw, bh, 1);
        textures.insert(
            id,
            offscreen
                .import_texture(&rgba, bw, bh, true)
                .expect("import checkerboard"),
        );
        let surf = scene.surfaces.create_surface();
        scene.surfaces.commit_buffer(
            surf,
            Some(BufferHandle {
                id,
                generation: 1,
                width: bw,
                height: bh,
                opaque: true,
            }),
            Vec::new(),
        );
        scene.surfaces.set_viewport(surf, None, Some(dst));
        (surf, rgba)
    }

    /// At a fractional output scale a surface whose logical origin maps between two physical
    /// pixels (Chrome at `(5, 5)` on a 1.5 output lands at 7.5) is drawn on whole pixels, so a
    /// buffer made at the output's scale reaches the screen 1:1 and stays sharp, as on wlroots.
    /// Each popup and subsurface snaps on its own position, and a subsurface of a clipped window
    /// (drawn through an offscreen group) is not stretched when it is composited.
    #[test]
    fn offscreen_fractional_scale_snaps_surfaces_to_whole_pixels() {
        let mut offscreen = OffscreenGlesRenderer::new_software_sized(300, 300)
            .expect("software EGL context available");
        let output = Rect::new(0.0, 0.0, 200.0, 200.0);
        let mut scene = SceneGraph::new();
        let mut textures = HashMap::new();
        let bg = scene.add_node(
            scene.root,
            SceneNodeKind::SolidRect {
                color: LinearRgba::new(0.0, 0.0, 1.0, 1.0),
            },
            output,
        );
        scene.get_mut(bg).unwrap().z_index = -10;
        let instance = |surface| SceneNodeKind::SurfaceInstance {
            surface,
            window: None,
            use_frozen_snapshot: false,
        };

        // A toplevel at (5, 5): 40x40 logical, a 60x60 buffer. 7.5 rounds to 8.
        let (top, top_rgba) = add_checker_surface(
            &mut offscreen,
            &mut scene,
            &mut textures,
            9,
            (60, 60),
            (40.0, 40.0),
        );
        let n = scene.add_node(scene.root, instance(top), Rect::new(5.0, 5.0, 40.0, 40.0));
        scene.get_mut(n).unwrap().z_index = 10;

        // A popup at (53, 7): 22x18 logical, 33x27 buffer. 79.5 and 10.5 round to 80 and 11.
        let (popup, popup_rgba) = add_checker_surface(
            &mut offscreen,
            &mut scene,
            &mut textures,
            10,
            (33, 27),
            (22.0, 18.0),
        );
        let n = scene.add_node(
            scene.root,
            instance(popup),
            Rect::new(53.0, 7.0, 22.0, 18.0),
        );
        scene.get_mut(n).unwrap().z_index = 20;

        // A rounded window at (5, 61), 61 logical wide (a 92 px buffer for 91.5), with a
        // viewport-scaled subsurface at (14, 10) in it, as Chrome's delegated compositing makes:
        // 22x14 logical, a 33x21 buffer, at 28.5, 106.5 on screen, so 29, 107.
        let (parent, _) = add_checker_surface(
            &mut offscreen,
            &mut scene,
            &mut textures,
            11,
            (92, 60),
            (61.0, 40.0),
        );
        let (sub, sub_rgba) = add_checker_surface(
            &mut offscreen,
            &mut scene,
            &mut textures,
            12,
            (33, 21),
            (22.0, 14.0),
        );
        scene.surfaces.attach_subsurface(parent, sub);
        let pn = scene.add_node(
            scene.root,
            instance(parent),
            Rect::new(5.0, 61.0, 61.0, 40.0),
        );
        scene.get_mut(pn).unwrap().clip = Some(Squircle::new(4.0, 2.0));
        scene.get_mut(pn).unwrap().z_index = 30;
        // Node rects are in world units (a child is not offset by its parent's rect).
        let sn = scene.add_node(pn, instance(sub), Rect::new(19.0, 71.0, 22.0, 14.0));
        scene.get_mut(sn).unwrap().z_index = 31;

        let graph = RenderGraph::compile_for_output(
            &scene,
            output,
            vec![output],
            crate::KmsCapabilities {
                direct_scanout_enabled: false,
                scale: 1.5,
                ..crate::KmsCapabilities::default()
            },
            None,
        );
        let (stats, img) = offscreen
            .render_rgba(&graph, &textures)
            .expect("render at scale 1.5");
        assert_eq!((img.width, img.height), (300, 300));
        assert_eq!(
            stats.offscreen_group_passes, 1,
            "the subsurface goes through a group"
        );

        let off = [
            ("toplevel", off_grid(&img, &top_rgba, 60, 60, 8, 8)),
            ("popup", off_grid(&img, &popup_rgba, 33, 27, 80, 11)),
            ("subsurface", off_grid(&img, &sub_rgba, 33, 21, 29, 107)),
        ];
        assert!(
            off.iter().all(|(_, n)| *n == 0),
            "buffer pixels not on screen 1:1: {off:?}"
        );
    }
}
