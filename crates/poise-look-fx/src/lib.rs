//! The SwayFX-like look of Poise: draws a `Desktop` (contract 2) into scene nodes with borders,
//! shadows, blur, titles, halos, badges and motion. It knows no window manager.
//!
//! Zero Wayland, Smithay, OS, or GPU dependencies.

mod cover;
mod edge;
mod look;
mod overlays;
pub mod reconciler;
pub mod settle;

pub use edge::EdgeStyle;
pub use reconciler::{
    DEFAULT_TAB_BAR_HEIGHT, ReconcilerConfig, ResizeKind, SceneReconciler, Surroundings,
    badge_glass_material,
};
