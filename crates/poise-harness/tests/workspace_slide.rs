//! Tier 3: a switch of workspace by a command goes the way a swipe does. The workspaces slide as
//! one sheet, input is on the new one at once, and a switch on the way never jumps.

use std::time::Duration;

use poise_config::PoiseConfig;
use poise_harness::common::run;
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use serde_json::Value;

const W: f64 = 1280.0;
const FRAME_MS: f32 = 8.0;

fn config() -> PoiseConfig {
    let mut config = PoiseConfig::default();
    config.layout.inner_gap = 0.0;
    config.layout.outer_gap = 0.0;
    config.appearance.border_width = 0.0;
    config.xwayland = poise_config::XwaylandMode::Disable;
    config
}

fn inspect(comp: &HeadlessCompositor) -> Value {
    serde_json::from_str(&comp.inspect("overview")).expect("overview json")
}

fn focused(comp: &HeadlessCompositor) -> Option<u64> {
    inspect(comp)["focused"].as_u64()
}

fn open(comp: &HeadlessCompositor, name: &str) -> (WaylandTestClient, u64) {
    let mut client = WaylandTestClient::connect(&comp.wayland_socket);
    client.open_toplevel(name, name);
    client.commit_solid_shm_buffer(0xFF80_2020);
    client.pump(Duration::from_millis(30));
    rest(comp);
    (client, focused(comp).expect("the new window has the focus"))
}

fn rest(comp: &HeadlessCompositor) {
    for _ in 0..4 {
        comp.tick_ms(500.0);
    }
}

/// The left edge of window `id` as drawn. `None`: it is not drawn.
fn left(comp: &HeadlessCompositor, id: u64) -> Option<f64> {
    let state = inspect(comp);
    let windows = state["windows"].as_array().unwrap();
    let window = windows.iter().find(|w| w["id"].as_u64() == Some(id))?;
    window["drawn"][0].as_f64()
}

/// One window on each of workspaces 1 to `n`, and workspace 1 shown.
fn workspaces(
    n: usize,
    config: PoiseConfig,
) -> (HeadlessCompositor, Vec<WaylandTestClient>, Vec<u64>) {
    let comp = HeadlessCompositor::start_with_manual_clock(W as u32, 720, config);
    let (mut clients, mut ids) = (Vec::new(), Vec::new());
    for i in 1..=n {
        run(&comp, &format!("workspace {i}"));
        let (client, id) = open(&comp, &format!("w{i}"));
        clients.push(client);
        ids.push(id);
    }
    run(&comp, "workspace 1");
    rest(&comp);
    (comp, clients, ids)
}

fn lefts(comp: &HeadlessCompositor, ids: [u64; 2]) -> [f64; 2] {
    ids.map(|id| left(comp, id).expect("drawn"))
}

#[test]
fn two_workspaces_slide_as_one_sheet_towards_the_new_one() {
    let (comp, _clients, ids) = workspaces(3, config());
    for (from, to, way) in [(0, 2, -1.0), (2, 1, 1.0)] {
        run(&comp, &format!("workspace {}", to + 1));
        assert_eq!(focused(&comp), Some(ids[to]), "the keys go there at once");
        let mut last = 0.0;
        let mut film = Vec::new();
        for _ in 0..20 {
            comp.tick_ms(FRAME_MS);
            let [out, into] = lefts(&comp, [ids[from], ids[to]]);
            film.push((out, into));
            assert!((into - out + way * W).abs() < 0.5, "one sheet: {film:?}");
            assert!((out - last) * way >= 0.0, "one way, no bounce: {film:?}");
            assert!((out - last).abs() < W * 0.2, "no jump: {film:?}");
            last = out;
        }
        assert!(
            film[0].0.abs() < W * 0.1,
            "it starts where it was: {film:?}"
        );
        assert!(film[19].1.abs() < W * 0.25, "it is quick: {film:?}");
        rest(&comp);
        assert!(left(&comp, ids[to]).unwrap().abs() < 0.01);
    }
}

/// Where the left edge of each workspace is on the screen, read from a row of pixels. Each has one
/// window that fills it, in a colour of `colors`. Every pixel must be one of them, and each in one
/// piece: nothing lies over something else, and there is no hole.
fn sheet_on_screen(comp: &HeadlessCompositor, colors: &[u32]) -> Vec<Option<f64>> {
    let shot = comp.capture();
    let of = |x: u32| {
        let [r, g, b, _] = shot.pixel(x, shot.height / 2);
        let near = |argb: &u32| {
            let [_, cr, cg, cb] = argb.to_be_bytes();
            [(r, cr), (g, cg), (b, cb)]
                .iter()
                .all(|(a, b)| a.abs_diff(*b) <= 8)
        };
        colors.iter().position(near)
    };
    let row: Vec<_> = (0..shot.width).map(of).collect();
    // The pixel where two meet has some of both.
    let holes = row.iter().filter(|c| c.is_none()).count();
    let mut pieces: Vec<(usize, usize, usize)> = Vec::new();
    for (x, color) in row.iter().enumerate() {
        let Some(color) = *color else { continue };
        match pieces.last_mut() {
            Some((last, _, end)) if *last == color => *end = x + 1,
            _ => pieces.push((color, x, x + 1)),
        }
    }
    assert!(
        holes < pieces.len() * 2,
        "{holes} pixels of no workspace: {pieces:?}"
    );
    let mut lefts = vec![None; colors.len()];
    for &(color, start, end) in &pieces {
        let left = if start > 0 {
            start as f64
        } else {
            end as f64 - row.len() as f64
        };
        assert!(
            lefts[color].replace(left).is_none(),
            "in two pieces: {pieces:?}"
        );
    }
    lefts
}

/// A small screen that can be captured, where a window is one colour from edge to edge.
fn start_drawing(width: u32) -> HeadlessCompositor {
    let mut config = config();
    config.appearance.blur.enabled = false;
    config.appearance.corner_radius = 0.0;
    HeadlessCompositor::start_with_gles(width, 80, config, true)
}

fn open_filled(comp: &HeadlessCompositor, color: u32) -> WaylandTestClient {
    let mut client = WaylandTestClient::connect(&comp.wayland_socket);
    client.open_toplevel("w", "w");
    client.commit_solid_shm_buffer(color);
    client.pump(Duration::from_millis(30));
    rest(comp);
    client
}

/// What a strip has beside its viewport does not lie over the workspace that comes in there.
#[test]
fn a_strip_slides_as_wide_as_the_screen() {
    const COLORS: [u32; 2] = [0xFFC8_1E1E, 0xFF1E_A01E];
    let comp = start_drawing(640);
    run(&comp, "poise_engine scrolling");
    let _strip = [0; 3].map(|_| open_filled(&comp, COLORS[0]));
    run(&comp, "focus left");
    run(&comp, "focus left");
    run(&comp, "workspace 2");
    let _next = open_filled(&comp, COLORS[1]);
    for to in [1, 2] {
        run(&comp, &format!("workspace {to}"));
        for frame in 0..12 {
            comp.tick_ms(FRAME_MS);
            let now = sheet_on_screen(&comp, &COLORS);
            assert!(
                frame > 5 || now.iter().all(Option::is_some),
                "to {to}, {frame}: {now:?}"
            );
        }
        rest(&comp);
    }
    assert_eq!(sheet_on_screen(&comp, &COLORS), [None, Some(0.0)]);
}

#[test]
fn a_switch_on_the_way_never_jumps() {
    const COLORS: [u32; 4] = [0xFFC8_1E1E, 0xFF1E_A01E, 0xFF28_28E6, 0xFFE6_C81E];
    const WIDE: f64 = 640.0;
    let comp = start_drawing(WIDE as u32);
    let mut clients = Vec::new();
    for (i, color) in COLORS.into_iter().enumerate() {
        run(&comp, &format!("workspace {}", i + 1));
        clients.push(open_filled(&comp, color));
    }
    run(&comp, "workspace 1");
    rest(&comp);
    let mut last = sheet_on_screen(&comp, &COLORS);
    assert_eq!(last, [Some(0.0), None, None, None]);
    // Forward, back to one on the sheet, past it, and to one between two that are to be seen.
    for (to, frames) in [(4, 6), (1, 6), (3, 9), (2, 4), (4, 7), (1, 9)] {
        run(&comp, &format!("workspace {to}"));
        for frame in 0..frames {
            comp.tick_ms(FRAME_MS);
            let now = sheet_on_screen(&comp, &COLORS);
            let steps = last
                .iter()
                .zip(&now)
                .filter_map(|(was, is)| Some(((*was)? - (*is)?).abs()));
            let steps: Vec<_> = steps.collect();
            assert!(
                !steps.is_empty(),
                "to {to}, frame {frame}: {last:?} {now:?}"
            );
            assert!(
                steps.iter().all(|step| *step < WIDE * 0.3),
                "to {to}, frame {frame}: {last:?} {now:?}"
            );
            last = now;
        }
    }
    rest(&comp);
    assert_eq!(
        sheet_on_screen(&comp, &COLORS),
        [Some(0.0), None, None, None]
    );
}

/// With focus that follows the mouse, a mouse that moves during the switch must not take the focus
/// back to the window that still passes under it.
#[test]
fn the_mouse_means_what_arrives() {
    let (comp, _clients, ids) = workspaces(2, config());
    run(&comp, "workspace 2");
    let (_right, right) = open(&comp, "right");
    run(&comp, "workspace 1");
    rest(&comp);
    run(&comp, "seat seat0 cursor set 200 300");
    run(&comp, "workspace 2");
    assert_eq!(focused(&comp), Some(right));
    // The left half is still the old window, or the new right one is not there yet.
    for x in [1000, 1010, 300, 310] {
        comp.tick_ms(FRAME_MS);
        run(&comp, &format!("seat seat0 cursor set {x} 300"));
        let want = if x < 640 { ids[1] } else { right };
        assert_eq!(focused(&comp), Some(want), "at {x}");
        assert_eq!(inspect(&comp)["workspace"], "2");
    }
}

#[test]
fn a_sticky_window_stands_still() {
    let (comp, _clients, ids) = workspaces(2, config());
    let (_pip, pip) = open(&comp, "pip");
    run(
        &comp,
        "floating enable, sticky enable, resize set 300 200, move position 100 100",
    );
    rest(&comp);
    let at = left(&comp, pip).unwrap();
    run(&comp, "workspace 2");
    for _ in 0..12 {
        comp.tick_ms(FRAME_MS);
        assert!((left(&comp, pip).unwrap() - at).abs() < 0.01);
    }
    assert!(left(&comp, ids[1]).unwrap().abs() < W);
    rest(&comp);
    assert!((left(&comp, pip).unwrap() - at).abs() < 0.01);
}

#[test]
fn from_and_to_an_empty_workspace() {
    let (comp, _clients, ids) = workspaces(1, config());
    run(&comp, "workspace 5");
    comp.tick_ms(FRAME_MS);
    comp.tick_ms(40.0);
    let out = left(&comp, ids[0]).expect("it slides out");
    assert!(out < -20.0 && out > -W, "{out}");
    rest(&comp);
    // Workspace 5 goes as it is left: the other one still comes from its side.
    run(&comp, "workspace 1");
    comp.tick_ms(FRAME_MS);
    comp.tick_ms(40.0);
    let into = left(&comp, ids[0]).expect("it slides in");
    assert!(into < -20.0 && into > -W, "{into}");
    rest(&comp);
    assert!(left(&comp, ids[0]).unwrap().abs() < 0.01);
}

#[test]
fn fingers_take_it_where_it_is() {
    let (comp, _clients, ids) = workspaces(2, config());
    run(&comp, "workspace 2");
    for _ in 0..6 {
        comp.tick_ms(FRAME_MS);
    }
    let before = left(&comp, ids[1]).unwrap();
    assert!(before > W * 0.2, "still on its way: {before}");
    run(&comp, "poise_gesture_begin swipe 4");
    run(&comp, "poise_gesture_update 20 0");
    comp.tick_ms(FRAME_MS);
    let held = left(&comp, ids[1]).unwrap();
    assert!((held - before - 20.0).abs() < W * 0.1, "{before} {held}");
    comp.tick_ms(100.0);
    assert!((left(&comp, ids[1]).unwrap() - held).abs() < 0.5, "held");
    // Given back, it goes on to where it was going.
    run(&comp, "poise_gesture_end cancel");
    rest(&comp);
    assert_eq!(inspect(&comp)["workspace"], "2");
    assert!(left(&comp, ids[1]).unwrap().abs() < 0.01);
}

#[test]
fn without_animations_it_is_a_cut() {
    let (comp, _clients, ids) = workspaces(2, config());
    run(&comp, "poise_edge animation move off");
    run(&comp, "workspace 2");
    comp.tick_ms(FRAME_MS);
    assert!(left(&comp, ids[1]).unwrap().abs() < 0.01);
}
