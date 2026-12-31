//! The windows in the scratchpad, in the overview: they stand in a row below the pictures, live, and
//! are brought back, tiled, closed and put away there.

use std::time::Duration;

use poise_harness::common::find_app;
use poise_harness::{HeadlessCompositor, Told, WaylandTestClient};
use serde_json::Value;

use crate::overview::bound;
use crate::overview_drag::{Box4, Desk, H, W, center, part, rect, same};
use crate::overview_moves::film;

const RETURN: u32 = 28;
const UP: u32 = 103;
const RIGHT: u32 = 106;
const DOWN: u32 = 108;
const SUPER: u32 = 125;

fn desk(lines: &str) -> Desk {
    Desk::new(HeadlessCompositor::start_with_manual_clock(
        W as u32,
        H as u32,
        bound(lines),
    ))
}

/// Windows `a` and `b` on workspace 1, and `c` put away. The overview is closed.
fn three(lines: &str) -> (Desk, [u64; 3]) {
    let mut desk = desk(lines);
    let ids = ["a", "b", "c"].map(|name| desk.open(name));
    desk.run("move scratchpad");
    desk.settle();
    (desk, ids)
}

fn press(desk: &Desk, key: u32) {
    desk.run(&format!("poise_key {key} 1"));
    desk.run(&format!("poise_key {key} 0"));
}

fn click(desk: &Desk, at: (f64, f64)) {
    desk.point(at);
    desk.button(true);
    desk.button(false);
}

fn row(desk: &Desk) -> Value {
    desk.look()["put_away"].clone()
}

/// Who stands in the row, and where.
fn places(desk: &Desk) -> Vec<(u64, Box4)> {
    let row = row(desk);
    let all = row["places"].as_array().expect("places");
    all.iter()
        .map(|p| (p["id"].as_u64().expect("an id"), rect(&p["rect"])))
        .collect()
}

fn who(desk: &Desk) -> Vec<u64> {
    places(desk).into_iter().map(|p| p.0).collect()
}

fn marked(desk: &Desk) -> Option<u64> {
    desk.look()["marked"].as_u64()
}

/// Where the word `word` is on the plate.
fn word(desk: &Desk, word: &str) -> Option<Box4> {
    let row = row(desk);
    let all = row["words"].as_array().expect("words");
    all.iter().find(|w| w[0] == word).map(|w| rect(&w[1]))
}

fn text(desk: &Desk, text: &str) -> usize {
    let state = desk.look();
    let all = state["texts"].as_array().expect("texts");
    all.iter().filter(|t| t[0] == text).count()
}

fn floats(desk: &Desk, name: &str) -> bool {
    let tree = desk.comp.get_tree();
    find_app(&tree, name).expect("the window").node_type == "floating_con"
}

fn inside(inner: Box4, outer: Box4) -> bool {
    let (x, y) = center(inner);
    x > outer[0] && x < outer[0] + outer[2] && y > outer[1] && y < outer[1] + outer[3]
}

#[test]
fn they_stand_below_the_pictures_in_the_order_they_came() {
    let (mut desk, [a, b, c]) = three("");
    desk.run("[title=^a$] move scratchpad");
    desk.overview();
    let row_of = places(&desk);
    assert_eq!(who(&desk), [c, a]);
    let picture = desk.picture("1").expect("its picture");
    for (id, at) in &row_of {
        same(desk.drawn(*id), *at);
        assert!(at[1] > picture[1] + picture[3], "{at:?} below {picture:?}");
        assert!(at[1] + at[3] < H);
    }
    assert!(row_of[0].1[0] + row_of[0].1[2] < row_of[1].1[0]);
    assert!(inside(desk.drawn(b), picture));
    assert_eq!(text(&desk, "Put away"), 1);
    assert_eq!(row(&desk)["note"], "2 windows");
    let tiles = desk.look()["tiles"].clone();
    assert_eq!(tiles, serde_json::json!([b, c, a]), "each has one");

    // One that shows from there is in its workspace, and only there.
    desk.run("poise_overview close");
    desk.run("[title=^c$] scratchpad show");
    desk.overview();
    assert_eq!(who(&desk), [a]);
    assert!(inside(
        desk.drawn(c),
        desk.picture("1").expect("its picture")
    ));
    let tiles = desk.look()["tiles"].clone();
    assert_eq!(tiles, serde_json::json!([b, c, a]));
}

#[test]
fn an_empty_scratchpad_takes_no_room_and_closing_leaves_nothing() {
    let mut desk = desk("");
    let (_a, b) = (desk.open("a"), desk.open("b"));
    desk.overview();
    let alone = desk.picture("1").expect("its picture");
    assert_eq!(who(&desk), [] as [u64; 0]);
    assert_eq!(row(&desk)["band"], Value::Null);
    assert_eq!(text(&desk, "Put away"), 0);
    desk.run("poise_overview close");
    let c = desk.open("c");
    desk.run("move scratchpad");
    desk.settle();
    let before = desk.look()["windows"].clone();

    desk.overview();
    assert_eq!(who(&desk), [c]);
    let beside = desk.picture("1").expect("its picture");
    assert!(beside[1] + beside[3] < alone[1] + alone[3]);
    desk.run("poise_overview close");
    desk.settle();
    let after = desk.look()["windows"].clone();
    assert_eq!(after, before, "it is out of sight again");
    assert_eq!(desk.look()["focused"].as_u64(), Some(b));
}

#[test]
fn a_click_and_return_bring_it_to_the_user_and_it_floats() {
    let (mut desk, [_, _, c]) = three("");
    desk.run("workspace 2");
    desk.open("d");
    desk.overview();
    click(&desk, center(places(&desk)[0].1));
    desk.settle();
    assert!(!desk.active());
    assert_eq!(desk.workspace(), "2");
    assert_eq!(desk.look()["focused"].as_u64(), Some(c));
    assert!(floats(&desk, "c"));
    // It is only borrowed: the same key puts it away again.
    desk.run("scratchpad show");
    desk.overview();
    assert_eq!(who(&desk), [c]);

    press(&desk, DOWN);
    assert_eq!(marked(&desk), Some(c));
    press(&desk, UP);
    assert_ne!(marked(&desk), Some(c));
    press(&desk, DOWN);
    press(&desk, RETURN);
    desk.settle();
    assert!(!desk.active());
    assert_eq!(desk.look()["focused"].as_u64(), Some(c));
}

#[test]
fn typing_finds_it() {
    let mut desk = desk("");
    let ids = ["mail", "letter", "clock"].map(|name| desk.open(name));
    desk.run("move scratchpad");
    desk.overview();
    // "clo"
    for key in [46, 38, 24] {
        press(&desk, key);
    }
    desk.settle();
    assert_eq!(marked(&desk), Some(ids[2]));
    assert_eq!(desk.look()["tiles"], serde_json::json!([ids[2]]));
    press(&desk, RETURN);
    desk.settle();
    assert_eq!(desk.look()["focused"].as_u64(), Some(ids[2]));
}

/// The words filter the pictures and the row alike, by title and by app. The arrows go between what
/// they find in both, and Return brings the one from the row to the user, floating.
#[test]
fn typing_filters_the_row_with_the_pictures() {
    let mut desk = desk("");
    let [on_one, away, _other_away, _other] =
        ["clock", "cloud", "mail", "letter"].map(|name| desk.open(name));
    desk.run("[title=^cloud$] move scratchpad");
    desk.run("[title=^mail$] move scratchpad");
    desk.run("workspace 2");
    let here = desk.open("clover");
    desk.overview();
    // "clo"
    for key in [46, 38, 24] {
        press(&desk, key);
    }
    desk.settle();
    let tiles = desk.look()["tiles"].clone();
    assert_eq!(tiles, serde_json::json!([on_one, here, away]));
    assert_eq!(marked(&desk), Some(here));
    press(&desk, DOWN);
    assert_eq!(marked(&desk), Some(away), "into the row");
    press(&desk, UP);
    assert_ne!(marked(&desk), Some(away), "and out of it");
    press(&desk, DOWN);
    press(&desk, RETURN);
    desk.settle();
    assert!(!desk.active());
    assert_eq!(desk.workspace(), "2");
    assert_eq!(desk.look()["focused"].as_u64(), Some(away));
    assert!(floats(&desk, "cloud"));
    desk.run("scratchpad show");
    desk.overview();
    assert_eq!(who(&desk).len(), 2, "still a scratchpad window");
}

/// The key is what the user has bound, and works on the marked window.
#[test]
fn the_row_names_the_users_key() {
    let (desk, _) = three("");
    let mut desk = desk;
    desk.overview();
    assert_eq!(row(&desk)["key"], Value::Null, "none is bound");

    let (mut desk, [_, b, c]) = three(
        "bindsym $mod+z scratchpad show\nbindsym $mod+x move scratchpad\n\
         bindsym $mod+c floating toggle\nbindsym $mod+v move left",
    );
    desk.overview();
    assert_eq!(row(&desk)["key"], "Z");
    let with_super = |desk: &mut Desk, key: u32| {
        desk.run(&format!("poise_key {SUPER} 1"));
        press(desk, key);
        desk.run(&format!("poise_key {SUPER} 0"));
        desk.settle();
    };
    // Put the marked one away. The mark is on what is left, and the user stays.
    assert_eq!(marked(&desk), Some(b));
    with_super(&mut desk, 45);
    assert_eq!(who(&desk), [c, b]);
    assert!(desk.active());
    // A move has nowhere to go from the row.
    press(&desk, DOWN);
    let on = marked(&desk).expect("one of them");
    assert!([b, c].contains(&on));
    with_super(&mut desk, 47);
    assert_eq!(who(&desk), [c, b]);
    // It becomes a tile.
    with_super(&mut desk, 46);
    assert_eq!(who(&desk).len(), 1);
    assert!(!floats(&desk, if on == b { "b" } else { "c" }));
    assert!(desk.active());
}

#[test]
fn the_plate_has_words_that_tile_and_close() {
    let (mut desk, [a, b, c]) = three("");
    desk.overview();
    assert_eq!(word(&desk, "Tile"), None, "only on the marked one");
    desk.point(center(places(&desk)[0].1));
    desk.settle();
    assert_eq!(marked(&desk), Some(c));
    assert_eq!(text(&desk, "c"), 1);

    // It acts when the button comes up on it, and the mark stays below the pointer.
    let tile = center(word(&desk, "Tile").expect("a word"));
    desk.point(tile);
    assert_eq!(marked(&desk), Some(c));
    desk.button(true);
    desk.point((5.0, 5.0));
    desk.button(false);
    desk.settle();
    assert_eq!(who(&desk), [c], "let go beside it");
    desk.point(center(places(&desk)[0].1));
    desk.settle();
    click(&desk, tile);
    desk.settle();
    assert!(desk.active(), "the user stays");
    assert_eq!(who(&desk), [] as [u64; 0]);
    assert!(!floats(&desk, "c"));
    assert!(inside(
        desk.drawn(c),
        desk.picture("1").expect("its picture")
    ));

    desk.run("[title=^a$] move scratchpad");
    desk.settle();
    desk.point(center(places(&desk)[0].1));
    desk.settle();
    click(&desk, center(word(&desk, "Close").expect("a word")));
    desk.settle();
    assert!(desk.active());
    assert_eq!(desk.closes(), [true, false, false]);
    let _ = (a, b);
}

#[test]
fn a_drag_takes_it_out_as_a_tile_and_puts_one_away() {
    let (mut desk, [a, b, c]) = three("");
    desk.overview();
    let small = desk.drawn(c);
    let told = desk.told();
    desk.carry(c, part(desk.drawn(b), 0.95, 0.5));
    assert!(desk.preview().is_some(), "a place beside b");
    let (x, y) = center(desk.drawn(c));
    let (px, py) = part(desk.drawn(b), 0.95, 0.5);
    assert!(
        (x - px).abs() < 2.0 && (y - py).abs() < 2.0,
        "under the pointer"
    );
    same(places(&desk)[0].1, small); // It waits.
    desk.settle();
    assert_eq!(desk.told(), told, "nobody is told while it is carried");
    // Back in the row it stays put away.
    desk.point(center(small));
    desk.button(false);
    desk.settle();
    assert_eq!(who(&desk), [c]);
    same(desk.drawn(c), small);

    desk.carry(c, part(desk.drawn(b), 0.95, 0.5));
    desk.button(false);
    desk.settle();
    assert_eq!(who(&desk), [] as [u64; 0]);
    // The grid is larger without the row: it has the right end of the picture there.
    let picture = desk.picture("1").expect("its picture");
    let mut right_end = desk.drawn(c);
    right_end[0] = picture[0] + picture[2] - right_end[2];
    (right_end[1], right_end[3]) = (picture[1], picture[3]);
    same(desk.drawn(c), right_end);
    assert!(!floats(&desk, "c"));

    // With one in the row there is a place to drop another.
    desk.run("[title=^b$] move scratchpad");
    desk.settle();
    let band = rect(&row(&desk)["band"]);
    desk.carry(a, part(band, 0.9, 0.5));
    desk.button(false);
    desk.settle();
    assert_eq!(who(&desk), [b, a]);
    assert!(desk.active());
}

/// It flies: into the row, and out of it.
#[test]
fn it_flies_between_a_picture_and_the_row() {
    let (mut desk, [a, _, c]) = three("");
    desk.overview();
    film(&mut desk, "[title=^a$] move scratchpad", &[&|d| d.drawn(a)]);
    let out = "[title=^c$] scratchpad show, floating disable";
    film(&mut desk, out, &[&|d| d.drawn(c)]);
    assert_eq!(who(&desk), [a]);
}

/// It comes with the fingers, from below, and goes back with them.
#[test]
fn the_row_follows_the_fingers() {
    let (mut desk, [_, _, c]) = three("");
    let row_at = {
        desk.overview();
        let at = desk.drawn(c);
        desk.run("poise_overview close");
        desk.settle();
        at
    };
    desk.run("poise_gesture_begin swipe 4");
    let mut last = f64::MAX;
    for _ in 0..3 {
        desk.run("poise_gesture_update 0 -75");
        let y = desk.drawn(c)[1];
        assert!(y < last && y > row_at[1], "{y} from {last} to {row_at:?}");
        last = y;
    }
    desk.run("poise_gesture_update 0 75");
    assert!(desk.drawn(c)[1] > last);
    desk.run("poise_gesture_end");
    desk.settle();
}

#[test]
fn one_that_asks_for_attention_is_marked() {
    let (mut desk, _) = three("");
    desk.run("[title=^a$] move scratchpad");
    desk.run("[title=^c$] urgent enable");
    desk.overview();
    let at = places(&desk)[0].1;
    let asking = row(&desk)["asking"].clone();
    assert_eq!(asking.as_array().map(Vec::len), Some(1));
    same(rect(&asking[0]), at);
}

#[test]
fn only_the_screen_with_the_focus_has_the_row() {
    let comp = HeadlessCompositor::start_with_two_outputs(W as u32, H as u32, bound(""));
    let mut desk = Desk::new(comp);
    desk.open("a");
    let b = desk.open("b");
    desk.run("move scratchpad");
    desk.run("focus output HEADLESS-2");
    let c = desk.open("c");
    desk.overview();
    assert_eq!(who(&desk), [b]);
    assert!(places(&desk)[0].1[0] > W);
    press(&desk, DOWN);
    press(&desk, RETURN);
    desk.settle();
    assert!(desk.drawn(b)[0] >= W, "it comes to the user");
    assert_ne!(b, c);
}

/// Twelve have room, in two rows, on the screen and none over another.
#[test]
fn twelve_have_room() {
    let mut desk = desk("");
    desk.open("stays");
    for i in 0..12 {
        desk.open(&format!("w{i}"));
        desk.run("move scratchpad");
    }
    desk.overview();
    let all: Vec<Box4> = places(&desk).into_iter().map(|p| p.1).collect();
    assert_eq!(all.len(), 12);
    let mut feet: Vec<i64> = all.iter().map(|r| (r[1] + r[3]).round() as i64).collect();
    feet.dedup();
    assert_eq!(feet.len(), 2, "{all:?}");
    for (i, one) in all.iter().enumerate() {
        assert!(one[0] >= 0.0 && one[0] + one[2] <= W && one[1] + one[3] <= H);
        assert!(one[2] > 60.0, "it can be told what it is: {one:?}");
        for other in &all[..i] {
            let apart = one[0] >= other[0] + other[2] || one[1] >= other[1] + other[3];
            assert!(apart, "{one:?} {other:?}");
        }
    }
    let last = places(&desk)[11].0;
    for _ in 0..3 {
        press(&desk, DOWN);
    }
    for _ in 0..12 {
        if marked(&desk) != Some(last) {
            press(&desk, RIGHT);
        }
    }
    assert_eq!(marked(&desk), Some(last));
}

/// Two in tabs that are put away as one: one place, which is all of them.
#[test]
fn a_container_of_tabs_has_one_place() {
    let mut desk = desk("");
    let ids = ["a", "b", "c"].map(|name| desk.open(name));
    desk.run("splitv");
    let d = desk.open("d");
    desk.run("layout tabbed");
    desk.run("focus parent");
    desk.run("move scratchpad");
    desk.overview();
    assert_eq!(who(&desk), [d]);
    assert_eq!(row(&desk)["note"], "2 windows");
    let at = places(&desk)[0].1;
    assert!(inside(desk.drawn(d), at));
    click(&desk, center(at));
    desk.settle();
    assert!(!desk.active());
    assert_eq!(desk.look()["focused"].as_u64(), Some(d));
    assert!(ids.iter().all(|i| *i != d));
}

/// It is live there: it is told that it is seen, gets its frames, and hears when it is hidden.
#[test]
fn it_is_live_and_told_so() {
    let comp = HeadlessCompositor::start_with_manual_clock(W as u32, H as u32, bound(""));
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("app", "app");
    app.commit_solid_shm_buffer(0xFF30_6090);
    app.pump(Duration::from_millis(30));
    comp.tick_ms(400.0);
    let run = |line: &str| {
        let reply = comp.run_command(line);
        assert!(reply.contains("\"success\": true"), "{line}: {reply}");
    };
    let pass = |app: &mut WaylandTestClient, ms: f32| {
        comp.tick_ms(ms);
        run("nop");
        app.turn();
    };
    let told = |app: &WaylandTestClient| -> Vec<bool> {
        let log = app.state.log.iter();
        log.filter_map(|(_, t)| match t {
            Told::Suspended(on) => Some(*on),
            _ => None,
        })
        .collect()
    };
    app.state.log.clear();
    run("move scratchpad");
    pass(&mut app, 3_100.0);
    assert_eq!(told(&app), [true]);
    run("poise_overview open");
    pass(&mut app, 100.0);
    assert_eq!(told(&app), [true, false], "seen");
    pass(&mut app, 5_000.0);
    assert_eq!(told(&app), [true, false]);
    run("poise_overview close");
    pass(&mut app, 1_000.0);
    pass(&mut app, 3_100.0);
    assert_eq!(told(&app), [true, false, true]);
}

/// A panel shows a mark for each, and a window goes to its mark when it is put away. One that was
/// away all the time does not go there because the overview closes, also not for a few frames.
#[test]
fn closing_sends_none_to_the_mark_in_the_bar() {
    let comp = HeadlessCompositor::start_with_gles(W as u32, H as u32, bound(""), true);
    let run = |line: &str| {
        let reply = comp.run_command(line);
        assert!(reply.contains("\"success\": true"), "{line}: {reply}");
    };
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("app", "app");
    let mut draw = |ms: f32| {
        app.pump(Duration::from_millis(20));
        app.commit_solid_shm_buffer(0xFFE0_1818);
        app.pump(Duration::from_millis(20));
        comp.tick_ms(ms);
    };
    draw(400.0);
    run("poise_put_away_marks HEADLESS-1 60 690 24 24");
    run("floating enable, resize set 500 400, move scratchpad");
    draw(1000.0);
    // Red to the left, where the mark is, and anywhere.
    let red = || {
        let frame = comp.capture();
        let is_red = |x: u32, y: u32| {
            let p = frame.pixel(x, y);
            i32::from(p[0]) > i32::from(p[1].max(p[2])) + 24
        };
        let at = |from: u32, to: u32| {
            let all = (from..to).flat_map(|x| (0..H as u32).map(move |y| (x, y)));
            all.filter(|&(x, y)| is_red(x, y)).count()
        };
        (at(0, 300), at(300, W as u32))
    };
    assert_eq!(red(), (0, 0));
    run("poise_overview open");
    comp.tick_ms(1000.0);
    let row = red();
    assert!(row.0 == 0 && row.1 > 1000, "{row:?}");
    run("poise_overview close");
    let mut last = row.1;
    for frame in 0..60 {
        comp.tick_ms(16.0);
        let now = red();
        assert_eq!(now.0, 0, "frame {frame}: on its way to the mark");
        if frame > 40 {
            assert!(now.1 <= last, "frame {frame}: it comes again");
        }
        last = now.1;
    }
    assert_eq!(last, 0);
}
