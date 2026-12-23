//! Tier 3: an idle inhibitor (`zwp_idle_inhibitor_v1`, what a browser tab playing video or a
//! video call uses) keeps the screen awake only while its surface is visible on an output that is
//! on, as in sway. A hidden tab must not keep the screen awake.

use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;

use poise_config::PoiseConfig;
use poise_harness::{HeadlessCompositor, wait};
use serde_json::Value;
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_output, wl_registry, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, delegate_noop};
use wayland_protocols::ext::session_lock::v1::client::{
    ext_session_lock_manager_v1::ExtSessionLockManagerV1,
    ext_session_lock_surface_v1::{self, ExtSessionLockSurfaceV1},
    ext_session_lock_v1::{self, ExtSessionLockV1},
};
use wayland_protocols::wp::idle_inhibit::zv1::client::{
    zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1, zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

fn config() -> PoiseConfig {
    let mut cfg = PoiseConfig {
        xwayland: poise_config::XwaylandMode::Disable,
        ..PoiseConfig::default()
    };
    cfg.appearance.look = poise_config::LookKind::Fx;
    cfg.appearance.animate_layout = false;
    cfg
}

fn idle(comp: &HeadlessCompositor) -> Value {
    let dump: Value =
        serde_json::from_str(&comp.run_command("poise_debug_dump")).expect("debug dump json");
    dump["idle_inhibit"].clone()
}

/// Wait until the screen is (or is not) kept awake (see `poise_harness::wait`).
fn wait_inhibited(comp: &HeadlessCompositor, want: bool) -> Value {
    let what = if want {
        "the screen kept awake"
    } else {
        "the screen free to idle"
    };
    wait::wait_for_some(what, || {
        let v = idle(comp);
        (v["inhibited"].as_bool() == Some(want)).then_some(v)
    })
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

/// As sway 1.12: while the session is locked, only an inhibitor on a mapped lock surface keeps the
/// screen awake. A video playing behind the lock screen does not.
#[test]
fn while_locked_only_a_lock_surface_inhibitor_counts() {
    let comp = HeadlessCompositor::start_with_config(640, 360, config());
    let mut video = Client::connect(&comp.wayland_socket);
    video.open_toplevel("video");
    video.inhibit_idle();
    assert_eq!(
        wait_inhibited(&comp, true)["inhibited"],
        true,
        "visible video"
    );

    let mut locker = Client::connect(&comp.wayland_socket);
    locker.lock();
    let v = wait_inhibited(&comp, false);
    assert_eq!(v["inhibited"], false, "the video is behind the lock: {v}");

    // An inhibitor on the lock surface counts only once the surface is mapped.
    locker.inhibit_idle();
    let v = wait::wait_for_some("the lock surface's inhibitor", || {
        let v = idle(&comp);
        (v["inhibitors"] == 2).then_some(v)
    });
    assert_eq!(
        v["inhibited"], false,
        "the lock surface has no buffer yet: {v}"
    );
    locker.map_lock_surface();
    let v = wait_inhibited(&comp, true);
    assert_eq!(v["visible"], 1, "only the lock surface's inhibitor: {v}");

    locker.uninhibit_idle();
    assert_eq!(
        wait_inhibited(&comp, false)["inhibited"],
        false,
        "the lock surface stops inhibiting"
    );

    locker.unlock();
    let v = wait_inhibited(&comp, true);
    assert_eq!(v["visible"], 1, "unlocked: the video counts again: {v}");
}

// ---------------------------------------------------------------------------------------------
// A minimal client: one toplevel or one lock surface, and an idle inhibitor on it.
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
    output: Option<wl_output::WlOutput>,
    lock_mgr: Option<ExtSessionLockManagerV1>,
    lock: Option<ExtSessionLockV1>,
    lock_surface: Option<ExtSessionLockSurfaceV1>,
    lock_configure: Option<(u32, u32, u32)>,
    locked: bool,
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
        let buffer = self.shm_buffer(w, h);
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

    fn shm_buffer(&mut self, w: i32, h: i32) -> wl_buffer::WlBuffer {
        let qh = self.queue.handle();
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
        buffer
    }

    /// Lock the session and ask for a lock surface, but give it no buffer yet.
    fn lock(&mut self) {
        let qh = self.queue.handle();
        let lock = self
            .state
            .lock_mgr
            .as_ref()
            .expect("ext_session_lock_manager_v1")
            .lock(&qh, ());
        let surface = self
            .state
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&qh, ());
        let output = self.state.output.as_ref().expect("wl_output");
        let lock_surface = lock.get_lock_surface(&surface, output, &qh, ());
        self.state.surface = Some(surface);
        self.state.lock = Some(lock);
        self.state.lock_surface = Some(lock_surface);
        self.roundtrip();
    }

    /// Give the lock surface its buffer, and wait until the session is locked.
    fn map_lock_surface(&mut self) {
        let (serial, w, h) = wait::wait_for_some("the lock surface's configure", || {
            self.roundtrip();
            self.state.lock_configure.take()
        });
        let (w, h) = (w as i32, h as i32);
        let buffer = self.shm_buffer(w, h);
        self.state
            .lock_surface
            .as_ref()
            .unwrap()
            .ack_configure(serial);
        let surface = self.state.surface.as_ref().unwrap();
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, w, h);
        surface.commit();
        wait::wait_for("the session locked", || {
            self.roundtrip();
            self.state.locked
        });
    }

    fn unlock(&mut self) {
        self.state.lock.take().expect("lock").unlock_and_destroy();
        self.roundtrip();
    }

    fn uninhibit_idle(&mut self) {
        self.state.inhibitor.take().expect("inhibitor").destroy();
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
            "wl_output" if state.output.is_none() => {
                state.output = Some(registry.bind(name, 1, qh, ()));
            }
            "ext_session_lock_manager_v1" => {
                state.lock_mgr = Some(registry.bind(name, 1, qh, ()));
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

impl Dispatch<ExtSessionLockV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtSessionLockV1,
        event: ext_session_lock_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_session_lock_v1::Event::Locked = event {
            state.locked = true;
        }
    }
}

impl Dispatch<ExtSessionLockSurfaceV1, ()> for State {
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
            state.lock_configure = Some((serial, width, height));
        }
    }
}

delegate_noop!(State: ignore wl_output::WlOutput);
delegate_noop!(State: ignore ExtSessionLockManagerV1);
delegate_noop!(State: ignore wl_compositor::WlCompositor);
delegate_noop!(State: ignore wl_surface::WlSurface);
delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: ignore wl_shm_pool::WlShmPool);
delegate_noop!(State: ignore wl_buffer::WlBuffer);
delegate_noop!(State: ignore ZwpIdleInhibitManagerV1);
delegate_noop!(State: ignore ZwpIdleInhibitorV1);
