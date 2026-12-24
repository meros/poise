//! The scene: a graph that is kept between frames. Its nodes have transforms, and one surface can
//! stand in several places.
//!
//! Zero Wayland, Smithay, OS, or GPU dependencies.

pub mod damage;
mod fingerprint;
pub use fingerprint::Fingerprint;

/// A set of surfaces hashed with [`Fingerprint`], not SipHash: the backend and the renderer build
/// these over the paint order on every frame. Keys are ids Poise made, not input from outside.
pub type SurfaceSet =
    std::collections::HashSet<SurfaceId, std::hash::BuildHasherDefault<Fingerprint>>;
/// A map from surfaces, hashed as [`SurfaceSet`] is.
pub type SurfaceMap<V> =
    std::collections::HashMap<SurfaceId, V, std::hash::BuildHasherDefault<Fingerprint>>;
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
pub use lock::{SESSION_LOCK_NAMESPACE, session_lock_fade_overrides, session_lock_overrides};
pub use motion::{NodeView, Transition, VelocityTracker};
pub use overlay::{
    CalloutAccent, CalloutKind, DEFAULT_SPOTLIGHT_DIM_OPACITY, MAX_SPOTLIGHT_DIM_OPACITY,
    OverlayState, SpatialCallout, SpotlightConfig, WalkthroughGuide, WalkthroughStep,
    clamp_local_rect, project_local_rect,
};
pub use poise_types::{FontFamily, TextFont, TextMeasure, TextRender};
pub use surface::{
    BufferHandle, BufferPlacement, EffectShape, EffectShapeDecodeError, InputRegion, InputRegionOp,
    MAX_EFFECT_SHAPES, ResizeSnapshot, SurfaceEffectShapeState, SurfaceId, SurfaceSource,
    SurfaceStore, decode_wl_fixed_shapes, dominant_edge_color, encode_wl_fixed_shapes,
    sample_dominant_edge_color,
};
