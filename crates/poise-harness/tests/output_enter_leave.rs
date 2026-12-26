//! Tier 3: a surface gets `wl_surface.leave` and `enter` when its window goes to another output,
//! so that clients without `wp_fractional_scale_v1` draw for the right one.
//!
//! The desk is the owner's: a panel at scale 2 (`HEADLESS-1`) and a monitor at 1.25 (`DP-1`).

use std::time::Duration;

use poise_harness::common::{run, two_scale_desk};
use poise_harness::input_client::InputTestClient;
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use wayland_client::protocol::wl_surface::WlSurface;

/// Every enter (`+NAME`) and leave (`-NAME`) that `surface` got so far.
fn events(client: &mut WaylandTestClient, surface: &WlSurface) -> Vec<String> {
    client.pump(Duration::from_millis(60));
    let st = &client.state;
    let name = |o| st.outputs.iter().find(|(x, _)| x == o).unwrap().1.clone();
    st.surface_outputs
        .iter()
        .filter(|(s, ..)| s == surface)
        .map(|(_, entered, o)| format!("{}{}", if *entered { '+' } else { '-' }, name(o)))
        .collect()
}

/// A window with a subsurface and a menu, all of it on the panel.
fn window_with_menu(comp: &HeadlessCompositor) -> (WaylandTestClient, [WlSurface; 3]) {
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("app", "app");
    app.attach_child_subsurface(10, 10, 32, 32);
    let qh = app.queue.handle();
    let wm_base = app.state.wm_base.clone().unwrap();
    let positioner = wm_base.create_positioner(&qh, ());
    positioner.set_size(64, 64);
    positioner.set_anchor_rect(0, 0, 10, 10);
    let menu = app
        .state
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let menu_xdg = wm_base.get_xdg_surface(&menu, &qh, ());
    let _popup = menu_xdg.get_popup(app.state.xdg_surface.as_ref(), &positioner, &qh, ());
    menu.commit();
    let all = [
        app.state.surface.clone().unwrap(),
        app.state.child_surface.clone().unwrap(),
        menu,
    ];
    for surface in &all {
        surface.commit();
        assert_eq!(events(&mut app, surface), ["+HEADLESS-1"]);
    }
    (app, all)
}

#[test]
fn a_window_moved_by_command_leaves_the_old_output_with_its_subsurfaces_and_menus() {
    let comp = two_scale_desk();
    let (mut app, surfaces) = window_with_menu(&comp);
    // The focus alone changes nothing.
    run(&comp, "focus output DP-1; focus output HEADLESS-1");
    run(&comp, "[app_id=app] move container to output DP-1");
    for surface in &surfaces {
        assert_eq!(
            events(&mut app, surface),
            ["+HEADLESS-1", "+DP-1", "-HEADLESS-1"]
        );
    }
}

#[test]
fn a_workspace_moved_to_another_output_takes_its_windows_along() {
    let comp = two_scale_desk();
    let (mut app, surfaces) = window_with_menu(&comp);
    run(&comp, "move workspace to output DP-1");
    for surface in &surfaces {
        assert_eq!(
            events(&mut app, surface),
            ["+HEADLESS-1", "+DP-1", "-HEADLESS-1"]
        );
    }
}

#[test]
fn a_dragged_window_changes_output_once() {
    let comp = two_scale_desk();
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("app", "app");
    let surface = app.state.surface.clone().unwrap();
    run(
        &comp,
        "floating enable; resize set 400 300; move absolute position 1000 100",
    );
    assert_eq!(events(&mut app, &surface), ["+HEADLESS-1"]);

    let mut ptr = InputTestClient::connect(&comp.wayland_socket);
    ptr.create_virtual_pointer();
    let seat = app.state.seat.clone().unwrap();
    app.state.toplevel.as_ref().unwrap()._move(&seat, 1);
    app.pump(Duration::from_millis(40));
    for _ in 0..30 {
        ptr.virtual_pointer_motion(10.0, 0.0);
    }
    ptr.virtual_pointer_button(0x110, false);
    let tree = serde_json::to_value(comp.get_tree()).unwrap();
    let x = app_x(&tree).expect("app in the tree");
    assert!(x > 1100, "dragged to x = {x}");
    assert_eq!(
        events(&mut app, &surface),
        ["+HEADLESS-1", "+DP-1", "-HEADLESS-1"]
    );
}

fn app_x(node: &serde_json::Value) -> Option<i64> {
    if node["app_id"] == "app" {
        return node["rect"]["x"].as_i64();
    }
    ["nodes", "floating_nodes"]
        .iter()
        .filter_map(|key| node[key].as_array())
        .flatten()
        .find_map(app_x)
}

#[test]
fn unplugging_an_output_moves_its_windows_to_another_one() {
    let comp = two_scale_desk();
    let (mut app, surfaces) = window_with_menu(&comp);
    run(&comp, "[app_id=app] move container to output DP-1");
    run(&comp, "poise_remove_virtual_output DP-1");
    for surface in &surfaces {
        let got = events(&mut app, surface);
        assert_eq!(
            got.last().map(String::as_str),
            Some("+HEADLESS-1"),
            "{got:?}"
        );
        assert!(got.contains(&"-DP-1".to_string()), "{got:?}");
    }
}

/// What mpv does: `get_toplevel` first, then a fractional scale, then the commit without a buffer.
/// Until its first buffer it hears the scale and no `enter`. mpv 0.42 ignores a first
/// `preferred_scale` of 1 on an entered surface, and then sends
/// `wp_viewport.set_destination(0, 0)`, which is a protocol error.
fn enters_when_it_maps(comp: &HeadlessCompositor, scale_120: u32) {
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    let qh = app.queue.handle();
    let state = &mut app.state;
    let compositor = state.compositor.as_ref().unwrap();
    let surface = compositor.create_surface(&qh, ());
    // mpv draws its video in a subsurface.
    let video = compositor.create_surface(&qh, ());
    let subcompositor = state.subcompositor.as_ref().unwrap();
    let _video_role = subcompositor.get_subsurface(&video, &surface, &qh, ());
    let wm_base = state.wm_base.as_ref().unwrap();
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    state.toplevel = Some(xdg_surface.get_toplevel(&qh, ()));
    state.xdg_surface = Some(xdg_surface);
    let scales = state.fractional_scale_mgr.as_ref().unwrap();
    state.fractional_scale = Some(scales.get_fractional_scale(&surface, &qh, ()));
    state.surface = Some(surface.clone());
    video.commit();
    surface.commit();
    let size = app.wait_for_configure();
    assert_eq!(app.state.preferred_scale_120, Some(scale_120));
    assert_eq!(events(&mut app, &surface), [""; 0], "it has not mapped");
    assert_eq!(events(&mut app, &video), [""; 0], "its window has not");

    app.stage_viewport_destination(size);
    app.commit_solid_shm_buffer(0xFF20_40D0);
    assert_eq!(events(&mut app, &surface), ["+HEADLESS-1"]);
    assert_eq!(events(&mut app, &video), ["+HEADLESS-1"]);

    // A null buffer unmaps it: it is on no output again.
    surface.attach(None, 0, 0);
    surface.commit();
    assert_eq!(events(&mut app, &surface), ["+HEADLESS-1", "-HEADLESS-1"]);
    assert_eq!(events(&mut app, &video), ["+HEADLESS-1", "-HEADLESS-1"]);
}

#[test]
fn a_window_enters_its_output_when_it_maps_at_scale_1() {
    enters_when_it_maps(&HeadlessCompositor::start(1280, 720), 120);
}

#[test]
fn a_window_enters_its_output_when_it_maps_at_scale_2() {
    enters_when_it_maps(&two_scale_desk(), 240);
}
