//! `poisectl debug dump` says what each window waits for before it can draw.

use std::time::Duration;

use poise_harness::common::{run, still_config};
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use serde_json::Value;

fn waits(comp: &HeadlessCompositor) -> Value {
    let dump: Value = serde_json::from_str(&comp.inspect("dump")).expect("debug dump json");
    dump["frame_waits"][0].clone()
}

fn pass(comp: &HeadlessCompositor, app: &mut WaylandTestClient, ms: f32) {
    comp.tick_ms(ms);
    run(comp, "nop");
    app.turn();
}

#[test]
fn the_dump_says_what_a_window_waits_for() {
    let comp = HeadlessCompositor::start_with_manual_clock(1280, 720, still_config());
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("app", "app");
    app.commit_solid_shm_buffer(0xFFD0_3020);
    app.pump(Duration::from_millis(30));
    pass(&comp, &mut app, 1_000.0);

    let seen = waits(&comp);
    assert_eq!(seen["app"], "app", "{seen}");
    assert!(seen["in_sight_ms"].as_u64() >= Some(1_000), "{seen}");
    assert_eq!(seen["waits_for_callback_ms"], Value::Null, "{seen}");
    assert_eq!(seen["told_suspended"], false, "{seen}");

    // Hidden: it is owed no frame, and the dump tells that from one that stands still.
    run(&comp, "workspace 2");
    app.request_frame();
    app.turn();
    pass(&comp, &mut app, 3_500.0);
    let hidden = waits(&comp);
    assert_eq!(hidden["in_sight_ms"], Value::Null, "{hidden}");
    assert!(
        hidden["waits_for_callback_ms"].as_u64() >= Some(3_000),
        "{hidden}"
    );
    assert_eq!(hidden["told_suspended"], true, "{hidden}");

    run(&comp, "workspace 1");
    app.pump(Duration::from_millis(60));
    let back = waits(&comp);
    assert_eq!(back["waits_for_callback_ms"], Value::Null, "{back}");
    assert!(back["last_callback_ms_ago"].is_u64(), "{back}");
    assert_eq!(back["told_suspended"], false, "{back}");
}
