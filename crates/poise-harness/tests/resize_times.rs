//! `poisectl debug dump` says where the time goes from a change of a window's size to its new
//! picture (docs/internals/PERFORMANCE.md).

use poise_harness::common::{run, still_config};
use poise_harness::{HeadlessCompositor, WaylandTestClient, wait};
use serde_json::Value;

const RED: u32 = 0xFFD0_3020;

fn resizes(comp: &HeadlessCompositor) -> Value {
    let dump: Value = serde_json::from_str(&comp.inspect("dump")).expect("json");
    dump["resizes"].clone()
}

#[test]
fn a_change_of_size_is_timed_until_its_picture_shows() {
    let comp = HeadlessCompositor::start_with_config(1280, 720, still_config());
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("app", "app");
    app.commit_solid_shm_buffer(RED);
    let was = app.state.last_configure_size.unwrap();
    assert_eq!(resizes(&comp)["count"], 0, "a window that opens is not one");

    run(&comp, "fullscreen enable");
    assert_eq!(app.wait_for_configure(), (1280, 720));
    // It draws once more at the old size before it answers.
    app.state.last_configure_size = Some(was);
    app.commit_solid_shm_buffer_damaged(RED, (0, 0, 1, 1));
    assert_eq!(resizes(&comp)["count"], 0, "not its answer");
    app.state.last_configure_size = Some((1280, 720));
    app.commit_solid_shm_buffer(RED);
    wait::wait_for("the change to be timed", || resizes(&comp)["count"] == 1);

    let all = resizes(&comp);
    let line = &all["last"][0];
    assert_eq!(line["to"], serde_json::json!([1280, 720]));
    assert_eq!(line["from"], serde_json::json!([was.0, was.1]));
    assert_eq!(line["outdated"], 1, "{line}");
    let ms = |step: &str| {
        line[step]
            .as_f64()
            .unwrap_or_else(|| panic!("{step}: {line}"))
    };
    let steps = [
        "tell_ms", "app_ms", "fence_ms", "wait_ms", "frame_ms", "flip_ms",
    ];
    let sum: f64 = steps.into_iter().map(ms).sum();
    // Each is cut to a microsecond.
    assert!((sum - ms("total_ms")).abs() < 0.01, "{line}");
    assert_eq!(all["worst"], *line);
}
