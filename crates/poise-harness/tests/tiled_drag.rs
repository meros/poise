//! Tier 3: a tile dragged with the mouse (docs/internals/LAYOUT_ENGINE.md), with real clients: the copy is
//! under the pointer in every frame, no client hears of the drag before the drop, and whatever
//! ends it early leaves everything as it was.

use std::time::Duration;

use poise_config::{PoiseConfig, XwaylandMode};
use poise_harness::hosted::HostedDesk;
use poise_harness::input_client::InputTestClient;
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use serde_json::Value;

const W: f64 = 1280.0;
const BTN_LEFT: u32 = 0x110;
const KEY_ESC: u32 = 1;
const KEY_A: u32 = 30;
/// evdev's left Super key, the default `floating_modifier`.
const KEY_SUPER: u32 = 125;

/// Sizes a client was asked for, and the buttons and keys it got.
type Told = (usize, usize, usize);

struct Desk {
    comp: HeadlessCompositor,
    apps: Vec<InputTestClient>,
}

impl Desk {
    /// Tiles beside each other, the last one focused. Animations are on, as in a session.
    fn new(tiles: usize) -> Self {
        let config = PoiseConfig {
            xwayland: XwaylandMode::Disable,
            ..PoiseConfig::default()
        };
        let mut desk = Self {
            comp: HeadlessCompositor::start_with_manual_clock(1280, 720, config),
            apps: Vec::new(),
        };
        for i in 0..tiles {
            let mut app = InputTestClient::connect(&desk.comp.wayland_socket);
            app.open_toplevel(&format!("w{i}"));
            app.bind_pointer();
            app.bind_keyboard();
            desk.apps.push(app);
            desk.settle();
        }
        desk
    }

    fn settle(&mut self) {
        for _ in 0..80 {
            for app in &mut self.apps {
                app.roundtrip();
            }
            self.comp.tick_ms(16.0);
        }
    }

    fn run(&self, command: &str) {
        let reply = self.comp.run_command(command);
        assert!(reply.contains("\"success\": true"), "{command}: {reply}");
    }

    /// The pointer goes to `at`, and a frame shows it.
    fn to(&self, at: (f64, f64)) {
        self.comp
            .run_command(&format!("poise_motion_abs {} {}", at.0, at.1));
        self.comp.tick_ms(0.0);
    }

    fn key(&self, key: u32, pressed: bool) {
        let pressed = u8::from(pressed);
        self.comp.run_command(&format!("poise_key {key} {pressed}"));
    }

    fn button(&self, pressed: bool) {
        let pressed = u8::from(pressed);
        self.comp
            .run_command(&format!("poise_button {BTN_LEFT} {pressed}"));
    }

    /// Super and the left button at `at`.
    fn grab(&self, at: (f64, f64)) {
        self.to(at);
        self.key(KEY_SUPER, true);
        self.button(true);
        self.key(KEY_SUPER, false);
    }

    /// Each window as drawn now, in the order they opened: `[x, y, w, h]`.
    fn drawn(&self) -> Vec<[f64; 4]> {
        let v: Value = serde_json::from_str(&self.comp.inspect("overview")).expect("json");
        let mut windows: Vec<_> = v["windows"].as_array().expect("windows").iter().collect();
        windows.sort_by_key(|w| w["id"].as_u64());
        let rect = |w: &Value| [0, 1, 2, 3].map(|i| w["drawn"][i].as_f64().expect("a number"));
        windows.into_iter().map(rect).collect()
    }

    /// The tree with its rects and its focus.
    fn tree(&self) -> String {
        format!("{:?}", self.comp.get_tree())
    }

    fn assert_as(&mut self, (rest, tree, told): &(Vec<[f64; 4]>, String, Vec<Told>)) {
        assert_eq!(&self.told(), told, "no client was told anything");
        assert_close(&self.drawn(), rest);
        let now = self.tree();
        let at = now.bytes().zip(tree.bytes()).position(|(a, b)| a != b);
        let part = |s: &str, at: usize| s[at.saturating_sub(60)..s.len().min(at + 60)].to_owned();
        assert!(
            at.is_none(),
            "the tree differs: {:?}, was {:?}",
            part(&now, at.unwrap_or(0)),
            part(tree, at.unwrap_or(0))
        );
    }

    /// What the clients were told: sizes asked for, buttons and keys.
    fn told(&mut self) -> Vec<Told> {
        let count = |app: &mut InputTestClient| {
            app.roundtrip();
            let s = &app.state;
            // The modifier itself is the client's too, as in sway.
            let keys = s.keys.iter().filter(|k| k.0 != KEY_SUPER).count();
            (s.configure_count, s.buttons.len(), keys)
        };
        self.apps.iter_mut().map(count).collect()
    }
}

/// The same places, but for what is left of a spring at rest.
fn assert_close(a: &[[f64; 4]], b: &[[f64; 4]]) {
    let mut both = a.iter().flatten().zip(b.iter().flatten());
    let close = a.len() == b.len() && both.all(|(a, b)| (a - b).abs() < 0.1);
    assert!(close, "{a:?}, not {b:?}");
}

fn middle(r: [f64; 4]) -> (f64, f64) {
    (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
}

fn between(from: (f64, f64), to: (f64, f64), steps: u32) -> impl Iterator<Item = (f64, f64)> {
    (1..=steps).map(move |i| {
        let t = f64::from(i) / f64::from(steps);
        (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t)
    })
}

#[test]
fn the_copy_is_under_the_pointer_in_every_frame_on_both_outputs() {
    let mut d = Desk::new(2);
    d.run("poise_add_virtual_output TEST-2 1920 1080");
    d.run("output HEADLESS-1 pos 0 0");
    d.run(&format!("output TEST-2 scale 1.5 pos {W} 0"));
    d.settle();
    let rest = d.drawn();
    let [x, y, w, h] = rest[1];
    // A quarter into the window.
    let grip = (x + w / 4.0, y + h / 4.0);
    let told = d.told();
    d.grab(grip);
    assert_close(&d.drawn(), &rest);
    let mut at = grip;
    for (to, steps) in [
        ((900.0, 400.0), 6),
        ((903.0, 398.0), 30),
        ((1900.0, 330.0), 20),
        ((300.0, 300.0), 12),
        ((1600.0, 300.0), 40),
    ] {
        for p in between(at, to, steps) {
            d.to(p);
            let now = d.drawn();
            let [x, y, w, h] = now[1];
            let off = (x + w / 4.0 - p.0, y + h / 4.0 - p.1);
            assert!(
                off.0.hypot(off.1) < 1.5,
                "{off:?} from the pointer at {p:?}: {now:?}"
            );
            assert_close(&now[..1], &rest[..1]);
            d.comp.tick_ms(8.0);
        }
        at = to;
    }
    assert!((d.drawn()[1][2] / w - 0.55).abs() < 0.01, "a small copy");
    assert_eq!(d.told(), told, "no client was told anything");

    // On the empty workspace of the other output it lands alone, and each window whose size
    // changed is asked for its new one once.
    d.button(false);
    d.settle();
    let now = d.drawn();
    assert!(now[1][0] >= W, "it landed there: {now:?}");
    assert!(now[0][2] > rest[0][2] * 1.8, "and left its room: {now:?}");
    let after = d.told();
    for (app, (was, is)) in d.apps.iter().zip(told.iter().zip(&after)) {
        assert!(app.state.configure_size.is_some());
        assert_eq!((is.1, is.2), (was.1, was.2), "no button and no key");
    }
    d.run("poise_undo");
    d.settle();
    let undone = d.drawn();
    assert!(undone[1][0] < W, "one step back: {undone:?}");
}

/// A step of the carried copy changes its view alone, and the scene patches its paint order there
/// instead of walking the desktop (the drag shortcut). The counter is
/// process-wide, and nextest runs each test in a process of its own.
#[test]
fn a_carried_tile_step_patches_the_paint_order_and_the_graph() {
    use std::sync::atomic::Ordering;
    // Three tiles: a paint order of one or two windows compiles its graph in full, which is faster.
    let d = Desk::new(3);
    let [x, y, w, h] = d.drawn()[1];
    let grip = (x + w / 4.0, y + h / 4.0);
    d.grab(grip);
    // The copy is made and shrinks at first, which takes full passes.
    let mut at = grip;
    for p in between(at, (600.0, 300.0), 30) {
        d.to(p);
        d.comp.tick_ms(16.0);
        at = p;
    }
    for _ in 0..30 {
        d.comp.tick_ms(16.0);
    }
    let before = poise_backend::counters::PAINT_PATCHES.load(Ordering::Relaxed);
    let graphs_before = poise_backend::counters::GRAPH_PATCHES.load(Ordering::Relaxed);
    let steps = 40_u32;
    for p in between(at, (900.0, 420.0), steps) {
        d.to(p);
        d.comp.tick_ms(16.0);
    }
    let patched = poise_backend::counters::PAINT_PATCHES.load(Ordering::Relaxed) - before;
    assert!(
        patched >= u64::from(steps) * 9 / 10,
        "{patched} of {steps} steps of the copy patched the paint order"
    );
    // The render graph follows by a patch too, unless culling or a blur changes with the step.
    let graphs = poise_backend::counters::GRAPH_PATCHES.load(Ordering::Relaxed) - graphs_before;
    assert!(
        graphs >= u64::from(steps) * 8 / 10,
        "{graphs} of {steps} steps of the copy patched the render graph"
    );
}

#[test]
fn a_press_without_motion_changes_nothing_and_no_client_hears_of_it() {
    let mut d = Desk::new(2);
    let before = (d.drawn(), d.tree(), d.told());
    let rest = before.0.clone();
    d.grab(middle(rest[1]));
    d.settle();
    assert_close(&d.drawn(), &rest);
    d.button(false);
    d.settle();
    d.assert_as(&before);
}

/// The keyboard moved the focus away while the pointer rested on the window. The hand is still,
/// trembles, or carries the window and lets it go over its own place.
#[test]
fn a_tile_let_go_where_it_was_has_the_focus() {
    for moved in [0.0, 1.0, 40.0] {
        let mut d = Desk::new(2);
        let rest = d.drawn();
        let at = middle(rest[1]);
        d.to(at);
        d.run("focus left");
        d.settle();
        let focused = |d: &Desk| [0, 1].map(|i: usize| d.apps[i].state.keyboard_focused);
        assert_eq!(focused(&d), [true, false]);
        let buttons = |d: &mut Desk| d.told().iter().map(|t| t.1).sum::<usize>();
        let before = buttons(&mut d);

        d.key(KEY_SUPER, true);
        d.button(true);
        d.to((at.0 + moved, at.1));
        d.settle();
        let small = d.drawn()[1][2] < rest[1][2] * 0.9;
        assert_eq!(small, moved > 4.0, "{moved} px: picked up?");
        assert_eq!(focused(&d), [true, false], "not before the release");
        d.button(false);
        d.key(KEY_SUPER, false);
        d.settle();
        assert_eq!(focused(&d), [false, true], "{moved} px");
        assert_close(&d.drawn(), &rest);
        assert_eq!(buttons(&mut d), before, "the click is not the client's");
    }
}

/// The output that the carried window is over goes, with the window's own place on it: nothing
/// stays small, and the drag can end.
#[test]
fn an_output_that_goes_leaves_no_copy_behind() {
    for from_second in [false, true] {
        let mut d = Desk::new(2);
        d.run("poise_add_virtual_output TEST-2 1920 1080");
        d.run("output HEADLESS-1 pos 0 0");
        d.run(&format!("output TEST-2 scale 1.5 pos {W} 0"));
        if from_second {
            d.run("move container to output TEST-2");
        }
        d.settle();
        let at = middle(d.drawn()[1]);
        assert_eq!(at.0 > W, from_second);
        d.grab(at);
        d.to((1700.0, 300.0));
        d.settle();
        d.run("poise_remove_virtual_output TEST-2");
        d.settle();
        d.button(false);
        d.settle();
        if from_second {
            // Its workspace came along, and is behind the other one.
            d.run("[title=\"^w0$\"] focus");
            d.run("[title=\"^w1$\"] move container to workspace current");
            d.settle();
        }
        let now = d.drawn();
        assert!(
            now.iter()
                .all(|r| r[0] + r[2] <= W && r[3] > 340.0 && r[2] > 300.0),
            "both on the output that is left: {now:?}"
        );
        assert!(now[0][0] != now[1][0] || now[0][1] != now[1][1], "{now:?}");
        // The next drag works.
        d.grab(middle(now[1]));
        d.to(middle(now[0]));
        d.settle();
        assert!((d.drawn()[1][2] / now[1][2] - 0.55).abs() < 0.01, "a copy");
        d.button(false);
        d.settle();
        assert_close(&d.drawn(), &[now[1], now[0]]);
    }
}

#[test]
fn escape_gives_the_tile_back_and_is_not_passed_on() {
    let mut d = Desk::new(2);
    let before = (d.drawn(), d.tree(), d.told());
    let (rest, _, told) = before.clone();
    d.grab(middle(rest[1]));
    for p in between(middle(rest[1]), middle(rest[0]), 10) {
        d.to(p);
        d.comp.tick_ms(8.0);
    }
    assert_ne!(d.drawn()[1], rest[1], "carried");
    d.key(KEY_ESC, true);
    d.key(KEY_ESC, false);
    d.settle();
    assert_close(&d.drawn(), &rest);
    // The button is still down, and comes up later.
    d.to(middle(rest[1]));
    d.button(false);
    d.settle();
    d.assert_as(&before);
    // The keyboard works as before.
    d.key(KEY_A, true);
    d.key(KEY_A, false);
    d.settle();
    assert_eq!(d.told()[1].2, told[1].2 + 2, "a and its release");
}

#[test]
fn a_centre_drop_swaps_and_an_edge_drop_goes_beside() {
    let mut d = Desk::new(3);
    let rest = d.drawn();
    d.grab(middle(rest[2]));
    d.to(middle(rest[0]));
    d.button(false);
    d.settle();
    let now = d.drawn();
    assert_close(&now, &[rest[2], rest[1], rest[0]]);
    // To the lower part of the middle one: below it.
    let [x, y, w, h] = now[1];
    d.grab(middle(now[2]));
    d.to((x + w / 2.0, y + h * 0.9 - 30.0));
    d.button(false);
    d.settle();
    let now = d.drawn();
    assert!(now[2][1] > now[1][1] + now[1][3], "below it: {now:?}");
    assert!((now[2][0] - now[1][0]).abs() < 1.0, "{now:?}");
}

#[test]
fn a_window_that_closes_ends_the_drag_or_only_takes_its_target() {
    let mut d = Desk::new(3);
    let rest = d.drawn();
    d.grab(middle(rest[2]));
    d.to(middle(rest[0]));
    d.comp.tick_ms(16.0);
    // The target goes: whatever is there then is the target.
    drop(d.apps.remove(0));
    d.settle();
    assert_eq!(d.drawn().len(), 2);
    let copy = d.drawn()[1];
    let (x, y) = middle(copy);
    let at = middle(rest[0]);
    assert!(
        (x - at.0).abs() < 2.0 && (y - at.1).abs() < 2.0,
        "still held"
    );
    // The window itself goes.
    drop(d.apps.pop());
    d.settle();
    let left = d.drawn();
    assert_eq!(left.len(), 1);
    assert!(
        left[0][2] > W * 0.9,
        "the last one has all the room: {left:?}"
    );
    let buttons = d.told()[0].1;
    d.button(false);
    d.settle();
    assert_close(&d.drawn(), &left);
    assert_eq!(
        d.told()[0].1,
        buttons,
        "the drag's release is not the client's"
    );
}

#[test]
fn the_copy_stays_under_the_pointer_over_a_workspace_switch_and_lands_there() {
    let mut d = Desk::new(2);
    let rest = d.drawn();
    d.grab(middle(rest[1]));
    let at = (400.0, 300.0);
    d.to(at);
    d.settle();
    d.run("workspace 2");
    d.settle();
    let (x, y) = middle(d.drawn()[1]);
    assert!((x - at.0).abs() < 2.0 && (y - at.1).abs() < 2.0, "{x} {y}");
    d.button(false);
    d.settle();
    let [_, _, w, h] = d.drawn()[1];
    assert!(w > W * 0.9 && h > 600.0, "alone on workspace 2");
    let here = d.comp.get_workspaces();
    assert!(here.iter().any(|w| w.name == "2" && w.focused), "{here:?}");
}

/// The session is locked, and unlocked again; `during` runs behind the lock.
fn lock_for_a_while(d: &mut Desk, during: impl FnOnce(&Desk)) {
    let mut locker = WaylandTestClient::connect(&d.comp.wayland_socket);
    let qh = locker.queue.handle();
    let state = &mut locker.state;
    let lock = state.session_lock_mgr.as_ref().expect("lock").lock(&qh, ());
    let wait = |locker: &mut WaylandTestClient| {
        for _ in 0..20 {
            locker.pump(Duration::from_millis(5));
            d.comp.tick_ms(16.0);
        }
    };
    wait(&mut locker);
    during(d);
    lock.unlock_and_destroy();
    wait(&mut locker);
    d.settle();
}

#[test]
fn a_lock_gives_a_floating_window_back() {
    let mut d = Desk::new(2);
    d.run("floating enable; resize set 400 300; move position 100 100");
    d.settle();
    let rest = d.drawn();
    let at = middle(rest[1]);
    d.grab(at);
    d.to((at.0 + 300.0, at.1 + 200.0));
    d.comp.tick_ms(16.0);
    assert!((d.drawn()[1][0] - rest[1][0]).abs() > 200.0);
    lock_for_a_while(&mut d, |d| d.button(false));
    assert_close(&d.drawn(), &rest);
}

#[test]
fn a_lock_gives_the_tile_back() {
    let mut d = Desk::new(2);
    let start = d.told();
    lock_for_a_while(&mut d, |_| ());
    let before = (d.drawn(), d.tree(), d.told());
    let rest = before.0.clone();

    d.grab(middle(rest[1]));
    d.to(middle(rest[0]));
    d.comp.tick_ms(16.0);
    lock_for_a_while(&mut d, |d| {
        d.button(false);
        // Else the focus follows it to the other window at the unlock.
        d.to(middle(rest[1]));
    });
    assert_close(&d.drawn(), &rest);
    // The clients hear of the lock as they do without a drag, and of nothing else.
    let more = |from: &[Told], to: &[Told]| -> Vec<usize> {
        from.iter().zip(to).map(|(a, b)| b.0 - a.0).collect()
    };
    let after = d.told();
    assert_eq!(more(&before.2, &after), more(&start, &before.2));
    assert_eq!(d.tree(), before.1);
}

/// Poise is replaced in the middle of a drag: the tile is where it was, and nothing is held.
#[test]
fn a_live_switch_gives_the_tile_back() {
    let desk = HostedDesk::start();
    let mut apps = Vec::new();
    for name in ["one", "two"] {
        let mut app = InputTestClient::connect(&desk.wayland_socket);
        app.open_toplevel(name);
        app.roundtrip();
        apps.push(app);
    }
    std::thread::sleep(Duration::from_millis(400));
    let before = desk.windows();
    let [x, y, w, h] = before[1].2.map(|v| v as f64);
    let (x, y) = (x + w / 2.0, y + h / 2.0);
    let send = |line: String| desk.command(&line);
    send(format!("poise_motion_abs {x} {y}"));
    send(format!("poise_key {KEY_SUPER} 1"));
    send(format!("poise_button {BTN_LEFT} 1"));
    send(format!("poise_key {KEY_SUPER} 0"));
    send(format!("poise_motion_abs {} {y}", x - 200.0));
    std::thread::sleep(Duration::from_millis(100));
    desk.kill_and_wait();
    send(format!("poise_button {BTN_LEFT} 0"));
    send(format!("poise_motion_abs {x} {y}"));
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(desk.windows(), before);
    // Drawn there at full size too: nothing stays a copy.
    let v: Value = serde_json::from_str(&desk.inspect("overview")).expect("json");
    for shown in v["windows"].as_array().expect("windows") {
        let width = shown["drawn"][2].as_f64().expect("a number");
        assert!(
            (width - w).abs() < 20.0,
            "{shown}, and its place is {w} wide"
        );
    }
    for app in &mut apps {
        app.roundtrip();
    }
}

/// A tile goes to the floating desktop on the next screen, by key and by pointer: it floats there, and
/// each frame on the way is nearer to its place and its size than the one before.
#[test]
fn a_tile_goes_smoothly_to_a_floating_desktop_on_the_next_screen() {
    for by_key in [true, false] {
        let mut d = Desk::new(2);
        d.run("poise_add_virtual_output TEST-2 1280 720");
        d.run(&format!(
            "output HEADLESS-1 pos 0 0; output TEST-2 pos {W} 0"
        ));
        d.run("focus output TEST-2; poise_engine floating; focus output HEADLESS-1");
        d.settle();
        let rest = d.drawn();
        let to = (W + 600.0, 300.0);
        if by_key {
            d.run("focus right; focus left; focus right");
            d.run("move right");
        } else {
            d.grab(middle(rest[1]));
            for p in between(middle(rest[1]), to, 12) {
                d.to(p);
                d.comp.tick_ms(8.0);
            }
            d.button(false);
        }
        let mut frames = vec![d.drawn()[1]];
        for _ in 0..80 {
            for app in &mut d.apps {
                app.roundtrip();
            }
            d.comp.tick_ms(16.0);
            frames.push(d.drawn()[1]);
        }
        let last = *frames.last().expect("a frame");
        let tree = d.tree();
        assert!(tree.contains("floating_con"), "by key: {by_key}: {tree}");
        if by_key {
            assert!(
                (last[0] - W).abs() < 0.5,
                "at the side it came in: {last:?}"
            );
        } else {
            let at = middle(last);
            assert!(
                (at.0 - to.0).hypot(at.1 - to.1) < 1.5,
                "under the pointer: {last:?}"
            );
        }
        for side in 0..4 {
            let off = |f: &[f64; 4]| (f[side] - last[side]).abs();
            for pair in frames.windows(2) {
                // A spring may pass its goal by a little.
                let allowed = off(&pair[0]).max(off(&frames[0]) * 0.1) + 1.5;
                assert!(
                    off(&pair[1]) <= allowed,
                    "by key: {by_key}, side {side}: {frames:?}"
                );
            }
        }
        d.run("poise_undo");
        d.settle();
        assert_close(&d.drawn(), &rest);
    }
}
