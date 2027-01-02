//! Tier 3: an idle inhibitor (`zwp_idle_inhibitor_v1`, what a browser tab playing video or a
//! video call uses) keeps the screen awake only while its surface is visible on an output that is
//! on, as in sway. A hidden tab must not keep the screen awake. And the user's rules
//! (`inhibit_idle`) for apps that do not ask.

use std::os::unix::net::UnixStream;

use poise_harness::common::{find_app, still_config};
use poise_harness::shm::{shm_buffer, solid};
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

fn idle(comp: &HeadlessCompositor) -> Value {
    let dump: Value = serde_json::from_str(&comp.inspect("dump")).expect("debug dump json");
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
    assert!(reply.contains("\"success\": true"), "{cmd}: {reply}");
}

#[test]
fn a_hidden_inhibitor_does_not_keep_the_screen_awake() {
    let comp = HeadlessCompositor::start_with_config(640, 360, still_config());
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
    let comp = HeadlessCompositor::start_with_config(640, 360, still_config());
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

/// What `get_tree` says of the window `app`: `inhibit_idle`, and the two `idle_inhibitors`.
fn told(comp: &HeadlessCompositor, app: &str) -> (bool, String, String) {
    let node = find_app(&comp.get_tree(), app).expect("the window").clone();
    let by = node.idle_inhibitors.expect("idle_inhibitors");
    (
        node.inhibit_idle.expect("inhibit_idle"),
        by.user,
        by.application,
    )
}

/// `inhibit_idle`: each of its modes, as in sway's `sway_idle_inhibit_v1_is_active`. The app itself
/// asks for nothing.
#[test]
fn a_rule_keeps_the_screen_awake_as_it_says() {
    let comp = HeadlessCompositor::start_with_config(640, 360, still_config());
    run(
        &comp,
        "for_window [app_id=game] inhibit_idle fullscreen; workspace 1",
    );
    let mut game = Client::connect(&comp.wayland_socket);
    game.open_toplevel("game");
    let mut other = Client::connect(&comp.wayland_socket);
    other.open_toplevel("other");
    let is = |want: bool, mode: &str, when: &str| {
        let v = wait_inhibited(&comp, want);
        assert_eq!(v["by_rule"], i32::from(want), "{mode}, {when}: {v}");
        let want = (want, mode.to_string(), "none".to_string());
        assert_eq!(told(&comp, "game"), want, "{mode}, {when}");
    };
    is(false, "fullscreen", "a tile");
    run(&comp, "[app_id=game] fullscreen enable");
    is(true, "fullscreen", "fullscreen");
    run(&comp, "workspace 2");
    is(false, "fullscreen", "on a workspace that is not shown");
    run(&comp, "workspace 1");
    is(true, "fullscreen", "back");
    run(&comp, "output * power off");
    is(false, "fullscreen", "the screen is off");
    run(&comp, "output * power on; [app_id=game] fullscreen disable");
    is(false, "fullscreen", "a tile again");

    run(&comp, "[app_id=game] inhibit_idle visible");
    is(true, "visible", "beside the other");
    run(&comp, "workspace 2");
    is(false, "visible", "on a workspace that is not shown");

    run(&comp, "[app_id=game] inhibit_idle focus");
    is(false, "focus", "on a workspace that is not shown");
    run(&comp, "[app_id=game] focus");
    is(true, "focus", "focused");
    run(&comp, "[app_id=other] focus");
    is(false, "focus", "visible, without the focus");

    run(&comp, "[app_id=game] inhibit_idle open");
    is(true, "open", "visible");
    run(&comp, "workspace 2");
    is(true, "open", "on a workspace that is not shown");
    run(&comp, "[app_id=game] move scratchpad");
    is(true, "open", "in the scratchpad");
    run(&comp, "[app_id=game] inhibit_idle none");
    is(false, "none", "in the scratchpad");
    // No layout changes there, and it counts at once.
    run(&comp, "[app_id=game] inhibit_idle open");
    is(true, "open", "in the scratchpad again");
    drop(game);
    wait_inhibited(&comp, false);
}

/// An app that asks and a rule are told apart, and either is enough.
#[test]
fn an_app_and_a_rule_each_count() {
    let comp = HeadlessCompositor::start_with_config(640, 360, still_config());
    let mut video = Client::connect(&comp.wayland_socket);
    video.open_toplevel("video");
    let of = |user: &str, application: &str| (true, user.to_string(), application.to_string());
    video.inhibit_idle();
    wait_inhibited(&comp, true);
    assert_eq!(told(&comp, "video"), of("none", "enabled"));
    run(&comp, "[app_id=video] inhibit_idle visible");
    assert_eq!(told(&comp, "video"), of("visible", "enabled"));
    run(&comp, "[app_id=video] inhibit_idle none");
    assert_eq!(wait_inhibited(&comp, true)["by_rule"], 0, "the app asks");
    run(&comp, "workspace 2");
    wait_inhibited(&comp, false);
    let hidden = (false, "none".to_string(), "enabled".to_string());
    assert_eq!(told(&comp, "video"), hidden);
}

/// No rule keeps a locked session awake, from the request to lock on, and not one that is made
/// while it is locked.
#[test]
fn no_rule_keeps_a_locked_session_awake() {
    for mode in ["focus", "fullscreen", "open", "visible"] {
        let comp = HeadlessCompositor::start_with_config(640, 360, still_config());
        let mut game = Client::connect(&comp.wayland_socket);
        game.open_toplevel("game");
        run(&comp, "fullscreen enable");
        run(&comp, &format!("[app_id=game] inhibit_idle {mode}"));
        wait_inhibited(&comp, true);

        let mut locker = Client::connect(&comp.wayland_socket);
        locker.lock();
        let v = wait_inhibited(&comp, false);
        assert_eq!(v["by_rule"], 0, "{mode}: {v}");
        let asleep = (false, mode.to_string(), "none".to_string());
        assert_eq!(told(&comp, "game"), asleep);
        locker.map_lock_surface();
        run(
            &comp,
            &format!("[app_id=game] inhibit_idle none; [app_id=game] inhibit_idle {mode}"),
        );
        let v = idle(&comp);
        assert_eq!(v["inhibited"], false, "{mode}, set while locked: {v}");
        locker.unlock();
        wait_inhibited(&comp, true);
    }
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
}

impl Client {
    fn connect(socket: &std::path::Path) -> Self {
        let conn = Connection::from_socket(UnixStream::connect(socket).expect("connect"))
            .expect("wayland connection");
        let mut queue = conn.new_event_queue();
        let _registry = conn.display().get_registry(&queue.handle(), ());
        let mut state = State::default();
        queue.roundtrip(&mut state).expect("registry");
        Self { queue, state }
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
        let shm = self.state.shm.as_ref().unwrap();
        shm_buffer(
            shm,
            &self.queue.handle(),
            (w, h),
            &solid(0x8080_8080, (w, h)),
        )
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
