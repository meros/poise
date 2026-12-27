//! Tier 3: input while one workspace fades out and the next one in. The look's own tests
//! (`poise-look-edge/tests/workspace_to_output.rs`) check how that is drawn.

use std::time::Duration;

use poise_config::PoiseConfig;
use poise_harness::common::run;
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use serde_json::Value;

fn inspect(comp: &HeadlessCompositor) -> Value {
    serde_json::from_str(&comp.inspect("overview")).expect("overview json")
}

fn rest(comp: &HeadlessCompositor) {
    for _ in 0..4 {
        comp.tick_ms(500.0);
    }
}

fn open(comp: &HeadlessCompositor, name: &str) -> (WaylandTestClient, u64) {
    let mut client = WaylandTestClient::connect(&comp.wayland_socket);
    client.open_toplevel(name, name);
    client.commit_solid_shm_buffer(0xFF80_2020);
    client.pump(Duration::from_millis(30));
    rest(comp);
    let id = inspect(comp)["focused"].as_u64();
    (client, id.expect("the new window has the focus"))
}

/// With focus that follows the mouse, a mouse that moves during the switch must not take the user
/// back to the workspace that still fades out under it.
#[test]
fn the_mouse_never_means_what_leaves() {
    let config = PoiseConfig {
        xwayland: poise_config::XwaylandMode::Disable,
        ..PoiseConfig::default()
    };
    assert!(config.focus_follows_mouse.is_enabled());
    let comp = HeadlessCompositor::start_with_manual_clock(1280, 720, config);
    let (_a, _) = open(&comp, "a");
    run(&comp, "workspace 2");
    let (_left, left) = open(&comp, "left");
    let (_right, right) = open(&comp, "right");
    run(&comp, "workspace 1");
    rest(&comp);
    run(&comp, "seat seat0 cursor set 200 300");
    run(&comp, "workspace 2");
    assert_eq!(
        inspect(&comp)["focused"].as_u64(),
        Some(right),
        "keys go there at once"
    );
    for x in [1000, 1010, 300, 310] {
        comp.tick_ms(8.0);
        run(&comp, &format!("seat seat0 cursor set {x} 300"));
        let state = inspect(&comp);
        let want = if x < 640 { left } else { right };
        assert_eq!(state["focused"].as_u64(), Some(want), "at {x}");
        assert_eq!(state["workspace"], "2");
    }
    // To an empty one: nothing is under the pointer but what leaves.
    run(&comp, "workspace 3");
    for x in [400, 900] {
        comp.tick_ms(8.0);
        run(&comp, &format!("seat seat0 cursor set {x} 300"));
        assert_eq!(inspect(&comp)["workspace"], "3");
    }
}
