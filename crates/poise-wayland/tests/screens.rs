//! `wl_output` and `xdg_output`.

use fussy::client::{A, RawClient};
use poise_types::{OutputId, OutputTransform};
use poise_wayland::ScreenInfo;

use crate::support::{Desk, orders, screen};

const ONE: OutputId = OutputId(1);
const OTHER: OutputId = OutputId(2);

/// Bind the `at`th screen.
fn bind(app: &mut RawClient, at: usize, version: u32) -> u32 {
    let name = app.globals["wl_output"][at].0;
    app.bind("wl_output", name, version)
}

fn xdg(app: &mut RawClient, screen: u32, version: u32) -> u32 {
    let name = app.globals["zxdg_output_manager_v1"][0].0;
    let manager = app.bind("zxdg_output_manager_v1", name, version);
    app.call(manager, "get_xdg_output", vec![A::O(screen)])
}

/// What came since the last call, for every object: `event(numbers)`, and `xdg.` before those of an
/// `xdg_output`.
fn heard(desk: &mut Desk, app: &mut RawClient) -> Vec<String> {
    desk.roundtrip(app);
    let of_screens = |i: &str| i == "wl_output" || i == "zxdg_output_v1";
    let all = std::mem::take(&mut app.events);
    let all = all.iter().filter(|e| of_screens(&e.interface));
    all.map(|e| {
        let args: Vec<_> = match &*e.name {
            "name" | "description" => vec![e.text(0)],
            "geometry" => [0, 1, 2, 3, 7].map(|i| e.int(i).to_string()).into(),
            _ => (0..e.args.len()).map(|i| e.int(i).to_string()).collect(),
        };
        let of = if e.interface == "wl_output" {
            ""
        } else {
            "xdg."
        };
        format!("{of}{}({})", e.name, args.join(" "))
    })
    .collect()
}

#[test]
fn each_version_hears_what_it_knows() {
    let mut desk = Desk::new();
    desk.screens(&[ScreenInfo {
        scale: 1.25,
        place: (7, -8),
        transform: OutputTransform::Rotate270,
        ..screen(1)
    }]);
    let first = ["geometry(7 -8 300 200 3)", "mode(3 1000 500 60000)"];
    for version in 1..=4 {
        let mut app = desk.app();
        bind(&mut app, 0, version);
        let mut expected = first.to_vec();
        if version >= 4 {
            expected.extend(["name(S-1)", "description(Make - Model - S-1)"]);
        }
        if version >= 2 {
            expected.extend(["scale(2)", "done()"]);
        }
        assert_eq!(heard(&mut desk, &mut app), expected, "{version}");
    }
}

#[test]
fn an_xdg_output_says_the_logical_size() {
    let mut desk = Desk::new();
    desk.screens(&[ScreenInfo {
        scale: 1.5,
        transform: OutputTransform::Rotate90,
        ..screen(1)
    }]);
    for (version, of) in [(1, 1), (1, 2), (2, 2), (3, 4)] {
        let mut app = desk.app();
        let screen = bind(&mut app, 0, of);
        heard(&mut desk, &mut app);
        xdg(&mut app, screen, version);
        let mut expected = vec!["xdg.logical_position(0 0)", "xdg.logical_size(333 667)"];
        if version >= 2 {
            expected.extend(["xdg.name(S-1)", "xdg.description(Make - Model - S-1)"]);
        }
        if version < 3 {
            expected.push("xdg.done()");
        }
        if of >= 2 {
            expected.push("done()");
        }
        assert_eq!(heard(&mut desk, &mut app), expected, "{version} of {of}");
    }
}

#[test]
fn a_change_is_said_in_one_piece_and_nothing_else_is() {
    let mut desk = Desk::new();
    desk.screens(&[screen(1)]);
    let mut app = desk.app();
    let object = bind(&mut app, 0, 4);
    xdg(&mut app, object, 3);
    heard(&mut desk, &mut app);

    let mut is = screen(1);
    let mut change = |what: fn(&mut ScreenInfo), expected: &[&str]| {
        what(&mut is);
        desk.screens(std::slice::from_ref(&is));
        assert_eq!(heard(&mut desk, &mut app), expected, "{is:?}");
    };
    change(|_| (), &[]);
    // Who wants to know asks for the ramps.
    change(|s| s.gamma_size = 256, &[]);
    change(|s| s.lit = false, &[]);
    change(
        |s| s.refresh_mhz = 50_000,
        &["mode(1 1000 500 50000)", "done()"],
    );
    // As it was first.
    change(
        |s| s.refresh_mhz = 60_000,
        &["mode(3 1000 500 60000)", "done()"],
    );
    change(
        |s| s.place = (5, 6),
        &[
            "xdg.logical_position(5 6)",
            "geometry(5 6 300 200 0)",
            "done()",
        ],
    );
    change(
        |s| s.scale = 1.25,
        &["xdg.logical_size(800 400)", "scale(2)", "done()"],
    );
    // It was 2 already for those who know only whole scales.
    change(|s| s.scale = 2.0, &["xdg.logical_size(500 250)", "done()"]);
    // Turned by half, it is as large as before.
    change(
        |s| s.transform = OutputTransform::Rotate180,
        &["geometry(5 6 300 200 2)", "done()"],
    );
    change(
        |s| {
            s.size = (600, 400);
            s.place = (1, 2);
            s.scale = 1.0;
            s.transform = OutputTransform::Rotate90;
        },
        &[
            "xdg.logical_size(400 600)",
            "xdg.logical_position(1 2)",
            "mode(1 600 400 60000)",
            "geometry(1 2 300 200 1)",
            "scale(1)",
            "done()",
        ],
    );
}

#[test]
fn an_old_app_hears_each_change_too() {
    let mut desk = Desk::new();
    desk.screens(&[screen(1)]);
    let mut app = desk.app();
    let object = bind(&mut app, 0, 1);
    xdg(&mut app, object, 1);
    heard(&mut desk, &mut app);
    desk.screens(&[ScreenInfo {
        scale: 2.0,
        ..screen(1)
    }]);
    let expected = ["xdg.logical_size(500 250)", "xdg.done()"];
    assert_eq!(heard(&mut desk, &mut app), expected);
}

/// The screens that `surface` entered (`+`) and left (`-`) since the last call.
fn moves(desk: &mut Desk, app: &mut RawClient, surface: u32) -> Vec<(char, u32)> {
    desk.roundtrip(app);
    let all = std::mem::take(&mut app.events);
    let all = all.iter().filter(|e| e.object == surface);
    all.filter_map(|e| match &*e.name {
        "enter" => Some(('+', e.word(0))),
        "leave" => Some(('-', e.word(0))),
        _ => None,
    })
    .collect()
}

/// A surface that the host knows.
fn surface(desk: &mut Desk, app: &mut RawClient) -> u32 {
    let surface = app.surface();
    let manager = app.global("wp_fractional_scale_manager_v1");
    app.call(manager, "get_fractional_scale", vec![A::O(surface)]);
    desk.roundtrip(app);
    surface
}

#[test]
fn a_surface_enters_before_it_leaves_and_hears_it_once() {
    let mut desk = Desk::new();
    desk.screens(&[screen(1), screen(2)]);
    let mut app = desk.app();
    let (one, other) = (bind(&mut app, 0, 4), bind(&mut app, 1, 4));
    let surface = surface(&mut desk, &mut app);
    let id = desk.only_surface();
    for (on, expected) in [
        (&[ONE][..], &[('+', one)][..]),
        (&[ONE], &[]),
        (&[OTHER], &[('+', other), ('-', one)]),
        (&[ONE, OTHER], &[('+', one)]),
        (&[OTHER], &[('-', one)]),
        // Nobody has such a screen.
        (&[OTHER, OutputId(9)], &[]),
        (&[], &[('-', other)]),
    ] {
        desk.host.clients.show_on(id, on);
        assert_eq!(moves(&mut desk, &mut app, surface), expected, "{on:?}");
    }
}

#[test]
fn an_app_that_binds_late_hears_where_its_surface_is() {
    let mut desk = Desk::new();
    desk.screens(&[screen(1), screen(2)]);
    let mut app = desk.app();
    let surface = surface(&mut desk, &mut app);
    let id = desk.only_surface();
    desk.host.clients.show_on(id, &[ONE]);
    let (one, again) = (bind(&mut app, 0, 4), bind(&mut app, 0, 1));
    bind(&mut app, 1, 4);
    let expected = [('+', one), ('+', again)];
    assert_eq!(moves(&mut desk, &mut app, surface), expected);

    // Another app's objects are not its own.
    let mut other = desk.app();
    bind(&mut other, 0, 4);
    desk.roundtrip(&mut other);
    assert_eq!(moves(&mut desk, &mut app, surface), []);
}

#[test]
fn a_surface_leaves_a_screen_that_goes() {
    let mut desk = Desk::new();
    desk.screens(&[screen(1), screen(2)]);
    let mut app = desk.app();
    let (one, other) = (bind(&mut app, 0, 4), bind(&mut app, 1, 4));
    let surface = surface(&mut desk, &mut app);
    let id = desk.only_surface();
    desk.host.clients.show_on(id, &[ONE]);
    moves(&mut desk, &mut app, surface);
    desk.screens(&[screen(2)]);
    assert_eq!(moves(&mut desk, &mut app, surface), [('-', one)]);
    desk.host.clients.show_on(id, &[OTHER]);
    assert_eq!(moves(&mut desk, &mut app, surface), [('+', other)]);
}

/// The app reads that the screen is gone only after it has asked for it. It is no error for a while.
#[test]
fn a_screen_may_go_while_an_app_binds_it() {
    let mut desk = Desk::new();
    desk.screens(&[screen(1), screen(2)]);
    let mut app = desk.app();
    let name = app.globals["wl_output"][1].0;
    desk.screens(&[screen(1)]);
    desk.host.now = 9_999;
    desk.screens(&[screen(1)]);
    let gone = app.bind("wl_output", name, 4);
    let of_gone = xdg(&mut app, gone, 3);
    assert_eq!(heard(&mut desk, &mut app), [""; 0]);
    app.call(of_gone, "destroy", vec![]);
    app.call(gone, "release", vec![]);
    desk.roundtrip(&mut app);

    // Who comes now does not see it, and in the end its name is free.
    assert_eq!(desk.app().globals["wl_output"].len(), 1);
    desk.host.now = 10_000;
    desk.screens(&[screen(1)]);
    app.bind("wl_output", name, 4);
    desk.refuses(&mut app, "wl_display error 0");
}

#[test]
fn a_screen_that_comes_back_is_another_one() {
    let mut desk = Desk::new();
    desk.screens(&[screen(1)]);
    let mut app = desk.app();
    let old = bind(&mut app, 0, 4);
    let old_xdg = xdg(&mut app, old, 3);
    desk.roundtrip(&mut app);
    desk.screens(&[]);
    desk.screens(&[screen(2)]);
    desk.roundtrip(&mut app);
    app.events.clear();
    desk.screens(&[ScreenInfo {
        scale: 2.0,
        ..screen(2)
    }]);
    desk.roundtrip(&mut app);
    let to_old = |e: &&fussy::client::Event| [old, old_xdg].contains(&e.object);
    assert_eq!(app.events.iter().find(to_old).map(|e| &e.name), None);
}

#[test]
fn the_objects_go_in_any_order() {
    let mut desk = Desk::new();
    for order in orders() {
        desk.screens(&[screen(1)]);
        let mut app = desk.app();
        let screen = bind(&mut app, 0, 4);
        let xdg = xdg(&mut app, screen, 3);
        desk.roundtrip(&mut app);
        for what in order {
            match what {
                0 => drop(app.call(screen, "release", vec![])),
                1 => drop(app.call(xdg, "destroy", vec![])),
                _ => desk.screens(&[]),
            }
            desk.roundtrip(&mut app);
        }
        desk.host.now += 10_000;
        desk.screens(&[]);
        desk.is_as_new();
    }
    desk.screens(&[screen(1)]);
    let mut app = desk.app();
    let object = bind(&mut app, 0, 4);
    xdg(&mut app, object, 3);
    desk.roundtrip(&mut app);
    desk.crash(app);
    desk.screens(&[ScreenInfo {
        scale: 2.0,
        ..screen(1)
    }]);
    desk.screens(&[]);
    desk.host.now += 10_000;
    desk.screens(&[]);
    desk.is_as_new();
}
