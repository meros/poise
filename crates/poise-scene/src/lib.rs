//! The scene: a graph that is kept between frames. Its nodes have transforms, and one surface can
//! stand in several places.
//!
//! Zero Wayland, Smithay, OS, or GPU dependencies.

pub mod damage;
mod fingerprint;
pub use fingerprint::Fingerprint;
use poise_types::SurfaceId;

/// A set of surfaces hashed with [`Fingerprint`], not SipHash: the backend and the renderer build
/// these over the paint order on every frame. Keys are ids Poise made, not input from outside.
pub type SurfaceSet =
    std::collections::HashSet<SurfaceId, std::hash::BuildHasherDefault<Fingerprint>>;
/// A map from surfaces, hashed as [`SurfaceSet`] is.
pub type SurfaceMap<V> =
    std::collections::HashMap<SurfaceId, V, std::hash::BuildHasherDefault<Fingerprint>>;
pub mod blur_region;
pub mod cover;
pub mod frame;
pub mod graph;
pub mod lock;
pub mod motion;
mod part_surface;
pub mod surface;

pub use blur_region::blur_shapes;
pub use cover::Covers;
pub use damage::{DamageTracker, NodeDamageState};
pub use frame::{Corner, Geometry, Hold, Part, PartShape};
pub use graph::{
    About, CrossfadeParams, HeavySides, HitTag, ResolvedClip, ResolvedGlass, ResolvedNode,
    RoundedRect, SceneGraph, SceneNode, SceneNodeId, SceneNodeKind, SceneOverride, ViewCut,
};
pub use lock::{SESSION_LOCK_NAMESPACE, session_lock_fade_overrides, session_lock_overrides};
pub use motion::{NodeView, Transition, VelocityTracker};
pub use part_surface::{PartNode, part_fill_on, part_line, part_surface};
pub use poise_types::{FontFamily, TextFont, TextMeasure, TextRender};
pub use surface::{
    BufferHandle, BufferPlacement, EffectShape, EffectShapeDecodeError, InputRegion, InputRegionOp,
    MAX_EFFECT_SHAPES, ResizeSnapshot, SurfaceEffectShapeState, SurfaceSource, SurfaceStore,
    decode_wl_fixed_shapes, encode_wl_fixed_shapes,
};
