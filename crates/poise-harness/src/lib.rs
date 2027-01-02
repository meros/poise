//! Starts a whole Poise without a screen, on sockets of its own, and drives it with real Wayland
//! clients, keys, pointer and IPC. How to write a test: `docs/internals/TESTING.md`.

use poise_buffer::CardFile;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub mod capture;
pub mod common;
pub mod frame;
pub mod shm;
pub mod wait;

use poise_ai::AiClient;
use poise_backend::HeadlessConfig;
use poise_backend::headless::run_headless_with_ready;
use poise_config::PoiseConfig;
use poise_golden::Golden as _;
use poise_ipc::{IpcClient, IpcOutput, IpcTreeNode, IpcWorkspace};
use poise_render::{RendererPreference, RgbaFrame};
use shm::{shm_buffer, solid};
use tempfile::TempDir;
use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_keyboard, wl_output, wl_pointer, wl_region,
    wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_subcompositor, wl_subsurface, wl_surface,
};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::ext::session_lock::v1::client::{
    ext_session_lock_manager_v1::ExtSessionLockManagerV1,
    ext_session_lock_surface_v1::{self, ExtSessionLockSurfaceV1},
    ext_session_lock_v1::{self, ExtSessionLockV1},
};
use wayland_protocols::wp::alpha_modifier::v1::client::{
    wp_alpha_modifier_surface_v1::WpAlphaModifierSurfaceV1, wp_alpha_modifier_v1::WpAlphaModifierV1,
};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
    wp_fractional_scale_v1::{self, WpFractionalScaleV1},
};
use wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_dmabuf_v1::{
    self, ZwpLinuxDmabufV1,
};
use wayland_protocols::wp::viewporter::client::{
    wp_viewport::WpViewport, wp_viewporter::WpViewporter,
};
use wayland_protocols::xdg::decoration::zv1::client::{
    zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
    zxdg_toplevel_decoration_v1::{self, ZxdgToplevelDecorationV1},
};
use wayland_protocols::xdg::shell::client::{
    xdg_popup, xdg_positioner, xdg_surface, xdg_toplevel, xdg_wm_base,
};
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

pub mod hosted;
pub mod input_client;
pub mod on_card;
pub mod raw_client;
pub mod shortcuts;
pub mod taker;

pub mod wlrfx_client {
    #![allow(dead_code, non_camel_case_types, unused_unsafe, unused_variables)]
    #![allow(non_upper_case_globals, non_snake_case, unused_imports)]
    #![allow(missing_docs, clippy::all)]

    use wayland_client;
    use wayland_client::protocol::*;

    pub mod __interfaces {
        use wayland_client::backend as wayland_backend;
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!(
            "../poise-wayland/protocols/wlrfx-background-effect-shape-v1.xml"
        );
    }
    use self::__interfaces::*;

    wayland_scanner::generate_client_code!(
        "../poise-wayland/protocols/wlrfx-background-effect-shape-v1.xml"
    );
}

pub mod window_view_client {
    #![allow(dead_code, non_camel_case_types, unused_unsafe, unused_variables)]
    #![allow(non_upper_case_globals, non_snake_case, unused_imports)]
    #![allow(missing_docs, clippy::all)]

    use wayland_client;
    use wayland_client::protocol::*;

    pub mod __interfaces {
        use wayland_client::backend as wayland_backend;
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!(
            "../poise-wayland/protocols/poise-window-view-v1.xml"
        );
    }
    use self::__interfaces::*;

    wayland_scanner::generate_client_code!("../poise-wayland/protocols/poise-window-view-v1.xml");
}

use window_view_client::poise_window_view_manager_v1::PoiseWindowViewManagerV1;
use window_view_client::poise_window_view_v1::PoiseWindowViewV1;
use wlrfx_client::wlrfx_background_effect_shape_manager_v1::WlrfxBackgroundEffectShapeManagerV1;
use wlrfx_client::wlrfx_background_effect_shape_v1::WlrfxBackgroundEffectShapeV1;

/// Move a window, by its id, to `workspace` with a command: the active workspace stays.
///
/// # Panics
/// When the window is unknown or the command fails.
pub fn ai_move_window(ai: &mut AiClient, window: u64, workspace: &str) {
    let desktop = ai.get_desktop().expect("get_desktop");
    let node = desktop
        .windows
        .iter()
        .find(|w| w.id == window)
        .expect("the window to move")
        .node_id;
    let command = format!("[con_id={node}] move container to workspace {workspace}");
    let done = ai
        .run_commands(&command, None, false)
        .expect("move the window");
    assert!(done.failures.is_empty(), "{:?}", done.failures);
}

/// Live isolated headless Poise compositor instance managed by a test.
pub struct HeadlessCompositor {
    tmp: TempDir,
    pub wayland_socket: PathBuf,
    pub ipc_socket: PathBuf,
    pub ai_socket: PathBuf,
    stop: Box<dyn Fn() + Send + Sync>,
    handle: Option<JoinHandle<()>>,
}

/// The sockets of a Poise that starts.
struct Sockets {
    wayland_socket: PathBuf,
    ipc_socket: PathBuf,
    ai_socket: PathBuf,
}

type Ended = Result<(), Box<dyn std::error::Error>>;

impl HeadlessCompositor {
    pub fn start(width: u32, height: u32) -> Self {
        Self::start_with_config(width, height, Self::plain_config())
    }

    /// Like [`Self::start`], with a drawing GLES renderer if `gles`. A fading lock may take a
    /// minute to its first frame, not half a second, which a loaded machine can miss.
    pub fn start_with_patient_lock(width: u32, height: u32, gles: bool) -> Self {
        Self::start_cfg(HeadlessConfig {
            width,
            height,
            shell: poise_shell_i3::ShellI3::factory(Self::plain_config(), None),
            enable_offscreen_gles: gles,
            lock_first_frame_limit: Some(Duration::from_secs(60)),
            ..HeadlessConfig::default()
        })
    }

    pub fn plain_config() -> PoiseConfig {
        let mut config = PoiseConfig::default();
        // Zero gaps so exact integer tile fractions (e.g. 1280/2 = 640) are effortless to assert.
        config.layout.inner_gap = 0.0;
        config.layout.outer_gap = 0.0;
        config.appearance.border_width = 0.0;
        config.appearance.animate_layout = false;
        // Plain harness tests do not need an X display; the XWayland test opts in.
        config.xwayland = poise_config::XwaylandMode::Disable;
        config
    }

    pub fn start_with_config(width: u32, height: u32, config: PoiseConfig) -> Self {
        Self::start_internal(width, height, config, false, false)
    }

    pub fn start_with_config_file(width: u32, height: u32, config_path: PathBuf) -> Self {
        let mut config = PoiseConfig::load_file(&config_path).expect("load test config file");
        config.xwayland = poise_config::XwaylandMode::Disable;
        Self::start_cfg(HeadlessConfig {
            width,
            height,
            shell: poise_shell_i3::ShellI3::factory(config, Some(config_path)),
            ..HeadlessConfig::default()
        })
    }

    /// Start a headless compositor with a live Mesa `llvmpipe` offscreen GLES3 renderer enabled
    /// so tests can capture real GPU-rendered PNGs via [`Self::capture_png`].
    pub fn start_with_gles(
        width: u32,
        height: u32,
        config: PoiseConfig,
        manual_clock: bool,
    ) -> Self {
        Self::start_internal(width, height, config, true, manual_clock)
    }

    /// As [`Self::start_with_gles`] with a manual clock, with the renderer of `--renderer`. Vulkan
    /// draws on Lavapipe.
    pub fn start_with_renderer(
        width: u32,
        height: u32,
        config: PoiseConfig,
        renderer: RendererPreference,
    ) -> Self {
        Self::start_cfg(HeadlessConfig {
            width,
            height,
            shell: poise_shell_i3::ShellI3::factory(config, None),
            enable_offscreen_gles: true,
            manual_clock: true,
            renderer,
            ..HeadlessConfig::default()
        })
    }

    /// Start with a clock that moves only with [`Self::tick_ms`], so input times and springs are
    /// the test's to set.
    pub fn start_with_manual_clock(width: u32, height: u32, config: PoiseConfig) -> Self {
        Self::start_internal(width, height, config, false, true)
    }

    /// [`Self::start_with_manual_clock`] with a second output, `HEADLESS-2`, of the same size to
    /// the right.
    pub fn start_with_two_outputs(width: u32, height: u32, config: PoiseConfig) -> Self {
        Self::start_with_unlike_outputs((width, height), (width, height), config)
    }

    /// [`Self::start_with_two_outputs`] with a size for each of them.
    pub fn start_with_unlike_outputs(
        (width, height): (u32, u32),
        second: (u32, u32),
        config: PoiseConfig,
    ) -> Self {
        Self::start_cfg(HeadlessConfig {
            width,
            height,
            shell: poise_shell_i3::ShellI3::factory(config, None),
            manual_clock: true,
            more_outputs: vec![("HEADLESS-2".into(), second.0, second.1)],
            ..HeadlessConfig::default()
        })
    }

    /// [`Self::start_with_two_outputs`] with [`Self::capture`], which shows the output that has
    /// the focus.
    pub fn start_with_two_outputs_and_gles(width: u32, height: u32, config: PoiseConfig) -> Self {
        Self::start_cfg(HeadlessConfig {
            width,
            height,
            shell: poise_shell_i3::ShellI3::factory(config, None),
            enable_offscreen_gles: true,
            manual_clock: true,
            more_outputs: vec![("HEADLESS-2".into(), width, height)],
            ..HeadlessConfig::default()
        })
    }

    /// Start with another shell than the i3 one (`poise --shell`).
    pub fn start_with_shell(width: u32, height: u32, shell: poise_shell::ShellFactory) -> Self {
        Self::start_cfg(HeadlessConfig {
            width,
            height,
            shell,
            ..HeadlessConfig::default()
        })
    }

    /// Start drawing every frame with GLES on the GPU's render node, as the DRM backend does
    /// (60 Hz, client DMA-BUFs imported when drawn). Plain harness defaults otherwise.
    pub fn start_drawing_on_the_gpu(width: u32, height: u32) -> Self {
        Self::start_drawing_on_the_gpu_with(width, height, |_| {})
    }

    /// [`Self::start_drawing_on_the_gpu`] with something else in the config.
    pub fn start_drawing_on_the_gpu_with(
        width: u32,
        height: u32,
        change: impl FnOnce(&mut PoiseConfig),
    ) -> Self {
        Self::start_drawing_each_frame(width, height, true, RendererPreference::Gles, change)
    }

    /// The same with Vulkan, which also offers clients the GPU's dmabufs.
    pub fn start_drawing_on_the_gpu_with_vulkan(width: u32, height: u32) -> Self {
        Self::start_drawing_each_frame(width, height, true, RendererPreference::Vulkan, |_| {})
    }

    /// Start drawing every frame at the pace of a screen as on the GPU, but on llvmpipe: for tests
    /// of what Poise does around a frame. Work on the GPU holds up the frames of the desktop the
    /// tests run beside.
    pub fn start_drawing_in_software_with(
        width: u32,
        height: u32,
        change: impl FnOnce(&mut PoiseConfig),
    ) -> Self {
        Self::start_drawing_each_frame(width, height, false, RendererPreference::Gles, change)
    }

    /// The same on the GPU with a clock that stands still between ticks, and with animations.
    pub fn start_drawing_on_the_gpu_with_manual_clock(
        width: u32,
        height: u32,
        renderer: RendererPreference,
    ) -> Self {
        let config = PoiseConfig {
            xwayland: poise_config::XwaylandMode::Disable,
            ..PoiseConfig::default()
        };
        Self::start_cfg(HeadlessConfig {
            width,
            height,
            shell: poise_shell_i3::ShellI3::factory(config, None),
            render_gles: true,
            gles_hardware: true,
            renderer,
            manual_clock: true,
            ..HeadlessConfig::default()
        })
    }

    fn start_drawing_each_frame(
        width: u32,
        height: u32,
        gpu: bool,
        renderer: RendererPreference,
        change: impl FnOnce(&mut PoiseConfig),
    ) -> Self {
        let mut config = PoiseConfig {
            xwayland: poise_config::XwaylandMode::Disable,
            ..PoiseConfig::default()
        };
        config.appearance.animate_layout = false;
        change(&mut config);
        Self::start_cfg(HeadlessConfig {
            width,
            height,
            shell: poise_shell_i3::ShellI3::factory(config, None),
            render_gles: true,
            gles_hardware: gpu,
            renderer,
            ..HeadlessConfig::default()
        })
    }

    /// Start with `linux-drm-syncobj-v1` explicit sync on a DRM render node.
    pub fn start_with_syncobj(device: CardFile) -> Self {
        Self::start_cfg(HeadlessConfig {
            syncobj_device: Some(device),
            shell: poise_shell_i3::ShellI3::factory(PoiseConfig::default(), None),
            ..HeadlessConfig::default()
        })
    }

    /// Start with DMA-BUFs offered as on a card with this device number that can show some of them
    /// directly.
    pub fn start_with_scanout_device(device: libc::dev_t) -> Self {
        Self::start_cfg(HeadlessConfig {
            scanout_device: Some(device),
            shell: poise_shell_i3::ShellI3::factory(Self::plain_config(), None),
            ..HeadlessConfig::default()
        })
    }

    /// [`Self::start_with_syncobj`] with a clock that stands still between ticks.
    pub fn start_with_syncobj_and_manual_clock(device: CardFile, config: PoiseConfig) -> Self {
        Self::start_cfg(HeadlessConfig {
            syncobj_device: Some(device),
            shell: poise_shell_i3::ShellI3::factory(config, None),
            manual_clock: true,
            ..HeadlessConfig::default()
        })
    }

    fn start_internal(
        width: u32,
        height: u32,
        config: PoiseConfig,
        enable_offscreen_gles: bool,
        manual_clock: bool,
    ) -> Self {
        Self::start_cfg(HeadlessConfig {
            width,
            height,
            shell: poise_shell_i3::ShellI3::factory(config, None),
            enable_offscreen_gles,
            manual_clock,
            ..HeadlessConfig::default()
        })
    }

    /// With the options an installed Poise has: it takes no commands that act as a touchscreen or
    /// a pen.
    pub fn start_as_installed(width: u32, height: u32) -> Self {
        Self::start_exactly(HeadlessConfig {
            width,
            height,
            shell: poise_shell_i3::ShellI3::factory(Self::plain_config(), None),
            ..HeadlessConfig::default()
        })
    }

    fn start_cfg(cfg: HeadlessConfig) -> Self {
        Self::start_exactly(HeadlessConfig {
            test_screen_input: true,
            ..cfg
        })
    }

    /// With the config in `path`, which a `reload` reads again, and without `--ai-socket`: only
    /// the config says whether there is a socket for agents.
    pub fn start_from_config_alone(width: u32, height: u32, path: PathBuf) -> Self {
        let config = PoiseConfig::load_file(&path).expect("config");
        let shell = poise_shell_i3::ShellI3::factory(config, Some(path));
        let cfg = HeadlessConfig {
            width,
            height,
            shell,
            ..HeadlessConfig::default()
        };
        Self::start_at(cfg, false)
    }

    /// With `config`, which came from the file at `path` and which a `reload` reads again, and
    /// with [`Self::capture`]. The clock is the test's.
    pub fn start_with_gles_from_file(
        width: u32,
        height: u32,
        config: PoiseConfig,
        path: PathBuf,
    ) -> Self {
        Self::start_cfg(HeadlessConfig {
            width,
            height,
            shell: poise_shell_i3::ShellI3::factory(config, Some(path)),
            enable_offscreen_gles: true,
            manual_clock: true,
            ..HeadlessConfig::default()
        })
    }

    fn start_exactly(cfg: HeadlessConfig) -> Self {
        Self::start_at(cfg, true)
    }

    fn start_at(cfg: HeadlessConfig, ai_socket_given: bool) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        // Any test that draws can be run on the Vulkan renderer: POISE_TEST_RENDERER=vulkan.
        let renderer = std::env::var("POISE_TEST_RENDERER")
            .ok()
            .and_then(|name| RendererPreference::parse(&name))
            .unwrap_or(cfg.renderer);
        let stop_flag = Some(stop.clone());
        let run = move |sockets: Sockets, ready: Box<dyn FnOnce()>| {
            let cfg = HeadlessConfig {
                renderer,
                wayland_socket_path: Some(sockets.wayland_socket),
                ipc_socket: sockets.ipc_socket,
                ai_socket: ai_socket_given.then_some(sockets.ai_socket),
                stop_flag,
                ..cfg
            };
            run_headless_with_ready(cfg, |_, _| ready())
        };
        Self::start_thread(
            run,
            move || stop.store(true, Ordering::Relaxed),
            ai_socket_given,
        )
    }

    /// Runs Poise on a thread of its own, and waits until it says that it is ready. `stop` ends it.
    fn start_thread(
        run: impl FnOnce(Sockets, Box<dyn FnOnce()>) -> Ended + Send + 'static,
        stop: impl Fn() + Send + Sync + 'static,
        ai_socket_given: bool,
    ) -> Self {
        let tmp = TempDir::new().expect("create temp runtime dir");
        let wayland_socket = tmp.path().join("wayland-poise-test");
        let ipc_socket = tmp.path().join("swaysock-poise-test");
        let ai_socket = if ai_socket_given {
            tmp.path().join("poise-ai-test.sock")
        } else {
            poise_shell::default_ai_socket(&ipc_socket)
        };
        let (ready_tx, ready_rx) = mpsc::channel::<()>();
        let sockets = Sockets {
            wayland_socket: wayland_socket.clone(),
            ipc_socket: ipc_socket.clone(),
            ai_socket: ai_socket.clone(),
        };
        let handle = std::thread::spawn(move || {
            let ready = Box::new(move || {
                let _ = ready_tx.send(());
            });
            if let Err(err) = run(sockets, ready) {
                eprintln!("headless poise compositor exited with error: {err}");
            }
        });

        wait::recv(&ready_rx, "the headless poise compositor to become ready");

        Self {
            tmp,
            wayland_socket,
            ipc_socket,
            ai_socket,
            stop: Box::new(stop),
            handle: Some(handle),
        }
    }

    /// Deterministically advance compositor scene springs by `ms` milliseconds.
    pub fn tick_ms(&self, ms: f32) {
        let reply = self.run_command(&format!("poise_tick {ms}"));
        assert!(
            reply.contains("\"success\": true"),
            "poise_tick failed: {reply}"
        );
    }

    /// Render the live Wayland scene through the headless compositor's Mesa `llvmpipe` GLES3
    /// backend, save it to `path`, and return the decoded `RgbaFrame` + render metadata JSON.
    pub fn capture_png(&self, path: impl AsRef<Path>) -> (RgbaFrame, serde_json::Value) {
        let path = path.as_ref();
        let reply = self.run_command(&format!("poise_capture_png {}", path.display()));
        let meta: serde_json::Value =
            serde_json::from_str(&reply).expect("valid poise_capture_png json");
        assert_eq!(
            meta["success"].as_bool(),
            Some(true),
            "poise_capture_png failed: {reply}"
        );
        let frame = RgbaFrame::load_png(path).expect("load captured png");
        (frame, meta)
    }

    /// The pixels [`Self::capture_png`] gives, without a PNG between: in a debug build that costs
    /// over a second per frame, so tests that look at every frame use this.
    pub fn capture(&self) -> RgbaFrame {
        let path = self.tmp.path().join("capture.rgba");
        let reply = self.run_command(&format!("poise_capture_png {}", path.display()));
        let meta: serde_json::Value = serde_json::from_str(&reply).expect("valid capture json");
        assert_eq!(meta["success"], true, "capture failed: {reply}");
        let side = |name: &str| meta[name].as_u64().expect(name) as u32;
        let data = std::fs::read(&path).expect("read the captured pixels");
        RgbaFrame::from_rgba(side("width"), side("height"), data).expect("a whole frame")
    }

    pub fn ipc(&self) -> IpcClient {
        IpcClient::connect_with_timeout(&self.ipc_socket, wait::ipc_timeout())
            .expect("connect SWAYSOCK")
    }

    pub fn ai(&self) -> AiClient {
        AiClient::connect_with_timeout(&self.ai_socket, wait::ipc_timeout())
            .expect("connect POISE_AI_SOCK")
    }

    /// Send the AI request `method` on a connection of its own and return the thread that reads
    /// its reply. When this returns, the compositor has taken the request (a wait is armed), so
    /// the test can go on without sleeping. The reply may take up to `reply_within` plus
    /// [`wait::ipc_timeout`].
    pub fn ai_call_armed(
        &self,
        method: &str,
        params: serde_json::Value,
        reply_within: Duration,
    ) -> JoinHandle<Result<serde_json::Value, poise_ai::AiClientError>> {
        let mut waiter = self.ai();
        // A first call makes sure the compositor has accepted this connection.
        waiter.get_desktop().expect("waiter get_desktop");
        waiter
            .set_read_timeout(Some(reply_within + wait::ipc_timeout()))
            .expect("waiter read timeout");
        waiter.send_request(method, params).expect("send request");
        // The compositor reads every AI connection on each loop turn, so once another call has
        // its reply the request above has been handled too.
        self.ai().get_desktop().expect("sync get_desktop");
        std::thread::spawn(move || waiter.read_reply())
    }

    pub fn run_command(&self, cmd: &str) -> String {
        self.ipc().run_command(cmd).expect("run_command")
    }

    /// Look inside Poise ([`IpcClient::inspect`]).
    pub fn inspect(&self, what: &str) -> String {
        self.ipc().inspect(what).expect("inspect")
    }

    pub fn get_tree(&self) -> IpcTreeNode {
        let json = self.ipc().get_tree_json().expect("get_tree");
        serde_json::from_str(&json).expect("valid tree json")
    }

    pub fn get_workspaces(&self) -> Vec<IpcWorkspace> {
        let json = self.ipc().get_workspaces_json().expect("get_workspaces");
        serde_json::from_str(&json).expect("valid workspaces json")
    }

    pub fn get_outputs(&self) -> Vec<IpcOutput> {
        let json = self.ipc().get_outputs_json().expect("get_outputs");
        serde_json::from_str(&json).expect("valid outputs json")
    }
}

impl Drop for HeadlessCompositor {
    fn drop(&mut self) {
        (self.stop)();
        let Some(handle) = self.handle.take() else {
            return;
        };
        // A Poise that goes round for ever must not keep the test from failing.
        for _ in 0..100 {
            if !std::thread::panicking() || handle.is_finished() {
                let _ = handle.join();
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// Real Wayland client driving `xdg-shell`, `wl_shm`, `zwlr-layer-shell`,
/// `wlrfx-background-effect-shape-v1`, and `wp-alpha-modifier-v1`.
pub struct WaylandTestClient {
    pub conn: Connection,
    pub queue: EventQueue<ClientState>,
    pub state: ClientState,
}

/// Pointer event received by a [`WaylandTestClient`] over `wl_pointer`.
#[derive(Debug, Clone, PartialEq)]
pub enum RecordedPointerEvent {
    Enter { x: f64, y: f64 },
    Leave,
    Motion { x: f64, y: f64 },
    Button { button: u32, pressed: bool },
    Axis { horizontal: bool, value: f64 },
    Frame,
}

/// Keyboard event received by a [`WaylandTestClient`] over `wl_keyboard`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordedKeyboardEvent {
    Enter,
    Leave,
    Modifiers {
        depressed: u32,
        latched: u32,
        locked: u32,
        group: u32,
    },
    Key {
        key: u32,
        pressed: bool,
    },
}

/// What a [`WaylandTestClient`] was told about how to draw, or drew, for [`ClientState::log`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Told {
    /// The configure of a window, a panel or a lock surface, with a size.
    Size(i32, i32),
    /// `wp_fractional_scale_v1.preferred_scale`, in 120ths.
    Scale(u32),
    /// `wl_surface.preferred_buffer_scale`.
    BufferScale(i32),
    /// A frame callback was answered.
    Frame,
    /// `xdg_toplevel.configure` with or without `suspended`, when that changed.
    Suspended(bool),
    /// The client itself starts to draw a buffer of this size ([`WaylandTestClient::draw`]).
    Drew(i32, i32),
}

#[derive(Default)]
pub struct ClientState {
    /// What the client was told and when, in order.
    pub log: Vec<(Instant, Told)>,
    /// Every `wl_surface.preferred_buffer_scale`, in order, with its surface.
    pub buffer_scales: Vec<(wl_surface::WlSurface, i32)>,
    pub compositor: Option<wl_compositor::WlCompositor>,
    pub subcompositor: Option<wl_subcompositor::WlSubcompositor>,
    pub shm: Option<wl_shm::WlShm>,
    pub seat: Option<wl_seat::WlSeat>,
    pub pointer: Option<wl_pointer::WlPointer>,
    pub keyboard: Option<wl_keyboard::WlKeyboard>,
    pub output: Option<wl_output::WlOutput>,
    /// Every `wl_output` with the name it sent.
    pub outputs: Vec<(wl_output::WlOutput, String)>,
    /// Those of [`Self::outputs`] that are still there, with the name of their global.
    pub live_outputs: Vec<(u32, wl_output::WlOutput)>,
    /// Every `wl_surface.enter` (true) and `leave` (false), in order.
    pub surface_outputs: Vec<(wl_surface::WlSurface, bool, wl_output::WlOutput)>,
    pub dmabuf: Option<ZwpLinuxDmabufV1>,
    pub wm_base: Option<xdg_wm_base::XdgWmBase>,
    pub decoration_mgr: Option<ZxdgDecorationManagerV1>,
    pub viewporter: Option<WpViewporter>,
    pub fractional_scale_mgr: Option<WpFractionalScaleManagerV1>,
    pub layer_shell: Option<zwlr_layer_shell_v1::ZwlrLayerShellV1>,
    pub effect_shape_mgr: Option<WlrfxBackgroundEffectShapeManagerV1>,
    pub alpha_mgr: Option<WpAlphaModifierV1>,
    pub window_view_mgr: Option<PoiseWindowViewManagerV1>,
    pub session_lock_mgr: Option<ExtSessionLockManagerV1>,

    pub surface: Option<wl_surface::WlSurface>,
    pub child_surface: Option<wl_surface::WlSurface>,
    pub subsurface: Option<wl_subsurface::WlSubsurface>,
    pub xdg_surface: Option<xdg_surface::XdgSurface>,
    pub toplevel: Option<xdg_toplevel::XdgToplevel>,
    pub decoration: Option<ZxdgToplevelDecorationV1>,
    pub viewport: Option<WpViewport>,
    pub fractional_scale: Option<WpFractionalScaleV1>,
    pub layer_surface: Option<zwlr_layer_surface_v1::ZwlrLayerSurfaceV1>,
    pub effect_shape: Option<WlrfxBackgroundEffectShapeV1>,
    pub alpha_surface: Option<WpAlphaModifierSurfaceV1>,
    pub session_lock: Option<ExtSessionLockV1>,
    pub lock_surface: Option<ExtSessionLockSurfaceV1>,

    pub advertised_globals: Vec<String>,
    pub dmabuf_formats: Vec<u32>,
    pub session_locked_event: bool,
    pub session_finished_event: bool,
    pub pending_lock_configure: Option<(u32, u32, u32)>,

    pub last_configure_size: Option<(i32, i32)>,
    /// The last configure of the toplevel had these states.
    pub maximized: bool,
    pub fullscreen: bool,
    /// The last `xdg_toplevel.wm_capabilities`, as numbers of the protocol.
    pub wm_capabilities: Vec<u32>,
    pub configure_count: usize,
    /// Whether the last `xdg_toplevel.configure` had `suspended`.
    pub suspended: bool,
    pub close_requested: bool,
    /// Every `zwlr_layer_surface_v1.closed`, in order.
    pub layers_closed: Vec<zwlr_layer_surface_v1::ZwlrLayerSurfaceV1>,
    pub pending_configure_serial: Option<u32>,
    pub pending_layer_serial: Option<u32>,
    pub decoration_mode: Option<zxdg_toplevel_decoration_v1::Mode>,
    pub preferred_scale_120: Option<u32>,
    /// Every `preferred_scale` event, in order, with the object it came to.
    pub preferred_scales: Vec<(WpFractionalScaleV1, u32)>,
    pub pointer_events: Vec<RecordedPointerEvent>,
    pub keyboard_events: Vec<RecordedKeyboardEvent>,
    /// Every `xdg_popup.configure` `(x, y, width, height)`, in order, with the popup it came to.
    pub popup_configures: Vec<(xdg_popup::XdgPopup, (i32, i32, i32, i32))>,
    /// Every `xdg_popup.popup_done`, in order.
    pub popup_dones: Vec<xdg_popup::XdgPopup>,
    /// Serial of the last `wl_pointer.button` press, for `xdg_popup.grab`.
    pub last_button_press_serial: Option<u32>,
    /// Every `wl_pointer.enter`: the surface and the surface-local position.
    pub pointer_enters: Vec<(wl_surface::WlSurface, f64, f64)>,
    /// `wl_callback.done` events of frame callbacks asked for with
    /// [`WaylandTestClient::request_frame`].
    pub frames_done: usize,
}

/// What an app says about its title bar with `xdg-decoration`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppBar {
    Server,
    Client,
    /// It has a decoration object and sets no mode.
    LeavesOpen,
    /// It makes no decoration object.
    NeverAsks,
}

impl WaylandTestClient {
    pub fn connect(socket_path: &Path) -> Self {
        let stream = UnixStream::connect(socket_path).expect("connect wayland socket");
        let conn = Connection::from_socket(stream).expect("wayland connection");
        let mut queue = conn.new_event_queue::<ClientState>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let mut state = ClientState::default();
        queue
            .roundtrip(&mut state)
            .expect("initial registry roundtrip");
        // Second roundtrip delivers `wl_seat.capabilities` so `wl_pointer` & `wl_keyboard` bind.
        queue
            .roundtrip(&mut state)
            .expect("seat capabilities roundtrip");
        // Third roundtrip ensures the server has processed `get_pointer`/`get_keyboard`.
        queue
            .roundtrip(&mut state)
            .expect("seat resources roundtrip");
        Self { conn, queue, state }
    }

    pub fn clear_input_events(&mut self) {
        self.state.pointer_events.clear();
        self.state.keyboard_events.clear();
    }

    pub fn open_toplevel(&mut self, title: &str, app_id: &str) {
        self.open_toplevel_asking(title, app_id, AppBar::NeverAsks);
        self.commit_solid_shm_buffer(0xFF33_66AA);
    }

    /// Open a toplevel of an app that says before its first commit what it wants of its title
    /// bar. It waits for the first configure and draws nothing yet.
    pub fn open_toplevel_asking(&mut self, title: &str, app_id: &str, asks: AppBar) {
        let qh = self.queue.handle();
        let comp = self.state.compositor.as_ref().expect("wl_compositor");
        let wm_base = self.state.wm_base.as_ref().expect("xdg_wm_base");
        let surface = comp.create_surface(&qh, ());
        let xdg_surf = wm_base.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surf.get_toplevel(&qh, ());
        toplevel.set_title(title.to_string());
        toplevel.set_app_id(app_id.to_string());
        if asks != AppBar::NeverAsks {
            let mgr = self.state.decoration_mgr.as_ref();
            let mgr = mgr.expect("zxdg_decoration_manager_v1");
            let dec = mgr.get_toplevel_decoration(&toplevel, &qh, ());
            match asks {
                AppBar::Server => dec.set_mode(zxdg_toplevel_decoration_v1::Mode::ServerSide),
                AppBar::Client => dec.set_mode(zxdg_toplevel_decoration_v1::Mode::ClientSide),
                AppBar::LeavesOpen | AppBar::NeverAsks => {}
            }
            self.state.decoration = Some(dec);
        }
        surface.commit();

        self.state.surface = Some(surface);
        self.state.xdg_surface = Some(xdg_surf);
        self.state.toplevel = Some(toplevel);

        self.wait_for_configure();
    }

    pub fn open_layer_surface(&mut self, namespace: &str) {
        let qh = self.queue.handle();
        let comp = self.state.compositor.as_ref().expect("wl_compositor");
        let ls = self
            .state
            .layer_shell
            .as_ref()
            .expect("zwlr_layer_shell_v1");
        let surface = comp.create_surface(&qh, ());
        let layer_surf = ls.get_layer_surface(
            &surface,
            None::<&wl_output::WlOutput>,
            zwlr_layer_shell_v1::Layer::Overlay,
            namespace.to_string(),
            &qh,
            (),
        );
        layer_surf.set_size(400, 48);
        surface.commit();

        self.state.surface = Some(surface);
        self.state.layer_surface = Some(layer_surf);
        self.pump(Duration::from_millis(80));
        if let Some(serial) = self.state.pending_layer_serial.take()
            && let Some(ls) = &self.state.layer_surface
        {
            ls.ack_configure(serial);
        }
        self.commit_solid_shm_buffer(0x8032_302F);
    }

    pub fn open_layer_surface_anchored(
        &mut self,
        namespace: &str,
        anchor: zwlr_layer_surface_v1::Anchor,
        width: u32,
        height: u32,
        exclusive_zone: i32,
    ) {
        self.open_layer_surface_configured(
            zwlr_layer_shell_v1::Layer::Top,
            namespace,
            anchor,
            (0, 0, 0, 0),
            (width, height),
            exclusive_zone,
            zwlr_layer_surface_v1::KeyboardInteractivity::None,
            None,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn open_layer_surface_configured(
        &mut self,
        layer: zwlr_layer_shell_v1::Layer,
        namespace: &str,
        anchor: zwlr_layer_surface_v1::Anchor,
        margins: (i32, i32, i32, i32),
        size: (u32, u32),
        exclusive_zone: i32,
        keyboard_interactivity: zwlr_layer_surface_v1::KeyboardInteractivity,
        input_rects: Option<&[(i32, i32, i32, i32)]>,
    ) {
        let qh = self.queue.handle();
        let comp = self.state.compositor.as_ref().expect("wl_compositor");
        let ls = self
            .state
            .layer_shell
            .as_ref()
            .expect("zwlr_layer_shell_v1");
        let surface = comp.create_surface(&qh, ());
        if let Some(rects) = input_rects {
            let region = comp.create_region(&qh, ());
            for &(x, y, w, h) in rects {
                region.add(x, y, w, h);
            }
            surface.set_input_region(Some(&region));
            region.destroy();
        }
        let layer_surf = ls.get_layer_surface(
            &surface,
            None::<&wl_output::WlOutput>,
            layer,
            namespace.to_string(),
            &qh,
            (),
        );
        layer_surf.set_anchor(anchor);
        layer_surf.set_margin(margins.0, margins.1, margins.2, margins.3);
        layer_surf.set_size(size.0, size.1);
        layer_surf.set_exclusive_zone(exclusive_zone);
        layer_surf.set_keyboard_interactivity(keyboard_interactivity);
        surface.commit();

        self.state.surface = Some(surface);
        self.state.layer_surface = Some(layer_surf);
        self.pump(Duration::from_millis(80));
        if let Some(serial) = self.state.pending_layer_serial.take()
            && let Some(ls) = &self.state.layer_surface
        {
            ls.ack_configure(serial);
        }
        self.commit_solid_shm_buffer(0x8032_302F);
    }

    pub fn request_decoration(&mut self) {
        let qh = self.queue.handle();
        let mgr = self
            .state
            .decoration_mgr
            .as_ref()
            .expect("zxdg_decoration_manager_v1");
        let toplevel = self.state.toplevel.as_ref().expect("xdg_toplevel");
        let dec = mgr.get_toplevel_decoration(toplevel, &qh, ());
        dec.set_mode(zxdg_toplevel_decoration_v1::Mode::ClientSide);
        self.state.decoration = Some(dec);
        self.pump(Duration::from_millis(80));
    }

    pub fn bind_fractional_scale(&mut self) {
        let qh = self.queue.handle();
        let mgr = self
            .state
            .fractional_scale_mgr
            .as_ref()
            .expect("wp_fractional_scale_manager_v1");
        let surface = self.state.surface.as_ref().expect("wl_surface");
        let fs = mgr.get_fractional_scale(surface, &qh, ());
        self.state.fractional_scale = Some(fs);
        self.pump(Duration::from_millis(60));
    }

    pub fn set_viewport(&mut self, src: (f64, f64, f64, f64), dst: (i32, i32)) {
        let qh = self.queue.handle();
        let vp_mgr = self.state.viewporter.as_ref().expect("wp_viewporter");
        let surface = self.state.surface.as_ref().expect("wl_surface");
        let vp = self
            .state
            .viewport
            .get_or_insert_with(|| vp_mgr.get_viewport(surface, &qh, ()));
        vp.set_source(src.0, src.1, src.2, src.3);
        vp.set_destination(dst.0, dst.1);
        surface.commit();
        let _ = self.queue.roundtrip(&mut self.state);
    }

    /// Ask for a `wp_viewport` destination that takes effect with the next commit, as a client at
    /// a fractional scale does: its new size and its new buffer come in one commit.
    pub fn stage_viewport_destination(&mut self, dst: (i32, i32)) {
        let qh = self.queue.handle();
        let vp_mgr = self.state.viewporter.as_ref().expect("wp_viewporter");
        let surface = self.state.surface.as_ref().expect("wl_surface");
        let vp = self
            .state
            .viewport
            .get_or_insert_with(|| vp_mgr.get_viewport(surface, &qh, ()));
        vp.set_destination(dst.0, dst.1);
    }

    pub fn attach_child_subsurface(&mut self, x: i32, y: i32, w: i32, h: i32) {
        let qh = self.queue.handle();
        let comp = self.state.compositor.as_ref().expect("wl_compositor");
        let subcomp = self.state.subcompositor.as_ref().expect("wl_subcompositor");
        let parent = self.state.surface.as_ref().expect("parent wl_surface");
        let child = comp.create_surface(&qh, ());
        let sub = subcomp.get_subsurface(&child, parent, &qh, ());
        sub.set_position(x, y);

        // Attach a small SHM buffer to the subsurface.
        let shm = self.state.shm.as_ref().expect("wl_shm");
        let buffer = shm_buffer(shm, &qh, (w, h), &solid(0xFFFF_FFFF, (w, h)));
        child.attach(Some(&buffer), 0, 0);
        child.commit();
        parent.commit();
        self.state.child_surface = Some(child);
        self.state.subsurface = Some(sub);
        let _ = self.queue.roundtrip(&mut self.state);
    }

    pub fn destroy_layer_surface(&mut self) {
        if let Some(ls) = self.state.layer_surface.take() {
            ls.destroy();
        }
        if let Some(surf) = self.state.surface.take() {
            surf.destroy();
        }
        let _ = self.queue.roundtrip(&mut self.state);
        self.pump(Duration::from_millis(60));
    }

    /// Hide the layer surface as GTK does: the role goes and the buffer goes, the `wl_surface`
    /// and what is bound to it (shapes, alpha) stay.
    pub fn hide_layer_surface(&mut self) {
        if let Some(ls) = self.state.layer_surface.take() {
            ls.destroy();
        }
        if let Some(surface) = &self.state.surface {
            surface.attach(None, 0, 0);
            surface.commit();
        }
        let _ = self.queue.roundtrip(&mut self.state);
    }

    /// Give the `wl_surface` of [`Self::hide_layer_surface`] a new layer role and ack its first
    /// configure. The first buffer is the caller's to commit.
    pub fn show_layer_surface_again(&mut self, namespace: &str, size: (u32, u32)) {
        let qh = self.queue.handle();
        let shell = self
            .state
            .layer_shell
            .as_ref()
            .expect("zwlr_layer_shell_v1");
        let surface = self.state.surface.as_ref().expect("wl_surface");
        let layer_surf = shell.get_layer_surface(
            surface,
            None::<&wl_output::WlOutput>,
            zwlr_layer_shell_v1::Layer::Overlay,
            namespace.to_string(),
            &qh,
            (),
        );
        layer_surf.set_size(size.0, size.1);
        surface.commit();
        self.state.layer_surface = Some(layer_surf);
        self.pump(Duration::from_millis(80));
        let serial = self.state.pending_layer_serial.take();
        let serial = serial.expect("a configure for the new role");
        if let Some(ls) = &self.state.layer_surface {
            ls.ack_configure(serial);
        }
    }

    pub fn set_feathered_effect_shapes(&mut self, shapes: &[poise_scene::EffectShape]) {
        let qh = self.queue.handle();
        let surface = self.state.surface.as_ref().expect("wl_surface");
        let shape_obj = self.state.effect_shape.get_or_insert_with(|| {
            self.state
                .effect_shape_mgr
                .as_ref()
                .expect("wlrfx_background_effect_shape_manager_v1 global")
                .get_shape(surface, &qh, ())
        });
        let words = shapes.iter().flat_map(|s| {
            let poise_math::Rect { x, y, w, h } = s.rect;
            let [a, b, c, d] = s.radii;
            [x, y, w, h, a, b, c, d, s.feather]
        });
        let fixed = words.map(|v| (v * 256.0).round() as i32);
        shape_obj.set_feathered_shapes(fixed.flat_map(i32::to_ne_bytes).collect());
    }

    pub fn set_alpha_multiplier(&mut self, alpha: f32) {
        let qh = self.queue.handle();
        let surface = self.state.surface.as_ref().expect("wl_surface");
        let alpha_obj = self.state.alpha_surface.get_or_insert_with(|| {
            self.state
                .alpha_mgr
                .as_ref()
                .expect("wp_alpha_modifier_v1 global")
                .get_surface(surface, &qh, ())
        });
        let raw = (f64::from(alpha.clamp(0.0, 1.0)) * f64::from(u32::MAX)).round() as u32;
        alpha_obj.set_multiplier(raw);
    }

    /// Let the window named `identifier` show in the surface at `to` (x, y, width, height), from
    /// the next commit on.
    pub fn add_view(&mut self, identifier: &str, to: [f64; 4]) -> PoiseWindowViewV1 {
        let qh = self.queue.handle();
        let surface = self.state.surface.as_ref().expect("wl_surface");
        let mgr = self.state.window_view_mgr.as_ref();
        let mgr = mgr.expect("poise_window_view_manager_v1 global");
        let view = mgr.get_view(surface, identifier.to_string(), &qh, ());
        view.set_destination(to[0], to[1], to[2], to[3]);
        view
    }

    /// Ask for a frame callback and commit nothing else: no buffer, no damage.
    pub fn request_frame(&mut self) {
        let qh = self.queue.handle();
        if let Some(surface) = &self.state.surface {
            surface.frame(&qh, ());
            surface.commit();
        }
        let _ = self.queue.flush();
    }

    /// Draw the size last told, with a frame callback, and log it.
    pub fn draw(&mut self, argb: u32) {
        let qh = self.queue.handle();
        if let Some(surface) = &self.state.surface {
            surface.frame(&qh, ());
        }
        let (w, h) = self.state.last_configure_size.unwrap_or((128, 128));
        self.state.log.push((Instant::now(), Told::Drew(w, h)));
        self.commit_solid_shm_buffer(argb);
    }

    /// Read events for up to `wait`, without a request to the compositor: nothing this does wakes
    /// it. True if something came.
    pub fn read_events(&mut self, wait: Duration) -> bool {
        let _ = self.queue.flush();
        if let Some(guard) = self.queue.prepare_read() {
            let mut fd = libc::pollfd {
                fd: std::os::fd::AsRawFd::as_raw_fd(&guard.connection_fd()),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid `pollfd` on the stack, for the length of the call.
            let n = unsafe { libc::poll(&raw mut fd, 1, wait.as_millis() as libc::c_int) };
            if n <= 0 {
                return false;
            }
            let _ = guard.read();
        }
        self.queue.dispatch_pending(&mut self.state).unwrap_or(0) > 0
    }

    /// Pump events until `frames_done` reaches `count`; after the hang guard, return what it is
    /// for the caller's assertion to show.
    pub fn wait_for_frames(&mut self, count: usize) -> usize {
        let mut patience = wait::Patience::new();
        while self.state.frames_done < count && !patience.exhausted() {
            let _ = self.queue.roundtrip(&mut self.state);
            if self.state.frames_done < count {
                std::thread::sleep(wait::POLL);
            }
        }
        self.state.frames_done
    }

    /// Pump events for `period` and return `frames_done`: for asserting that a callback is NOT
    /// answered, where there is no condition to wait for.
    pub fn frames_after(&mut self, period: Duration) -> usize {
        let deadline = Instant::now() + period;
        while Instant::now() < deadline {
            let _ = self.queue.roundtrip(&mut self.state);
            std::thread::sleep(wait::POLL);
        }
        self.state.frames_done
    }

    /// Commit a new solid buffer of the last configured size with damage only in `damage`
    /// (`x, y, w, h` in buffer pixels).
    pub fn commit_solid_shm_buffer_damaged(&mut self, argb: u32, damage: (i32, i32, i32, i32)) {
        let (w, h) = self.state.last_configure_size.unwrap_or((128, 128));
        let (w, h) = (w.max(1), h.max(1));
        let shm = self.state.shm.as_ref().expect("wl_shm");
        let buffer = shm_buffer(shm, &self.queue.handle(), (w, h), &solid(argb, (w, h)));
        if let Some(surface) = &self.state.surface {
            surface.attach(Some(&buffer), 0, 0);
            surface.damage_buffer(damage.0, damage.1, damage.2, damage.3);
            surface.commit();
        }
        let _ = self.queue.roundtrip(&mut self.state);
    }

    pub fn commit_surface(&mut self) {
        if let Some(surface) = &self.state.surface {
            surface.commit();
        }
        let _ = self.queue.roundtrip(&mut self.state);
    }

    pub fn commit_solid_shm_buffer(&mut self, argb: u32) {
        let (w, h) = self.state.last_configure_size.unwrap_or((128, 128));
        let w = w.max(1);
        let h = h.max(1);
        let shm = self.state.shm.as_ref().expect("wl_shm");
        let buffer = shm_buffer(shm, &self.queue.handle(), (w, h), &solid(argb, (w, h)));
        if let Some(serial) = self.state.pending_configure_serial.take()
            && let Some(xdg) = &self.state.xdg_surface
        {
            xdg.ack_configure(serial);
        }
        if let Some(surface) = &self.state.surface {
            surface.attach(Some(&buffer), 0, 0);
            surface.damage_buffer(0, 0, w, h);
            surface.commit();
        }
        let _ = self.queue.roundtrip(&mut self.state);
    }

    /// Commit to `surface` a buffer like Chrome's: an opaque `argb` window of logical size
    /// `(w, h)` inside a see-through `margin`, drawn at integer `scale`, and declare the window
    /// with `xdg_surface.set_window_geometry` on `xdg`. Acks a pending configure of `xdg`.
    pub fn commit_framed_buffer(
        &mut self,
        surface: &wl_surface::WlSurface,
        xdg: &xdg_surface::XdgSurface,
        (w, h): (i32, i32),
        margin: i32,
        scale: i32,
        argb: u32,
    ) {
        let (bw, bh) = ((w + 2 * margin) * scale, (h + 2 * margin) * scale);
        let (m, inside) = (margin * scale, argb.to_le_bytes());
        let pixels: Vec<u8> = (0..bh)
            .flat_map(|y| (0..bw).map(move |x| (x, y)))
            .flat_map(|(x, y)| {
                if (m..bw - m).contains(&x) && (m..bh - m).contains(&y) {
                    inside
                } else {
                    [0; 4]
                }
            })
            .collect();
        let shm = self.state.shm.as_ref().expect("wl_shm");
        let buffer = shm_buffer(shm, &self.queue.handle(), (bw, bh), &pixels);
        if self.state.xdg_surface.as_ref() == Some(xdg)
            && let Some(serial) = self.state.pending_configure_serial.take()
        {
            xdg.ack_configure(serial);
        }
        xdg.set_window_geometry(margin, margin, w, h);
        surface.set_buffer_scale(scale);
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, bw, bh);
        surface.commit();
        let _ = self.queue.roundtrip(&mut self.state);
    }

    /// Commit a top-down RGBA8 buffer (`rgba.len() == width * height * 4`) over `wl_shm` ARGB8888.
    pub fn commit_rgba_shm_buffer(&mut self, width: u32, height: u32, rgba: &[u8]) {
        assert_eq!(rgba.len(), (width as usize) * (height as usize) * 4);
        let mut argb_bytes = Vec::with_capacity(rgba.len());
        for px in rgba.chunks_exact(4) {
            // WL_SHM ARGB8888 little-endian memory order is [B, G, R, A].
            argb_bytes.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }
        let shm = self.state.shm.as_ref().expect("wl_shm");
        let size = (width as i32, height as i32);
        let buffer = shm_buffer(shm, &self.queue.handle(), size, &argb_bytes);
        if let Some(serial) = self.state.pending_configure_serial.take()
            && let Some(xdg) = &self.state.xdg_surface
        {
            xdg.ack_configure(serial);
        }
        if let Some(surface) = &self.state.surface {
            surface.attach(Some(&buffer), 0, 0);
            surface.damage_buffer(0, 0, width as i32, height as i32);
            surface.commit();
        }
        let _ = self.queue.roundtrip(&mut self.state);
    }

    /// Ack a pending configure and commit, as a real client does once it has handled one: a
    /// layout change waits for the commit after the ack (the settle rule).
    fn answer_configure(&mut self) {
        if let Some(serial) = self.state.pending_configure_serial.take()
            && let Some(xdg) = &self.state.xdg_surface
        {
            xdg.ack_configure(serial);
            if let Some(s) = &self.state.surface {
                s.commit();
            }
            let _ = self.queue.flush();
        }
    }

    /// Roundtrip for at least `duration` and at least [`wait::min_roundtrips`] times, acking
    /// configures and committing. The roundtrip floor keeps a loaded or stopped machine from cutting it short.
    pub fn pump(&mut self, duration: Duration) {
        let deadline = Instant::now() + duration;
        let mut left = wait::min_roundtrips(duration);
        while left > 0 || Instant::now() < deadline {
            left = left.saturating_sub(1);
            let _ = self.queue.roundtrip(&mut self.state);
            self.answer_configure();
            std::thread::sleep(Duration::from_millis(8));
        }
    }

    /// What `pump(1 ms)` does, without its sleeps: for tests with a manual clock, where nothing
    /// happens between two ticks that a wait could bring.
    pub fn turn(&mut self) {
        for _ in 0..wait::min_roundtrips(Duration::ZERO) {
            let _ = self.queue.roundtrip(&mut self.state);
            self.answer_configure();
        }
    }

    /// Read what the compositor sent and answer nothing: a client that still draws, or hangs. The
    /// next `commit_rgba_shm_buffer` acks the configure with the buffer it is for.
    pub fn listen(&mut self) {
        let _ = self.queue.roundtrip(&mut self.state);
    }

    /// Roundtrip, acking configures and committing, until `pred` holds; false once the hang
    /// guard runs out.
    pub fn pump_until(&mut self, mut pred: impl FnMut(&ClientState) -> bool) -> bool {
        let mut patience = wait::Patience::new();
        loop {
            let _ = self.queue.roundtrip(&mut self.state);
            self.answer_configure();
            if pred(&self.state) {
                return true;
            }
            if patience.exhausted() {
                return false;
            }
            std::thread::sleep(wait::POLL);
        }
    }

    /// Wait for the next configure and return the last size so far: (0, 0) when the compositor has
    /// only let the client choose. Panics when none comes.
    pub fn wait_for_configure(&mut self) -> (i32, i32) {
        let start_count = self.state.configure_count;
        let mut patience = wait::Patience::new();
        loop {
            let _ = self.queue.roundtrip(&mut self.state);
            if self.state.configure_count > start_count {
                break;
            }
            assert!(!patience.exhausted(), "no configure came");
            std::thread::sleep(wait::POLL);
        }
        self.state.last_configure_size.unwrap_or((0, 0))
    }

    /// Ack and commit configures until one has size `expected`; after the hang guard, return the
    /// last size for the caller's assertion to show.
    pub fn wait_for_size(&mut self, expected: (i32, i32)) -> (i32, i32) {
        let mut patience = wait::Patience::new();
        while !patience.exhausted() {
            let _ = self.queue.roundtrip(&mut self.state);
            if let Some(serial) = self.state.pending_configure_serial.take()
                && let Some(xdg) = &self.state.xdg_surface
            {
                xdg.ack_configure(serial);
                if let Some(s) = &self.state.surface {
                    s.commit();
                }
                let _ = self.queue.flush();
            }
            if self.state.last_configure_size == Some(expected) {
                return expected;
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        self.state.last_configure_size.unwrap_or((0, 0))
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for ClientState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::GlobalRemove { name } = event {
            state.live_outputs.retain(|(global, _)| *global != name);
        } else if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            state.advertised_globals.push(interface.clone());
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "wl_subcompositor" => {
                    state.subcompositor = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wl_shm" => {
                    state.shm = Some(registry.bind(name, 1, qh, ()));
                }
                "wl_seat" => {
                    if state.seat.is_none() {
                        state.seat = Some(registry.bind(name, version.min(8), qh, ()));
                    }
                }
                "wl_output" => {
                    let output: wl_output::WlOutput = registry.bind(name, version.min(4), qh, ());
                    state.output.get_or_insert_with(|| output.clone());
                    state.live_outputs.push((name, output.clone()));
                    state.outputs.push((output, String::new()));
                }
                "zwp_linux_dmabuf_v1" => {
                    // Bind at v3 so legacy Format/Modifier events arrive for protocol tests.
                    state.dmabuf = Some(registry.bind(name, version.min(3), qh, ()));
                }
                "xdg_wm_base" => {
                    state.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "zxdg_decoration_manager_v1" => {
                    state.decoration_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wp_viewporter" => {
                    state.viewporter = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wp_fractional_scale_manager_v1" => {
                    state.fractional_scale_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "zwlr_layer_shell_v1" => {
                    state.layer_shell = Some(registry.bind(name, version.min(4), qh, ()));
                }
                "wlrfx_background_effect_shape_manager_v1" => {
                    state.effect_shape_mgr = Some(registry.bind(name, version.min(2), qh, ()));
                }
                "poise_window_view_manager_v1" => {
                    state.window_view_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wp_alpha_modifier_v1" => {
                    state.alpha_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "ext_session_lock_manager_v1" => {
                    state.session_lock_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for ClientState {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            if caps.contains(wl_seat::Capability::Pointer) && state.pointer.is_none() {
                state.pointer = Some(seat.get_pointer(qh, ()));
            }
            if caps.contains(wl_seat::Capability::Keyboard) && state.keyboard.is_none() {
                state.keyboard = Some(seat.get_keyboard(qh, ()));
            }
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                surface,
                surface_x,
                surface_y,
                ..
            } => {
                state.pointer_enters.push((surface, surface_x, surface_y));
                state.pointer_events.push(RecordedPointerEvent::Enter {
                    x: surface_x,
                    y: surface_y,
                });
            }
            wl_pointer::Event::Leave { .. } => {
                state.pointer_events.push(RecordedPointerEvent::Leave);
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                state.pointer_events.push(RecordedPointerEvent::Motion {
                    x: surface_x,
                    y: surface_y,
                });
            }
            wl_pointer::Event::Button {
                serial,
                button,
                state: WEnum::Value(btn_state),
                ..
            } => {
                if btn_state == wl_pointer::ButtonState::Pressed {
                    state.last_button_press_serial = Some(serial);
                }
                state.pointer_events.push(RecordedPointerEvent::Button {
                    button,
                    pressed: btn_state == wl_pointer::ButtonState::Pressed,
                });
            }
            wl_pointer::Event::Axis {
                axis: WEnum::Value(axis),
                value,
                ..
            } => {
                state.pointer_events.push(RecordedPointerEvent::Axis {
                    horizontal: axis == wl_pointer::Axis::HorizontalScroll,
                    value,
                });
            }
            wl_pointer::Event::Frame => {
                state.pointer_events.push(RecordedPointerEvent::Frame);
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Enter { .. } => {
                state.keyboard_events.push(RecordedKeyboardEvent::Enter);
            }
            wl_keyboard::Event::Leave { .. } => {
                state.keyboard_events.push(RecordedKeyboardEvent::Leave);
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                state
                    .keyboard_events
                    .push(RecordedKeyboardEvent::Modifiers {
                        depressed: mods_depressed,
                        latched: mods_latched,
                        locked: mods_locked,
                        group,
                    });
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(key_state),
                ..
            } => {
                state.keyboard_events.push(RecordedKeyboardEvent::Key {
                    key,
                    pressed: key_state == wl_keyboard::KeyState::Pressed,
                });
            }
            _ => {}
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for ClientState {
    fn event(
        _: &mut Self,
        wm_base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for ClientState {
    fn event(
        state: &mut Self,
        xdg: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            // A popup's configure is acked at once; the main surface's with its next buffer.
            if state.xdg_surface.as_ref() != Some(xdg) {
                xdg.ack_configure(serial);
                return;
            }
            state.pending_configure_serial = Some(serial);
            state.configure_count += 1;
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xdg_toplevel::Event::Configure {
                width,
                height,
                states,
            } => {
                let suspended = xdg_toplevel::State::Suspended as u32;
                let suspended = (states.chunks_exact(4)).any(|s| s == suspended.to_ne_bytes());
                if suspended != state.suspended {
                    state.suspended = suspended;
                    state.log.push((Instant::now(), Told::Suspended(suspended)));
                }
                let has = |wanted: xdg_toplevel::State| {
                    let wanted = (wanted as u32).to_ne_bytes();
                    states.chunks_exact(4).any(|s| s == wanted)
                };
                state.maximized = has(xdg_toplevel::State::Maximized);
                state.fullscreen = has(xdg_toplevel::State::Fullscreen);
                if width > 0 && height > 0 {
                    state.last_configure_size = Some((width, height));
                    state.log.push((Instant::now(), Told::Size(width, height)));
                }
            }
            xdg_toplevel::Event::WmCapabilities { capabilities } => {
                let known = |c: &[u8]| u32::from_ne_bytes([c[0], c[1], c[2], c[3]]);
                state.wm_capabilities = capabilities.chunks_exact(4).map(known).collect();
            }
            xdg_toplevel::Event::Close => {
                state.close_requested = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<zwlr_layer_surface_v1::ZwlrLayerSurfaceV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        layer: &zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, zwlr_layer_surface_v1::Event::Closed) {
            state.layers_closed.push(layer.clone());
        }
        if let zwlr_layer_surface_v1::Event::Configure {
            serial,
            width,
            height,
        } = event
        {
            state.pending_layer_serial = Some(serial);
            if width > 0 && height > 0 {
                let (width, height) = (width as i32, height as i32);
                state.last_configure_size = Some((width, height));
                state.log.push((Instant::now(), Told::Size(width, height)));
            }
        }
    }
}

impl Dispatch<ZxdgToplevelDecorationV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &ZxdgToplevelDecorationV1,
        event: zxdg_toplevel_decoration_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zxdg_toplevel_decoration_v1::Event::Configure {
            mode: WEnum::Value(mode),
        } = event
        {
            state.decoration_mode = Some(mode);
        }
    }
}

impl Dispatch<WpFractionalScaleV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        fractional_scale: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            state.preferred_scale_120 = Some(scale);
            state.log.push((Instant::now(), Told::Scale(scale)));
            state
                .preferred_scales
                .push((fractional_scale.clone(), scale));
        }
    }
}

impl Dispatch<ZwpLinuxDmabufV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &ZwpLinuxDmabufV1,
        event: zwp_linux_dmabuf_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_linux_dmabuf_v1::Event::Format { format }
            | zwp_linux_dmabuf_v1::Event::Modifier { format, .. }
                if !state.dmabuf_formats.contains(&format) =>
            {
                state.dmabuf_formats.push(format);
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtSessionLockV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &ExtSessionLockV1,
        event: ext_session_lock_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_session_lock_v1::Event::Locked => state.session_locked_event = true,
            ext_session_lock_v1::Event::Finished => state.session_finished_event = true,
            _ => {}
        }
    }
}

impl Dispatch<ExtSessionLockSurfaceV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &ExtSessionLockSurfaceV1,
        event: ext_session_lock_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_session_lock_surface_v1::Event::Configure {
            serial,
            width,
            height,
        } = event
        {
            state.pending_lock_configure = Some((serial, width, height));
            let (width, height) = (width as i32, height as i32);
            state.last_configure_size = Some((width, height));
            state.log.push((Instant::now(), Told::Size(width, height)));
        }
    }
}

delegate_noop!(ClientState: ignore wl_compositor::WlCompositor);
delegate_noop!(ClientState: ignore wl_subcompositor::WlSubcompositor);
delegate_noop!(ClientState: ignore wl_subsurface::WlSubsurface);
impl Dispatch<wl_surface::WlSurface, ()> for ClientState {
    fn event(
        state: &mut Self,
        surface: &wl_surface::WlSurface,
        event: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let (entered, output) = match event {
            wl_surface::Event::Enter { output } => (true, output),
            wl_surface::Event::Leave { output } => (false, output),
            wl_surface::Event::PreferredBufferScale { factor } => {
                state.log.push((Instant::now(), Told::BufferScale(factor)));
                state.buffer_scales.push((surface.clone(), factor));
                return;
            }
            _ => return,
        };
        state
            .surface_outputs
            .push((surface.clone(), entered, output));
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            state.frames_done += 1;
            state.log.push((Instant::now(), Told::Frame));
        }
    }
}

impl Dispatch<wl_output::WlOutput, ()> for ClientState {
    fn event(
        state: &mut Self,
        output: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event
            && let Some(entry) = state.outputs.iter_mut().find(|(o, _)| o == output)
        {
            entry.1 = name;
        }
    }
}
delegate_noop!(ClientState: ignore wl_region::WlRegion);
delegate_noop!(ClientState: ignore wl_shm::WlShm);
delegate_noop!(ClientState: ignore wl_shm_pool::WlShmPool);
delegate_noop!(ClientState: ignore xdg_positioner::XdgPositioner);

impl Dispatch<xdg_popup::XdgPopup, ()> for ClientState {
    fn event(
        state: &mut Self,
        popup: &xdg_popup::XdgPopup,
        event: xdg_popup::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xdg_popup::Event::Configure {
                x,
                y,
                width,
                height,
            } => state
                .popup_configures
                .push((popup.clone(), (x, y, width, height))),
            xdg_popup::Event::PopupDone => state.popup_dones.push(popup.clone()),
            _ => {}
        }
    }
}
delegate_noop!(ClientState: ignore ZxdgDecorationManagerV1);
delegate_noop!(ClientState: ignore WpViewporter);
delegate_noop!(ClientState: ignore WpViewport);
delegate_noop!(ClientState: ignore WpFractionalScaleManagerV1);
delegate_noop!(ClientState: ignore zwlr_layer_shell_v1::ZwlrLayerShellV1);
delegate_noop!(ClientState: ignore WlrfxBackgroundEffectShapeManagerV1);
delegate_noop!(ClientState: ignore WlrfxBackgroundEffectShapeV1);
delegate_noop!(ClientState: ignore WpAlphaModifierV1);
delegate_noop!(ClientState: ignore PoiseWindowViewManagerV1);
delegate_noop!(ClientState: ignore PoiseWindowViewV1);
delegate_noop!(ClientState: ignore WpAlphaModifierSurfaceV1);
delegate_noop!(ClientState: ignore ExtSessionLockManagerV1);

impl Dispatch<wl_buffer::WlBuffer, ()> for ClientState {
    fn event(
        _: &mut Self,
        buffer: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        shm::destroy_released(buffer, &event);
    }
}
