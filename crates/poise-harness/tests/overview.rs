//! The live overview, driven by touchpad swipes (docs/internals/ENGINE_AND_SHELL.md, "The overview and
//! swipes").
//!
//! The clock is the test's (`poise_tick`), so the fingers' speed is exact: updates sent without a
//! tick between them have no speed, and a tick between two updates sets it.

use std::time::Duration;

use poise_config::{GestureBinding, InputAction, LookKind, PoiseConfig};
use poise_harness::common::run;
use poise_harness::{HeadlessCompositor, RecordedPointerEvent, WaylandTestClient};
use poise_render::RgbaFrame;
use serde_json::Value;

const W: f64 = 1280.0;
const H: f64 = 720.0;

fn config() -> PoiseConfig {
    let mut config = PoiseConfig::default();
    config.layout.inner_gap = 0.0;
    config.layout.outer_gap = 0.0;
    // No border, so a drawn rect is the layout rect.
    config.appearance.border_width = 0.0;
    config.xwayland = poise_config::XwaylandMode::Disable;
    config
}

fn start(config: PoiseConfig) -> HeadlessCompositor {
    HeadlessCompositor::start_with_manual_clock(W as u32, H as u32, config)
}

fn inspect(comp: &HeadlessCompositor) -> Value {
    serde_json::from_str(&comp.inspect("overview")).expect("overview json")
}

/// Open a window that draws, and return it with its id.
fn open(comp: &HeadlessCompositor, name: &str, argb: u32) -> (WaylandTestClient, u64) {
    let mut client = WaylandTestClient::connect(&comp.wayland_socket);
    client.open_toplevel(name, name);
    client.commit_solid_shm_buffer(argb);
    client.pump(Duration::from_millis(30));
    comp.tick_ms(400.0);
    let id = inspect(comp)["focused"]
        .as_u64()
        .expect("the new window has the focus");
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

/// Evdev codes.
const ESCAPE: u32 = 1;
const TWO: u32 = 3;
const BACKSPACE: u32 = 14;
const TAB: u32 = 15;
const RETURN: u32 = 28;
const SHIFT: u32 = 42;
const UP: u32 = 103;
const LEFT: u32 = 105;
const RIGHT: u32 = 106;
const DOWN: u32 = 108;
const SUPER: u32 = 125;

fn key(comp: &HeadlessCompositor, code: u32, down: bool) {
    run(comp, &format!("poise_key {code} {}", u8::from(down)));
}

fn press(comp: &HeadlessCompositor, code: u32) {
    key(comp, code, true);
    key(comp, code, false);
}

fn active(comp: &HeadlessCompositor) -> bool {
    inspect(comp)["active"] == true
}

/// Where the picture of each workspace is.
fn pictures(state: &Value) -> Vec<(String, [f64; 4])> {
    let all = state["pictures"].as_array().expect("pictures");
    let of = |p: &Value| {
        let r = [0, 1, 2, 3].map(|i| p["rect"][i].as_f64().unwrap());
        (p["workspace"].as_str().unwrap().to_string(), r)
    };
    all.iter().map(of).collect()
}

fn inside(inner: [f64; 4], outer: [f64; 4]) -> bool {
    inner[0] >= outer[0] - 0.5
        && inner[1] >= outer[1] - 0.5
        && inner[0] + inner[2] <= outer[0] + outer[2] + 0.5
        && inner[1] + inner[3] <= outer[1] + outer[3] + 0.5
}

/// [`config`] with these lines of a sway config.
pub fn bound(lines: &str) -> PoiseConfig {
    let parsed = poise_config::sway::parse_sway_config(&format!("set $mod Mod4\n{lines}"));
    let mut config = config();
    assert!(
        parsed.parse_warnings.is_empty(),
        "{:?}",
        parsed.parse_warnings
    );
    config.custom_keybindings = parsed.custom_keybindings;
    config.gesture_bindings = parsed.gesture_bindings;
    config.swipe_follows = parsed.swipe_follows;
    config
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

    // The direction is not known at the begin: nothing opens yet.
    run(&comp, "poise_gesture_begin swipe 4");
    assert_eq!(inspect(&comp)["active"], false);

    // 75 px up of the 300 that open it: vertical, so the overview, a quarter open.
    run(&comp, "poise_gesture_update 0 -75");
    let quarter = inspect(&comp);
    assert_eq!(quarter["active"], true, "{quarter}");
    assert_eq!(quarter["held"], true);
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

    // The window under the pointer is marked.
    let s = inspect(&comp);
    let (x, y) = center(drawn(&s, ida));
    run(&comp, &format!("poise_motion_abs {x} {y}"));
    assert_eq!(inspect(&comp)["marked"].as_u64(), Some(ida));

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

    // What has the focus is marked. Left goes to the window beside it, Return picks it.
    run(&comp, "poise_overview");
    let s = inspect(&comp);
    assert_eq!(tiles(&s), [ida, idb]);
    assert_eq!(s["marked"].as_u64(), Some(idb));
    press(&comp, LEFT);
    assert_eq!(inspect(&comp)["marked"].as_u64(), Some(ida));
    press(&comp, RETURN);
    let s = inspect(&comp);
    assert_eq!(s["active"], false);
    assert_eq!(s["focused"].as_u64(), Some(ida));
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
    run(&comp, "poise_gesture swipe 5 0 -300");
    assert_eq!(inspect(&comp)["active"], false);
    let mut off = config();
    off.overview_swipe_fingers.clear();
    let comp = start(off);
    for fingers in [3, 4] {
        run(&comp, &format!("poise_gesture swipe {fingers} 0 -300"));
        assert_eq!(inspect(&comp)["active"], false, "{fingers}");
    }
}

#[test]
fn the_retro_look_jumps_into_the_grid() {
    let mut cfg = config();
    cfg.appearance.look = LookKind::Retro;
    let comp = start(cfg);
    let (mut a, ida) = open(&comp, "a", 0xFF80_2020);
    let (mut b, idb) = open(&comp, "b", 0xFF20_8020);
    settle(&comp, &mut [&mut a, &mut b]);
    let before = inspect(&comp);
    run(&comp, "poise_overview");
    // No tick: the retro look draws the grid at once.
    let s = inspect(&comp);
    let (ra, rb) = (drawn(&s, ida), drawn(&s, idb));
    assert!(area(ra) < area(drawn(&before, ida)), "{s}");
    assert!(overlap(ra, rb) < 1.0, "{s}");
}

fn workspace(state: &Value) -> String {
    state["workspace"].as_str().unwrap_or_default().to_string()
}

/// Window `a` on workspace 1, `b` on workspace 2, and workspace 1 shown.
fn two_workspaces() -> (
    HeadlessCompositor,
    WaylandTestClient,
    u64,
    WaylandTestClient,
    u64,
) {
    let comp = start(config());
    let (mut a, ida) = open(&comp, "a", 0xFF80_2020);
    run(&comp, "workspace 2");
    let (mut b, idb) = open(&comp, "b", 0xFF20_8020);
    run(&comp, "workspace 1");
    settle(&comp, &mut [&mut a, &mut b]);
    assert_eq!(workspace(&inspect(&comp)), "1");
    (comp, a, ida, b, idb)
}

#[test]
fn a_horizontal_swipe_moves_the_workspaces_with_the_fingers() {
    let (comp, mut a, ida, mut b, idb) = two_workspaces();
    run(&comp, "poise_gesture_begin swipe 4");
    // Under 12 px the direction is not known yet: nothing moves.
    run(&comp, "poise_gesture_update -6 0");
    assert!(inspect(&comp)["swipe"].is_null());
    run(&comp, "poise_gesture_update -300 0");
    let s = inspect(&comp);
    assert_eq!(s["active"], false, "horizontal is no overview: {s}");
    assert_eq!(s["swipe"]["held"], true, "{s}");
    let shift = s["swipe"]["shift"].as_f64().unwrap();
    assert!((shift + 306.0).abs() < 0.5, "{s}");
    // Live, side by side: the shown one moved left, the next one came in from the right.
    let (ra, rb) = (drawn(&s, ida), drawn(&s, idb));
    assert!((ra[0] + 306.0).abs() < 1.0, "{s}");
    assert!((rb[0] - (W - 306.0)).abs() < 1.0, "{s}");

    // Held still, then let go short of half: it stays, and goes back.
    comp.tick_ms(120.0);
    run(&comp, "poise_gesture_end");
    settle(&comp, &mut [&mut a, &mut b]);
    let s = inspect(&comp);
    assert_eq!(workspace(&s), "1", "{s}");
    assert!(s["swipe"].is_null(), "the swipe ends once at rest: {s}");
    assert!(drawn(&s, ida)[0].abs() < 1.0, "{s}");

    // A flick, a third of the way: switches.
    run(&comp, "poise_gesture_begin swipe 4");
    for _ in 0..3 {
        run(&comp, "poise_gesture_update -140 0");
        comp.tick_ms(10.0);
    }
    run(&comp, "poise_gesture_end");
    assert_eq!(workspace(&inspect(&comp)), "2");
    settle(&comp, &mut [&mut a, &mut b]);
    let s = inspect(&comp);
    assert!(s["swipe"].is_null(), "{s}");
    assert!(drawn(&s, idb)[0].abs() < 1.0, "{s}");
}

#[test]
fn past_the_last_workspace_the_fingers_pull_a_rubber_band() {
    let (comp, mut a, _, mut b, idb) = two_workspaces();
    run(&comp, "workspace 2");
    settle(&comp, &mut [&mut a, &mut b]);
    run(&comp, "poise_gesture_begin swipe 4");
    run(&comp, "poise_gesture_update -400 0");
    let s = inspect(&comp);
    let shift = s["swipe"]["shift"].as_f64().unwrap();
    assert!(shift < 0.0 && shift > -400.0 * 0.55, "{s}");
    assert!((drawn(&s, idb)[0] - shift).abs() < 1.0, "{s}");
    // Flicked: there is nothing to go to; it springs back.
    for _ in 0..3 {
        run(&comp, "poise_gesture_update -100 0");
        comp.tick_ms(10.0);
    }
    run(&comp, "poise_gesture_end");
    settle(&comp, &mut [&mut a, &mut b]);
    let s = inspect(&comp);
    assert_eq!(workspace(&s), "2");
    assert!(drawn(&s, idb)[0].abs() < 1.0, "{s}");
}

/// A window that is not where one expects is often on another engine than one thinks.
#[test]
fn the_debug_dump_names_the_engine_of_each_workspace() {
    let comp = start(config());
    let engine = |comp: &HeadlessCompositor| {
        let dump: Value = serde_json::from_str(&comp.inspect("dump")).expect("debug dump json");
        dump["workspaces"][0]["layout_engine"].clone()
    };
    assert_eq!(engine(&comp), "manual-tree");
    run(&comp, "poise_engine scrolling");
    assert_eq!(engine(&comp), "scrolling");
}

#[test]
fn a_three_finger_swipe_scrolls_a_strip_with_the_fingers() {
    let comp = start(config());
    run(&comp, "poise_engine scrolling");
    let (mut a, ida) = open(&comp, "a", 0xFF80_2020);
    let (mut b, idb) = open(&comp, "b", 0xFF20_8020);
    let (mut c, _) = open(&comp, "c", 0xFF20_2080);
    settle(&comp, &mut [&mut a, &mut b, &mut c]);
    let at_rest = inspect(&comp);
    let a0 = drawn(&at_rest, ida)[0];
    assert!(a0 < 0.0, "the strip is scrolled to its end: {at_rest}");

    // Right by 100: the strip follows 1:1.
    run(&comp, "poise_gesture_begin swipe 3");
    run(&comp, "poise_gesture_update 100 0");
    let s = inspect(&comp);
    assert!((drawn(&s, ida)[0] - (a0 + 100.0)).abs() < 1.0, "{s}");
    // Slow release: back to the nearest column.
    comp.tick_ms(120.0);
    run(&comp, "poise_gesture_end");
    settle(&comp, &mut [&mut a, &mut b, &mut c]);
    let s = inspect(&comp);
    assert!((drawn(&s, ida)[0] - a0).abs() < 1.0, "{s}");

    // A flick to the right goes further than the fingers did: to the start of the strip.
    run(&comp, "poise_gesture_begin swipe 3");
    for _ in 0..3 {
        run(&comp, "poise_gesture_update 60 0");
        comp.tick_ms(10.0);
    }
    run(&comp, "poise_gesture_end");
    settle(&comp, &mut [&mut a, &mut b, &mut c]);
    let s = inspect(&comp);
    assert!(drawn(&s, ida)[0].abs() < 1.0, "{s}");

    // Past the start, a rubber band.
    run(&comp, "poise_gesture_begin swipe 3");
    run(&comp, "poise_gesture_update 400 0");
    let s = inspect(&comp);
    let x = drawn(&s, ida)[0];
    assert!(x > 0.0 && x < 400.0 * 0.55, "{s}");
    run(&comp, "poise_gesture_end");
    settle(&comp, &mut [&mut a, &mut b, &mut c]);
    assert!(drawn(&inspect(&comp), ida)[0].abs() < 1.0);

    // Up with the same fingers: the overview, here as on every workspace.
    run(&comp, "poise_gesture swipe 3 0 -300");
    assert_eq!(inspect(&comp)["active"], true);
    let _ = idb;
}

/// The config says what follows three fingers, and a command of sway's on the other direction of
/// the same fingers still runs.
#[test]
fn the_config_says_what_follows_the_fingers() {
    let comp = start(bound(
        "bindgesture swipe:3:horizontal poise_follow strip workspace\n\
         bindgesture swipe:3:up workspace 7",
    ));
    let (mut a, ida) = open(&comp, "a", 0xFF80_2020);
    run(&comp, "workspace 2");
    let (mut b, _) = open(&comp, "b", 0xFF20_8020);
    run(&comp, "workspace 1");
    settle(&comp, &mut [&mut a, &mut b]);

    // No strip here: the workspaces follow, 1:1 from the first pixel.
    run(&comp, "poise_gesture_begin swipe 3");
    run(&comp, "poise_gesture_update -300 0");
    let s = inspect(&comp);
    assert_eq!(s["swipe"]["shift"].as_f64(), Some(-300.0), "{s}");
    assert!((drawn(&s, ida)[0] + 300.0).abs() < 1.0, "{s}");
    // However far up they go after that, the command does not run too.
    run(&comp, "poise_gesture_update 0 -200");
    comp.tick_ms(120.0);
    run(&comp, "poise_gesture_end");
    settle(&comp, &mut [&mut a, &mut b]);
    assert_eq!(workspace(&inspect(&comp)), "1");

    // Up: nothing follows, and the command runs once at the end.
    run(&comp, "poise_gesture_begin swipe 3");
    run(&comp, "poise_gesture_update 0 -20");
    run(&comp, "poise_gesture_update 0 -20");
    let s = inspect(&comp);
    assert!(s["swipe"].is_null() && s["active"] == false, "{s}");
    assert_eq!(workspace(&s), "1");
    run(&comp, "poise_gesture_end");
    assert_eq!(workspace(&inspect(&comp)), "7");

    // On a strip, the first choice: the strip.
    run(&comp, "workspace 1");
    run(&comp, "poise_engine scrolling");
    settle(&comp, &mut [&mut a, &mut b]);
    run(&comp, "poise_gesture_begin swipe 3");
    run(&comp, "poise_gesture_update 100 0");
    let s = inspect(&comp);
    assert!(s["swipe"].is_null(), "{s}");
    assert!(drawn(&s, ida)[0] > 0.0, "{s}");
    run(&comp, "poise_gesture_end");
}

/// Swipes the shell has no use for reach the client under the pointer, whole: the engine held the
/// begin and the first updates while the shell waited for the direction, and replays them.
#[test]
fn a_swipe_the_shell_lets_go_reaches_the_client_whole() {
    use poise_harness::input_client::InputTestClient;

    let comp = start(bound("unbindgesture swipe:3:vertical"));
    run(&comp, "poise_engine scrolling");
    let mut app = InputTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("app");
    app.bind_pointer();
    app.bind_swipe_gestures();
    comp.tick_ms(400.0);
    run(&comp, "poise_motion_abs 300 300");
    assert!(app.wait_until(|s| s.pointer_inside));

    // Vertical with three fingers, which the config gives to the app.
    run(&comp, "poise_gesture_begin swipe 3");
    run(&comp, "poise_gesture_update 0 -5");
    run(&comp, "poise_gesture_update 0 -5");
    app.pump_for(Duration::from_millis(30));
    assert!(
        app.state.swipe_begins.is_empty(),
        "held back while the direction is open"
    );
    run(&comp, "poise_gesture_update 0 -40");
    run(&comp, "poise_gesture_update 0 -20");
    run(&comp, "poise_gesture_end");
    assert!(app.wait_until(|s| s.swipe_ends.len() == 1));
    assert_eq!(app.state.swipe_begins, [3]);
    let dy: f64 = app.state.swipe_updates.iter().map(|u| u.1).sum();
    assert!((dy + 70.0).abs() < 0.01, "{:?}", app.state.swipe_updates);
    assert_eq!(app.state.swipe_updates.len(), 4, "every update, in order");
    assert_eq!(app.state.swipe_ends, [false]);

    // Horizontal with four fingers while the overview is up: the overview has no use for it.
    run(&comp, "poise_overview");
    run(&comp, "poise_gesture swipe 4 -200 0");
    assert!(app.wait_until(|s| s.swipe_ends.len() == 2));
    assert_eq!(app.state.swipe_begins, [3, 4]);
    assert_eq!(inspect(&comp)["active"], true, "the overview stays up");

    // Vertical with four fingers is the overview's: the client gets none of it.
    run(&comp, "poise_gesture swipe 4 0 300");
    assert_eq!(inspect(&comp)["active"], false, "a swipe down closed it");
    app.pump_for(Duration::from_millis(50));
    assert_eq!(app.state.swipe_begins, [3, 4]);

    // A three-finger tap too short to show a direction is the client's as well.
    run(&comp, "poise_gesture swipe 3 2 1");
    assert!(app.wait_until(|s| s.swipe_ends.len() == 3));
    assert_eq!(app.state.swipe_begins, [3, 4, 3]);
}

const KEYS: &str = "bindsym $mod+1 workspace number 1\n\
    bindsym $mod+2 workspace number 2\n\
    bindsym $mod+Shift+2 move container to workspace number 2\n\
    bindsym $mod+n workspace number 3\n\
    bindsym $mod+Tab nop\n\
    bindsym --tap Super_L poise_overview\n";

#[test]
fn every_workspace_is_a_picture_with_its_key_and_name() {
    let comp = start(bound(KEYS));
    let (mut a, ida) = open(&comp, "a", 0xFF80_2020);
    let (mut b, idb) = open(&comp, "b", 0xFF20_8020);
    run(&comp, "workspace number 2");
    let (mut c, idc) = open(&comp, "c", 0xFF20_2080);
    // The third one has nothing on it.
    run(&comp, "workspace number 3");
    run(&comp, "poise_workspace_title 2 Taxes 2026");
    settle(&comp, &mut [&mut a, &mut b, &mut c]);
    run(&comp, "poise_overview open");
    settle(&comp, &mut [&mut a, &mut b, &mut c]);

    let s = inspect(&comp);
    let pictures = pictures(&s);
    let names: Vec<&str> = pictures.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["1", "2", "3"]);
    for (i, (_, at)) in pictures.iter().enumerate() {
        assert!(inside(*at, [0.0, 0.0, W, H]), "{s}");
        assert!((at[2] / at[3] - W / H).abs() < 0.01, "not stretched: {s}");
        for (_, other) in &pictures[i + 1..] {
            assert_eq!(overlap(*at, *other), 0.0, "{s}");
        }
    }
    // Every window is in the picture of its workspace, as large as the picture makes it.
    for (id, n) in [(ida, 0), (idb, 0), (idc, 1)] {
        assert!(inside(drawn(&s, id), pictures[n].1), "{s}");
    }
    let half = drawn(&s, ida)[2] / pictures[0].1[2];
    assert!((half - 0.5).abs() < 0.01, "{s}");
    assert_eq!(
        s["labels"],
        serde_json::json!([
            ["1", "", "2 windows"],
            ["2", "Taxes 2026", "1 window"],
            ["N", "3", ""]
        ])
    );

    // The key is not said again at the end of a title.
    run(&comp, "poise_workspace_title 3 Notes n");
    comp.tick_ms(16.0);
    assert_eq!(inspect(&comp)["labels"][2][1], "Notes");

    // Without a title it has its own name again.
    run(&comp, "poise_workspace_title 2");
    comp.tick_ms(16.0);
    assert_eq!(inspect(&comp)["labels"][1][1], "");
}

#[test]
fn arrows_go_from_picture_to_picture_and_return_goes_there() {
    let (comp, mut a, ida, mut b, idb) = two_workspaces();
    run(&comp, "poise_overview open");
    settle(&comp, &mut [&mut a, &mut b]);
    let s = inspect(&comp);
    assert_eq!(s["marked"].as_u64(), Some(ida));
    // Two pictures of 16:9 fit best side by side on a screen of that shape.
    let at = pictures(&s);
    let (go, back, nowhere) = if at[1].1[0] > at[0].1[0] + 1.0 {
        (RIGHT, LEFT, UP)
    } else {
        (DOWN, UP, LEFT)
    };
    for (code, marked) in [
        (nowhere, ida),
        (go, idb),
        (go, idb),
        (back, ida),
        (TAB, idb),
    ] {
        press(&comp, code);
        assert_eq!(inspect(&comp)["marked"].as_u64(), Some(marked), "{code}");
    }
    // Escape stays where the user was.
    press(&comp, ESCAPE);
    assert_eq!(workspace(&inspect(&comp)), "1");

    run(&comp, "poise_overview open");
    press(&comp, go);
    press(&comp, RETURN);
    settle(&comp, &mut [&mut a, &mut b]);
    let s = inspect(&comp);
    assert_eq!((active(&comp), workspace(&s).as_str()), (false, "2"));
    assert_eq!(s["focused"].as_u64(), Some(idb));
    assert!((area(drawn(&s, idb)) - W * H).abs() < 1.0, "{s}");
}

#[test]
fn a_click_on_an_empty_workspace_goes_there() {
    let comp = start(config());
    let (mut a, _) = open(&comp, "a", 0xFF80_2020);
    run(&comp, "workspace 2");
    run(&comp, "poise_overview open");
    settle(&comp, &mut [&mut a]);
    // Workspace 2 is the empty one, and it is shown: a click there only closes.
    let at = pictures(&inspect(&comp));
    let (x, y) = center(at[1].1);
    comp.run_command(&format!("poise_click {x} {y}"));
    let s = inspect(&comp);
    assert_eq!((active(&comp), workspace(&s).as_str()), (false, "2"));
}

/// Click the empty last place, and return what is drawn a little later, on the way there.
fn pick_the_new_place(comp: &HeadlessCompositor) -> Value {
    let at = &inspect(comp)["new_places"][0]["rect"];
    let (x, y) = center([0, 1, 2, 3].map(|i| at[i].as_f64().unwrap()));
    comp.run_command(&format!("poise_click {x} {y}"));
    comp.tick_ms(16.0);
    comp.tick_ms(60.0);
    inspect(comp)
}

/// The new workspace gets the lowest free number, 2, which is before 3 in the order. The user
/// picked the last place, so what is before that goes out to the left or up, 3 too.
#[test]
fn it_goes_nearer_to_the_empty_place_also_when_the_new_number_is_in_the_middle() {
    let comp = start(config());
    let (mut a, ida) = open(&comp, "a", 0xFF80_2020);
    run(&comp, "workspace 3");
    let (mut b, idb) = open(&comp, "b", 0xFF20_8020);
    run(&comp, "workspace 1");
    settle(&comp, &mut [&mut a, &mut b]);
    run(&comp, "poise_overview open");
    settle(&comp, &mut [&mut a, &mut b]);
    let open = inspect(&comp);
    let place = &open["new_places"][0]["rect"];
    let place = center([0, 1, 2, 3].map(|i| place[i].as_f64().unwrap()));

    let s = pick_the_new_place(&comp);
    assert_eq!((active(&comp), workspace(&s).as_str()), (false, "2"));
    for id in [ida, idb] {
        let (from, to) = (center(drawn(&open, id)), center(drawn(&s, id)));
        for (from, to, place) in [(from.0, to.0, place.0), (from.1, to.1, place.1)] {
            // Farther from the place than it was, on the same side of it.
            let side = from - place;
            if side.abs() > 1.0 {
                assert!((to - from) * side > 0.0, "{id}: {from} to {to}, {place}");
            }
        }
    }

    // Open again, it is still in the place that was picked: it is the empty one.
    settle(&comp, &mut [&mut a, &mut b]);
    run(&comp, "poise_overview open");
    settle(&comp, &mut [&mut a, &mut b]);
    let names: Vec<_> = pictures(&inspect(&comp)).into_iter().map(|p| p.0).collect();
    assert_eq!(names, ["1", "3", "2"]);
}

/// Workspaces 1 and 3 with a window each, and the user on `from`, with the overview open.
fn one_and_three_seen_from(from: &str) -> (HeadlessCompositor, [WaylandTestClient; 2], [u64; 2]) {
    let comp = start(bound(KEYS));
    let (mut a, ida) = open(&comp, "a", 0xFF80_2020);
    run(&comp, "workspace 3");
    let (mut b, idb) = open(&comp, "b", 0xFF20_8020);
    run(&comp, &format!("workspace {from}"));
    settle(&comp, &mut [&mut a, &mut b]);
    run(&comp, "poise_overview open");
    settle(&comp, &mut [&mut a, &mut b]);
    (comp, [a, b], [ida, idb])
}

/// There is one empty place, the last, and everything is in the same place whether the user comes
/// from an empty workspace, also one with a number in the middle, or from one with a window.
#[test]
fn the_grid_is_the_same_from_an_empty_workspace() {
    let (comp, _clients, ids) = one_and_three_seen_from("1");
    let full = inspect(&comp);
    let (comp, _clients, same_ids) = one_and_three_seen_from("2");
    let empty = inspect(&comp);
    for (a, b) in ids.into_iter().zip(same_ids) {
        assert_eq!(drawn(&full, a), drawn(&empty, b), "{full}\n{empty}");
    }
    assert_eq!(full["new_places"], empty["new_places"]);
    let all = pictures(&empty);
    let names: Vec<_> = all.iter().map(|p| p.0.as_str()).collect();
    assert_eq!(names, ["1", "3", "2"]);
    let place = &empty["new_places"][0]["rect"];
    assert_eq!(
        all[2].1,
        [0, 1, 2, 3].map(|i| place[i].as_f64().unwrap()),
        "the empty workspace is the empty place"
    );

    // A click there only closes: the user is there.
    let s = pick_the_new_place(&comp);
    assert_eq!((active(&comp), workspace(&s).as_str()), (false, "2"));
}

/// An empty workspace that a window comes to goes to its place in the order, with a new empty
/// place after it. Without windows again it is the empty place.
#[test]
fn an_empty_workspace_gets_its_place_with_its_first_window() {
    let (comp, [mut a, mut b], _) = one_and_three_seen_from("2");
    let names = |s: &Value| -> Vec<_> { pictures(s).into_iter().map(|p| p.0).collect() };
    let (mut c, _) = open(&comp, "c", 0xFF20_2080);
    settle(&comp, &mut [&mut a, &mut b, &mut c]);
    let s = inspect(&comp);
    assert_eq!(names(&s), ["1", "2", "3"], "{s}");
    assert_eq!(s["new_places"][0]["name"], "4", "{s}");
    drop(c);
    comp.tick_ms(50.0);
    settle(&comp, &mut [&mut a, &mut b]);
    let s = inspect(&comp);
    assert_eq!(names(&s), ["1", "3", "2"], "{s}");
    assert_eq!(s["new_places"].as_array().unwrap().len(), 1, "{s}");
}

/// The empty workspace that the user leaves is gone at once, and the new one that a key goes to
/// takes its place. The others do not move up on the way.
#[test]
fn the_places_stay_when_an_empty_workspace_is_left_for_a_new_one() {
    let comp = start(bound(KEYS));
    let (mut a, ida) = open(&comp, "a", 0xFF80_2020);
    run(&comp, "workspace 4");
    let (mut b, idb) = open(&comp, "b", 0xFF20_8020);
    run(&comp, "workspace 3");
    settle(&comp, &mut [&mut a, &mut b]);
    run(&comp, "poise_overview open");
    settle(&comp, &mut [&mut a, &mut b]);
    let open = inspect(&comp);
    let place = &open["new_places"][0]["rect"];
    let place = center([0, 1, 2, 3].map(|i| place[i].as_f64().unwrap()));

    key(&comp, SUPER, true);
    press(&comp, TWO);
    key(&comp, SUPER, false);
    comp.tick_ms(16.0);
    comp.tick_ms(60.0);
    let s = inspect(&comp);
    assert_eq!((active(&comp), workspace(&s).as_str()), (false, "2"));
    for id in [ida, idb] {
        let (from, to) = (center(drawn(&open, id)), center(drawn(&s, id)));
        for (from, to, place) in [(from.0, to.0, place.0), (from.1, to.1, place.1)] {
            let side = from - place;
            if side.abs() > 1.0 {
                assert!((to - from) * side > 0.0, "{id}: {from} to {to}, {place}");
            }
        }
    }
}

#[test]
fn the_users_own_keys_work_in_it() {
    let comp = start(bound(KEYS));
    let (mut a, ida) = open(&comp, "a", 0xFF80_2020);
    let (mut b, idb) = open(&comp, "b", 0xFF20_8020);
    run(&comp, "workspace number 2");
    let (mut c, _) = open(&comp, "c", 0xFF20_2080);
    run(&comp, "workspace number 1");
    settle(&comp, &mut [&mut a, &mut b, &mut c]);
    run(&comp, "poise_overview open");
    settle(&comp, &mut [&mut a, &mut b, &mut c]);
    assert_eq!(inspect(&comp)["marked"].as_u64(), Some(idb));

    // Super+Shift+2 moves the marked window, not the one with the focus, and the overview stays.
    press(&comp, LEFT);
    assert_eq!(inspect(&comp)["marked"].as_u64(), Some(ida));
    key(&comp, SUPER, true);
    key(&comp, SHIFT, true);
    press(&comp, TWO);
    key(&comp, SHIFT, false);
    key(&comp, SUPER, false);
    settle(&comp, &mut [&mut a, &mut b, &mut c]);
    let s = inspect(&comp);
    assert_eq!((active(&comp), workspace(&s).as_str()), (true, "1"), "{s}");
    assert_eq!(s["focused"].as_u64(), Some(idb));
    let at = pictures(&s);
    assert!(inside(drawn(&s, ida), at[1].1), "{s}");
    assert!(inside(drawn(&s, idb), at[0].1), "{s}");

    // Super+2 goes there.
    key(&comp, SUPER, true);
    press(&comp, TWO);
    key(&comp, SUPER, false);
    let s = inspect(&comp);
    assert_eq!((active(&comp), workspace(&s).as_str()), (false, "2"), "{s}");
}

/// `next` is the one after the marked window's workspace, not after the one in front.
#[test]
fn next_counts_from_the_marked_window() {
    let comp = start(bound(
        "bindsym $mod+t move container to workspace next_on_output",
    ));
    let (mut a, ida) = open(&comp, "a", 0xFF80_2020);
    run(&comp, "workspace number 2");
    let (mut b, idb) = open(&comp, "b", 0xFF20_8020);
    run(&comp, "workspace number 3");
    let (mut c, _) = open(&comp, "c", 0xFF20_2080);
    run(&comp, "workspace number 1");
    settle(&comp, &mut [&mut a, &mut b, &mut c]);
    run(&comp, "poise_overview open");
    settle(&comp, &mut [&mut a, &mut b, &mut c]);
    press(&comp, RIGHT);
    assert_eq!(inspect(&comp)["marked"].as_u64(), Some(idb));
    key(&comp, SUPER, true);
    type_in(&comp, "t");
    key(&comp, SUPER, false);
    settle(&comp, &mut [&mut a, &mut b, &mut c]);
    let s = inspect(&comp);
    let names: Vec<_> = pictures(&s).into_iter().map(|p| p.0).collect();
    assert_eq!(names, ["1", "3"], "{s}");
    let three = pictures(&s)[1].1;
    assert!(inside(drawn(&s, idb), three) && !inside(drawn(&s, ida), three));
}

/// Type lower-case letters and spaces.
fn type_in(comp: &HeadlessCompositor, text: &str) {
    const ROWS: [(u32, &str); 3] = [(16, "qwertyuiop"), (30, "asdfghjkl"), (44, "zxcvbnm")];
    for c in text.chars() {
        let on = |(first, row): &(u32, &str)| row.find(c).map(|i| first + i as u32);
        press(comp, ROWS.iter().find_map(on).unwrap_or(57));
    }
}

fn typed(comp: &HeadlessCompositor) -> String {
    inspect(comp)["typed"].as_str().expect("open").to_string()
}

#[test]
fn typing_finds_windows_and_escape_empties_the_field_first() {
    let comp = start(config());
    let (mut a, ida) = open(&comp, "letter", 0xFF80_2020);
    let (mut b, idb) = open(&comp, "log", 0xFF20_8020);
    run(&comp, "workspace 2");
    let (mut c, idc) = open(&comp, "browser log", 0xFF20_8020);
    run(&comp, "workspace 1");
    settle(&comp, &mut [&mut a, &mut b, &mut c]);
    run(&comp, "poise_overview open");
    settle(&comp, &mut [&mut a, &mut b, &mut c]);
    let configures = |c: &[&WaylandTestClient]| -> Vec<_> {
        c.iter().map(|c| c.state.configure_count).collect()
    };
    let told = configures(&[&a, &b, &c]);
    assert_eq!(inspect(&comp)["marked"].as_u64(), Some(idb));

    // A space alone is no search.
    type_in(&comp, " l");
    assert_eq!(typed(&comp), "l");
    settle(&comp, &mut [&mut a, &mut b, &mut c]);
    assert_eq!(tiles(&inspect(&comp)), [ida, idb, idc]);
    assert_eq!(inspect(&comp)["marked"].as_u64(), Some(idb), "it stays");
    type_in(&comp, "og");
    settle(&comp, &mut [&mut a, &mut b, &mut c]);
    assert_eq!(tiles(&inspect(&comp)), [idb, idc], "and no empty place");
    // Every word has to be there, in any order. The mark goes to what is found.
    type_in(&comp, " bro");
    settle(&comp, &mut [&mut a, &mut b, &mut c]);
    let s = inspect(&comp);
    assert_eq!(tiles(&s), [idc]);
    assert_eq!(s["marked"].as_u64(), Some(idc));
    press(&comp, LEFT);
    assert_eq!(inspect(&comp)["marked"].as_u64(), Some(idc), "only that");

    // Nothing is found: Return waits for another word.
    type_in(&comp, "x");
    settle(&comp, &mut [&mut a, &mut b, &mut c]);
    assert_eq!(inspect(&comp)["marked"].as_u64(), None);
    press(&comp, RETURN);
    assert!(active(&comp));
    press(&comp, BACKSPACE);
    assert_eq!(typed(&comp), "log bro");

    press(&comp, ESCAPE);
    assert!(active(&comp), "the first one empties the field");
    assert_eq!(typed(&comp), "");
    settle(&comp, &mut [&mut a, &mut b, &mut c]);
    assert!(tiles(&inspect(&comp)).contains(&ida));
    press(&comp, ESCAPE);
    assert!(!active(&comp));
    assert_eq!(inspect(&comp)["focused"].as_u64(), Some(idb));
    assert_eq!(configures(&[&a, &b, &c]), told, "no program was told");

    // It starts empty the next time, and Return goes to what was found.
    run(&comp, "poise_overview open");
    assert_eq!(typed(&comp), "");
    type_in(&comp, "browser");
    settle(&comp, &mut [&mut a, &mut b, &mut c]);
    press(&comp, RETURN);
    assert!(!active(&comp));
    assert_eq!(inspect(&comp)["focused"].as_u64(), Some(idc));
}

/// The title of a tab in the back is marked, inside the picture, and Return brings it to the front.
#[test]
fn typing_finds_a_window_behind_a_tab() {
    let comp = start(config());
    let (mut a, ida) = open(&comp, "apple", 0xFF80_2020);
    run(&comp, "layout tabbed");
    let (mut b, idb) = open(&comp, "berry", 0xFF20_8020);
    settle(&comp, &mut [&mut a, &mut b]);
    run(&comp, "poise_overview open");
    settle(&comp, &mut [&mut a, &mut b]);
    assert!(!tiles(&inspect(&comp)).contains(&ida));
    type_in(&comp, "apple");
    settle(&comp, &mut [&mut a, &mut b]);
    let s = inspect(&comp);
    assert_eq!(tiles(&s), [ida]);
    assert_eq!(s["marked"].as_u64(), Some(ida));
    assert_eq!(s["focused"].as_u64(), Some(idb));
    press(&comp, RETURN);
    assert_eq!(inspect(&comp)["focused"].as_u64(), Some(ida));
}

/// With Super held a letter is the user's binding, also while there is something in the field.
#[test]
fn bindings_work_while_something_is_typed() {
    let comp = start(bound(
        "bindsym $mod+1 workspace number 1\nbindsym $mod+t move container to workspace number 5\nbindsym $mod+2 workspace number 2",
    ));
    let (mut a, _) = open(&comp, "apple", 0xFF80_2020);
    let (mut b, _) = open(&comp, "berry", 0xFF20_8020);
    settle(&comp, &mut [&mut a, &mut b]);
    run(&comp, "poise_overview open");
    type_in(&comp, "apple");
    settle(&comp, &mut [&mut a, &mut b]);
    key(&comp, SUPER, true);
    type_in(&comp, "t");
    key(&comp, SUPER, false);
    settle(&comp, &mut [&mut a, &mut b]);
    assert_eq!(typed(&comp), "apple");
    assert!(active(&comp));
    let names: Vec<_> = pictures(&inspect(&comp)).into_iter().map(|p| p.0).collect();
    assert_eq!(names, ["1", "5"], "the found one went, not the focused one");
    key(&comp, SUPER, true);
    press(&comp, TWO);
    key(&comp, SUPER, false);
    assert!(!active(&comp));
    assert_eq!(workspace(&inspect(&comp)), "2");
}

#[test]
fn a_short_tap_on_super_opens_it_and_a_second_one_closes_it() {
    let comp = start(bound(KEYS));
    let (mut a, _) = open(&comp, "a", 0xFF80_2020);
    settle(&comp, &mut [&mut a]);
    let tap = |ms: f32| {
        key(&comp, SUPER, true);
        comp.tick_ms(ms);
        key(&comp, SUPER, false);
    };
    tap(100.0);
    assert!(active(&comp), "a short tap opens it");
    tap(100.0);
    assert!(!active(&comp), "a second one closes it");
    // Held for a second, as for a sheet of all keys.
    tap(1000.0);
    assert!(!active(&comp), "a long press opens nothing");

    // Whatever comes between the press and the release makes it no tap.
    run(&comp, "poise_motion_abs 200 200");
    for between in [
        vec!["poise_key 15 1", "poise_key 15 0"],
        vec!["poise_key 30 1", "poise_key 30 0"],
        vec!["poise_button 272 1", "poise_button 272 0"],
        vec![
            "poise_button 272 1",
            "poise_motion_abs 260 260",
            "poise_button 272 0",
        ],
        vec!["poise_gesture swipe 5 0 -200"],
        vec!["poise_gesture pinch 2 0 0 1.4"],
    ] {
        key(&comp, SUPER, true);
        comp.tick_ms(50.0);
        for command in &between {
            run(&comp, command);
        }
        comp.tick_ms(50.0);
        key(&comp, SUPER, false);
        assert!(!active(&comp), "{between:?} is no tap");
    }
    tap(100.0);
    assert!(active(&comp), "and then a tap opens it again");
}

#[test]
fn a_scroll_with_super_held_opens_nothing() {
    use poise_harness::input_client::InputTestClient;

    let comp = start(bound(KEYS));
    let mut mouse = InputTestClient::connect(&comp.wayland_socket);
    mouse.bind_pointer();
    mouse.create_virtual_pointer();
    mouse.open_toplevel("mouse");
    comp.tick_ms(400.0);
    mouse.virtual_pointer_motion_absolute(300, 300, W as u32, H as u32);
    assert!(mouse.wait_until(|s| s.pointer_inside));
    let scrolls = |mouse: &mut InputTestClient| {
        mouse.virtual_pointer_scroll(15.0);
        mouse.pump_for(Duration::from_millis(50));
        mouse.state.axis_events
    };
    key(&comp, SUPER, true);
    assert_eq!(scrolls(&mut mouse), 1, "the window gets it");
    key(&comp, SUPER, false);
    assert!(!active(&comp));

    // In the overview no window scrolls.
    run(&comp, "poise_overview open");
    assert_eq!(scrolls(&mut mouse), 1, "the window gets none");
}

#[test]
fn open_and_close_say_which_and_programs_are_told() {
    let comp = start(config());
    let (mut a, _) = open(&comp, "a", 0xFF80_2020);
    settle(&comp, &mut [&mut a]);
    let mut events = comp.ipc();
    let reply = events.subscribe(&["poise_overview"]).expect("subscribe");
    assert!(reply.contains("true"), "{reply}");
    for (command, open) in [
        ("poise_overview open", true),
        ("poise_overview open", true),
        ("poise_overview close", false),
        ("poise_overview close", false),
        ("poise_overview", true),
        ("poise_overview toggle", false),
    ] {
        run(&comp, command);
        assert_eq!(active(&comp), open, "{command}");
    }
    // One event for each change, and none for a command that changed nothing.
    for change in ["open", "close", "open", "close"] {
        let event = events.next_event().expect("an event");
        let payload: Value = serde_json::from_slice(&event.payload).unwrap();
        assert_eq!(payload["change"], change);
    }
}

#[test]
fn a_lock_closes_it() {
    let comp = start(config());
    let (mut a, _) = open(&comp, "a", 0xFF80_2020);
    settle(&comp, &mut [&mut a]);
    run(&comp, "poise_overview open");
    let mut locker = poise_harness::common::lock(&comp);
    poise_harness::common::unlock(&mut locker);
    comp.tick_ms(500.0);
    assert!(!active(&comp));
}

#[test]
fn every_screen_shows_its_own_and_a_film_goes_on() {
    let comp = HeadlessCompositor::start_with_two_outputs(W as u32, H as u32, config());
    let (mut a, ida) = open(&comp, "a", 0xFF80_2020);
    run(&comp, "focus output HEADLESS-2");
    let (mut b, idb) = open(&comp, "b", 0xFF20_8020);
    run(&comp, "focus output HEADLESS-1");
    settle(&comp, &mut [&mut a, &mut b]);
    let screens = [[0.0, 0.0, W, H], [W, 0.0, W, H]];

    run(&comp, "poise_overview open");
    settle(&comp, &mut [&mut a, &mut b]);
    let s = inspect(&comp);
    let at = pictures(&s);
    assert_eq!(at.len(), 2);
    for (picture, screen) in at.iter().zip(screens) {
        assert!(inside(picture.1, screen), "{s}");
    }
    // An arrow goes to the other screen, and Return goes there.
    assert_eq!(s["marked"].as_u64(), Some(ida));
    press(&comp, RIGHT);
    assert_eq!(inspect(&comp)["marked"].as_u64(), None, "the empty place");
    press(&comp, RIGHT);
    assert_eq!(inspect(&comp)["marked"].as_u64(), Some(idb));
    press(&comp, RETURN);
    assert_eq!(inspect(&comp)["focused"].as_u64(), Some(idb));

    // Something fullscreen on the screen without the focus stays as it is.
    run(&comp, "fullscreen enable");
    run(&comp, "focus output HEADLESS-1");
    settle(&comp, &mut [&mut a, &mut b]);
    run(&comp, "poise_overview open");
    settle(&comp, &mut [&mut a, &mut b]);
    let s = inspect(&comp);
    assert_eq!(pictures(&s).len(), 1, "{s}");
    assert_eq!(drawn(&s, idb), screens[1], "{s}");
}

/// The wallpaper stays where it is, at its full size, while the overview opens, is open and
/// closes: a workspace is only its windows. In light and dark, on each screen.
#[test]
fn the_wallpaper_stays_put_and_only_the_windows_shrink() {
    let dir = tempfile::tempdir().expect("a folder");
    let path = dir.path().join("wallpaper.png");
    // No two places of it look the same.
    let (w, h) = (W as u32, H as u32);
    let pixel = |x: u32, y: u32| [(x * 200 / w) as u8, (y * 200 / h) as u8, 120, 255];
    let data = (0..h).flat_map(|y| (0..w).flat_map(move |x| pixel(x, y)));
    RgbaFrame::from_rgba(w, h, data.collect())
        .and_then(|picture| picture.save_png(&path))
        .expect("the wallpaper");
    for (screen, left) in [("HEADLESS-1", 0.0), ("HEADLESS-2", W)] {
        let mut config = config();
        // So that wallpaper shows beside the windows of a workspace, too.
        config.layout.outer_gap = 120.0;
        config.appearance.shadow.enabled = false;
        config.wallpaper.path = Some(path.display().to_string().into());
        config.wallpaper.mode = "fill".to_string();
        let comp = HeadlessCompositor::start_with_two_outputs_and_gles(w, h, config);
        run(&comp, &format!("focus output {screen}"));
        let bare = comp.capture();
        let (mut a, _) = open(&comp, "a", 0xFF80_2020);
        run(&comp, "workspace 7");
        let (mut b, idb) = open(&comp, "b", 0xFF20_8020);
        settle(&comp, &mut [&mut a, &mut b]);
        for tone in ["dark", "light"] {
            run(&comp, &format!("poise_edge tone {tone}"));
            let same = |what: &str, grid: Option<&Value>| {
                let what = format!("{screen}, {tone}, {what}");
                same_beside_the_windows(&comp, &bare, left, idb, grid, &what);
            };
            same("closed", None);
            run(&comp, "poise_overview open");
            settle(&comp, &mut [&mut a, &mut b]);
            let grid = inspect(&comp);
            same("open", Some(&grid));
            run(&comp, "poise_overview close");
            settle(&comp, &mut [&mut a, &mut b]);
            same("closed again", None);
            // Four fingers up and down again.
            run(&comp, "poise_gesture_begin swipe 4");
            for dy in [-75, -75, -90, 60, 75] {
                run(&comp, &format!("poise_gesture_update 0 {dy}"));
                same(&format!("the fingers moved {dy}"), Some(&grid));
            }
            run(&comp, "poise_gesture_end");
            settle(&comp, &mut [&mut a, &mut b]);
            same("the fingers let go", None);
        }
    }
}

/// Every eighth pixel of the screen at `left` that no window, name, line or plus sign is on is
/// as in `bare`. `grid` is the open overview; between open and closed its names and places are
/// where the picture of the window `by` shows that they are.
fn same_beside_the_windows(
    comp: &HeadlessCompositor,
    bare: &RgbaFrame,
    left: f64,
    by: u64,
    grid: Option<&Value>,
    what: &str,
) {
    let now = comp.capture();
    let state = inspect(comp);
    let list = |of: &Value, name: &str, rect: &str| -> Vec<[f64; 4]> {
        let all = of[name].as_array().into_iter().flatten();
        let side = |r: &Value, i: usize| r[rect][i].as_f64().expect("a number");
        all.map(|r| [0, 1, 2, 3].map(|i| side(r, i))).collect()
    };
    let mut over = list(&state, "windows", "drawn");
    if let Some(grid) = grid {
        let (far, at) = (drawn(grid, by), drawn(&state, by));
        let scale = at[2] / far[2];
        let mut add = |[x, y, w, h]: [f64; 4]| {
            let (x, y) = ((x - far[0]) * scale + at[0], (y - far[1]) * scale + at[1]);
            over.push([x, y, w * scale, h * scale]);
        };
        let empty = list(grid, "new_places", "rect");
        for [x, y, w, h] in list(grid, "pictures", "rect").iter().chain(&empty) {
            add([*x, y + h, *w, 50.0]);
        }
        for [x, y, w, h] in empty {
            for line in [[x, y, w, 0.0], [x, y, 0.0, h], [x + w, y, 0.0, h]] {
                add(line);
            }
            add([x + w / 2.0 - 20.0, y + h / 2.0 - 20.0, 40.0, 40.0]);
        }
    }
    let mut seen = 0;
    for y in (4..now.height).step_by(8) {
        for x in (4..now.width).step_by(8) {
            let (at_x, at_y) = (f64::from(x) + left, f64::from(y));
            // The ring of the mark is around its window.
            let near = |[x, y, w, h]: &[f64; 4]| {
                (x - 16.0..x + w + 16.0).contains(&at_x) && (y - 16.0..y + h + 16.0).contains(&at_y)
            };
            if over.iter().any(near) {
                continue;
            }
            seen += 1;
            let (is, was) = (now.pixel(x, y), bare.pixel(x, y));
            assert!(
                is.iter().zip(was).all(|(a, b)| a.abs_diff(b) <= 2),
                "{what}: {is:?} at {x}, {y} was {was:?}: {state}"
            );
        }
    }
    assert!(seen > 1500, "{what}: only {seen} places to look at");
}

#[test]
fn a_panel_works_above_it() {
    let comp = start(config());
    let (mut a, _) = open(&comp, "a", 0xFF80_2020);
    let mut panel = WaylandTestClient::connect(&comp.wayland_socket);
    panel.open_layer_surface("bar");
    panel.pump(Duration::from_millis(50));
    settle(&comp, &mut [&mut a]);
    run(&comp, "poise_overview open");
    settle(&comp, &mut [&mut a]);
    a.clear_input_events();
    panel.clear_input_events();
    let dump: Value = serde_json::from_str(&comp.inspect("layers")).unwrap();
    let rect = &dump["layers"][0]["rect"];
    let at = ["x", "y", "w", "h"].map(|side| rect[side].as_f64().expect("where the panel is"));
    let (x, y) = center(at);
    run(&comp, &format!("poise_motion_abs {x} {y}"));
    run(&comp, "poise_button 272 1");
    run(&comp, "poise_button 272 0");
    panel.pump(Duration::from_millis(50));
    let buttons = panel.state.pointer_events.iter();
    let buttons = buttons.filter(|e| matches!(e, RecordedPointerEvent::Button { .. }));
    assert_eq!(buttons.count(), 2, "{:?}", panel.state.pointer_events);
    assert!(active(&comp), "the overview stays up");
}

/// What is on the screen plays at full speed, however small it is: while the overview opens, is
/// open and closes, a window that draws 60 times a second is shown 60 times, and one that draws 30
/// times is shown 30 times, evenly. One on a workspace out of sight does not draw.
#[test]
fn a_video_plays_at_its_own_pace_in_the_overview() {
    let comp = HeadlessCompositor::start_with_gles(W as u32, H as u32, config(), true);
    let mut apps: Vec<(WaylandTestClient, u64)> = Vec::new();
    for workspace in ["1", "2", "3"] {
        run(&comp, &format!("workspace {workspace}"));
        apps.push(open(&comp, workspace, 0xFF80_2020));
    }
    settle(
        &comp,
        &mut apps.iter_mut().map(|(c, _)| c).collect::<Vec<_>>(),
    );

    // Frames of a screen with 60 Hz. The last window has a new picture for each, and the others
    // for every second one, but only when the last answer has come.
    let mut waits = vec![false; apps.len()];
    let mut shade = vec![0u8; apps.len()];
    let mut play = |frames: usize, what: &str| -> Vec<usize> {
        let mut played = vec![0; apps.len()];
        for frame in 0..frames {
            for (i, (app, _)) in apps.iter_mut().enumerate() {
                if waits[i] || (i != 2 && frame % 2 == 1) {
                    continue;
                }
                shade[i] = if shade[i] == 200 { 40 } else { shade[i] + 40 };
                app.request_frame();
                app.state.frames_done = 0;
                app.commit_solid_shm_buffer(0xFF00_0000 | u32::from(shade[i]) << 8);
                app.pump(Duration::from_millis(2));
                waits[i] = true;
            }
            comp.tick_ms(1000.0 / 60.0);
            let state = inspect(&comp);
            let seen = comp.capture();
            for (i, (app, id)) in apps.iter_mut().enumerate() {
                app.pump(Duration::from_millis(2));
                if std::mem::take(&mut app.state.frames_done) > 0 {
                    waits[i] = false;
                    played[i] += 1;
                }
                let windows = state["windows"].as_array().expect("windows");
                if !windows.iter().any(|w| w["id"].as_u64() == Some(*id)) {
                    continue;
                }
                let (x, y) = center(drawn(&state, *id));
                if (4.0..W - 4.0).contains(&x) && (4.0..H - 4.0).contains(&y) && !waits[i] {
                    let green = seen.pixel(x as u32, y as u32)[1];
                    assert!(
                        green.abs_diff(shade[i]) <= 3,
                        "{what}, frame {frame}: window {i} shows {green}, not {}",
                        shade[i]
                    );
                }
            }
        }
        played
    };
    assert_eq!(play(4, "closed"), [0, 0, 4]);
    run(&comp, "poise_overview open");
    assert_eq!(play(20, "opens")[2], 20);
    assert_eq!(play(16, "open"), [8, 8, 16]);
    run(&comp, "poise_overview close");
    assert_eq!(play(20, "closes")[2], 20);
    comp.tick_ms(2000.0);
    assert_eq!(play(4, "closed again"), [0, 0, 4]);
}
