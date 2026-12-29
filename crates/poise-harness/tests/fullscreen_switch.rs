//! Tier 3: panels while workspaces change places and one of them has something fullscreen. A panel
//! belongs to the screen: it stays where it is, and the fullscreen workspace slides or fades over
//! it, as a window that becomes fullscreen does.
//!
//! Every window, the bar and the wallpaper have a flat colour of their own.

use std::time::Duration;

use poise_config::{LookKind, PoiseConfig, WallpaperConfig};
use poise_harness::frame::near;
use poise_harness::{HeadlessCompositor, RecordedPointerEvent, WaylandTestClient};
use poise_render::{RendererPreference, RgbaFrame};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::Anchor;

const W: u32 = 640;
const H: u32 = 400;
const BAR_H: u32 = 24;
const RED: u32 = 0xFFC8_1E1E;
const GREEN: u32 = 0xFF1E_A01E;
const OLIVE: u32 = 0xFFA0_A01E;
const BAR: u32 = 0xFFE6_E61E;
const BLACK_80: u32 = 0xCC00_0000;

struct App {
    client: WaylandTestClient,
    argb: u32,
    drawn: (i32, i32),
}

impl App {
    fn draw(&mut self) {
        if self.argb >> 24 == 0xFF {
            let state = &self.client.state;
            let compositor = state.compositor.as_ref().expect("wl_compositor");
            let region = compositor.create_region(&self.client.queue.handle(), ());
            region.add(0, 0, i32::MAX, i32::MAX);
            let surface = state.surface.as_ref().expect("surface");
            surface.set_opaque_region(Some(&region));
        }
        self.client.commit_solid_shm_buffer(self.argb);
        self.drawn = self.client.state.last_configure_size.unwrap_or((128, 128));
    }

    fn turn(&mut self) {
        for _ in 0..2 {
            let _ = self.client.queue.roundtrip(&mut self.client.state);
        }
        let wanted = self.client.state.last_configure_size.unwrap_or((128, 128));
        if self.drawn != wanted || self.client.state.pending_configure_serial.is_some() {
            self.draw();
        }
    }
}

struct Desk {
    comp: HeadlessCompositor,
    bar: WaylandTestClient,
    apps: Vec<App>,
}

impl Desk {
    /// Workspace 1 with a red window, and workspaces 2 and 3 with a fullscreen one of colours
    /// `two` and `three`. The bar is above all, and workspace 1 shows.
    fn new(look: LookKind, two: u32, three: u32) -> Self {
        let top = Anchor::Top | Anchor::Left | Anchor::Right;
        Self::with_bar(look, two, three, top)
    }

    fn with_bar(look: LookKind, two: u32, three: u32, anchor: Anchor) -> Self {
        let mut config = PoiseConfig {
            xwayland: poise_config::XwaylandMode::Disable,
            wallpaper: WallpaperConfig {
                path: Some("#2828e6".into()),
                mode: "solid_color".to_string(),
            },
            ..PoiseConfig::default()
        };
        config.appearance.blur.enabled = false;
        config.appearance.look = look;
        let comp = HeadlessCompositor::start_with_renderer(W, H, config, RendererPreference::Gles);
        let across = anchor.contains(Anchor::Left | Anchor::Right);
        let mut bar = WaylandTestClient::connect(&comp.wayland_socket);
        bar.open_layer_surface_anchored(
            "bar",
            anchor,
            if across { 0 } else { BAR_H },
            if across { BAR_H } else { 0 },
            BAR_H as i32,
        );
        let (w, h) = if across { (W, BAR_H) } else { (BAR_H, H) };
        bar.state.last_configure_size = Some((w as i32, h as i32));
        bar.commit_solid_shm_buffer(BAR);
        let mut desk = Self {
            comp,
            bar,
            apps: Vec::new(),
        };
        for (ws, argb) in [("1", RED), ("2", two), ("3", three)] {
            desk.run(&format!("workspace {ws}"));
            desk.open(&format!("app{ws}"), argb);
            if ws != "1" {
                desk.run("fullscreen enable");
            }
            desk.settle();
        }
        desk.run("workspace 1");
        desk.settle();
        desk
    }

    fn open(&mut self, id: &str, argb: u32) {
        let mut client = WaylandTestClient::connect(&self.comp.wayland_socket);
        client.open_toplevel(id, id);
        let mut app = App {
            client,
            argb,
            drawn: (0, 0),
        };
        app.draw();
        self.apps.push(app);
        self.settle();
    }

    fn run(&self, cmd: &str) {
        let reply = self.comp.run_command(cmd);
        assert!(!reply.contains("\"success\": false"), "{cmd}: {reply}");
    }

    fn step(&mut self) {
        self.apps.iter_mut().for_each(App::turn);
        self.comp.tick_ms(16.0);
    }

    fn settle(&mut self) {
        for _ in 0..90 {
            self.step();
        }
    }

    fn film(&mut self, n: usize) -> Vec<RgbaFrame> {
        let shot = |d: &mut Self| {
            let frame = d.comp.capture();
            d.step();
            frame
        };
        (0..n).map(|_| shot(self)).collect()
    }

    /// Fingers that move by `dx` in each of `n` frames.
    fn drag(&mut self, dx: i32, n: usize) -> Vec<RgbaFrame> {
        let mut frames = Vec::new();
        for _ in 0..n {
            self.run(&format!("poise_gesture_update {dx} 0"));
            frames.extend(self.film(1));
        }
        frames
    }
}

/// The colours `at` in each frame, in a line for messages.
fn seen(frames: &[RgbaFrame], (x, y): (u32, u32)) -> Vec<[u8; 3]> {
    let px = |f: &RgbaFrame| f.pixel(x, y);
    frames
        .iter()
        .map(px)
        .map(|[r, g, b, _]| [r, g, b])
        .collect()
}

/// Where the bar is, in the middle of the output.
const MID: (u32, u32) = (W / 2, BAR_H / 2);
const OFF: [u8; 3] = [0x1E, 0xA0, 0x1E];
const ON: [u8; 3] = [0xE6, 0xE6, 0x1E];

fn is(px: [u8; 3], argb: u32) -> bool {
    near([px[0], px[1], px[2], 255], argb, 4)
}

/// `line` goes from `from` to `to`, one way in red, with no cut and nothing of the wallpaper.
fn assert_fades(label: &str, line: &[[u8; 3]], from: [u8; 3], to: [u8; 3]) {
    let close = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 4);
    assert!(close(line[0], from), "{label}: starts otherwise: {line:?}");
    assert!(
        close(line[line.len() - 1], to),
        "{label}: ends otherwise: {line:?}"
    );
    for pair in line.windows(2) {
        let (a, b) = (i32::from(pair[0][0]), i32::from(pair[1][0]));
        let way = (i32::from(to[0]) - i32::from(from[0])).signum();
        assert!((b - a) * way >= -2, "{label}: turns round: {line:?}");
        assert!((b - a).abs() < 45, "{label}: a cut: {line:?}");
    }
    assert!(
        line.iter().all(|c| c[2] < 0x28),
        "{label}: a hole: {line:?}"
    );
}

/// By key, IPC and a click in the bar: what comes fades in over the bar, and what goes away
/// uncovers it.
#[test]
fn by_key_the_fullscreen_workspace_covers_the_bar_and_uncovers_it() {
    let mut d = Desk::new(LookKind::Edge, GREEN, OLIVE);
    d.run("workspace 2");
    assert_fades("in", &seen(&d.film(60), MID), ON, OFF);
    d.run("workspace 1");
    assert_fades("out", &seen(&d.film(60), MID), OFF, ON);
    // A window that asks for attention there.
    d.run("[app_id=app2] focus");
    assert_fades("focus", &seen(&d.film(60), MID), ON, OFF);
}

/// Every panel, at a scale between two pixels too.
#[test]
fn a_bar_and_a_dock_at_scale_one_and_a_half() {
    let mut d = Desk::new(LookKind::Edge, GREEN, OLIVE);
    d.run("output HEADLESS-1 scale 1.5");
    let mut dock = WaylandTestClient::connect(&d.comp.wayland_socket);
    dock.open_layer_surface_anchored("dock", Anchor::Bottom, 200, BAR_H, 0);
    dock.state.last_configure_size = Some((200, BAR_H as i32));
    dock.commit_solid_shm_buffer(BAR);
    d.settle();
    for (ws, from, to) in [("2", ON, OFF), ("1", OFF, ON)] {
        d.run(&format!("workspace {ws}"));
        let frames = d.film(60);
        let (w, h) = (frames[0].width, frames[0].height);
        for (panel, at) in [("bar", (w / 2, 10)), ("dock", (w / 2, h - 10))] {
            assert_fades(&format!("{panel} to {ws}"), &seen(&frames, at), from, to);
        }
    }
}

/// Called back on its way, it goes on from where it is.
#[test]
fn turned_round_on_the_way_nothing_jumps() {
    for turn in [2, 6, 14] {
        let mut d = Desk::new(LookKind::Edge, GREEN, OLIVE);
        d.run("workspace 2");
        let mut frames = d.film(turn);
        d.run("workspace 1");
        frames.extend(d.film(60));
        let line = seen(&frames, MID);
        let jump = line.windows(2).map(|p| p[0][0].abs_diff(p[1][0])).max();
        assert!(jump < Some(45), "turned at {turn}: {line:?}");
        assert!(
            line.iter().all(|c| c[2] < 0x28),
            "turned at {turn}: {line:?}"
        );
        assert!(is(line[line.len() - 1], BAR), "turned at {turn}: {line:?}");
    }
}

/// Between two of them the bar stays away.
#[test]
fn from_fullscreen_to_fullscreen_the_bar_does_not_show() {
    let mut d = Desk::new(LookKind::Edge, GREEN, OLIVE);
    d.run("workspace 2");
    d.settle();
    let check = |label: &str, frames: &[RgbaFrame]| {
        let line = seen(frames, MID);
        // Olive has less red than the bar, and so has all between green and olive.
        assert!(line.iter().all(|c| c[0] <= 0xA4), "{label}: {line:?}");
    };
    for (label, cmd) in [("there", "workspace 3"), ("back", "workspace 2")] {
        d.run(cmd);
        check(label, &d.film(60));
    }
    d.run("poise_gesture_begin swipe 4");
    check("swipe", &d.drag(-50, 10));
    d.run("poise_gesture_end");
    check("let go", &d.film(60));
}

/// How far the olive or green workspace has come in from the right, in the row of the bar: all
/// left of it is the bar, in full.
fn edge(frame: &RgbaFrame, argb: u32) -> u32 {
    let y = BAR_H / 2;
    let at = (0..W)
        .find(|&x| !near(frame.pixel(x, y), BAR, 4))
        .unwrap_or(W);
    for x in at + 2..W {
        assert!(
            near(frame.pixel(x, y), argb, 4),
            "{:?} at {x}",
            frame.pixel(x, y)
        );
    }
    at
}

fn swipe(look: LookKind) {
    let mut d = Desk::new(look, GREEN, OLIVE);
    d.run("poise_gesture_begin swipe 4");
    for i in 1..=9 {
        let frames = d.drag(-60, 1);
        d.step();
        assert_eq!(edge(&frames[0], GREEN), W - 60 * i, "step {i}");
    }
    // Back, and over again: it turns round with the fingers.
    for i in (3..9).rev() {
        let frames = d.drag(60, 1);
        assert_eq!(edge(&frames[0], GREEN), W - 60 * i, "back at {i}");
    }
    d.run("poise_gesture_end cancel");
    let line: Vec<u32> = d.film(60).iter().map(|f| edge(f, GREEN)).collect();
    assert!(line.is_sorted(), "cancelled: {line:?}");
    assert_eq!(line.last(), Some(&W));

    d.run("poise_gesture_begin swipe 4");
    d.drag(-80, 5);
    d.run("poise_gesture_end");
    let line: Vec<u32> = d.film(60).iter().map(|f| edge(f, GREEN)).collect();
    assert!(line.is_sorted_by(|a, b| a >= b), "thrown: {line:?}");
    assert_eq!(line.last(), Some(&0));

    // And it uncovers the bar the same way.
    d.run("poise_gesture_begin swipe 4");
    for i in 1..=6 {
        let frame = &d.drag(60, 1)[0];
        let at = (0..W).find(|&x| near(frame.pixel(x, BAR_H / 2), GREEN, 4));
        assert_eq!(at, Some(60 * i), "out, step {i}");
        assert!(near(frame.pixel(60 * i - 2, BAR_H / 2), BAR, 4));
    }
}

#[test]
fn under_the_fingers_it_slides_over_the_bar() {
    swipe(LookKind::Edge);
}

#[test]
fn under_the_fingers_it_slides_over_the_bar_in_the_retro_look() {
    swipe(LookKind::Retro);
}

/// The normal workspace goes below a bar at the side while the fullscreen one comes above it.
#[test]
fn a_bar_at_the_side_is_over_one_workspace_and_under_the_other() {
    let left = Anchor::Top | Anchor::Left | Anchor::Bottom;
    let mut d = Desk::with_bar(LookKind::Edge, GREEN, OLIVE, left);
    d.run("poise_gesture_begin swipe 4");
    for (i, frame) in d.drag(-70, 8).iter().enumerate() {
        let px = frame.pixel(BAR_H / 2, H / 2);
        assert!(near(px, BAR, 4), "step {i}: {px:?}");
    }
    d.run("poise_gesture_end");
    let line = seen(&d.film(60), (BAR_H / 2, H / 2));
    assert!(
        line.iter().all(|c| is(*c, BAR) || is(*c, GREEN)),
        "{line:?}"
    );
    assert!(is(line[59], GREEN));
}

/// Through a translucent window the bar is seen until all of it is covered. Then it fades, and it
/// is back as softly.
#[test]
fn a_see_through_window_does_not_show_the_bar_at_rest() {
    let mut d = Desk::new(LookKind::Edge, BLACK_80, OLIVE);
    let check = |label: &str, frames: &[RgbaFrame], rest: bool| {
        let line = seen(frames, MID);
        let jump = line.windows(2).map(|p| p[0][0].abs_diff(p[1][0])).max();
        assert!(jump < Some(45), "{label}: {line:?}");
        let last = line[line.len() - 1];
        assert_eq!(last[0] > 0x20, rest, "{label}: {line:?}");
    };
    d.run("workspace 2");
    check("in", &d.film(60), false);
    d.run("workspace 1");
    check("out", &d.film(60), true);
    d.run("workspace 2");
    d.settle();
    d.run("poise_gesture_begin swipe 4");
    let line = seen(&d.drag(20, 12), (W - 20, BAR_H / 2));
    // Black at 80 % over the bar: it is there again, below the window.
    assert!(line[0][0] < 0x18 && line[11][0] > 0x2A, "{line:?}");
    d.run("poise_gesture_end cancel");
    let line = seen(&d.film(60), MID);
    assert!(line[59][0] < 0x18, "{line:?}");
}

/// The gaps of a fullscreen group show the wallpaper, not the bar.
#[test]
fn the_gaps_of_a_fullscreen_group_do_not_show_the_bar() {
    let mut d = Desk::new(LookKind::Edge, GREEN, OLIVE);
    d.run("gaps inner all set 20; workspace 4");
    d.open("left", RED);
    d.open("right", RED);
    d.run("focus parent; fullscreen enable");
    d.settle();
    let gap = d.comp.capture().pixel(W / 2, BAR_H / 2);
    assert!(gap[2] > 0xD0, "no gap to look through: {gap:?}");
    d.run("workspace 1");
    let line = seen(&d.film(60), MID);
    assert!(is(line[59], BAR), "{line:?}");
    d.run("workspace 4");
    let line = seen(&d.film(60), MID);
    assert!(is(line[0], BAR) && line[59][2] > 0xD0, "{line:?}");
    assert!(
        line.windows(2).all(|p| p[0][0].abs_diff(p[1][0]) < 70),
        "{line:?}"
    );
}

/// A picture that shrinks off the bar, and grows over it.
fn through_pictures(look: LookKind, open: &[&str], close: &str) {
    let mut d = Desk::new(look, GREEN, OLIVE);
    for ws in ["3", "2"] {
        d.run(&format!("workspace {ws}"));
        d.settle();
    }
    open.iter().for_each(|cmd| d.run(cmd));
    let out = d.film(60);
    assert!(is(seen(&out, MID)[59], BAR), "the bar is there to use");
    d.run(close);
    let back = d.film(60);
    let last = seen(&back, MID)[59];
    assert!(!is(last, BAR), "covered again: {last:?}");
    if look == LookKind::Retro {
        return;
    }
    // Part of its height is covered on the way: it is neither cut off nor on top.
    for (label, frames) in [("open", out), ("close", back)] {
        let half = frames
            .iter()
            .any(|f| near(f.pixel(W / 2, 0), BAR, 4) && !near(f.pixel(W / 2, BAR_H - 2), BAR, 4));
        assert!(half, "{label}: the bar comes or goes at once");
    }
}

#[test]
fn the_overview_uncovers_the_bar_and_covers_it_again() {
    through_pictures(LookKind::Edge, &["poise_overview"], "poise_overview");
}

#[test]
fn the_overview_in_the_retro_look_has_the_bar() {
    through_pictures(LookKind::Retro, &["poise_overview"], "poise_overview");
}

#[test]
fn the_switcher_uncovers_the_bar_and_covers_it_again() {
    let open = ["poise_key 125 1", "poise_workspace_switcher next"];
    // To workspace 3, which is fullscreen too.
    through_pictures(LookKind::Edge, &open, "poise_key 125 0");
}

/// Only the screen that switches changes.
#[test]
fn a_bar_on_another_screen_stays_as_it_is() {
    let mut d = Desk::new(LookKind::Edge, GREEN, OLIVE);
    d.run("poise_add_virtual_output TEST-2 640 400");
    d.run("focus output TEST-2");
    for ws in ["7", "8"] {
        d.run(&format!("workspace {ws}"));
        d.open(&format!("app{ws}"), if ws == "7" { RED } else { OLIVE });
    }
    d.run("fullscreen enable");
    d.settle();
    d.run("workspace 7");
    d.settle();
    // A picture is of the screen with the focus, so that goes over while the other one switches.
    let check = |label: &str, frames: &[RgbaFrame]| {
        let line = seen(frames, (W - 4, BAR_H / 2));
        assert!(line.iter().all(|c| is(*c, BAR)), "{label}: {line:?}");
    };
    d.run("workspace 8; focus output HEADLESS-1");
    check("by key", &d.film(40));
    d.run("focus output TEST-2");
    d.run("poise_gesture_begin swipe 4");
    d.drag(60, 3);
    d.run("focus output HEADLESS-1");
    check("by swipe", &d.drag(60, 5));
}

/// A workspace that goes to another screen flies over the fullscreen one it takes the place of.
#[test]
fn a_workspace_moved_to_a_screen_flies_over_what_is_fullscreen_there() {
    let mut d = Desk::new(LookKind::Edge, GREEN, OLIVE);
    d.run("poise_add_virtual_output TEST-2 640 400");
    d.run("focus output TEST-2");
    d.run("workspace 8");
    d.open("app8", OLIVE);
    d.run("fullscreen enable; focus output HEADLESS-1");
    d.settle();
    d.run("move workspace to output TEST-2");
    let line = seen(&d.film(60), (W / 2, H / 2));
    let there = line.iter().position(|c| c[1] < 0x60).expect("it arrives");
    assert!(there > 0, "it is there at once: {line:?}");
    assert!(line[there + 1..].iter().all(|c| is(*c, RED)), "{line:?}");
}

/// Without motion a switch is one frame, and a swipe still follows the fingers.
#[test]
fn with_reduced_motion_the_bar_goes_in_one_frame() {
    let mut d = Desk::new(LookKind::Edge, GREEN, OLIVE);
    d.run("poise_reduced_motion on");
    d.settle();
    for (cmd, argb) in [
        ("workspace 2", GREEN),
        ("workspace 3", OLIVE),
        ("workspace 1", BAR),
    ] {
        let before = seen(&d.film(1), MID)[0];
        d.run(cmd);
        let line = seen(&d.film(20), MID);
        assert!(
            line.iter().all(|c| *c == before || is(*c, argb)),
            "{cmd}: {line:?}"
        );
        assert!(is(line[2], argb), "{cmd}: {line:?}");
    }
    d.run("poise_gesture_begin swipe 4");
    let frames = d.drag(-60, 4);
    assert_eq!(edge(&frames[3], GREEN), W - 240);
}

fn enters(client: &mut WaylandTestClient) -> bool {
    let _ = client.queue.roundtrip(&mut client.state);
    let events = &client.state.pointer_events;
    events
        .iter()
        .any(|e| matches!(e, RecordedPointerEvent::Enter { .. }))
}

/// As with the toggle: input goes by where the user goes, from the first frame.
#[test]
fn a_bar_on_its_way_out_takes_no_input_and_one_on_its_way_in_does() {
    let mut d = Desk::new(LookKind::Edge, GREEN, OLIVE);
    let point = |d: &mut Desk, ws: &str| {
        d.run("poise_motion_abs 300 200");
        d.step();
        d.run(&format!("workspace {ws}"));
        d.film(3);
        d.bar.clear_input_events();
        d.run("poise_motion_abs 300 10");
        d.run("poise_motion_abs 301 10");
        d.step();
        enters(&mut d.bar)
    };
    assert!(!point(&mut d, "2"), "on its way out");
    d.settle();
    assert!(point(&mut d, "1"), "on its way in");
}

/// Once the switch is over the bar is out of the picture and asked for nothing, and no app was
/// told another size on the way.
#[test]
fn at_rest_nothing_is_left_of_the_bar() {
    let mut d = Desk::new(LookKind::Edge, GREEN, OLIVE);
    let configures = |d: &Desk| -> Vec<_> {
        let apps = d.apps.iter();
        apps.map(|a| a.client.state.last_configure_size).collect()
    };
    let before = configures(&d);
    d.run("workspace 2");
    d.settle();
    assert_eq!(configures(&d), before);
    d.bar.request_frame();
    let _ = d.bar.queue.roundtrip(&mut d.bar.state);
    assert_eq!(
        d.bar.frames_after(Duration::from_millis(80)),
        0,
        "a hidden bar draws"
    );
}
