//! Tier 3: every surface is told the scale of the output it is on, whichever output has the focus.
//!
//! The desk is the owner's: a panel at scale 2 (`HEADLESS-1`) and a monitor at 1.25 (`DP-1`).

use std::time::Duration;

use poise_harness::{HeadlessCompositor, WaylandTestClient};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_v1::WpFractionalScaleV1;

const PANEL: u32 = 240;
const MONITOR: u32 = 150;

fn desk() -> HeadlessCompositor {
    let comp = HeadlessCompositor::start(2560, 1440);
    run(&comp, "poise_add_virtual_output DP-1 2560 1440");
    run(&comp, "output HEADLESS-1 scale 2 pos 0 0");
    run(&comp, "output DP-1 scale 1.25 pos 1280 0");
    for _ in 0..100 {
        let scales: Vec<f64> = comp
            .get_outputs()
            .iter()
            .map(|o| f64::from(o.scale))
            .collect();
        if scales.contains(&2.0) && scales.contains(&1.25) {
            run(&comp, "focus output HEADLESS-1");
            return comp;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("outputs did not get their scales: {:?}", comp.get_outputs());
}

fn run(comp: &HeadlessCompositor, command: &str) {
    let reply = comp.run_command(command);
    assert!(!reply.contains("\"success\":false"), "{command}: {reply}");
}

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
    let comp = desk();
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
    let comp = desk();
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
    let comp = desk();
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
    let comp = desk();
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
    let comp = desk();
    let (mut app, scale) = open(&comp, "app");
    run(&comp, "focus output DP-1");
    run(&comp, "poise_overview");
    assert_eq!(told(&mut app, &scale), [PANEL]);
    run(&comp, "poise_overview");
    assert_eq!(told(&mut app, &scale), [PANEL]);
}

#[test]
fn a_lock_surface_has_the_scale_of_its_output() {
    let comp = desk();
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
