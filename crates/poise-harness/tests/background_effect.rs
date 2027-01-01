//! `ext_background_effect_v1`: a client that asks for a blur gets one, with nothing in the config.

use poise_harness::hosted::HostedDesk;
use poise_harness::raw_client::{A, RawClient};
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use serde_json::Value;

/// A layer surface over the middle of the screen, 200 by 100, that lets everything through.
struct Panel {
    surface: u32,
    effect: u32,
}

fn panel(app: &mut RawClient, namespace: &str) -> Panel {
    let shell = app.global("zwlr_layer_shell_v1");
    let surface = app.surface();
    let overlay = A::U(3);
    let args = vec![A::O(surface), A::O(0), overlay, A::S(namespace)];
    let role = app.call(shell, "get_layer_surface", args);
    app.call(role, "set_size", vec![A::U(200), A::U(100)]);
    app.call(surface, "commit", vec![]);
    let serial = app.expect(role, "configure").word(0);
    app.call(role, "ack_configure", vec![A::U(serial)]);
    let manager = app.global("ext_background_effect_manager_v1");
    let effect = app.call(manager, "get_background_effect", vec![A::O(surface)]);
    app.draw(surface, 200, 100, 0);
    app.roundtrip();
    Panel { surface, effect }
}

/// Ask for a blur behind `rects`; it applies with the next commit.
fn ask(app: &mut RawClient, effect: u32, rects: &[[i32; 4]]) {
    let compositor = app.global("wl_compositor");
    let region = app.call(compositor, "create_region", vec![]);
    for rect in rects {
        app.call(region, "add", rect.map(A::I).into());
    }
    app.call(effect, "set_blur_region", vec![A::O(region)]);
    app.call(region, "destroy", vec![]);
}

fn commit(app: &mut RawClient, surface: u32) {
    app.call(surface, "commit", vec![]);
    app.roundtrip();
}

/// The place, the first radius and the kind of each piece of glass that is drawn.
fn glass(inspected: &str) -> Vec<([f64; 4], f64)> {
    let inspected: Value = serde_json::from_str(inspected).expect("json");
    let list = |v: &Value| v.as_array().expect("a list").clone();
    list(&inspected["resolved_glass"])
        .iter()
        .flat_map(|g| list(&g["shapes"]))
        .map(|s| {
            let of = |name: &str| s["rect"][name].as_f64().expect("a number");
            let radius = s["radii"][0].as_f64().expect("a radius");
            ([of("x"), of("y"), of("w"), of("h")], radius)
        })
        .collect()
}

#[test]
fn a_panel_gets_the_blur_it_asks_for_with_its_next_commit() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut app = RawClient::connect(&comp.wayland_socket);
    let manager = app.global("ext_background_effect_manager_v1");
    assert_eq!(app.expect(manager, "capabilities").word(0), 1, "blur");
    let p = panel(&mut app, "bar");
    assert!(glass(&comp.inspect("glass")).is_empty());

    ask(&mut app, p.effect, &[[10, 10, 50, 40]]);
    app.roundtrip();
    assert!(glass(&comp.inspect("glass")).is_empty(), "not committed");
    commit(&mut app, p.surface);
    let one = vec![([10.0, 10.0, 50.0, 40.0], 0.0)];
    assert_eq!(glass(&comp.inspect("glass")), one);

    // Larger than the surface: cut to it.
    ask(&mut app, p.effect, &[[0, 0, i32::MAX, i32::MAX]]);
    commit(&mut app, p.surface);
    let all = vec![([0.0, 0.0, 200.0, 100.0], 0.0)];
    assert_eq!(glass(&comp.inspect("glass")), all);

    app.call(p.effect, "set_blur_region", vec![A::O(0)]);
    commit(&mut app, p.surface);
    assert!(glass(&comp.inspect("glass")).is_empty());

    ask(&mut app, p.effect, &[[10, 10, 50, 40]]);
    commit(&mut app, p.surface);
    app.call(p.effect, "destroy", vec![]);
    app.roundtrip();
    assert_eq!(glass(&comp.inspect("glass")), one, "until the commit");
    commit(&mut app, p.surface);
    assert!(glass(&comp.inspect("glass")).is_empty());
}

#[test]
fn a_window_gets_its_blur_too() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut app = RawClient::connect(&comp.wayland_socket);
    let window = app.window("app");
    app.draw(window.surface, 1280, 720, 0x4000_0000);
    let manager = app.global("ext_background_effect_manager_v1");
    let args = vec![A::O(window.surface)];
    let effect = app.call(manager, "get_background_effect", args);
    // The window is the part of the surface inside its shadow.
    let inner = vec![A::I(20), A::I(20), A::I(1240), A::I(680)];
    app.call(window.xdg, "set_window_geometry", inner);
    ask(&mut app, effect, &[[50, 60, 300, 200]]);
    commit(&mut app, window.surface);
    let found = glass(&comp.inspect("glass"));
    assert_eq!(found, [([30.0, 40.0, 300.0, 200.0], 0.0)]);
}

#[test]
fn the_config_and_exact_shapes_go_before_the_region() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut app = RawClient::connect(&comp.wayland_socket);
    let p = panel(&mut app, "bar");
    ask(&mut app, p.effect, &[[10, 10, 50, 40]]);
    commit(&mut app, p.surface);

    // The region says where, the config what.
    let _ = comp.run_command(r#"layer_effects "bar" "liquid_glass enable""#);
    let region = vec![([10.0, 10.0, 50.0, 40.0], 0.0)];
    assert_eq!(glass(&comp.inspect("glass")), region);
    let _ = comp.run_command(r#"layer_effects "bar" "liquid_glass disable""#);
    assert!(
        glass(&comp.inspect("glass")).is_empty(),
        "the owner said no"
    );
    let _ = comp.run_command(r#"layer_effects "bar" "blur enable""#);
    assert_eq!(glass(&comp.inspect("glass")), region);

    let manager = app.global("wlrfx_background_effect_shape_manager_v1");
    let shape = app.call(manager, "get_shape", vec![A::O(p.surface)]);
    let exact = [20.5_f32, 10.0, 60.0, 40.0, 8.0, 8.0, 8.0, 8.0];
    let exact = exact.map(|v| ((v * 256.0) as i32).to_ne_bytes()).concat();
    app.call(shape, "set_shapes", vec![A::Bytes(exact)]);
    commit(&mut app, p.surface);
    let found = glass(&comp.inspect("glass"));
    assert_eq!(found, [([20.5, 10.0, 60.0, 40.0], 8.0)]);
    app.call(shape, "destroy", vec![]);
    commit(&mut app, p.surface);
    assert_eq!(glass(&comp.inspect("glass")), region);
}

#[test]
fn two_effects_for_one_surface_and_one_for_none_are_errors() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut app = RawClient::connect(&comp.wayland_socket);
    let manager = app.global("ext_background_effect_manager_v1");
    let surface = app.surface();
    let first = app.call(manager, "get_background_effect", vec![A::O(surface)]);
    app.call(first, "destroy", vec![]);
    app.call(manager, "get_background_effect", vec![A::O(surface)]);
    app.roundtrip();
    app.call(manager, "get_background_effect", vec![A::O(surface)]);
    app.wait(|a| a.error.is_some());
    let error = app.error.unwrap_or_default();
    let exists = "ext_background_effect_manager_v1 error 0:";
    assert!(error.starts_with(exists), "{error}");

    let mut app = RawClient::connect(&comp.wayland_socket);
    let manager = app.global("ext_background_effect_manager_v1");
    let surface = app.surface();
    let effect = app.call(manager, "get_background_effect", vec![A::O(surface)]);
    app.call(surface, "destroy", vec![]);
    app.roundtrip();
    app.call(effect, "set_blur_region", vec![A::O(0)]);
    app.wait(|a| a.error.is_some());
    let error = app.error.unwrap_or_default();
    let gone = "ext_background_effect_surface_v1 error 0:";
    assert!(error.starts_with(gone), "{error}");
}

/// The blur is seen: thin stripes behind the region run into each other, and stay sharp outside
/// of it, also in the corner that the rows of the region leave out.
#[test]
fn stripes_are_soft_only_behind_the_region() {
    let config = HeadlessCompositor::plain_config();
    let comp = HeadlessCompositor::start_with_gles(640, 360, config, true);
    let mut under = WaylandTestClient::connect(&comp.wayland_socket);
    under.open_toplevel("stripes", "stripes");
    let stripes: Vec<u8> = (0..640 * 360)
        .flat_map(|at| {
            let light = if at % 640 / 2 % 2 == 0 { 255 } else { 0 };
            [light, light, light, 255]
        })
        .collect();
    under.commit_rgba_shm_buffer(640, 360, &stripes);

    let mut app = RawClient::connect(&comp.wayland_socket);
    let p = panel(&mut app, "bar");
    // A round rect of 160 by 80 with corners of 30, in rows as a toolkit sends it.
    let rows: Vec<[i32; 4]> = (0..80)
        .map(|row| {
            let from_edge = (row.min(79 - row) as f32) + 0.5;
            let up = (30.0 - from_edge).max(0.0);
            let inset = (30.0 - (900.0 - up * up).sqrt()).round() as i32;
            [20 + inset, 10 + row, 160 - 2 * inset, 1]
        })
        .collect();
    ask(&mut app, p.effect, &rows);
    commit(&mut app, p.surface);
    comp.tick_ms(1000.0);
    let shapes = glass(&comp.inspect("glass"));
    assert_eq!(shapes.len(), 1, "{shapes:?}");

    let frame = comp.capture();
    // The panel stands in the middle: from (220, 130).
    let spread = |x: u32, y: u32| {
        let row = (x..x + 8).map(|x| frame.data[((y * 640 + x) * 4) as usize]);
        i32::from(row.clone().max().unwrap()) - i32::from(row.min().unwrap())
    };
    assert!(spread(320, 180) < 60, "the middle: {}", spread(320, 180));
    assert!(spread(320, 135) > 200, "above: {}", spread(320, 135));
    assert!(spread(100, 180) > 200, "beside: {}", spread(100, 180));
    assert!(spread(240, 141) > 200, "the corner: {}", spread(240, 141));
}

#[test]
fn the_blur_is_there_after_a_live_switch() {
    let desk = HostedDesk::start();
    let mut app = RawClient::connect(&desk.wayland_socket);
    let p = panel(&mut app, "bar");
    ask(&mut app, p.effect, &[[10, 10, 50, 40]]);
    commit(&mut app, p.surface);
    let one = vec![([10.0, 10.0, 50.0, 40.0], 0.0)];
    assert_eq!(glass(&desk.inspect("glass")), one);
    desk.kill_and_wait();
    app.roundtrip();
    assert_eq!(glass(&desk.inspect("glass")), one);
    ask(&mut app, p.effect, &[[0, 0, 20, 20]]);
    commit(&mut app, p.surface);
    let moved = vec![([0.0, 0.0, 20.0, 20.0], 0.0)];
    assert_eq!(glass(&desk.inspect("glass")), moved);
}
