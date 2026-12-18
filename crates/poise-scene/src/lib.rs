//! Plane 2: Retained, transformable, multi-instanced scene graph.
//!
//! Zero Wayland, Smithay, OS, or GPU dependencies.

pub mod damage;
pub mod graph;
pub mod reconciler;
pub mod surface;

pub use damage::DamageTracker;
pub use graph::{
    ResolvedGlass, ResolvedNode, SceneGraph, SceneNode, SceneNodeId, SceneNodeKind, SceneOverride,
};
pub use reconciler::{
    AgentStatus, DEFAULT_PROVENANCE_PULSE_MS, ProvenanceKind, ProvenancePulse, ReconcilerConfig,
    SceneReconciler,
};
pub use surface::{
    BufferHandle, EffectShape, EffectShapeDecodeError, InputRegion, InputRegionOp,
    MAX_EFFECT_SHAPES, SurfaceEffectShapeState, SurfaceId, SurfaceSource, SurfaceStore,
    decode_wl_fixed_shapes, encode_wl_fixed_shapes,
};
