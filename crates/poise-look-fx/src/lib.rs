//! The SwayFX-like look of Poise: turns WM state into scene nodes with borders, shadows, blur,
//! tab bars, agent halos and motion.
//!
//! Zero Wayland, Smithay, OS, or GPU dependencies.

mod overlays;
pub mod reconciler;

pub use reconciler::{
    ActiveWorkspaceTransform, AgentStatus, DEFAULT_PROVENANCE_PULSE_MS, ProvenanceKind,
    ProvenancePulse, ReconcilerConfig, ResizeKind, SceneReconciler,
};
