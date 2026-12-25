//! How the overview and `workspace_transform` (Super+Tab of posture) share the screen: the
//! overview opens from where the workspaces are drawn, and while it is up nothing else moves them.

use std::time::Duration;

use poise_config::PoiseConfig;
use poise_harness::common::run;
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use serde_json::Value;

fn inspect(comp: &HeadlessCompositor) -> Value {
    serde_json::from_str(&comp.run_command("poise_inspect_overview")).expect("overview json")
}

fn open(comp: &HeadlessCompositor, name: &str) -> (WaylandTestClient, u64) {
    let mut client = WaylandTestClient::connect(&comp.wayland_socket);
    client.open_toplevel(name, name);
    client.commit_solid_shm_buffer(0xFF80_2020);
    client.pump(Duration::from_millis(30));
    comp.tick_ms(400.0);
    let id = inspect(comp)["focused"].as_u64().expect("focused");
    (client, id)
}

fn drawn(comp: &HeadlessCompositor, id: u64) -> [f64; 4] {
    let state = inspect(comp);
    let windows = state["windows"].as_array().unwrap();
    let window = windows
        .iter()
        .find(|w| w["id"].as_u64() == Some(id))
        .unwrap_or_else(|| panic!("window {id} is drawn: {state}"));
    [0, 1, 2, 3].map(|i| window["drawn"][i].as_f64().unwrap())
}

/// The largest difference between two rects, in any number.
fn apart(a: [f64; 4], b: [f64; 4]) -> f64 {
    a.iter()
        .zip(b)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0, f64::max)
}

fn rest(comp: &HeadlessCompositor) {
    for _ in 0..4 {
        comp.tick_ms(500.0);
    }
}

/// Two workspaces with a window each, in the row of the switcher: the first one in the middle.
fn in_the_switcher() -> (HeadlessCompositor, [WaylandTestClient; 2], [u64; 2]) {
    let mut config = PoiseConfig::default();
    config.layout.inner_gap = 0.0;
    config.layout.outer_gap = 0.0;
    config.appearance.border_width = 0.0;
    config.xwayland = poise_config::XwaylandMode::Disable;
    let comp = HeadlessCompositor::start_with_manual_clock(1280, 720, config);
    let (a, ida) = open(&comp, "a");
    run(&comp, "workspace 2");
    let (b, idb) = open(&comp, "b");
    run(&comp, "workspace 1");
    run(&comp, r#"workspace_transform "2" 0.6 0 800 0"#);
    run(
        &comp,
        r#"workspace_transform "1" 0.6 1 0 0; workspace_transform "2" 0.6 0.85 800 0"#,
    );
    rest(&comp);
    (comp, [a, b], [ida, idb])
}

#[test]
fn the_overview_opens_from_the_middle_of_the_switcher() {
    let (comp, _clients, ids) = in_the_switcher();
    let row = ids.map(|id| drawn(&comp, id));
    assert!((row[0][2] - 768.0).abs() < 1.0, "{row:?}");
    assert!((row[1][0] - 1056.0).abs() < 1.0, "{row:?}");

    // Fingers open it by a twentieth: the windows go a twentieth of their way, from where the
    // switcher has them.
    run(&comp, "poise_gesture_begin swipe 4");
    run(&comp, "poise_gesture_update 0 -15");
    let first = ids.map(|id| drawn(&comp, id));
    run(&comp, "poise_gesture_update 0 -285");
    let open = ids.map(|id| drawn(&comp, id));
    for i in 0..2 {
        let way = apart(row[i], open[i]);
        let step = apart(row[i], first[i]);
        assert!(way > 20.0, "the overview moves it: {way}");
        assert!(step < way * 0.06, "no jump at the start: {step} of {way}");
    }

    // Given back, they are where the switcher has them.
    run(&comp, "poise_gesture_update 0 300");
    run(&comp, "poise_gesture_end");
    rest(&comp);
    assert_eq!(inspect(&comp)["active"], false);
    for i in 0..2 {
        assert!(apart(row[i], drawn(&comp, ids[i])) < 1.0);
    }
}

#[test]
fn a_transform_waits_until_the_overview_has_closed() {
    let (comp, _clients, ids) = in_the_switcher();
    run(&comp, "poise_gesture_begin swipe 4");
    run(&comp, "poise_gesture_update 0 -150");
    let held = ids.map(|id| drawn(&comp, id));

    // The switcher goes on meanwhile: nothing moves under the fingers.
    run(
        &comp,
        r#"workspace_transform "1" 0.4 1 100 0; workspace_transform "2" 0.4 0.5 900 0"#,
    );
    rest(&comp);
    for i in 0..2 {
        assert!(apart(held[i], drawn(&comp, ids[i])) < 0.01);
    }

    run(&comp, "poise_gesture_update 0 -150");
    run(&comp, "poise_gesture_end");
    rest(&comp);
    let open = ids.map(|id| drawn(&comp, id));
    run(
        &comp,
        r#"workspace_transform "1" 1 1 0 0; workspace_transform "2" 0.4 0 900 0"#,
    );
    rest(&comp);
    for i in 0..2 {
        assert!(apart(open[i], drawn(&comp, ids[i])) < 0.01);
    }

    // What came last shows when it has closed.
    run(&comp, "poise_overview");
    rest(&comp);
    let full = [0.0, 0.0, 1280.0, 720.0];
    let now = drawn(&comp, ids[0]);
    assert!(apart(now, full) < 1.0, "{now:?}");
}

#[test]
fn another_workspace_shows_in_an_open_overview() {
    let (comp, _clients, ids) = in_the_switcher();
    run(&comp, "poise_overview");
    rest(&comp);
    // The switcher lets go: workspace 2 is the shown one, and at full size when it closes.
    run(
        &comp,
        r#"workspace_transform "1" 0.6 0 -800 0; workspace 2; workspace_transform "2" 1 1 0 0"#,
    );
    rest(&comp);
    run(&comp, "poise_overview");
    rest(&comp);
    let now = drawn(&comp, ids[1]);
    assert!(apart(now, [0.0, 0.0, 1280.0, 720.0]) < 1.0, "{now:?}");
}
