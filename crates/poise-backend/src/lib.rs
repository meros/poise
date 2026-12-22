//! Smithay Wayland protocol + backend adapter for Poise (headless, nested winit, offscreen GLES3,
//! and bare-metal DRM/KMS + libinput + libseat).

pub mod ai_bridge;
#[cfg(feature = "ai")]
pub mod ai_ipc;
#[cfg(not(feature = "ai"))]
pub mod ai_ipc {
    //! Zero-cost stub when the `ai` Cargo feature is disabled.
    use std::io;
    use std::path::{Path, PathBuf};
    use std::time::Instant;

    use calloop::LoopHandle;
    use poise_wm::WindowId;

    use crate::state::PoiseState;

    /// Derive a deterministic sibling `POISE_AI_SOCK` path next to `ipc_socket`.
    #[must_use]
    pub fn default_ai_socket_for_ipc(ipc_socket: &Path) -> PathBuf {
        let parent = ipc_socket.parent().unwrap_or_else(|| Path::new("/tmp"));
        let stem = ipc_socket
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("poise");
        parent.join(format!("{stem}.ai.sock"))
    }

    /// Zero-sized no-op AI IPC server stub when the `ai` feature is disabled.
    #[derive(Debug, Default)]
    pub struct AiIpcServer;

    impl AiIpcServer {
        pub fn bind(_path: &Path) -> io::Result<Self> {
            Ok(Self)
        }

        #[inline]
        pub fn attach_loop(&mut self, _loop_handle: LoopHandle<'static, PoiseState>) {}

        #[inline]
        #[must_use]
        pub const fn next_deadline(&self) -> Option<Instant> {
            None
        }
    }

    #[inline]
    pub fn poll_ai_ipc(_server: &mut AiIpcServer, _state: &mut PoiseState) {}

    #[inline]
    pub fn dispatch_local_approval_action(
        _state: &mut PoiseState,
        _approve: bool,
        _workspace: Option<String>,
        _window: Option<WindowId>,
    ) {
    }

    #[inline]
    pub fn dispatch_local_palette_intent(_state: &mut PoiseState, _query: &str) {}
}
pub use poise_host::child_env;
pub mod counters;
pub mod desktop_compat;
pub mod dnd_icon;
pub mod drm;
pub mod headless;
pub mod host;
pub mod idle_inhibit;
pub mod input_protocols;
pub mod ipc;
pub mod keyboard_leds;
pub mod keys;
pub mod late_pointer;
pub mod nested;
pub mod outputs;
pub mod popups;
pub mod protocols;
pub mod runtime;
pub mod safety;
pub mod selection_focus;
pub mod session_env;
pub mod session_lock;
pub mod state;
pub mod toplevel_policy;
#[cfg(feature = "ai")]
pub mod virtual_input;
#[cfg(not(feature = "ai"))]
pub mod virtual_input {
    //! Zero-cost stub when the `ai` Cargo feature is disabled.
}
pub mod world;
pub mod xcursor;
pub mod xdg_ping;
pub mod xwayland;

pub use ai_bridge::{AiRuntimeBridge, TelemetryBridge};
pub use ai_ipc::{AiIpcServer, default_ai_socket_for_ipc};
pub use drm::{DrmConfig, run_drm};
pub use headless::{HeadlessConfig, run_headless, run_headless_with_ready};
pub use nested::{NestedConfig, run_nested, run_offscreen_gles};
pub use poise_render::RendererPreference;
pub use poise_render::font::{FontSettings, FontSource, configure_fonts, update_font_description};
pub use state::PoiseState;
