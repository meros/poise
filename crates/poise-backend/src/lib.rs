//! Smithay Wayland protocol + backend adapter for Poise (headless, nested winit, offscreen GLES3,
//! and bare-metal DRM/KMS + libinput + libseat).

pub mod ai_ipc;
pub mod child_env;
pub mod desktop_compat;
pub mod drm;
pub mod headless;
pub mod input_protocols;
pub mod ipc;
pub mod keys;
pub mod nested;
pub mod outputs;
pub mod popups;
pub mod protocols;
pub mod runtime;
pub mod safety;
pub mod session_env;
pub mod state;
pub mod toplevel_policy;
pub mod virtual_input;
pub mod xcursor;
pub mod xwayland;

pub use ai_ipc::{AiIpcServer, default_ai_socket_for_ipc};
pub use drm::{DrmConfig, run_drm};
pub use headless::{HeadlessConfig, run_headless, run_headless_with_ready};
pub use nested::{NestedConfig, run_nested, run_offscreen_gles};
pub use poise_render::RendererPreference;
pub use state::PoiseState;
