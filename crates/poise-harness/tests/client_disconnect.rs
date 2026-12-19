//! Tier 3: a client that dies (crash, `SIGKILL`) without destroying anything must leave nothing
//! behind: dropping a [`WaylandTestClient`] closes its socket, which is all the compositor sees.

use std::time::{Duration, Instant};

use poise_harness::{HeadlessCompositor, WaylandTestClient};
use serde_json::Value;
use wayland_protocols::xdg::shell::client::xdg_positioner;
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

fn inspect(comp: &HeadlessCompositor, what: &str) -> Value {
    serde_json::from_str(&comp.run_command(what)).expect("inspect json")
}

/// Poll `what` until `done` holds, and return the last reply either way.
fn inspect_until(comp: &HeadlessCompositor, what: &str, done: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let reply = inspect(comp, what);
        if done(&reply) || Instant::now() >= deadline {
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
        "swaypplet-bar",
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
    let with_bar = inspect(&comp, "poise_inspect_layers");
    assert_eq!(with_bar["usable_area"]["h"], 680.0);
    assert_eq!(with_bar["keyboard_focus_layer"], "swaypplet-bar");
    app.wait_for_size((1280, 680), Duration::from_secs(2));

    drop(bar);
    let after = inspect_until(&comp, "poise_inspect_layers", |v| {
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
    assert_eq!(
        app.wait_for_size((1280, 720), Duration::from_secs(2)),
        (1280, 720)
    );
    assert_eq!(surface_count(&inspect(&comp, "poise_inspect_glass")), 1);

    // A restarted bar gets the same place as the first one, not the one below it.
    let _bar = open_bar(&comp);
    let restarted = inspect(&comp, "poise_inspect_layers");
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

    let after = inspect(&comp, "poise_inspect_layers");
    assert_eq!(after["layers"], serde_json::json!([]));
    assert_eq!(after["usable_area"]["h"], 720.0);
}

#[test]
fn dead_client_leaves_no_popup_behind() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("menu-owner", "demo");
    let window_only = inspect(&comp, "poise_inspect_visuals")["paint_node_count"]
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

    let with_popup = inspect(&comp, "poise_inspect_visuals")["paint_node_count"]
        .as_u64()
        .unwrap();
    assert!(with_popup > window_only, "the popup must be painted");
    assert_eq!(surface_count(&inspect(&comp, "poise_inspect_glass")), 2);

    drop(app);
    let after = inspect_until(&comp, "poise_inspect_glass", |v| surface_count(v) == 0);
    assert_eq!(surface_count(&after), 0, "{after}");
    let nodes = inspect(&comp, "poise_inspect_visuals")["paint_node_count"]
        .as_u64()
        .unwrap();
    assert!(nodes < window_only, "{nodes} nodes painted after the death");
}

/// The session must stay locked when the locker dies, but its dead surface must go.
#[test]
fn dead_lock_client_loses_its_surface_but_the_session_stays_locked() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut locker = WaylandTestClient::connect(&comp.wayland_socket);
    let qh = locker.queue.handle();
    let lock = locker
        .state
        .session_lock_mgr
        .as_ref()
        .unwrap()
        .lock(&qh, ());
    let surface = locker
        .state
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let lock_surface =
        lock.get_lock_surface(&surface, locker.state.output.as_ref().unwrap(), &qh, ());
    locker.state.surface = Some(surface);
    locker.state.session_lock = Some(lock);
    locker.state.lock_surface = Some(lock_surface);
    locker.pump(Duration::from_millis(120));
    let (serial, _, _) = locker.state.pending_lock_configure.take().unwrap();
    locker
        .state
        .lock_surface
        .as_ref()
        .unwrap()
        .ack_configure(serial);
    locker.commit_solid_shm_buffer(0xFF10_1014);
    let locked = inspect(&comp, "poise_inspect_v2");
    assert_eq!(locked["session_locked"], true);
    assert_eq!(locked["lock_surface_count"], 1);

    drop(locker);
    let after = inspect_until(&comp, "poise_inspect_v2", |v| v["lock_surface_count"] == 0);
    assert_eq!(after["lock_surface_count"], 0);
    assert_eq!(after["session_locked"], true, "a dead locker never unlocks");
    let layers = inspect(&comp, "poise_inspect_layers");
    assert!(layers["keyboard_focus_surface_id"].is_null());
    assert_eq!(surface_count(&inspect(&comp, "poise_inspect_glass")), 0);
}
