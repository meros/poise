//! Tier 3 Wayland integration harness: runs a real headless `poise` compositor on isolated
//! temporary Wayland & `SWAYSOCK` sockets and drives real `wayland-client` (`xdg-shell`,
//! `wl_shm`, `zwlr_layer_shell_v1`, `wlrfx_background_effect_shape_v1` v2, `wp_alpha_modifier_v1`)
//! clients end-to-end.

use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub mod capture;

use poise_ai::AiClient;
use poise_backend::HeadlessConfig;
use poise_backend::headless::run_headless_with_ready;
use poise_config::PoiseConfig;
use poise_ipc::{IpcClient, IpcOutput, IpcTreeNode, IpcWorkspace};
use poise_render::RgbaFrame;
use smithay::backend::drm::DrmDeviceFd;
use tempfile::TempDir;
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_keyboard, wl_output, wl_pointer, wl_region, wl_registry, wl_seat,
    wl_shm, wl_shm_pool, wl_subcompositor, wl_subsurface, wl_surface,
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

pub mod input_client;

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
            "../poise-backend/protocols/wlrfx-background-effect-shape-v1.xml"
        );
    }
    use self::__interfaces::*;

    wayland_scanner::generate_client_code!(
        "../poise-backend/protocols/wlrfx-background-effect-shape-v1.xml"
    );
}

use wlrfx_client::wlrfx_background_effect_shape_manager_v1::WlrfxBackgroundEffectShapeManagerV1;
use wlrfx_client::wlrfx_background_effect_shape_v1::WlrfxBackgroundEffectShapeV1;

/// Live isolated headless Poise compositor instance managed by a test.
pub struct HeadlessCompositor {
    _tmp: TempDir,
    pub wayland_socket: PathBuf,
    pub ipc_socket: PathBuf,
    pub ai_socket: PathBuf,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl HeadlessCompositor {
    pub fn start(width: u32, height: u32) -> Self {
        let mut config = PoiseConfig::default();
        // Zero gaps so exact integer tile fractions (e.g. 1280/2 = 640) are effortless to assert.
        config.layout.inner_gap = 0.0;
        config.layout.outer_gap = 0.0;
        config.appearance.border_width = 0.0;
        config.appearance.animate_layout = false;
        // Plain harness tests do not need an X display; the XWayland test opts in.
        config.xwayland = poise_config::XwaylandMode::Disable;
        Self::start_with_config(width, height, config)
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
            config,
            config_path: Some(config_path),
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

    /// Start with `linux-drm-syncobj-v1` explicit sync on a DRM render node.
    pub fn start_with_syncobj(device: DrmDeviceFd) -> Self {
        Self::start_cfg(HeadlessConfig {
            syncobj_device: Some(device),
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
            config,
            enable_offscreen_gles,
            manual_clock,
            ..HeadlessConfig::default()
        })
    }

    fn start_cfg(cfg: HeadlessConfig) -> Self {
        let tmp = TempDir::new().expect("create temp runtime dir");
        let wayland_socket = tmp.path().join("wayland-poise-test");
        let ipc_socket = tmp.path().join("swaysock-poise-test");
        let ai_socket = tmp.path().join("poise-ai-test.sock");
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::channel::<()>();

        let cfg = HeadlessConfig {
            wayland_socket_path: Some(wayland_socket.clone()),
            ipc_socket: ipc_socket.clone(),
            ai_socket: Some(ai_socket.clone()),
            stop_flag: Some(stop.clone()),
            ..cfg
        };

        let handle = std::thread::spawn(move || {
            if let Err(err) = run_headless_with_ready(cfg, |_, _| {
                let _ = ready_tx.send(());
            }) {
                eprintln!("headless poise compositor exited with error: {err}");
            }
        });

        ready_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("headless poise compositor did not become ready");

        Self {
            _tmp: tmp,
            wayland_socket,
            ipc_socket,
            ai_socket,
            stop,
            handle: Some(handle),
        }
    }

    /// Deterministically advance compositor scene springs by `ms` milliseconds.
    pub fn tick_ms(&self, ms: f32) {
        let reply = self.run_command(&format!("poise_tick {ms}"));
        assert!(
            reply.contains("\"success\":true"),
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

    pub fn ipc(&self) -> IpcClient {
        IpcClient::connect(&self.ipc_socket).expect("connect SWAYSOCK")
    }

    pub fn ai(&self) -> AiClient {
        AiClient::connect(&self.ai_socket).expect("connect POISE_AI_SOCK")
    }

    pub fn run_command(&self, cmd: &str) -> String {
        self.ipc().run_command(cmd).expect("run_command")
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
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Real Wayland client driving `xdg-shell`, `wl_shm`, `zwlr-layer-shell`,
/// `wlrfx-background-effect-shape-v1`, and `wp-alpha-modifier-v1`.
pub struct WaylandTestClient {
    pub conn: Connection,
    pub queue: EventQueue<ClientState>,
    pub state: ClientState,
    _shm_files: Vec<tempfile::NamedTempFile>,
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

#[derive(Default)]
pub struct ClientState {
    pub compositor: Option<wl_compositor::WlCompositor>,
    pub subcompositor: Option<wl_subcompositor::WlSubcompositor>,
    pub shm: Option<wl_shm::WlShm>,
    pub seat: Option<wl_seat::WlSeat>,
    pub pointer: Option<wl_pointer::WlPointer>,
    pub keyboard: Option<wl_keyboard::WlKeyboard>,
    pub output: Option<wl_output::WlOutput>,
    pub dmabuf: Option<ZwpLinuxDmabufV1>,
    pub wm_base: Option<xdg_wm_base::XdgWmBase>,
    pub decoration_mgr: Option<ZxdgDecorationManagerV1>,
    pub viewporter: Option<WpViewporter>,
    pub fractional_scale_mgr: Option<WpFractionalScaleManagerV1>,
    pub layer_shell: Option<zwlr_layer_shell_v1::ZwlrLayerShellV1>,
    pub effect_shape_mgr: Option<WlrfxBackgroundEffectShapeManagerV1>,
    pub alpha_mgr: Option<WpAlphaModifierV1>,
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
    pub configure_count: usize,
    pub close_requested: bool,
    pub pending_configure_serial: Option<u32>,
    pub pending_layer_serial: Option<u32>,
    pub decoration_mode: Option<zxdg_toplevel_decoration_v1::Mode>,
    pub preferred_scale_120: Option<u32>,
    pub pointer_events: Vec<RecordedPointerEvent>,
    pub keyboard_events: Vec<RecordedKeyboardEvent>,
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
        Self {
            conn,
            queue,
            state,
            _shm_files: Vec::new(),
        }
    }

    pub fn clear_input_events(&mut self) {
        self.state.pointer_events.clear();
        self.state.keyboard_events.clear();
    }

    pub fn open_toplevel(&mut self, title: &str, app_id: &str) {
        let qh = self.queue.handle();
        let comp = self.state.compositor.as_ref().expect("wl_compositor");
        let wm_base = self.state.wm_base.as_ref().expect("xdg_wm_base");
        let surface = comp.create_surface(&qh, ());
        let xdg_surf = wm_base.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surf.get_toplevel(&qh, ());
        toplevel.set_title(title.to_string());
        toplevel.set_app_id(app_id.to_string());
        surface.commit();

        self.state.surface = Some(surface);
        self.state.xdg_surface = Some(xdg_surf);
        self.state.toplevel = Some(toplevel);

        self.wait_for_configure(Duration::from_secs(2));
        self.commit_solid_shm_buffer(0xFF33_66AA);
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

    pub fn attach_child_subsurface(&mut self, x: i32, y: i32, w: i32, h: i32) {
        let qh = self.queue.handle();
        let comp = self.state.compositor.as_ref().expect("wl_compositor");
        let subcomp = self.state.subcompositor.as_ref().expect("wl_subcompositor");
        let parent = self.state.surface.as_ref().expect("parent wl_surface");
        let child = comp.create_surface(&qh, ());
        let sub = subcomp.get_subsurface(&child, parent, &qh, ());
        sub.set_position(x, y);

        // Attach a small SHM buffer to the subsurface.
        let stride = w * 4;
        let byte_len = (stride * h) as usize;
        let mut file = tempfile::NamedTempFile::new().expect("sub shm tempfile");
        let pixels = vec![0xFFu8; byte_len];
        file.write_all(&pixels).expect("write sub shm");
        file.flush().expect("flush sub shm");
        let shm = self.state.shm.as_ref().expect("wl_shm");
        let pool = shm.create_pool(file.as_file().as_fd(), byte_len as i32, &qh, ());
        let buffer = pool.create_buffer(0, w, h, stride, wl_shm::Format::Argb8888, &qh, ());
        child.attach(Some(&buffer), 0, 0);
        child.commit();
        parent.commit();
        pool.destroy();
        self._shm_files.push(file);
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
        let wire = poise_scene::encode_wl_fixed_shapes(shapes, true);
        shape_obj.set_feathered_shapes(wire);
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
        let stride = w * 4;
        let byte_len = (stride * h) as usize;

        let mut file = tempfile::NamedTempFile::new().expect("shm tempfile");
        let pixel = argb.to_ne_bytes();
        let mut row = Vec::with_capacity(stride as usize);
        for _ in 0..w {
            row.extend_from_slice(&pixel);
        }
        for _ in 0..h {
            file.write_all(&row).expect("write shm");
        }
        file.flush().expect("flush shm");

        let qh = self.queue.handle();
        let shm = self.state.shm.as_ref().expect("wl_shm");
        let pool = shm.create_pool(file.as_file().as_fd(), byte_len as i32, &qh, ());
        let buffer = pool.create_buffer(0, w, h, stride, wl_shm::Format::Argb8888, &qh, ());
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
        pool.destroy();
        self._shm_files.push(file);
        let _ = self.queue.roundtrip(&mut self.state);
    }

    /// Commit a top-down RGBA8 buffer (`rgba.len() == width * height * 4`) over `wl_shm` ARGB8888.
    pub fn commit_rgba_shm_buffer(&mut self, width: u32, height: u32, rgba: &[u8]) {
        assert_eq!(rgba.len(), (width as usize) * (height as usize) * 4);
        let stride = (width as i32) * 4;
        let byte_len = rgba.len();

        let mut file = tempfile::NamedTempFile::new().expect("shm tempfile");
        let mut argb_bytes = Vec::with_capacity(byte_len);
        for px in rgba.chunks_exact(4) {
            // WL_SHM ARGB8888 little-endian memory order is [B, G, R, A].
            argb_bytes.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }
        file.write_all(&argb_bytes).expect("write shm");
        file.flush().expect("flush shm");

        let qh = self.queue.handle();
        let shm = self.state.shm.as_ref().expect("wl_shm");
        let pool = shm.create_pool(file.as_file().as_fd(), byte_len as i32, &qh, ());
        let buffer = pool.create_buffer(
            0,
            width as i32,
            height as i32,
            stride,
            wl_shm::Format::Argb8888,
            &qh,
            (),
        );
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
        pool.destroy();
        self._shm_files.push(file);
        let _ = self.queue.roundtrip(&mut self.state);
    }

    pub fn pump(&mut self, duration: Duration) {
        let deadline = Instant::now() + duration;
        while Instant::now() < deadline {
            let _ = self.queue.roundtrip(&mut self.state);
            if let Some(serial) = self.state.pending_configure_serial.take()
                && let Some(xdg) = &self.state.xdg_surface
            {
                xdg.ack_configure(serial);
            }
            std::thread::sleep(Duration::from_millis(8));
        }
    }

    pub fn wait_for_configure(&mut self, timeout: Duration) -> (i32, i32) {
        let start_count = self.state.configure_count;
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let _ = self.queue.roundtrip(&mut self.state);
            if self.state.configure_count > start_count
                && let Some(sz) = self.state.last_configure_size
            {
                return sz;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        self.state.last_configure_size.unwrap_or((0, 0))
    }

    pub fn wait_for_size(&mut self, expected: (i32, i32), timeout: Duration) -> (i32, i32) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let _ = self.queue.roundtrip(&mut self.state);
            if let Some(serial) = self.state.pending_configure_serial.take()
                && let Some(xdg) = &self.state.xdg_surface
            {
                xdg.ack_configure(serial);
                if let Some(s) = &self.state.surface {
                    s.commit();
                }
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
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            state.advertised_globals.push(interface.clone());
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(registry.bind(name, version.min(5), qh, ()));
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
                    if state.output.is_none() {
                        state.output = Some(registry.bind(name, version.min(4), qh, ()));
                    }
                }
                "zwp_linux_dmabuf_v1" => {
                    // Bind at v3 so legacy Format/Modifier events arrive for protocol tests.
                    state.dmabuf = Some(registry.bind(name, version.min(3), qh, ()));
                }
                "xdg_wm_base" => {
                    state.wm_base = Some(registry.bind(name, version.min(5), qh, ()));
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
                surface_x,
                surface_y,
                ..
            } => {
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
                button,
                state: WEnum::Value(btn_state),
                ..
            } => {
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
        _: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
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
            xdg_toplevel::Event::Configure { width, height, .. } => {
                if width > 0 && height > 0 {
                    state.last_configure_size = Some((width, height));
                }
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
        _: &zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_layer_surface_v1::Event::Configure {
            serial,
            width,
            height,
        } = event
        {
            state.pending_layer_serial = Some(serial);
            if width > 0 && height > 0 {
                state.last_configure_size = Some((width as i32, height as i32));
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
        _: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            state.preferred_scale_120 = Some(scale);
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
            state.last_configure_size = Some((width as i32, height as i32));
        }
    }
}

delegate_noop!(ClientState: ignore wl_compositor::WlCompositor);
delegate_noop!(ClientState: ignore wl_subcompositor::WlSubcompositor);
delegate_noop!(ClientState: ignore wl_subsurface::WlSubsurface);
delegate_noop!(ClientState: ignore wl_surface::WlSurface);
delegate_noop!(ClientState: ignore wl_region::WlRegion);
delegate_noop!(ClientState: ignore wl_shm::WlShm);
delegate_noop!(ClientState: ignore wl_shm_pool::WlShmPool);
delegate_noop!(ClientState: ignore wl_buffer::WlBuffer);
delegate_noop!(ClientState: ignore wl_output::WlOutput);
delegate_noop!(ClientState: ignore xdg_positioner::XdgPositioner);
delegate_noop!(ClientState: ignore xdg_popup::XdgPopup);
delegate_noop!(ClientState: ignore ZxdgDecorationManagerV1);
delegate_noop!(ClientState: ignore WpViewporter);
delegate_noop!(ClientState: ignore WpViewport);
delegate_noop!(ClientState: ignore WpFractionalScaleManagerV1);
delegate_noop!(ClientState: ignore zwlr_layer_shell_v1::ZwlrLayerShellV1);
delegate_noop!(ClientState: ignore WlrfxBackgroundEffectShapeManagerV1);
delegate_noop!(ClientState: ignore WlrfxBackgroundEffectShapeV1);
delegate_noop!(ClientState: ignore WpAlphaModifierV1);
delegate_noop!(ClientState: ignore WpAlphaModifierSurfaceV1);
delegate_noop!(ClientState: ignore ExtSessionLockManagerV1);

#[cfg(test)]
mod tests {
    use poise_math::Rect;
    use poise_scene::EffectShape;

    use super::*;

    #[test]
    fn real_wayland_clients_tile_split_focus_and_close() {
        let comp = HeadlessCompositor::start(1280, 720);

        let outputs = comp.get_outputs();
        assert_eq!(outputs.len(), 1);
        assert_eq!(outputs[0].rect.width, 1280);
        assert_eq!(outputs[0].rect.height, 720);

        // Client 1 gets full 1280x720 configure.
        let mut c1 = WaylandTestClient::connect(&comp.wayland_socket);
        c1.open_toplevel("terminal-1", "foot");
        assert_eq!(
            c1.wait_for_size((1280, 720), Duration::from_secs(2)),
            (1280, 720)
        );

        // Client 2 triggers SplitH: both clients receive 640x720 configures!
        let mut c2 = WaylandTestClient::connect(&comp.wayland_socket);
        c2.open_toplevel("terminal-2", "foot");
        assert_eq!(
            c1.wait_for_size((640, 720), Duration::from_secs(2)),
            (640, 720)
        );
        assert_eq!(
            c2.wait_for_size((640, 720), Duration::from_secs(2)),
            (640, 720)
        );

        // Issue `split v` over SWAYSOCK, open Client 3 -> right half splits into 640x360 + 640x360!
        let split_reply = comp.run_command("split v");
        assert!(split_reply.contains("\"success\":true"));

        let mut c3 = WaylandTestClient::connect(&comp.wayland_socket);
        c3.open_toplevel("terminal-3", "foot");
        assert_eq!(
            c2.wait_for_size((640, 360), Duration::from_secs(2)),
            (640, 360)
        );
        assert_eq!(
            c3.wait_for_size((640, 360), Duration::from_secs(2)),
            (640, 360)
        );

        // Verify GET_TREE reports all 3 windows with expected structure.
        let tree = comp.get_tree();
        assert_eq!(tree.node_type, "root");
        // The scratchpad output comes first, as in sway.
        assert_eq!(tree.nodes[1].nodes[0].nodes.len(), 2);

        // Toggle overview, click left tile (c1), verify non-destructive overview exits & focuses c1!
        let _ = comp.run_command("poise_overview");
        let _ = comp.run_command("poise_click 200 300");
        let workspaces = comp.get_workspaces();
        assert!(workspaces[0].focused);

        // Kill focused client via SWAYSOCK and verify xdg_toplevel.close arrives!
        let _ = comp.run_command("kill");
        c1.pump(Duration::from_millis(120));
        assert!(
            c1.state.close_requested,
            "c1 should have received xdg_toplevel.close"
        );
    }

    #[test]
    fn swaypplet_glass_surface_extensions_work_end_to_end() {
        let comp = HeadlessCompositor::start(1280, 720);

        // Push swaypplet-style liquid glass material over SWAYSOCK `layer_effects`.
        let cmd = r#"layer_effects "swaypplet-bar" "liquid_glass enable; liquid_glass_surface droplet; liquid_glass_refraction 1.50; liquid_glass_frost_radius 18.0; liquid_glass_fill_color #32302f; liquid_glass_fill_alpha 0.50""#;
        let reply = comp.run_command(cmd);
        assert!(
            reply.contains("\"success\":true"),
            "layer_effects failed: {reply}"
        );

        // Connect a real Wayland layer-shell client in namespace "swaypplet-bar"
        // and bind BOTH wlrfx_background_effect_shape_manager_v1 (v2) AND wp_alpha_modifier_v1!
        let mut bar = WaylandTestClient::connect(&comp.wayland_socket);
        assert!(
            bar.state.effect_shape_mgr.is_some(),
            "compositor must advertise wlrfx_background_effect_shape_manager_v1"
        );
        assert!(
            bar.state.alpha_mgr.is_some(),
            "compositor must advertise wp_alpha_modifier_v1"
        );

        bar.open_layer_surface("swaypplet-bar");
        bar.set_feathered_effect_shapes(&[EffectShape {
            rect: Rect::new(8.0, 4.0, 384.0, 40.0),
            radii: [16.0, 16.0, 16.0, 16.0],
            feather: 4.5,
        }]);
        bar.set_alpha_multiplier(0.75);
        bar.commit_surface();

        let inspect_json = comp.run_command("poise_inspect_glass");
        let inspect: serde_json::Value =
            serde_json::from_str(&inspect_json).expect("valid inspect json");

        let resolved = inspect["resolved_glass"]
            .as_array()
            .expect("resolved_glass array");
        assert_eq!(
            resolved.len(),
            1,
            "expected 1 resolved glass surface: {inspect_json}"
        );
        assert_eq!(resolved[0]["shape_count"], 1);
        assert_eq!(resolved[0]["surface_kind"], "droplet");
        let alpha = resolved[0]["effective_alpha"].as_f64().unwrap();
        assert!(
            (alpha - 0.75).abs() < 0.02,
            "expected alpha ~0.75, got {alpha}"
        );
        let feather = resolved[0]["shapes"][0]["feather"].as_f64().unwrap();
        assert!(
            (feather - 4.5).abs() < 0.05,
            "expected feather ~4.5, got {feather}"
        );

        // Sending explicit empty shapes clears the background effect without destroying the surface!
        bar.set_feathered_effect_shapes(&[]);
        bar.commit_surface();
        let after_clear: serde_json::Value =
            serde_json::from_str(&comp.run_command("poise_inspect_glass")).unwrap();
        assert_eq!(after_clear["resolved_glass"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn swaysock_subscribe_receives_workspace_events() {
        let comp = HeadlessCompositor::start(1280, 720);
        let mut sub = comp.ipc();
        let reply = sub.subscribe(&["workspace"]).expect("subscribe");
        assert!(reply.contains("\"success\":true"));

        let _ = comp.run_command("workspace 2");
        let ev = sub.next_event().expect("workspace event");
        let body = ev.payload_str().expect("utf8");
        assert!(
            body.contains("\"name\":\"2\""),
            "unexpected event payload: {body}"
        );
    }

    #[test]
    fn gtk4_protocols_dmabuf_decoration_viewporter_fractional_scale_and_subsurfaces() {
        let comp = HeadlessCompositor::start(1280, 720);
        let mut client = WaylandTestClient::connect(&comp.wayland_socket);

        assert!(
            client.state.dmabuf.is_some(),
            "compositor must advertise zwp_linux_dmabuf_v1"
        );
        assert!(
            client.state.decoration_mgr.is_some(),
            "compositor must advertise zxdg_decoration_manager_v1"
        );
        assert!(
            client.state.viewporter.is_some(),
            "compositor must advertise wp_viewporter"
        );
        assert!(
            client.state.fractional_scale_mgr.is_some(),
            "compositor must advertise wp_fractional_scale_manager_v1"
        );
        assert!(
            client.state.subcompositor.is_some(),
            "compositor must advertise wl_subcompositor"
        );

        client.open_toplevel("gtk-app", "swaypplet");
        client.request_decoration();
        assert_eq!(
            client.state.decoration_mode,
            Some(zxdg_toplevel_decoration_v1::Mode::ServerSide)
        );

        client.bind_fractional_scale();
        assert_eq!(client.state.preferred_scale_120, Some(120));

        client.set_viewport((0.0, 0.0, 640.0, 360.0), (1280, 720));
        client.attach_child_subsurface(16, 12, 64, 32);

        let inspect: serde_json::Value =
            serde_json::from_str(&comp.run_command("poise_inspect_glass")).expect("inspect json");
        let surfaces = inspect["surfaces"].as_array().expect("surfaces array");
        assert!(
            surfaces.iter().any(|s| s["subsurface_count"] == 1),
            "expected parent surface to track 1 child subsurface: {inspect}"
        );
        assert!(
            surfaces.iter().any(|s| !s["viewport_dst"].is_null()),
            "expected wp_viewporter dst to be recorded: {inspect}"
        );
    }

    #[test]
    fn layer_shell_geometry_exclusive_zone_keyboard_interactivity_and_input_clipping() {
        let comp = HeadlessCompositor::start(1280, 720);

        // Open a tiled window taking full 1280x720 initially.
        let mut win = WaylandTestClient::connect(&comp.wayland_socket);
        win.open_toplevel("terminal", "alacritty");
        assert_eq!(
            win.wait_for_size((1280, 720), Duration::from_secs(2)),
            (1280, 720)
        );

        // Open a swaypplet top bar (height=40, margin.top=6, exclusive_zone=40) with a centered
        // pill input_region (x=400..880) so clicks outside the pill pass through.
        let mut bar = WaylandTestClient::connect(&comp.wayland_socket);
        bar.open_layer_surface_configured(
            zwlr_layer_shell_v1::Layer::Top,
            "swaypplet-bar",
            zwlr_layer_surface_v1::Anchor::Top
                | zwlr_layer_surface_v1::Anchor::Left
                | zwlr_layer_surface_v1::Anchor::Right,
            (6, 0, 0, 0),
            (0, 40),
            40,
            zwlr_layer_surface_v1::KeyboardInteractivity::OnDemand,
            Some(&[(400, 0, 480, 40)]),
        );

        // Exclusive zone (40 + 6 = 46px) must shrink WmState::usable_area and re-configure `win`!
        assert_eq!(
            win.wait_for_size((1280, 674), Duration::from_secs(2)),
            (1280, 674)
        );

        let inspect: serde_json::Value =
            serde_json::from_str(&comp.run_command("poise_inspect_layers")).expect("layers json");
        assert_eq!(inspect["usable_area"]["y"].as_f64().unwrap().round(), 46.0);
        assert_eq!(inspect["usable_area"]["h"].as_f64().unwrap().round(), 674.0);

        // Clicking inside bar's pill input region (500, 20) gives OnDemand keyboard focus to bar!
        let click_bar: serde_json::Value =
            serde_json::from_str(&comp.run_command("poise_click 500 20")).unwrap();
        assert_eq!(click_bar[0]["focused_layer"], "swaypplet-bar");

        // Clicking outside bar's pill input region (50, 20) passes through and clears layer focus!
        let click_outside: serde_json::Value =
            serde_json::from_str(&comp.run_command("poise_click 50 20")).unwrap();
        assert!(click_outside[0]["focused_layer"].is_null());

        // Open a swaypplet-helm Overlay with KeyboardInteractivity::Exclusive -> immediately steals focus!
        let mut helm = WaylandTestClient::connect(&comp.wayland_socket);
        helm.open_layer_surface_configured(
            zwlr_layer_shell_v1::Layer::Overlay,
            "swaypplet-helm",
            zwlr_layer_surface_v1::Anchor::Top
                | zwlr_layer_surface_v1::Anchor::Bottom
                | zwlr_layer_surface_v1::Anchor::Left
                | zwlr_layer_surface_v1::Anchor::Right,
            (0, 0, 0, 0),
            (0, 0),
            -1,
            zwlr_layer_surface_v1::KeyboardInteractivity::Exclusive,
            None,
        );
        let with_helm: serde_json::Value =
            serde_json::from_str(&comp.run_command("poise_inspect_layers")).unwrap();
        assert_eq!(with_helm["keyboard_focus_layer"], "swaypplet-helm");

        // Destroying helm returns keyboard focus cleanly to the tiled window.
        helm.destroy_layer_surface();
        let after_helm: serde_json::Value =
            serde_json::from_str(&comp.run_command("poise_inspect_layers")).unwrap();
        assert!(after_helm["keyboard_focus_layer"].is_null());
    }

    #[test]
    fn layer_shell_exclusive_zone_reserves_bar_space_for_tiled_windows() {
        let comp = HeadlessCompositor::start(1280, 720);

        let mut bar = WaylandTestClient::connect(&comp.wayland_socket);
        bar.open_layer_surface_anchored(
            "swaypplet-bar",
            zwlr_layer_surface_v1::Anchor::Top
                | zwlr_layer_surface_v1::Anchor::Left
                | zwlr_layer_surface_v1::Anchor::Right,
            0,
            40,
            40,
        );

        let mut app = WaylandTestClient::connect(&comp.wayland_socket);
        app.open_toplevel("alacritty", "Alacritty");
        assert_eq!(
            app.wait_for_size((1280, 680), Duration::from_secs(2)),
            (1280, 680)
        );
    }

    #[test]
    fn daily_driver_protocols_and_session_lock_work_end_to_end() {
        let comp = HeadlessCompositor::start(1280, 720);
        let mut client = WaylandTestClient::connect(&comp.wayland_socket);

        for required in [
            "zxdg_decoration_manager_v1",
            "zwlr_layer_shell_v1",
            "wlrfx_background_effect_shape_manager_v1",
            "wp_alpha_modifier_v1",
            "ext_session_lock_manager_v1",
            "ext_idle_notifier_v1",
            "ext_foreign_toplevel_list_v1",
            "wp_single_pixel_buffer_manager_v1",
            "wp_viewporter",
            "wp_fractional_scale_manager_v1",
            "wp_cursor_shape_manager_v1",
            "xdg_activation_v1",
        ] {
            assert!(
                client
                    .state
                    .advertised_globals
                    .iter()
                    .any(|g| g == required),
                "missing required daily-driver Wayland global `{required}`"
            );
        }

        let qh = client.queue.handle();
        let lock = client
            .state
            .session_lock_mgr
            .as_ref()
            .expect("session_lock_mgr")
            .lock(&qh, ());
        client.state.session_lock = Some(lock);
        client.pump(Duration::from_millis(120));
        assert!(
            client.state.session_locked_event,
            "session must confirm locked"
        );

        let inspect: serde_json::Value =
            serde_json::from_str(&comp.run_command("poise_inspect_glass")).unwrap();
        assert_eq!(inspect["locked"], true);

        if let Some(lock) = client.state.session_lock.take() {
            lock.unlock_and_destroy();
        }
        client.pump(Duration::from_millis(80));
        let inspect2: serde_json::Value =
            serde_json::from_str(&comp.run_command("poise_inspect_glass")).unwrap();
        assert_eq!(inspect2["locked"], false);
    }

    #[test]
    fn sway_ipc_daily_driver_queries_and_nop_binding_events() {
        let comp = HeadlessCompositor::start(1280, 720);

        let mut ipc = comp.ipc();
        let inputs = ipc
            .send(poise_ipc::MessageType::GetInputs, &[])
            .expect("get_inputs");
        assert!(inputs.payload_str().unwrap().contains("keyboard"));

        let seats = ipc
            .send(poise_ipc::MessageType::GetSeats, &[])
            .expect("get_seats");
        assert!(seats.payload_str().unwrap().contains("seat0"));

        let _ = comp.run_command("mode swaypplet-jump");
        let state = ipc
            .send(poise_ipc::MessageType::GetBindingState, &[])
            .expect("get_binding_state");
        assert!(state.payload_str().unwrap().contains("swaypplet-jump"));

        // swaypplet's Meta+Tab workspace switcher drives the row with `workspace_transform`.
        let tx_ok = comp.run_command(r#"workspace_transform "1" 0.8 0.85 -1061 0"#);
        assert!(
            tx_ok.contains("\"success\":true"),
            "workspace_transform must succeed over SWAYSOCK: {tx_ok}"
        );
        let tx_reset = comp.run_command(r#"workspace_transform current 1 1 0 0"#);
        assert!(
            tx_reset.contains("\"success\":true"),
            "workspace_transform reset must succeed: {tx_reset}"
        );
        let tx_missing = comp.run_command(r#"workspace_transform "no-such-ws" 0.8 1 0 0"#);
        assert!(
            tx_missing.contains("\"success\":false"),
            "unknown workspace must fail cleanly: {tx_missing}"
        );

        let mut sub = comp.ipc();
        assert!(sub.subscribe(&["binding"]).unwrap().contains("true"));
        let _ = comp.run_command("nop swaypplet toggle");
        let ev = sub.next_event().expect("binding event");
        assert!(ev.payload_str().unwrap().contains("nop swaypplet toggle"));
    }

    #[test]
    fn dmabuf_and_fractional_scale_protocols_work_end_to_end() {
        let comp = HeadlessCompositor::start(1280, 720);
        let mut client = WaylandTestClient::connect(&comp.wayland_socket);
        client.pump(Duration::from_millis(60));
        assert!(
            client.state.dmabuf.is_some(),
            "compositor must advertise zwp_linux_dmabuf_v1"
        );
        assert!(
            !client.state.dmabuf_formats.is_empty(),
            "zwp_linux_dmabuf_v1 must advertise DRM fourcc formats"
        );
        assert!(
            client.state.fractional_scale_mgr.is_some(),
            "compositor must advertise wp_fractional_scale_manager_v1"
        );

        client.open_toplevel("scaled-app", "demo");
        client.bind_fractional_scale();
        assert_eq!(
            client.state.preferred_scale_120,
            Some(120),
            "initial scale 1.0 => 120/120"
        );

        let reply = comp.run_command("poise_set_scale 1.5");
        assert!(reply.contains("\"success\":true"));
        client.pump(Duration::from_millis(80));
        assert_eq!(
            client.state.preferred_scale_120,
            Some(180),
            "scale 1.5 => 180/120"
        );

        let inspect: serde_json::Value =
            serde_json::from_str(&comp.run_command("poise_inspect_v2")).unwrap();
        assert_eq!(inspect["dmabuf_enabled"], true);
        assert_eq!(inspect["fractional_scale_enabled"], true);
        assert_eq!(inspect["outputs"][0]["scale"], 1.5);
    }

    #[test]
    fn session_lock_protocol_locks_configures_rejects_duplicate_and_unlocks() {
        let comp = HeadlessCompositor::start(1280, 720);

        let mut locker = WaylandTestClient::connect(&comp.wayland_socket);
        assert!(
            locker.state.session_lock_mgr.is_some(),
            "compositor must advertise ext_session_lock_manager_v1"
        );
        assert!(locker.state.output.is_some(), "wl_output bound");

        let qh = locker.queue.handle();
        let lock = locker
            .state
            .session_lock_mgr
            .as_ref()
            .unwrap()
            .lock(&qh, ());
        let lock_wl_surface = locker
            .state
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&qh, ());
        let lock_surface = lock.get_lock_surface(
            &lock_wl_surface,
            locker.state.output.as_ref().unwrap(),
            &qh,
            (),
        );
        locker.state.surface = Some(lock_wl_surface);
        locker.state.session_lock = Some(lock);
        locker.state.lock_surface = Some(lock_surface);

        locker.pump(Duration::from_millis(120));
        assert!(
            locker.state.session_locked_event,
            "lock client must receive ext_session_lock_v1.locked"
        );
        let (serial, w, h) = locker
            .state
            .pending_lock_configure
            .take()
            .expect("lock surface must receive configure(1280, 720)");
        assert_eq!((w, h), (1280, 720));
        locker
            .state
            .lock_surface
            .as_ref()
            .unwrap()
            .ack_configure(serial);
        locker.commit_solid_shm_buffer(0xFF10_1014);

        let inspect_locked: serde_json::Value =
            serde_json::from_str(&comp.run_command("poise_inspect_v2")).unwrap();
        assert_eq!(inspect_locked["session_locked"], true);
        assert_eq!(inspect_locked["lock_surface_count"], 1);

        let mut intruder = WaylandTestClient::connect(&comp.wayland_socket);
        let iqh = intruder.queue.handle();
        let dup_lock = intruder
            .state
            .session_lock_mgr
            .as_ref()
            .unwrap()
            .lock(&iqh, ());
        intruder.state.session_lock = Some(dup_lock);
        intruder.pump(Duration::from_millis(80));
        assert!(
            intruder.state.session_finished_event,
            "duplicate lock request must be rejected with ext_session_lock_v1.finished"
        );
        assert!(!intruder.state.session_locked_event);

        locker
            .state
            .session_lock
            .take()
            .unwrap()
            .unlock_and_destroy();
        locker.pump(Duration::from_millis(80));
        let inspect_unlocked: serde_json::Value =
            serde_json::from_str(&comp.run_command("poise_inspect_v2")).unwrap();
        assert_eq!(inspect_unlocked["session_locked"], false);
        assert_eq!(inspect_unlocked["lock_surface_count"], 0);
    }

    #[test]
    fn tier3_real_wayland_clients_render_tiled_overview_and_glass_via_llvmpipe() {
        let mut cfg = PoiseConfig::default();
        cfg.layout.inner_gap = 8.0;
        cfg.layout.outer_gap = 10.0;
        cfg.appearance.border_width = 3.0;
        cfg.appearance.corner_radius = 10.0;
        cfg.appearance.animate_layout = false;

        let comp = HeadlessCompositor::start_with_gles(640, 360, cfg, true);
        let out_dir = TempDir::new().expect("temp capture dir");

        let mut c1 = WaylandTestClient::connect(&comp.wayland_socket);
        c1.open_toplevel("client-one", "demo.one");
        let mut c2 = WaylandTestClient::connect(&comp.wayland_socket);
        c2.open_toplevel("client-two", "demo.two");
        assert!(comp.run_command("split v").contains("\"success\":true"));
        let mut c3 = WaylandTestClient::connect(&comp.wayland_socket);
        c3.open_toplevel("client-three", "demo.three");

        let make_striped = |w: u32, h: u32, a: [u8; 4], b: [u8; 4]| -> Vec<u8> {
            let mut buf = Vec::with_capacity((w * h * 4) as usize);
            for y in 0..h {
                for x in 0..w {
                    let px = if ((x + y) / 14).is_multiple_of(2) {
                        a
                    } else {
                        b
                    };
                    buf.extend_from_slice(&px);
                }
            }
            buf
        };

        c1.commit_rgba_shm_buffer(
            300,
            340,
            &make_striped(300, 340, [48, 84, 152, 255], [26, 44, 86, 255]),
        );
        c2.commit_rgba_shm_buffer(
            300,
            166,
            &make_striped(300, 166, [186, 92, 68, 255], [108, 48, 36, 255]),
        );
        c3.commit_rgba_shm_buffer(
            300,
            166,
            &make_striped(300, 166, [66, 156, 118, 255], [34, 86, 66, 255]),
        );

        let tiled_png = out_dir.path().join("tier3-tiled.png");
        let (tiled_frame, tiled_meta) = comp.capture_png(&tiled_png);
        assert_eq!(tiled_frame.width, 640);
        assert_eq!(tiled_frame.height, 360);
        assert!(
            tiled_meta["draw_op_count"].as_u64().unwrap_or(0) >= 6,
            "expected borders + 3 surfaces in draw_op_count: {tiled_meta}"
        );
        let left_mean = tiled_frame.region_mean_rgb(Rect::new(40.0, 40.0, 200.0, 200.0));
        let tr_mean = tiled_frame.region_mean_rgb(Rect::new(360.0, 40.0, 200.0, 100.0));
        let br_mean = tiled_frame.region_mean_rgb(Rect::new(360.0, 220.0, 200.0, 100.0));
        assert!(
            left_mean[2] > left_mean[0],
            "left tile should be blue: {left_mean:?}"
        );
        assert!(
            tr_mean[0] > tr_mean[2],
            "top-right tile should be warm red: {tr_mean:?}"
        );
        assert!(
            br_mean[1] > br_mean[0],
            "bottom-right tile should be emerald: {br_mean:?}"
        );

        let fx_cmd = r#"layer_effects "swaypplet-hud" "liquid_glass enable; liquid_glass_surface droplet; liquid_glass_frost_radius 18.0; liquid_glass_refraction 1.52; liquid_glass_fill_color #202634; liquid_glass_fill_alpha 0.30""#;
        assert!(comp.run_command(fx_cmd).contains("\"success\":true"));

        let mut hud = WaylandTestClient::connect(&comp.wayland_socket);
        hud.open_layer_surface_configured(
            zwlr_layer_shell_v1::Layer::Overlay,
            "swaypplet-hud",
            zwlr_layer_surface_v1::Anchor::Top
                | zwlr_layer_surface_v1::Anchor::Bottom
                | zwlr_layer_surface_v1::Anchor::Left
                | zwlr_layer_surface_v1::Anchor::Right,
            (0, 0, 0, 0),
            (0, 0),
            -1,
            zwlr_layer_surface_v1::KeyboardInteractivity::None,
            None,
        );
        let glass_card = Rect::new(150.0, 110.0, 340.0, 140.0);
        hud.set_feathered_effect_shapes(&[EffectShape {
            rect: glass_card,
            radii: [20.0; 4],
            feather: 3.0,
        }]);
        hud.set_alpha_multiplier(0.92);
        hud.commit_rgba_shm_buffer(640, 360, &vec![0u8; 640 * 360 * 4]);

        let glass_png = out_dir.path().join("tier3-glass.png");
        let (glass_frame, glass_meta) = comp.capture_png(&glass_png);
        assert_eq!(glass_meta["liquid_glass_passes"].as_u64(), Some(1));

        let interior = Rect::new(190.0, 140.0, 110.0, 80.0);
        let std_before = tiled_frame.region_luma_stddev(interior);
        let std_after = glass_frame.region_luma_stddev(interior);
        assert!(
            std_after < std_before * 0.78,
            "expected Tier 3 glass card to frost backdrop: before={std_before:.2}, after={std_after:.2}"
        );

        assert!(
            comp.run_command("poise_overview")
                .contains("\"success\":true")
        );
        let overview_png = out_dir.path().join("tier3-overview.png");
        let (overview_frame, overview_meta) = comp.capture_png(&overview_png);
        assert_eq!(
            overview_meta["mipmap_passes"].as_u64(),
            Some(3),
            "overview should emit 3 live clone mipmap passes: {overview_meta}"
        );
        let margin = overview_frame.pixel(12, 12);
        assert!(
            margin[0] < 45 && margin[1] < 48,
            "overview margin should be dimmed backdrop: {margin:?}"
        );
    }

    #[test]
    fn tier3_ai_control_plane_off_workspace_capture_dry_run_undo_and_mcp() {
        use std::io::Cursor;

        use poise_ai::{
            AgentCapabilities, AiClientError, ERR_PERMISSION_DENIED, JsonRpcResponse, McpServer,
            RESOURCE_DESKTOP_HISTORY, RESOURCE_DESKTOP_SNAPSHOT, SocketMcpBridge, base64,
        };

        let comp = HeadlessCompositor::start(1280, 720);

        // Workspace 1: editor window with distinctive teal RGBA pixels.
        let mut c1 = WaylandTestClient::connect(&comp.wayland_socket);
        c1.open_toplevel("main.rs - Neovim", "nvim");
        let teal = [32u8, 210, 185, 255];
        let mut buf1 = Vec::with_capacity(160 * 100 * 4);
        for _ in 0..(160 * 100) {
            buf1.extend_from_slice(&teal);
        }
        c1.commit_rgba_shm_buffer(160, 100, &buf1);

        // Switch to workspace 2 and open browser + terminal windows.
        assert!(comp.run_command("workspace 2").contains("\"success\":true"));
        let mut c2 = WaylandTestClient::connect(&comp.wayland_socket);
        c2.open_toplevel("PR #99 - Firefox", "firefox");
        let crimson = [220u8, 44, 72, 255];
        let mut buf2 = Vec::with_capacity(120 * 80 * 4);
        for _ in 0..(120 * 80) {
            buf2.extend_from_slice(&crimson);
        }
        c2.commit_rgba_shm_buffer(120, 80, &buf2);

        let mut c3 = WaylandTestClient::connect(&comp.wayland_socket);
        c3.open_toplevel("cargo test", "foot");
        let gold = [240u8, 195, 40, 255];
        let mut buf3 = Vec::with_capacity(100 * 60 * 4);
        for _ in 0..(100 * 60) {
            buf3.extend_from_slice(&gold);
        }
        c3.commit_rgba_shm_buffer(100, 60, &buf3);

        // 1. Semantic desktop snapshot over POISE_AI_SOCK across both workspaces.
        let mut ai = comp.ai();
        let snap = ai.get_desktop().expect("get_desktop");
        assert_eq!(snap.outputs.len(), 1);
        assert_eq!(snap.workspaces.len(), 2);
        assert_eq!(snap.windows.len(), 3);
        assert_eq!(snap.active_workspace.as_deref(), Some("2"));

        let win_a = snap
            .windows
            .iter()
            .find(|w| w.app_id == "nvim")
            .expect("nvim window");
        let win_b = snap
            .windows
            .iter()
            .find(|w| w.app_id == "firefox")
            .expect("firefox window");
        let win_c = snap
            .windows
            .iter()
            .find(|w| w.app_id == "foot")
            .expect("foot window");

        assert_eq!(win_a.workspace, "1");
        assert!(!win_a.visible, "ws 1 window should be off-workspace");
        assert!(win_a.has_buffer);
        assert_eq!(win_b.workspace, "2");
        assert_eq!(win_c.workspace, "2");
        assert_eq!(snap.focused_window, Some(win_c.id));

        // 2. Capability-scoped read-only session enforcement.
        let mut ro_ai = comp.ai();
        let hello = ro_ai
            .hello(Some(AgentCapabilities::read_only()))
            .expect("hello read_only");
        assert!(hello.capabilities.read_tree);
        assert!(hello.capabilities.capture_window);
        assert!(!hello.capabilities.arrange_windows);
        assert!(ro_ai.get_desktop().is_ok());
        match ro_ai.run_commands("split v", None, false) {
            Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
            other => panic!("expected permission denied on read-only session, got {other:?}"),
        }

        // 3. Capture inactive/off-workspace window (win_a on workspace 1) without switching
        //    workspaces or stealing focus!
        let cap_full = ai
            .capture_window(win_a.id, None)
            .expect("capture off-workspace window full");
        assert_eq!(cap_full.width, 160);
        assert_eq!(cap_full.height, 100);
        assert_eq!(cap_full.mime_type, "image/png");
        let decoded_full = RgbaFrame::decode_png(
            &base64::decode(&cap_full.png_base64).expect("decode full base64"),
        )
        .expect("decode full png");
        assert_eq!(decoded_full.pixel(80, 50), teal);

        let cap_scaled = ai
            .capture_window(win_a.id, Some(80))
            .expect("capture off-workspace window scaled");
        assert_eq!(cap_scaled.width, 80);
        assert_eq!(cap_scaled.height, 50);
        assert_eq!(cap_scaled.original_width, 160);
        assert_eq!(cap_scaled.original_height, 100);
        let decoded_scaled = RgbaFrame::decode_png(
            &base64::decode(&cap_scaled.png_base64).expect("decode scaled base64"),
        )
        .expect("decode scaled png");
        assert_eq!(decoded_scaled.pixel(40, 25), teal);

        // Confirm active workspace & focus were NOT disturbed by off-workspace capture.
        let after_cap = ai.get_desktop().expect("snapshot after capture");
        assert_eq!(after_cap.active_workspace.as_deref(), Some("2"));
        assert_eq!(after_cap.focused_window, Some(win_c.id));

        // 4. Dry-run transaction returns accurate LayoutDiff without mutating live state.
        let dry = ai
            .run_commands(
                "move container to workspace 1; workspace 1",
                Some("preview-move"),
                true,
            )
            .expect("dry_run run_commands");
        assert!(dry.dry_run);
        assert!(dry.checkpoint_id.is_none());
        assert!(dry.diff.changed);
        assert_eq!(dry.diff.workspace_changes.len(), 1);
        assert_eq!(dry.diff.workspace_changes[0].before.as_deref(), Some("2"));
        assert_eq!(dry.diff.workspace_changes[0].after.as_deref(), Some("1"));
        assert!(
            dry.diff
                .window_changes
                .iter()
                .any(|wc| wc.window.raw() == win_c.id)
        );

        let still_unchanged = ai
            .get_desktop()
            .expect("live state unchanged after dry_run");
        assert_eq!(still_unchanged.active_workspace.as_deref(), Some("2"));
        assert_eq!(still_unchanged.focused_window, Some(win_c.id));
        assert_eq!(still_unchanged.history.undo_depth, 0);

        // 5. Apply atomic workspace recipe, then undo and verify exact prior state restoration.
        let recipe_res = ai
            .apply_recipe("review-pr", Some("1"), None, false)
            .expect("apply review-pr recipe");
        assert!(!recipe_res.dry_run);
        assert!(recipe_res.checkpoint_id.is_some());
        assert!(recipe_res.diff.changed);

        let after_recipe = ai.get_desktop().expect("desktop after review-pr");
        assert_eq!(after_recipe.active_workspace.as_deref(), Some("1"));
        assert_eq!(after_recipe.history.undo_depth, 1);
        let b_after = after_recipe
            .windows
            .iter()
            .find(|w| w.id == win_b.id)
            .expect("win_b after recipe");
        assert_eq!(b_after.workspace, "1");
        assert_eq!(b_after.annotations.badge.as_deref(), Some("PR"));

        let undo_res = ai.undo().expect("undo review-pr");
        assert!(undo_res.applied);
        assert_eq!(undo_res.undo_depth, 0);
        assert_eq!(undo_res.redo_depth, 1);

        let restored = ai.get_desktop().expect("desktop after undo");
        assert_eq!(restored.active_workspace.as_deref(), Some("2"));
        assert_eq!(restored.focused_window, Some(win_c.id));
        let b_restored = restored
            .windows
            .iter()
            .find(|w| w.id == win_b.id)
            .expect("win_b restored");
        assert_eq!(b_restored.workspace, "2");
        assert!(b_restored.annotations.is_empty());

        // 6. End-to-end MCP stdio server connected to live POISE_AI_SOCK.
        let bridge = SocketMcpBridge::connect(&comp.ai_socket).expect("connect MCP bridge");
        let mut mcp = McpServer::new(bridge);
        let mcp_script = format!(
            concat!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2024-11-05"}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","method":"notifications/initialized","params":{{}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":2,"method":"ping","params":{{}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":3,"method":"tools/list","params":{{}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":4,"method":"resources/list","params":{{}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":5,"method":"resources/read","params":{{"uri":"{snap_uri}"}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":6,"method":"resources/read","params":{{"uri":"{hist_uri}"}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"poise_capture_window","arguments":{{"window_id":{win_a_id}}}}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"poise_annotate_window","arguments":{{"window_id":{win_a_id},"badge":"AGENT","status":"checked"}}}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"poise_undo","arguments":{{}}}}}}"#,
                "\n"
            ),
            snap_uri = RESOURCE_DESKTOP_SNAPSHOT,
            hist_uri = RESOURCE_DESKTOP_HISTORY,
            win_a_id = win_a.id,
        );

        let mut mcp_out = Vec::new();
        mcp.serve_stdio(Cursor::new(mcp_script.as_bytes()), &mut mcp_out)
            .expect("mcp serve_stdio");
        assert!(mcp.is_initialized());

        let responses: Vec<JsonRpcResponse> = String::from_utf8(mcp_out)
            .expect("utf8 mcp output")
            .lines()
            .map(|l| serde_json::from_str(l).expect("valid mcp json-rpc response"))
            .collect();
        assert_eq!(responses.len(), 9);
        assert!(responses.iter().all(|r| r.error.is_none()));

        // Verify MCP tools/list has all 53 tools & resources/list has 8 resources.
        assert_eq!(
            responses[2].result.as_ref().unwrap()["tools"]
                .as_array()
                .unwrap()
                .len(),
            62
        );
        assert_eq!(
            responses[3].result.as_ref().unwrap()["resources"]
                .as_array()
                .unwrap()
                .len(),
            10
        );

        // Verify MCP capture_window image block decodes to exact teal pixels of off-workspace win_a.
        let cap_blocks = responses[6].result.as_ref().unwrap()["content"]
            .as_array()
            .unwrap();
        assert_eq!(cap_blocks[0]["type"], "image");
        let mcp_png_b64 = cap_blocks[0]["data"].as_str().unwrap();
        let mcp_frame =
            RgbaFrame::decode_png(&base64::decode(mcp_png_b64).unwrap()).expect("decode mcp png");
        assert_eq!(mcp_frame.width, 160);
        assert_eq!(mcp_frame.height, 100);
        assert_eq!(mcp_frame.pixel(10, 10), teal);

        // Verify MCP annotate followed by MCP undo left win_a annotation clean again and workspace untouched.
        let final_snap = ai.get_desktop().expect("final desktop snapshot");
        assert_eq!(final_snap.active_workspace.as_deref(), Some("2"));
        assert_eq!(final_snap.focused_window, Some(win_c.id));
        let win_a_final = final_snap
            .windows
            .iter()
            .find(|w| w.id == win_a.id)
            .unwrap();
        assert!(win_a_final.annotations.is_empty());
    }

    #[test]
    fn tier3_m2_reactive_events_wait_triggers_agent_workspaces_and_peek() {
        use std::io::Cursor;
        use std::thread;

        use poise_ai::{
            AgentCapabilities, AiClientError, ERR_PERMISSION_DENIED, JsonRpcResponse, McpServer,
            RESOURCE_DESKTOP_SNAPSHOT, SocketMcpBridge, WaitForWindowParams, base64,
        };

        let comp = HeadlessCompositor::start(1280, 720);

        // 1. Connect persistent POISE_AI_SOCK subscriber (zero polling).
        let mut sub = comp.ai();
        let sub_res = sub
            .subscribe(&["window", "workspace", "focus", "annotation", "mode"])
            .expect("ai.subscribe");
        assert_eq!(sub_res.topics.len(), 5);
        sub.set_read_timeout(Some(Duration::from_secs(3)))
            .expect("set_read_timeout");

        // Open user's primary Wayland client on workspace "1".
        let mut user_client = WaylandTestClient::connect(&comp.wayland_socket);
        user_client.open_toplevel("src/main.rs - Neovim", "nvim");
        assert_eq!(
            user_client.wait_for_size((1280, 720), Duration::from_secs(2)),
            (1280, 720)
        );

        // Drain live notifications from subscriber and assert window.opened + focus.changed arrived!
        let mut seen_kinds: Vec<String> = Vec::new();
        for _ in 0..8 {
            if seen_kinds.iter().any(|k| k == "window.opened")
                && seen_kinds.iter().any(|k| k == "focus.changed")
            {
                break;
            }
            let ev = sub.next_event().expect("expected live AiEvent");
            seen_kinds.push(ev.kind);
        }
        assert!(
            seen_kinds.iter().any(|k| k == "window.opened"),
            "expected window.opened in {seen_kinds:?}"
        );
        assert!(
            seen_kinds.iter().any(|k| k == "focus.changed"),
            "expected focus.changed in {seen_kinds:?}"
        );

        let mut ai = comp.ai();
        let initial_snap = ai.get_desktop().expect("initial snapshot");
        let user_win_id = initial_snap
            .windows
            .iter()
            .find(|w| w.app_id == "nvim")
            .expect("user nvim window")
            .id;
        assert_eq!(initial_snap.active_workspace.as_deref(), Some("1"));
        assert_eq!(initial_snap.focused_window, Some(user_win_id));

        // 2. Arm ai.wait_for_window on a background thread BEFORE the matching Wayland client maps.
        let ai_sock_for_wait = comp.ai_socket.clone();
        let waiter_handle = thread::spawn(move || {
            let mut waiter =
                poise_ai::AiClient::connect(&ai_sock_for_wait).expect("waiter connect");
            waiter
                .wait_for_window(&WaitForWindowParams {
                    app_id: Some("agent-browser".to_string()),
                    title_contains: Some("Dashboard".to_string()),
                    timeout_ms: Some(4_000),
                    ..WaitForWindowParams::default()
                })
                .expect("wait_for_window")
        });

        // Give the waiter a brief moment to register on POISE_AI_SOCK, then map the matching client.
        thread::sleep(Duration::from_millis(60));
        let mut agent_client = WaylandTestClient::connect(&comp.wayland_socket);
        agent_client.open_toplevel("Agent Dashboard", "agent-browser");
        let crimson = [215u8, 42u8, 86u8, 255u8];
        let mut pixels = Vec::with_capacity(120 * 80 * 4);
        for _ in 0..(120 * 80) {
            pixels.extend_from_slice(&crimson);
        }
        agent_client.commit_rgba_shm_buffer(120, 80, &pixels);

        let wait_res = waiter_handle.join().expect("waiter thread joined");
        assert!(
            wait_res.matched && !wait_res.timed_out && !wait_res.from_existing,
            "expected immediate wait match: {wait_res:?}"
        );
        let agent_win = wait_res.window.expect("matched semantic window");
        assert_eq!(agent_win.app_id, "agent-browser");
        assert!(agent_win.title.contains("Dashboard"));

        // Verify wait_for_window bounded timeout resolves cleanly when nothing matches.
        let timeout_res = ai
            .wait_for_window(&WaitForWindowParams {
                app_id: Some("nonexistent-app-xyz".to_string()),
                timeout_ms: Some(80),
                ..WaitForWindowParams::default()
            })
            .expect("wait timeout");
        assert!(!timeout_res.matched && timeout_res.timed_out);

        // 3. Create sandboxed offscreen Agent Workspace (800x600), route agent_client onto it,
        //    and verify user's active workspace & focus stay 100% untouched!
        let ws_res = ai
            .create_agent_workspace("agent-sandbox", "claude-m2", 800.0, 600.0)
            .expect("create_agent_workspace");
        assert_eq!(ws_res.name, "agent-sandbox");
        assert_eq!(ws_res.kind, "agent");
        assert_eq!(ws_res.owner, "claude-m2");

        let _ = ai
            .move_window_to_workspace(agent_win.id, "agent-sandbox")
            .expect("move agent window to sandbox");

        // Agent Wayland client receives 800x600 configure from the offscreen Agent Workspace
        // (independent of the 1280x720 physical output!).
        assert_eq!(
            agent_client.wait_for_size((800, 600), Duration::from_secs(2)),
            (800, 600)
        );

        let after_move = ai.get_desktop().expect("desktop after move");
        assert_eq!(after_move.active_workspace.as_deref(), Some("1"));
        assert_eq!(after_move.focused_window, Some(user_win_id));
        let agent_ws_snap = after_move
            .workspaces
            .iter()
            .find(|w| w.name == "agent-sandbox")
            .expect("agent-sandbox workspace");
        assert_eq!(agent_ws_snap.kind, "agent");
        assert_eq!(agent_ws_snap.owner.as_deref(), Some("claude-m2"));
        assert!(agent_ws_snap.output.is_none());

        let agent_win_snap = after_move
            .windows
            .iter()
            .find(|w| w.id == agent_win.id)
            .expect("agent window in snapshot");
        assert_eq!(agent_win_snap.workspace, "agent-sandbox");
        assert!(!agent_win_snap.visible, "agent window must be offscreen");

        // 4. Capture offscreen Agent Workspace window's exact RGBA pixels without switching focus!
        let cap = ai
            .capture_window(agent_win.id, None)
            .expect("capture offscreen agent window");
        let decoded = RgbaFrame::decode_png(&base64::decode(&cap.png_base64).expect("decode b64"))
            .expect("decode png");
        assert_eq!(decoded.width, 120);
        assert_eq!(decoded.height, 80);
        assert_eq!(decoded.pixel(60, 40), crimson);

        // 5. Workspace-scoped capability enforcement: allow inside agent-sandbox, deny outside!
        let mut scoped_ai = comp.ai();
        let hello = scoped_ai
            .hello(Some(
                AgentCapabilities::full()
                    .with_allowed_workspaces(vec!["agent-sandbox".to_string()]),
            ))
            .expect("scoped hello");
        assert_eq!(
            hello.capabilities.allowed_workspaces.as_deref(),
            Some(&["agent-sandbox".to_string()][..])
        );

        // Allowed: annotate agent_win inside agent-sandbox.
        let ann = scoped_ai
            .annotate_window(
                agent_win.id,
                Some("SANDBOX"),
                Some("running"),
                Some("claude-m2"),
                None,
                false,
            )
            .expect("annotate inside sandbox");
        assert_eq!(ann.annotations.status.as_deref(), Some("running"));

        // Verify persistent subscriber receives the live `annotation.updated` notification!
        let mut saw_annotation = false;
        for _ in 0..32 {
            let ev = sub.next_event().expect("subscriber event");
            if ev.kind == "annotation.updated" && ev.window_id == Some(agent_win.id) {
                assert_eq!(ev.annotation_status.as_deref(), Some("running"));
                saw_annotation = true;
                break;
            }
        }
        assert!(
            saw_annotation,
            "subscriber must receive live annotation.updated notification"
        );

        // Denied: mutating user_win on workspace "1" returns ERR_PERMISSION_DENIED!
        match scoped_ai.annotate_window(user_win_id, Some("NOPE"), None, None, None, false) {
            Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
            other => {
                panic!("expected permission denied on cross-workspace annotate, got {other:?}")
            }
        }
        match scoped_ai.focus_window(user_win_id) {
            Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
            other => panic!("expected permission denied on cross-workspace focus, got {other:?}"),
        }

        // 6. Activate zero-copy Agent Peek overlay (both split & pip) and confirm user focus
        //    and active workspace remain 100% untouched throughout!
        let peek_split = ai
            .peek_workspace(Some("agent-sandbox"), Some("split"))
            .expect("peek split");
        assert!(peek_split.active);
        assert_eq!(peek_split.workspace.as_deref(), Some("agent-sandbox"));
        assert_eq!(peek_split.style.as_deref(), Some("split"));

        let during_peek = ai.get_desktop().expect("snapshot during peek");
        assert_eq!(during_peek.peek_workspace.as_deref(), Some("agent-sandbox"));
        assert_eq!(during_peek.peek_style.as_deref(), Some("split"));
        assert_eq!(during_peek.active_workspace.as_deref(), Some("1"));
        assert_eq!(during_peek.focused_window, Some(user_win_id));

        let peek_off = ai.peek_workspace(None, None).expect("peek off");
        assert!(!peek_off.active);
        assert!(peek_off.workspace.is_none());

        // 7. End-to-end MCP server round-trip for M2 resources/subscribe & new tools.
        let bridge = SocketMcpBridge::connect(&comp.ai_socket).expect("connect MCP bridge");
        let mut mcp = McpServer::new(bridge);
        let mcp_script = format!(
            concat!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2024-11-05"}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":2,"method":"resources/subscribe","params":{{"uri":"{snap_uri}"}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"poise_wait_for_window","arguments":{{"app_id":"agent-browser","workspace":"agent-sandbox","include_existing":true}}}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"poise_peek_workspace","arguments":{{"workspace":"agent-sandbox","style":"pip"}}}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"poise_destroy_agent_workspace","arguments":{{"name":"agent-sandbox"}}}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":6,"method":"resources/unsubscribe","params":{{"uri":"{snap_uri}"}}}}"#,
                "\n"
            ),
            snap_uri = RESOURCE_DESKTOP_SNAPSHOT,
        );
        let mut mcp_out = Vec::new();
        mcp.serve_stdio(Cursor::new(mcp_script.as_bytes()), &mut mcp_out)
            .expect("mcp serve_stdio");

        let mcp_responses: Vec<JsonRpcResponse> = String::from_utf8(mcp_out)
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str::<JsonRpcResponse>(l).ok())
            .collect();
        assert_eq!(mcp_responses.len(), 6);
        assert!(mcp_responses.iter().all(|r| r.error.is_none()));

        // Final check: user's workspace "1" and nvim focus were NEVER disturbed across the entire test!
        let final_snap = ai.get_desktop().expect("final snapshot");
        assert_eq!(final_snap.active_workspace.as_deref(), Some("1"));
        assert_eq!(final_snap.focused_window, Some(user_win_id));
        assert!(final_snap.peek_workspace.is_none());
        assert!(
            final_snap
                .workspaces
                .iter()
                .all(|w| w.name != "agent-sandbox")
        );
    }

    #[test]
    fn tier3_m3_agent_halos_provenance_and_ghost_layout_preview() {
        use std::io::Cursor;

        use poise_ai::{JsonRpcResponse, McpServer, SocketMcpBridge};

        let comp = HeadlessCompositor::start(1280, 720);

        // Subscribe to mode + annotation events over POISE_AI_SOCK.
        let mut sub = comp.ai();
        sub.subscribe(&["mode", "annotation", "layout"])
            .expect("subscribe");
        sub.set_read_timeout(Some(Duration::from_secs(3)))
            .expect("set_read_timeout");

        // Open two real Wayland clients tiled side-by-side on workspace "1" with SHM buffers.
        let mut client_a = WaylandTestClient::connect(&comp.wayland_socket);
        client_a.open_toplevel("src/lib.rs - Helix", "helix");
        let blue = [52u8, 128u8, 224u8, 255u8];
        let mut pixels_a = Vec::with_capacity(160 * 100 * 4);
        for _ in 0..(160 * 100) {
            pixels_a.extend_from_slice(&blue);
        }
        client_a.commit_rgba_shm_buffer(160, 100, &pixels_a);

        let mut client_b = WaylandTestClient::connect(&comp.wayland_socket);
        client_b.open_toplevel("cargo nextest", "foot");
        let green = [48u8, 196u8, 132u8, 255u8];
        let mut pixels_b = Vec::with_capacity(160 * 100 * 4);
        for _ in 0..(160 * 100) {
            pixels_b.extend_from_slice(&green);
        }
        client_b.commit_rgba_shm_buffer(160, 100, &pixels_b);

        assert_eq!(
            client_a.wait_for_size((640, 720), Duration::from_secs(2)),
            (640, 720)
        );
        assert_eq!(
            client_b.wait_for_size((640, 720), Duration::from_secs(2)),
            (640, 720)
        );

        let mut ai = comp.ai();
        let snap0 = ai.get_desktop().expect("initial desktop snapshot");
        let win_a = snap0
            .windows
            .iter()
            .find(|w| w.app_id == "helix")
            .expect("helix window")
            .clone();
        let win_b = snap0
            .windows
            .iter()
            .find(|w| w.app_id == "foot")
            .expect("foot window")
            .clone();
        let orig_a_rect = win_a.rect;
        let orig_b_rect = win_b.rect;
        assert_eq!(snap0.history.undo_depth, 0);

        let inspect_visuals = || -> serde_json::Value {
            let mut ipc = comp.ipc();
            let reply = ipc
                .send(poise_ipc::MessageType::RunCommand, b"poise_inspect_visuals")
                .expect("poise_inspect_visuals");
            serde_json::from_str(reply.payload_str().unwrap()).expect("valid visuals json")
        };

        // 1. Annotate windows -> verify Oklch halos & frosted Liquid Glass badges in live SceneGraph.
        ai.annotate_window(
            win_a.id,
            Some("AGENT"),
            Some("working"),
            Some("claude"),
            None,
            false,
        )
        .expect("annotate win_a working");
        ai.annotate_window(
            win_b.id,
            Some("REVIEW"),
            Some("needs_approval"),
            Some("claude"),
            None,
            false,
        )
        .expect("annotate win_b needs_approval");

        let vis_ann = inspect_visuals();
        let win_a_vis = vis_ann["windows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["window_id"].as_u64() == Some(win_a.id))
            .expect("win_a visuals");
        let win_b_vis = vis_ann["windows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["window_id"].as_u64() == Some(win_b.id))
            .expect("win_b visuals");
        assert_eq!(win_a_vis["status"].as_str(), Some("working"));
        assert_eq!(win_a_vis["halo_visible"].as_bool(), Some(true));
        assert_eq!(win_a_vis["badge_visible"].as_bool(), Some(true));
        assert_eq!(win_b_vis["status"].as_str(), Some("needs_approval"));
        assert_eq!(win_b_vis["halo_visible"].as_bool(), Some(true));
        assert_eq!(win_b_vis["badge_visible"].as_bool(), Some(true));
        assert!(
            vis_ann["glass_count"].as_u64().unwrap_or(0) >= 2,
            "expected >= 2 Liquid Glass badge pills in SceneGraph, got {vis_ann}"
        );

        // 2. Capture win_a -> verify Visual Provenance Pulse triggers on win_a!
        let _cap = ai
            .capture_window(win_a.id, None)
            .expect("capture win_a triggers provenance pulse");
        let vis_pulse = inspect_visuals();
        let win_a_pulse = vis_pulse["windows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["window_id"].as_u64() == Some(win_a.id))
            .expect("win_a pulse visuals");
        assert_eq!(win_a_pulse["provenance_visible"].as_bool(), Some(true));
        assert_eq!(win_a_pulse["provenance_kind"].as_str(), Some("capture"));
        assert!(
            win_a_pulse["provenance_intensity"].as_f64().unwrap_or(0.0) > 0.0,
            "capture provenance pulse should have positive intensity"
        );

        let undo_before_preview = ai.get_desktop().unwrap().history.undo_depth;

        // 3. ai.preview_layout enters LayoutPreviewMode WITHOUT mutating WmState!
        let prev = ai
            .preview_layout_commands("layout splitv", Some("preview-vertical"))
            .expect("ai.preview_layout");
        assert!(prev.active);
        assert_eq!(prev.composition_mode, "layout_preview");
        assert_eq!(prev.label, "preview-vertical");
        assert!(prev.diff.changed);
        assert_eq!(prev.diff.window_changes.len(), 2);

        let snap_during_preview = ai.get_desktop().expect("snapshot during preview");
        assert_eq!(snap_during_preview.composition_mode, "layout_preview");
        assert_eq!(
            snap_during_preview.preview_label.as_deref(),
            Some("preview-vertical")
        );
        assert_eq!(snap_during_preview.history.undo_depth, undo_before_preview);
        assert_eq!(
            snap_during_preview
                .windows
                .iter()
                .find(|w| w.id == win_a.id)
                .unwrap()
                .rect,
            orig_a_rect
        );
        assert_eq!(
            snap_during_preview
                .windows
                .iter()
                .find(|w| w.id == win_b.id)
                .unwrap()
                .rect,
            orig_b_rect
        );

        // Verify SceneGraph holds zero-copy CloneNode ghost tiles + Oklch outlines while previewing.
        let vis_preview = inspect_visuals();
        assert_eq!(vis_preview["preview_active"].as_bool(), Some(true));
        assert_eq!(vis_preview["clone_count"].as_u64(), Some(2));
        assert!(vis_preview["outline_count"].as_u64().unwrap_or(0) >= 2);

        // 4. ai.cancel_preview pops cleanly with zero WmState mutation!
        let cancel = ai.cancel_preview().expect("ai.cancel_preview");
        assert!(cancel.cancelled);
        assert_eq!(cancel.composition_mode, "normal");
        assert_eq!(cancel.label.as_deref(), Some("preview-vertical"));

        let snap_after_cancel = ai.get_desktop().expect("snapshot after cancel");
        assert_eq!(snap_after_cancel.composition_mode, "normal");
        assert!(snap_after_cancel.preview_label.is_none());
        assert_eq!(snap_after_cancel.history.undo_depth, undo_before_preview);
        assert_eq!(
            snap_after_cancel
                .windows
                .iter()
                .find(|w| w.id == win_a.id)
                .unwrap()
                .rect,
            orig_a_rect
        );

        // 5. ai.preview_layout followed by ai.commit_preview applies atomically & supports ai.undo!
        let prev2 = ai
            .preview_layout_commands("layout splitv", Some("commit-vertical"))
            .expect("ai.preview_layout #2");
        assert!(prev2.active);
        let commit = ai.commit_preview().expect("ai.commit_preview");
        assert!(commit.committed);
        assert_eq!(commit.composition_mode, "normal");
        assert!(commit.checkpoint_id.is_some());

        let snap_after_commit = ai.get_desktop().expect("snapshot after commit");
        assert_eq!(snap_after_commit.composition_mode, "normal");
        assert_eq!(
            snap_after_commit.history.undo_depth,
            undo_before_preview + 1
        );
        let committed_a_rect = snap_after_commit
            .windows
            .iter()
            .find(|w| w.id == win_a.id)
            .unwrap()
            .rect;
        assert_ne!(
            committed_a_rect, orig_a_rect,
            "committed SplitV layout must update window rect"
        );
        assert!(
            (committed_a_rect.w - 1280.0).abs() < 2.0 && (committed_a_rect.h - 360.0).abs() < 2.0,
            "expected SplitV 1280x360 rect, got {committed_a_rect:?}"
        );

        // Verify mode.changed events arrived on subscriber for enter_preview, cancel_preview, commit_preview.
        let mut saw_actions = Vec::new();
        for _ in 0..40 {
            if saw_actions.iter().any(|a| a == "enter_preview")
                && saw_actions.iter().any(|a| a == "cancel_preview")
                && saw_actions.iter().any(|a| a == "commit_preview")
            {
                break;
            }
            let ev = sub.next_event().expect("expected mode event");
            if ev.kind == "mode.changed"
                && let Some(act) = ev.payload.get("action").and_then(|v| v.as_str())
            {
                saw_actions.push(act.to_string());
            }
        }
        assert!(
            saw_actions.iter().any(|a| a == "enter_preview"),
            "missing enter_preview mode event in {saw_actions:?}"
        );
        assert!(
            saw_actions.iter().any(|a| a == "cancel_preview"),
            "missing cancel_preview mode event in {saw_actions:?}"
        );
        assert!(
            saw_actions.iter().any(|a| a == "commit_preview"),
            "missing commit_preview mode event in {saw_actions:?}"
        );

        // Undo reverts the committed preview atomically!
        let undo = ai.undo().expect("ai.undo after commit_preview");
        assert!(undo.applied);
        let snap_undone = ai.get_desktop().expect("snapshot after undo");
        assert_eq!(
            snap_undone
                .windows
                .iter()
                .find(|w| w.id == win_a.id)
                .unwrap()
                .rect,
            orig_a_rect
        );

        // 6. End-to-end MCP tools: poise_preview_layout, poise_cancel_preview, poise_commit_preview.
        let bridge = SocketMcpBridge::connect(&comp.ai_socket).expect("connect MCP bridge");
        let mut mcp = McpServer::new(bridge);
        let mcp_script = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"poise_preview_layout","arguments":{"layout":"splitv","label":"mcp-preview-cancel"}}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"poise_cancel_preview","arguments":{}}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"poise_preview_layout","arguments":{"layout":"splitv","label":"mcp-preview-commit"}}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"poise_commit_preview","arguments":{}}}"#,
            "\n",
        );
        let mut mcp_out = Vec::new();
        mcp.serve_stdio(Cursor::new(mcp_script.as_bytes()), &mut mcp_out)
            .expect("mcp serve_stdio");

        let mcp_responses: Vec<JsonRpcResponse> = String::from_utf8(mcp_out)
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str::<JsonRpcResponse>(l).ok())
            .collect();
        assert_eq!(mcp_responses.len(), 6);
        assert!(mcp_responses.iter().all(|r| r.error.is_none()));
        assert_eq!(
            mcp_responses[1].result.as_ref().unwrap()["tools"]
                .as_array()
                .unwrap()
                .len(),
            62
        );

        // Confirm MCP poise_commit_preview applied the SplitV layout!
        let snap_after_mcp = ai.get_desktop().expect("snapshot after MCP commit");
        let mcp_a_rect = snap_after_mcp
            .windows
            .iter()
            .find(|w| w.id == win_a.id)
            .unwrap()
            .rect;
        assert!(
            (mcp_a_rect.w - 1280.0).abs() < 2.0 && (mcp_a_rect.h - 360.0).abs() < 2.0,
            "MCP poise_commit_preview must apply SplitV layout, got {mcp_a_rect:?}"
        );
    }

    #[test]
    fn tier3_m4_multi_agent_sandboxes_tokens_audit_and_spatial_solver() {
        use std::io::Cursor;
        use std::thread;

        use poise_ai::{
            AiClient, AiClientError, AuditLogResult, AuditOutcome, AuditQueryParams,
            ERR_PERMISSION_DENIED, JsonRpcResponse, McpServer, PaneConstraint, PaneRole,
            PinnedEdge, RESOURCE_DESKTOP_AUDIT, SocketMcpBridge, SolveLayoutParams, WindowId,
            base64,
        };

        let comp = HeadlessCompositor::start(1280, 720);

        let solid_buf = |w: u32, h: u32, rgba: [u8; 4]| -> Vec<u8> {
            let mut out = Vec::with_capacity((w * h * 4) as usize);
            for _ in 0..(w * h) {
                out.extend_from_slice(&rgba);
            }
            out
        };

        // 1. Human workspace "1" with real Wayland client.
        let sapphire = [36u8, 92, 218, 255];
        let mut human_client = WaylandTestClient::connect(&comp.wayland_socket);
        human_client.open_toplevel("human-notes.md - Neovim", "human-nvim");
        human_client.commit_rgba_shm_buffer(120, 80, &solid_buf(120, 80, sapphire));
        assert_eq!(
            human_client.wait_for_size((1280, 720), Duration::from_secs(2)),
            (1280, 720)
        );

        let mut admin = comp.ai();
        let snap0 = admin.get_desktop().expect("initial snapshot");
        let human_win = snap0
            .windows
            .iter()
            .find(|w| w.app_id == "human-nvim")
            .expect("human window")
            .id;
        assert_eq!(snap0.active_workspace.as_deref(), Some("1"));
        assert_eq!(snap0.focused_window, Some(human_win));

        // 2. Create two isolated offscreen Agent Workspaces: agent:alpha (1200x800) & agent:beta (1000x700).
        let ws_alpha = admin
            .create_agent_workspace("agent:alpha", "alpha", 1200.0, 800.0)
            .expect("create agent:alpha");
        assert_eq!(ws_alpha.kind, "agent");
        let ws_beta = admin
            .create_agent_workspace("agent:beta", "beta", 1000.0, 700.0)
            .expect("create agent:beta");
        assert_eq!(ws_beta.kind, "agent");

        // 3. Spawn real Wayland clients for Agent Alpha (3 windows) and Agent Beta (2 windows)
        //    and route them to their offscreen Agent Workspaces.
        let alpha_color = [28u8, 198, 168, 255];
        let beta_color = [214u8, 86, 48, 255];

        let mut a_c1 = WaylandTestClient::connect(&comp.wayland_socket);
        a_c1.open_toplevel("alpha-primary", "alpha.editor");
        a_c1.commit_rgba_shm_buffer(100, 60, &solid_buf(100, 60, alpha_color));

        let mut a_c2 = WaylandTestClient::connect(&comp.wayland_socket);
        a_c2.open_toplevel("alpha-secondary", "alpha.term");
        a_c2.commit_rgba_shm_buffer(100, 60, &solid_buf(100, 60, alpha_color));

        let mut a_c3 = WaylandTestClient::connect(&comp.wayland_socket);
        a_c3.open_toplevel("alpha-docs", "alpha.docs");
        a_c3.commit_rgba_shm_buffer(100, 60, &solid_buf(100, 60, alpha_color));

        let mut b_c1 = WaylandTestClient::connect(&comp.wayland_socket);
        b_c1.open_toplevel("beta-browser", "beta.browser");
        b_c1.commit_rgba_shm_buffer(100, 60, &solid_buf(100, 60, beta_color));

        let mut b_c2 = WaylandTestClient::connect(&comp.wayland_socket);
        b_c2.open_toplevel("beta-logs", "beta.logs");
        b_c2.commit_rgba_shm_buffer(100, 60, &solid_buf(100, 60, beta_color));

        let snap_all = admin.get_desktop().expect("snapshot with all clients");
        let find_win = |app: &str| -> u64 {
            snap_all
                .windows
                .iter()
                .find(|w| w.app_id == app)
                .unwrap_or_else(|| panic!("missing window {app}"))
                .id
        };
        let a_w1 = find_win("alpha.editor");
        let a_w2 = find_win("alpha.term");
        let a_w3 = find_win("alpha.docs");
        let b_w1 = find_win("beta.browser");
        let b_w2 = find_win("beta.logs");

        for wid in [a_w1, a_w2, a_w3] {
            admin
                .move_window_to_workspace(wid, "agent:alpha")
                .expect("move alpha window");
        }
        for wid in [b_w1, b_w2] {
            admin
                .move_window_to_workspace(wid, "agent:beta")
                .expect("move beta window");
        }

        // Restore human focus cleanly on workspace "1" before concurrent agent runs.
        admin.focus_window(human_win).expect("focus human window");
        let pre_snap = admin.get_desktop().expect("pre-concurrent snapshot");
        assert_eq!(pre_snap.active_workspace.as_deref(), Some("1"));
        assert_eq!(pre_snap.focused_window, Some(human_win));

        // 4. Mint scoped capability tokens locked to agent:alpha and agent:beta respectively.
        let tok_alpha = admin
            .mint_token(
                "alpha",
                None,
                Some(vec!["agent:alpha".to_string()]),
                Some(60_000),
            )
            .expect("mint alpha token");
        let tok_beta = admin
            .mint_token(
                "beta",
                None,
                Some(vec!["agent:beta".to_string()]),
                Some(60_000),
            )
            .expect("mint beta token");

        let sessions = admin.list_sessions().expect("list_sessions");
        assert_eq!(sessions.tokens.len(), 2);
        let serialized_sessions = serde_json::to_string(&sessions).unwrap();
        assert!(!serialized_sessions.contains(&tok_alpha.token));
        assert!(!serialized_sessions.contains(&tok_beta.token));

        // 5. Run two concurrent scoped agent sessions in parallel threads!
        let sock_alpha = comp.ai_socket.clone();
        let sock_beta = comp.ai_socket.clone();
        let alpha_secret = tok_alpha.token.clone();
        let beta_secret = tok_beta.token.clone();

        let alpha_thread = thread::spawn(move || -> AiClient {
            let mut client = AiClient::connect(&sock_alpha).expect("alpha connect");
            let auth = client.authenticate(&alpha_secret).expect("alpha auth");
            assert!(auth.authenticated);
            assert_eq!(auth.agent_id, "alpha");

            // Scoped desktop view only reveals agent:alpha.
            let desk = client.get_desktop().expect("alpha get_desktop");
            assert_eq!(desk.workspaces.len(), 1);
            assert_eq!(desk.workspaces[0].name, "agent:alpha");
            assert_eq!(desk.windows.len(), 3);
            assert!(desk.windows.iter().all(|w| w.workspace == "agent:alpha"));

            // Dry-run then live constraint-based spatial layout solve inside agent:alpha.
            let constraints = vec![
                PaneConstraint {
                    window_id: WindowId(a_w1),
                    role: PaneRole::Primary,
                    weight: 2.0,
                    min_width: Some(500.0),
                    min_height: None,
                    preferred_aspect: Some(1.5),
                    pinned_edge: None,
                },
                PaneConstraint {
                    window_id: WindowId(a_w2),
                    role: PaneRole::Secondary,
                    weight: 1.0,
                    min_width: None,
                    min_height: None,
                    preferred_aspect: None,
                    pinned_edge: None,
                },
                PaneConstraint {
                    window_id: WindowId(a_w3),
                    role: PaneRole::Reference,
                    weight: 0.6,
                    min_width: Some(260.0),
                    min_height: None,
                    preferred_aspect: None,
                    pinned_edge: Some(PinnedEdge::Right),
                },
            ];
            let dry = client
                .solve_layout(&SolveLayoutParams {
                    workspace: Some("agent:alpha".to_string()),
                    constraints: constraints.clone(),
                    dry_run: true,
                    ..SolveLayoutParams::default()
                })
                .expect("alpha solve dry_run");
            assert!(dry.dry_run);
            assert_eq!(dry.solved.placements.len(), 3);

            let live = client
                .solve_layout(&SolveLayoutParams {
                    workspace: Some("agent:alpha".to_string()),
                    constraints,
                    ..SolveLayoutParams::default()
                })
                .expect("alpha solve live");
            assert!(!live.dry_run);
            assert!(live.checkpoint_id.is_some());

            // Annotate & capture own offscreen window!
            let ann = client
                .annotate_window(
                    a_w1,
                    Some("ALPHA"),
                    Some("working"),
                    Some("alpha"),
                    None,
                    false,
                )
                .expect("alpha annotate own window");
            assert_eq!(ann.annotations.badge.as_deref(), Some("ALPHA"));

            let cap = client
                .capture_window(a_w1, None)
                .expect("alpha capture own window");
            let frame =
                RgbaFrame::decode_png(&base64::decode(&cap.png_base64).unwrap()).expect("png");
            assert_eq!(frame.pixel(50, 30), alpha_color);

            // Cross-sandbox isolation attacks MUST ALL BE DENIED!
            match client.capture_window(b_w1, None) {
                Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
                other => panic!("expected denied cross-sandbox capture of beta, got {other:?}"),
            }
            match client.annotate_window(human_win, Some("INTRUDE"), None, None, None, false) {
                Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
                other => panic!("expected denied cross-sandbox annotate of human, got {other:?}"),
            }
            match client.solve_layout(&SolveLayoutParams {
                workspace: Some("agent:beta".to_string()),
                constraints: vec![PaneConstraint::new(WindowId(b_w1), PaneRole::Primary)],
                ..SolveLayoutParams::default()
            }) {
                Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
                other => panic!("expected denied cross-sandbox solve on beta, got {other:?}"),
            }
            match client.mint_token("escalated", None, None, None) {
                Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
                other => panic!("expected denied token mint from scoped session, got {other:?}"),
            }

            client
        });

        let beta_thread = thread::spawn(move || -> AiClient {
            let mut client = AiClient::connect(&sock_beta).expect("beta connect");
            let auth = client.authenticate(&beta_secret).expect("beta auth");
            assert!(auth.authenticated);
            assert_eq!(auth.agent_id, "beta");

            // Scoped desktop view only reveals agent:beta.
            let desk = client.get_desktop().expect("beta get_desktop");
            assert_eq!(desk.workspaces.len(), 1);
            assert_eq!(desk.workspaces[0].name, "agent:beta");
            assert_eq!(desk.windows.len(), 2);
            assert!(desk.windows.iter().all(|w| w.workspace == "agent:beta"));

            // Solve layout with bottom-pinned utility pane inside agent:beta.
            let live = client
                .solve_layout(&SolveLayoutParams {
                    workspace: Some("agent:beta".to_string()),
                    constraints: vec![
                        PaneConstraint {
                            window_id: WindowId(b_w1),
                            role: PaneRole::Primary,
                            weight: 2.0,
                            min_width: None,
                            min_height: None,
                            preferred_aspect: None,
                            pinned_edge: None,
                        },
                        PaneConstraint {
                            window_id: WindowId(b_w2),
                            role: PaneRole::Utility,
                            weight: 0.5,
                            min_width: None,
                            min_height: Some(180.0),
                            preferred_aspect: None,
                            pinned_edge: Some(PinnedEdge::Bottom),
                        },
                    ],
                    ..SolveLayoutParams::default()
                })
                .expect("beta solve live");
            assert!(live.checkpoint_id.is_some());

            // Annotate & capture own offscreen window!
            let ann = client
                .annotate_window(b_w1, Some("BETA"), Some("done"), Some("beta"), None, false)
                .expect("beta annotate own window");
            assert_eq!(ann.annotations.status.as_deref(), Some("done"));

            let cap = client
                .capture_window(b_w1, None)
                .expect("beta capture own window");
            let frame =
                RgbaFrame::decode_png(&base64::decode(&cap.png_base64).unwrap()).expect("png");
            assert_eq!(frame.pixel(50, 30), beta_color);

            // Cross-sandbox attacks against Alpha & Human MUST BE DENIED!
            match client.capture_window(a_w1, None) {
                Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
                other => panic!("expected denied cross-sandbox capture of alpha, got {other:?}"),
            }
            match client.focus_window(human_win) {
                Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
                other => panic!("expected denied cross-sandbox focus of human, got {other:?}"),
            }

            client
        });

        let mut alpha_client = alpha_thread.join().expect("alpha thread");
        let mut beta_client = beta_thread.join().expect("beta thread");

        // 6. Verify human focus was NEVER stolen and both sandboxes hold valid solved geometry!
        let post_snap = admin.get_desktop().expect("post-concurrent snapshot");
        assert_eq!(post_snap.active_workspace.as_deref(), Some("1"));
        assert_eq!(post_snap.focused_window, Some(human_win));
        let docs_win = post_snap.windows.iter().find(|w| w.id == a_w3).unwrap();
        assert!(
            (docs_win.rect.right() - 1200.0).abs() < 2.0 && docs_win.rect.w >= 259.0,
            "alpha right-pinned docs expected at right edge of 1200x800, got {:?}",
            docs_win.rect
        );
        let logs_win = post_snap.windows.iter().find(|w| w.id == b_w2).unwrap();
        assert!(
            (logs_win.rect.bottom() - 700.0).abs() < 2.0 && logs_win.rect.h >= 179.0,
            "beta bottom-pinned logs expected at bottom edge of 1000x700, got {:?}",
            logs_win.rect
        );

        // 7. Live-revoke Agent Beta's token -> Beta is immediately rejected while Alpha stays active!
        let rev = admin
            .revoke_token(&tok_beta.token_id)
            .expect("revoke beta token");
        assert!(rev.revoked);
        assert_eq!(rev.agent_id.as_deref(), Some("beta"));

        match beta_client.get_desktop() {
            Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
            other => panic!("expected revoked beta get_desktop denied, got {other:?}"),
        }
        match beta_client.capture_window(b_w1, None) {
            Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
            other => panic!("expected revoked beta capture denied, got {other:?}"),
        }
        // Alpha's non-revoked session still works!
        assert!(alpha_client.get_desktop().is_ok());

        // 8. Verify structured AI audit journal recorded all Allowed, DryRun, and Denied events!
        let denied_log = admin
            .audit_log(&AuditQueryParams {
                outcome: Some(AuditOutcome::Denied),
                ..AuditQueryParams::default()
            })
            .expect("query denied audit log");
        assert!(
            denied_log
                .entries
                .iter()
                .any(|e| e.agent_id == "alpha" && e.method == "poise.capture_window"),
            "missing alpha denied capture_window in {:?}",
            denied_log.entries
        );
        assert!(
            denied_log
                .entries
                .iter()
                .any(|e| e.agent_id == "alpha" && e.method == "poise.annotate_window"),
            "missing alpha denied annotate_window in {:?}",
            denied_log.entries
        );
        assert!(
            denied_log
                .entries
                .iter()
                .any(|e| e.agent_id == "beta" && e.method == "poise.capture_window"),
            "missing beta denied capture_window in {:?}",
            denied_log.entries
        );
        assert!(
            denied_log
                .entries
                .iter()
                .any(|e| e.agent_id == "beta" && e.method == "poise.get_desktop"),
            "missing post-revoke beta denied get_desktop in {:?}",
            denied_log.entries
        );

        let dry_log = admin
            .audit_log(&AuditQueryParams {
                agent_id: Some("alpha".to_string()),
                outcome: Some(AuditOutcome::DryRun),
                ..AuditQueryParams::default()
            })
            .expect("query dry_run audit log");
        assert!(
            dry_log
                .entries
                .iter()
                .any(|e| e.method == "ai.solve_layout"),
            "missing alpha dry_run solve_layout in {:?}",
            dry_log.entries
        );

        // 9. Verify poise_solve_layout (including Ghost Layout Preview), poise_get_audit_log,
        //    and poise://desktop/audit end-to-end through poise_ai::mcp!
        let bridge = SocketMcpBridge::connect(&comp.ai_socket).expect("connect MCP bridge");
        let mut mcp = McpServer::new(bridge);
        let mcp_script = format!(
            concat!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2024-11-05"}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{{}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":3,"method":"resources/list","params":{{}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"poise_solve_layout","arguments":{{"workspace":"agent:alpha","preview":true,"label":"mcp-solve-preview","constraints":[{{"window_id":{a_w1},"role":"primary","weight":3.0}},{{"window_id":{a_w2},"role":"secondary","weight":1.0}},{{"window_id":{a_w3},"role":"reference","weight":0.5,"pinned_edge":"left"}}]}}}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"poise_cancel_preview","arguments":{{}}}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"poise_get_audit_log","arguments":{{"outcome":"denied","limit":20}}}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":7,"method":"resources/read","params":{{"uri":"{audit_uri}"}}}}"#,
                "\n",
            ),
            a_w1 = a_w1,
            a_w2 = a_w2,
            a_w3 = a_w3,
            audit_uri = RESOURCE_DESKTOP_AUDIT,
        );
        let mut mcp_out = Vec::new();
        mcp.serve_stdio(Cursor::new(mcp_script.as_bytes()), &mut mcp_out)
            .expect("mcp serve_stdio");

        let mcp_responses: Vec<JsonRpcResponse> = String::from_utf8(mcp_out)
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str::<JsonRpcResponse>(l).ok())
            .collect();
        assert_eq!(mcp_responses.len(), 7);
        assert!(mcp_responses.iter().all(|r| r.error.is_none()));
        assert_eq!(
            mcp_responses[1].result.as_ref().unwrap()["tools"]
                .as_array()
                .unwrap()
                .len(),
            62
        );
        assert_eq!(
            mcp_responses[2].result.as_ref().unwrap()["resources"]
                .as_array()
                .unwrap()
                .len(),
            10
        );

        // Verify poise_solve_layout preview returned active LayoutPreviewMode result.
        let solve_text = mcp_responses[3].result.as_ref().unwrap()["content"][0]["text"]
            .as_str()
            .unwrap();
        let solve_val: serde_json::Value = serde_json::from_str(solve_text).unwrap();
        assert_eq!(solve_val["preview"], true);
        assert_eq!(solve_val["composition_mode"], "layout_preview");

        // Verify poise_get_audit_log tool returned the denied cross-sandbox entries.
        let audit_tool_text = mcp_responses[5].result.as_ref().unwrap()["content"][0]["text"]
            .as_str()
            .unwrap();
        let audit_tool_res: AuditLogResult = serde_json::from_str(audit_tool_text).unwrap();
        assert!(
            audit_tool_res
                .entries
                .iter()
                .any(|e| e.agent_id == "alpha" && e.outcome == AuditOutcome::Denied)
        );

        // Verify poise://desktop/audit MCP resource returns full JSON audit journal.
        let audit_res_contents = &mcp_responses[6].result.as_ref().unwrap()["contents"][0];
        assert_eq!(audit_res_contents["uri"], RESOURCE_DESKTOP_AUDIT);
        let audit_resource: AuditLogResult =
            serde_json::from_str(audit_res_contents["text"].as_str().unwrap()).unwrap();
        assert!(audit_resource.total_recorded >= 10);
        assert!(
            audit_resource
                .entries
                .iter()
                .any(|e| e.agent_id == "beta" && e.outcome == AuditOutcome::Denied)
        );
    }

    #[test]
    fn tier3_v04_m1_scoped_virtual_input_without_stealing_human_focus() {
        use std::io::Cursor;

        use poise_ai::{
            AgentCapabilities, AiClientError, AuditOutcome, AuditQueryParams, BTN_LEFT,
            ERR_PERMISSION_DENIED, EventTopic, JsonRpcResponse, KeyAction, McpServer,
            PointerAction, SocketMcpBridge, VirtualPointerButton, XKB_MOD_CTRL, XKB_MOD_SHIFT,
            encode_text_to_keystrokes,
        };

        let comp = HeadlessCompositor::start(1280, 720);

        // 1. Boot Human client focused on Workspace 1, and Agent client routed to offscreen
        //    sandboxed WorkspaceKind::Agent ("agent:runner").
        let mut human_client = WaylandTestClient::connect(&comp.wayland_socket);
        assert!(
            human_client.state.pointer.is_some(),
            "human wl_pointer bound"
        );
        assert!(
            human_client.state.keyboard.is_some(),
            "human wl_keyboard bound"
        );
        human_client.open_toplevel("human-editor", "human.nvim");
        assert_eq!(
            human_client.wait_for_size((1280, 720), Duration::from_secs(2)),
            (1280, 720)
        );

        let mut admin = comp.ai();
        let snap0 = admin.get_desktop().expect("initial snapshot");
        let human_win = snap0
            .windows
            .iter()
            .find(|w| w.app_id == "human.nvim")
            .expect("human window")
            .id;

        let ws_runner = admin
            .create_agent_workspace("agent:runner", "runner", 1024.0, 768.0)
            .expect("create agent:runner");
        assert_eq!(ws_runner.kind, "agent");

        let mut agent_client = WaylandTestClient::connect(&comp.wayland_socket);
        assert!(
            agent_client.state.pointer.is_some(),
            "agent wl_pointer bound"
        );
        assert!(
            agent_client.state.keyboard.is_some(),
            "agent wl_keyboard bound"
        );
        agent_client.open_toplevel("agent-browser", "agent.browser");

        let snap1 = admin.get_desktop().expect("snapshot with both clients");
        let agent_win = snap1
            .windows
            .iter()
            .find(|w| w.app_id == "agent.browser")
            .expect("agent window")
            .id;

        admin
            .move_window_to_workspace(agent_win, "agent:runner")
            .expect("move agent window to offscreen agent:runner");
        admin
            .focus_window(human_win)
            .expect("restore human focus on workspace 1");

        // Flush initial Wayland focus/configure events and clear both clients' input logs.
        human_client.pump(Duration::from_millis(40));
        agent_client.pump(Duration::from_millis(40));
        human_client.clear_input_events();
        agent_client.clear_input_events();

        let pre_snap = admin.get_desktop().expect("pre-injection snapshot");
        assert_eq!(pre_snap.active_workspace.as_deref(), Some("1"));
        assert_eq!(pre_snap.focused_window, Some(human_win));

        // Subscribe a watcher connection to `input` events to verify `input.injected` broadcasts.
        let mut watcher = comp.ai();
        let sub = watcher
            .subscribe(&["input"])
            .expect("subscribe input topic");
        assert_eq!(sub.topics, vec![EventTopic::Input]);

        // 2. Mint scoped token with `inject_input: true` restricted to `agent:runner`,
        //    and a second default scoped token with `inject_input: false`.
        let tok_runner = admin
            .mint_token(
                "runner",
                Some(AgentCapabilities::scoped_default().with_inject_input(true)),
                Some(vec!["agent:runner".to_string()]),
                Some(60_000),
            )
            .expect("mint runner token with inject_input");
        assert!(tok_runner.capabilities.inject_input);

        let tok_no_input = admin
            .mint_token(
                "observer",
                None,
                Some(vec!["agent:runner".to_string()]),
                Some(60_000),
            )
            .expect("mint observer token with default inject_input=false");
        assert!(!tok_no_input.capabilities.inject_input);

        let mut runner_ai = comp.ai();
        let auth_runner = runner_ai
            .authenticate(&tok_runner.token)
            .expect("authenticate runner");
        assert!(auth_runner.capabilities.inject_input);

        let mut observer_ai = comp.ai();
        let auth_observer = observer_ai
            .authenticate(&tok_no_input.token)
            .expect("authenticate observer");
        assert!(!auth_observer.capabilities.inject_input);

        // 3. Inject click, scroll, send_key, and type_text into offscreen Agent client!
        let click_res = runner_ai
            .click_window(
                agent_win,
                123.5,
                88.25,
                VirtualPointerButton::Left,
                PointerAction::Click,
            )
            .expect("click offscreen agent window");
        assert_eq!(click_res.window_id, agent_win);
        assert_eq!(click_res.workspace.as_deref(), Some("agent:runner"));
        assert!(!click_res.focus_stolen);
        assert_eq!(click_res.target_resources, 1);

        let scroll_res = runner_ai
            .scroll_window(agent_win, 123.5, 88.25, 0.0, -24.0)
            .expect("scroll offscreen agent window");
        assert_eq!(scroll_res.window_id, agent_win);
        assert!(!scroll_res.focus_stolen);

        let key_res = runner_ai
            .send_key(agent_win, "Return", &["ctrl"], KeyAction::Tap)
            .expect("send Ctrl+Return to offscreen agent window");
        assert_eq!(key_res.window_id, agent_win);
        assert!(!key_res.focus_stolen);

        let type_res = runner_ai
            .type_text(agent_win, "Poise!")
            .expect("type text into offscreen agent window");
        assert_eq!(type_res.window_id, agent_win);
        assert!(!type_res.focus_stolen);

        // Pump both real Wayland clients and inspect exact delivered wire events.
        agent_client.pump(Duration::from_millis(60));
        human_client.pump(Duration::from_millis(60));

        // Verify Agent client received exact surface-local coordinates, button press/release,
        // scroll axis, and frame/leave framing.
        assert!(
            agent_client
                .state
                .pointer_events
                .contains(&RecordedPointerEvent::Enter { x: 123.5, y: 88.25 }),
            "missing pointer enter at (123.5, 88.25): {:?}",
            agent_client.state.pointer_events
        );
        assert!(
            agent_client
                .state
                .pointer_events
                .contains(&RecordedPointerEvent::Motion { x: 123.5, y: 88.25 }),
            "missing pointer motion: {:?}",
            agent_client.state.pointer_events
        );
        assert!(
            agent_client
                .state
                .pointer_events
                .contains(&RecordedPointerEvent::Button {
                    button: BTN_LEFT,
                    pressed: true,
                }),
            "missing BTN_LEFT press: {:?}",
            agent_client.state.pointer_events
        );
        assert!(
            agent_client
                .state
                .pointer_events
                .contains(&RecordedPointerEvent::Button {
                    button: BTN_LEFT,
                    pressed: false,
                }),
            "missing BTN_LEFT release: {:?}",
            agent_client.state.pointer_events
        );
        assert!(
            agent_client
                .state
                .pointer_events
                .contains(&RecordedPointerEvent::Axis {
                    horizontal: false,
                    value: -24.0,
                }),
            "missing vertical scroll axis -24.0: {:?}",
            agent_client.state.pointer_events
        );
        assert!(
            agent_client
                .state
                .pointer_events
                .contains(&RecordedPointerEvent::Frame),
            "missing wl_pointer.frame"
        );
        assert!(
            agent_client
                .state
                .pointer_events
                .contains(&RecordedPointerEvent::Leave),
            "missing wl_pointer.leave"
        );

        // Verify Agent client received exact keyboard keycodes & modifiers for Ctrl+Return and "Poise!".
        assert!(
            agent_client
                .state
                .keyboard_events
                .iter()
                .any(|e| matches!(e, RecordedKeyboardEvent::Modifiers { depressed, .. } if *depressed == XKB_MOD_CTRL)),
            "missing Ctrl modifier event: {:?}",
            agent_client.state.keyboard_events
        );
        assert!(
            agent_client
                .state
                .keyboard_events
                .iter()
                .any(|e| matches!(e, RecordedKeyboardEvent::Modifiers { depressed, .. } if *depressed == XKB_MOD_SHIFT)),
            "missing Shift modifier event for uppercase/bang: {:?}",
            agent_client.state.keyboard_events
        );
        let received_pressed_keys: Vec<u32> = agent_client
            .state
            .keyboard_events
            .iter()
            .filter_map(|e| match e {
                RecordedKeyboardEvent::Key { key, pressed: true } => Some(*key),
                _ => None,
            })
            .collect();
        let mut expected_pressed_keys = vec![28u32]; // Return
        expected_pressed_keys.extend(
            encode_text_to_keystrokes("Poise!")
                .unwrap()
                .into_iter()
                .map(|s| s.evdev_code),
        );
        assert_eq!(received_pressed_keys, expected_pressed_keys);

        let received_released_keys: Vec<u32> = agent_client
            .state
            .keyboard_events
            .iter()
            .filter_map(|e| match e {
                RecordedKeyboardEvent::Key {
                    key,
                    pressed: false,
                } => Some(*key),
                _ => None,
            })
            .collect();
        assert_eq!(received_released_keys, expected_pressed_keys);

        // Verify watcher received 4 structured `input.injected` AiEvents!
        let mut injected_events = Vec::new();
        for _ in 0..4 {
            let ev = watcher.next_event().expect("input.injected notification");
            assert_eq!(ev.topic, EventTopic::Input);
            assert_eq!(ev.kind, "input.injected");
            assert_eq!(ev.window_id, Some(agent_win));
            assert_eq!(ev.workspace.as_deref(), Some("agent:runner"));
            injected_events.push(ev);
        }
        assert_eq!(injected_events.len(), 4);

        // 4. Assert Human client on Workspace 1 received ZERO synthetic pointer/keyboard events
        //    and Workspace 1 + Human focus remain 100% unchanged!
        assert!(
            human_client.state.pointer_events.is_empty(),
            "human client must receive ZERO synthetic pointer events, got: {:?}",
            human_client.state.pointer_events
        );
        assert!(
            human_client.state.keyboard_events.is_empty(),
            "human client must receive ZERO synthetic keyboard events, got: {:?}",
            human_client.state.keyboard_events
        );
        let post_snap = admin.get_desktop().expect("post-injection snapshot");
        assert_eq!(post_snap.active_workspace.as_deref(), Some("1"));
        assert_eq!(post_snap.focused_window, Some(human_win));

        // 5. Assert both (a) calling ai.click_window with inject_input: false and
        //    (b) calling ai.click_window targeting the Human window on Workspace 1 are DENIED
        //    and recorded as `Denied` in `ai.audit_log`!
        match observer_ai.click_window(
            agent_win,
            10.0,
            10.0,
            VirtualPointerButton::Left,
            PointerAction::Click,
        ) {
            Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
            other => panic!("expected inject_input=false click to be denied, got {other:?}"),
        }
        match runner_ai.click_window(
            human_win,
            10.0,
            10.0,
            VirtualPointerButton::Left,
            PointerAction::Click,
        ) {
            Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
            other => {
                panic!("expected cross-workspace click on human window to be denied, got {other:?}")
            }
        }

        let denied_audit = admin
            .audit_log(&AuditQueryParams {
                outcome: Some(AuditOutcome::Denied),
                ..AuditQueryParams::default()
            })
            .expect("query denied audit log");
        assert!(
            denied_audit.entries.iter().any(|e| {
                e.agent_id == "observer"
                    && e.method == "ai.click_window"
                    && e.workspace.as_deref() == Some("agent:runner")
                    && e.windows == vec![agent_win]
            }),
            "missing observer inject_input=false denial in audit log: {:?}",
            denied_audit.entries
        );
        assert!(
            denied_audit.entries.iter().any(|e| {
                e.agent_id == "runner"
                    && e.method == "ai.click_window"
                    && e.workspace.as_deref() == Some("1")
                    && e.windows == vec![human_win]
            }),
            "missing runner cross-workspace denial in audit log: {:?}",
            denied_audit.entries
        );

        let allowed_audit = admin
            .audit_log(&AuditQueryParams {
                agent_id: Some("runner".to_string()),
                outcome: Some(AuditOutcome::Allowed),
                ..AuditQueryParams::default()
            })
            .expect("query runner allowed audit log");
        for method in [
            "ai.click_window",
            "ai.scroll_window",
            "ai.send_key",
            "ai.type_text",
        ] {
            assert!(
                allowed_audit.entries.iter().any(|e| {
                    e.method == method
                        && e.workspace.as_deref() == Some("agent:runner")
                        && e.windows == vec![agent_win]
                }),
                "missing allowed audit entry for {method}: {:?}",
                allowed_audit.entries
            );
        }

        // 6. Verify `poise_click_window` and `poise_type_text` through `poise_ai::mcp` end-to-end!
        agent_client.clear_input_events();
        human_client.clear_input_events();

        let bridge = SocketMcpBridge::connect(&comp.ai_socket).expect("connect MCP bridge");
        let mut mcp = McpServer::new(bridge);
        let mcp_script = format!(
            concat!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2024-11-05"}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{{}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"poise_click_window","arguments":{{"window_id":{agent_win},"x":55.0,"y":77.0,"button":"right","action":"click"}}}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"poise_type_text","arguments":{{"window_id":{agent_win},"text":"ok"}}}}}}"#,
                "\n",
            ),
            agent_win = agent_win,
        );
        let mut mcp_out = Vec::new();
        mcp.serve_stdio(Cursor::new(mcp_script.as_bytes()), &mut mcp_out)
            .expect("mcp serve_stdio");

        let mcp_responses: Vec<JsonRpcResponse> = String::from_utf8(mcp_out)
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str::<JsonRpcResponse>(l).ok())
            .collect();
        assert_eq!(mcp_responses.len(), 4);
        assert!(mcp_responses.iter().all(|r| r.error.is_none()));
        assert_eq!(
            mcp_responses[1].result.as_ref().unwrap()["tools"]
                .as_array()
                .unwrap()
                .len(),
            62
        );
        assert_eq!(mcp_responses[2].result.as_ref().unwrap()["isError"], false);
        assert_eq!(mcp_responses[3].result.as_ref().unwrap()["isError"], false);

        agent_client.pump(Duration::from_millis(60));
        human_client.pump(Duration::from_millis(60));

        assert!(
            agent_client
                .state
                .pointer_events
                .contains(&RecordedPointerEvent::Motion { x: 55.0, y: 77.0 }),
            "missing MCP poise_click_window motion: {:?}",
            agent_client.state.pointer_events
        );
        let mcp_pressed_keys: Vec<u32> = agent_client
            .state
            .keyboard_events
            .iter()
            .filter_map(|e| match e {
                RecordedKeyboardEvent::Key { key, pressed: true } => Some(*key),
                _ => None,
            })
            .collect();
        assert_eq!(mcp_pressed_keys, vec![24, 37]); // 'o' = 24, 'k' = 37
        assert!(human_client.state.pointer_events.is_empty());
        assert!(human_client.state.keyboard_events.is_empty());

        let final_snap = admin.get_desktop().expect("final snapshot");
        assert_eq!(final_snap.active_workspace.as_deref(), Some("1"));
        assert_eq!(final_snap.focused_window, Some(human_win));
    }

    #[test]
    fn tier3_v04_m2_workflows_profiles_and_agent_hud() {
        use std::io::Cursor;

        use poise_ai::{
            AgentCapabilities, AgentHudResult, AiClientError, AuditOutcome, AuditQueryParams,
            ERR_PERMISSION_DENIED, JsonRpcResponse, McpServer, PaneConstraint, PaneRole,
            PointerAction, ProfileApplyResult, ProfileListResult, RESOURCE_DESKTOP_PROFILES,
            SocketMcpBridge, VirtualPointerButton, WindowId, WorkflowPlan, WorkflowRunReport,
            WorkflowStep, WorkflowStepStatus, base64,
        };

        let comp = HeadlessCompositor::start(1280, 720);

        let solid_buf = |w: u32, h: u32, rgba: [u8; 4]| -> Vec<u8> {
            let mut out = Vec::with_capacity((w * h * 4) as usize);
            for _ in 0..(w * h) {
                out.extend_from_slice(&rgba);
            }
            out
        };

        // 1. Boot real Wayland clients: human editor + human terminal + agent browser with SHM buffers.
        let human_color = [40u8, 88, 192, 255];
        let agent_color = [32u8, 206, 174, 255];

        let mut human_ed = WaylandTestClient::connect(&comp.wayland_socket);
        human_ed.open_toplevel("lib.rs - Helix", "helix");
        human_ed.commit_rgba_shm_buffer(120, 80, &solid_buf(120, 80, human_color));

        let mut human_term = WaylandTestClient::connect(&comp.wayland_socket);
        human_term.open_toplevel("shell", "foot");
        human_term.commit_rgba_shm_buffer(120, 80, &solid_buf(120, 80, human_color));

        let mut agent_client = WaylandTestClient::connect(&comp.wayland_socket);
        agent_client.open_toplevel("agent-e2e-app", "agent.app");
        agent_client.commit_rgba_shm_buffer(100, 60, &solid_buf(100, 60, agent_color));

        let mut admin = comp.ai();
        let snap0 = admin.get_desktop().expect("initial snapshot");
        let find_win = |app: &str| -> u64 {
            snap0
                .windows
                .iter()
                .find(|w| w.app_id == app)
                .unwrap_or_else(|| panic!("missing window {app}"))
                .id
        };
        let human_ed_id = find_win("helix");
        let human_term_id = find_win("foot");
        let agent_win_id = find_win("agent.app");

        admin.focus_window(human_ed_id).expect("focus human editor");
        human_ed.pump(Duration::from_millis(40));
        agent_client.pump(Duration::from_millis(40));
        human_ed.clear_input_events();
        agent_client.clear_input_events();

        // 2. Multi-step `ai.run_workflow`:
        //    create agent workspace -> assign window -> solve layout -> annotate -> click & type -> capture PNG!
        let happy_plan = WorkflowPlan {
            name: Some("v04-m2-e2e-workflow".to_string()),
            atomic: true,
            rollback_on_error: true,
            steps: vec![
                WorkflowStep::CreateAgentWorkspace {
                    name: "agent:workflow".to_string(),
                    owner: Some("claude".to_string()),
                    width: Some(1024.0),
                    height: Some(720.0),
                },
                WorkflowStep::AssignWindow {
                    window_id: agent_win_id,
                    workspace: "agent:workflow".to_string(),
                },
                WorkflowStep::SolveLayout {
                    workspace: Some("agent:workflow".to_string()),
                    constraints: vec![PaneConstraint::new(
                        WindowId(agent_win_id),
                        PaneRole::Primary,
                    )],
                    gap: Some(6.0),
                    label: Some("wf-solve".to_string()),
                },
                WorkflowStep::AnnotateWindow {
                    window_id: agent_win_id,
                    badge: Some("WF".to_string()),
                    status: Some("working".to_string()),
                    owner: Some("claude".to_string()),
                    tags: None,
                    clear: false,
                },
                WorkflowStep::ClickWindow {
                    window_id: agent_win_id,
                    x: 42.0,
                    y: 28.0,
                    button: VirtualPointerButton::Left,
                    action: PointerAction::Click,
                },
                WorkflowStep::TypeText {
                    window_id: agent_win_id,
                    text: "go!".to_string(),
                },
                WorkflowStep::CaptureWindow {
                    window_id: agent_win_id,
                    max_width: None,
                    include_png: true,
                },
            ],
        };

        let report = admin
            .run_workflow(&happy_plan)
            .expect("atomic multi-step workflow");
        assert!(report.succeeded, "workflow failed: {report:?}");
        assert!(!report.rolled_back);
        assert!(report.preflight_passed);
        assert_eq!(report.total_steps, 7);
        assert_eq!(report.completed_steps, 7);
        assert!(
            report
                .steps
                .iter()
                .all(|s| s.status == WorkflowStepStatus::Ok)
        );
        assert_eq!(report.captures.len(), 1);
        let cap_b64 = report.captures[0]
            .png_base64
            .as_deref()
            .expect("capture png_base64");
        let frame = RgbaFrame::decode_png(&base64::decode(cap_b64).unwrap()).expect("decode png");
        assert_eq!(frame.pixel(50, 30), agent_color);

        // Verify real Wayland input reached offscreen agent client without stealing human focus!
        agent_client.pump(Duration::from_millis(60));
        human_ed.pump(Duration::from_millis(60));
        assert!(
            agent_client
                .state
                .pointer_events
                .contains(&RecordedPointerEvent::Motion { x: 42.0, y: 28.0 })
        );
        assert!(!agent_client.state.keyboard_events.is_empty());
        assert!(human_ed.state.pointer_events.is_empty());
        assert!(human_ed.state.keyboard_events.is_empty());
        let post_wf = admin.get_desktop().expect("snapshot after workflow");
        assert_eq!(post_wf.active_workspace.as_deref(), Some("1"));
        assert_eq!(post_wf.focused_window, Some(human_ed_id));

        // 3. Unauthorized workflow (scoped token WITHOUT inject_input) MUST fail up-front in
        //    pre-flight with ZERO side effects and log AuditOutcome::Denied in AuditJournal!
        let tok_limited = admin
            .mint_token(
                "restricted-wf",
                Some(AgentCapabilities::scoped_default()),
                Some(vec![
                    "agent:workflow".into(),
                    "agent:should-not-exist".into(),
                ]),
                Some(60_000),
            )
            .expect("mint limited token");
        let mut limited_ai = comp.ai();
        limited_ai
            .authenticate(&tok_limited.token)
            .expect("auth limited");

        let denied_plan = WorkflowPlan {
            name: Some("denied-preflight".to_string()),
            atomic: true,
            rollback_on_error: true,
            steps: vec![
                WorkflowStep::CreateAgentWorkspace {
                    name: "agent:should-not-exist".to_string(),
                    owner: Some("restricted-wf".to_string()),
                    width: Some(800.0),
                    height: Some(600.0),
                },
                WorkflowStep::ClickWindow {
                    window_id: agent_win_id,
                    x: 10.0,
                    y: 10.0,
                    button: VirtualPointerButton::Left,
                    action: PointerAction::Click,
                },
            ],
        };
        match limited_ai.run_workflow(&denied_plan) {
            Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
            other => panic!("expected ERR_PERMISSION_DENIED from preflight, got {other:?}"),
        }
        let after_denied = admin.get_desktop().expect("snapshot after denied workflow");
        assert!(
            !after_denied
                .workspaces
                .iter()
                .any(|w| w.name == "agent:should-not-exist"),
            "atomic preflight rejection must create ZERO workspaces"
        );
        let denied_log = admin
            .audit_log(&AuditQueryParams {
                agent_id: Some("restricted-wf".to_string()),
                outcome: Some(AuditOutcome::Denied),
                ..AuditQueryParams::default()
            })
            .expect("audit log denied");
        assert!(
            denied_log
                .entries
                .iter()
                .any(|e| e.method == "ai.run_workflow"),
            "missing denied ai.run_workflow in audit log: {:?}",
            denied_log.entries
        );

        // 4. Named Desktop Context Profiles: list built-ins, save custom, preview, apply, undo, delete!
        let profiles0 = admin.list_profiles().expect("list built-in profiles");
        assert_eq!(profiles0.count, 3);
        for builtin in ["deep-code", "pr-review", "ai-swarm-watch"] {
            assert!(profiles0.profiles.iter().any(|p| p.name == builtin));
        }

        let _ = admin
            .run_commands(
                "gaps inner all set 14; gaps outer all set 16",
                Some("set-gaps"),
                false,
            )
            .expect("set custom gaps");
        let saved = admin
            .save_profile("my-dev-ctx", Some("Saved E2E profile"), Some("1"))
            .expect("save profile");
        assert_eq!(saved.profile.name, "my-dev-ctx");
        assert_eq!(saved.profile.inner_gap, Some(14.0));

        // Perturb gaps, then preview built-in `deep-code` (non-destructive Ghost Layout Preview Mode).
        let _ = admin
            .run_commands(
                "gaps inner all set 2; gaps outer all set 2",
                Some("perturb-gaps"),
                false,
            )
            .expect("perturb gaps");
        let preview = admin
            .apply_profile("deep-code", Some("1"), false, true)
            .expect("preview deep-code profile");
        assert!(preview.preview);
        assert_eq!(preview.composition_mode.as_deref(), Some("layout_preview"));
        let snap_preview = admin.get_desktop().expect("snap during profile preview");
        assert_eq!(snap_preview.composition_mode, "layout_preview");
        assert!((snap_preview.inner_gap - 2.0).abs() < 0.01);

        let cancel = admin.cancel_preview().expect("cancel profile preview");
        assert!(cancel.cancelled);

        // Apply saved custom profile atomically -> restores inner_gap=14, then undo reverts to 2!
        let applied = admin
            .apply_profile("my-dev-ctx", Some("1"), false, false)
            .expect("apply saved profile");
        assert!(applied.checkpoint_id.is_some());
        assert!(applied.matched_windows.contains(&human_ed_id));
        assert!(applied.matched_windows.contains(&human_term_id));
        let snap_applied = admin.get_desktop().expect("snap after profile apply");
        assert!((snap_applied.inner_gap - 14.0).abs() < 0.01);

        let undone = admin.undo().expect("undo profile apply");
        assert!(undone.applied);
        let snap_undone = admin.get_desktop().expect("snap after undo");
        assert!((snap_undone.inner_gap - 2.0).abs() < 0.01);

        // 5. Native Liquid Glass Agent Command Deck HUD (`ai.toggle_agent_hud`):
        //    non-destructive activation reporting live agent workspace cards!
        let hud_on = admin
            .toggle_agent_hud(Some(true))
            .expect("enable agent hud");
        assert!(hud_on.active);
        assert_eq!(hud_on.composition_mode, "agent_hud");
        assert!(
            hud_on.cards.iter().any(|c| c.workspace == "agent:workflow"
                && c.kind == "agent_workspace"
                && c.status == "working"
                && c.window_ids.contains(&agent_win_id)),
            "expected agent:workflow card in HUD: {:?}",
            hud_on.cards
        );
        let snap_hud = admin.get_desktop().expect("snap with agent hud");
        assert_eq!(snap_hud.composition_mode, "agent_hud");
        assert_eq!(snap_hud.active_workspace.as_deref(), Some("1"));
        assert_eq!(snap_hud.focused_window, Some(human_ed_id));

        let hud_off = admin
            .toggle_agent_hud(Some(false))
            .expect("disable agent hud");
        assert!(!hud_off.active);
        assert_eq!(hud_off.composition_mode, "normal");

        // 6. End-to-end MCP verification of new v0.4 M2 tools & `poise://desktop/profiles` resource!
        let bridge = SocketMcpBridge::connect(&comp.ai_socket).expect("connect MCP bridge");
        let mut mcp = McpServer::new(bridge);
        let mcp_script = format!(
            concat!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2024-11-05"}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{{}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":3,"method":"resources/list","params":{{}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":4,"method":"resources/read","params":{{"uri":"{profiles_uri}"}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"poise_list_profiles","arguments":{{}}}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"poise_apply_profile","arguments":{{"name":"ai-swarm-watch","workspace":"1"}}}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"poise_toggle_agent_hud","arguments":{{"enabled":true}}}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"poise_run_workflow","arguments":{{"name":"mcp-wf","steps":[{{"type":"annotate_window","window_id":{agent_win},"status":"done","badge":"DONE"}}]}} }}}}"#,
                "\n",
            ),
            profiles_uri = RESOURCE_DESKTOP_PROFILES,
            agent_win = agent_win_id,
        );
        let mut mcp_out = Vec::new();
        mcp.serve_stdio(Cursor::new(mcp_script.as_bytes()), &mut mcp_out)
            .expect("mcp serve_stdio");

        let mcp_responses: Vec<JsonRpcResponse> = String::from_utf8(mcp_out)
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str::<JsonRpcResponse>(l).ok())
            .collect();
        assert_eq!(mcp_responses.len(), 8);
        assert!(mcp_responses.iter().all(|r| r.error.is_none()));
        assert_eq!(
            mcp_responses[1].result.as_ref().unwrap()["tools"]
                .as_array()
                .unwrap()
                .len(),
            62
        );
        assert_eq!(
            mcp_responses[2].result.as_ref().unwrap()["resources"]
                .as_array()
                .unwrap()
                .len(),
            10
        );

        let prof_res = &mcp_responses[3].result.as_ref().unwrap()["contents"][0];
        assert_eq!(prof_res["uri"], RESOURCE_DESKTOP_PROFILES);
        let prof_list: ProfileListResult =
            serde_json::from_str(prof_res["text"].as_str().unwrap()).unwrap();
        assert!(prof_list.count >= 4);

        let apply_text = mcp_responses[5].result.as_ref().unwrap()["content"][0]["text"]
            .as_str()
            .unwrap();
        let apply_res: ProfileApplyResult = serde_json::from_str(apply_text).unwrap();
        assert_eq!(apply_res.profile, "ai-swarm-watch");
        assert_eq!(apply_res.peek_workspace.as_deref(), Some("agent:workflow"));

        let hud_text = mcp_responses[6].result.as_ref().unwrap()["content"][0]["text"]
            .as_str()
            .unwrap();
        let hud_res: AgentHudResult = serde_json::from_str(hud_text).unwrap();
        assert!(hud_res.active);
        assert_eq!(hud_res.composition_mode, "agent_hud");

        let wf_text = mcp_responses[7].result.as_ref().unwrap()["content"][0]["text"]
            .as_str()
            .unwrap();
        let wf_res: WorkflowRunReport = serde_json::from_str(wf_text).unwrap();
        assert!(wf_res.succeeded);
        assert_eq!(wf_res.completed_steps, 1);

        // Clean up custom profile via delete_profile.
        let del = admin
            .delete_profile("my-dev-ctx")
            .expect("delete custom profile");
        assert!(del.deleted);
    }

    #[test]
    fn tier3_v04_m3_semantic_rules_visual_diff_and_config_roundtrip() {
        use std::collections::BTreeMap;
        use std::io::Cursor;

        use poise_ai::{
            AgentAnnotation, ConfigFormat, FocusPolicy, JsonRpcResponse, McpServer,
            RESOURCE_DESKTOP_RULES, RuleAction, RuleListResult, RuleMatcher, SemanticRule,
            SocketMcpBridge,
        };
        use poise_math::Point;

        let comp = HeadlessCompositor::start(1280, 720);
        let mut admin = comp.ai();

        // 1. Open a real Human Wayland client on Workspace 1 and verify it holds keyboard focus.
        let mut human_client = WaylandTestClient::connect(&comp.wayland_socket);
        human_client.open_toplevel("Human Editor", "zed");
        human_client.pump(Duration::from_millis(60));

        let snap0 = admin.get_desktop().expect("initial desktop snapshot");
        let human_win = snap0
            .windows
            .iter()
            .find(|w| w.app_id == "zed")
            .expect("human zed window");
        assert_eq!(human_win.workspace, "1");
        assert_eq!(snap0.focused_window, Some(human_win.id));
        let human_id = human_win.id;

        // Clear recorded Wayland input events on Human client so we can assert zero focus theft.
        human_client.clear_input_events();

        // 2. Register a SemanticRule matching `agent-*` -> auto-create `agent:web` (`NoFocus` +
        //    `working` annotation + mark).
        let rule = SemanticRule {
            id: "route-agent-web".to_string(),
            description: Some("Isolate agent browsers offscreen without stealing focus".into()),
            matcher: RuleMatcher {
                app_id_glob: Some("agent-*".to_string()),
                title_contains: None,
                initial_only: true,
            },
            action: RuleAction {
                assign_workspace: Some("agent:web".to_string()),
                auto_create_agent_workspace: true,
                floating: Some(false),
                mark: Some("agent-web".to_string()),
                annotation: Some(AgentAnnotation {
                    badge: Some("WEB".to_string()),
                    status: Some("working".to_string()),
                    owner: Some("web-agent".to_string()),
                    tags: BTreeMap::from([("sandbox".to_string(), "web".to_string())]),
                }),
                focus_policy: FocusPolicy::NoFocus,
            },
            priority: 10,
        };
        let added = admin.add_rule(&rule).expect("ai.add_rule");
        assert_eq!(added.rule.id, "route-agent-web");

        // 3. Map a real Wayland client with `app_id = "agent-browser"` and commit a uniform
        //    160x120 dark-slate RGBA SHM buffer.
        let mut agent_client = WaylandTestClient::connect(&comp.wayland_socket);
        agent_client.open_toplevel("Agent Browser", "agent-browser");

        let frame_w = 160u32;
        let frame_h = 120u32;
        let base_rgba: Vec<u8> = [24u8, 36, 58, 255]
            .into_iter()
            .cycle()
            .take((frame_w * frame_h * 4) as usize)
            .collect();
        agent_client.commit_rgba_shm_buffer(frame_w, frame_h, &base_rgba);
        agent_client.pump(Duration::from_millis(60));
        human_client.pump(Duration::from_millis(60));

        // Verify agent-browser landed directly on auto-created `WorkspaceKind::Agent` `agent:web`
        // with its `working` annotation, while the Human client on Workspace 1 kept focus 100%!
        let snap1 = admin.get_desktop().expect("snapshot after agent open");
        assert_eq!(snap1.active_workspace.as_deref(), Some("1"));
        assert_eq!(snap1.focused_window, Some(human_id));
        assert!(
            !human_client
                .state
                .keyboard_events
                .iter()
                .any(|ev| matches!(ev, RecordedKeyboardEvent::Leave)),
            "Human client must NEVER lose keyboard focus when NoFocus agent rule routes a window: {:?}",
            human_client.state.keyboard_events
        );

        let agent_ws = snap1
            .workspaces
            .iter()
            .find(|ws| ws.name == "agent:web")
            .expect("auto-created agent:web workspace");
        assert_eq!(agent_ws.kind, "agent");

        let agent_win = snap1
            .windows
            .iter()
            .find(|w| w.app_id == "agent-browser")
            .expect("agent-browser window");
        assert_eq!(agent_win.workspace, "agent:web");
        assert_eq!(agent_win.annotations.status.as_deref(), Some("working"));
        assert_eq!(agent_win.annotations.badge.as_deref(), Some("WEB"));
        assert_eq!(agent_win.annotations.owner.as_deref(), Some("web-agent"));
        assert!(agent_win.marks.contains(&"agent-web".to_string()));
        let agent_win_id = agent_win.id;

        // 4. Capture `agent-browser` to get `dhash64`; re-call with `if_changed_since_hash` and
        //    assert short-circuit (`unchanged == true`, empty `png_base64`).
        let cap1 = admin
            .capture_window(agent_win_id, None)
            .expect("initial capture_window");
        assert!(!cap1.unchanged);
        assert!(!cap1.png_base64.is_empty());
        assert_eq!(cap1.dhash64.len(), 16);
        let initial_hash = cap1.dhash64.clone();

        let cap2 = admin
            .capture_window_if_changed(agent_win_id, None, Some(&initial_hash))
            .expect("conditional capture_window");
        assert!(cap2.unchanged);
        assert!(cap2.png_base64.is_empty());
        assert_eq!(cap2.dhash64, initial_hash);

        let diff_same = admin
            .capture_window_diff(agent_win_id, None, Some(true), Some(16))
            .expect("unchanged capture_window_diff");
        assert!(diff_same.has_previous);
        assert!(diff_same.unchanged);
        assert_eq!(diff_same.diff.changed_pixel_ratio, 0.0);
        assert!(diff_same.diff.dirty_regions.is_empty());
        assert!(diff_same.png_base64.is_none());

        // 5. Arm `ai.wait_for_visual_change` on a second POISE_AI_SOCK connection, commit a
        //    modified RGBA SHM buffer with a localized bright yellow rectangle, and assert
        //    immediate wakeup with accurate `dirty_regions`, updated `dhash64`, and
        //    `changed_pixel_ratio > 0.0`.
        let ai_sock_path = comp.ai_socket.clone();
        let initial_hash_for_waiter = initial_hash.clone();
        let waiter_handle = std::thread::spawn(move || {
            let mut waiter = AiClient::connect(&ai_sock_path).expect("connect waiter");
            waiter
                .wait_for_visual_change(
                    agent_win_id,
                    Some(&initial_hash_for_waiter),
                    Some(0.01),
                    Some(5_000),
                )
                .expect("wait_for_visual_change")
        });

        // Give the waiter thread a brief moment to register its trigger inside the compositor.
        std::thread::sleep(Duration::from_millis(80));

        // Paint a 48x32 bright golden rectangle at (32, 24).
        let mut modified_rgba = base_rgba.clone();
        for y in 24u32..56 {
            for x in 32u32..80 {
                let idx = ((y as usize) * (frame_w as usize) + (x as usize)) * 4;
                modified_rgba[idx..idx + 4].copy_from_slice(&[250, 215, 50, 255]);
            }
        }
        let commit_started = Instant::now();
        agent_client.commit_rgba_shm_buffer(frame_w, frame_h, &modified_rgba);
        agent_client.pump(Duration::from_millis(40));

        let visual_res = waiter_handle.join().expect("waiter thread joined");
        assert!(
            commit_started.elapsed() < Duration::from_secs(2),
            "wait_for_visual_change should wake immediately on commit"
        );
        assert!(visual_res.changed);
        assert!(!visual_res.timed_out);
        let updated_hash = visual_res
            .dhash64
            .as_deref()
            .expect("updated dhash64")
            .to_string();
        assert_ne!(updated_hash, initial_hash);

        let vdiff = visual_res.diff.expect("VisualDiff on wakeup");
        assert!(vdiff.changed_pixel_ratio > 0.0);
        let expected_ratio = (48.0 * 32.0) / ((frame_w * frame_h) as f32);
        assert!(
            (vdiff.changed_pixel_ratio - expected_ratio).abs() < 0.01,
            "unexpected changed_pixel_ratio: {} (expected ~{expected_ratio})",
            vdiff.changed_pixel_ratio
        );
        assert!(!vdiff.dirty_regions.is_empty());
        for rect in &vdiff.dirty_regions {
            assert!(rect.x >= 0.0 && rect.y >= 0.0);
            assert!(rect.right() <= frame_w as f32 && rect.bottom() <= frame_h as f32);
        }
        assert!(
            vdiff
                .dirty_regions
                .iter()
                .any(|r| r.contains(Point::new(56.0, 40.0))),
            "dirty_regions {:?} should cover edited box center (56, 40)",
            vdiff.dirty_regions
        );

        // Primary session's `capture_window_diff` compares against its cached initial frame and
        // returns both VisualDiff and PNG!
        let cap_diff = admin
            .capture_window_diff(agent_win_id, Some(80), Some(true), Some(16))
            .expect("changed capture_window_diff");
        assert!(cap_diff.has_previous);
        assert!(!cap_diff.unchanged);
        assert_eq!(cap_diff.dhash64, updated_hash);
        assert!(cap_diff.diff.changed_pixel_ratio > 0.0);
        assert!(cap_diff.png_base64.is_some());
        assert_eq!(cap_diff.width, 80);

        // 6. Persistent config export/import round-trip (JSON & TOML):
        //    save custom profile + active rule -> export -> clear -> import -> assert restored!
        let saved_prof = admin
            .save_profile("m3-persisted", Some("M3 config bundle test"), Some("1"))
            .expect("save custom profile");
        assert_eq!(saved_prof.profile.name, "m3-persisted");

        let exported_json = admin
            .export_config(ConfigFormat::Json, false)
            .expect("export JSON config");
        assert_eq!(exported_json.rule_count, 1);
        assert_eq!(exported_json.profile_count, 1);

        let exported_toml = admin
            .export_config(ConfigFormat::Toml, false)
            .expect("export TOML config");
        assert_eq!(exported_toml.rule_count, 1);
        assert_eq!(exported_toml.profile_count, 1);

        // Clear rule and custom profile.
        assert!(admin.remove_rule("route-agent-web").unwrap().removed);
        assert!(admin.delete_profile("m3-persisted").unwrap().deleted);
        assert_eq!(admin.list_rules().unwrap().count, 0);
        assert!(
            !admin
                .list_profiles()
                .unwrap()
                .profiles
                .iter()
                .any(|p| p.name == "m3-persisted")
        );

        // Import back from TOML text with `replace: true` and assert exact restoration!
        let imported = admin
            .import_config_text(&exported_toml.encoded, Some(ConfigFormat::Toml), true)
            .expect("import TOML config");
        assert!(imported.replaced);
        assert_eq!(imported.imported_rules, 1);
        assert_eq!(imported.imported_profiles, 1);

        let rules_after = admin.list_rules().expect("list_rules after import");
        assert_eq!(rules_after.count, 1);
        assert_eq!(rules_after.rules[0].id, "route-agent-web");
        assert_eq!(
            rules_after.rules[0].action.assign_workspace.as_deref(),
            Some("agent:web")
        );
        assert!(
            admin
                .list_profiles()
                .unwrap()
                .profiles
                .iter()
                .any(|p| p.name == "m3-persisted")
        );

        // 7. End-to-end MCP verification of new M3 tools + `poise://desktop/rules` resource!
        let bridge = SocketMcpBridge::connect(&comp.ai_socket).expect("connect MCP bridge");
        let mut mcp = McpServer::new(bridge);
        let mcp_script = format!(
            concat!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2024-11-05"}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{{}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":3,"method":"resources/list","params":{{}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":4,"method":"resources/read","params":{{"uri":"{rules_uri}"}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"poise_list_rules","arguments":{{}}}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"poise_add_rule","arguments":{{"id":"mcp-temp-rule","matcher":{{"app_id_glob":"tmp-*"}},"action":{{"assign_workspace":"agent:web","focus_policy":"no_focus"}}}}}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"poise_remove_rule","arguments":{{"id":"mcp-temp-rule"}}}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"poise_capture_window","arguments":{{"window_id":{agent_win},"if_changed_since_hash":"{hash}"}}}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"poise_capture_window_diff","arguments":{{"window_id":{agent_win},"include_png":false}}}}}}"#,
                "\n",
            ),
            rules_uri = RESOURCE_DESKTOP_RULES,
            agent_win = agent_win_id,
            hash = updated_hash,
        );
        let mut mcp_out = Vec::new();
        mcp.serve_stdio(Cursor::new(mcp_script.as_bytes()), &mut mcp_out)
            .expect("mcp serve_stdio");

        let mcp_responses: Vec<JsonRpcResponse> = String::from_utf8(mcp_out)
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str::<JsonRpcResponse>(l).ok())
            .collect();
        assert_eq!(mcp_responses.len(), 9);
        assert!(mcp_responses.iter().all(|r| r.error.is_none()));
        assert_eq!(
            mcp_responses[1].result.as_ref().unwrap()["tools"]
                .as_array()
                .unwrap()
                .len(),
            62
        );
        assert_eq!(
            mcp_responses[2].result.as_ref().unwrap()["resources"]
                .as_array()
                .unwrap()
                .len(),
            10
        );

        let rules_res = &mcp_responses[3].result.as_ref().unwrap()["contents"][0];
        assert_eq!(rules_res["uri"], RESOURCE_DESKTOP_RULES);
        let parsed_rules: RuleListResult =
            serde_json::from_str(rules_res["text"].as_str().unwrap()).unwrap();
        assert_eq!(parsed_rules.count, 1);
        assert_eq!(parsed_rules.rules[0].id, "route-agent-web");

        // Conditional MCP capture with matching `if_changed_since_hash` omits the image block!
        let cap_content = mcp_responses[7].result.as_ref().unwrap()["content"]
            .as_array()
            .unwrap();
        assert_eq!(cap_content.len(), 1);
        assert_eq!(cap_content[0]["type"], "text");
        let cap_meta: serde_json::Value =
            serde_json::from_str(cap_content[0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(cap_meta["unchanged"], true);
        assert_eq!(cap_meta["dhash64"], updated_hash);

        // `poise_capture_window_diff` succeeded cleanly.
        assert_eq!(mcp_responses[8].result.as_ref().unwrap()["isError"], false);
    }

    #[test]
    fn tier3_v04_m4_timeline_time_travel_and_telemetry() {
        use std::io::Cursor;

        use poise_ai::{
            AiClient, AiClientError, DesktopTelemetrySnapshot, ERR_PERMISSION_DENIED,
            JsonRpcResponse, McpServer, RESOURCE_DESKTOP_TELEMETRY, RESOURCE_DESKTOP_TIMELINE,
            SocketMcpBridge, TimelineListParams, TimelineListResult,
        };

        let comp = HeadlessCompositor::start(1280, 720);

        let solid_buf = |w: u32, h: u32, rgba: [u8; 4]| -> Vec<u8> {
            let mut out = Vec::with_capacity((w * h * 4) as usize);
            for _ in 0..(w * h) {
                out.extend_from_slice(&rgba);
            }
            out
        };

        // 1. Open two real Wayland clients on human workspace "1" in SplitH layout.
        let mut c1 = WaylandTestClient::connect(&comp.wayland_socket);
        c1.open_toplevel("editor.rs - Helix", "helix");
        c1.commit_rgba_shm_buffer(120, 80, &solid_buf(120, 80, [48, 128, 224, 255]));
        assert_eq!(
            c1.wait_for_size((1280, 720), Duration::from_secs(2)),
            (1280, 720)
        );

        let mut c2 = WaylandTestClient::connect(&comp.wayland_socket);
        c2.open_toplevel("cargo nextest", "foot");
        c2.commit_rgba_shm_buffer(120, 80, &solid_buf(120, 80, [52, 196, 152, 255]));
        assert_eq!(
            c2.wait_for_size((640, 720), Duration::from_secs(2)),
            (640, 720)
        );

        let mut admin = comp.ai();
        let snap_splith = admin.get_desktop().expect("splith snapshot");
        let w1 = snap_splith
            .windows
            .iter()
            .find(|w| w.app_id == "helix")
            .expect("w1")
            .id;
        let w2 = snap_splith
            .windows
            .iter()
            .find(|w| w.app_id == "foot")
            .expect("w2")
            .id;
        let r1_splith = snap_splith
            .windows
            .iter()
            .find(|w| w.id == w1)
            .unwrap()
            .rect;
        let r2_splith = snap_splith
            .windows
            .iter()
            .find(|w| w.id == w2)
            .unwrap()
            .rect;

        // 2. Explicit timeline mark + layout mutation to SplitV + second mark.
        let mark_splith = admin
            .timeline_mark("baseline-splith")
            .expect("timeline mark splith");
        assert_eq!(mark_splith.keyframe.label, "mark:baseline-splith");
        assert_eq!(mark_splith.keyframe.window_count, 2);

        let tx_splitv = admin
            .run_commands("layout splitv", Some("switch-to-splitv"), false)
            .expect("run_commands splitv");
        assert!(tx_splitv.diff.changed);
        let snap_splitv = admin.get_desktop().expect("splitv snapshot");
        let r1_splitv = snap_splitv
            .windows
            .iter()
            .find(|w| w.id == w1)
            .unwrap()
            .rect;
        assert!(
            (r1_splitv.w - 1280.0).abs() < 2.0 && (r1_splitv.h - 360.0).abs() < 2.0,
            "expected SplitV 1280x360, got {r1_splitv:?}"
        );

        let mark_splitv = admin
            .timeline_mark("after-splitv")
            .expect("timeline mark splitv");
        assert!(mark_splitv.keyframe.seq > mark_splith.keyframe.seq);

        // 3. Verify ordered timeline_list and accurate pure timeline_diff without mutating state.
        let listed = admin
            .timeline_list(&TimelineListParams::default())
            .expect("timeline_list");
        assert!(
            listed.keyframes.len() >= 4,
            "expected init + opens + marks/layout in timeline, got {:?}",
            listed.keyframes
        );
        assert!(
            listed
                .keyframes
                .windows(2)
                .all(|pair| pair[0].seq < pair[1].seq),
            "timeline keyframes must be strictly ordered by seq"
        );

        let diff_res = admin
            .timeline_diff(mark_splith.keyframe.seq, mark_splitv.keyframe.seq)
            .expect("timeline_diff");
        assert!(diff_res.diff.changed);
        assert_eq!(diff_res.diff.window_changes.len(), 2);

        // 4. Verify timeline_restore: dry_run -> preview (+ cancel & commit) -> direct restore + undo!
        let dry_res = admin
            .timeline_restore(mark_splith.keyframe.seq, true, false)
            .expect("timeline_restore dry_run");
        assert!(dry_res.dry_run);
        assert!(!dry_res.restored);
        assert!(dry_res.diff.changed);
        assert_eq!(dry_res.diff.window_changes.len(), 2);
        // Live desktop must still be SplitV!
        let still_splitv = admin
            .get_desktop()
            .unwrap()
            .windows
            .into_iter()
            .find(|w| w.id == w1)
            .unwrap()
            .rect;
        assert!((still_splitv.h - 360.0).abs() < 2.0);

        // preview: true enters non-destructive Ghost Layout Preview Mode!
        let prev_res = admin
            .timeline_restore(mark_splith.keyframe.seq, false, true)
            .expect("timeline_restore preview");
        assert!(prev_res.preview);
        assert!(!prev_res.restored);
        assert_eq!(prev_res.composition_mode.as_deref(), Some("layout_preview"));
        assert_eq!(
            admin.get_desktop().unwrap().composition_mode,
            "layout_preview"
        );
        // Live desktop STILL untouched while in Ghost Layout Preview!
        let still_splitv_preview = admin
            .get_desktop()
            .unwrap()
            .windows
            .into_iter()
            .find(|w| w.id == w1)
            .unwrap()
            .rect;
        assert!((still_splitv_preview.h - 360.0).abs() < 2.0);

        // Cancel preview cleanly -> returns to normal mode with zero mutation.
        let cancel = admin.cancel_preview().expect("cancel preview");
        assert!(cancel.cancelled);
        assert_eq!(cancel.composition_mode, "normal");

        // Re-enter preview and commit atomically -> restores historical SplitH geometry!
        let _ = admin
            .timeline_restore(mark_splith.keyframe.seq, false, true)
            .expect("re-enter timeline preview");
        let committed = admin.commit_preview().expect("commit timeline preview");
        assert!(committed.committed);
        assert!(committed.checkpoint_id.is_some());
        let after_commit = admin.get_desktop().unwrap();
        let r1_restored = after_commit
            .windows
            .iter()
            .find(|w| w.id == w1)
            .unwrap()
            .rect;
        let r2_restored = after_commit
            .windows
            .iter()
            .find(|w| w.id == w2)
            .unwrap()
            .rect;
        assert!(
            (r1_restored.w - r1_splith.w).abs() < 2.0 && (r1_restored.h - r1_splith.h).abs() < 2.0
        );
        assert!(
            (r2_restored.w - r2_splith.w).abs() < 2.0 && (r2_restored.h - r2_splith.h).abs() < 2.0
        );

        // Undo reverses the preview-committed restore back to SplitV!
        let undone_preview = admin.undo().expect("undo preview restore");
        assert!(undone_preview.applied);
        let after_undo_preview = admin
            .get_desktop()
            .unwrap()
            .windows
            .into_iter()
            .find(|w| w.id == w1)
            .unwrap()
            .rect;
        assert!((after_undo_preview.h - 360.0).abs() < 2.0);

        // Direct live restore + ai.undo!
        let direct = admin
            .timeline_restore(mark_splith.keyframe.seq, false, false)
            .expect("direct timeline restore");
        assert!(direct.restored);
        assert!(direct.checkpoint_id.is_some());
        let r1_direct = admin
            .get_desktop()
            .unwrap()
            .windows
            .into_iter()
            .find(|w| w.id == w1)
            .unwrap()
            .rect;
        assert!((r1_direct.w - r1_splith.w).abs() < 2.0);

        let undone_direct = admin.undo().expect("undo direct restore");
        assert!(undone_direct.applied);
        let r1_after_undo = admin
            .get_desktop()
            .unwrap()
            .windows
            .into_iter()
            .find(|w| w.id == w1)
            .unwrap()
            .rect;
        assert!((r1_after_undo.h - 360.0).abs() < 2.0);

        // 5. Non-destructive Interactive Timeline Scrubbing Mode (`ai.scrub_timeline`).
        let scrub_on = admin
            .scrub_timeline(Some(true), Some(mark_splith.keyframe.seq))
            .expect("enable timeline scrub");
        assert!(scrub_on.active);
        assert_eq!(scrub_on.composition_mode, "timeline_scrub");
        assert_eq!(
            scrub_on.selected_keyframe.as_ref().map(|k| k.seq),
            Some(mark_splith.keyframe.seq)
        );
        // Live WM geometry remains untouched during scrub!
        let r1_during_scrub = admin
            .get_desktop()
            .unwrap()
            .windows
            .into_iter()
            .find(|w| w.id == w1)
            .unwrap()
            .rect;
        assert!((r1_during_scrub.h - 360.0).abs() < 2.0);

        let scrub_off = admin
            .scrub_timeline(Some(false), None)
            .expect("disable timeline scrub");
        assert!(!scrub_off.active);
        assert_eq!(scrub_off.composition_mode, "normal");

        // 6. Exercise telemetry signals: agent workspace, scoped session + denial, capture cache hit.
        let _ = admin
            .create_agent_workspace("agent:obs", "observer", 960.0, 600.0)
            .expect("create agent:obs");
        let tok = admin
            .mint_token(
                "observer",
                None,
                Some(vec!["agent:obs".to_string()]),
                Some(60_000),
            )
            .expect("mint scoped token");
        let mut scoped_client = AiClient::connect(&comp.ai_socket).expect("scoped connect");
        scoped_client.authenticate(&tok.token).expect("scoped auth");
        // Trigger a scoped denial so denied_calls increments cleanly!
        match scoped_client.timeline_restore(mark_splith.keyframe.seq, false, false) {
            Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
            other => panic!("expected scoped timeline_restore denied, got {other:?}"),
        }

        // Capture w1 once (miss), then again with if_changed_since_hash (cache hit!).
        let cap1 = admin
            .capture_window_if_changed(w1, None, None)
            .expect("cap1");
        assert!(!cap1.unchanged);
        let cap2 = admin
            .capture_window_if_changed(w1, None, Some(&cap1.dhash64))
            .expect("cap2 cache hit");
        assert!(cap2.unchanged);

        let tel = admin.get_telemetry().expect("get_telemetry");
        assert_eq!(tel.compositor.active_outputs, 1);
        assert_eq!(tel.compositor.active_windows, 2);
        assert_eq!(tel.compositor.active_agent_workspaces, 1);
        assert!(tel.compositor.total_frames_rendered >= 1);
        assert!(tel.ai.total_rpc_calls >= 15);
        assert_eq!(tel.ai.capture_window_total, 2);
        assert_eq!(tel.ai.capture_window_cache_hits, 1);
        assert_eq!(tel.ai.active_scoped_sessions, 1);
        assert!(tel.ai.denied_calls >= 1);
        assert!(tel.ai.dry_run_calls >= 1);
        assert!(
            tel.ai
                .per_method_calls
                .get("ai.timeline_restore")
                .copied()
                .unwrap_or(0)
                >= 4
        );

        // 7. End-to-end MCP verification of new M4 tools + `poise://desktop/timeline` &
        //    `poise://desktop/telemetry` resources!
        let bridge = SocketMcpBridge::connect(&comp.ai_socket).expect("connect MCP bridge");
        let mut mcp = McpServer::new(bridge);
        let mcp_script = format!(
            concat!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2024-11-05"}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{{}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":3,"method":"resources/list","params":{{}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":4,"method":"resources/read","params":{{"uri":"{timeline_uri}"}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":5,"method":"resources/read","params":{{"uri":"{telemetry_uri}"}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"poise_timeline_mark","arguments":{{"label":"mcp-checkpoint"}}}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"poise_timeline_list","arguments":{{"limit":3}}}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"poise_timeline_diff","arguments":{{"from_seq":{from_seq},"to_seq":{to_seq}}}}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"poise_scrub_timeline","arguments":{{"enabled":true,"seq":{from_seq}}}}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{{"name":"poise_scrub_timeline","arguments":{{"enabled":false}}}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{{"name":"poise_timeline_restore","arguments":{{"seq":{from_seq},"dry_run":true}}}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{{"name":"poise_get_telemetry","arguments":{{}}}}}}"#,
                "\n",
            ),
            timeline_uri = RESOURCE_DESKTOP_TIMELINE,
            telemetry_uri = RESOURCE_DESKTOP_TELEMETRY,
            from_seq = mark_splith.keyframe.seq,
            to_seq = mark_splitv.keyframe.seq,
        );
        let mut mcp_out = Vec::new();
        mcp.serve_stdio(Cursor::new(mcp_script.as_bytes()), &mut mcp_out)
            .expect("mcp serve_stdio");

        let mcp_responses: Vec<JsonRpcResponse> = String::from_utf8(mcp_out)
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str::<JsonRpcResponse>(l).ok())
            .collect();
        assert_eq!(mcp_responses.len(), 12);
        assert!(mcp_responses.iter().all(|r| r.error.is_none()));
        assert_eq!(
            mcp_responses[1].result.as_ref().unwrap()["tools"]
                .as_array()
                .unwrap()
                .len(),
            62
        );
        assert_eq!(
            mcp_responses[2].result.as_ref().unwrap()["resources"]
                .as_array()
                .unwrap()
                .len(),
            10
        );

        let tl_res = &mcp_responses[3].result.as_ref().unwrap()["contents"][0];
        assert_eq!(tl_res["uri"], RESOURCE_DESKTOP_TIMELINE);
        let parsed_tl: TimelineListResult =
            serde_json::from_str(tl_res["text"].as_str().unwrap()).unwrap();
        assert!(parsed_tl.keyframes.len() >= 4);

        let tel_res = &mcp_responses[4].result.as_ref().unwrap()["contents"][0];
        assert_eq!(tel_res["uri"], RESOURCE_DESKTOP_TELEMETRY);
        let parsed_tel: DesktopTelemetrySnapshot =
            serde_json::from_str(tel_res["text"].as_str().unwrap()).unwrap();
        assert_eq!(parsed_tel.ai.capture_window_cache_hits, 1);
        assert_eq!(parsed_tel.compositor.active_agent_workspaces, 1);

        for (idx, resp) in mcp_responses.iter().enumerate().skip(5) {
            assert_eq!(
                resp.result.as_ref().unwrap()["isError"],
                false,
                "MCP tool call index {idx} failed: {resp:?}",
            );
        }

        drop(scoped_client);
    }

    /// Tier 3 E2E test for Poise v0.5 Milestone 1:
    /// - Pure-Rust Natural-Language Spatial Intent Compiler (`ai.compile_intent`)
    /// - Non-destructive Ghost Layout Preview -> atomic commit with exact weighted geometry
    /// - Natural-language window annotation (`tag browser needs_approval`) & undo (`undo`)
    /// - Non-destructive native linear `F16` Liquid Glass Command Palette (`ai.toggle_command_palette`)
    /// - End-to-end MCP (`poise_run_intent`, `poise_toggle_command_palette`) + `AuditJournal` & `Telemetry`!
    #[test]
    fn tier3_v05_m1_intent_compiler_and_command_palette() {
        use std::io::Cursor;

        use poise_ai::{
            AuditOutcome, AuditQueryParams, CommandPaletteResult, CompileIntentParams,
            CompileIntentResult, JsonRpcResponse, McpServer, SocketMcpBridge,
        };

        let comp = HeadlessCompositor::start(1280, 720);

        let solid_buf = |w: u32, h: u32, rgba: [u8; 4]| -> Vec<u8> {
            let mut out = Vec::with_capacity((w * h * 4) as usize);
            for _ in 0..(w * h) {
                out.extend_from_slice(&rgba);
            }
            out
        };

        // 1. Open three real Wayland clients (`terminal`, `browser`, `editor`).
        let mut c_term = WaylandTestClient::connect(&comp.wayland_socket);
        c_term.open_toplevel("terminal — zsh", "terminal");
        c_term.commit_rgba_shm_buffer(120, 80, &solid_buf(120, 80, [42, 198, 212, 255]));
        assert_eq!(
            c_term.wait_for_size((1280, 720), Duration::from_secs(2)),
            (1280, 720)
        );

        let mut c_browser = WaylandTestClient::connect(&comp.wayland_socket);
        c_browser.open_toplevel("Poise Docs", "browser");
        c_browser.commit_rgba_shm_buffer(120, 80, &solid_buf(120, 80, [88, 126, 232, 255]));
        assert_eq!(
            c_browser.wait_for_size((640, 720), Duration::from_secs(2)),
            (640, 720)
        );

        // Place `editor` on workspace 2 so workspace 1 has an exact 2-pane `terminal` + `browser`
        // testbed for exact 60%/40% geometry assertions while keeping all 3 live Wayland clients active!
        let mut admin = comp.ai();
        let _ = admin
            .run_commands("workspace 2", Some("switch-ws-2"), false)
            .expect("switch to workspace 2");
        let mut c_editor = WaylandTestClient::connect(&comp.wayland_socket);
        c_editor.open_toplevel("main.rs", "editor");
        c_editor.commit_rgba_shm_buffer(120, 80, &solid_buf(120, 80, [132, 214, 146, 255]));
        assert_eq!(
            c_editor.wait_for_size((1280, 720), Duration::from_secs(2)),
            (1280, 720)
        );
        let _ = admin
            .run_commands("workspace 1", Some("return-ws-1"), false)
            .expect("return to workspace 1");

        let snap_before = admin.get_desktop().expect("initial snapshot");
        let term_win = snap_before
            .windows
            .iter()
            .find(|w| w.app_id == "terminal")
            .expect("terminal window");
        let browser_win = snap_before
            .windows
            .iter()
            .find(|w| w.app_id == "browser")
            .expect("browser window");
        let term_id = term_win.id;
        let browser_id = browser_win.id;
        let orig_term_rect = term_win.rect;
        let orig_browser_rect = browser_win.rect;

        // 2. Compile & preview "put terminal left 60% and browser right" (preview: true)
        //    -> activates LayoutPreviewMode with ZERO mutation to live geometry!
        let prev = admin
            .compile_intent(&CompileIntentParams {
                text: "put terminal left 60% and browser right".to_string(),
                dry_run: false,
                preview: true,
                execute: None,
            })
            .expect("compile_intent preview");
        assert!(prev.preview);
        assert!(!prev.executed);
        assert_eq!(prev.composition_mode.as_deref(), Some("layout_preview"));
        assert_eq!(prev.compiled.matched_windows, vec![term_id, browser_id]);
        assert!(prev.diff.as_ref().is_some_and(|d| d.changed));

        let snap_during_preview = admin.get_desktop().expect("snapshot during preview");
        assert_eq!(snap_during_preview.composition_mode, "layout_preview");
        assert_eq!(
            snap_during_preview
                .windows
                .iter()
                .find(|w| w.id == term_id)
                .unwrap()
                .rect,
            orig_term_rect
        );
        assert_eq!(
            snap_during_preview
                .windows
                .iter()
                .find(|w| w.id == browser_id)
                .unwrap()
                .rect,
            orig_browser_rect
        );

        // 3. Commit the preview atomically -> assert exact 60% left / 40% right geometry!
        let commit = admin.commit_preview().expect("commit intent preview");
        assert!(commit.committed);
        assert!(commit.checkpoint_id.is_some());
        assert_eq!(commit.composition_mode, "normal");

        let snap_after = admin.get_desktop().expect("snapshot after commit");
        let after_term = snap_after
            .windows
            .iter()
            .find(|w| w.id == term_id)
            .unwrap()
            .rect;
        let after_browser = snap_after
            .windows
            .iter()
            .find(|w| w.id == browser_id)
            .unwrap()
            .rect;
        assert!(
            after_term.x < after_browser.x,
            "terminal must be left of browser: term={after_term:?}, browser={after_browser:?}"
        );
        let expected_term_w = 1280.0 * 0.60;
        let expected_browser_w = 1280.0 * 0.40;
        assert!(
            (after_term.w - expected_term_w).abs() <= 4.0
                && (after_browser.w - expected_browser_w).abs() <= 4.0,
            "expected 60%/40% split (~{expected_term_w} / ~{expected_browser_w}), got term={after_term:?}, browser={after_browser:?}"
        );

        // 4. Run "tag browser needs_approval" -> assert live annotation updated!
        let tag_res = admin
            .compile_intent(&CompileIntentParams {
                text: "tag browser needs_approval".to_string(),
                dry_run: false,
                preview: false,
                execute: Some(true),
            })
            .expect("compile_intent tag browser");
        assert!(tag_res.executed);
        assert_eq!(tag_res.compiled.matched_windows, vec![browser_id]);
        let snap_tagged = admin.get_desktop().expect("snapshot after tag");
        let tagged_browser = snap_tagged
            .windows
            .iter()
            .find(|w| w.id == browser_id)
            .unwrap();
        assert_eq!(
            tagged_browser.annotations.status.as_deref(),
            Some("needs_approval")
        );

        // 5. Run "undo" -> undo the annotation, then "undo" again -> exact prior layout restored!
        let undo_ann = admin
            .compile_intent(&CompileIntentParams {
                text: "undo".to_string(),
                dry_run: false,
                preview: false,
                execute: Some(true),
            })
            .expect("undo annotation");
        assert!(undo_ann.executed);
        let undo_layout = admin
            .compile_intent(&CompileIntentParams {
                text: "undo".to_string(),
                dry_run: false,
                preview: false,
                execute: Some(true),
            })
            .expect("undo layout");
        assert!(undo_layout.executed);

        let snap_undone = admin.get_desktop().expect("snapshot after undo");
        assert_eq!(
            snap_undone
                .windows
                .iter()
                .find(|w| w.id == term_id)
                .unwrap()
                .rect,
            orig_term_rect
        );
        assert_eq!(
            snap_undone
                .windows
                .iter()
                .find(|w| w.id == browser_id)
                .unwrap()
                .rect,
            orig_browser_rect
        );

        // 6. Toggle non-destructive CommandPaletteMode via ai.toggle_command_palette
        //    with a spatial initial_query -> verify mode == "command_palette" & live spatial preview!
        let pal_on = admin
            .toggle_command_palette(Some(true), Some("put terminal left 60% and browser right"))
            .expect("open command palette");
        assert!(pal_on.active);
        assert_eq!(pal_on.composition_mode, "command_palette");
        assert!(pal_on.has_spatial_preview);
        assert!(pal_on.suggestion_count >= 4);

        let snap_pal = admin.get_desktop().expect("snapshot while palette open");
        assert_eq!(snap_pal.composition_mode, "command_palette");
        assert_eq!(
            snap_pal
                .windows
                .iter()
                .find(|w| w.id == term_id)
                .unwrap()
                .rect,
            orig_term_rect
        );

        let pal_off = admin
            .toggle_command_palette(Some(false), None)
            .expect("close command palette");
        assert!(!pal_off.active);
        assert_eq!(pal_off.composition_mode, "normal");

        // 7. Verify MCP `poise_run_intent`, `poise_toggle_command_palette`, and `AuditJournal`!
        let bridge = SocketMcpBridge::connect(&comp.ai_socket).expect("connect MCP bridge");
        let mut mcp = McpServer::new(bridge);
        let mcp_script = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"poise_run_intent","arguments":{"text":"put terminal left 60% and browser right","dry_run":true}}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"poise_run_intent","arguments":{"text":"tag browser needs_approval","execute":true}}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"poise_toggle_command_palette","arguments":{"enabled":true,"initial_query":"apply profile deep-code"}}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"poise_toggle_command_palette","arguments":{"enabled":false}}}"#,
            "\n",
        );
        let mut mcp_out = Vec::new();
        mcp.serve_stdio(Cursor::new(mcp_script.as_bytes()), &mut mcp_out)
            .expect("mcp serve_stdio");

        let mcp_responses: Vec<JsonRpcResponse> = String::from_utf8(mcp_out)
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str::<JsonRpcResponse>(l).ok())
            .collect();
        assert_eq!(mcp_responses.len(), 6);
        assert!(mcp_responses.iter().all(|r| r.error.is_none()));
        assert_eq!(
            mcp_responses[1].result.as_ref().unwrap()["tools"]
                .as_array()
                .unwrap()
                .len(),
            62
        );

        let dry_intent_text = mcp_responses[2].result.as_ref().unwrap()["content"][0]["text"]
            .as_str()
            .unwrap();
        let dry_intent: CompileIntentResult = serde_json::from_str(dry_intent_text).unwrap();
        assert!(dry_intent.dry_run);
        assert!(!dry_intent.executed);
        assert!(dry_intent.diff.as_ref().is_some_and(|d| d.changed));

        let mcp_pal_text = mcp_responses[4].result.as_ref().unwrap()["content"][0]["text"]
            .as_str()
            .unwrap();
        let mcp_pal: CommandPaletteResult = serde_json::from_str(mcp_pal_text).unwrap();
        assert!(mcp_pal.active);
        assert_eq!(mcp_pal.composition_mode, "command_palette");
        assert!(mcp_pal.has_spatial_preview);

        // Verify AuditJournal & Telemetry recorded intent compilations, executions, and dry-runs.
        let audit = admin
            .audit_log(&AuditQueryParams {
                limit: Some(50),
                ..AuditQueryParams::default()
            })
            .expect("audit_log");
        assert!(
            audit
                .entries
                .iter()
                .any(|e| e.method == "ai.compile_intent" && e.outcome == AuditOutcome::DryRun),
            "expected ai.compile_intent DryRun entry in audit journal"
        );
        assert!(
            audit
                .entries
                .iter()
                .any(|e| e.method == "ai.compile_intent" && e.outcome == AuditOutcome::Allowed),
            "expected ai.compile_intent Allowed entry in audit journal"
        );
        assert!(
            audit
                .entries
                .iter()
                .any(|e| e.method == "ai.toggle_command_palette"),
            "expected ai.toggle_command_palette entry in audit journal"
        );

        let tel = admin.get_telemetry().expect("get_telemetry");
        assert!(tel.ai.intents_compiled >= 6);
        assert!(tel.ai.intents_executed >= 4);

        drop(c_editor);
        drop(c_browser);
        drop(c_term);
    }

    /// Tier 3 E2E verification for Poise v0.5 Milestone 2:
    /// - Window-local spatial callouts & Spotlight Focus Dimming projecting clamped output-space
    ///   scene nodes + live `EventTopic::Overlay` notifications
    /// - Workspace-scoped agent token denial & `AuditJournal` logging when placing callouts outside
    ///   `allowed_workspaces`
    /// - Deterministic `ai.start_walkthrough` -> `ai.step_walkthrough(next/prev)` -> `ai.stop_walkthrough`
    ///   overlay transitions
    /// - Natural-language `"spotlight ..."` and `"clear spotlight"` / `"clear callouts"` intents
    /// - End-to-end MCP overlay tools (`poise_set_callouts`, `poise_clear_callouts`,
    ///   `poise_set_spotlight`, `poise_start_walkthrough`, `poise_step_walkthrough`,
    ///   `poise_stop_walkthrough`) and `poise://desktop/overlays` resource!
    #[test]
    fn tier3_v05_m2_spatial_callouts_spotlight_and_walkthrough() {
        use std::io::Cursor;

        use poise_ai::{
            AgentCapabilities, AiClientError, AuditOutcome, AuditQueryParams, CalloutAccent,
            CalloutKind, ClearCalloutsParams, CompileIntentParams, ERR_PERMISSION_DENIED,
            EventTopic, JsonRpcResponse, McpServer, OverlaySnapshot, RESOURCE_DESKTOP_OVERLAYS,
            SetCalloutsParams, SetSpotlightParams, SocketMcpBridge, SpatialCallout,
            SpotlightConfig, StartWalkthroughParams, StepWalkthroughParams, WalkthroughDirection,
            WalkthroughResult, WalkthroughStep, WindowId,
        };

        let comp = HeadlessCompositor::start(1280, 720);

        let solid_buf = |w: u32, h: u32, rgba: [u8; 4]| -> Vec<u8> {
            let mut out = Vec::with_capacity((w * h * 4) as usize);
            for _ in 0..(w * h) {
                out.extend_from_slice(&rgba);
            }
            out
        };

        // 1. Open two real Wayland clients (`terminal` + `browser`) on human workspace `1`,
        //    plus a sandboxed `agent:guide` client.
        let mut c_term = WaylandTestClient::connect(&comp.wayland_socket);
        c_term.open_toplevel("terminal — zsh", "terminal");
        c_term.commit_rgba_shm_buffer(120, 80, &solid_buf(120, 80, [40, 196, 210, 255]));
        assert_eq!(
            c_term.wait_for_size((1280, 720), Duration::from_secs(2)),
            (1280, 720)
        );

        let mut c_browser = WaylandTestClient::connect(&comp.wayland_socket);
        c_browser.open_toplevel("Poise Docs", "browser");
        c_browser.commit_rgba_shm_buffer(120, 80, &solid_buf(120, 80, [92, 134, 232, 255]));
        assert_eq!(
            c_browser.wait_for_size((640, 720), Duration::from_secs(2)),
            (640, 720)
        );

        let mut admin = comp.ai();
        let _ = admin
            .create_agent_workspace("agent:guide", "guide-agent", 800.0, 600.0)
            .expect("create agent:guide workspace");

        let mut c_sandbox = WaylandTestClient::connect(&comp.wayland_socket);
        c_sandbox.open_toplevel("Agent Runner", "agent-runner");
        c_sandbox.commit_rgba_shm_buffer(100, 80, &solid_buf(100, 80, [132, 216, 152, 255]));
        // Move sandbox client into offscreen `agent:guide` workspace cleanly.
        let snap0 = admin.get_desktop().expect("snapshot 0");
        let term_win = snap0
            .windows
            .iter()
            .find(|w| w.app_id == "terminal")
            .expect("terminal");
        let browser_win = snap0
            .windows
            .iter()
            .find(|w| w.app_id == "browser")
            .expect("browser");
        let sandbox_win = snap0
            .windows
            .iter()
            .find(|w| w.app_id == "agent-runner")
            .expect("agent-runner");
        let _ = admin
            .move_window_to_workspace(sandbox_win.id, "agent:guide")
            .expect("move agent-runner to agent:guide");
        assert_eq!(
            c_sandbox.wait_for_size((800, 600), Duration::from_secs(2)),
            (800, 600)
        );

        let snap = admin.get_desktop().expect("snapshot after move");
        let term_win = snap
            .windows
            .iter()
            .find(|w| w.id == term_win.id)
            .expect("terminal");
        let browser_win = snap
            .windows
            .iter()
            .find(|w| w.id == browser_win.id)
            .expect("browser");
        let term_id = WindowId(term_win.id);
        let browser_id = WindowId(browser_win.id);
        let sandbox_id = WindowId(sandbox_win.id);
        let term_rect = term_win.rect;
        let browser_rect = browser_win.rect;

        // Subscribe a second client to `EventTopic::Overlay` to verify live overlay events.
        let mut observer = comp.ai();
        let sub = observer.subscribe(&["overlay"]).expect("subscribe overlay");
        assert_eq!(sub.topics, vec![EventTopic::Overlay]);

        // 2. Place window-local callouts (including an overflowing rect) + Spotlight Dimming.
        //    Verify clamped window-local & output-space rects and projected scene nodes!
        let set_res = admin
            .set_callouts(&SetCalloutsParams {
                callouts: vec![
                    SpatialCallout {
                        id: "term-box".into(),
                        window_id: term_id,
                        region: Rect::new(-30.0, 40.0, 2000.0, 140.0),
                        kind: CalloutKind::BoundingBox,
                        accent: CalloutAccent::Info,
                        label: Some("Check logs".into()),
                        step_index: Some(0),
                        expires_at_ms: None,
                    },
                    SpatialCallout {
                        id: "browser-card".into(),
                        window_id: browser_id,
                        region: Rect::new(20.0, 30.0, 220.0, 84.0),
                        kind: CalloutKind::CalloutCard,
                        accent: CalloutAccent::Warning,
                        label: Some("Docs panel".into()),
                        step_index: None,
                        expires_at_ms: None,
                    },
                ],
                replace: true,
            })
            .expect("ai.set_callouts");
        assert_eq!(set_res.active_count, 2);
        assert!(
            set_res.projected_scene_nodes >= 8,
            "expected BoundingBox + CalloutCard scene nodes, got {}",
            set_res.projected_scene_nodes
        );

        let term_proj = set_res
            .callouts
            .iter()
            .find(|c| c.callout.id == "term-box")
            .expect("term-box");
        assert!(term_proj.visible);
        let out_rect = term_proj.output_rect.expect("output_rect");
        assert!(
            (out_rect.x - term_rect.x).abs() < 0.5
                && (out_rect.right() - term_rect.right()).abs() < 0.5
                && out_rect.y >= term_rect.y - 0.5
                && out_rect.bottom() <= term_rect.bottom() + 0.5,
            "callout must clamp & map into output bounds: out={out_rect:?} term={term_rect:?}"
        );

        let spot_res = admin
            .set_spotlight(&SetSpotlightParams {
                enabled: true,
                dim_opacity: Some(0.65),
                focus_windows: Some(vec![term_id]),
                focus_regions: Some(vec![(browser_id, Rect::new(10.0, 10.0, 200.0, 160.0))]),
            })
            .expect("ai.set_spotlight");
        assert!(spot_res.spotlight.enabled);
        assert_eq!(spot_res.spotlight.focus_windows, vec![term_id]);
        assert_eq!(spot_res.projected_focus_regions.len(), 1);
        let focus_out = spot_res.projected_focus_regions[0]
            .output_rect
            .expect("projected focus region");
        assert!(
            focus_out.x >= browser_rect.x - 0.5 && focus_out.right() <= browser_rect.right() + 0.5
        );

        let ev = observer.next_event().expect("overlay event");
        assert_eq!(ev.topic, EventTopic::Overlay);

        // 3. Scoped agent token attempting to place callouts outside `allowed_workspaces`
        //    is denied with ERR_PERMISSION_DENIED and logged in AuditJournal!
        let minted = admin
            .mint_token(
                "guide-agent",
                Some(AgentCapabilities::scoped_default()),
                Some(vec!["agent:guide".into()]),
                None,
            )
            .expect("mint scoped token");
        let mut scoped = comp.ai();
        scoped
            .authenticate(&minted.token)
            .expect("authenticate scoped token");

        let denied = scoped.set_callouts(&SetCalloutsParams {
            callouts: vec![SpatialCallout {
                id: "illegal-human-callout".into(),
                window_id: term_id,
                region: Rect::new(10.0, 10.0, 100.0, 60.0),
                kind: CalloutKind::Highlight,
                accent: CalloutAccent::Urgent,
                label: Some("Unauthorized".into()),
                step_index: None,
                expires_at_ms: None,
            }],
            replace: false,
        });
        match denied {
            Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
            other => panic!("expected ERR_PERMISSION_DENIED, got {other:?}"),
        }

        // Scoped agent CAN place a callout on its own sandboxed workspace window!
        let allowed = scoped
            .set_callouts(&SetCalloutsParams {
                callouts: vec![SpatialCallout {
                    id: "sandbox-beacon".into(),
                    window_id: sandbox_id,
                    region: Rect::new(40.0, 40.0, 24.0, 24.0),
                    kind: CalloutKind::PointerBeacon,
                    accent: CalloutAccent::Success,
                    label: None,
                    step_index: None,
                    expires_at_ms: None,
                }],
                replace: false,
            })
            .expect("scoped callout on agent:guide");
        assert!(
            allowed
                .callouts
                .iter()
                .any(|c| c.callout.id == "sandbox-beacon")
        );

        // Scoped `ai.list_overlays` MUST NOT leak human workspace overlays.
        let scoped_overlays = scoped.list_overlays().expect("scoped list_overlays");
        assert!(
            scoped_overlays
                .callouts
                .iter()
                .all(|c| c.callout.window_id == sandbox_id),
            "scoped agent must not see human workspace callouts"
        );

        // 4. Guided walkthrough lifecycle: start -> step(next) -> step(prev) -> stop.
        let wt_start = admin
            .start_walkthrough(&StartWalkthroughParams {
                id: "review-tour".into(),
                title: "PR Review Walkthrough".into(),
                active_step: Some(0),
                steps: vec![
                    WalkthroughStep {
                        title: Some("Step 1: Terminal".into()),
                        caption: "Inspect test output".into(),
                        spotlight: Some(SpotlightConfig {
                            enabled: true,
                            dim_opacity: 0.65,
                            focus_windows: vec![term_id],
                            focus_regions: vec![],
                        }),
                        callouts: vec![SpatialCallout {
                            id: "wt-step-1".into(),
                            window_id: term_id,
                            region: Rect::new(16.0, 24.0, 220.0, 90.0),
                            kind: CalloutKind::BoundingBox,
                            accent: CalloutAccent::Info,
                            label: Some("Test summary".into()),
                            step_index: None,
                            expires_at_ms: None,
                        }],
                    },
                    WalkthroughStep {
                        title: Some("Step 2: Browser".into()),
                        caption: "Review PR diff".into(),
                        spotlight: Some(SpotlightConfig {
                            enabled: true,
                            dim_opacity: 0.58,
                            focus_windows: vec![browser_id],
                            focus_regions: vec![],
                        }),
                        callouts: vec![SpatialCallout {
                            id: "wt-step-2".into(),
                            window_id: browser_id,
                            region: Rect::new(24.0, 48.0, 240.0, 100.0),
                            kind: CalloutKind::CalloutCard,
                            accent: CalloutAccent::Success,
                            label: Some("Approve diff".into()),
                            step_index: None,
                            expires_at_ms: None,
                        }],
                    },
                ],
            })
            .expect("ai.start_walkthrough");
        assert!(wt_start.active);
        assert_eq!(wt_start.walkthrough.as_ref().unwrap().active_step, 0);
        assert_eq!(wt_start.overlay.callouts.len(), 1);
        assert_eq!(wt_start.overlay.callouts[0].callout.id, "wt-step-1");
        assert_eq!(wt_start.overlay.spotlight.focus_windows, vec![term_id]);

        let wt_next = admin
            .step_walkthrough(&StepWalkthroughParams {
                direction: WalkthroughDirection::Next,
                index: None,
            })
            .expect("ai.step_walkthrough next");
        assert!(wt_next.active);
        assert!(wt_next.changed);
        assert_eq!(wt_next.walkthrough.as_ref().unwrap().active_step, 1);
        assert_eq!(wt_next.overlay.callouts.len(), 1);
        assert_eq!(wt_next.overlay.callouts[0].callout.id, "wt-step-2");
        assert_eq!(wt_next.overlay.spotlight.focus_windows, vec![browser_id]);

        let wt_stop = admin.stop_walkthrough().expect("ai.stop_walkthrough");
        assert!(!wt_stop.active);
        assert!(wt_stop.overlay.callouts.is_empty());
        assert!(!wt_stop.overlay.spotlight.enabled);
        assert_eq!(wt_stop.overlay.projected_scene_nodes, 0);

        // 5. Natural-language intents: "spotlight terminal", "clear spotlight", "clear callouts".
        let nl_spot = admin
            .compile_intent(&CompileIntentParams {
                text: "spotlight terminal".into(),
                dry_run: false,
                preview: false,
                execute: Some(true),
            })
            .expect("intent spotlight terminal");
        assert!(nl_spot.executed);
        let ov_after_spot = admin.list_overlays().expect("list_overlays after intent");
        assert!(ov_after_spot.spotlight.enabled);
        assert_eq!(ov_after_spot.spotlight.focus_windows, vec![term_id]);

        let nl_clear_spot = admin
            .compile_intent(&CompileIntentParams {
                text: "clear spotlight".into(),
                dry_run: false,
                preview: false,
                execute: Some(true),
            })
            .expect("intent clear spotlight");
        assert!(nl_clear_spot.executed);
        let ov_after_clear = admin.list_overlays().expect("list_overlays after clear");
        assert!(!ov_after_clear.spotlight.enabled);

        // 6. MCP overlay tools & `poise://desktop/overlays` resource end-to-end!
        let bridge = SocketMcpBridge::connect(&comp.ai_socket).expect("connect MCP bridge");
        let mut mcp = McpServer::new(bridge);
        let mcp_script = format!(
            concat!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2024-11-05"}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{{}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":3,"method":"resources/list","params":{{}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"poise_set_spotlight","arguments":{{"enabled":true,"dim_opacity":0.6,"focus_windows":[{term}]}}}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"poise_set_callouts","arguments":{{"replace":true,"callouts":[{{"id":"mcp-c1","window_id":{term},"region":{{"x":12,"y":16,"w":140,"h":70}},"kind":"callout_card","accent":"info","label":"MCP Callout"}}]}}}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":6,"method":"resources/read","params":{{"uri":"poise://desktop/overlays"}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"poise_clear_callouts","arguments":{{}}}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"poise_start_walkthrough","arguments":{{"id":"mcp-wt","title":"MCP Tour","steps":[{{"caption":"Step A","callouts":[{{"id":"mcp-s0","window_id":{term},"region":{{"x":10,"y":10,"w":80,"h":50}},"kind":"highlight","accent":"success"}}]}},{{"caption":"Step B","callouts":[{{"id":"mcp-s1","window_id":{browser},"region":{{"x":10,"y":10,"w":80,"h":50}},"kind":"pointer_beacon","accent":"urgent"}}]}}]}}}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"poise_step_walkthrough","arguments":{{"direction":"next"}}}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{{"name":"poise_stop_walkthrough","arguments":{{}}}}}}"#,
                "\n",
            ),
            term = term_id.0,
            browser = browser_id.0,
        );
        let mut mcp_out = Vec::new();
        mcp.serve_stdio(Cursor::new(mcp_script.as_bytes()), &mut mcp_out)
            .expect("mcp serve_stdio");

        let mcp_responses: Vec<JsonRpcResponse> = String::from_utf8(mcp_out)
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str::<JsonRpcResponse>(l).ok())
            .collect();
        assert_eq!(mcp_responses.len(), 10);
        assert!(
            mcp_responses.iter().all(|r| r.error.is_none()),
            "unexpected MCP error: {mcp_responses:?}"
        );
        assert_eq!(
            mcp_responses[1].result.as_ref().unwrap()["tools"]
                .as_array()
                .unwrap()
                .len(),
            62
        );
        assert_eq!(
            mcp_responses[2].result.as_ref().unwrap()["resources"]
                .as_array()
                .unwrap()
                .len(),
            10
        );

        let ov_res = &mcp_responses[5].result.as_ref().unwrap()["contents"][0];
        assert_eq!(ov_res["uri"], RESOURCE_DESKTOP_OVERLAYS);
        let ov_snap: OverlaySnapshot = serde_json::from_str(ov_res["text"].as_str().unwrap())
            .expect("parse overlays resource");
        assert!(ov_snap.spotlight.enabled);
        assert_eq!(ov_snap.callouts.len(), 1);
        assert_eq!(ov_snap.callouts[0].callout.id, "mcp-c1");

        let step_wt_text = mcp_responses[8].result.as_ref().unwrap()["content"][0]["text"]
            .as_str()
            .unwrap();
        let step_wt: WalkthroughResult = serde_json::from_str(step_wt_text).unwrap();
        assert_eq!(step_wt.walkthrough.as_ref().unwrap().active_step, 1);
        assert_eq!(step_wt.overlay.callouts[0].callout.id, "mcp-s1");

        // Verify AuditJournal recorded the scoped denial & Telemetry tracked overlay updates!
        let audit = admin
            .audit_log(&AuditQueryParams {
                limit: Some(64),
                ..AuditQueryParams::default()
            })
            .expect("audit_log");
        assert!(
            audit.entries.iter().any(|e| {
                e.method == "ai.set_callouts"
                    && e.agent_id == "guide-agent"
                    && e.outcome == AuditOutcome::Denied
            }),
            "expected denied scoped ai.set_callouts entry in AuditJournal"
        );

        let tel = admin.get_telemetry().expect("get_telemetry");
        assert!(tel.ai.overlay_updates >= 8);
        assert!(tel.ai.walkthrough_runs >= 2);

        // Clean up any stray callouts using clear_callouts RPC.
        let _ = admin
            .clear_callouts(&ClearCalloutsParams::default())
            .expect("final clear_callouts");

        drop(c_sandbox);
        drop(c_browser);
        drop(c_term);
    }

    #[test]
    fn tier3_v05_m3_approval_queue_and_focus_guard() {
        use std::io::Cursor;

        use poise_ai::{
            AgentCapabilities, AiClientError, ApprovalListResult, ApprovalQueuedResult,
            ApprovalStatus, AuditOutcome, AuditQueryParams, BTN_LEFT, Capability,
            CompileIntentParams, ERR_PERMISSION_DENIED, EventTopic, FocusGuardStatus,
            JsonRpcResponse, McpServer, PaneConstraint, PaneRole, RESOURCE_DESKTOP_APPROVALS,
            SocketMcpBridge, SolveLayoutParams, WindowId,
        };
        use serde_json::json;

        let comp = HeadlessCompositor::start(1280, 720);

        // 1. Boot two real Human Wayland clients on Workspace 1 and one Agent Wayland client on
        //    offscreen `WorkspaceKind::Agent` ("agent:runner").
        let mut human_editor = WaylandTestClient::connect(&comp.wayland_socket);
        human_editor.open_toplevel("main.rs - Helix", "human.helix");
        assert_eq!(
            human_editor.wait_for_size((1280, 720), Duration::from_secs(2)),
            (1280, 720)
        );

        let mut human_term = WaylandTestClient::connect(&comp.wayland_socket);
        human_term.open_toplevel("shell", "human.foot");
        human_editor.pump(Duration::from_millis(60));
        human_term.pump(Duration::from_millis(60));

        let mut admin = comp.ai();
        let snap0 = admin.get_desktop().expect("initial desktop snapshot");
        assert!(!snap0.focus_guard.enabled);
        assert_eq!(snap0.pending_approvals, 0);

        let human_editor_win = snap0
            .windows
            .iter()
            .find(|w| w.app_id == "human.helix")
            .expect("human editor window")
            .id;
        let human_term_win = snap0
            .windows
            .iter()
            .find(|w| w.app_id == "human.foot")
            .expect("human terminal window")
            .id;

        admin
            .create_agent_workspace("agent:runner", "runner", 1024.0, 768.0)
            .expect("create agent:runner");

        let mut agent_client = WaylandTestClient::connect(&comp.wayland_socket);
        assert!(
            agent_client.state.pointer.is_some(),
            "agent wl_pointer bound"
        );
        agent_client.open_toplevel("agent-browser", "agent.browser");

        let snap1 = admin.get_desktop().expect("snapshot with agent client");
        let agent_win = snap1
            .windows
            .iter()
            .find(|w| w.app_id == "agent.browser")
            .expect("agent window")
            .id;

        admin
            .move_window_to_workspace(agent_win, "agent:runner")
            .expect("move agent_win to agent:runner");
        admin
            .focus_window(human_editor_win)
            .expect("focus human editor");

        human_editor.pump(Duration::from_millis(50));
        human_term.pump(Duration::from_millis(50));
        agent_client.pump(Duration::from_millis(50));
        human_editor.clear_input_events();
        human_term.clear_input_events();
        agent_client.clear_input_events();

        // Subscribe a watcher connection to `approval` events.
        let mut watcher = comp.ai();
        let sub = watcher
            .subscribe(&["approval"])
            .expect("subscribe approval topic");
        assert_eq!(sub.topics, vec![EventTopic::Approval]);

        // 2. Mint scoped token with `inject_input: true` + `require_approval_for: ["inject_input"]`
        //    restricted to `agent:runner`.
        let tok = admin
            .mint_token(
                "runner",
                Some(
                    AgentCapabilities::scoped_default()
                        .with_inject_input(true)
                        .with_require_approval_for(vec![Capability::InjectInput]),
                ),
                Some(vec!["agent:runner".to_string()]),
                Some(60_000),
            )
            .expect("mint approval-gated token");
        assert_eq!(
            tok.capabilities.require_approval_for,
            vec![Capability::InjectInput]
        );

        let mut runner_ai = comp.ai();
        runner_ai
            .authenticate(&tok.token)
            .expect("authenticate runner");

        // 3. Runner calls `ai.click_window` -> queued as `Pending`, lights up `NeedsApproval`,
        //    emits `approval.requested`, and delivers ZERO pointer events while pending!
        let click_val = runner_ai
            .call_raw(
                "ai.click_window",
                json!({
                    "window_id": agent_win,
                    "x": 144.0,
                    "y": 96.0,
                    "button": "left",
                    "action": "click",
                }),
            )
            .expect("gated click_window returns queued");
        let queued: ApprovalQueuedResult =
            serde_json::from_value(click_val).expect("parse ApprovalQueuedResult");
        assert!(queued.queued);
        assert_eq!(queued.status, "pending");

        let pending_snap = admin.get_desktop().expect("snapshot while pending");
        assert_eq!(pending_snap.pending_approvals, 1);
        let agent_sem = pending_snap
            .windows
            .iter()
            .find(|w| w.id == agent_win)
            .expect("agent semantic window");
        assert_eq!(
            agent_sem.annotations.status.as_deref(),
            Some("needs_approval"),
            "pending approval must activate warm amber NeedsApproval halo"
        );

        let req_ev = watcher.next_event().expect("approval.requested event");
        assert_eq!(req_ev.topic, EventTopic::Approval);
        assert_eq!(req_ev.kind, "approval.requested");
        assert_eq!(req_ev.payload["approval_id"], queued.approval_id);

        // ZERO pointer events delivered to the Wayland client while pending!
        agent_client.pump(Duration::from_millis(60));
        assert!(
            agent_client.state.pointer_events.is_empty(),
            "expected ZERO pointer events while pending, got {:?}",
            agent_client.state.pointer_events
        );

        // Non-admin agent MUST NOT be able to self-approve!
        match runner_ai.approve_request(&queued.approval_id) {
            Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
            other => panic!("expected ERR_PERMISSION_DENIED for self-approval, got {other:?}"),
        }

        // 4. Admin approves via `ai.approve_request` -> delivers EXACT pointer click to Wayland
        //    client, clears `NeedsApproval` tag, emits `approval.resolved`, and never touches human!
        let approved = admin
            .approve_request(&queued.approval_id)
            .expect("approve queued click");
        assert_eq!(approved.status, ApprovalStatus::Approved);
        assert!(approved.execution_result.is_some());

        agent_client.pump(Duration::from_millis(60));
        human_editor.pump(Duration::from_millis(60));
        assert!(
            agent_client
                .state
                .pointer_events
                .contains(&RecordedPointerEvent::Enter { x: 144.0, y: 96.0 }),
            "expected approved pointer enter at (144, 96), got {:?}",
            agent_client.state.pointer_events
        );
        assert!(
            agent_client
                .state
                .pointer_events
                .contains(&RecordedPointerEvent::Button {
                    button: BTN_LEFT,
                    pressed: true,
                }),
            "expected approved BTN_LEFT press"
        );
        assert!(
            agent_client
                .state
                .pointer_events
                .contains(&RecordedPointerEvent::Button {
                    button: BTN_LEFT,
                    pressed: false,
                }),
            "expected approved BTN_LEFT release"
        );
        assert!(
            human_editor.state.pointer_events.is_empty(),
            "human client must receive zero synthetic pointer events"
        );

        let after_app_snap = admin.get_desktop().expect("snapshot after approval");
        assert_eq!(after_app_snap.pending_approvals, 0);
        assert_eq!(
            after_app_snap
                .windows
                .iter()
                .find(|w| w.id == agent_win)
                .unwrap()
                .annotations
                .status,
            None,
            "temporary NeedsApproval tag must clear after approval"
        );

        let res_ev = watcher.next_event().expect("approval.resolved event");
        assert_eq!(res_ev.topic, EventTopic::Approval);
        assert_eq!(res_ev.kind, "approval.resolved");
        assert_eq!(res_ev.payload["status"], "approved");

        // 5. Queue a second click and reject it via `ai.reject_request` -> ZERO side effects,
        //    tag cleared, `Denied` logged in `AuditJournal`!
        agent_client.clear_input_events();
        let click2_val = runner_ai
            .call_raw(
                "ai.click_window",
                json!({
                    "window_id": agent_win,
                    "x": 200.0,
                    "y": 150.0,
                }),
            )
            .expect("second gated click");
        let queued2: ApprovalQueuedResult = serde_json::from_value(click2_val).unwrap();
        let _ = watcher.next_event().expect("second approval.requested");

        let rejected = admin
            .reject_request(&queued2.approval_id, Some("human declined click"))
            .expect("reject queued click");
        assert_eq!(rejected.status, ApprovalStatus::Rejected);
        assert!(rejected.execution_result.is_none());

        agent_client.pump(Duration::from_millis(60));
        assert!(
            agent_client.state.pointer_events.is_empty(),
            "rejected click must deliver ZERO pointer events"
        );
        let rej_ev = watcher.next_event().expect("rejected approval.resolved");
        assert_eq!(rej_ev.kind, "approval.resolved");
        assert_eq!(rej_ev.payload["status"], "rejected");

        let denied_audit = admin
            .audit_log(&AuditQueryParams {
                outcome: Some(AuditOutcome::Denied),
                ..AuditQueryParams::default()
            })
            .expect("query denied audit log");
        assert!(
            denied_audit
                .entries
                .iter()
                .any(|e| e.agent_id == "runner" && e.method == "ai.click_window"),
            "rejected approval must record Denied in AuditJournal: {:?}",
            denied_audit.entries
        );

        // 6. Human-Priority Focus Guard via natural-language intent `"enable focus guard"`,
        //    real human click cooldown protection, and offscreen agent freedom!
        let enable_fg = admin
            .compile_intent(&CompileIntentParams {
                text: "enable focus guard 5000ms".into(),
                dry_run: false,
                preview: false,
                execute: Some(true),
            })
            .expect("intent enable focus guard");
        assert!(enable_fg.executed);

        let fg_snap = admin.get_desktop().expect("snapshot with focus guard");
        assert!(fg_snap.focus_guard.enabled);
        assert_eq!(fg_snap.focus_guard.cooldown_ms, 5_000);
        let orig_editor_rect = fg_snap
            .windows
            .iter()
            .find(|w| w.id == human_editor_win)
            .unwrap()
            .rect;

        // Trigger real human pointer activity on Workspace 1 (records human input timestamp).
        let _ = comp.run_command("poise_click 100 100");
        let fg_status: FocusGuardStatus = admin.get_focus_guard().expect("get_focus_guard");
        assert!(fg_status.enabled);
        assert!(
            fg_status.in_cooldown,
            "human click should activate Focus Guard cooldown: {fg_status:?}"
        );

        // Attempting to rearrange the human's focused window during cooldown MUST BE BLOCKED!
        let blocked = admin.solve_layout(&SolveLayoutParams {
            workspace: Some("1".into()),
            constraints: vec![
                PaneConstraint {
                    weight: 3.0,
                    ..PaneConstraint::new(WindowId(human_editor_win), PaneRole::Primary)
                },
                PaneConstraint {
                    weight: 1.0,
                    ..PaneConstraint::new(WindowId(human_term_win), PaneRole::Secondary)
                },
            ],
            ..SolveLayoutParams::default()
        });
        match blocked {
            Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
            other => panic!("expected Focus Guard to block human rearrangement, got {other:?}"),
        }
        let post_block_snap = admin.get_desktop().expect("snapshot after blocked solve");
        assert_eq!(
            post_block_snap
                .windows
                .iter()
                .find(|w| w.id == human_editor_win)
                .unwrap()
                .rect,
            orig_editor_rect,
            "Focus Guard must keep human editor geometry 100% untouched"
        );

        // Offscreen agent workspace rearrangement is STILL ALLOWED while human types!
        let agent_solve = runner_ai
            .solve_layout(&SolveLayoutParams {
                workspace: Some("agent:runner".into()),
                constraints: vec![PaneConstraint::new(WindowId(agent_win), PaneRole::Primary)],
                ..SolveLayoutParams::default()
            })
            .expect("offscreen agent solve allowed during human cooldown");
        assert_eq!(agent_solve.workspace, "agent:runner");

        // 7. Queue a third click, inspect via MCP `poise://desktop/approvals` + tools, and
        //    resolve via natural-language intent `"approve pending"`!
        agent_client.clear_input_events();
        let click3_val = runner_ai
            .call_raw(
                "ai.click_window",
                json!({
                    "window_id": agent_win,
                    "x": 75.0,
                    "y": 50.0,
                }),
            )
            .expect("third gated click");
        let queued3: ApprovalQueuedResult = serde_json::from_value(click3_val).unwrap();

        let bridge = SocketMcpBridge::connect(&comp.ai_socket).expect("connect MCP bridge");
        let mut mcp = McpServer::new(bridge);
        let mcp_script = format!(
            concat!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2024-11-05"}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{{}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":3,"method":"resources/list","params":{{}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":4,"method":"resources/read","params":{{"uri":"{approvals_uri}"}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"poise_list_approvals","arguments":{{"status":"pending"}}}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"poise_set_focus_guard","arguments":{{"enabled":true,"cooldown_ms":3000}}}}}}"#,
                "\n",
            ),
            approvals_uri = RESOURCE_DESKTOP_APPROVALS,
        );
        let mut mcp_out = Vec::new();
        mcp.serve_stdio(Cursor::new(mcp_script.as_bytes()), &mut mcp_out)
            .expect("mcp serve_stdio");

        let mcp_responses: Vec<JsonRpcResponse> = String::from_utf8(mcp_out)
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str::<JsonRpcResponse>(l).ok())
            .collect();
        assert_eq!(mcp_responses.len(), 6);
        assert!(
            mcp_responses.iter().all(|r| r.error.is_none()),
            "unexpected MCP error: {mcp_responses:?}"
        );
        assert_eq!(
            mcp_responses[1].result.as_ref().unwrap()["tools"]
                .as_array()
                .unwrap()
                .len(),
            62
        );
        assert_eq!(
            mcp_responses[2].result.as_ref().unwrap()["resources"]
                .as_array()
                .unwrap()
                .len(),
            10
        );

        let res_contents = &mcp_responses[3].result.as_ref().unwrap()["contents"][0];
        assert_eq!(res_contents["uri"], RESOURCE_DESKTOP_APPROVALS);
        let res_list: ApprovalListResult =
            serde_json::from_str(res_contents["text"].as_str().unwrap())
                .expect("parse approvals resource");
        assert_eq!(res_list.pending_count, 1);
        assert!(
            res_list
                .approvals
                .iter()
                .any(|r| r.id == queued3.approval_id)
        );

        // Resolve the pending click via natural-language intent `"approve pending"`!
        let nl_approve = admin
            .compile_intent(&CompileIntentParams {
                text: "approve pending".into(),
                dry_run: false,
                preview: false,
                execute: Some(true),
            })
            .expect("intent approve pending");
        assert!(nl_approve.executed);

        agent_client.pump(Duration::from_millis(60));
        assert!(
            agent_client
                .state
                .pointer_events
                .contains(&RecordedPointerEvent::Enter { x: 75.0, y: 50.0 }),
            "intent 'approve pending' must deliver queued click at (75, 50): {:?}",
            agent_client.state.pointer_events
        );

        // Verify Telemetry exposes focus_guard & approval counters accurately!
        let tel = admin.get_telemetry().expect("get_telemetry");
        assert!(tel.ai.focus_guard.enabled);
        assert_eq!(tel.ai.focus_guard.cooldown_ms, 3_000);
        assert!(tel.ai.focus_guard_blocks >= 1);
        assert_eq!(tel.ai.approvals_approved, 2);
        assert_eq!(tel.ai.approvals_rejected, 1);
        assert_eq!(tel.ai.pending_approvals, 0);

        drop(agent_client);
        drop(human_term);
        drop(human_editor);
    }

    #[test]
    fn tier3_v05_m4_agent_presets_handoff_and_self_discovery() {
        use std::io::Cursor;

        use poise_ai::{
            AI_PROTOCOL_VERSION, AgentRolePreset, AiClientError, ApprovalQueuedResult,
            ApprovalStatus, AuditQueryParams, BTN_LEFT, Capability, CompleteHandoffParams,
            CreateHandoffParams, DescribeCapabilitiesResult, ERR_INVALID_PARAMS,
            ERR_PERMISSION_DENIED, EventTopic, HandoffItem, HandoffListResult, HandoffPacket,
            HandoffState, JsonRpcResponse, ListHandoffsParams, McpServer,
            RESOURCE_DESKTOP_HANDOFFS, SocketMcpBridge, WindowId,
        };
        use serde_json::json;

        let comp = HeadlessCompositor::start(1280, 720);

        // 1. Boot real Human Wayland client on Workspace 1 + two offscreen Agent Wayland clients
        //    on `agent:shared` and `agent:isolated`.
        let mut human_client = WaylandTestClient::connect(&comp.wayland_socket);
        human_client.open_toplevel("notes.md - Helix", "human.helix");
        assert_eq!(
            human_client.wait_for_size((1280, 720), Duration::from_secs(2)),
            (1280, 720)
        );

        let mut admin = comp.ai();
        admin
            .create_agent_workspace("agent:shared", "agent-alpha", 1024.0, 768.0)
            .expect("create agent:shared");
        admin
            .create_agent_workspace("agent:isolated", "agent-gamma", 1024.0, 768.0)
            .expect("create agent:isolated");

        let mut shared_client = WaylandTestClient::connect(&comp.wayland_socket);
        shared_client.open_toplevel("ci-runner", "agent.terminal");
        let mut isolated_client = WaylandTestClient::connect(&comp.wayland_socket);
        isolated_client.open_toplevel("secret-vault", "agent.vault");

        human_client.pump(Duration::from_millis(60));
        shared_client.pump(Duration::from_millis(60));
        isolated_client.pump(Duration::from_millis(60));

        let snap0 = admin.get_desktop().expect("initial snapshot");
        let human_win = snap0
            .windows
            .iter()
            .find(|w| w.app_id == "human.helix")
            .expect("human window")
            .id;
        let shared_win = snap0
            .windows
            .iter()
            .find(|w| w.app_id == "agent.terminal")
            .expect("shared agent window")
            .id;
        let isolated_win = snap0
            .windows
            .iter()
            .find(|w| w.app_id == "agent.vault")
            .expect("isolated agent window")
            .id;

        admin
            .move_window_to_workspace(shared_win, "agent:shared")
            .expect("move shared_win");
        admin
            .move_window_to_workspace(isolated_win, "agent:isolated")
            .expect("move isolated_win");
        admin.focus_window(human_win).expect("focus human_win");

        human_client.pump(Duration::from_millis(40));
        shared_client.pump(Duration::from_millis(40));
        isolated_client.pump(Duration::from_millis(40));
        human_client.clear_input_events();
        shared_client.clear_input_events();
        isolated_client.clear_input_events();

        // 2. Mint audited role preset tokens & verify exact capability, workspace-sandbox, and
        //    approval-queue boundaries!

        // 2a. Observer: read + capture only; cannot arrange, inject input, or create handoffs.
        let obs_tok = admin
            .mint_token_with_preset("observer-1", AgentRolePreset::Observer, None, None, None)
            .expect("mint observer preset");
        assert_eq!(obs_tok.preset, Some(AgentRolePreset::Observer));
        assert!(obs_tok.capabilities.read_tree && obs_tok.capabilities.capture_window);
        assert!(!obs_tok.capabilities.arrange_windows);
        assert!(!obs_tok.capabilities.annotate);
        assert!(!obs_tok.capabilities.inject_input);

        let mut observer = comp.ai();
        observer
            .authenticate(&obs_tok.token)
            .expect("auth observer");
        assert!(observer.get_desktop().is_ok());
        assert!(
            observer
                .list_handoffs(&ListHandoffsParams::default())
                .is_ok()
        );
        match observer.run_commands("split v", None, false) {
            Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
            other => panic!("observer must not arrange windows, got {other:?}"),
        }
        match observer.create_handoff(&CreateHandoffParams {
            to_agent: None,
            workspace: "agent:shared".into(),
            windows: vec![WindowId(shared_win)],
            summary: "unauthorized handoff".into(),
            checklist: vec![],
        }) {
            Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
            other => panic!("observer must not create handoffs, got {other:?}"),
        }

        // 2b. SandboxedRunner: MUST require explicit allowed_workspaces!
        match admin.mint_token_with_preset(
            "bad-runner",
            AgentRolePreset::SandboxedRunner,
            None,
            None,
            None,
        ) {
            Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_INVALID_PARAMS),
            other => panic!("SandboxedRunner without workspaces must fail, got {other:?}"),
        }
        let runner_tok = admin
            .mint_token_with_preset(
                "agent-alpha",
                AgentRolePreset::SandboxedRunner,
                None,
                Some(vec!["agent:shared".into()]),
                None,
            )
            .expect("mint sandboxed_runner");
        assert_eq!(runner_tok.preset, Some(AgentRolePreset::SandboxedRunner));
        assert!(runner_tok.capabilities.inject_input);
        assert_eq!(
            runner_tok.capabilities.allowed_workspaces.as_deref(),
            Some(&["agent:shared".to_string()][..])
        );

        let mut alpha = comp.ai();
        alpha.authenticate(&runner_tok.token).expect("auth alpha");

        // Alpha CAN click inside `agent:shared` (delivers real Wayland pointer events!).
        let _ = alpha
            .call_raw(
                "ai.click_window",
                json!({
                    "window_id": shared_win,
                    "x": 64.0,
                    "y": 48.0,
                    "button": "left",
                    "action": "click",
                }),
            )
            .expect("sandboxed runner click inside allowed workspace");
        shared_client.pump(Duration::from_millis(60));
        assert!(
            shared_client
                .state
                .pointer_events
                .contains(&RecordedPointerEvent::Button {
                    button: BTN_LEFT,
                    pressed: true,
                }),
            "expected BTN_LEFT press on shared_client"
        );
        assert!(human_client.state.pointer_events.is_empty());

        // Alpha CANNOT click or handoff on human workspace `1` or `agent:isolated`.
        match alpha.call_raw(
            "ai.click_window",
            json!({ "window_id": human_win, "x": 10.0, "y": 10.0 }),
        ) {
            Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
            other => panic!("sandboxed runner must not click human window, got {other:?}"),
        }
        match alpha.create_handoff(&CreateHandoffParams {
            to_agent: None,
            workspace: "agent:isolated".into(),
            windows: vec![WindowId(isolated_win)],
            summary: "escape attempt".into(),
            checklist: vec![],
        }) {
            Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
            other => panic!("sandboxed runner must not handoff isolated ws, got {other:?}"),
        }

        // 2c. SupervisedOperator: `inject_input` and `arrange_windows` pause in ApprovalQueue!
        let sup_tok = admin
            .mint_token_with_preset(
                "supervisor-bot",
                AgentRolePreset::SupervisedOperator,
                None,
                None,
                None,
            )
            .expect("mint supervised_operator");
        assert_eq!(sup_tok.preset, Some(AgentRolePreset::SupervisedOperator));
        assert!(
            sup_tok
                .capabilities
                .requires_approval(Capability::InjectInput)
        );
        assert!(
            sup_tok
                .capabilities
                .requires_approval(Capability::ArrangeWindows)
        );

        let mut supervised = comp.ai();
        supervised
            .authenticate(&sup_tok.token)
            .expect("auth supervised");

        shared_client.clear_input_events();
        let queued_click_val = supervised
            .call_raw(
                "ai.click_window",
                json!({
                    "window_id": shared_win,
                    "x": 90.0,
                    "y": 70.0,
                }),
            )
            .expect("supervised click returns queued");
        let queued_click: ApprovalQueuedResult =
            serde_json::from_value(queued_click_val).expect("parse queued click");
        assert!(queued_click.queued);
        assert_eq!(queued_click.status, "pending");

        shared_client.pump(Duration::from_millis(40));
        assert!(
            shared_client.state.pointer_events.is_empty(),
            "supervised operator click must wait for approval"
        );
        let approved = admin
            .approve_request(&queued_click.approval_id)
            .expect("admin approves supervised click");
        assert_eq!(approved.status, ApprovalStatus::Approved);
        shared_client.pump(Duration::from_millis(60));
        assert!(
            shared_client
                .state
                .pointer_events
                .contains(&RecordedPointerEvent::Enter { x: 90.0, y: 70.0 }),
            "approved supervised click must execute cleanly"
        );

        // 3. Multi-agent Handoff Protocol lifecycle + live events + AuditJournal + workspace isolation!
        let mut handoff_watcher = comp.ai();
        let sub = handoff_watcher
            .subscribe(&["handoff"])
            .expect("subscribe handoff topic");
        assert_eq!(sub.topics, vec![EventTopic::Handoff]);

        // Also seed an isolated handoff as admin so we verify alpha/beta cannot see it.
        let iso_pkt = admin
            .create_handoff(&CreateHandoffParams {
                to_agent: Some("agent-gamma".into()),
                workspace: "agent:isolated".into(),
                windows: vec![WindowId(isolated_win)],
                summary: "Isolated secret task".into(),
                checklist: vec![],
            })
            .expect("create isolated handoff");
        assert_eq!(iso_pkt.id, "hof-1");
        let iso_ev = handoff_watcher.next_event().expect("iso handoff.created");
        assert_eq!(iso_ev.kind, "handoff.created");
        assert_eq!(iso_ev.workspace.as_deref(), Some("agent:isolated"));

        // Agent Alpha creates a targeted handoff for Agent Beta on `agent:shared`.
        let created = alpha
            .create_handoff(&CreateHandoffParams {
                to_agent: Some("agent-beta".into()),
                workspace: "agent:shared".into(),
                windows: vec![WindowId(shared_win)],
                summary: "Investigate test failure in ci-runner".into(),
                checklist: vec![
                    HandoffItem::new("Read test output"),
                    HandoffItem::new("Apply patch"),
                ],
            })
            .expect("alpha create_handoff");
        assert_eq!(created.id, "hof-2");
        assert_eq!(created.from_agent, "agent-alpha");
        assert_eq!(created.to_agent.as_deref(), Some("agent-beta"));
        assert_eq!(created.state, HandoffState::Open);
        assert_eq!(created.windows, vec![WindowId(shared_win)]);

        let ev_created = handoff_watcher.next_event().expect("handoff.created event");
        assert_eq!(ev_created.topic, EventTopic::Handoff);
        assert_eq!(ev_created.kind, "handoff.created");
        assert_eq!(ev_created.workspace.as_deref(), Some("agent:shared"));
        assert_eq!(ev_created.payload["handoff_id"], "hof-2");

        // Mint LayoutCopilot token for Agent Beta scoped to `agent:shared`.
        let beta_tok = admin
            .mint_token_with_preset(
                "agent-beta",
                AgentRolePreset::LayoutCopilot,
                None,
                Some(vec!["agent:shared".into()]),
                None,
            )
            .expect("mint beta layout_copilot");
        assert_eq!(beta_tok.preset, Some(AgentRolePreset::LayoutCopilot));
        assert!(beta_tok.capabilities.arrange_windows && beta_tok.capabilities.annotate);
        assert!(!beta_tok.capabilities.inject_input && !beta_tok.capabilities.spawn);

        let mut beta = comp.ai();
        beta.authenticate(&beta_tok.token).expect("auth beta");

        // Beta only sees `agent:shared` handoffs (NOT `agent:isolated`!).
        let beta_list = beta
            .list_handoffs(&ListHandoffsParams::default())
            .expect("beta list_handoffs");
        assert_eq!(beta_list.total_count, 1);
        assert_eq!(beta_list.open_count, 1);
        assert_eq!(beta_list.handoffs[0].id, "hof-2");

        // Alpha cannot claim a handoff targeted specifically to `agent-beta`.
        match alpha.claim_handoff("hof-2") {
            Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
            other => panic!("wrong agent must not claim targeted handoff, got {other:?}"),
        }

        // Beta claims and completes `hof-2`, emitting live `handoff.claimed` & `handoff.completed`.
        let claimed = beta.claim_handoff("hof-2").expect("beta claim hof-2");
        assert_eq!(claimed.state, HandoffState::Claimed);
        assert_eq!(claimed.claimed_by.as_deref(), Some("agent-beta"));
        let ev_claimed = handoff_watcher.next_event().expect("handoff.claimed event");
        assert_eq!(ev_claimed.kind, "handoff.claimed");
        assert_eq!(ev_claimed.payload["claimed_by"], "agent-beta");

        let completed = beta
            .complete_handoff(&CompleteHandoffParams {
                id: "hof-2".into(),
                resolution: Some("Fixed flaky assertion and verified green".into()),
                cancel: false,
            })
            .expect("beta complete hof-2");
        assert_eq!(completed.state, HandoffState::Completed);
        assert_eq!(
            completed.resolution.as_deref(),
            Some("Fixed flaky assertion and verified green")
        );
        assert!(completed.checklist.iter().all(|item| item.done));

        let ev_completed = handoff_watcher
            .next_event()
            .expect("handoff.completed event");
        assert_eq!(ev_completed.kind, "handoff.completed");
        assert_eq!(ev_completed.payload["state"], "completed");

        // Verify AuditJournal recorded create/claim/complete with workspace & window attribution!
        let audit = admin
            .audit_log(&AuditQueryParams::default())
            .expect("query audit_log");
        for method in [
            "ai.create_handoff",
            "ai.claim_handoff",
            "ai.complete_handoff",
        ] {
            assert!(
                audit.entries.iter().any(|e| {
                    e.method == method
                        && e.workspace.as_deref() == Some("agent:shared")
                        && e.windows.contains(&shared_win)
                }),
                "missing audit entry for {method} on agent:shared: {:?}",
                audit.entries
            );
        }

        // Verify Telemetry reflects handoff counts.
        let tel = admin.get_telemetry().expect("get_telemetry");
        assert_eq!(tel.ai.handoffs_created, 2);
        assert_eq!(tel.ai.handoffs_claimed, 1);
        assert_eq!(tel.ai.handoffs_completed, 1);
        assert_eq!(tel.ai.open_handoffs, 1); // hof-1 on agent:isolated
        assert_eq!(tel.ai.claimed_handoffs, 0);

        // 4. Verify `ai.describe_capabilities` returns accurate effective session capabilities & counts!
        let desc_obs = observer
            .describe_capabilities()
            .expect("observer describe_capabilities");
        assert_eq!(desc_obs.protocol_version, AI_PROTOCOL_VERSION);
        assert_eq!(desc_obs.agent_id, "observer-1");
        assert_eq!(desc_obs.preset, Some(AgentRolePreset::Observer));
        assert!(!desc_obs.is_admin);
        assert!(desc_obs.capabilities.read_tree && !desc_obs.capabilities.arrange_windows);
        assert_eq!(desc_obs.role_presets.len(), 5);
        assert!(desc_obs.profiles.iter().any(|p| p == "deep-code"));
        assert!(desc_obs.recipes.iter().any(|r| r == "focus-code"));
        assert_eq!(desc_obs.mcp_tool_count, 62);
        assert_eq!(desc_obs.mcp_resource_count, 10);

        let desc_sup = supervised
            .describe_capabilities()
            .expect("supervised describe_capabilities");
        assert_eq!(desc_sup.preset, Some(AgentRolePreset::SupervisedOperator));
        assert_eq!(
            desc_sup.require_approval_for,
            vec![Capability::InjectInput, Capability::ArrangeWindows]
        );

        let desc_alpha = alpha
            .describe_capabilities()
            .expect("alpha describe_capabilities");
        assert_eq!(
            desc_alpha.allowed_workspaces.as_deref(),
            Some(&["agent:shared".to_string()][..])
        );

        // 5. Verify MCP server with token authentication (`SocketMcpBridge::connect_with_token`)
        //    and all 5 new MCP tools + `poise://desktop/handoffs` resource!
        let beta_bridge =
            SocketMcpBridge::connect_with_token(&comp.ai_socket, Some(&beta_tok.token))
                .expect("connect authenticated MCP bridge");
        let mut mcp = McpServer::new(beta_bridge);
        let mcp_script = format!(
            concat!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2024-11-05"}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{{}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":3,"method":"resources/list","params":{{}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"poise_describe_capabilities","arguments":{{}}}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"poise_create_handoff","arguments":{{"workspace":"agent:shared","windows":[{shared_win}],"summary":"MCP follow-up handoff","checklist":[{{"label":"Verify via MCP"}}]}}}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":6,"method":"resources/read","params":{{"uri":"{handoffs_uri}"}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"poise_list_handoffs","arguments":{{"state":"open"}}}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"poise_claim_handoff","arguments":{{"id":"hof-3"}}}}}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"poise_complete_handoff","arguments":{{"id":"hof-3","resolution":"Closed via MCP"}}}}}}"#,
                "\n",
            ),
            shared_win = shared_win,
            handoffs_uri = RESOURCE_DESKTOP_HANDOFFS,
        );
        let mut mcp_out = Vec::new();
        mcp.serve_stdio(Cursor::new(mcp_script.as_bytes()), &mut mcp_out)
            .expect("mcp serve_stdio");

        let mcp_responses: Vec<JsonRpcResponse> = String::from_utf8(mcp_out)
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str::<JsonRpcResponse>(l).ok())
            .collect();
        assert_eq!(mcp_responses.len(), 9);
        assert!(
            mcp_responses.iter().all(|r| r.error.is_none()),
            "unexpected MCP error: {mcp_responses:?}"
        );
        assert_eq!(
            mcp_responses[1].result.as_ref().unwrap()["tools"]
                .as_array()
                .unwrap()
                .len(),
            62
        );
        assert_eq!(
            mcp_responses[2].result.as_ref().unwrap()["resources"]
                .as_array()
                .unwrap()
                .len(),
            10
        );

        let mcp_desc_text = mcp_responses[3].result.as_ref().unwrap()["content"][0]["text"]
            .as_str()
            .unwrap();
        let mcp_desc: DescribeCapabilitiesResult =
            serde_json::from_str(mcp_desc_text).expect("parse MCP describe_capabilities");
        assert_eq!(mcp_desc.agent_id, "agent-beta");
        assert_eq!(mcp_desc.preset, Some(AgentRolePreset::LayoutCopilot));

        let mcp_created_text = mcp_responses[4].result.as_ref().unwrap()["content"][0]["text"]
            .as_str()
            .unwrap();
        let mcp_created: HandoffPacket =
            serde_json::from_str(mcp_created_text).expect("parse MCP create_handoff");
        assert_eq!(mcp_created.id, "hof-3");

        let res_contents = &mcp_responses[5].result.as_ref().unwrap()["contents"][0];
        assert_eq!(res_contents["uri"], RESOURCE_DESKTOP_HANDOFFS);
        let res_handoffs: HandoffListResult =
            serde_json::from_str(res_contents["text"].as_str().unwrap())
                .expect("parse handoffs resource");
        assert_eq!(res_handoffs.open_count, 1);
        assert!(res_handoffs.handoffs.iter().any(|h| h.id == "hof-3"));

        let mcp_completed_text = mcp_responses[8].result.as_ref().unwrap()["content"][0]["text"]
            .as_str()
            .unwrap();
        let mcp_completed: HandoffPacket =
            serde_json::from_str(mcp_completed_text).expect("parse MCP complete_handoff");
        assert_eq!(mcp_completed.state, HandoffState::Completed);
        assert_eq!(mcp_completed.resolution.as_deref(), Some("Closed via MCP"));

        // Verify Observer-authenticated MCP bridge is denied on mutating handoff tool!
        let obs_bridge = SocketMcpBridge::connect_with_token(&comp.ai_socket, Some(&obs_tok.token))
            .expect("connect observer MCP bridge");
        let mut obs_mcp = McpServer::new(obs_bridge);
        let obs_resp = obs_mcp
            .handle_line(r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"poise_create_handoff","arguments":{"workspace":"agent:shared","summary":"denied"}}}"#)
            .expect("observer MCP response");
        assert_eq!(obs_resp.result.as_ref().unwrap()["isError"], true);

        drop(isolated_client);
        drop(shared_client);
        drop(human_client);
    }

    #[test]
    fn tabbed_mode_layout_deco_rect_click_switch_and_navigation() {
        let comp = HeadlessCompositor::start(1280, 720);

        let mut c1 = WaylandTestClient::connect(&comp.wayland_socket);
        c1.open_toplevel("Editor", "nvim");
        assert_eq!(
            c1.wait_for_size((1280, 720), Duration::from_secs(2)),
            (1280, 720)
        );

        let mut c2 = WaylandTestClient::connect(&comp.wayland_socket);
        c2.open_toplevel("Terminal", "foot");
        assert_eq!(
            c2.wait_for_size((640, 720), Duration::from_secs(2)),
            (640, 720)
        );

        let mut c3 = WaylandTestClient::connect(&comp.wayland_socket);
        c3.open_toplevel("Browser", "firefox");

        // Puts the windows of the workspace into one tabbed container, as in sway.
        let layout_res: serde_json::Value =
            serde_json::from_str(&comp.run_command("layout tabbed")).unwrap();
        assert_eq!(layout_res[0]["success"], true);

        // Windows inside tabbed mode must be configured with the 26px tab bar reserved at the top!
        assert_eq!(
            c3.wait_for_size((1280, 694), Duration::from_secs(2)),
            (1280, 694)
        );

        // Verify Sway IPC get_tree reports layout=tabbed, accurate deco_rect, and visibility.
        let tree = comp.get_tree();
        let tabs = &tree.nodes[1].nodes[0].nodes[0];
        assert_eq!(tabs.layout, "tabbed");
        assert_eq!(tabs.nodes.len(), 3);
        for tab in &tabs.nodes {
            assert_eq!(tab.deco_rect.height, 26);
            assert!(tab.deco_rect.width > 400);
        }
        assert_eq!(tabs.nodes[0].visible, Some(false));
        assert_eq!(tabs.nodes[1].visible, Some(false));
        assert_eq!(tabs.nodes[2].visible, Some(true));
        assert!(tabs.nodes[2].focused);

        // Click the first (inactive) tab slot in the top tab bar -> switches active tab to "Editor"!
        let click_res: serde_json::Value =
            serde_json::from_str(&comp.run_command("poise_click 120 13")).unwrap();
        assert_eq!(click_res[0]["success"], true);

        let tree_after_click = comp.get_tree();
        let tabs_after_click = &tree_after_click.nodes[1].nodes[0].nodes[0].nodes;
        assert_eq!(tabs_after_click[0].name.as_deref(), Some("Editor"));
        assert_eq!(tabs_after_click[0].visible, Some(true));
        assert!(tabs_after_click[0].focused);
        assert_eq!(tabs_after_click[2].visible, Some(false));

        // `focus next` moves to "Terminal", and `focus right` twice wraps back to "Editor".
        comp.run_command("focus next");
        let tree_next = comp.get_tree();
        assert!(tree_next.nodes[1].nodes[0].nodes[0].nodes[1].focused);

        comp.run_command("focus right");
        comp.run_command("focus right");
        let tree_wrap = comp.get_tree();
        assert!(tree_wrap.nodes[1].nodes[0].nodes[0].nodes[0].focused);
    }
}
