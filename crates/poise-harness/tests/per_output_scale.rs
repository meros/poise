//! Tier 3: every surface is told the scale of the output it is on, whichever output has the focus.
//!
//! The desk has a laptop's panel at scale 2 (`HEADLESS-1`) and a monitor at 1.25 (`DP-1`).

use std::time::Duration;

use poise_harness::common::{run, two_scale_desk};
use poise_harness::input_client::InputTestClient;
use poise_harness::raw_client::{A, RawClient};
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_v1::WpFractionalScaleV1;

const PANEL: u32 = 240;
const MONITOR: u32 = 150;

fn connect(comp: &HeadlessCompositor) -> WaylandTestClient {
    WaylandTestClient::connect(&comp.wayland_socket)
}

fn track(client: &mut WaylandTestClient, surface: &WlSurface) -> WpFractionalScaleV1 {
    let qh = client.queue.handle();
    let mgr = client.state.fractional_scale_mgr.as_ref().unwrap();
    let tracked = mgr.get_fractional_scale(surface, &qh, ());
    client.queue.roundtrip(&mut client.state).unwrap();
    tracked
}

fn open(comp: &HeadlessCompositor, name: &str) -> (WaylandTestClient, WpFractionalScaleV1) {
    let mut client = connect(comp);
    client.open_toplevel(name, name);
    let surface = client.state.surface.clone().unwrap();
    let scale = track(&mut client, &surface);
    (client, scale)
}

/// Let the client redraw, then every scale that this surface was told so far.
fn told(client: &mut WaylandTestClient, surface: &WpFractionalScaleV1) -> Vec<u32> {
    client.commit_surface();
    client.pump(Duration::from_millis(40));
    client
        .state
        .preferred_scales
        .iter()
        .filter(|(s, _)| s == surface)
        .map(|&(_, scale)| scale)
        .collect()
}

#[test]
fn focus_on_another_output_does_not_rescale_windows() {
    let comp = two_scale_desk();
    let (mut left, left_scale) = open(&comp, "left");
    assert_eq!(told(&mut left, &left_scale), [PANEL]);

    run(&comp, "focus output DP-1");
    let (mut right, right_scale) = open(&comp, "right");
    for output in ["HEADLESS-1", "DP-1", "HEADLESS-1"] {
        run(&comp, &format!("focus output {output}"));
        assert_eq!(told(&mut left, &left_scale), [PANEL]);
        assert_eq!(told(&mut right, &right_scale), [MONITOR]);
    }

    // The scale of the output itself changes while the focus is elsewhere.
    run(&comp, "output DP-1 scale 1.5");
    for _ in 0..50 {
        if told(&mut right, &right_scale).len() > 1 {
            break;
        }
    }
    assert_eq!(told(&mut right, &right_scale), [MONITOR, 180]);
    assert_eq!(told(&mut left, &left_scale), [PANEL]);
}

#[test]
fn subsurfaces_popups_and_layers_follow_their_parent_and_output() {
    let comp = two_scale_desk();
    let mut bar = connect(&comp);
    bar.open_layer_surface("bar");
    let surface = bar.state.surface.clone().unwrap();
    let bar_scale = track(&mut bar, &surface);

    let (mut app, window) = open(&comp, "app");
    app.attach_child_subsurface(10, 10, 32, 32);
    let child_surface = app.state.child_surface.clone().unwrap();
    let child = track(&mut app, &child_surface);

    // The menu opens while the other output has the focus.
    run(&comp, "focus output DP-1");
    let qh = app.queue.handle();
    let wm_base = app.state.wm_base.clone().unwrap();
    let positioner = wm_base.create_positioner(&qh, ());
    positioner.set_size(64, 64);
    positioner.set_anchor_rect(0, 0, 10, 10);
    let menu_surface = app
        .state
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let menu_xdg = wm_base.get_xdg_surface(&menu_surface, &qh, ());
    let _menu = menu_xdg.get_popup(app.state.xdg_surface.as_ref(), &positioner, &qh, ());
    menu_surface.commit();
    let menu = track(&mut app, &menu_surface);

    for output in ["HEADLESS-1", "DP-1"] {
        run(&comp, &format!("focus output {output}"));
        child_surface.commit();
        menu_surface.commit();
        assert_eq!(told(&mut app, &window), [PANEL]);
        assert_eq!(told(&mut app, &child), [PANEL]);
        assert_eq!(told(&mut app, &menu), [PANEL]);
        assert_eq!(told(&mut bar, &bar_scale), [PANEL]);
    }

    // The whole window goes to the monitor, without a commit of the subsurface or the menu.
    run(&comp, "[app_id=app] move container to output DP-1");
    assert_eq!(told(&mut app, &window), [PANEL, MONITOR]);
    assert_eq!(told(&mut app, &child), [PANEL, MONITOR]);
    assert_eq!(told(&mut app, &menu), [PANEL, MONITOR]);
    assert_eq!(told(&mut bar, &bar_scale), [PANEL]);
}

#[test]
fn scale_changes_once_when_the_window_changes_output() {
    let comp = two_scale_desk();
    let (mut app, scale) = open(&comp, "app");

    // Over the edge, but mostly on the panel.
    run(
        &comp,
        "floating enable; resize set 400 300; move absolute position 1000 100",
    );
    assert_eq!(told(&mut app, &scale), [PANEL]);
    run(&comp, "move absolute position 1200 100");
    assert_eq!(told(&mut app, &scale), [PANEL, MONITOR]);

    // With its workspace.
    run(&comp, "move workspace to output HEADLESS-1");
    assert_eq!(told(&mut app, &scale), [PANEL, MONITOR, PANEL]);
}

#[test]
fn hidden_windows_keep_the_scale_of_their_output() {
    let comp = two_scale_desk();
    let (mut hidden, hidden_scale) = open(&comp, "hidden");
    let (mut parked, parked_scale) = open(&comp, "parked");
    run(&comp, "move scratchpad");
    run(&comp, "workspace other");
    // Workspace "3" goes away when it is left. The parked window outlives it.
    run(&comp, "workspace 3");
    let (mut lone, lone_scale) = open(&comp, "lone");
    run(&comp, "move scratchpad; workspace other");
    for output in ["DP-1", "HEADLESS-1", "DP-1"] {
        run(&comp, &format!("focus output {output}"));
        assert_eq!(told(&mut hidden, &hidden_scale), [PANEL]);
        assert_eq!(told(&mut parked, &parked_scale), [PANEL]);
        assert_eq!(told(&mut lone, &lone_scale), [PANEL]);
    }
    // Shown on the monitor, it belongs there.
    run(&comp, "[app_id=lone] scratchpad show");
    assert_eq!(told(&mut lone, &lone_scale), [PANEL, MONITOR]);
}

#[test]
fn the_overview_does_not_rescale_windows() {
    let comp = two_scale_desk();
    let (mut app, scale) = open(&comp, "app");
    run(&comp, "focus output DP-1");
    run(&comp, "poise_overview");
    assert_eq!(told(&mut app, &scale), [PANEL]);
    run(&comp, "poise_overview");
    assert_eq!(told(&mut app, &scale), [PANEL]);
}

#[test]
fn a_lock_surface_has_the_scale_of_its_output() {
    let comp = two_scale_desk();
    run(&comp, "focus output DP-1");
    let mut locker = connect(&comp);
    let qh = locker.queue.handle();
    let state = &locker.state;
    let lock = state.session_lock_mgr.as_ref().unwrap().lock(&qh, ());
    let surface = state.compositor.as_ref().unwrap().create_surface(&qh, ());
    // The first `wl_output` is the panel.
    let panel = state.output.as_ref().unwrap();
    let lock_surface = lock.get_lock_surface(&surface, panel, &qh, ());
    let scale = track(&mut locker, &surface);
    locker.pump(Duration::from_millis(80));
    let (serial, w, h) = locker.state.pending_lock_configure.take().unwrap();
    assert_eq!((w, h), (1280, 720));
    lock_surface.ack_configure(serial);
    locker.state.surface = Some(surface);
    locker.commit_solid_shm_buffer(0xFF10_1014);
    assert_eq!(told(&mut locker, &scale), [PANEL]);
}

fn scale_object(app: &mut RawClient, surface: u32) -> u32 {
    let manager = app.global("wp_fractional_scale_manager_v1");
    app.call(manager, "get_fractional_scale", vec![A::O(surface)])
}

fn scales(app: &RawClient, scale: u32) -> Vec<u32> {
    let events = app.of(scale, "preferred_scale");
    events.map(|e| e.word(0)).collect()
}

/// What SDL does: the surface and its scale object first, the toplevel when the window is shown.
/// A scale for the hidden window is a size event, which ffplay takes for its window being open.
#[test]
fn a_surface_hears_its_scale_when_it_gets_a_role() {
    let comp = two_scale_desk();
    let mut app = RawClient::connect(&comp.wayland_socket);
    let surface = app.surface();
    let scale = scale_object(&mut app, surface);
    let child = app.surface();
    let child_scale = scale_object(&mut app, child);
    let subcompositor = app.global("wl_subcompositor");
    let args = vec![A::O(child), A::O(surface)];
    app.call(subcompositor, "get_subsurface", args);
    app.call(child, "commit", vec![]);
    app.call(surface, "commit", vec![]);
    app.roundtrip();
    // The focus on another output is no reason either.
    run(&comp, "focus output DP-1");
    app.roundtrip();
    assert_eq!(scales(&app, scale), [0; 0], "no role");
    assert_eq!(scales(&app, child_scale), [0; 0], "its parent has no role");

    let shell = app.global("xdg_wm_base");
    let xdg = app.call(shell, "get_xdg_surface", vec![A::O(surface)]);
    app.call(xdg, "get_toplevel", vec![]);
    app.call(surface, "commit", vec![]);
    app.expect(xdg, "configure");
    assert_eq!(scales(&app, scale), [MONITOR]);
    assert_eq!(scales(&app, child_scale), [MONITOR]);
    let heard = |object, name| {
        let mut events = app.events.iter();
        events.position(|e| e.object == object && e.name == name)
    };
    assert!(
        heard(scale, "preferred_scale") < heard(xdg, "configure"),
        "the scale comes with the size"
    );
}

/// A cursor and the icon of a drag make their scale object before they have their role, too.
#[test]
fn a_cursor_and_a_drag_icon_hear_their_scale_at_once() {
    let comp = two_scale_desk();
    let mut app = RawClient::connect(&comp.wayland_socket);
    let seat = app.global("wl_seat");
    let pointer = app.call(seat, "get_pointer", vec![]);
    let window = app.window("app");
    let mut ptr = InputTestClient::connect(&comp.wayland_socket);
    ptr.create_virtual_pointer();
    run(&comp, "poise_motion_abs 300 300");
    let enter = app.expect(pointer, "enter").word(0);

    let cursor = app.surface();
    let cursor_scale = scale_object(&mut app, cursor);
    app.roundtrip();
    assert_eq!(scales(&app, cursor_scale), [0; 0], "no role");
    let args = vec![A::U(enter), A::O(cursor), A::I(0), A::I(0)];
    app.call(pointer, "set_cursor", args);
    app.roundtrip();
    assert_eq!(scales(&app, cursor_scale), [PANEL]);

    ptr.virtual_pointer_button(0x110, true);
    let press = app.expect(pointer, "button").word(0);
    let manager = app.global("wl_data_device_manager");
    let device = app.call(manager, "get_data_device", vec![A::O(seat)]);
    let source = app.call(manager, "create_data_source", vec![]);
    let icon = app.surface();
    let icon_scale = scale_object(&mut app, icon);
    let args = vec![A::O(source), A::O(window.surface), A::O(icon), A::U(press)];
    app.call(device, "start_drag", args);
    app.roundtrip();
    assert_eq!(scales(&app, icon_scale), [PANEL]);
}

/// As GTK does with a menu that it hides and shows again: the surface and its scale object stay, and
/// the role is new.
#[test]
fn a_menu_and_a_panel_that_come_back_hear_a_new_scale() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut app = RawClient::connect(&comp.wayland_socket);
    let window = app.window("app");
    app.draw(window.surface, 300, 200, 0xff20_40c0);
    let (menu, panel) = (app.surface(), app.surface());
    let objects = [scale_object(&mut app, menu), scale_object(&mut app, panel)];
    let wm_base = app.global("xdg_wm_base");
    let xdg = app.call(wm_base, "get_xdg_surface", vec![A::O(menu)]);
    let layer_shell = app.global("zwlr_layer_shell_v1");

    let show = |app: &mut RawClient| {
        let rules = app.call(wm_base, "create_positioner", vec![]);
        app.call(rules, "set_size", vec![A::I(50), A::I(50)]);
        let rect = vec![A::I(0), A::I(0), A::I(10), A::I(10)];
        app.call(rules, "set_anchor_rect", rect);
        let popup = app.call(xdg, "get_popup", vec![A::O(window.xdg), A::O(rules)]);
        let args = vec![A::O(panel), A::O(0), A::U(2), A::S("panel")];
        let layer = app.call(layer_shell, "get_layer_surface", args);
        app.call(layer, "set_size", vec![A::U(50), A::U(50)]);
        app.call(menu, "commit", vec![]);
        app.call(panel, "commit", vec![]);
        app.expect(popup, "configure");
        app.expect(layer, "configure");
        app.draw(menu, 50, 50, 0xff00_ff00);
        app.draw(panel, 50, 50, 0xff00_ffff);
        app.roundtrip();
        [popup, layer]
    };
    for role in show(&mut app) {
        app.call(role, "destroy", vec![]);
    }
    for surface in [menu, panel] {
        app.call(surface, "attach", vec![A::O(0), A::I(0), A::I(0)]);
        app.call(surface, "commit", vec![]);
    }
    show(&mut app);
    for object in objects {
        assert_eq!(scales(&app, object), [120], "nothing new yet");
    }
    run(&comp, "output HEADLESS-1 scale 2");
    for object in objects {
        let told = app.wait(move |app| scales(app, object) == [120, 240]);
        assert!(told, "told {:?}", scales(&app, object));
    }
}
