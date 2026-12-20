//! Tier 3 Wayland integration tests for `v0.7` M2a:
//! - Hierarchical `Mat4` `WindowGroup` transforms (`workspace_transform`) deliver exact
//!   inverse-transformed `wl_pointer` `local_pos` coordinates to real Wayland clients.
//! - Points outside the transformed `WindowGroup` bounds emit `wl_pointer.leave` even when
//!   inside the window's unscaled layout rectangle.
//! - Border insets + `Mat4` scaling compose cleanly with zero drift.

use std::time::{Duration, Instant};

use poise_config::{FocusFollowsMouse, PoiseConfig};
use poise_harness::HeadlessCompositor;
use poise_harness::input_client::InputTestClient;
use serde_json::Value;

const TIMEOUT: Duration = Duration::from_secs(5);

fn find_node(node: &Value, app_id: &str) -> Option<Value> {
    if node["app_id"] == app_id {
        return Some(node.clone());
    }
    for key in ["nodes", "floating_nodes"] {
        if let Some(arr) = node[key].as_array() {
            for child in arr {
                if let Some(found) = find_node(child, app_id) {
                    return Some(found);
                }
            }
        }
    }
    None
}

fn wait_for_node(comp: &HeadlessCompositor, app_id: &str) -> Value {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let tree = serde_json::to_value(comp.get_tree()).expect("tree");
        if let Some(node) = find_node(&tree, app_id) {
            return node;
        }
        assert!(Instant::now() < deadline, "{app_id} did not appear in tree");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn approx_point(actual: (f64, f64), expected: (f64, f64), eps: f64) -> bool {
    (actual.0 - expected.0).abs() <= eps && (actual.1 - expected.1).abs() <= eps
}

#[test]
fn tier3_scaled_and_translated_workspace_delivers_exact_inverse_transformed_pointer_coords() {
    let mut cfg = PoiseConfig::default();
    cfg.layout.inner_gap = 0.0;
    cfg.layout.outer_gap = 0.0;
    cfg.appearance.border_width = 0.0;
    cfg.appearance.animate_layout = false;
    cfg.focus_follows_mouse = FocusFollowsMouse::No;
    cfg.xwayland = poise_config::XwaylandMode::Disable;

    let comp = HeadlessCompositor::start_with_config(1280, 720, cfg);
    let mut app = InputTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("scaled-app");
    app.bind_pointer();
    let node = wait_for_node(&comp, "scaled-app");
    assert_eq!(node["rect"]["width"].as_i64(), Some(1280));
    assert_eq!(node["rect"]["height"].as_i64(), Some(720));

    let mut ptr = InputTestClient::connect(&comp.wayland_socket);
    ptr.create_virtual_pointer();

    // Scale workspace 1 to 0.5x around output center (640, 360) and translate by (+100, -40).
    // Mapped world rectangle:
    //   x: [640 + (0 - 640)*0.5 + 100, 640 + (1280 - 640)*0.5 + 100] = [420, 1060]
    //   y: [360 + (0 - 360)*0.5 - 40,  360 + (720 - 360)*0.5 - 40]   = [140, 500]
    comp.run_command(r#"workspace_transform "1" 0.5 1 100 -40"#);
    // Sync one frame so the snapped workspace transform is committed to the WindowGroup Mat4.
    let _ = comp.run_command("poise_inspect_visuals");

    // 1) Enter inside scaled bounds at world (520, 240) -> local (200, 200).
    ptr.virtual_pointer_motion_absolute(520, 240, 1280, 720);
    assert!(
        app.wait_until(TIMEOUT, |s| s.pointer_inside),
        "pointer inside scaled WindowGroup bounds must enter client surface"
    );

    // 2) Move to world (840, 380) -> local:
    //    u = (840 - 100 - 640) / 0.5 + 640 = 840.0
    //    v = (380 + 40 - 360) / 0.5 + 360  = 480.0
    ptr.virtual_pointer_motion_absolute(840, 380, 1280, 720);
    assert!(
        app.wait_until(TIMEOUT, |s| {
            s.pointer_motions
                .last()
                .is_some_and(|&p| approx_point(p, (840.0, 480.0), 1.5))
        }),
        "expected inverse-transformed local_pos ~(840, 480), got {:?}",
        app.state.pointer_motions
    );

    // 3) Move to world (460, 170) -> local:
    //    u = (460 - 100 - 640) / 0.5 + 640 = 80.0
    //    v = (170 + 40 - 360) / 0.5 + 360  = 60.0
    ptr.virtual_pointer_motion_absolute(460, 170, 1280, 720);
    assert!(
        app.wait_until(TIMEOUT, |s| {
            s.pointer_motions
                .last()
                .is_some_and(|&p| approx_point(p, (80.0, 60.0), 1.5))
        }),
        "expected inverse-transformed local_pos ~(80, 60), got {:?}",
        app.state.pointer_motions
    );

    // 4) Move to world (50, 50): inside unscaled 1280x720 rect, but OUTSIDE scaled [420..1060, 140..500].
    //    Client must receive wl_pointer.leave!
    ptr.virtual_pointer_motion_absolute(50, 50, 1280, 720);
    assert!(
        app.wait_until(TIMEOUT, |s| !s.pointer_inside),
        "pointer outside scaled WindowGroup bounds must leave client surface"
    );

    // 5) Restore workspace transform to identity: pointer coordinates return to exact 1:1.
    comp.run_command(r#"workspace_transform "1" 1 1 0 0"#);
    let _ = comp.run_command("poise_inspect_visuals");

    ptr.virtual_pointer_motion_absolute(200, 150, 1280, 720);
    assert!(app.wait_until(TIMEOUT, |s| s.pointer_inside));
    ptr.virtual_pointer_motion_absolute(310, 245, 1280, 720);
    assert!(
        app.wait_until(TIMEOUT, |s| {
            s.pointer_motions
                .last()
                .is_some_and(|&p| approx_point(p, (310.0, 245.0), 1.5))
        }),
        "restored identity transform should deliver 1:1 coords ~(310, 245), got {:?}",
        app.state.pointer_motions
    );
}

#[test]
fn tier3_scaled_window_with_border_inset_delivers_exact_local_pos() {
    let mut cfg = PoiseConfig::default();
    cfg.layout.inner_gap = 0.0;
    cfg.layout.outer_gap = 0.0;
    cfg.appearance.border_width = 10.0;
    cfg.appearance.animate_layout = false;
    cfg.focus_follows_mouse = FocusFollowsMouse::No;
    cfg.xwayland = poise_config::XwaylandMode::Disable;

    let comp = HeadlessCompositor::start_with_config(1280, 720, cfg);
    let mut app = InputTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("bordered-scaled");
    app.bind_pointer();
    let _ = wait_for_node(&comp, "bordered-scaled");

    let mut ptr = InputTestClient::connect(&comp.wayland_socket);
    ptr.create_virtual_pointer();

    // Unscaled content rect is inset by border_width=10 -> (10, 10, 1260, 700).
    // Apply 0.5x scale about output center (640, 360) with zero translation.
    // Surface-local (200, 100) sits at unscaled layout point (210, 110).
    // World point: (640 + (210 - 640)*0.5, 360 + (110 - 360)*0.5) = (425, 235).
    comp.run_command(r#"workspace_transform "1" 0.5 1 0 0"#);
    let _ = comp.run_command("poise_inspect_visuals");

    ptr.virtual_pointer_motion_absolute(640, 360, 1280, 720);
    assert!(app.wait_until(TIMEOUT, |s| s.pointer_inside));

    ptr.virtual_pointer_motion_absolute(425, 235, 1280, 720);
    assert!(
        app.wait_until(TIMEOUT, |s| {
            s.pointer_motions
                .last()
                .is_some_and(|&p| approx_point(p, (200.0, 100.0), 1.5))
        }),
        "expected border-inset + 0.5x scaled local_pos ~(200, 100), got {:?}",
        app.state.pointer_motions
    );
}
