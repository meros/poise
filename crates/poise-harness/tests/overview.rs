//! M3b: the live overview, driven by touchpad swipes (docs/ENGINE_AND_SHELL.md, "M3b").
//!
//! The clock is the test's (`poise_tick`), so the fingers' speed is exact: updates sent without a
//! tick between them have no speed, and a tick between two updates sets it.

use std::time::Duration;

use poise_config::{GestureBinding, InputAction, LookKind, PoiseConfig};
use poise_harness::{HeadlessCompositor, RecordedPointerEvent, WaylandTestClient};
use serde_json::Value;

const W: f64 = 1280.0;
const H: f64 = 720.0;

fn config() -> PoiseConfig {
    let mut config = PoiseConfig::default();
    config.layout.inner_gap = 0.0;
    config.layout.outer_gap = 0.0;
    config.xwayland = poise_config::XwaylandMode::Disable;
    config
}

fn start(config: PoiseConfig) -> HeadlessCompositor {
    HeadlessCompositor::start_with_manual_clock(W as u32, H as u32, config)
}

fn run(comp: &HeadlessCompositor, command: &str) {
    let reply = comp.run_command(command);
    assert!(!reply.contains("\"success\":false"), "{command}: {reply}");
}

fn inspect(comp: &HeadlessCompositor) -> Value {
    serde_json::from_str(&comp.run_command("poise_inspect_overview")).expect("overview json")
}

/// Open a window that draws, and return it with its id.
fn open(comp: &HeadlessCompositor, name: &str, argb: u32) -> (WaylandTestClient, u64) {
    let mut client = WaylandTestClient::connect(&comp.wayland_socket);
    client.open_toplevel(name, name);
    client.commit_solid_shm_buffer(argb);
    client.pump(Duration::from_millis(30));
    comp.tick_ms(400.0);
    let id = inspect(comp)["focused"].as_u64().expect("the new window has the focus");
    (client, id)
}

/// Let every client draw what it was told, and the springs come to rest.
fn settle(comp: &HeadlessCompositor, clients: &mut [&mut WaylandTestClient]) {
    for _ in 0..3 {
        for c in clients.iter_mut() {
            c.commit_solid_shm_buffer(0xFF30_6090);
            c.pump(Duration::from_millis(10));
        }
        comp.tick_ms(500.0);
    }
}

fn drawn(state: &Value, id: u64) -> [f64; 4] {
    let w = state["windows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["id"].as_u64() == Some(id))
        .unwrap_or_else(|| panic!("window {id} is drawn: {state}"));
    let r = w["drawn"].as_array().unwrap();
    [0, 1, 2, 3].map(|i| r[i].as_f64().unwrap())
}

fn area(r: [f64; 4]) -> f64 {
    r[2] * r[3]
}

fn center(r: [f64; 4]) -> (f64, f64) {
    (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
}

fn progress(state: &Value) -> f64 {
    state["progress"].as_f64().unwrap_or(0.0)
}

fn tiles(state: &Value) -> Vec<u64> {
    state["tiles"]
        .as_array()
        .map(|t| t.iter().filter_map(Value::as_u64).collect())
        .unwrap_or_default()
}

fn overlap(a: [f64; 4], b: [f64; 4]) -> f64 {
    let w = (a[0] + a[2]).min(b[0] + b[2]) - a[0].max(b[0]);
    let h = (a[1] + a[3]).min(b[1] + b[3]) - a[1].max(b[1]);
    w.max(0.0) * h.max(0.0)
}

#[test]
fn progress_follows_the_fingers_and_a_slow_short_swipe_closes() {
    let comp = start(config());
    let (mut a, ida) = open(&comp, "a", 0xFF80_2020);
    let (mut b, idb) = open(&comp, "b", 0xFF20_8020);
    settle(&comp, &mut [&mut a, &mut b]);
    let full = area(drawn(&inspect(&comp), ida));

    run(&comp, "poise_gesture_begin swipe 4");
    let s = inspect(&comp);
    assert_eq!(s["active"], true, "{s}");
    assert_eq!(s["held"], true);
    assert_eq!(progress(&s), 0.0);

    // 75 px up of the 300 that open it: a quarter.
    run(&comp, "poise_gesture_update 0 -75");
    let quarter = inspect(&comp);
    assert!((progress(&quarter) - 0.25).abs() < 1e-4, "{quarter}");
    run(&comp, "poise_gesture_update 0 -75");
    let half = inspect(&comp);
    assert!((progress(&half) - 0.5).abs() < 1e-4, "{half}");
    // Follow jumps: the windows are where the fingers have them, at once.
    let (aq, ah) = (area(drawn(&quarter, ida)), area(drawn(&half, ida)));
    assert!(ah < aq && aq < full, "{full} {aq} {ah}");
    // Down again closes it as far.
    run(&comp, "poise_gesture_update 0 30");
    assert!((progress(&inspect(&comp)) - 0.4).abs() < 1e-4);

    // Released below half with no speed: it closes, and the windows go back.
    run(&comp, "poise_gesture_end");
    let s = inspect(&comp);
    assert_eq!(s["active"], false, "{s}");
    settle(&comp, &mut [&mut a, &mut b]);
    let s = inspect(&comp);
    assert!((area(drawn(&s, ida)) - full).abs() < 1.0, "{s}");
    assert!(area(drawn(&s, idb)) > 0.0);
}

#[test]
fn release_speed_decides_open_or_closed() {
    let comp = start(config());
    let (mut a, ida) = open(&comp, "a", 0xFF80_2020);
    let (mut b, idb) = open(&comp, "b", 0xFF20_8020);
    settle(&comp, &mut [&mut a, &mut b]);

    // A flick: 90 px in 20 ms, only 0.3 of the way, opens.
    run(&comp, "poise_gesture_begin swipe 4");
    for _ in 0..3 {
        run(&comp, "poise_gesture_update 0 -30");
        comp.tick_ms(10.0);
    }
    run(&comp, "poise_gesture_end");
    let s = inspect(&comp);
    assert_eq!(s["active"], true, "{s}");
    assert_eq!(progress(&s), 1.0);
    assert_eq!(s["held"], false);
    settle(&comp, &mut [&mut a, &mut b]);
    let open = inspect(&comp);
    let (ra, rb) = (drawn(&open, ida), drawn(&open, idb));
    assert!(overlap(ra, rb) < 1.0, "tiles overlap: {open}");
    for r in [ra, rb] {
        assert!(r[0] >= 0.0 && r[1] >= 0.0, "{r:?}");
        assert!(r[0] + r[2] <= W + 0.5 && r[1] + r[3] <= H + 0.5, "{r:?}");
    }

    // The same travel back down, then held still: no speed, so it stays open.
    run(&comp, "poise_gesture_begin swipe 4");
    for _ in 0..3 {
        run(&comp, "poise_gesture_update 0 30");
        comp.tick_ms(10.0);
    }
    comp.tick_ms(120.0);
    run(&comp, "poise_gesture_end");
    assert_eq!(inspect(&comp)["active"], true);

    // A flick down closes it: the reverse swipe.
    run(&comp, "poise_gesture_begin swipe 4");
    for _ in 0..3 {
        run(&comp, "poise_gesture_update 0 30");
        comp.tick_ms(10.0);
    }
    run(&comp, "poise_gesture_end");
    assert_eq!(inspect(&comp)["active"], false);
}

#[test]
fn clients_get_no_configure_and_no_click_and_a_click_picks() {
    let comp = start(config());
    let (mut a, ida) = open(&comp, "a", 0xFF80_2020);
    let (mut b, idb) = open(&comp, "b", 0xFF20_8020);
    settle(&comp, &mut [&mut a, &mut b]);
    assert_eq!(inspect(&comp)["focused"].as_u64(), Some(idb));
    let configures = (a.state.configure_count, b.state.configure_count);
    a.clear_input_events();
    b.clear_input_events();

    // Opened by fingers, followed, released open, settled: no client is told anything.
    run(&comp, "poise_gesture_begin swipe 4");
    for _ in 0..4 {
        run(&comp, "poise_gesture_update 0 -60");
        comp.tick_ms(16.0);
        a.pump(Duration::from_millis(5));
        b.pump(Duration::from_millis(5));
    }
    run(&comp, "poise_gesture_end");
    settle(&comp, &mut [&mut a, &mut b]);
    a.pump(Duration::from_millis(30));
    b.pump(Duration::from_millis(30));
    assert_eq!(
        (a.state.configure_count, b.state.configure_count),
        configures,
        "the overview configured a client"
    );

    // Hover highlights the window under the pointer.
    let s = inspect(&comp);
    let (x, y) = center(drawn(&s, ida));
    run(&comp, &format!("poise_motion_abs {x} {y}"));
    assert_eq!(inspect(&comp)["hovered"].as_u64(), Some(ida));

    // A click on a tile picks it: focus, and the overview closes. The client gets no click.
    let reply: Value = serde_json::from_str(&comp.run_command(&format!("poise_click {x} {y}")))
        .expect("click json");
    assert_eq!(reply[0]["focused_window"].as_u64(), Some(ida), "{reply}");
    assert_eq!(reply[0]["mode"], "normal");
    a.pump(Duration::from_millis(30));
    assert!(
        !a.state
            .pointer_events
            .iter()
            .any(|e| matches!(e, RecordedPointerEvent::Button { .. })),
        "a client got a click in the overview: {:?}",
        a.state.pointer_events
    );
}

#[test]
fn keys_pick_and_escape_closes() {
    let comp = start(config());
    let (mut a, ida) = open(&comp, "a", 0xFF80_2020);
    let (mut b, idb) = open(&comp, "b", 0xFF20_8020);
    settle(&comp, &mut [&mut a, &mut b]);

    run(&comp, "poise_overview");
    let s = inspect(&comp);
    assert_eq!(s["active"], true);
    assert_eq!(progress(&s), 1.0);
    // Escape (evdev 1) closes with no change of focus.
    run(&comp, "poise_key 1 1");
    run(&comp, "poise_key 1 0");
    let s = inspect(&comp);
    assert_eq!(s["active"], false, "{s}");
    assert_eq!(s["focused"].as_u64(), Some(idb));

    // Right (106) steps to the first tile, Return (28) picks it.
    run(&comp, "poise_overview");
    let order = tiles(&inspect(&comp));
    assert_eq!(order.len(), 2);
    run(&comp, "poise_key 106 1");
    run(&comp, "poise_key 106 0");
    assert_eq!(inspect(&comp)["hovered"].as_u64(), Some(order[0]));
    run(&comp, "poise_key 28 1");
    run(&comp, "poise_key 28 0");
    let s = inspect(&comp);
    assert_eq!(s["active"], false);
    assert_eq!(s["focused"].as_u64(), Some(order[0]));
    assert!(order.contains(&ida));
}

#[test]
fn windows_that_open_and_close_in_the_overview_join_and_leave_the_grid() {
    let comp = start(config());
    let (mut a, ida) = open(&comp, "a", 0xFF80_2020);
    let (mut b, idb) = open(&comp, "b", 0xFF20_8020);
    settle(&comp, &mut [&mut a, &mut b]);
    run(&comp, "poise_overview");
    settle(&comp, &mut [&mut a, &mut b]);
    assert_eq!(tiles(&inspect(&comp)).len(), 2);

    let (mut c, idc) = open(&comp, "c", 0xFF20_2080);
    settle(&comp, &mut [&mut a, &mut b, &mut c]);
    let s = inspect(&comp);
    assert_eq!(s["active"], true, "a new window keeps the overview up");
    let mut t = tiles(&s);
    t.sort_unstable();
    let mut want = vec![ida, idb, idc];
    want.sort_unstable();
    assert_eq!(t, want);
    let rects = [drawn(&s, ida), drawn(&s, idb), drawn(&s, idc)];
    for i in 0..3 {
        for j in i + 1..3 {
            assert!(overlap(rects[i], rects[j]) < 1.0, "{s}");
        }
    }

    drop(b);
    comp.tick_ms(50.0);
    settle(&comp, &mut [&mut a, &mut c]);
    let s = inspect(&comp);
    assert_eq!(s["active"], true);
    let mut t = tiles(&s);
    t.sort_unstable();
    let mut want = vec![ida, idc];
    want.sort_unstable();
    assert_eq!(t, want, "{s}");
}

#[test]
fn a_bindgesture_binding_takes_the_swipe_first() {
    let mut cfg = config();
    let (kind, fingers, directions) = poise_input::parse_gesture_spec("swipe:4:up").unwrap();
    cfg.gesture_bindings.push(GestureBinding {
        kind,
        fingers,
        directions,
        exact: false,
        raw_command: "workspace 7".into(),
        action: InputAction::Wm(poise_wm::WmCommand::FocusWorkspace("7".into())),
    });
    let comp = start(cfg);
    let (mut a, _) = open(&comp, "a", 0xFF80_2020);
    settle(&comp, &mut [&mut a]);
    run(&comp, "poise_gesture swipe 4 0 -200");
    assert_eq!(inspect(&comp)["active"], false);
    let ws = comp.get_workspaces();
    assert!(
        ws.iter().any(|w| w.name == "7" && w.focused),
        "the binding fired: {ws:?}"
    );
}

#[test]
fn other_finger_counts_stay_the_clients() {
    let comp = start(config());
    let (mut a, _) = open(&comp, "a", 0xFF80_2020);
    settle(&comp, &mut [&mut a]);
    run(&comp, "poise_gesture swipe 3 0 -300");
    assert_eq!(inspect(&comp)["active"], false);
    let mut off = config();
    off.overview_swipe_fingers = 0;
    let comp = start(off);
    run(&comp, "poise_gesture swipe 4 0 -300");
    assert_eq!(inspect(&comp)["active"], false);
}

#[test]
fn the_win31_look_jumps_into_the_grid() {
    let mut cfg = config();
    cfg.appearance.look = LookKind::Win31;
    let comp = start(cfg);
    let (mut a, ida) = open(&comp, "a", 0xFF80_2020);
    let (mut b, idb) = open(&comp, "b", 0xFF20_8020);
    settle(&comp, &mut [&mut a, &mut b]);
    let before = inspect(&comp);
    run(&comp, "poise_overview");
    // No tick: 3.1 draws the grid at once.
    let s = inspect(&comp);
    let (ra, rb) = (drawn(&s, ida), drawn(&s, idb));
    assert!(area(ra) < area(drawn(&before, ida)), "{s}");
    assert!(overlap(ra, rb) < 1.0, "{s}");
}
