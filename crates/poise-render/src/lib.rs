//! Plane 4: Explicit Render Graph DAG, Direct Scanout & KMS Hardware Cursor analyzer,
//! Liquid Glass / Dual-Kawase blur passes, Recording backend (Tier 2 tests), RGBA PNG
//! golden-frame diffing, and optional Smithay GLES3 (windowed, DRM/KMS, and headless
//! `llvmpipe` offscreen) backend.

pub mod backend;
pub mod font;
#[cfg(feature = "gles")]
pub mod gles;
pub mod graph;
#[cfg(feature = "gles")]
pub mod offscreen;
pub mod png;
#[cfg(feature = "gles")]
pub mod shaders;

pub use backend::{FrameStats, RecordingBackend, RenderBackend, RenderError};
pub use graph::{
    CursorDescriptor, CursorPlanePlan, DrawOp, KmsCapabilities, KmsScanoutPlan, PassId, PassKind,
    PrimaryPlanePlan, RenderGraph, RenderPass, ScanoutDemotionReason,
};
pub use png::{GoldenDiff, PngError, RgbaFrame};
