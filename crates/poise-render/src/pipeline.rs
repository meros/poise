//! Unified Plane 4 renderer selection (`GLES3` alongside `Vulkan 1.3`) with graceful fallback.
//!
//! Encapsulates runtime backend choice (`--renderer auto|gles|vulkan` or `config.renderer`):
//! - `Vulkan`: initializes `VulkanRenderBackend`; falls back to `OffscreenGlesRenderer` with a
//!   warning if Vulkan 1.3 or an ICD is unavailable.
//! - `Gles`: initializes `OffscreenGlesRenderer` directly.
//! - `Auto`: probes hardware Vulkan 1.3 when HDR is requested or Vulkan hardware is present,
//!   otherwise uses GLES3 (with seamless fallback whenever Vulkan is absent).

#[cfg(feature = "vulkan")]
use tracing::{info, warn};

use crate::backend::{ActiveRendererKind, FrameStats, HdrFrame, RenderError, RendererPreference};
#[cfg(feature = "gles")]
use crate::gles::OffscreenGlesRenderer;
use crate::graph::RenderGraph;
use crate::png::RgbaFrame;
#[cfg(feature = "vulkan")]
use crate::vulkan::{VulkanCapabilities, VulkanDevicePreference, VulkanRenderBackend};

/// Summary of the active Plane 4 renderer backend and its capabilities.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RendererSelectionReport {
    pub requested: RendererPreference,
    pub active: ActiveRendererKind,
    pub device_name: String,
    pub fallback_reason: Option<String>,
    pub supports_hdr10: bool,
}

/// Runtime-selectable Plane 4 offscreen/compositor renderer wrapping GLES3 and Vulkan 1.3.
pub enum Plane4Renderer {
    #[cfg(feature = "gles")]
    Gles(Box<OffscreenGlesRenderer>),
    #[cfg(feature = "vulkan")]
    Vulkan(Box<VulkanRenderBackend>),
}

impl Plane4Renderer {
    /// Initialize a Plane 4 renderer honoring `preference` with graceful fallback to GLES3.
    ///
    /// When `prefer_software` is `true`, prefers deterministic software drivers (`llvmpipe` /
    /// Mesa Lavapipe) for hermetic test runs.
    pub fn new(
        preference: RendererPreference,
        prefer_software: bool,
    ) -> Result<(Self, RendererSelectionReport), RenderError> {
        match preference {
            RendererPreference::Vulkan => {
                #[cfg(feature = "vulkan")]
                {
                    let dev_pref = if prefer_software {
                        VulkanDevicePreference::Software
                    } else {
                        VulkanDevicePreference::Auto
                    };
                    match VulkanRenderBackend::new(dev_pref) {
                        Ok(vk) => {
                            let caps = vk.capabilities().clone();
                            let report = RendererSelectionReport {
                                requested: preference,
                                active: ActiveRendererKind::Vulkan,
                                device_name: caps.device_name,
                                fallback_reason: None,
                                supports_hdr10: caps.supports_hdr10_format
                                    && caps.supports_f16_storage,
                            };
                            info!(
                                renderer = "vulkan",
                                device = %report.device_name,
                                hdr10 = report.supports_hdr10,
                                "selected Plane 4 Vulkan 1.3 renderer"
                            );
                            Ok((Self::Vulkan(Box::new(vk)), report))
                        }
                        Err(err) => {
                            warn!(
                                error = %err,
                                "Vulkan 1.3 renderer unavailable; gracefully falling back to GLES3"
                            );
                            #[cfg(feature = "gles")]
                            {
                                let gles = if prefer_software {
                                    OffscreenGlesRenderer::new_software()?
                                } else {
                                    OffscreenGlesRenderer::new_auto()?
                                };
                                let report = RendererSelectionReport {
                                    requested: preference,
                                    active: ActiveRendererKind::Gles,
                                    device_name: gles.gl_renderer_name().to_string(),
                                    fallback_reason: Some(err.to_string()),
                                    supports_hdr10: false,
                                };
                                Ok((Self::Gles(Box::new(gles)), report))
                            }
                            #[cfg(not(feature = "gles"))]
                            {
                                Err(err)
                            }
                        }
                    }
                }
                #[cfg(not(feature = "vulkan"))]
                {
                    #[cfg(feature = "gles")]
                    {
                        let gles = if prefer_software {
                            OffscreenGlesRenderer::new_software()?
                        } else {
                            OffscreenGlesRenderer::new_auto()?
                        };
                        let report = RendererSelectionReport {
                            requested: preference,
                            active: ActiveRendererKind::Gles,
                            device_name: gles.gl_renderer_name().to_string(),
                            fallback_reason: Some(
                                "poise-render built without `vulkan` feature".to_string(),
                            ),
                            supports_hdr10: false,
                        };
                        Ok((Self::Gles(Box::new(gles)), report))
                    }
                    #[cfg(not(feature = "gles"))]
                    {
                        Err(RenderError::Backend(
                            "no GPU renderer features enabled".to_string(),
                        ))
                    }
                }
            }
            RendererPreference::Auto => {
                // In Auto mode, prefer hardware Vulkan 1.3 if available; otherwise use GLES3.
                #[cfg(feature = "vulkan")]
                if !prefer_software && let Ok(vk) = VulkanRenderBackend::new_hardware_only() {
                    let caps = vk.capabilities().clone();
                    let report = RendererSelectionReport {
                        requested: preference,
                        active: ActiveRendererKind::Vulkan,
                        device_name: caps.device_name,
                        fallback_reason: None,
                        supports_hdr10: caps.supports_hdr10_format && caps.supports_f16_storage,
                    };
                    info!(
                        renderer = "vulkan",
                        device = %report.device_name,
                        "auto-selected hardware Vulkan 1.3 renderer"
                    );
                    return Ok((Self::Vulkan(Box::new(vk)), report));
                }
                #[cfg(feature = "gles")]
                {
                    let gles = if prefer_software {
                        OffscreenGlesRenderer::new_software()?
                    } else {
                        OffscreenGlesRenderer::new_auto()?
                    };
                    let report = RendererSelectionReport {
                        requested: preference,
                        active: ActiveRendererKind::Gles,
                        device_name: gles.gl_renderer_name().to_string(),
                        fallback_reason: None,
                        supports_hdr10: false,
                    };
                    Ok((Self::Gles(Box::new(gles)), report))
                }
                #[cfg(not(feature = "gles"))]
                {
                    #[cfg(feature = "vulkan")]
                    {
                        let vk = VulkanRenderBackend::new_auto()?;
                        let caps = vk.capabilities().clone();
                        let report = RendererSelectionReport {
                            requested: preference,
                            active: ActiveRendererKind::Vulkan,
                            device_name: caps.device_name,
                            fallback_reason: None,
                            supports_hdr10: caps.supports_hdr10_format && caps.supports_f16_storage,
                        };
                        Ok((Self::Vulkan(Box::new(vk)), report))
                    }
                    #[cfg(not(feature = "vulkan"))]
                    {
                        Err(RenderError::Backend(
                            "no GPU renderer features enabled".to_string(),
                        ))
                    }
                }
            }
            RendererPreference::Gles => {
                #[cfg(feature = "gles")]
                {
                    let gles = if prefer_software {
                        OffscreenGlesRenderer::new_software()?
                    } else {
                        OffscreenGlesRenderer::new_auto()?
                    };
                    let report = RendererSelectionReport {
                        requested: preference,
                        active: ActiveRendererKind::Gles,
                        device_name: gles.gl_renderer_name().to_string(),
                        fallback_reason: None,
                        supports_hdr10: false,
                    };
                    Ok((Self::Gles(Box::new(gles)), report))
                }
                #[cfg(not(feature = "gles"))]
                {
                    Err(RenderError::Backend(
                        "GLES3 renderer requested but `gles` feature is disabled".to_string(),
                    ))
                }
            }
        }
    }

    #[must_use]
    pub fn kind(&self) -> ActiveRendererKind {
        match self {
            #[cfg(feature = "gles")]
            Self::Gles(_) => ActiveRendererKind::Gles,
            #[cfg(feature = "vulkan")]
            Self::Vulkan(_) => ActiveRendererKind::Vulkan,
        }
    }

    #[cfg(feature = "vulkan")]
    #[must_use]
    pub fn vulkan_capabilities(&self) -> Option<&VulkanCapabilities> {
        match self {
            Self::Vulkan(vk) => Some(vk.capabilities()),
            #[cfg(feature = "gles")]
            Self::Gles(_) => None,
        }
    }

    /// Upload an RGBA8 buffer keyed by `buffer_id` into the active renderer backend.
    pub fn import_rgba8(
        &mut self,
        buffer_id: u64,
        width: u32,
        height: u32,
        rgba: &[u8],
        opaque: bool,
    ) -> Result<(), RenderError> {
        match self {
            #[cfg(feature = "gles")]
            Self::Gles(gles) => {
                let tex = gles.import_texture(rgba, width, height, opaque)?;
                gles.textures.insert(buffer_id, tex);
                Ok(())
            }
            #[cfg(feature = "vulkan")]
            Self::Vulkan(vk) => vk.import_rgba8(buffer_id, width, height, rgba, opaque),
        }
    }

    pub fn remove_texture(&mut self, buffer_id: u64) {
        match self {
            #[cfg(feature = "gles")]
            Self::Gles(gles) => gles.remove_texture(buffer_id),
            #[cfg(feature = "vulkan")]
            Self::Vulkan(vk) => vk.remove_texture(buffer_id),
        }
    }

    /// Render `graph` to an 8-bit `RgbaFrame`.
    pub fn render_rgba(
        &mut self,
        graph: &RenderGraph,
    ) -> Result<(FrameStats, RgbaFrame), RenderError> {
        match self {
            #[cfg(feature = "gles")]
            Self::Gles(gles) => {
                let (frame, stats) = gles.render_graph(graph)?;
                Ok((stats, frame))
            }
            #[cfg(feature = "vulkan")]
            Self::Vulkan(vk) => vk.render_rgba(graph),
        }
    }

    /// Render `graph` to a high-precision floating-point `HdrFrame`.
    ///
    /// On Vulkan 1.3 this executes the native `RGBA16F` -> `RGBA32F` HDR pipeline; on GLES3 it
    /// promotes the 8-bit SDR readback into an `HdrFrame`.
    pub fn render_hdr(
        &mut self,
        graph: &RenderGraph,
    ) -> Result<(FrameStats, HdrFrame), RenderError> {
        match self {
            #[cfg(feature = "vulkan")]
            Self::Vulkan(vk) => vk.render_hdr(graph),
            #[cfg(feature = "gles")]
            Self::Gles(gles) => {
                let (frame, stats) = gles.render_graph(graph)?;
                let floats = frame.data.iter().map(|&b| f32::from(b) / 255.0).collect();
                let hdr = HdrFrame::from_f32(
                    frame.width,
                    frame.height,
                    floats,
                    graph.output_color.clone(),
                )?;
                Ok((stats, hdr))
            }
        }
    }
}
