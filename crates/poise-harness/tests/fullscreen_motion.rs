//! Tier 3: going fullscreen and back is one motion. The window grows from its own place over its
//! siblings and the bar, which stay until it covers them, and on the way back they are there
//! under it from the first frame.
//!
//! Every window, the bar and the wallpaper have a flat colour of their own, and only the
//! wallpaper is blue. So a spot of a sibling that turns blue is a sibling that was cut out.
//!
//! `FULLSCREEN_FRAMES=<dir>` keeps every frame as a PNG.

use poise_config::{LookKind, PoiseConfig, WallpaperConfig};
use poise_harness::{HeadlessCompositor, RecordedPointerEvent, WaylandTestClient};
use poise_render::RgbaFrame;
use std::path::PathBuf;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::Anchor;

const W: u32 = 640;
const H: u32 = 400;
const FRAMES: usize = 60;
const BAR_H: u32 = 24;

const RED: u32 = 0xFFC8_1E1E;
const GREEN: u32 = 0xFF1E_A01E;
const OLIVE: u32 = 0xFFA0_A01E;
const BAR: u32 = 0xFFE6_E61E;
/// Premultiplied black at 80 %.
const BLACK_80: u32 = 0xCC00_0000;

type Box4 = (u32, u32, u32, u32);

fn config(look: LookKind) -> PoiseConfig {
    let mut config = PoiseConfig {
        xwayland: poise_config::XwaylandMode::Disable,
        wallpaper: WallpaperConfig {
            path: Some("#2828e6".into()),
            mode: "solid_color".to_string(),
        },
        ..PoiseConfig::default()
    };
    config.appearance.look = look;
    config.appearance.blur.enabled = false;
    config
}

/// A flat client that draws the size it was given `lag` frames late, and acks only then.
struct App {
    client: WaylandTestClient,
    argb: u32,
    lag: usize,
    waited: usize,
    drawn: (i32, i32),
}

impl App {
    fn open(desk: &Desk, id: &str, argb: u32) -> Self {
        let mut client = WaylandTestClient::connect(&desk.comp.wayland_socket);
        client.open_toplevel(id, id);
        let mut app = Self {
            client,
            argb,
            lag: 1,
            waited: 0,
            drawn: (0, 0),
        };
        app.draw();
        app
    }

    fn wanted(&self) -> (i32, i32) {
        self.client.state.last_configure_size.unwrap_or((128, 128))
    }

    fn draw(&mut self) {
        self.client.commit_solid_shm_buffer(self.argb);
        self.drawn = self.wanted();
        self.waited = 0;
    }

    fn turn(&mut self) {
        for _ in 0..2 {
            let _ = self.client.queue.roundtrip(&mut self.client.state);
        }
        if self.drawn == self.wanted() && self.client.state.pending_configure_serial.is_none() {
            return;
        }
        self.waited += 1;
        if self.waited > self.lag {
            self.draw();
        }
    }
}

struct Desk {
    comp: HeadlessCompositor,
    keep: Option<PathBuf>,
}

impl Desk {
    fn new(look: LookKind) -> Self {
        let keep = std::env::var("FULLSCREEN_FRAMES").ok().map(|dir| {
            let test = std::thread::current().name().unwrap_or("t").to_string();
            let dir = PathBuf::from(dir).join(format!("{test}-{look:?}"));
            std::fs::create_dir_all(&dir).expect("a folder for the frames");
            dir
        });
        Self {
            comp: HeadlessCompositor::start_with_gles(W, H, config(look), true),
            keep,
        }
    }

    fn run(&self, cmd: &str) {
        let reply = self.comp.run_command(cmd);
        assert!(!reply.contains("\"success\":false"), "{cmd}: {reply}");
    }

    fn step(&self, apps: &mut [App]) {
        apps.iter_mut().for_each(App::turn);
        self.comp.tick_ms(16.0);
    }

    fn settle(&self, apps: &mut [App]) {
        for _ in 0..90 {
            self.step(apps);
        }
    }

    /// The bar, `a` (red) on the left, `b` (green) and `c` (olive) to its right.
    fn three(&self, a: u32) -> (WaylandTestClient, Vec<App>) {
        let mut bar = WaylandTestClient::connect(&self.comp.wayland_socket);
        bar.open_layer_surface_anchored(
            "bar",
            Anchor::Top | Anchor::Left | Anchor::Right,
            0,
            BAR_H,
            BAR_H as i32,
        );
        bar.state.last_configure_size = Some((W as i32, BAR_H as i32));
        bar.commit_solid_shm_buffer(BAR);
        let mut apps = vec![App::open(self, "a", a)];
        self.settle(&mut apps);
        for (id, argb) in [("b", GREEN), ("c", OLIVE)] {
            apps.push(App::open(self, id, argb));
            self.settle(&mut apps);
        }
        self.run("[app_id=a] focus");
        self.settle(&mut apps);
        (bar, apps)
    }

    /// `n` frames, the first one right after what the caller did.
    fn film(&self, label: &str, n: usize, apps: &mut [App]) -> Vec<RgbaFrame> {
        (0..n)
            .map(|i| {
                let frame = self.shot(&format!("{label}-{i:03}"));
                self.step(apps);
                frame
            })
            .collect()
    }

    fn shot(&self, name: &str) -> RgbaFrame {
        match &self.keep {
            Some(dir) => self.comp.capture_png(dir.join(format!("{name}.png"))).0,
            None => self.comp.capture(),
        }
    }
}

fn near(a: [u8; 4], argb: u32, tolerance: u8) -> bool {
    let [_, r, g, b] = argb.to_be_bytes();
    [r, g, b]
        .iter()
        .zip(&a)
        .all(|(want, is)| want.abs_diff(*is) <= tolerance)
}

/// The box of all pixels of colour `argb`: `(left, top, right, bottom)`, the last two outside.
fn box_of(frame: &RgbaFrame, argb: u32) -> Option<Box4> {
    let mut found: Option<Box4> = None;
    for y in 0..H {
        for x in 0..W {
            if near(frame.pixel(x, y), argb, 6) {
                let (l, t, r, b) = found.unwrap_or((x, y, x + 1, y + 1));
                found = Some((l.min(x), t.min(y), r.max(x + 1), b.max(y + 1)));
            }
        }
    }
    found
}

fn middle((l, t, r, b): Box4) -> (u32, u32) {
    ((l + r) / 2, (t + b) / 2)
}

fn edges((l, t, r, b): Box4) -> [i32; 4] {
    [l, t, r, b].map(|v| v as i32)
}

/// Every edge moves towards its goal, a part of the way per frame, and arrives.
fn assert_glides(label: &str, boxes: &[Box4], from: Box4, to: Box4) {
    let (from, to) = (edges(from), edges(to));
    let first = edges(boxes[0]);
    for e in 0..4 {
        let way = (to[e] - from[e]).abs();
        let most = way / 5 + 3;
        assert!(
            (first[e] - from[e]).abs() <= most,
            "{label}: edge {e} jumps on the first frame, {from:?} to {first:?}"
        );
        for (i, pair) in boxes.windows(2).enumerate() {
            let step = edges(pair[1])[e] - edges(pair[0])[e];
            assert!(
                step.abs() <= most && step * (to[e] - from[e]).signum() >= -1,
                "{label}: edge {e} moves {step} px of {way} in frame {}",
                i + 1
            );
        }
        let last = edges(*boxes.last().unwrap())[e];
        assert!(
            (last - to[e]).abs() <= 1,
            "{label}: edge {e} ends at {last}, not {}",
            to[e]
        );
    }
}

/// The window is whole in every frame: its colour everywhere inside of its box, but for the
/// corners.
fn assert_whole(label: &str, frames: &[RgbaFrame], argb: u32) {
    for (i, frame) in frames.iter().enumerate() {
        let (l, t, r, b) = box_of(frame, argb).unwrap_or_else(|| panic!("{label} {i}: no window"));
        let mut holes = 0;
        for y in t + 1..b - 1 {
            for x in l + 1..r - 1 {
                let corner = (x < l + 24 || x + 24 >= r) && (y < t + 24 || y + 24 >= b);
                holes += usize::from(!corner && !near(frame.pixel(x, y), argb, 6));
            }
        }
        assert_eq!(holes, 0, "{label}: frame {i} has holes in the window");
    }
}

/// `spot`, which has colour `argb` while it is not covered, shows it in every frame in which the
/// red window is not there yet (or no more).
fn assert_stays(label: &str, frames: &[RgbaFrame], spot: (u32, u32), argb: u32) {
    // The window's shadow and ring reach this far.
    const NEAR: u32 = 40;
    for (i, frame) in frames.iter().enumerate() {
        let is = frame.pixel(spot.0, spot.1);
        assert!(
            is[2] < 90,
            "{label}: frame {i} shows the wallpaper at {spot:?}: {is:?}"
        );
        let (l, t, r, b) = box_of(frame, RED).expect("the red window");
        let (x, y) = spot;
        if x + NEAR < l || x > r + NEAR || y + NEAR < t || y > b + NEAR {
            assert!(
                near(is, argb, 4),
                "{label}: frame {i} has {is:?} at {spot:?}, window at {:?}",
                (l, t, r, b)
            );
        }
    }
}

const WHOLE: Box4 = (0, 0, W, H);

/// In and out with the red window, all windows and the bar checked in every frame.
fn in_and_out(look: LookKind, lag: usize, while_covered: Option<&str>) {
    let desk = Desk::new(look);
    let (_bar, mut apps) = desk.three(RED);
    let rest = desk.shot("rest");
    let own = box_of(&rest, RED).expect("a");
    let spots = |frame: &RgbaFrame| {
        [GREEN, OLIVE, BAR].map(|argb| (middle(box_of(frame, argb).expect("in view")), argb))
    };
    let before = spots(&rest);
    apps[0].lag = lag;

    let configures = apps[0].client.state.configure_count;
    desk.run("[app_id=a] fullscreen enable");
    let frames = desk.film("in", FRAMES, &mut apps);
    let boxes: Vec<_> = frames.iter().map(|f| box_of(f, RED).unwrap()).collect();
    for (spot, argb) in before {
        assert_stays("in", &frames, spot, argb);
    }
    assert_whole("in", &frames, RED);
    assert_glides("in", &boxes, own, WHOLE);
    assert_eq!(
        apps[0].client.state.configure_count,
        configures + 1,
        "one configure, with the last size"
    );
    assert_eq!(apps[0].wanted(), (W as i32, H as i32));

    if let Some(cmd) = while_covered {
        desk.run(cmd);
    }
    desk.settle(&mut apps);
    desk.run("[app_id=a] fullscreen disable");
    let frames = desk.film("out", FRAMES, &mut apps);
    desk.settle(&mut apps);
    let rest = desk.shot("rest-after");
    let own = box_of(&rest, RED).expect("a");
    let boxes: Vec<_> = frames.iter().map(|f| box_of(f, RED).unwrap()).collect();
    for (spot, argb) in spots(&rest) {
        assert_stays("out", &frames, spot, argb);
    }
    assert_whole("out", &frames, RED);
    assert_glides("out", &boxes, WHOLE, own);
}

#[test]
fn in_and_out_is_one_motion_in_edge() {
    in_and_out(LookKind::Edge, 1, None);
}

#[test]
fn in_and_out_is_one_motion_in_fx() {
    in_and_out(LookKind::Fx, 1, None);
}

/// The client draws its new size long after the hold and the crossfade's wait are over.
#[test]
fn a_slow_client_moves_at_once_and_leaves_no_hole() {
    in_and_out(LookKind::Edge, 30, None);
}

#[test]
fn a_layout_that_changed_under_cover_is_there_on_the_way_out() {
    in_and_out(LookKind::Edge, 1, Some("[app_id=c] move up"));
}

/// Toggled again on the way: on from where it is, with no jump, and back at its place.
#[test]
fn toggled_again_on_the_way_it_turns_round() {
    for look in [LookKind::Edge, LookKind::Fx] {
        let desk = Desk::new(look);
        let (_bar, mut apps) = desk.three(RED);
        let own = box_of(&desk.shot("rest"), RED).expect("a");
        desk.run("[app_id=a] fullscreen enable");
        let mut frames = desk.film("there", 7, &mut apps);
        let turned = box_of(frames.last().unwrap(), RED).unwrap();
        assert!(
            turned.2 > own.2 + 40 && turned.2 < W - 40,
            "midway: {turned:?}"
        );
        desk.run("[app_id=a] fullscreen disable");
        frames.extend(desk.film("back", FRAMES, &mut apps));
        assert_whole("turn", &frames, RED);
        let boxes: Vec<_> = frames.iter().map(|f| box_of(f, RED).unwrap()).collect();
        let most = (W - own.2) as i32 / 5 + 3;
        let steps: Vec<i32> = boxes
            .windows(2)
            .map(|p| p[1].2 as i32 - p[0].2 as i32)
            .collect();
        assert!(
            steps.iter().all(|s| s.abs() <= most),
            "{look:?}: a jump in {steps:?}"
        );
        // It keeps its speed: the frame after the turn still goes on, or nearly stands.
        assert!(steps[6] > -most / 2, "{look:?}: turned at once: {steps:?}");
        assert_eq!(*boxes.last().unwrap(), own, "{look:?}");
    }
}

/// A see-through window shows its sibling, not the wallpaper, all the way.
#[test]
fn a_see_through_window_shows_what_is_under_it() {
    for look in [LookKind::Edge, LookKind::Fx] {
        let desk = Desk::new(look);
        let (_bar, mut apps) = desk.three(BLACK_80);
        let rest = desk.shot("rest");
        let (x, y) = middle(box_of(&rest, GREEN).expect("b"));
        let covered = |c: [u8; 4]| c[1] < 60;
        // The far corner, clear of the bar and the round corners.
        let far = |f: &RgbaFrame| f.pixel(W - 3, H - 40);

        desk.run("[app_id=a] fullscreen enable");
        let frames = desk.film("in", FRAMES, &mut apps);
        let mut seen_through = 0;
        for (i, frame) in frames.iter().enumerate() {
            let is = frame.pixel(x, y);
            if frame.pixel(x, y) == rest.pixel(x, y) {
                continue;
            }
            // The window's own border passes the spot too. Within a level or two: 8-bit scene
            // targets round the same colour a level apart here and there.
            let (l, r) = (frame.pixel(x - 5, y), frame.pixel(x + 5, y));
            let flat = l.iter().zip(r).all(|(a, b)| a.abs_diff(b) <= 2);
            if far(frame) == far(&rest) && flat && covered(is) {
                seen_through += 1;
                assert!(
                    near(is, 0xFF06_2006, 5),
                    "{look:?} in {i}: black at 80 % over green, not {is:?}"
                );
            }
        }
        assert!(seen_through > 1, "{look:?}: never seen on the way");

        desk.settle(&mut apps);
        desk.run("[app_id=a] fullscreen disable");
        let frames = desk.film("out", FRAMES, &mut apps);
        for (i, frame) in frames.iter().enumerate().skip(1) {
            let is = frame.pixel(x, y);
            assert!(is[2] < 20 || near(is, GREEN, 6), "{look:?} out {i}: {is:?}");
        }
        assert!(near(frames.last().unwrap().pixel(x, y), GREEN, 3));
    }
}

/// A win31 window has no motion: in one frame it is there, and all else goes in that same frame.
#[test]
fn win31_changes_all_in_one_frame() {
    let desk = Desk::new(LookKind::Win31);
    let (_bar, mut apps) = desk.three(RED);
    let rest = desk.shot("rest");
    let spots = [GREEN, OLIVE, BAR].map(|c| (middle(box_of(&rest, c).expect("in view")), c));
    for (cmd, last_red) in [("enable", true), ("disable", false)] {
        desk.run(&format!("[app_id=a] fullscreen {cmd}"));
        let frames = desk.film(cmd, 20, &mut apps);
        for (i, frame) in frames.iter().enumerate() {
            let red = spots.map(|((x, y), _)| near(frame.pixel(x, y), RED, 6));
            let own = spots.map(|((x, y), c)| near(frame.pixel(x, y), c, 6));
            assert!(
                red == [true; 3] || own == [true; 3],
                "{cmd}: frame {i} is half way: red {red:?}, own {own:?}"
            );
        }
        let ((x, y), _) = spots[0];
        assert_eq!(near(frames[19].pixel(x, y), RED, 6), last_red);
        desk.settle(&mut apps);
    }
}

/// No frame of `ways` in or out (what to do first, in, out) shows the wallpaper where a sibling
/// or the bar is.
fn check_ways(look: LookKind, ways: &[(&str, &str, &str)]) {
    // Not only a line: the window's own edge may be blue.
    let blue = |f: &RgbaFrame, (x, y): (u32, u32)| {
        (y - 3..=y + 3).all(|y| (x - 3..=x + 3).all(|x| f.pixel(x, y)[2] > 90))
    };
    for (n, (first, way_in, way_out)) in ways.iter().enumerate() {
        let desk = Desk::new(look);
        let (_bar, mut apps) = desk.three(RED);
        if !first.is_empty() {
            desk.run(first);
            desk.settle(&mut apps);
        }
        let mut before = desk.shot("before");
        for (label, cmd) in [("in", way_in), ("out", way_out)] {
            desk.run(cmd);
            let frames = desk.film(&format!("{n}-{label}"), 40, &mut apps);
            desk.settle(&mut apps);
            let after = desk.shot("after");
            // Where neither rest shows the wallpaper, no frame does.
            let spots: Vec<_> = [&before, &after]
                .into_iter()
                .flat_map(|f| [GREEN, OLIVE, BAR].map(|c| box_of(f, c).map(middle)))
                .flatten()
                .filter(|&at| !blue(&before, at) && !blue(&after, at))
                .collect();
            assert!(spots.len() > 2, "{cmd}: nothing to look at");
            for (i, frame) in frames.iter().enumerate() {
                let bad: Vec<_> = spots.iter().filter(|&&at| blue(frame, at)).collect();
                assert!(
                    bad.is_empty(),
                    "{look:?}, {cmd}: frame {i} has holes at {bad:?}"
                );
            }
            before = after;
        }
    }
}

const ONE: [(&str, &str, &str); 2] = [
    (
        "",
        "[app_id=a] fullscreen enable global",
        "[app_id=a] fullscreen disable",
    ),
    ("", "[app_id=a] fullscreen enable", "[app_id=b] focus"),
];

const NESTED: [(&str, &str, &str); 3] = [
    (
        "[app_id=a] floating enable, resize set 200 150",
        "[app_id=a] fullscreen enable",
        "[app_id=a] fullscreen disable",
    ),
    (
        "[app_id=a] splitv",
        "[app_id=a] focus; focus parent; fullscreen enable",
        "fullscreen disable",
    ),
    (
        "[app_id=a] splith; layout tabbed",
        "[app_id=a] fullscreen enable",
        "[app_id=a] fullscreen disable",
    ),
];

#[test]
fn no_way_in_or_out_cuts_out_what_is_below_in_edge() {
    check_ways(LookKind::Edge, &ONE);
}

#[test]
fn no_way_in_or_out_cuts_out_what_is_below_in_fx() {
    check_ways(LookKind::Fx, &ONE);
}

#[test]
fn no_nested_window_cuts_out_what_is_below_in_edge() {
    check_ways(LookKind::Edge, &NESTED);
}

#[test]
fn no_nested_window_cuts_out_what_is_below_in_fx() {
    check_ways(LookKind::Fx, &NESTED);
}

/// The fullscreen window closes: it fades out over its siblings and the bar, which are there from
/// the first frame.
#[test]
fn closing_a_fullscreen_window_shows_what_was_below_at_once() {
    for look in [LookKind::Edge, LookKind::Fx] {
        let desk = Desk::new(look);
        let (_bar, mut apps) = desk.three(RED);
        let rest = desk.shot("rest");
        // Spots that a sibling or the bar covers all the way, also as the siblings grow.
        let part = |c: u32, at: u32| {
            let (l, t, r, b) = box_of(&rest, c).expect("in view");
            ((l + (r - l) * at / 4, (t + b) / 2), c)
        };
        let spots = [part(GREEN, 1), part(OLIVE, 2), part(BAR, 2)];
        desk.run("[app_id=a] fullscreen enable");
        desk.settle(&mut apps);
        drop(apps.remove(0));
        let frames = desk.film("closed", FRAMES, &mut apps);
        let mut half_way = 0;
        for (i, frame) in frames.iter().enumerate() {
            for ((x, y), c) in spots {
                let is = frame.pixel(x, y);
                assert!(
                    is[2] < 90,
                    "{look:?}: frame {i} shows the wallpaper: {is:?}"
                );
                half_way += usize::from(!near(is, c, 20) && !near(is, RED, 20));
            }
        }
        assert!(half_way > 6, "{look:?}: it does not fade out");
        for ((x, y), c) in spots {
            let is = frames[FRAMES - 1].pixel(x, y);
            assert!(near(is, c, 6), "{look:?}: {is:?} is not {c:x}");
        }
    }
}

/// It opens fullscreen: what is there stays until it is covered.
#[test]
fn a_window_that_opens_fullscreen_covers_before_it_hides() {
    for look in [LookKind::Edge, LookKind::Fx] {
        let desk = Desk::new(look);
        let (_bar, mut apps) = desk.three(OLIVE);
        desk.run("for_window [app_id=d] fullscreen enable");
        let rest = desk.shot("rest");
        let spots = [GREEN, BAR].map(|c| (middle(box_of(&rest, c).expect("in view")), c));
        apps.push(App::open(&desk, "d", RED));
        let frames = desk.film("open", FRAMES, &mut apps);
        for (i, frame) in frames.iter().enumerate() {
            for ((x, y), _) in spots {
                let is = frame.pixel(x, y);
                assert!(
                    is[2] < 90,
                    "{look:?}: frame {i} shows the wallpaper: {is:?}"
                );
            }
        }
        assert_eq!(box_of(frames.last().unwrap(), RED), Some(WHOLE), "{look:?}");
    }
}

/// The client asks for it itself, as a browser's video does.
#[test]
fn a_client_that_asks_gets_the_same_motion() {
    let desk = Desk::new(LookKind::Edge);
    let (_bar, mut apps) = desk.three(RED);
    let rest = desk.shot("rest");
    let own = box_of(&rest, RED).expect("a");
    let green = middle(box_of(&rest, GREEN).expect("b"));
    let toplevel = apps[0].client.state.toplevel.clone().expect("toplevel");
    toplevel.set_fullscreen(None);
    apps[0].turn();
    let frames = desk.film("in", FRAMES, &mut apps);
    assert_stays("in", &frames, green, GREEN);
    let boxes: Vec<_> = frames.iter().map(|f| box_of(f, RED).unwrap()).collect();
    assert_glides("in", &boxes, own, WHOLE);
    toplevel.unset_fullscreen();
    apps[0].turn();
    let frames = desk.film("out", FRAMES, &mut apps);
    assert_stays("out", &frames, green, GREEN);
}

/// Input follows the last state at once.
#[test]
fn a_pointer_over_a_sibling_is_the_fullscreen_windows_from_the_start() {
    let desk = Desk::new(LookKind::Edge);
    let (_bar, mut apps) = desk.three(RED);
    let (x, y) = middle(box_of(&desk.shot("rest"), GREEN).expect("b"));
    desk.run("[app_id=a] fullscreen enable");
    desk.step(&mut apps);
    assert!(
        near(desk.shot("early").pixel(x, y), GREEN, 3),
        "the window is not there yet"
    );
    apps[0].client.clear_input_events();
    desk.run(&format!("poise_motion_abs {} {y}", x - 1));
    desk.run(&format!("poise_motion_abs {x} {y}"));
    apps[0].turn();
    let events = &apps[0].client.state.pointer_events;
    assert!(
        events.iter().any(|e| matches!(
            e,
            RecordedPointerEvent::Enter { x: ex, .. } | RecordedPointerEvent::Motion { x: ex, .. }
                if (ex - f64::from(x)).abs() < 1.5
        )),
        "a gets the pointer at its place in the whole output: {events:?}"
    );
}
