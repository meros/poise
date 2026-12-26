//! Poise's look "Edge, lift, glass": draws a `Desktop` (contract 2) into scene nodes with rings,
//! shadows, blur, titles, agent tags and motion. It knows no window manager.
//!
//! Zero Wayland, Smithay, OS, or GPU dependencies.

mod cover;
mod edge;
mod journey;
mod look;
mod opening;
mod overview;
mod passage;
pub mod reconciler;
pub mod settle;

pub use edge::EdgeStyle;
pub use reconciler::{ReconcilerConfig, ResizeKind, SceneReconciler, Surroundings};
