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

use poise_backend::HeadlessConfig;
use poise_backend::headless::run_headless_with_ready;
use poise_config::PoiseConfig;
use poise_ipc::{IpcClient, IpcOutput, IpcTreeNode, IpcWorkspace};
use tempfile::TempDir;
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_output, wl_registry, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, delegate_noop};
use wayland_protocols::wp::alpha_modifier::v1::client::{
    wp_alpha_modifier_surface_v1::WpAlphaModifierSurfaceV1, wp_alpha_modifier_v1::WpAlphaModifierV1,
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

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
        Self::start_with_config(width, height, config)
    }

    pub fn start_with_config(width: u32, height: u32, config: PoiseConfig) -> Self {
        let tmp = TempDir::new().expect("create temp runtime dir");
        let wayland_socket = tmp.path().join("wayland-poise-test");
        let ipc_socket = tmp.path().join("swaysock-poise-test");
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::channel::<()>();

        let cfg = HeadlessConfig {
            width,
            height,
            output_name: "HEADLESS-1".to_string(),
            wayland_socket: None,
            wayland_socket_path: Some(wayland_socket.clone()),
            ipc_socket: ipc_socket.clone(),
            config,
            exec_on_start: None,
            stop_flag: Some(stop.clone()),
        };

        let handle = std::thread::spawn(move || {
            let _ = run_headless_with_ready(cfg, |_, _| {
                let _ = ready_tx.send(());
            });
        });

        ready_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("headless poise compositor did not become ready");

        Self {
            _tmp: tmp,
            wayland_socket,
            ipc_socket,
            stop,
            handle: Some(handle),
        }
    }

    pub fn ipc(&self) -> IpcClient {
        IpcClient::connect(&self.ipc_socket).expect("connect SWAYSOCK")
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

#[derive(Default)]
pub struct ClientState {
    pub compositor: Option<wl_compositor::WlCompositor>,
    pub shm: Option<wl_shm::WlShm>,
    pub wm_base: Option<xdg_wm_base::XdgWmBase>,
    pub layer_shell: Option<zwlr_layer_shell_v1::ZwlrLayerShellV1>,
    pub effect_shape_mgr: Option<WlrfxBackgroundEffectShapeManagerV1>,
    pub alpha_mgr: Option<WpAlphaModifierV1>,

    pub surface: Option<wl_surface::WlSurface>,
    pub xdg_surface: Option<xdg_surface::XdgSurface>,
    pub toplevel: Option<xdg_toplevel::XdgToplevel>,
    pub layer_surface: Option<zwlr_layer_surface_v1::ZwlrLayerSurfaceV1>,
    pub effect_shape: Option<WlrfxBackgroundEffectShapeV1>,
    pub alpha_surface: Option<WpAlphaModifierSurfaceV1>,

    pub last_configure_size: Option<(i32, i32)>,
    pub configure_count: usize,
    pub close_requested: bool,
    pub pending_configure_serial: Option<u32>,
    pub pending_layer_serial: Option<u32>,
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
        Self {
            conn,
            queue,
            state,
            _shm_files: Vec::new(),
        }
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
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(registry.bind(name, version.min(5), qh, ()));
                }
                "wl_shm" => {
                    state.shm = Some(registry.bind(name, 1, qh, ()));
                }
                "xdg_wm_base" => {
                    state.wm_base = Some(registry.bind(name, version.min(5), qh, ()));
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
                _ => {}
            }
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

delegate_noop!(ClientState: ignore wl_compositor::WlCompositor);
delegate_noop!(ClientState: ignore wl_surface::WlSurface);
delegate_noop!(ClientState: ignore wl_shm::WlShm);
delegate_noop!(ClientState: ignore wl_shm_pool::WlShmPool);
delegate_noop!(ClientState: ignore wl_buffer::WlBuffer);
delegate_noop!(ClientState: ignore zwlr_layer_shell_v1::ZwlrLayerShellV1);
delegate_noop!(ClientState: ignore WlrfxBackgroundEffectShapeManagerV1);
delegate_noop!(ClientState: ignore WlrfxBackgroundEffectShapeV1);
delegate_noop!(ClientState: ignore WpAlphaModifierV1);
delegate_noop!(ClientState: ignore WpAlphaModifierSurfaceV1);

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
        assert_eq!(tree.nodes[0].nodes[0].nodes.len(), 2);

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
}
