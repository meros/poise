//! Tier 3 Wayland integration tests for `v0.7` M2a:
//! - Hierarchical `Mat4` `WindowGroup` transforms (`poise_window_scale`) deliver exact
//!   inverse-transformed `wl_pointer` `local_pos` coordinates to real Wayland clients.
//! - Points outside the transformed `WindowGroup` bounds emit `wl_pointer.leave` even when
//!   inside the window's unscaled layout rectangle.
//! - Border insets + `Mat4` scaling compose cleanly with zero drift.

use poise_config::{FocusFollowsMouse, PoiseConfig};
use poise_harness::HeadlessCompositor;
use poise_harness::common::{run, wait_for_node};
use poise_harness::input_client::InputTestClient;

fn approx_point(actual: (f64, f64), expected: (f64, f64), eps: f64) -> bool {
    (actual.0 - expected.0).abs() <= eps && (actual.1 - expected.1).abs() <= eps
}

#[test]
fn tier3_scaled_window_delivers_exact_inverse_transformed_pointer_coords() {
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

    // Scale the window to 0.5x around its center (640, 360).
    // Mapped world rectangle: x: [320, 960], y: [180, 540]
    run(&comp, "poise_window_scale 0.5");
    // Sync one frame so the snapped scale is committed to the WindowGroup Mat4.
    let _ = comp.inspect("visuals");

    // 1) Enter inside scaled bounds at world (520, 240) -> local (400, 120).
    ptr.virtual_pointer_motion_absolute(520, 240, 1280, 720);
    assert!(
        app.wait_until(|s| s.pointer_inside),
        "pointer inside scaled WindowGroup bounds must enter client surface"
    );

    // 2) Move to world (840, 380) -> local:
    //    u = (840 - 640) / 0.5 + 640 = 1040.0
    //    v = (380 - 360) / 0.5 + 360 = 400.0
    ptr.virtual_pointer_motion_absolute(840, 380, 1280, 720);
    assert!(
        app.wait_until(|s| {
            s.pointer_motions
                .last()
                .is_some_and(|&p| approx_point(p, (1040.0, 400.0), 1.5))
        }),
        "expected inverse-transformed local_pos ~(1040, 400), got {:?}",
        app.state.pointer_motions
    );

    // 3) Move to world (460, 210) -> local:
    //    u = (460 - 640) / 0.5 + 640 = 280.0
    //    v = (210 - 360) / 0.5 + 360 = 60.0
    ptr.virtual_pointer_motion_absolute(460, 210, 1280, 720);
    assert!(
        app.wait_until(|s| {
            s.pointer_motions
                .last()
                .is_some_and(|&p| approx_point(p, (280.0, 60.0), 1.5))
        }),
        "expected inverse-transformed local_pos ~(280, 60), got {:?}",
        app.state.pointer_motions
    );

    // 4) Move to world (50, 50): inside unscaled 1280x720 rect, but OUTSIDE scaled [320..960, 180..540].
    //    Client must receive wl_pointer.leave!
    ptr.virtual_pointer_motion_absolute(50, 50, 1280, 720);
    assert!(
        app.wait_until(|s| !s.pointer_inside),
        "pointer outside scaled WindowGroup bounds must leave client surface"
    );

    // 5) Back to scale 1: pointer coordinates return to exact 1:1.
    run(&comp, "poise_window_scale reset");
    let _ = comp.inspect("visuals");

    ptr.virtual_pointer_motion_absolute(200, 150, 1280, 720);
    assert!(app.wait_until(|s| s.pointer_inside));
    ptr.virtual_pointer_motion_absolute(310, 245, 1280, 720);
    assert!(
        app.wait_until(|s| {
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
    // Apply 0.5x scale about the window's center (640, 360).
    // Surface-local (200, 100) sits at unscaled layout point (210, 110).
    // World point: (640 + (210 - 640)*0.5, 360 + (110 - 360)*0.5) = (425, 235).
    run(&comp, "poise_window_scale 0.5");
    let _ = comp.inspect("visuals");

    ptr.virtual_pointer_motion_absolute(640, 360, 1280, 720);
    assert!(app.wait_until(|s| s.pointer_inside));

    ptr.virtual_pointer_motion_absolute(425, 235, 1280, 720);
    assert!(
        app.wait_until(|s| {
            s.pointer_motions
                .last()
                .is_some_and(|&p| approx_point(p, (200.0, 100.0), 1.5))
        }),
        "expected border-inset + 0.5x scaled local_pos ~(200, 100), got {:?}",
        app.state.pointer_motions
    );
}
