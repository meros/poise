//! Tier 3: a floating window dragged to a screen edge snaps with the default config, and
//! `floating_snap off` leaves it where it is let go.

use poise_config::{PoiseConfig, XwaylandMode};
use poise_harness::HeadlessCompositor;
use poise_harness::input_client::InputTestClient;

const W: u32 = 1280;
const H: u32 = 720;

fn find<'a>(node: &'a serde_json::Value, title: &str) -> Option<&'a serde_json::Value> {
    if node["name"] == title {
        return Some(node);
    }
    ["nodes", "floating_nodes"]
        .iter()
        .filter_map(|list| node[*list].as_array())
        .flatten()
        .find_map(|n| find(n, title))
}

fn rect(comp: &HeadlessCompositor) -> [i64; 4] {
    let tree = serde_json::to_value(comp.get_tree()).expect("tree");
    let r = &find(&tree, "app").expect("the window")["rect"];
    ["x", "y", "width", "height"].map(|k| r[k].as_i64().expect("a number"))
}

/// Drag the window from its middle to `(x, y)` with the pointer, as a client's own title bar does.
fn drag(
    comp: &HeadlessCompositor,
    app: &mut InputTestClient,
    ptr: &mut InputTestClient,
    x: u32,
    y: u32,
) {
    let [rx, ry, rw, rh] = rect(comp);
    let (cx, cy) = ((rx + rw / 2) as u32, (ry + rh / 2) as u32);
    ptr.virtual_pointer_motion_absolute(cx, cy, W, H);
    app.request_toplevel_move(1);
    ptr.virtual_pointer_motion_absolute(cx.midpoint(x), cy.midpoint(y), W, H);
    ptr.virtual_pointer_motion_absolute(x, y, W, H);
    ptr.virtual_pointer_button(0x110, false);
    comp.tick_ms(16.0);
}

#[test]
fn a_window_dragged_to_an_edge_snaps_unless_it_is_turned_off() {
    let mut config = PoiseConfig::default();
    config.appearance.look = poise_config::LookKind::Fx;
    config.layout.inner_gap = 0.0;
    config.layout.outer_gap = 0.0;
    config.appearance.animate_layout = false;
    config.xwayland = XwaylandMode::Disable;
    let comp = HeadlessCompositor::start_with_config(W, H, config);
    let mut app = InputTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("app");
    app.roundtrip();
    comp.run_command("floating enable, resize set 400 300, move position 300 200");
    let mut ptr = InputTestClient::connect(&comp.wayland_socket);
    ptr.create_virtual_pointer();

    drag(&comp, &mut app, &mut ptr, 1, 360);
    assert_eq!(rect(&comp), [0, 0, 640, 720], "the left half");
    drag(&comp, &mut app, &mut ptr, 640, 400);
    assert_eq!(rect(&comp)[2..], [400, 300], "its own size again");

    comp.run_command("floating_snap off");
    drag(&comp, &mut app, &mut ptr, 1, 360);
    assert_eq!(rect(&comp)[2..], [400, 300], "turned off");
}
