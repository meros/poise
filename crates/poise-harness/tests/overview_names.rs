//! What typing in the overview finds has its name on its picture: every match, in a place that does
//! not change while one types, and no name over another.
//!
//! `NAMES_FRAMES=<dir>` keeps the pictures as PNG.

use poise_harness::{HeadlessCompositor, frame};
use poise_render::RgbaFrame;

use crate::overview::bound;
use crate::overview_drag::{Box4, Desk, H, W, rect};

const BACKSPACE: u32 = 14;
const ESCAPE: u32 = 1;
const RIGHT: u32 = 106;

fn desk() -> Desk {
    Desk::new(HeadlessCompositor::start_with_manual_clock(
        W as u32,
        H as u32,
        bound(""),
    ))
}

fn press(desk: &Desk, key: u32) {
    desk.run(&format!("poise_key {key} 1"));
    desk.run(&format!("poise_key {key} 0"));
}

/// The names that show: whose, what, and where.
fn names(desk: &Desk) -> Vec<(u64, String, Box4)> {
    let state = desk.look();
    let all = state["names"].as_array().expect("names");
    all.iter()
        .map(|n| {
            let text = n["text"].as_str().expect("a text").to_string();
            (n["id"].as_u64().expect("an id"), text, rect(&n["rect"]))
        })
        .collect()
}

fn whose(desk: &Desk) -> Vec<u64> {
    let mut all: Vec<_> = names(desk).into_iter().map(|n| n.0).collect();
    all.sort_unstable();
    all
}

fn apart(a: Box4, b: Box4) -> bool {
    a[0] >= b[0] + b[2] || b[0] >= a[0] + a[2] || a[1] >= b[1] + b[3] || b[1] >= a[1] + a[3]
}

fn within(a: Box4, b: Box4) -> bool {
    a[0] >= b[0] - 0.5
        && a[1] >= b[1] - 0.5
        && a[0] + a[2] <= b[0] + b[2] + 0.5
        && a[1] + a[3] <= b[1] + b[3] + 0.5
}

#[test]
fn every_match_has_its_name_on_its_picture() {
    let mut desk = desk();
    let (a, b) = (desk.open("letter one"), desk.open("letter two"));
    desk.run("workspace 2");
    let c = desk.open("letter three");
    let _d = desk.open("mail");
    desk.overview();
    assert_eq!(names(&desk), [], "nothing was typed");
    press(&desk, 38);
    press(&desk, 18);
    desk.settle();
    assert_eq!(whose(&desk), [a, b, c]);
    for (id, text, at) in names(&desk) {
        assert!(text.starts_with("letter "), "{text}");
        assert!(within(at, desk.drawn(id)), "{text}: {at:?}");
    }
    press(&desk, ESCAPE);
    desk.settle();
    assert_eq!(names(&desk), []);
}

/// One that is put away has it too. The marked one is named on its plate, with what it can do.
#[test]
fn those_put_away_are_named() {
    let mut desk = desk();
    let [_a, b, c] = ["mail", "clock", "clover"].map(|name| desk.open(name));
    desk.run("[title=^clock$] move scratchpad");
    desk.run("[title=^clover$] move scratchpad");
    desk.overview();
    press(&desk, 46);
    press(&desk, 38);
    desk.settle();
    assert_eq!(desk.look()["marked"].as_u64(), Some(b));
    assert_eq!(whose(&desk), [c]);
    press(&desk, RIGHT);
    desk.settle();
    assert_eq!(desk.look()["marked"].as_u64(), Some(c));
    assert_eq!(whose(&desk), [b]);
    let texts = desk.look()["texts"].clone();
    let texts = texts.as_array().expect("texts");
    for title in ["clock", "clover"] {
        assert_eq!(texts.iter().filter(|t| t[0] == title).count(), 1);
    }
}

/// Thirty on ten workspaces: no name lies on another, all are on their pictures, and one that stays
/// a match stays where it is, whatever else is typed and wherever the mark goes.
#[test]
fn thirty_keep_their_places() {
    let mut desk = desk();
    for i in 0..30 {
        if i % 3 == 0 {
            desk.run(&format!("workspace {}", i / 3 + 1));
        }
        let more = if i % 2 == 0 { "log" } else { "mail" };
        desk.open(&format!("window {i} {more} with a long name"));
    }
    desk.overview();
    press(&desk, 17);
    desk.settle();
    let all = names(&desk);
    assert_eq!(all.len(), 30);
    for (i, (id, text, at)) in all.iter().enumerate() {
        assert!(within(*at, desk.drawn(*id)), "{text}: {at:?}");
        assert!(at[2] >= 40.0, "{text} can be read: {at:?}");
        for (_, other, there) in &all[..i] {
            assert!(apart(*at, *there), "{text} and {other}");
        }
    }
    let stay = |desk: &Desk, count: usize| {
        let now = names(desk);
        assert_eq!(now.len(), count);
        for name in now {
            assert!(all.contains(&name), "{name:?} moved");
        }
    };
    press(&desk, RIGHT);
    desk.settle();
    stay(&desk, 30);
    // ` log`
    for key in [57, 38, 24, 34] {
        press(&desk, key);
        desk.settle();
    }
    stay(&desk, 15);
    for _ in 0..4 {
        press(&desk, BACKSPACE);
    }
    desk.settle();
    stay(&desk, 30);
}

/// What floats in front of a window does not get that one's name on it.
#[test]
fn a_name_is_not_on_what_lies_in_front() {
    let mut desk = desk();
    let below = desk.open("letter below");
    let above = desk.open("letter above");
    desk.run("floating enable, resize set 700 300, move position 290 400");
    desk.overview();
    press(&desk, 38);
    desk.settle();
    assert_eq!(whose(&desk), [below, above]);
    let front = desk.drawn(above);
    for (id, _, at) in names(&desk) {
        assert_eq!(within(at, front), id == above);
        assert!(id == above || apart(at, front), "{at:?} {front:?}");
    }
}

/// Too small for a name: only the marked one has it.
#[test]
fn a_very_small_one_is_named_while_it_is_marked() {
    let mut desk = desk();
    let ids: Vec<u64> = (0..12)
        .map(|i| desk.open(&format!("letter number {i} with a long name")))
        .collect();
    for name in 2..11 {
        desk.run(&format!("workspace {name}"));
        desk.open("mail");
    }
    desk.overview();
    press(&desk, 38);
    press(&desk, 18);
    desk.settle();
    let marked = desk.look()["marked"].as_u64().expect("a mark");
    assert_eq!(whose(&desk), [marked]);
    let (_, text, at) = names(&desk).remove(0);
    assert!(text.starts_with("letter number") && at[2] > 60.0, "{at:?}");
    press(&desk, RIGHT);
    desk.settle();
    let next = desk.look()["marked"].as_u64().expect("a mark");
    assert!(next != marked && ids.contains(&next));
    assert_eq!(whose(&desk), [next]);
}

/// They fade in where they stand. With reduced motion the first frame has them whole.
#[test]
fn with_reduced_motion_they_are_there_at_once() {
    for moves in [true, false] {
        let mut config = bound("");
        config.appearance.animate_layout = moves;
        let comp = HeadlessCompositor::start_with_gles(W as u32, H as u32, config, true);
        let mut desk = Desk::new(comp);
        desk.open("letter one");
        desk.open("letter two");
        desk.overview();
        let bare = desk.comp.capture();
        press(&desk, 38);
        desk.comp.tick_ms(8.0);
        let first = desk.comp.capture();
        let at = names(&desk)[0].2;
        for _ in 0..100 {
            desk.comp.tick_ms(16.0);
        }
        let last = desk.comp.capture();
        for (name, picture) in [("bare", &bare), ("first", &first), ("last", &last)] {
            frame::keep("NAMES_FRAMES", &format!("moves-{moves}-{name}"), picture);
        }
        assert_eq!(names(&desk)[0].2, at, "it does not move");
        let differ = |a: &RgbaFrame, b: &RgbaFrame| {
            let (x, y) = (at[0] as u32, at[1] as u32);
            let all =
                (x..x + at[2] as u32).flat_map(|x| (y..y + at[3] as u32).map(move |y| (x, y)));
            all.filter(|&(x, y)| a.pixel(x, y) != b.pixel(x, y)).count()
        };
        assert!(differ(&bare, &last) > 500);
        assert_eq!(differ(&first, &last) > 0, moves);
    }
}
