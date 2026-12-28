//! Who has the pointer, the touchpad and the keys, and what happens to what they hold when
//! something else begins: a swipe, the overview, a lock (docs/internals/LAYOUT_ENGINE.md, section 2).

use poise_config::PoiseConfig;
use poise_harness::HeadlessCompositor;

use crate::overview_drag::{Desk, H, W, center, config};

const RIGHT: u32 = 106;
const SUPER: u32 = 125;

/// [`config`] with these lines of a sway config.
fn bound(lines: &str) -> PoiseConfig {
    let parsed = poise_config::sway::parse_sway_config(lines);
    assert!(
        parsed.parse_warnings.is_empty(),
        "{:?}",
        parsed.parse_warnings
    );
    PoiseConfig {
        custom_keybindings: parsed.custom_keybindings,
        gesture_bindings: parsed.gesture_bindings,
        switch_bindings: parsed.switch_bindings,
        ..config()
    }
}

/// Windows a and b on workspace 1 and c on 2, with the overview open, the focus on b and the mark
/// on a.
fn marked_and_not_focused(lines: &str) -> (Desk, [u64; 2]) {
    let comp = HeadlessCompositor::start_with_manual_clock(W as u32, H as u32, bound(lines));
    let mut desk = Desk::new(comp);
    let (a, b) = (desk.open("a"), desk.open("b"));
    desk.run("workspace 2");
    desk.open("c");
    desk.run("workspace 1");
    desk.overview();
    mark(&desk, a);
    (desk, [a, b])
}

fn key(desk: &Desk, code: u32, down: bool) {
    desk.run(&format!("poise_key {code} {}", u8::from(down)));
}

/// Mark `window` by the pointer, which stops no key.
fn mark(desk: &Desk, window: u64) {
    desk.point(center(desk.drawn(window)));
    assert_eq!(desk.look()["marked"].as_u64(), Some(window));
    assert_ne!(desk.look()["focused"].as_u64(), Some(window));
}

/// `a` is on workspace 2, and `b` stayed.
fn only_the_marked_one_went(desk: &mut Desk, [a, b]: [u64; 2]) {
    desk.settle();
    let two = desk.picture("2").expect("its picture");
    let inside = |w| {
        let (x, y) = center(desk.drawn(w));
        x > two[0] && x < two[0] + two[2] && y > two[1] && y < two[1] + two[3]
    };
    assert!(inside(a) && !inside(b), "{}", desk.look());
}

/// Every way a user gives a command means the marked window in the overview, as a key does.
#[test]
fn a_tap_moves_the_marked_window() {
    let line = "bindsym --tap Super_L move container to workspace 2";
    let (mut desk, windows) = marked_and_not_focused(line);
    key(&desk, SUPER, true);
    key(&desk, SUPER, false);
    only_the_marked_one_went(&mut desk, windows);
}

#[test]
fn a_gesture_moves_the_marked_window() {
    let line = "bindgesture swipe:5:up move container to workspace 2";
    let (mut desk, windows) = marked_and_not_focused(line);
    desk.run("poise_gesture swipe 5 0 -200");
    only_the_marked_one_went(&mut desk, windows);
}

#[test]
fn a_switch_moves_the_marked_window() {
    let line = "bindswitch lid:on move container to workspace 2";
    let (mut desk, windows) = marked_and_not_focused(line);
    desk.run("poise_switch lid:on");
    only_the_marked_one_went(&mut desk, windows);
}

/// A key held down since before the overview opened.
#[test]
fn a_held_key_goes_on_with_the_marked_window() {
    let comp = HeadlessCompositor::start_with_manual_clock(
        W as u32,
        H as u32,
        bound("bindsym Mod4+Right move right"),
    );
    let mut desk = Desk::new(comp);
    desk.run("workspace 2");
    let c = desk.open("c");
    desk.run("workspace 1");
    let (a, b) = (desk.open("a"), desk.open("b"));
    desk.settle();
    // It has the last place already: the first step does nothing.
    key(&desk, SUPER, true);
    key(&desk, RIGHT, true);
    desk.run("poise_overview open");
    desk.draw();
    desk.comp.tick_ms(100.0);
    mark(&desk, a);
    let before = desk.drawn(c);
    desk.settle();
    key(&desk, RIGHT, false);
    key(&desk, SUPER, false);
    desk.settle();
    let two = desk.picture("2");
    assert!(two.is_some() && desk.drawn(c) != before, "{}", desk.look());
    only_the_marked_one_went(&mut desk, [a, b]);
}

/// Workspace 1 with two tiles, workspace 2 with one, and the first in front.
fn two_and_one() -> (Desk, [u64; 3]) {
    let mut desk = Desk::one_screen();
    desk.run("workspace 2");
    let c = desk.open("c");
    desk.run("workspace 1");
    let (a, b) = (desk.open("a"), desk.open("b"));
    desk.settle();
    (desk, [a, b, c])
}

/// The same with the second tile of workspace 1 floating.
fn one_floats() -> (Desk, [u64; 3]) {
    let (mut desk, windows) = two_and_one();
    desk.run("floating enable; resize set 400 300; move position 100 100");
    desk.settle();
    (desk, windows)
}

/// The pointer takes `window` by its middle, and moves it a little.
fn grab(desk: &Desk, window: u64) -> (f64, f64) {
    let (x, y) = center(desk.drawn(window));
    desk.point((x, y));
    key(desk, SUPER, true);
    desk.button(true);
    key(desk, SUPER, false);
    let at = (x + 60.0, y + 30.0);
    desk.point(at);
    at
}

fn is_by(a: (f64, f64), b: (f64, f64)) -> bool {
    (a.0 - b.0).abs() < 3.0 && (a.1 - b.1).abs() < 3.0
}

fn inside(at: (f64, f64), r: [f64; 4]) -> bool {
    at.0 > r[0] && at.0 < r[0] + r[2] && at.1 > r[1] && at.1 < r[1] + r[3]
}

/// What the pointer carries goes on in the picture when the overview opens, and lands there.
#[test]
fn a_window_in_the_hand_goes_on_when_the_overview_opens() {
    for (floats, (mut desk, [a, b, c])) in [(false, two_and_one()), (true, one_floats())] {
        let window = if floats { b } else { a };
        let at = grab(&desk, window);
        desk.run("poise_overview open");
        desk.settle();
        assert!(desk.active());
        assert!(
            is_by(center(desk.drawn(window)), at),
            "{floats}: it is in the hand"
        );
        let other = desk.drawn(c);
        let two = desk.picture("2").expect("its picture");
        desk.point(center(two));
        assert!(is_by(center(desk.drawn(window)), center(two)));
        desk.button(false);
        desk.settle();
        assert!(inside(center(desk.drawn(window)), two), "{}", desk.look());
        assert_eq!(desk.drawn(c) == other, floats, "only a tile takes room");
        desk.run("poise_overview close; workspace 2");
        desk.settle();
        let (w, h) = (desk.drawn(window)[2], desk.drawn(window)[3]);
        // A tile over the middle of another takes its place.
        assert_eq!(w, if floats { 400.0 } else { W });
        assert_eq!(h, if floats { 300.0 } else { H });
    }
}

/// And it goes on when the overview closes: a floating window is the window itself again.
#[test]
fn a_window_in_the_hand_goes_on_when_the_overview_closes() {
    for (floats, (mut desk, [a, b, _])) in [(false, two_and_one()), (true, one_floats())] {
        let window = if floats { b } else { a };
        grab(&desk, window);
        desk.run("poise_overview open");
        desk.settle();
        desk.run("poise_overview close");
        desk.settle();
        let to = (W * 0.7, H / 2.0);
        desk.point(to);
        desk.settle();
        let held = desk.drawn(window);
        assert!(is_by(center(held), to), "{held:?}");
        assert!(!floats || held[2] == 400.0, "{held:?}");
        desk.button(false);
        desk.settle();
        let now = desk.drawn(window);
        if floats {
            assert!(is_by(center(now), to), "{now:?}");
        } else {
            assert_eq!(now, desk.drawn(window));
            assert_eq!(now[3], H);
        }
        assert_eq!(desk.workspace(), "1");
    }
}

/// Escape gives it back from there too, to where it was before the overview.
#[test]
fn escape_in_the_overview_gives_back_what_the_desktop_had() {
    let (mut desk, [_, b, _]) = one_floats();
    let home = desk.drawn(b);
    grab(&desk, b);
    desk.run("poise_overview open");
    desk.settle();
    desk.point(center(desk.picture("2").expect("its picture")));
    key(&desk, 1, true);
    key(&desk, 1, false);
    assert!(desk.active(), "Escape was for the window");
    desk.button(false);
    desk.run("poise_overview close");
    desk.settle();
    assert_eq!(desk.drawn(b), home);
}

/// A window that is let go while fingers hold the workspaces lands on the one that is drawn below
/// it, and the swipe ends there: the fingers change nothing any more.
#[test]
fn a_drop_in_a_swipe_lands_on_the_workspace_below() {
    for (floats, (mut desk, [a, b, _])) in [(false, two_and_one()), (true, one_floats())] {
        let window = if floats { b } else { a };
        grab(&desk, window);
        desk.run("poise_gesture_begin swipe 4");
        // Not half of the way: without the window it would go back to the first.
        desk.run("poise_gesture_update -500 0");
        let at = (W - 200.0, H / 2.0);
        desk.point(at);
        assert!(is_by(center(desk.drawn(window)), at), "it is in the hand");
        desk.button(false);
        desk.settle();
        assert_eq!(desk.workspace(), "2");
        desk.run("poise_gesture_update 500 0");
        desk.run("poise_gesture_end");
        desk.settle();
        assert_eq!(desk.workspace(), "2");
        assert!(desk.look()["swipe"].is_null());
        let now = desk.drawn(window);
        if floats {
            // Where it was on that workspace: that is 780 px to the right of the screen's edge.
            let there = (at.0 - (W - 500.0), at.1);
            assert!(is_by(center(now), there), "{now:?}");
        } else {
            // It took the place of the one below it.
            assert_eq!([now[2], now[3]], [W, H], "{now:?}");
        }
    }
}

/// A swipe that ends by itself leaves the window in the hand.
#[test]
fn a_window_in_the_hand_comes_along_to_the_next_workspace() {
    let (mut desk, [_, b, _]) = one_floats();
    grab(&desk, b);
    desk.run("poise_gesture_begin swipe 4");
    desk.run("poise_gesture_update -900 0");
    desk.run("poise_gesture_end");
    desk.settle();
    assert_eq!(desk.workspace(), "2");
    let to = (W / 2.0, H / 2.0);
    desk.point(to);
    desk.button(false);
    desk.settle();
    let now = desk.drawn(b);
    assert!(is_by(center(now), to) && now[2] == 400.0, "{now:?}");
}

/// A button that went down in an app comes up there too, also when the shell took another button
/// meanwhile.
#[test]
fn an_app_hears_its_button_come_up_after_a_resize_with_the_other() {
    use poise_harness::input_client::InputTestClient;
    let comp = HeadlessCompositor::start_with_manual_clock(W as u32, H as u32, config());
    let mut apps: Vec<_> = (0..2)
        .map(|_| {
            let mut app = InputTestClient::connect(&comp.wayland_socket);
            app.open_toplevel("app");
            app.bind_pointer();
            app
        })
        .collect();
    comp.tick_ms(1000.0);
    let run = |command: &str| comp.run_command(command);
    run("poise_motion_abs 200 300");
    run("poise_button 272 1");
    run("poise_key 125 1");
    run("poise_button 273 1");
    run("poise_key 125 0");
    run("poise_motion_abs 260 300");
    run("poise_button 272 0");
    run("poise_button 273 0");
    run("poise_motion_abs 1000 300");
    comp.tick_ms(100.0);
    for app in &mut apps {
        app.roundtrip();
    }
    assert_eq!(apps[0].state.buttons, [(272, true), (272, false)]);
    assert!(apps[1].state.pointer_inside, "the pointer is free");
}

/// An app that asks to be moved by its own title bar has the pointer no more once that ends.
#[test]
fn the_pointer_is_free_after_an_app_was_moved_by_its_title_bar() {
    use poise_harness::input_client::InputTestClient;
    let comp = HeadlessCompositor::start_with_manual_clock(W as u32, H as u32, config());
    let mut apps: Vec<_> = (0..2)
        .map(|_| {
            let mut app = InputTestClient::connect(&comp.wayland_socket);
            app.open_toplevel("app");
            app.bind_pointer();
            app
        })
        .collect();
    let run = |command: &str| comp.run_command(command);
    run("floating enable; resize set 300 200; move position 700 300");
    comp.tick_ms(1000.0);
    run("poise_motion_abs 750 350");
    run("poise_button 272 1");
    apps[1].roundtrip();
    let serial = apps[1].state.last_button_serial.expect("pressed");
    apps[1].request_toplevel_move(serial);
    apps[1].roundtrip();
    run("poise_motion_abs 850 350");
    comp.tick_ms(16.0);
    run("poise_button 272 0");
    run("poise_motion_abs 200 300");
    comp.tick_ms(16.0);
    apps[0].roundtrip();
    assert!(apps[0].state.pointer_inside);
}
