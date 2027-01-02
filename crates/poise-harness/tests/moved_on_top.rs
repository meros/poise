//! Tier 3: the window the user moves draws above every window it passes, until its move settles
//! (the rule: "the actively moved window (or group of windows) should always be on
//! top"). A container that is moved goes on top as a whole, its windows in their own order.
//!
//! Each client fills its window with one colour. Every frame of the move is captured, and on a
//! row through the middle of each moved window its colour must run unbroken across the whole
//! width of its content: a neighbour drawn over it would cut that run short. Some frame must also
//! show the neighbour cut short, so that the windows did overlap and the check saw something.

use poise_config::PoiseConfig;
use poise_harness::common::find_app;
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use poise_render::RgbaFrame;

use std::path::PathBuf;

const W: u32 = 1280;
const H: u32 = 720;
const FRAMES: usize = 48;
/// What the border, its anti-aliasing and rounding may take off the run of a window's colour.
const SLACK: u32 = 16;

fn compositor() -> HeadlessCompositor {
    let mut config = PoiseConfig {
        xwayland: poise_config::XwaylandMode::Disable,
        ..PoiseConfig::default()
    };
    config.layout.inner_gap = 20.0;
    config.layout.outer_gap = 40.0;
    config.appearance.border_width = 4.0;
    config.appearance.corner_radius = 0.0;
    config.appearance.shadow.enabled = false;
    config.appearance.blur.enabled = false;
    HeadlessCompositor::start_with_gles(W, H, config, true)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hue {
    Red,
    Green,
    Blue,
}

impl Hue {
    const fn rgba(self) -> [u8; 4] {
        match self {
            Self::Red => [230, 30, 30, 255],
            Self::Green => [30, 210, 40, 255],
            Self::Blue => [30, 50, 230, 255],
        }
    }

    /// Whether `px` is this colour, also when the look dims or tints the window a little.
    fn is(self, px: [u8; 4]) -> bool {
        let [r, g, b, _] = px.map(u16::from);
        let (own, a, c) = match self {
            Self::Red => (r, g, b),
            Self::Green => (g, r, b),
            Self::Blue => (b, r, g),
        };
        own > 70 && own > 2 * a && own > 2 * c
    }
}

/// A client that fills whatever size it was configured to with one colour.
struct Solid {
    client: WaylandTestClient,
    hue: Hue,
    drawn: Option<(i32, i32)>,
}

impl Solid {
    fn open(comp: &HeadlessCompositor, app_id: &str, hue: Hue) -> Self {
        let mut client = WaylandTestClient::connect(&comp.wayland_socket);
        client.open_toplevel(app_id, app_id);
        let mut s = Self {
            client,
            hue,
            drawn: None,
        };
        s.draw();
        s
    }

    fn draw(&mut self) {
        let (w, h) = self.client.state.last_configure_size.unwrap_or((128, 128));
        let (w, h) = (w.max(1), h.max(1));
        let rgba = self.hue.rgba().repeat((w * h) as usize);
        self.client
            .commit_rgba_shm_buffer(w as u32, h as u32, &rgba);
        self.drawn = Some((w, h));
    }

    fn step(&mut self) {
        self.client.turn();
        let size = self
            .client
            .state
            .last_configure_size
            .map(|(w, h)| (w.max(1), h.max(1)));
        if size.is_some() && size != self.drawn {
            self.draw();
        }
    }
}

/// Where a window is at rest: its outer rect as `(x, y, w, h)`.
fn rest(comp: &HeadlessCompositor, app_id: &str) -> (u32, u32, u32, u32) {
    let tree = comp.get_tree();
    let r = find_app(&tree, app_id)
        .unwrap_or_else(|| panic!("{app_id} in the tree"))
        .rect;
    (r.x as u32, r.y as u32, r.width as u32, r.height as u32)
}

fn settle(comp: &HeadlessCompositor, clients: &mut [&mut Solid]) {
    for _ in 0..90 {
        for c in clients.iter_mut() {
            c.step();
        }
        comp.tick_ms(16.0);
    }
}

/// The longest run of `hue` on row `y`.
fn longest_run(frame: &RgbaFrame, y: u32, hue: Hue) -> u32 {
    let (mut best, mut run) = (0, 0);
    for x in 0..W {
        if hue.is(frame.pixel(x, y)) {
            run += 1;
            best = best.max(run);
        } else {
            run = 0;
        }
    }
    best
}

/// A window to check, with the row through its middle and the width of its content.
struct Watched {
    hue: Hue,
    y: u32,
    width: u32,
}

impl Watched {
    fn of(comp: &HeadlessCompositor, app_id: &str, hue: Hue) -> Self {
        let (_, y, w, h) = rest(comp, app_id);
        Self {
            hue,
            y: (y + h / 2).min(H - 1),
            width: w,
        }
    }

    /// The same window, checked on the row of `other` instead of its own.
    fn on_row_of(self, other: &Self) -> Self {
        Self { y: other.y, ..self }
    }
}

/// Capture the move frame by frame: the moved windows are never cut short, and some frame shows
/// a neighbour cut short by them.
fn assert_moved_on_top(
    comp: &HeadlessCompositor,
    dir: &Frames,
    label: &str,
    clients: &mut [&mut Solid],
    moved: &[Watched],
    neighbours: &[Watched],
) {
    let mut overlapped = false;
    for i in 0..FRAMES {
        let frame = dir.capture(comp, &format!("{label}-{i:03}"));
        for m in moved {
            let run = longest_run(&frame, m.y, m.hue);
            assert!(
                run + SLACK >= m.width,
                "{label} frame {i}: the moved {:?} window shows only {run} of {} px on row {}: \
                 a window it passes is drawn over it",
                m.hue,
                m.width,
                m.y
            );
        }
        overlapped |= neighbours
            .iter()
            .any(|n| longest_run(&frame, n.y, n.hue) + SLACK < n.width);
        for c in clients.iter_mut() {
            c.step();
        }
        comp.tick_ms(16.0);
    }
    assert!(
        overlapped,
        "{label}: no frame shows the windows overlapping, so the check saw nothing"
    );
}

/// Where `MOVED_ON_TOP_FRAMES` keeps the frames for a look; without it they are not saved.
struct Frames(Option<PathBuf>);

impl Frames {
    fn capture(&self, comp: &HeadlessCompositor, name: &str) -> RgbaFrame {
        let frame = comp.capture();
        if let Some(dir) = &self.0 {
            frame.save_png(dir.join(format!("{name}.png"))).unwrap();
        }
        frame
    }
}

fn frames_dir() -> Frames {
    Frames(
        std::env::var_os("MOVED_ON_TOP_FRAMES")
            .map(|dir| PathBuf::from(dir).join(std::thread::current().name().unwrap_or("t"))),
    )
}

fn ok(comp: &HeadlessCompositor, cmd: &str) {
    let reply = comp.run_command(cmd);
    assert!(reply.contains("\"success\": true"), "{cmd}: {reply}");
}

/// The older window moves right across the newer one, which it is drawn below of when only the
/// order the windows were made in counts.
#[test]
fn a_window_moved_across_its_neighbour_is_drawn_above_it() {
    let comp = compositor();
    let dir = frames_dir();
    let mut a = Solid::open(&comp, "a", Hue::Red);
    let mut b = Solid::open(&comp, "b", Hue::Blue);
    settle(&comp, &mut [&mut a, &mut b]);
    ok(&comp, "[app_id=a] focus");
    settle(&comp, &mut [&mut a, &mut b]);
    let moved = [Watched::of(&comp, "a", Hue::Red)];
    let neighbours = [Watched::of(&comp, "b", Hue::Blue)];
    ok(&comp, "move right");
    assert_moved_on_top(
        &comp,
        &dir,
        "window",
        &mut [&mut a, &mut b],
        &moved,
        &neighbours,
    );
    // Moved back, it is on top again.
    settle(&comp, &mut [&mut a, &mut b]);
    let moved = [Watched::of(&comp, "a", Hue::Red)];
    let neighbours = [Watched::of(&comp, "b", Hue::Blue)];
    ok(&comp, "move left");
    assert_moved_on_top(
        &comp,
        &dir,
        "back",
        &mut [&mut a, &mut b],
        &moved,
        &neighbours,
    );
}

/// The window that only makes room is moved too, but the one the user moved stays on top: here
/// the newer window moves left, over the older one.
#[test]
fn the_window_that_makes_room_stays_below() {
    let comp = compositor();
    let dir = frames_dir();
    let mut a = Solid::open(&comp, "a", Hue::Red);
    let mut b = Solid::open(&comp, "b", Hue::Blue);
    settle(&comp, &mut [&mut a, &mut b]);
    ok(&comp, "[app_id=a] focus");
    ok(&comp, "move right");
    settle(&comp, &mut [&mut a, &mut b]);
    // Now b, at the left, moves right over a, which was moved last.
    ok(&comp, "[app_id=b] focus");
    settle(&comp, &mut [&mut a, &mut b]);
    let moved = [Watched::of(&comp, "b", Hue::Blue)];
    let neighbours = [Watched::of(&comp, "a", Hue::Red)];
    ok(&comp, "move right");
    assert_moved_on_top(
        &comp,
        &dir,
        "room",
        &mut [&mut a, &mut b],
        &moved,
        &neighbours,
    );
}

/// A container of two windows, one above the other, moves right across its neighbour: both of
/// its windows are on top, also `a`, which was made before the neighbour.
#[test]
fn a_moved_container_is_drawn_above_as_a_whole() {
    let comp = compositor();
    let dir = frames_dir();
    let mut a = Solid::open(&comp, "a", Hue::Red);
    let mut b = Solid::open(&comp, "b", Hue::Blue);
    settle(&comp, &mut [&mut a, &mut b]);
    ok(&comp, "[app_id=a] focus, splitv");
    let mut c = Solid::open(&comp, "c", Hue::Green);
    settle(&comp, &mut [&mut a, &mut c, &mut b]);
    let (ax, _, _, _) = rest(&comp, "a");
    let (cx, _, _, _) = rest(&comp, "c");
    let (bx, _, _, _) = rest(&comp, "b");
    assert!(
        ax == cx && bx > ax,
        "layout: a and c stacked on the left, b at the right: a {ax}, c {cx}, b {bx}"
    );
    ok(&comp, "[app_id=a] focus, focus parent");
    let moved = [
        Watched::of(&comp, "a", Hue::Red),
        Watched::of(&comp, "c", Hue::Green),
    ];
    // The middle row of `b` lies in the gap between `a` and `c`: look at it where they pass.
    let neighbours = [
        Watched::of(&comp, "b", Hue::Blue).on_row_of(&moved[0]),
        Watched::of(&comp, "b", Hue::Blue).on_row_of(&moved[1]),
    ];
    ok(&comp, "move right");
    assert_moved_on_top(
        &comp,
        &dir,
        "container",
        &mut [&mut a, &mut c, &mut b],
        &moved,
        &neighbours,
    );
}

/// Where the windows are drawn now, by the order they opened: `[x, y, w, h]`.
fn drawn(comp: &HeadlessCompositor) -> Vec<[f32; 4]> {
    let v: serde_json::Value = serde_json::from_str(&comp.inspect("overview")).expect("json");
    let mut windows: Vec<_> = v["windows"].as_array().expect("windows").iter().collect();
    windows.sort_by_key(|w| w["id"].as_u64());
    let rect = |w: &serde_json::Value| {
        [0, 1, 2, 3].map(|i| w["drawn"][i].as_f64().expect("a number") as f32)
    };
    windows.into_iter().map(rect).collect()
}

/// In each frame from now on `a`, which opened first, shows its colour over the whole width that it is
/// drawn with. Returns how many frames show it over `b`.
fn frames_with_a_in_front(
    comp: &HeadlessCompositor,
    dir: &Frames,
    label: &str,
    frames: usize,
    clients: &mut [&mut Solid],
) -> usize {
    let mut over = 0;
    for i in 0..frames {
        let frame = dir.capture(comp, &format!("{label}-{i:03}"));
        let at = drawn(comp);
        let (a, b) = (at[0], at[1]);
        let y = ((a[1] + a[3] / 2.0) as u32).min(H - 1);
        let run = longest_run(&frame, y, Hue::Red) as f32;
        let seen = (a[0] + a[2]).min(W as f32) - a[0].max(0.0);
        assert!(
            run + SLACK as f32 >= seen,
            "{label} frame {i}: a tile is drawn over {} of its {seen} px: a {a:?}, b {b:?}",
            seen - run
        );
        over += usize::from(a[0] + a[2] > b[0] + 30.0 && b[0] + b[2] > a[0] + 30.0);
        for c in clients.iter_mut() {
            c.step();
        }
        comp.tick_ms(16.0);
    }
    over
}

/// A floating window becomes a tile. Until it is in its place it is in front of the tile that makes
/// room for it, also when it floats again halfway.
#[test]
fn a_floating_window_that_becomes_a_tile_stays_in_front_until_it_is_there() {
    let comp = compositor();
    let dir = frames_dir();
    let mut a = Solid::open(&comp, "a", Hue::Red);
    let mut b = Solid::open(&comp, "b", Hue::Blue);
    settle(&comp, &mut [&mut a, &mut b]);
    ok(
        &comp,
        "[app_id=a] floating enable, move position 500 px 100 px",
    );
    settle(&comp, &mut [&mut a, &mut b]);
    let clients = &mut [&mut a, &mut b];
    ok(&comp, "[app_id=a] floating disable");
    let over = frames_with_a_in_front(&comp, &dir, "halfway", 5, clients);
    assert!(over > 0, "they never overlapped, so the check saw nothing");
    ok(&comp, "[app_id=a] floating enable");
    frames_with_a_in_front(&comp, &dir, "back", 5, clients);
    ok(&comp, "[app_id=a] floating disable");
    let over = frames_with_a_in_front(&comp, &dir, "down", FRAMES, clients);
    assert!(over > 0, "they never overlapped, so the check saw nothing");
}

/// Which surface the pointer is on, once it is at `(x, y)` and a frame shows it there.
fn pointed_at(comp: &HeadlessCompositor, x: f32, y: f32) -> Option<u64> {
    ok(comp, &format!("poise_motion_abs {x} {y}"));
    comp.tick_ms(0.0);
    let v: serde_json::Value = serde_json::from_str(&comp.inspect("input")).expect("json");
    v["pointer_focus_surface_id"].as_u64()
}

/// What the eye sees in front is what the pointer is on, also while the window goes down.
#[test]
fn the_pointer_is_on_the_window_that_comes_down_and_not_on_the_tile_below() {
    let comp = compositor();
    let mut a = Solid::open(&comp, "a", Hue::Red);
    let mut b = Solid::open(&comp, "b", Hue::Blue);
    settle(&comp, &mut [&mut a, &mut b]);
    ok(
        &comp,
        "focus_follows_mouse no; [app_id=a] floating enable, move position 500 px 100 px",
    );
    settle(&comp, &mut [&mut a, &mut b]);
    let middle = |r: [f32; 4]| (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    let (x, y) = middle(drawn(&comp)[0]);
    let on_a = pointed_at(&comp, x, y);
    assert!(on_a.is_some());
    ok(&comp, "[app_id=a] floating disable");
    let mut over = 0;
    for i in 0..FRAMES {
        for c in [&mut a, &mut b] {
            c.step();
        }
        comp.tick_ms(16.0);
        let at = drawn(&comp);
        let (left, right) = (
            at[0][0].max(at[1][0]),
            (at[0][0] + at[0][2]).min(at[1][0] + at[1][2]),
        );
        let (top, bottom) = (
            at[0][1].max(at[1][1]),
            (at[0][1] + at[0][3]).min(at[1][1] + at[1][3]),
        );
        if right - left < 30.0 || bottom - top < 30.0 {
            continue;
        }
        over += 1;
        let on = pointed_at(&comp, (left + right) / 2.0, (top + bottom) / 2.0);
        assert_eq!(on, on_a, "frame {i}: {at:?}");
    }
    assert!(over > 0, "they never overlapped, so the check saw nothing");
}

/// With reduced motion nothing is on its way: once the apps have drawn, each frame is the last one.
#[test]
fn with_reduced_motion_a_window_is_a_tile_at_once() {
    let comp = compositor();
    let mut a = Solid::open(&comp, "a", Hue::Red);
    let mut b = Solid::open(&comp, "b", Hue::Blue);
    ok(
        &comp,
        "poise_reduced_motion on; [app_id=a] floating enable, move position 500 px 100 px",
    );
    settle(&comp, &mut [&mut a, &mut b]);
    let before = drawn(&comp);
    ok(&comp, "[app_id=a] floating disable");
    let mut frames = Vec::new();
    for _ in 0..FRAMES {
        for c in [&mut a, &mut b] {
            c.step();
        }
        comp.tick_ms(16.0);
        frames.push(drawn(&comp));
    }
    let last = frames.last().expect("a frame").clone();
    assert_ne!(before, last);
    for (i, at) in frames.iter().enumerate() {
        assert!(*at == before || *at == last, "frame {i}: {at:?}");
    }
}

/// These tests read bare pixels ([`HeadlessCompositor::capture`]): they are the ones that
/// `poise_capture_png` saves.
#[test]
fn a_capture_without_png_has_the_same_pixels() {
    let comp = compositor();
    let mut a = Solid::open(&comp, "a", Hue::Red);
    settle(&comp, &mut [&mut a]);
    let bare = comp.capture();
    let dir = tempfile::tempdir().unwrap();
    let (png, _) = comp.capture_png(dir.path().join("a.png"));
    assert!(longest_run(&bare, H / 2, Hue::Red) > W / 2, "a shows");
    assert!(bare == png, "the bare pixels differ from the PNG's");
}
