//! The engine: Wayland through Smithay, screens (DRM/KMS), devices (libinput, libseat), the lock
//! and the loop. It can also run in a window, without a screen, or without drawing.

pub use poise_host::child_env;
pub mod counters;
pub mod desktop_compat;
pub mod dnd_icon;
pub mod drm;
pub mod engine;
pub mod headless;
pub mod host;
pub mod idle_inhibit;
pub mod input_protocols;
pub mod ipc_host;
pub mod keyboard_leds;
pub mod keys;
pub mod late_pointer;
pub(crate) mod lock_fade;
pub mod nested;
pub mod outputs;
pub mod popups;
pub mod protocols;
pub mod renderer;
pub mod runtime;
mod runtime_settings;
pub mod safety;
pub mod selection_focus;
pub mod session_env;
pub mod session_lock;
pub mod shell_box;
mod shell_call;
pub mod software_render;
pub mod spring_clock;
pub mod state;
pub mod toplevel_policy;
pub mod transaction;
pub mod virtual_input;
mod vulkan_window;
pub mod world;
pub mod xcursor;
pub mod xdg_ping;
pub mod xwayland;

pub use drm::{DrmConfig, run_drm};
pub use headless::{HeadlessConfig, run_headless, run_headless_with_ready};
pub use nested::{NestedConfig, run_nested, run_offscreen_gles};
pub use poise_render::RendererPreference;
pub use poise_render::font::{FontSettings, FontSource, configure_fonts, update_font_description};
pub use state::PoiseState;
