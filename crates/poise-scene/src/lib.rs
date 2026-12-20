//! Plane 2: Retained, transformable, multi-instanced scene graph.
//!
//! Zero Wayland, Smithay, OS, or GPU dependencies.

pub mod damage;
pub mod graph;
pub mod overlay;
pub mod reconciler;
pub mod surface;

pub use damage::{DamageTracker, NodeDamageState};
pub use graph::{
    CrossfadeParams, ResolvedClip, ResolvedGlass, ResolvedNode, SceneGraph, SceneNode, SceneNodeId,
    SceneNodeKind, SceneOverride,
};
pub use overlay::{
    CalloutAccent, CalloutKind, DEFAULT_SPOTLIGHT_DIM_OPACITY, MAX_SPOTLIGHT_DIM_OPACITY,
    OverlayState, SpatialCallout, SpotlightConfig, WalkthroughGuide, WalkthroughStep,
    clamp_local_rect, project_local_rect,
};
pub use reconciler::{
    ActiveWorkspaceTransform, AgentStatus, DEFAULT_PROVENANCE_PULSE_MS, ProvenanceKind,
    ProvenancePulse, ReconcilerConfig, ResizeKind, SceneReconciler,
};
pub use surface::{
    BufferHandle, EffectShape, EffectShapeDecodeError, InputRegion, InputRegionOp,
    MAX_EFFECT_SHAPES, ResizeSnapshot, SurfaceEffectShapeState, SurfaceId, SurfaceSource,
    SurfaceStore, decode_wl_fixed_shapes, encode_wl_fixed_shapes, sample_dominant_edge_color,
};
