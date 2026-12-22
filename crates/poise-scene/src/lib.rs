//! Plane 2: Retained, transformable, multi-instanced scene graph.
//!
//! Zero Wayland, Smithay, OS, or GPU dependencies.

pub mod damage;
pub mod graph;
pub mod lock;
pub mod motion;
pub mod overlay;
pub mod surface;

pub use damage::{DamageTracker, NodeDamageState};
pub use graph::{
    CrossfadeParams, HitTag, ResolvedClip, ResolvedGlass, ResolvedNode, SceneGraph, SceneNode,
    SceneNodeId, SceneNodeKind, SceneOverride,
};
pub use lock::{SESSION_LOCK_NAMESPACE, session_lock_overrides};
pub use motion::{NodeView, Transition, VelocityTracker};
pub use overlay::{
    CalloutAccent, CalloutKind, DEFAULT_SPOTLIGHT_DIM_OPACITY, MAX_SPOTLIGHT_DIM_OPACITY,
    OverlayState, SpatialCallout, SpotlightConfig, WalkthroughGuide, WalkthroughStep,
    clamp_local_rect, project_local_rect,
};
pub use poise_types::{FontFamily, TextFont, TextMeasure, TextRender};
pub use surface::{
    BufferHandle, EffectShape, EffectShapeDecodeError, InputRegion, InputRegionOp,
    MAX_EFFECT_SHAPES, ResizeSnapshot, SurfaceEffectShapeState, SurfaceId, SurfaceSource,
    SurfaceStore, decode_wl_fixed_shapes, encode_wl_fixed_shapes, sample_dominant_edge_color,
};
