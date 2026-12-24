//! Plane 4: Explicit Render Graph DAG, Direct Scanout & KMS Hardware Cursor analyzer,
//! Liquid Glass / Dual-Kawase blur passes, Recording backend (Tier 2 tests), RGBA PNG
//! golden-frame diffing, Stage 1 Smithay GLES3 backend, and Stage 2 Vulkan 1.3 linear
//! `F16` / HDR10 backend.

pub mod backend;
#[cfg(any(feature = "gles", feature = "vulkan"))]
mod damage;
#[cfg(any(feature = "gles", feature = "vulkan"))]
mod edge_fill;
pub mod font;
#[cfg(any(feature = "gles", feature = "vulkan"))]
mod geometry;
#[cfg(feature = "gles")]
pub mod gles;
pub mod graph;
pub mod memory;
#[cfg(feature = "gles")]
pub mod offscreen;
#[cfg(any(feature = "gles", feature = "vulkan"))]
pub mod pipeline;
pub mod png;
#[cfg(feature = "gles")]
pub mod shaders;
#[cfg(any(feature = "gles", feature = "vulkan"))]
mod targets;
#[cfg(feature = "vulkan")]
pub mod vulkan;
#[cfg(feature = "gles")]
pub mod wallpaper;

pub use backend::{
    ActiveRendererKind, FrameCpuTimes, FrameStats, HdrFrame, RecordingBackend, RenderBackend,
    RenderError, RendererPreference,
};
pub use graph::{
    CursorDescriptor, CursorPlanePlan, CustomPassSpec, CustomUniformValue, DrawOp, KmsCapabilities,
    KmsScanoutPlan, OverlayPlanePlan, PassId, PassKind, PrimaryPlanePlan, RenderGraph, RenderPass,
    ScanoutDemotionReason, SceneSpace, ramp_texels,
};
#[cfg(any(feature = "gles", feature = "vulkan"))]
pub use pipeline::{Plane4Renderer, RendererSelectionReport};
pub use png::{GoldenDiff, PngError, RgbaFrame};
#[cfg(any(feature = "gles", feature = "vulkan"))]
pub use targets::{FLOAT_HOLD, OutputPoolKey, TargetFormat, scene_format_for};
#[cfg(feature = "vulkan")]
pub use vulkan::{
    CaptureLook, DmabufDesc, DmabufFormat, DmabufPlane, GpuWaker, VulkanCapabilities,
    VulkanDevicePreference, VulkanRenderBackend,
};
