//! Tier 3: an idle inhibitor (`zwp_idle_inhibitor_v1`, what a browser tab playing video or a
//! video call uses) keeps the screen awake only while its surface is visible on an output that is
//! on, as in sway. A hidden tab must not keep the screen awake.

use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use poise_config::PoiseConfig;
use poise_harness::HeadlessCompositor;
use serde_json::Value;
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, delegate_noop};
use wayland_protocols::wp::idle_inhibit::zv1::client::{
    zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1, zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

const TIMEOUT: Duration = Duration::from_secs(3);

fn config() -> PoiseConfig {
    let mut cfg = PoiseConfig {
        xwayland: poise_config::XwaylandMode::Disable,
        ..PoiseConfig::default()
    };
    cfg.appearance.animate_layout = false;
    cfg
}

fn idle(comp: &HeadlessCompositor) -> Value {
    let dump: Value =
        serde_json::from_str(&comp.run_command("poise_debug_dump")).expect("debug dump json");
    dump["idle_inhibit"].clone()
}

/// Wait until the screen is (or is not) kept awake; returns the last state seen.
fn wait_inhibited(comp: &HeadlessCompositor, want: bool) -> Value {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let v = idle(comp);
        if v["inhibited"].as_bool() == Some(want) || Instant::now() >= deadline {
            return v;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn run(comp: &HeadlessCompositor, cmd: &str) {
    let reply = comp.run_command(cmd);
    assert!(reply.contains("\"success\":true"), "{cmd}: {reply}");
}

#[test]
fn a_hidden_inhibitor_does_not_keep_the_screen_awake() {
    let comp = HeadlessCompositor::start_with_config(640, 360, config());
    let mut video = Client::connect(&comp.wayland_socket);
    video.open_toplevel("video");
    video.inhibit_idle();

    let v = wait_inhibited(&comp, true);
    assert_eq!(
        v["inhibited"], true,
        "visible video keeps the screen awake: {v}"
    );
    assert_eq!(v["inhibitors"], 1, "{v}");

    run(&comp, "workspace 2");
    let v = wait_inhibited(&comp, false);
    assert_eq!(v["inhibited"], false, "video on a hidden workspace: {v}");
    assert_eq!(v["inhibitors"], 1, "the inhibitor still exists: {v}");

    run(&comp, "workspace 1");
    assert_eq!(
        wait_inhibited(&comp, true)["inhibited"],
        true,
        "back on screen"
    );

    run(&comp, "output * power off");
    let v = wait_inhibited(&comp, false);
    assert_eq!(v["inhibited"], false, "the output is off: {v}");
    run(&comp, "output * power on");
    assert_eq!(
        wait_inhibited(&comp, true)["inhibited"],
        true,
        "the output is on again"
    );

    run(&comp, "[app_id=video] move scratchpad");
    let v = wait_inhibited(&comp, false);
    assert_eq!(v["inhibited"], false, "video hidden in the scratchpad: {v}");
    run(&comp, "[app_id=video] scratchpad show");
    assert_eq!(
        wait_inhibited(&comp, true)["inhibited"],
        true,
        "shown again"
    );

    // A window in front of it in the same tabbed container hides it too.
    let mut other = Client::connect(&comp.wayland_socket);
    run(&comp, "[app_id=video] floating disable; layout tabbed");
    other.open_toplevel("editor");
    let v = wait_inhibited(&comp, false);
    assert_eq!(v["inhibited"], false, "video behind another tab: {v}");
    run(&comp, "[app_id=video] focus");
    assert_eq!(
        wait_inhibited(&comp, true)["inhibited"],
        true,
        "its tab is active again"
    );

    drop(video);
    let v = wait_inhibited(&comp, false);
    assert_eq!(v["inhibited"], false, "closed: {v}");
    assert_eq!(v["inhibitors"], 0, "{v}");
}

// ---------------------------------------------------------------------------------------------
// A minimal client: one toplevel and an idle inhibitor on it.
// ---------------------------------------------------------------------------------------------

#[derive(Default)]
struct State {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    inhibit_mgr: Option<ZwpIdleInhibitManagerV1>,
    surface: Option<wl_surface::WlSurface>,
    xdg_surface: Option<xdg_surface::XdgSurface>,
    toplevel: Option<xdg_toplevel::XdgToplevel>,
    size: Option<(i32, i32)>,
    configure_serial: Option<u32>,
    mapped: bool,
    inhibitor: Option<ZwpIdleInhibitorV1>,
}

struct Client {
    queue: EventQueue<State>,
    state: State,
    files: Vec<tempfile::NamedTempFile>,
}

impl Client {
    fn connect(socket: &std::path::Path) -> Self {
        let conn = Connection::from_socket(UnixStream::connect(socket).expect("connect"))
            .expect("wayland connection");
        let mut queue = conn.new_event_queue();
        let _registry = conn.display().get_registry(&queue.handle(), ());
        let mut state = State::default();
        queue.roundtrip(&mut state).expect("registry");
        Self {
            queue,
            state,
            files: Vec::new(),
        }
    }

    fn roundtrip(&mut self) {
        let _ = self.queue.roundtrip(&mut self.state);
    }

    fn open_toplevel(&mut self, app_id: &str) {
        let qh = self.queue.handle();
        let surface = self
            .state
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&qh, ());
        let xdg = self
            .state
            .wm_base
            .as_ref()
            .unwrap()
            .get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg.get_toplevel(&qh, ());
        toplevel.set_app_id(app_id.into());
        surface.commit();
        self.state.surface = Some(surface);
        self.state.xdg_surface = Some(xdg);
        self.state.toplevel = Some(toplevel);
        let deadline = Instant::now() + TIMEOUT;
        while self.state.configure_serial.is_none() && Instant::now() < deadline {
            self.roundtrip();
            std::thread::sleep(Duration::from_millis(5));
        }
        let serial = self.state.configure_serial.take().expect("configured");
        let (w, h) = self
            .state
            .size
            .filter(|&(w, h)| w > 0 && h > 0)
            .unwrap_or((200, 200));
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(&vec![0x80; (w * h * 4) as usize]).unwrap();
        file.flush().unwrap();
        let pool = self.state.shm.as_ref().unwrap().create_pool(
            file.as_file().as_fd(),
            w * h * 4,
            &qh,
            (),
        );
        let buffer = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Argb8888, &qh, ());
        pool.destroy();
        self.files.push(file);
        self.state
            .xdg_surface
            .as_ref()
            .unwrap()
            .ack_configure(serial);
        let surface = self.state.surface.as_ref().unwrap();
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, w, h);
        surface.commit();
        self.state.mapped = true;
        self.roundtrip();
    }

    fn inhibit_idle(&mut self) {
        let qh = self.queue.handle();
        let surface = self.state.surface.clone().expect("surface");
        let inhibitor = self
            .state
            .inhibit_mgr
            .as_ref()
            .expect("zwp_idle_inhibit_manager_v1")
            .create_inhibitor(&surface, &qh, ());
        self.state.inhibitor = Some(inhibitor);
        self.roundtrip();
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };
        match interface.as_str() {
            "wl_compositor" => state.compositor = Some(registry.bind(name, version.min(5), qh, ())),
            "wl_shm" => state.shm = Some(registry.bind(name, 1, qh, ())),
            "xdg_wm_base" => state.wm_base = Some(registry.bind(name, 1, qh, ())),
            "zwp_idle_inhibit_manager_v1" => {
                state.inhibit_mgr = Some(registry.bind(name, 1, qh, ()));
            }
            _ => {}
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for State {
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

impl Dispatch<xdg_surface::XdgSurface, ()> for State {
    fn event(
        state: &mut Self,
        xdg: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            if state.mapped {
                // Keep the buffer: the test only needs the surface mapped.
                xdg.ack_configure(serial);
                if let Some(s) = &state.surface {
                    s.commit();
                }
            } else {
                state.configure_serial = Some(serial);
            }
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for State {
    fn event(
        state: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = event {
            state.size = Some((width, height));
        }
    }
}

delegate_noop!(State: ignore wl_compositor::WlCompositor);
delegate_noop!(State: ignore wl_surface::WlSurface);
delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: ignore wl_shm_pool::WlShmPool);
delegate_noop!(State: ignore wl_buffer::WlBuffer);
delegate_noop!(State: ignore ZwpIdleInhibitManagerV1);
delegate_noop!(State: ignore ZwpIdleInhibitorV1);
