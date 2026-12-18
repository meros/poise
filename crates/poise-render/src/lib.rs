//! Plane 4: Explicit Render Graph DAG, Direct Scanout analyzer, Liquid Glass / blur passes,
//! Recording backend (Tier 2 tests), and optional Smithay GLES3 backend.

pub mod backend;
#[cfg(feature = "gles")]
pub mod gles;
pub mod graph;

pub use backend::{FrameStats, RecordingBackend, RenderBackend, RenderError};
pub use graph::{DrawOp, PassId, PassKind, RenderGraph, RenderPass};
