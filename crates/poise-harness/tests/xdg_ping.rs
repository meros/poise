//! Tier 3: Poise pings a window's client (`xdg_wm_base.ping`) on focus, click and close, and
//! records a client that stops answering. It only reports it: nothing is killed.

use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;

use poise_config::PoiseConfig;
use poise_harness::input_client::InputTestClient;
use poise_harness::{HeadlessCompositor, wait};
use serde_json::Value;
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, delegate_noop};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

const BTN_LEFT: u32 = 0x110;

fn config() -> PoiseConfig {
    let mut cfg = PoiseConfig {
        xwayland: poise_config::XwaylandMode::Disable,
        ..PoiseConfig::default()
    };
    cfg.appearance.look = poise_config::LookKind::Fx;
    cfg.appearance.animate_layout = false;
    cfg
}

fn ping(comp: &HeadlessCompositor) -> Value {
    let dump: Value =
        serde_json::from_str(&comp.run_command("poise_debug_dump")).expect("debug dump json");
    dump["xdg_ping"].clone()
}

/// Wait for `done` (see `poise_harness::wait`), pumping `client` meanwhile: a real client reads
/// its socket all the time, these only when pumped.
fn wait_ping(
    comp: &HeadlessCompositor,
    client: &mut Client,
    what: &str,
    done: impl Fn(&Value) -> bool,
) -> Value {
    wait::wait_for_some(what, || {
        client.roundtrip();
        let v = ping(comp);
        done(&v).then_some(v)
    })
}

fn unresponsive_apps(v: &Value) -> Vec<String> {
    v["unresponsive"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|u| u["app_ids"].as_array().cloned().unwrap_or_default())
        .filter_map(|a| a.as_str().map(str::to_owned))
        .collect()
}

#[test]
fn a_client_that_stops_answering_is_reported_and_left_alone() {
    let comp = HeadlessCompositor::start_with_config(640, 360, config());

    // A healthy client is pinged when it gets the focus and answers.
    let mut healthy = Client::connect(&comp.wayland_socket);
    healthy.open_toplevel("healthy");
    let v = wait_ping(&comp, &mut healthy, "the focus ping answered", |v| {
        v["answered"].as_u64() >= Some(1)
    });
    assert!(v["sent"].as_u64() >= Some(1), "pinged on focus: {v}");
    assert!(v["answered"].as_u64() >= Some(1), "it answered: {v}");
    assert_eq!(v["pending"], 0, "{v}");
    assert_eq!(
        v["timers"], 0,
        "an answered ping leaves no timer to wake the loop: {v}"
    );

    // A click pings it again.
    let sent = v["sent"].as_u64().unwrap();
    let mut ptr = InputTestClient::connect(&comp.wayland_socket);
    ptr.create_virtual_pointer();
    ptr.virtual_pointer_motion_absolute(100, 100, 640, 360);
    ptr.virtual_pointer_button(BTN_LEFT, true);
    ptr.virtual_pointer_button(BTN_LEFT, false);
    let v = wait_ping(&comp, &mut healthy, "the click ping answered", |v| {
        v["answered"].as_u64() > Some(sent)
    });
    assert!(v["sent"].as_u64() > Some(sent), "pinged on click: {v}");
    assert_eq!(v["pending"], 0, "the healthy client answered: {v}");
    assert_eq!(v["timers"], 0, "{v}");

    // Asking it to close pings it too (this client ignores the close).
    let sent = v["sent"].as_u64().unwrap();
    let reply = comp.run_command("[app_id=healthy] kill");
    assert!(reply.contains("\"success\":true"), "{reply}");
    let v = wait_ping(&comp, &mut healthy, "the close ping answered", |v| {
        v["answered"].as_u64() > Some(sent)
    });
    assert!(v["sent"].as_u64() > Some(sent), "pinged on close: {v}");
    assert_eq!(v["timers"], 0, "{v}");

    // A frozen client is pinged when it gets the focus, and reported once the time is up.
    let mut frozen = Client::connect(&comp.wayland_socket);
    frozen.state.frozen = true;
    frozen.open_toplevel("frozen");
    let early = wait::wait_for_some("the frozen client pinged", || {
        let v = ping(&comp);
        (v["pending"] == 1).then_some(v)
    });
    assert!(
        unresponsive_apps(&early).is_empty(),
        "not before the timeout: {early}"
    );
    assert_eq!(
        early["timers"], 1,
        "the unanswered ping keeps its timer: {early}"
    );
    let v = wait_ping(&comp, &mut healthy, "the frozen client reported", |v| {
        !unresponsive_apps(v).is_empty()
    });
    assert_eq!(unresponsive_apps(&v), vec!["frozen".to_string()], "{v}");
    assert_eq!(v["timers"], 0, "the timer fired once and is gone: {v}");
    frozen.roundtrip();
    assert!(
        !frozen.state.unanswered.is_empty(),
        "the client got the ping"
    );

    // Asking it to close does not kill it.
    let reply = comp.run_command("[app_id=frozen] kill");
    assert!(reply.contains("\"success\":true"), "{reply}");
    frozen.roundtrip();
    let tree = serde_json::to_string(&comp.get_tree()).unwrap();
    assert!(tree.contains("\"frozen\""), "the window is still there");

    // When it answers, it is no longer reported.
    frozen.thaw();
    let v = wait_ping(
        &comp,
        &mut frozen,
        "the thawed client no longer reported",
        |v| unresponsive_apps(v).is_empty(),
    );
    assert!(unresponsive_apps(&v).is_empty(), "answers again: {v}");
}

// ---------------------------------------------------------------------------------------------
// A minimal client: one toplevel that answers pings or, when frozen, keeps them.
// ---------------------------------------------------------------------------------------------

#[derive(Default)]
struct State {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    surface: Option<wl_surface::WlSurface>,
    xdg_surface: Option<xdg_surface::XdgSurface>,
    toplevel: Option<xdg_toplevel::XdgToplevel>,
    size: Option<(i32, i32)>,
    configure_serial: Option<u32>,
    mapped: bool,
    frozen: bool,
    /// Pings a frozen client got and did not answer.
    unanswered: Vec<u32>,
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
        let serial = wait::wait_for_some("the first configure", || {
            self.roundtrip();
            self.state.configure_serial.take()
        });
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

    /// Answer the pings this client kept while frozen, and the ones after.
    fn thaw(&mut self) {
        self.state.frozen = false;
        let wm = self.state.wm_base.clone().expect("xdg_wm_base");
        for serial in std::mem::take(&mut self.state.unanswered) {
            wm.pong(serial);
        }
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
            _ => {}
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for State {
    fn event(
        state: &mut Self,
        wm_base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            if state.frozen {
                state.unanswered.push(serial);
            } else {
                wm_base.pong(serial);
            }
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
