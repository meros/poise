//! Drawing: the render graph made from a scene, the GLES and Vulkan renderers that draw it, blur
//! and glass, text, and the plan for what goes straight to the screen (scanout and the hardware
//! cursor). A recording backend and golden pictures are for the tests.

pub mod backend;
pub mod copies;
#[cfg(any(feature = "gles", feature = "vulkan"))]
mod damage;
#[cfg(feature = "vulkan")]
mod driver_time;
#[cfg(any(feature = "gles", feature = "vulkan"))]
mod edge_fill;
pub mod font;
#[cfg(any(feature = "gles", feature = "vulkan"))]
mod geometry;
#[cfg(feature = "gles")]
pub mod gles;
pub mod graph;
mod kept;
pub mod memory;
#[cfg(feature = "gles")]
pub mod offscreen;
#[cfg(any(feature = "gles", feature = "vulkan"))]
pub mod pipeline;
pub mod png;
#[cfg(feature = "gles")]
pub mod shaders;
#[cfg(any(feature = "gles", feature = "vulkan"))]
mod spectrum;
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
#[cfg(feature = "vulkan")]
pub use driver_time::{DriverTime, driver_call, take_driver_time};
pub use graph::{
    CursorDescriptor, CursorPlanePlan, DrawOp, KmsCapabilities, KmsScanoutPlan, OverlayPlanePlan,
    PassId, PassKind, PrimaryPlanePlan, RenderGraph, RenderPass, ScanoutDemotionReason, SceneSpace,
    ramp_texels,
};
pub use kept::KeptGraph;
#[cfg(any(feature = "gles", feature = "vulkan"))]
pub use pipeline::RendererSelectionReport;
pub use png::{GoldenDiff, PngError, RgbaFrame};
#[cfg(any(feature = "gles", feature = "vulkan"))]
pub use targets::{FLOAT_HOLD, OutputPoolKey, TargetFormat, scene_format_for};
#[cfg(feature = "vulkan")]
pub use vulkan::{
    CaptureLook, DmabufDesc, DmabufFormat, DmabufPlane, GpuWaker, VulkanCapabilities,
    VulkanDevicePreference, VulkanRenderBackend,
};
