//! Tier 3: a layer surface hears `closed` when its screen goes away, and nothing of it moves to
//! another screen, as under sway. Before, the bar of an unplugged monitor went to the remaining one
//! and reserved room there, and its client was never told.

use std::time::Duration;

use poise_harness::common::{lock, run, unlock};
use poise_harness::hosted::HostedDesk;
use poise_harness::raw_client::{A, RawClient};
use poise_harness::{ClientState, HeadlessCompositor, RecordedKeyboardEvent, WaylandTestClient};
use wayland_client::protocol::wl_output::WlOutput;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols::xdg::shell::client::xdg_popup::XdgPopup;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1,
};

const BAR: i32 = 40;

fn desk() -> HeadlessCompositor {
    let comp = HeadlessCompositor::start(1280, 720);
    plug(&comp);
    run(&comp, "focus output HEADLESS-1");
    comp
}

fn plug(comp: &HeadlessCompositor) {
    run(comp, "poise_add_virtual_output DP-1 1920 1080");
}

fn unplug(comp: &HeadlessCompositor, name: &str) {
    run(comp, &format!("poise_remove_virtual_output {name}"));
}

/// The screen `name` that is there now. One of that name that was unplugged does not count.
fn screen(client: &mut WaylandTestClient, name: &str) -> WlOutput {
    let find = |s: &ClientState| {
        let live = |o| s.live_outputs.iter().any(|(_, l)| l == o);
        let mut found = s.outputs.iter().filter(|(o, n)| n == name && live(o));
        found.next().map(|(o, _)| o.clone())
    };
    assert!(
        client.pump_until(|s| find(s).is_some()),
        "no wl_output {name}"
    );
    find(&client.state).unwrap()
}

/// Ask for a layer surface, a bar at the top edge of `output`, without a buffer yet.
fn ask_for_bar(
    client: &mut WaylandTestClient,
    output: Option<&WlOutput>,
    keyboard: KeyboardInteractivity,
) -> (WlSurface, ZwlrLayerSurfaceV1) {
    let qh = client.queue.handle();
    let state = &mut client.state;
    let surface = state.compositor.as_ref().unwrap().create_surface(&qh, ());
    let shell = state.layer_shell.as_ref().unwrap();
    let role = shell.get_layer_surface(&surface, output, Layer::Top, "bar".into(), &qh, ());
    role.set_anchor(Anchor::Top | Anchor::Left | Anchor::Right);
    role.set_size(0, BAR as u32);
    role.set_exclusive_zone(BAR);
    role.set_keyboard_interactivity(keyboard);
    surface.commit();
    state.pending_layer_serial = None;
    state.surface = Some(surface.clone());
    state.layer_surface = Some(role.clone());
    (surface, role)
}

fn bar(client: &mut WaylandTestClient, output: Option<&WlOutput>) -> ZwlrLayerSurfaceV1 {
    bar_with(client, output, KeyboardInteractivity::None).1
}

fn bar_with(
    client: &mut WaylandTestClient,
    output: Option<&WlOutput>,
    keyboard: KeyboardInteractivity,
) -> (WlSurface, ZwlrLayerSurfaceV1) {
    let (surface, role) = ask_for_bar(client, output, keyboard);
    draw(client, &role);
    (surface, role)
}

fn draw(client: &mut WaylandTestClient, role: &ZwlrLayerSurfaceV1) {
    assert!(
        client.pump_until(|s| s.pending_layer_serial.is_some()),
        "no configure"
    );
    role.ack_configure(client.state.pending_layer_serial.take().unwrap());
    client.commit_solid_shm_buffer(0xFF20_40D0);
    settle(client);
}

fn settle(client: &mut WaylandTestClient) {
    client.pump(Duration::from_millis(80));
}

/// What the bars leave for the workspace on every screen, as (screen, y, height).
fn room(comp: &HeadlessCompositor) -> Vec<(String, i32, i32)> {
    let mut all: Vec<_> = comp
        .get_workspaces()
        .iter()
        .filter(|w| w.visible)
        .map(|w| (w.output.clone(), w.rect.y, w.rect.height))
        .collect();
    all.sort();
    all
}

#[test]
fn a_bar_is_closed_with_its_screen_and_takes_no_room_on_another() {
    let comp = desk();
    let before = room(&comp);
    let mut client = WaylandTestClient::connect(&comp.wayland_socket);
    let dp = screen(&mut client, "DP-1");
    let role = bar(&mut client, Some(&dp));
    let with_bar = room(&comp);
    assert_ne!(with_bar, before, "the bar reserves room on DP-1");
    assert_eq!(with_bar[1], before[1], "and none on HEADLESS-1");

    unplug(&comp, "DP-1");
    settle(&mut client);
    assert_eq!(client.state.layers_closed, std::slice::from_ref(&role));
    assert_eq!(room(&comp), before[1..], "HEADLESS-1 keeps its room");

    // What was on its way, and the late destroy, do no harm. It hears nothing more.
    role.set_size(0, 90);
    client.commit_solid_shm_buffer(0xFFD0_4020);
    settle(&mut client);
    assert_eq!(room(&comp), before[1..]);
    assert_eq!(client.state.pending_layer_serial, None);
    client.destroy_layer_surface();
    assert_eq!(client.state.layers_closed.len(), 1, "closed once");

    // The screen is back, with a new bar on it and nowhere else.
    plug(&comp);
    let dp = screen(&mut client, "DP-1");
    bar(&mut client, Some(&dp));
    assert_eq!(room(&comp), with_bar);
}

/// A launcher or a notification: Poise chose the screen, and it still goes with it.
#[test]
fn a_surface_that_named_no_screen_is_closed_with_the_one_it_got() {
    let comp = desk();
    let mut stays = WaylandTestClient::connect(&comp.wayland_socket);
    bar(&mut stays, None);
    run(&comp, "focus output DP-1");
    let mut goes = WaylandTestClient::connect(&comp.wayland_socket);
    let role = bar(&mut goes, None);
    unplug(&comp, "DP-1");
    settle(&mut goes);
    settle(&mut stays);
    assert_eq!(goes.state.layers_closed, [role]);
    assert!(stays.state.layers_closed.is_empty());
}

/// Switched off for good is gone, as in sway. A dark screen, or one with another mode, is not.
#[test]
fn only_a_disabled_screen_closes_its_surfaces() {
    let comp = desk();
    let mut client = WaylandTestClient::connect(&comp.wayland_socket);
    let dp = screen(&mut client, "DP-1");
    let role = bar(&mut client, Some(&dp));
    for change in [
        "output DP-1 power off",
        "output DP-1 power on",
        "output DP-1 mode 1280x720",
        "output DP-1 scale 1.5",
        "output DP-1 transform 90",
        "output DP-1 pos 3000 0",
    ] {
        run(&comp, change);
        settle(&mut client);
        assert!(client.state.layers_closed.is_empty(), "{change}");
    }
    run(&comp, "output DP-1 disable");
    settle(&mut client);
    assert_eq!(client.state.layers_closed, [role]);
}

/// The last screen goes too when a dock is unplugged with the lid closed.
#[test]
fn the_last_screen_closes_its_surfaces_and_new_ones_wait_for_the_next() {
    let comp = desk();
    let before = room(&comp);
    let mut client = WaylandTestClient::connect(&comp.wayland_socket);
    let panel = screen(&mut client, "HEADLESS-1");
    let first = bar(&mut client, Some(&panel));
    unplug(&comp, "HEADLESS-1");
    settle(&mut client);
    assert_eq!(client.state.layers_closed, [first]);
    unplug(&comp, "DP-1");

    let (_, waits) = ask_for_bar(&mut client, None, KeyboardInteractivity::None);
    settle(&mut client);
    assert_eq!(client.state.layers_closed.len(), 1, "it waits");
    plug(&comp);
    draw(&mut client, &waits);
    let with_bar = room(&comp);
    assert_ne!(with_bar, before[..1], "it is on the new screen");

    // It belongs to that screen now, also when there is another one to go to.
    run(&comp, "poise_add_virtual_output DP-2 1920 1080");
    unplug(&comp, "DP-1");
    settle(&mut client);
    assert_eq!(client.state.layers_closed.last(), Some(&waits));
    assert_eq!(client.state.layers_closed.len(), 2);
}

#[test]
fn a_closed_surface_gives_up_the_keyboard_and_its_menus() {
    let comp = desk();
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("app", "app");
    let mut launcher = WaylandTestClient::connect(&comp.wayland_socket);
    let dp = screen(&mut launcher, "DP-1");
    let (_, role) = bar_with(&mut launcher, Some(&dp), KeyboardInteractivity::Exclusive);
    let menu = menu_of(&mut launcher, &role);
    settle(&mut app);
    let enters = |c: &WaylandTestClient| {
        let events = c.state.keyboard_events.iter();
        events
            .filter(|e| matches!(e, RecordedKeyboardEvent::Enter))
            .count()
    };
    assert_eq!(enters(&launcher), 1, "the launcher has the keyboard");
    let before = enters(&app);

    unplug(&comp, "DP-1");
    settle(&mut launcher);
    settle(&mut app);
    assert_eq!(launcher.state.layers_closed, [role]);
    assert_eq!(launcher.state.popup_dones, [menu]);
    assert_eq!(enters(&app), before + 1, "the window has it again");
}

fn menu_of(client: &mut WaylandTestClient, role: &ZwlrLayerSurfaceV1) -> XdgPopup {
    let qh = client.queue.handle();
    let state = &client.state;
    let wm_base = state.wm_base.clone().unwrap();
    let positioner = wm_base.create_positioner(&qh, ());
    positioner.set_size(64, 64);
    positioner.set_anchor_rect(0, 0, 10, 10);
    let surface = state.compositor.as_ref().unwrap().create_surface(&qh, ());
    let menu = wm_base
        .get_xdg_surface(&surface, &qh, ())
        .get_popup(None, &positioner, &qh, ());
    role.get_popup(&menu);
    surface.commit();
    settle(client);
    menu
}

#[test]
fn the_lock_stays_when_a_screen_with_a_bar_goes() {
    let comp = desk();
    let mut client = WaylandTestClient::connect(&comp.wayland_socket);
    let dp = screen(&mut client, "DP-1");
    let role = bar(&mut client, Some(&dp));
    let mut locker = lock(&comp);
    unplug(&comp, "DP-1");
    settle(&mut client);
    settle(&mut locker);
    assert_eq!(client.state.layers_closed, [role]);
    assert!(!locker.state.session_finished_event, "still locked");
    let windows = comp.inspect("dump");
    assert!(!windows.is_empty(), "Poise lives");
    unlock(&mut locker);
    plug(&comp);
    let dp = screen(&mut client, "DP-1");
    bar(&mut client, Some(&dp));
    assert_eq!(client.state.layers_closed.len(), 1);
}

/// A bar on the screen `DP-1` of a session under poise-host.
fn hosted_bar(desk: &HostedDesk) -> (RawClient, u32, u32) {
    let add = desk.command("poise_add_virtual_output DP-1 1920 1080");
    assert!(add.contains("true"), "{add}");
    let mut client = RawClient::connect(&desk.wayland_socket);
    let shell = client.global("zwlr_layer_shell_v1");
    let screens = client.globals["wl_output"].clone();
    let &(name, version) = screens.last().unwrap();
    let screen = client.bind("wl_output", name, version);
    let surface = client.surface();
    let args = vec![A::O(surface), A::O(screen), A::U(2), A::S("bar")];
    let role = client.call(shell, "get_layer_surface", args);
    client.call(role, "set_size", vec![A::U(0), A::U(30)]);
    client.call(role, "set_anchor", vec![A::U(1 | 4 | 8)]);
    client.call(role, "set_exclusive_zone", vec![A::I(30)]);
    client.call(surface, "commit", vec![]);
    assert_eq!(client.expect(role, "configure").word(1), 1920);
    client.draw(surface, 1920, 30, 0xff11_2233);
    client.roundtrip();
    (client, surface, role)
}

/// The next Poise is not told of a surface that this one closed.
#[test]
fn a_closed_surface_does_not_come_back_after_a_switch() {
    let desk = HostedDesk::start_with(&["--probation", "0"], &["--gles"]);
    let before = desk.workspaces()[0].rect;
    let (mut client, surface, role) = hosted_bar(&desk);
    let gone = desk.command("poise_remove_virtual_output DP-1");
    assert!(gone.contains("true"), "{gone}");
    client.expect(role, "closed");
    for _ in 0..2 {
        desk.kill_and_wait();
        client.roundtrip();
        assert_eq!(desk.workspaces()[0].rect, before);
    }
    assert_eq!(client.count(role, "closed"), 1);
    client.draw(surface, 1920, 30, 0xff33_2211);
    client.call(role, "destroy", vec![]);
    client.call(surface, "destroy", vec![]);
    client.roundtrip();
}

/// The screen went while no Poise was there to say so.
#[test]
fn a_surface_whose_screen_is_gone_after_a_switch_is_closed() {
    let desk = HostedDesk::start_with(&["--probation", "0"], &["--gles"]);
    let before = desk.workspaces()[0].rect;
    let (mut client, surface, role) = hosted_bar(&desk);
    desk.kill_and_wait();
    client.expect(role, "closed");
    assert_eq!(desk.workspaces()[0].rect, before);
    client.draw(surface, 1920, 30, 0xff33_2211);
    client.call(role, "destroy", vec![]);
    client.call(surface, "destroy", vec![]);
    client.roundtrip();
    desk.kill_and_wait();
    client.roundtrip();
    assert_eq!(client.count(role, "closed"), 1);
}

/// An app hides its panel and shows it again on the same surface. What it has of that surface
/// still counts, as the object that tells it the scale.
#[test]
fn a_panel_that_is_shown_again_hears_the_scale() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut app = RawClient::connect(&comp.wayland_socket);
    let shell = app.global("zwlr_layer_shell_v1");
    let manager = app.global("wp_fractional_scale_manager_v1");
    let surface = app.surface();
    let scale = app.call(manager, "get_fractional_scale", vec![A::O(surface)]);
    for (set, told) in [("1", 120), ("1.5", 180)] {
        let reply = comp.run_command(&format!("output * scale {set}"));
        assert!(reply.contains("true"), "{reply}");
        let args = vec![A::O(surface), A::O(0), A::U(2), A::S("bar")];
        let role = app.call(shell, "get_layer_surface", args);
        app.call(role, "set_size", vec![A::U(200), A::U(30)]);
        app.call(surface, "commit", vec![]);
        app.expect(role, "configure");
        app.draw(surface, 200, 30, 0xff11_2233);
        app.roundtrip();
        let heard = app.of(scale, "preferred_scale").map(|e| e.word(0)).last();
        assert_eq!(heard, Some(told), "at {set}");
        app.call(role, "destroy", vec![]);
        app.call(surface, "attach", vec![A::O(0), A::I(0), A::I(0)]);
        app.call(surface, "commit", vec![]);
        app.roundtrip();
    }
}
