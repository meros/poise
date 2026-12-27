//! Tier 3: what the pointer holds is drawn exactly where the pointer holds it, in every frame:
//! the same whole number of output pixels from the cursor, with no spring, no lag and no jump
//! when it is grabbed or let go, also on an output of another scale.

use std::time::Duration;

use poise_config::{PoiseConfig, XwaylandMode};
use poise_harness::capture::CaptureClient;
use poise_harness::input_client::InputTestClient;
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use serde_json::Value;
use wayland_protocols::xdg::shell::client::xdg_toplevel::ResizeEdge;

const W: u32 = 1280;
const H: u32 = 720;
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
/// evdev's left Super key, the default `floating_modifier`.
const KEY_SUPER: u32 = 125;

/// Animations on, as in a session: a spring would show.
fn config() -> PoiseConfig {
    PoiseConfig {
        xwayland: XwaylandMode::Disable,
        ..PoiseConfig::default()
    }
}

/// How `poise-math` places what is drawn 1:1 (`whole_pixel`), written out again.
fn pixel(v: f64) -> i64 {
    (v + 0.5 + 1.0 / 1024.0).floor() as i64
}

struct Drag {
    comp: HeadlessCompositor,
    app: InputTestClient,
    /// The scale of the first output; the second, right of it, has 1.5.
    left_scale: f64,
}

impl Drag {
    fn start(second: bool) -> Self {
        let px = if second { 2 } else { 1 };
        let comp = HeadlessCompositor::start_with_manual_clock(W * px, H * px, config());
        if second {
            comp.run_command("poise_add_virtual_output TEST-2 1920 1080");
            comp.run_command("output HEADLESS-1 scale 2 pos 0 0");
            comp.run_command(&format!("output TEST-2 scale 1.5 pos {W} 0"));
            let v2: Value = serde_json::from_str(&comp.inspect("v2")).expect("json");
            assert!(
                v2["outputs"].as_array().expect("outputs").iter().any(|o| {
                    o["scale"] == 1.5 && o["logical_rect"]["x"].as_f64() == Some(f64::from(W))
                }),
                "{v2}"
            );
        }
        let mut app = InputTestClient::connect(&comp.wayland_socket);
        app.open_toplevel("app");
        app.roundtrip();
        comp.run_command("floating_snap off");
        comp.run_command("floating enable, resize set 400 300, move absolute position 300 200");
        let mut d = Self {
            comp,
            app,
            left_scale: f64::from(px),
        };
        d.settle();
        d
    }

    fn settle(&mut self) {
        for _ in 0..80 {
            self.app.roundtrip();
            self.comp.tick_ms(16.0);
        }
    }

    /// A motion to `(x, y)` in logical pixels, which may have a fraction. The next frame shows it.
    fn motion(&self, x: f64, y: f64) {
        self.comp.run_command(&format!("poise_motion_abs {x} {y}"));
    }

    /// A motion and the frame after it, with no time in between for anything to move there.
    fn to(&self, x: f64, y: f64) {
        self.motion(x, y);
        self.comp.tick_ms(0.0);
    }

    fn button(&self, button: u32, pressed: bool) {
        self.comp
            .run_command(&format!("poise_button {button} {}", u8::from(pressed)));
    }

    /// Super and a button, as the user drags; [`Self::button`] lets go.
    fn grab(&self, button: u32) {
        self.comp.run_command(&format!("poise_key {KEY_SUPER} 1"));
        self.button(button, true);
        self.comp.run_command(&format!("poise_key {KEY_SUPER} 0"));
    }

    /// The window's content as drawn in the frame now: `[x, y, w, h]`, logical.
    fn drawn(&self) -> [f64; 4] {
        let v: Value = serde_json::from_str(&self.comp.inspect("overview")).expect("json");
        let r = &v["windows"][0]["drawn"];
        [0, 1, 2, 3].map(|i| r[i].as_f64().expect("a number"))
    }

    fn pointer(&self) -> [f64; 2] {
        let v: Value = serde_json::from_str(&self.comp.inspect("input")).expect("json");
        ["x", "y"].map(|k| v["pointer"][k].as_f64().expect("a number"))
    }

    /// From the cursor to the corner of the window at `(fx, fy)` of its size, in pixels of the
    /// output the pointer is on; and that output's scale.
    fn offset(&self, fx: f64, fy: f64) -> ([i64; 2], f64) {
        let [px, py] = self.pointer();
        let [x, y, w, h] = self.drawn();
        let (left, scale) = if px >= f64::from(W) {
            (f64::from(W), 1.5)
        } else {
            (0.0, self.left_scale)
        };
        let along = |at: f64, p: f64, o: f64| pixel((at - o) * scale) - pixel((p - o) * scale);
        (
            [along(x + fx * w, px, left), along(y + fy * h, py, 0.0)],
            scale,
        )
    }
}

/// A path with slow, fast and uneven steps, in whole and broken pixels.
fn path(from: (f64, f64), to: (f64, f64), steps: u32) -> impl Iterator<Item = (f64, f64)> {
    (1..=steps).map(move |i| {
        let t = f64::from(i) / f64::from(steps);
        let t = t * t * (3.0 - 2.0 * t);
        (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t)
    })
}

#[test]
fn a_moved_window_is_under_the_pointer_in_every_frame_on_both_outputs() {
    let mut d = Drag::start(true);
    let mut at = (420.0, 260.0);
    d.to(at.0, at.1);
    let before = d.drawn();
    let grab = d.offset(0.0, 0.0).0;
    d.grab(BTN_LEFT);
    assert_eq!(d.drawn(), before, "grabbed without a jump");

    let mut scales = Vec::new();
    // Fast, slow by less than a pixel a step, then over to the other output, and back.
    for (to, steps) in [
        ((900.0, 400.0), 6),
        ((903.0, 398.0), 30),
        ((1900.0, 330.0), 20),
        ((1897.0, 333.0), 30),
        ((500.0, 300.0), 12),
    ] {
        for (x, y) in path(at, to, steps) {
            d.to(x, y);
            let ([ox, oy], scale) = d.offset(0.0, 0.0);
            let want = grab.map(|g| pixel(g as f64 / 2.0 * scale));
            // The border is a whole number of logical pixels, half a pixel at 1.5: the content may
            // then round the other way from the frame, but always the same way.
            let off = [ox - want[0], oy - want[1]];
            assert!(
                off.iter().all(|o| (0..=1).contains(o)),
                "{off:?} at {x} {y}"
            );
            if scale == 2.0 {
                assert_eq!(off, [0, 0], "at {x} {y}");
            }
            scales.push((scale == 1.5, off));
            d.comp.tick_ms(8.0);
            assert_eq!(d.offset(0.0, 0.0).0, [ox, oy], "nothing moves by itself");
        }
        at = to;
    }
    let on_second: Vec<_> = scales.iter().filter(|s| s.0).map(|s| s.1).collect();
    assert!(on_second.len() > 20, "the drag reached the other output");
    assert!(
        on_second.windows(2).all(|p| p[0] == p[1]),
        "the same offset in every frame there: {on_second:?}"
    );

    let held = d.drawn();
    d.button(BTN_LEFT, false);
    d.settle();
    assert_eq!(d.drawn(), held, "it stays where it was let go");
}

#[test]
fn a_thousand_hertz_mouse_adds_nothing_up() {
    let d = Drag::start(false);
    d.to(420.0, 260.0);
    let grab = d.offset(0.0, 0.0).0;
    d.grab(BTN_LEFT);
    for frame in 0..40_u32 {
        // Eight events for each frame at 120 Hz, a third of a pixel apart.
        for e in 0..8 {
            let i = f64::from(frame * 8 + e);
            d.motion(420.0 + i / 3.0, 260.0 + i / 5.0);
        }
        d.comp.tick_ms(8.0);
        assert_eq!(d.offset(0.0, 0.0).0, grab, "frame {frame}");
    }
}

/// A drag step changes the held window's nodes alone, and the scene patches its paint order
/// there instead of walking the desktop (the drag shortcut). The
/// counter is process-wide, and nextest runs each test in a process of its own.
#[test]
fn a_drag_step_patches_the_paint_order_and_the_graph() {
    use std::sync::atomic::Ordering;
    let mut d = Drag::start(false);
    // More windows, away from where the first one is grabbed: a single one compiles its graph in
    // full, which is faster than a patch.
    let mut others = Vec::new();
    for i in 0..3 {
        let mut app = InputTestClient::connect(&d.comp.wayland_socket);
        app.open_toplevel(&format!("other{i}"));
        app.roundtrip();
        let x = 760 + i * 120;
        d.comp.run_command(&format!(
            "floating enable, resize set 300 200, move absolute position {x} 420"
        ));
        others.push(app);
    }
    d.settle();
    d.to(420.0, 260.0);
    d.grab(BTN_LEFT);
    // The window is lifted at first, which takes full passes.
    for i in 0..30 {
        d.to(420.0 + f64::from(i), 260.0);
        d.comp.tick_ms(16.0);
    }
    let before = poise_backend::counters::PAINT_PATCHES.load(Ordering::Relaxed);
    let graphs_before = poise_backend::counters::GRAPH_PATCHES.load(Ordering::Relaxed);
    let steps = 40_u32;
    for i in 0..steps {
        d.to(450.0 + f64::from(i) * 7.0, 260.0 + f64::from(i) * 3.0);
        d.comp.tick_ms(16.0);
    }
    let patched = poise_backend::counters::PAINT_PATCHES.load(Ordering::Relaxed) - before;
    assert!(
        patched >= u64::from(steps) * 9 / 10,
        "{patched} of {steps} drag steps patched the paint order"
    );
    // The render graph follows by a patch too, unless culling or a blur changes with the step.
    let graphs = poise_backend::counters::GRAPH_PATCHES.load(Ordering::Relaxed) - graphs_before;
    assert!(
        graphs >= u64::from(steps) * 8 / 10,
        "{graphs} of {steps} drag steps patched the render graph"
    );
}

/// The same on the look the owner and the bench use: blur on, and tiles behind the held
/// window, whose x-ray backdrops show the windows over them. Those backdrops follow the held
/// window, and the shortcut must still take nearly every step: when x-ray tiles turned it off,
/// the bench measured no gain at all while the test above passed.
#[test]
fn a_drag_over_blurred_tiles_patches_the_paint_order_and_the_graph() {
    use std::sync::atomic::Ordering;
    let mut cfg = config();
    cfg.appearance.blur.enabled = true;
    cfg.appearance.shadow.enabled = true;
    let comp = HeadlessCompositor::start_with_manual_clock(W, H, cfg);
    comp.run_command("floating_snap off");
    // Tiles first; they keep their x-ray backdrops.
    let mut tiles = Vec::new();
    for i in 0..3 {
        let mut app = InputTestClient::connect(&comp.wayland_socket);
        app.open_toplevel(&format!("tile{i}"));
        app.roundtrip();
        tiles.push(app);
    }
    let mut app = InputTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("app");
    app.roundtrip();
    comp.run_command("floating enable, resize set 400 300, move absolute position 300 200");
    let mut d = Drag {
        comp,
        app,
        left_scale: 1.0,
    };
    d.settle();
    d.to(420.0, 260.0);
    d.grab(BTN_LEFT);
    for i in 0..30 {
        d.to(420.0 + f64::from(i), 260.0);
        d.comp.tick_ms(16.0);
    }
    let before = poise_backend::counters::PAINT_PATCHES.load(Ordering::Relaxed);
    let graphs_before = poise_backend::counters::GRAPH_PATCHES.load(Ordering::Relaxed);
    // Across the tiles, so that what is under their backdrops changes on the way.
    let steps = 60_u32;
    for i in 0..steps {
        d.to(450.0 + f64::from(i) * 11.0, 260.0 + f64::from(i) * 4.0);
        d.comp.tick_ms(16.0);
    }
    let patched = poise_backend::counters::PAINT_PATCHES.load(Ordering::Relaxed) - before;
    assert!(
        patched >= u64::from(steps) * 9 / 10,
        "{patched} of {steps} drag steps over blurred tiles patched the paint order"
    );
    let graphs = poise_backend::counters::GRAPH_PATCHES.load(Ordering::Relaxed) - graphs_before;
    assert!(
        graphs >= u64::from(steps) / 2,
        "{graphs} of {steps} drag steps over blurred tiles patched the render graph"
    );
    drop(tiles);
}

#[test]
fn a_window_grabbed_while_it_still_moves_does_not_jump() {
    let d = Drag::start(false);
    d.to(420.0, 260.0);
    d.comp.run_command("move position 380 240");
    d.comp.tick_ms(16.0);
    d.comp.tick_ms(16.0);
    let [x, ..] = d.drawn();
    assert!(x > 301.0 && x < 380.0, "on its way: {x}");
    d.grab(BTN_LEFT);
    let grab = d.offset(0.0, 0.0).0;
    for i in 1..20 {
        d.to(420.0 + f64::from(i) * 5.0, 260.0);
        assert_eq!(d.offset(0.0, 0.0).0, grab);
        d.comp.tick_ms(8.0);
    }
}

#[test]
fn a_resized_edge_is_under_the_pointer_and_the_other_one_stays() {
    let mut d = Drag::start(false);
    d.to(690.0, 490.0);
    let grab = d.offset(1.0, 1.0).0;
    let [x, y, ..] = d.drawn();
    d.app.request_toplevel_resize(1, ResizeEdge::BottomRight);
    d.app.roundtrip();
    for (px, py) in path((690.0, 490.0), (901.0, 633.0), 30) {
        d.to(px, py);
        assert_eq!(d.offset(1.0, 1.0).0, grab);
        assert_eq!(d.drawn()[..2], [x, y]);
        d.comp.tick_ms(8.0);
    }
    d.button(BTN_LEFT, false);
    d.settle();

    d.to(310.0, 210.0);
    let grab = d.offset(0.0, 0.0).0;
    let [x, y, w, h] = d.drawn();
    d.app.request_toplevel_resize(1, ResizeEdge::TopLeft);
    d.app.roundtrip();
    for (px, py) in path((310.0, 210.0), (151.0, 77.0), 30) {
        d.to(px, py);
        assert_eq!(d.offset(0.0, 0.0).0, grab);
        let [nx, ny, nw, nh] = d.drawn();
        assert!((nx + nw - x - w).abs() < 0.01 && (ny + nh - y - h).abs() < 0.01);
        d.comp.tick_ms(8.0);
    }
}

/// Super and the right button resize from the nearest corner.
#[test]
fn super_and_the_right_button_hold_the_nearest_corner() {
    let d = Drag::start(false);
    d.to(640.0, 460.0);
    let grab = d.offset(1.0, 1.0).0;
    d.grab(BTN_RIGHT);
    for (px, py) in path((640.0, 460.0), (790.0, 555.0), 20) {
        d.to(px, py);
        assert_eq!(d.offset(1.0, 1.0).0, grab);
        d.comp.tick_ms(8.0);
    }
}

/// Every window of a floating group moves with the one that is held.
#[test]
fn a_floating_group_moves_as_one() {
    let mut d = Drag::start(false);
    d.comp.run_command("splith");
    let mut second = InputTestClient::connect(&d.comp.wayland_socket);
    second.open_toplevel("second");
    second.roundtrip();
    d.settle();
    let all = |d: &Drag| -> Vec<[f64; 4]> {
        let v: Value = serde_json::from_str(&d.comp.inspect("overview")).expect("json");
        let windows = v["windows"].as_array().expect("windows");
        windows
            .iter()
            .map(|w| [0, 1, 2, 3].map(|i| w["drawn"][i].as_f64().expect("a number")))
            .collect()
    };
    let start = all(&d);
    assert_eq!(start.len(), 2);
    assert_eq!(start[0][1], start[1][1], "side by side: {start:?}");
    d.to(350.0, 260.0);
    d.grab(BTN_LEFT);
    for (px, py) in path((350.0, 260.0), (650.0, 390.0), 20) {
        d.to(px, py);
        let (dx, dy) = (pixel(px) as f64 - 350.0, pixel(py) as f64 - 260.0);
        for (now, was) in all(&d).iter().zip(&start) {
            assert!((now[0] - was[0] - dx).abs() < 0.01, "{now:?} {was:?} {dx}");
            assert!((now[1] - was[1] - dy).abs() < 0.01, "{now:?} {was:?} {dy}");
        }
        d.comp.tick_ms(8.0);
    }
}

/// What the pixels of the frame show, at scale 1.5: the content and its ring move as one.
#[test]
fn the_pixels_of_the_window_move_with_the_pointer() {
    let mut cfg = config();
    cfg.appearance.blur.enabled = false;
    cfg.appearance.shadow.enabled = false;
    cfg.appearance.corner_radius = 0.0;
    cfg.appearance.border_width = 4.0;
    let comp = HeadlessCompositor::start_with_gles(W, H, cfg, true);
    comp.run_command("poise_set_scale 1.5");
    comp.run_command("floating_snap off");
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("app", "app");
    comp.run_command("floating enable, resize set 300 200, move position 60 60");
    for _ in 0..80 {
        app.pump(Duration::from_millis(1));
        app.commit_solid_shm_buffer(0xffe0_2020);
        comp.tick_ms(16.0);
    }
    let mut cap = CaptureClient::connect(&comp.wayland_socket);
    let red = |px: [u8; 4]| px[0] > 150 && px[1] < 90 && px[2] < 90;
    // The box of the content in the frame, and the ring's pixels left of its middle.
    let mut look = || -> ([i64; 4], Vec<[u8; 4]>) {
        let f = cap.capture_wlr(None).expect("a frame");
        assert_eq!((f.width, f.height), (W, H), "at the output's own scale");
        let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
        for y in 0..f.height {
            for x in 0..f.width {
                if red(f.pixel(x, y)) {
                    (x0, y0) = (x0.min(x), y0.min(y));
                    (x1, y1) = (x1.max(x), y1.max(y));
                }
            }
        }
        assert!(x1 > x0 && y1 > y0, "the window shows");
        let ring = (2..=4).map(|d| f.pixel(x0 - d, y0.midpoint(y1))).collect();
        ([x0, y0, x1, y1].map(i64::from), ring)
    };
    let to = |x: f64, y: f64| comp.run_command(&format!("poise_motion_abs {x} {y}"));
    let from_cursor = |r: [i64; 4], x: f64, y: f64| {
        let (cx, cy) = (pixel(x * 1.5), pixel(y * 1.5));
        [r[0] - cx, r[1] - cy, r[2] - cx, r[3] - cy]
    };
    to(120.0, 100.0);
    let (start, ring) = look();
    let grab = from_cursor(start, 120.0, 100.0);
    comp.run_command(&format!("poise_key {KEY_SUPER} 1"));
    comp.run_command(&format!("poise_button {BTN_LEFT} 1"));
    for (x, y) in path((120.0, 100.0), (381.0, 203.0), 16) {
        to(x, y);
        let (now, now_ring) = look();
        assert_eq!(from_cursor(now, x, y), grab, "at {x} {y}");
        // The colours dither by a step or two.
        let same = now_ring
            .iter()
            .zip(&ring)
            .all(|(a, b)| a.iter().zip(b).all(|(a, b)| a.abs_diff(*b) <= 3));
        assert!(same, "the ring at {x} {y}: {now_ring:?}, was {ring:?}");
    }
}

/// Over an output where something is fullscreen the window is seen while it is held. Escape gives
/// it back, a drop there ends the fullscreen.
#[test]
fn over_a_fullscreen_window_it_shows_escape_gives_it_back_and_a_drop_lands() {
    let mut d = Drag::start(true);
    let home = d.drawn();
    d.comp.run_command("focus output TEST-2");
    let mut film = InputTestClient::connect(&d.comp.wayland_socket);
    film.open_toplevel("film");
    film.roundtrip();
    d.comp.run_command("fullscreen enable");
    d.comp.run_command("[title=\"^app$\"] focus");
    d.app.bind_keyboard();
    d.settle();
    film.roundtrip();
    fn film_mode(node: &poise_ipc::types::IpcTreeNode) -> Option<u8> {
        if node.name.as_deref() == Some("film") {
            return Some(node.fullscreen_mode);
        }
        node.nodes
            .iter()
            .chain(&node.floating_nodes)
            .find_map(film_mode)
    }
    let fullscreen = |d: &Drag| film_mode(&d.comp.get_tree()).expect("film") == 1;
    assert!(fullscreen(&d));

    d.to(420.0, 260.0);
    d.grab(BTN_LEFT);
    d.to(1900.0, 400.0);
    d.comp.tick_ms(16.0);
    assert!(d.drawn()[0] > f64::from(W), "under the pointer");
    assert!(fullscreen(&d), "to pass over changes nothing");
    d.comp.run_command("poise_key 1 1");
    d.comp.run_command("poise_key 1 0");
    d.settle();
    let now = d.drawn();
    assert!(
        now.iter().zip(&home).all(|(a, b)| (a - b).abs() < 0.1),
        "{now:?}, not back at {home:?}"
    );
    let escape = d.app.state.keys.iter().any(|k| k.0 == 1);
    assert!(!escape, "Escape is not the client's");
    d.button(BTN_LEFT, false);
    assert!(fullscreen(&d));

    d.to(420.0, 260.0);
    d.grab(BTN_LEFT);
    d.to(1900.0, 400.0);
    d.button(BTN_LEFT, false);
    d.settle();
    assert!(!fullscreen(&d), "the drop ended it");
    assert!(d.drawn()[0] > f64::from(W));
    assert!(d.app.state.keyboard_focused, "it has the focus, in sight");
}

/// The same for a window shown at half its size, that still moves or still gets its zoom.
#[test]
fn a_zoomed_window_grabbed_while_it_still_moves_does_not_jump() {
    for on_its_way in ["move position 380 240", "poise_window_zoom 100"] {
        let mut d = Drag::start(false);
        d.comp.run_command("poise_window_zoom 50");
        d.settle();
        d.to(420.0, 260.0);
        d.comp.run_command(on_its_way);
        for _ in 0..4 {
            d.app.roundtrip();
            d.comp.tick_ms(8.0);
        }
        let before = d.drawn();
        d.grab(BTN_LEFT);
        d.to(440.0, 260.0);
        let after = d.drawn();
        // The part of the window that is under the pointer stays there.
        let part = |at: f64, r: [f64; 4]| [(at - r[0]) / r[2], (260.0 - r[1]) / r[3]];
        let (was, is) = (part(420.0, before), part(440.0, after));
        assert!(
            (was[0] - is[0]).abs() < 0.01 && (was[1] - is[1]).abs() < 0.01,
            "{on_its_way}: {before:?}, then {after:?}"
        );
    }
}

/// The corner of a zoomed window that is resized goes as far as the pointer, on the screen.
#[test]
fn the_corner_of_a_zoomed_window_follows_the_pointer() {
    for zoom in [50, 200] {
        let mut d = Drag::start(false);
        d.comp.run_command(&format!("poise_window_zoom {zoom}"));
        d.settle();
        d.to(650.0, 460.0);
        let [x, y, w, h] = d.drawn();
        d.grab(BTN_RIGHT);
        for i in 1..=10 {
            d.to(650.0 + f64::from(i) * 9.0, 460.0 + f64::from(i) * 6.0);
            d.app.roundtrip();
            d.comp.tick_ms(8.0);
        }
        d.settle();
        let now = d.drawn();
        let want = [x, y, w + 90.0, h + 60.0];
        assert!(
            now.iter().zip(want).all(|(a, b)| (a - b).abs() < 1.1),
            "{zoom} %: {now:?}, not {want:?}"
        );
        d.button(BTN_RIGHT, false);
        d.settle();
        assert_eq!(d.drawn(), now, "it stays where it was let go");
    }
}
