//! Windows of an app without a toolkit: where they show, who gets the keys, and what is left when a screen or
//! an app goes.

use fussy::client::{A, RawClient};

use crate::support::{Desk, SIZE, screen};

const RED: u32 = 0xffff_0000;
const BLUE: u32 = 0xff00_00ff;
const EMPTY: u32 = 0xff00_0000;

/// An app with a window of 200 x 100 in `color`, and its keyboard.
fn app(desk: &Desk, color: u32) -> (RawClient, fussy::client::Window, u32) {
    let mut app = desk.app();
    let seat = app.global("wl_seat");
    let keyboard = app.call(seat, "get_keyboard", vec![]);
    let window = app.window("window");
    app.draw(window.surface, 200, 100, color);
    app.roundtrip();
    (app, window, keyboard)
}

fn keys(app: &mut RawClient, keyboard: u32) -> Vec<(u32, u32)> {
    app.roundtrip();
    let keys = app.of(keyboard, "key").map(|e| (e.word(2), e.word(3)));
    let keys = keys.collect();
    app.events.clear();
    keys
}

#[test]
fn the_window_under_the_pointer_gets_the_keys() {
    let desk = Desk::new();
    let (mut red, below, red_keys) = app(&desk, RED);
    let (mut blue, above, blue_keys) = app(&desk, BLUE);
    assert_eq!(desk.pixel(10, 10), RED);
    assert_eq!(desk.pixel(50, 50), BLUE, "the later one is above");
    assert_eq!(desk.pixel(230, 130), BLUE);
    assert_eq!(desk.pixel(300, 50), EMPTY);

    let press = || {
        desk.with(|tiny| {
            tiny.key(30, true);
            tiny.key(30, false);
        });
    };
    desk.point(50, 50);
    press();
    assert_eq!(keys(&mut blue, blue_keys), [(30, 1), (30, 0)]);
    assert_eq!(keys(&mut red, red_keys), []);
    desk.point(10, 10);
    press();
    assert_eq!(keys(&mut red, red_keys), [(30, 1), (30, 0)]);
    assert_eq!(keys(&mut blue, blue_keys), []);
    desk.point(300, 50);
    press();
    assert_eq!(
        keys(&mut red, red_keys),
        [(30, 1), (30, 0)],
        "nothing is there: it keeps the keys"
    );

    desk.point(50, 50);
    blue.close_window(above);
    blue.roundtrip();
    assert_eq!(desk.pixel(50, 50), RED);
    press();
    assert_eq!(
        keys(&mut red, red_keys),
        [(30, 1), (30, 0)],
        "it is under the pointer now"
    );
    // The app goes without a word.
    drop(red);
    desk.with(|_| ());
    desk.with(|_| ());
    assert_eq!(desk.pixel(50, 50), EMPTY);
    let _ = below;
    blue.roundtrip();
}

#[test]
fn a_screen_goes_and_comes_back() {
    let desk = Desk::new();
    let (mut app, window, _) = app(&desk, RED);
    let output = app.global("wl_output");
    let (first, _) = app.globals["wl_output"][0];
    app.roundtrip();
    app.events.clear();

    desk.with(|tiny| tiny.set_screens(vec![]));
    let callback = app.call(window.surface, "frame", vec![]);
    app.draw(window.surface, 200, 100, BLUE);
    app.roundtrip();
    assert!(!app.globals.contains_key("wl_output") || app.globals["wl_output"].is_empty());
    assert_eq!(app.count(callback, "done"), 0, "nobody sees it");
    let left = app.of(window.surface, "leave").next().expect("leave");
    assert_eq!(left.word(0), output);

    desk.with(|tiny| tiny.set_screens(vec![screen(1)]));
    app.expect(callback, "done");
    assert_eq!(desk.pixel(10, 10), BLUE);
    let (again, _) = app.globals["wl_output"][0];
    assert_ne!(first, again);
    app.events.clear();
    app.bind("wl_output", again, 4);
    app.expect(window.surface, "enter");

    // On another screen, to the right.
    desk.with(|tiny| {
        let mut right = screen(2);
        right.place = (SIZE.0, 0);
        tiny.set_screens(vec![right]);
    });
    assert_eq!(desk.pixel(10, 10), BLUE);
    app.roundtrip();
}

/// Of a picture with a shadow only the window counts for its place, and a hole shows what is below.
#[test]
fn shadows_subsurfaces_and_holes() {
    let desk = Desk::new();
    let (_below, _, _) = app(&desk, RED);
    let (mut app, window, _) = app(&desk, BLUE);
    let args = [20, 10, 160, 80].map(A::I).into();
    app.call(window.xdg, "set_window_geometry", args);
    let mut pixels = vec![BLUE; 200 * 100];
    for line in pixels.chunks_mut(200).take(10) {
        line.fill(0);
    }
    app.draw_pixels(window.surface, 200, 100, &pixels);
    let subs = app.global("wl_subcompositor");
    let part = app.surface();
    let args = vec![A::O(part), A::O(window.surface)];
    let sub = app.call(subs, "get_subsurface", args);
    app.call(sub, "set_position", vec![A::I(30), A::I(20)]);
    app.draw(part, 10, 10, 0xff00_ff00);
    app.call(window.surface, "commit", vec![]);
    app.roundtrip();
    // The window is at 40, 40, so its picture is at 20, 30.
    assert_eq!(desk.pixel(25, 35), RED, "nothing is drawn there");
    assert_eq!(desk.pixel(25, 45), BLUE);
    assert_eq!(desk.pixel(50, 50), 0xff00_ff00);
    assert_eq!(desk.pixel(60, 60), BLUE);
}

#[test]
fn a_press_beside_a_menu_ends_it() {
    let desk = Desk::new();
    let (mut app, window, _) = app(&desk, RED);
    let menu = app.popup(window.xdg);
    let seat = app.global("wl_seat");
    app.call(menu.role, "grab", vec![A::O(seat), A::U(1)]);
    app.roundtrip();
    let click = |x, y| {
        desk.point(x, y);
        desk.with(|tiny| {
            tiny.button(272, true);
            tiny.button(272, false);
        });
    };
    let place = app.of(menu.role, "configure").last().unwrap().clone();
    click(place.int(0).max(0) + 5, place.int(1).max(0) + 5);
    app.roundtrip();
    assert_eq!(app.count(menu.role, "popup_done"), 0);
    click(600, 600);
    app.expect(menu.role, "popup_done");
}
