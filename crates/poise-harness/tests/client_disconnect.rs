//! Tier 3: a client that dies (crash, `SIGKILL`) without destroying anything must leave nothing
//! behind: dropping a [`WaylandTestClient`] closes its socket, which is all the compositor sees.

use std::time::Duration;

use poise_harness::wait;
use poise_harness::{HeadlessCompositor, RecordedKeyboardEvent, WaylandTestClient};
use serde_json::Value;
use wayland_protocols::xdg::shell::client::xdg_positioner;
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

fn inspect(comp: &HeadlessCompositor, what: &str) -> Value {
    serde_json::from_str(&comp.inspect(what)).expect("inspect json")
}

/// Poll `what` until `done` holds, and return the last reply either way.
fn inspect_until(comp: &HeadlessCompositor, what: &str, done: impl Fn(&Value) -> bool) -> Value {
    let mut patience = wait::Patience::new();
    loop {
        let reply = inspect(comp, what);
        if done(&reply) || patience.exhausted() {
            return reply;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn surface_count(v: &Value) -> usize {
    v["surfaces"].as_array().map_or(0, Vec::len)
}

fn open_bar(comp: &HeadlessCompositor) -> WaylandTestClient {
    let mut bar = WaylandTestClient::connect(&comp.wayland_socket);
    bar.open_layer_surface_configured(
        zwlr_layer_shell_v1::Layer::Top,
        "posture-bar",
        zwlr_layer_surface_v1::Anchor::Top
            | zwlr_layer_surface_v1::Anchor::Left
            | zwlr_layer_surface_v1::Anchor::Right,
        (0, 0, 0, 0),
        (0, 40),
        40,
        zwlr_layer_surface_v1::KeyboardInteractivity::Exclusive,
        None,
    );
    bar
}

#[test]
fn dead_layer_client_releases_its_surface_and_exclusive_zone() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("alacritty", "Alacritty");

    let bar = open_bar(&comp);
    let with_bar = inspect(&comp, "layers");
    assert_eq!(with_bar["usable_area"]["h"], 680.0);
    assert_eq!(with_bar["keyboard_focus_layer"], "posture-bar");
    app.wait_for_size((1280, 680));

    drop(bar);
    let after = inspect_until(&comp, "layers", |v| {
        v["layers"].as_array().is_some_and(Vec::is_empty)
    });
    assert_eq!(after["layers"], serde_json::json!([]));
    assert_eq!(
        after["usable_area"],
        serde_json::json!({"x": 0.0, "y": 0.0, "w": 1280.0, "h": 720.0})
    );
    assert!(after["keyboard_focus_layer"].is_null());
    assert!(
        !after["keyboard_focus_surface_id"].is_null(),
        "keyboard focus returns to the window"
    );
    assert_eq!(app.wait_for_size((1280, 720)), (1280, 720));
    assert_eq!(surface_count(&inspect(&comp, "glass")), 1);

    // A restarted bar gets the same place as the first one, not the one below it.
    let _bar = open_bar(&comp);
    let restarted = inspect(&comp, "layers");
    assert_eq!(restarted["layers"].as_array().unwrap().len(), 1);
    assert_eq!(restarted["layers"][0]["rect"]["y"], 0.0);
    assert_eq!(restarted["usable_area"]["h"], 680.0);
}

/// Same fault without a disconnect: the `wl_surface` goes before its layer role object.
#[test]
fn layer_role_destroyed_after_its_wl_surface_releases_the_exclusive_zone() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut bar = open_bar(&comp);
    bar.state.surface.take().unwrap().destroy();
    bar.state.layer_surface.take().unwrap().destroy();
    bar.pump(Duration::from_millis(30));

    let after = inspect(&comp, "layers");
    assert_eq!(after["layers"], serde_json::json!([]));
    assert_eq!(after["usable_area"]["h"], 720.0);
}

#[test]
fn dead_client_leaves_no_popup_behind() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("menu-owner", "demo");
    let window_only = inspect(&comp, "visuals")["paint_node_count"]
        .as_u64()
        .unwrap();

    let qh = app.queue.handle();
    let wm_base = app.state.wm_base.clone().unwrap();
    let positioner = wm_base.create_positioner(&qh, ());
    positioner.set_size(120, 80);
    positioner.set_anchor_rect(10, 10, 1, 1);
    positioner.set_anchor(xdg_positioner::Anchor::BottomRight);
    let surface = app
        .state
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let xdg = wm_base.get_xdg_surface(&surface, &qh, ());
    let _popup = xdg.get_popup(app.state.xdg_surface.as_ref(), &positioner, &qh, ());
    surface.commit();
    app.state.surface = Some(surface);
    app.state.xdg_surface = Some(xdg);
    app.pump(Duration::from_millis(60));
    app.state.last_configure_size = Some((120, 80));
    app.commit_solid_shm_buffer(0xFFCC_3322);

    let with_popup = inspect(&comp, "visuals")["paint_node_count"]
        .as_u64()
        .unwrap();
    assert!(with_popup > window_only, "the popup must be painted");
    assert_eq!(surface_count(&inspect(&comp, "glass")), 2);

    drop(app);
    let after = inspect_until(&comp, "glass", |v| surface_count(v) == 0);
    assert_eq!(surface_count(&after), 0, "{after}");
    let nodes = inspect(&comp, "visuals")["paint_node_count"]
        .as_u64()
        .unwrap();
    assert!(nodes < window_only, "{nodes} nodes painted after the death");
}

/// Ask for the session lock with one lock surface, as swaylock does: without waiting for `locked`.
fn request_lock(comp: &HeadlessCompositor) -> WaylandTestClient {
    let mut locker = WaylandTestClient::connect(&comp.wayland_socket);
    let qh = locker.queue.handle();
    let state = &mut locker.state;
    let lock = state.session_lock_mgr.as_ref().unwrap().lock(&qh, ());
    let surface = state.compositor.as_ref().unwrap().create_surface(&qh, ());
    let lock_surface = lock.get_lock_surface(&surface, state.output.as_ref().unwrap(), &qh, ());
    state.surface = Some(surface);
    state.session_lock = Some(lock);
    state.lock_surface = Some(lock_surface);
    locker.pump(Duration::from_millis(120));
    locker
}

/// Ack the lock surface's configure and draw it.
fn draw_lock_surface(locker: &mut WaylandTestClient) {
    let (serial, w, h) = locker.state.pending_lock_configure.take().unwrap();
    assert_eq!((w, h), (1280, 720));
    let lock_surface = locker.state.lock_surface.as_ref().unwrap();
    lock_surface.ack_configure(serial);
    locker.commit_solid_shm_buffer(0xFF10_1014);
}

fn paint_nodes(comp: &HeadlessCompositor) -> u64 {
    inspect(comp, "visuals")["paint_node_count"]
        .as_u64()
        .unwrap()
}

/// The session must stay locked when the locker dies, but its dead surface must go.
#[test]
fn dead_lock_client_loses_its_surface_but_the_session_stays_locked() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut locker = request_lock(&comp);
    draw_lock_surface(&mut locker);
    let locked = inspect(&comp, "v2");
    assert_eq!(locked["session_locked"], true);
    assert_eq!(locked["lock_surface_count"], 1);

    drop(locker);
    let after = inspect_until(&comp, "v2", |v| v["lock_surface_count"] == 0);
    assert_eq!(after["lock_surface_count"], 0);
    assert_eq!(after["session_locked"], true, "a dead locker never unlocks");
    let layers = inspect(&comp, "layers");
    assert!(layers["keyboard_focus_surface_id"].is_null());
    assert_eq!(surface_count(&inspect(&comp, "glass")), 0);
}

/// Without a takeover the user could never get back into the session.
#[test]
fn new_locker_takes_over_from_a_dead_one_and_unlocks() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("secret", "demo");

    let mut first = request_lock(&comp);
    draw_lock_surface(&mut first);
    let nodes_locked = paint_nodes(&comp);
    drop(first);
    inspect_until(&comp, "v2", |v| v["lock_surface_count"] == 0);
    let nodes_blank = paint_nodes(&comp);
    assert!(nodes_blank < nodes_locked);

    // Twice: the one that takes over can crash as well.
    for _ in 0..2 {
        let mut crashing = request_lock(&comp);
        assert!(crashing.state.session_locked_event);
        assert!(!crashing.state.session_finished_event);
        draw_lock_surface(&mut crashing);
        drop(crashing);
        let v = inspect_until(&comp, "v2", |v| v["lock_surface_count"] == 0);
        assert_eq!(v["session_locked"], true);
        assert_eq!(paint_nodes(&comp), nodes_blank, "the desktop stays hidden");
    }

    let mut second = request_lock(&comp);
    assert!(second.state.session_locked_event, "the new locker owns it");
    assert!(!second.state.session_finished_event);
    let v = inspect(&comp, "v2");
    assert_eq!(v["session_locked"], true);
    assert_eq!(v["lock_surface_count"], 1);
    draw_lock_surface(&mut second);
    assert_eq!(paint_nodes(&comp), nodes_locked, "only the lock surface");
    assert!(
        second
            .state
            .keyboard_events
            .contains(&RecordedKeyboardEvent::Enter),
        "the password has to reach the new locker"
    );

    let lock = second.state.session_lock.take().unwrap();
    lock.unlock_and_destroy();
    second.pump(Duration::from_millis(80));
    let v = inspect(&comp, "v2");
    assert_eq!(v["session_locked"], false);
    let layers = inspect(&comp, "layers");
    assert!(
        !layers["keyboard_focus_surface_id"].is_null(),
        "keyboard focus returns to the window"
    );
}

/// While the owner of the lock lives, another locker gets `finished` and nothing else: neither
/// its surface nor its unlock request may touch the lock.
#[test]
fn rejected_locker_cannot_cover_or_unlock_a_live_lock() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut owner = request_lock(&comp);
    draw_lock_surface(&mut owner);
    let focus = inspect(&comp, "layers")["keyboard_focus_surface_id"].clone();
    assert!(!focus.is_null());

    let mut intruder = request_lock(&comp);
    assert!(intruder.state.session_finished_event);
    assert!(!intruder.state.session_locked_event);
    let layers = inspect(&comp, "layers");
    assert_eq!(layers["keyboard_focus_surface_id"], focus);

    let lock = intruder.state.session_lock.take().unwrap();
    lock.unlock_and_destroy();
    let _ = intruder.conn.flush();
    std::thread::sleep(Duration::from_millis(80));
    drop(intruder);
    std::thread::sleep(Duration::from_millis(80));
    let v = inspect(&comp, "v2");
    assert_eq!(v["session_locked"], true);
    assert_eq!(v["lock_surface_count"], 1, "the owner keeps its surface");

    let lock = owner.state.session_lock.take().unwrap();
    lock.unlock_and_destroy();
    owner.pump(Duration::from_millis(80));
    assert_eq!(inspect(&comp, "v2")["session_locked"], false);
}

/// An app that is busy for a moment while much is sent to it, as when a fast mouse moves over it. It
/// reads all of it later. Here without `poise-host`, which reads for the apps otherwise.
#[test]
fn an_app_that_reads_late_is_kept() {
    use std::io::{Read, Write};

    /// More than the kernel holds of a socket: each answer has 12 bytes for `done` and 12 for
    /// `delete_id`.
    const ASKED: usize = 50_000;
    let desk = HeadlessCompositor::start(800, 600);
    let mut app = std::os::unix::net::UnixStream::connect(&desk.wayland_socket).expect("connect");
    app.set_write_timeout(Some(Duration::from_secs(20)))
        .expect("limit");
    app.set_read_timeout(Some(Duration::from_secs(20)))
        .expect("limit");
    // `wl_display.sync`, with an id of its own each time.
    let asks: Vec<u8> = (2..2 + ASKED as u32)
        .flat_map(|id| [1, 12 << 16, id])
        .flat_map(u32::to_ne_bytes)
        .collect();
    app.write_all(&asks).expect("Poise closed the app");
    let mut answers = vec![0; ASKED * 24];
    app.read_exact(&mut answers).expect("Poise closed the app");
}
