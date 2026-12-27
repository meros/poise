//! Who has the pointer, the touchpad and the keys, and what happens to what they hold when
//! something else begins: a swipe, the overview, a lock (docs/PUT_PLACE_FOLLOW.md, section 2).

use poise_config::PoiseConfig;
use poise_harness::HeadlessCompositor;

use crate::overview_drag::{Desk, H, W, center, config};

const RIGHT: u32 = 106;
const SUPER: u32 = 125;

/// [`config`] with these lines of a sway config.
fn bound(lines: &str) -> PoiseConfig {
    let parsed = poise_config::sway::parse_sway_config(lines);
    assert!(parsed.parse_warnings.is_empty(), "{:?}", parsed.parse_warnings);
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
