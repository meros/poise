//! A window that nobody sees is told so with xdg-shell's `suspended`, after three seconds, and
//! hears that it is seen again before it gets a frame.

use std::time::Duration;

use poise_ai::{PointerAction, VirtualPointerButton};
use poise_harness::capture::CaptureClient;
use poise_harness::common::{find_app, lock, run, still_config, unlock};
use poise_harness::hosted::HostedDesk;
use poise_harness::{HeadlessCompositor, Told, WaylandTestClient, wait};
use wayland_client::protocol::wl_shm::Format;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    Anchor, KeyboardInteractivity,
};

const RED: u32 = 0xFFD0_3020;
const NOTHING: [bool; 0] = [];

fn desk() -> HeadlessCompositor {
    HeadlessCompositor::start_with_manual_clock(1280, 720, still_config())
}

fn open(comp: &HeadlessCompositor, name: &str) -> WaylandTestClient {
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel(name, name);
    app.commit_solid_shm_buffer(RED);
    app.pump(Duration::from_millis(30));
    comp.tick_ms(100.0);
    app.turn();
    app
}

/// Let `ms` pass. The loop looks at its times when it wakes: the command wakes it.
fn pass(comp: &HeadlessCompositor, app: &mut WaylandTestClient, ms: f32) {
    comp.tick_ms(ms);
    run(comp, "nop");
    app.turn();
}

/// What `app` hears of `suspended` from here on.
fn told(app: &WaylandTestClient) -> Vec<bool> {
    let log = app.state.log.iter();
    log.filter_map(|(_, t)| match t {
        Told::Suspended(on) => Some(*on),
        _ => None,
    })
    .collect()
}

/// `hide` puts the window `app` out of sight, `show` brings it back.
fn hides(comp: &HeadlessCompositor, app: &mut WaylandTestClient, hide: &str, show: &str) {
    app.state.log.clear();
    run(comp, hide);
    pass(comp, app, 2_900.0);
    assert_eq!(told(app), NOTHING, "{hide}: too soon");
    pass(comp, app, 200.0);
    assert_eq!(told(app), [true], "{hide}");
    run(comp, show);
    app.turn();
    assert_eq!(told(app), [true, false], "{show}");
    pass(comp, app, 5_000.0);
    assert_eq!(told(app), [true, false], "in sight after {show}");
}

#[test]
fn a_window_out_of_sight_is_told_after_three_seconds() {
    let comp = desk();
    let mut app = open(&comp, "app");
    hides(&comp, &mut app, "workspace 2", "workspace 1");
    hides(&comp, &mut app, "output * power off", "output * power on");

    let _other = open(&comp, "other");
    run(&comp, "layout tabbed");
    hides(
        &comp,
        &mut app,
        "[app_id=other] focus",
        "[app_id=app] focus",
    );
    run(&comp, "layout splith");
    app.turn();
    hides(
        &comp,
        &mut app,
        "[app_id=other] fullscreen enable",
        "[app_id=other] fullscreen disable",
    );
    hides(
        &comp,
        &mut app,
        "[app_id=app] move scratchpad",
        "[app_id=app] scratchpad show",
    );
}

#[test]
fn a_window_behind_the_lock_is_told() {
    let comp = desk();
    let mut app = open(&comp, "app");
    app.state.log.clear();
    let mut locker = lock(&comp);
    // The lock may fade in.
    for _ in 0..3 {
        pass(&comp, &mut app, 1_200.0);
    }
    pass(&comp, &mut app, 1_000.0);
    assert_eq!(told(&app), [true]);
    unlock(&mut locker);
    app.turn();
    assert_eq!(told(&app), [true, false]);
}

#[test]
fn a_short_look_away_tells_nothing() {
    let comp = desk();
    let mut app = open(&comp, "app");
    app.state.log.clear();
    for _ in 0..4 {
        run(&comp, "workspace 2");
        pass(&comp, &mut app, 2_000.0);
        run(&comp, "workspace 1");
        pass(&comp, &mut app, 2_000.0);
    }
    assert_eq!(told(&app), NOTHING);
}

/// An app may drop callbacks that come while it is suspended, and then show its old picture.
#[test]
fn a_window_hears_that_it_is_seen_before_it_is_let_draw() {
    let comp = desk();
    let mut app = open(&comp, "app");
    run(&comp, "workspace 2");
    pass(&comp, &mut app, 3_100.0);
    assert!(app.state.suspended);
    app.request_frame();
    app.turn();
    app.state.log.clear();
    run(&comp, "workspace 1");
    app.pump_until(|s| s.log.iter().any(|(_, t)| *t == Told::Frame));
    let heard: Vec<Told> = app.state.log.iter().map(|(_, t)| t.clone()).collect();
    let first = |what: Told| heard.iter().position(|t| *t == what);
    assert!(
        first(Told::Suspended(false)) < first(Told::Frame),
        "{heard:?}"
    );
    assert!(first(Told::Suspended(false)).is_some(), "{heard:?}");
}

/// A window that others only cover is uncovered by a drag, with its old picture if it slept.
#[test]
fn a_covered_window_is_not_told() {
    let comp = desk();
    let mut app = open(&comp, "app");
    let _over = open(&comp, "over");
    run(&comp, "[app_id=over] floating enable");
    run(&comp, "[app_id=over] resize set 1280 720");
    run(&comp, "[app_id=over] move position 0 0");
    app.turn();
    app.state.log.clear();
    pass(&comp, &mut app, 4_000.0);
    assert_eq!(told(&app), NOTHING);
}

#[test]
fn the_overview_and_the_switcher_show_the_windows_of_other_workspaces() {
    let comp = desk();
    let mut app = open(&comp, "app");
    run(&comp, "workspace 2");
    let _here = open(&comp, "here");
    pass(&comp, &mut app, 3_100.0);
    assert!(app.state.suspended);
    run(&comp, "poise_overview open");
    pass(&comp, &mut app, 500.0);
    assert!(!app.state.suspended, "in the overview");
    pass(&comp, &mut app, 4_000.0);
    assert!(!app.state.suspended, "in the overview for long");
    run(&comp, "poise_overview close");
    pass(&comp, &mut app, 1_000.0);
    pass(&comp, &mut app, 3_100.0);
    assert!(app.state.suspended, "after the overview");

    // The row of Super+Tab.
    run(&comp, "poise_key 125 1");
    run(&comp, "poise_workspace_switcher next");
    pass(&comp, &mut app, 500.0);
    assert!(!app.state.suspended, "in the switcher");
}

/// A suspended app may not draw. It has to at a new size, or it would come into sight at its old
/// one, and the windows beside it would wait for it.
#[test]
fn a_layout_change_out_of_sight_wakes_the_window_for_a_while() {
    let comp = desk();
    let mut app = open(&comp, "app");
    let _beside = open(&comp, "beside");
    run(&comp, "workspace 2");
    pass(&comp, &mut app, 3_100.0);
    assert!(app.state.suspended);
    app.state.log.clear();
    run(&comp, "[app_id=beside] move container to workspace 3");
    app.turn();
    let heard: Vec<Told> = app.state.log.iter().map(|(_, t)| t.clone()).collect();
    let resized = heard.iter().position(|t| matches!(t, Told::Size(..)));
    let awake = heard.iter().position(|t| *t == Told::Suspended(false));
    assert!(resized.is_some() && awake <= resized, "{heard:?}");
    assert!(!app.state.suspended, "{heard:?}");
    pass(&comp, &mut app, 2_900.0);
    assert!(!app.state.suspended);
    pass(&comp, &mut app, 200.0);
    assert!(app.state.suspended);
}

#[test]
fn a_window_whose_picture_is_taken_is_not_told() {
    let comp = HeadlessCompositor::start_with_two_outputs_and_gles(640, 360, still_config());
    let mut app = open(&comp, "shared");
    run(&comp, "workspace 5");
    let mut share = CaptureClient::connect(&comp.wayland_socket);
    let session = share.ext_toplevel_session("shared");
    let _ = share
        .capture_ext(&session, Format::Argb8888)
        .expect("first");
    // The next picture is due when the window draws, however long that takes.
    let (frame, _target) = share.ask_ext(&session);
    for _ in 0..3 {
        pass(&comp, &mut app, 4_000.0);
    }
    assert!(!app.state.suspended, "it is being shared");
    frame.destroy();
    session.destroy();
    share.wait_until(|_| true);
    pass(&comp, &mut app, 2_900.0);
    assert!(!app.state.suspended, "the share has just ended");
    pass(&comp, &mut app, 200.0);
    assert!(app.state.suspended, "the share has ended");

    // A new one wakes it at once.
    let session = share.ext_toplevel_session("shared");
    let (_frame, _target) = share.ask_ext(&session);
    assert!(app.pump_until(|s| !s.suspended), "shared again");
}

#[test]
fn the_input_of_an_agent_wakes_the_window() {
    let comp = desk();
    let mut app = open(&comp, "app");
    run(&comp, "workspace 2");
    pass(&comp, &mut app, 3_100.0);
    assert!(app.state.suspended);
    let mut agent = comp.ai();
    let window = agent.get_desktop().expect("desktop").windows[0].id;
    let (button, click) = (VirtualPointerButton::Left, PointerAction::Click);
    agent
        .click_window(window, 10.0, 10.0, button, click)
        .expect("a click");
    app.turn();
    assert!(!app.state.suspended);
    pass(&comp, &mut app, 3_100.0);
    assert!(app.state.suspended);
}

#[test]
fn a_live_switch_keeps_it() {
    let desk = HostedDesk::start();
    let mut app = WaylandTestClient::connect(&desk.wayland_socket);
    app.open_toplevel("app", "app");
    app.commit_solid_shm_buffer(RED);
    app.pump(Duration::from_millis(50));
    assert!(desk.command("workspace 2").contains("true"));
    assert!(app.pump_until(|s| s.suspended));
    // The host has the state soon after the app does.
    app.pump(Duration::from_millis(200));
    app.state.log.clear();
    let before = app.state.configure_count;
    desk.kill_and_wait();
    assert!(app.pump_until(|s| s.configure_count > before));
    app.pump(Duration::from_millis(500));
    assert_eq!(told(&app), NOTHING, "it slept on");
    assert!(desk.command("workspace 1").contains("true"));
    assert!(app.pump_until(|s| !s.suspended));
    wait::wait_for("the window to stay awake", || !app.state.suspended);
}

/// A panel that shows the window with `poise_window_view_v1`: somebody sees it.
#[test]
fn a_hidden_window_that_a_panel_shows_is_not_told() {
    let comp = desk();
    let mut app = open(&comp, "app");
    let tree = comp.get_tree();
    let node = find_app(&tree, "app").expect("the window");
    let id = node.foreign_toplevel_identifier.clone().expect("its name");
    let mut panel = WaylandTestClient::connect(&comp.wayland_socket);
    panel.open_layer_surface_configured(
        Layer::Top,
        "panel",
        Anchor::Top | Anchor::Left,
        (0, 0, 0, 0),
        (320, 180),
        0,
        KeyboardInteractivity::None,
        None,
    );
    panel.commit_solid_shm_buffer(0xFF80_8080);
    let view = panel.add_view(&id, [0.0, 0.0, 320.0, 180.0]);
    panel.commit_surface();
    app.state.log.clear();
    run(&comp, "workspace 2");
    pass(&comp, &mut app, 4_000.0);
    assert_eq!(told(&app), NOTHING, "the panel shows it");
    view.destroy();
    panel.commit_surface();
    panel.turn();
    pass(&comp, &mut app, 2_900.0);
    assert_eq!(told(&app), NOTHING, "too soon");
    pass(&comp, &mut app, 200.0);
    assert_eq!(told(&app), [true], "nobody sees it now");
}
