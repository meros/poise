//! Tier 3: a surface gets `wl_surface.leave` and `enter` when its window goes to another output,
//! so that clients without `wp_fractional_scale_v1` draw for the right one.
//!
//! The desk is the owner's: a panel at scale 2 (`HEADLESS-1`) and a monitor at 1.25 (`DP-1`).

use std::time::Duration;

use poise_harness::input_client::InputTestClient;
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use wayland_client::protocol::wl_surface::WlSurface;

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
    let comp = desk();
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
    let comp = desk();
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
    let comp = desk();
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
    let comp = desk();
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
