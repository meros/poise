//! Smithay compositor backend: headless (CI/harness) and nested winit/GLES3,
//! plus swaypplet glass surface protocol extensions (`wlrfx-background-effect-shape-v1` v2,
//! `wp-alpha-modifier-v1`, `zwlr-layer-shell-v1`).

pub mod headless;
pub mod ipc;
pub mod nested;
pub mod protocols;
pub mod state;

pub use headless::{HeadlessConfig, run_headless};
pub use nested::{NestedConfig, run_nested};
pub use state::PoiseState;
