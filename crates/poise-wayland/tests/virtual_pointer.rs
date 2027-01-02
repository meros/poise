//! `zwlr_virtual_pointer_v1`.

use fussy::client::{A, RawClient};
use poise_types::OutputId;
use poise_types::input::ScrollSource;
use poise_wayland::{ClientEvent, InputEvent, Scroll, ScrollAxis};

use crate::support::{Desk, orders, screen};

const MANAGER: &str = "zwlr_virtual_pointer_manager_v1";

fn pointer(app: &mut RawClient) -> u32 {
    let manager = app.global(MANAGER);
    app.call(manager, "create_virtual_pointer", vec![A::O(0)])
}

#[track_caller]
fn hears(desk: &mut Desk, app: &mut RawClient, all: Vec<InputEvent>) {
    desk.roundtrip(app);
    let all: Vec<_> = all.into_iter().map(ClientEvent::Input).collect();
    assert_eq!(desk.heard(), all);
}

#[test]
fn what_it_does_is_told_as_the_app_says_it() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let object = pointer(&mut app);
    app.call(object, "motion", vec![A::U(5), A::F(1.5), A::F(-2.0)]);
    app.call(object, "button", vec![A::U(6), A::U(0x110), A::U(1)]);
    app.call(object, "button", vec![A::U(7), A::U(0x110), A::U(0)]);
    app.call(object, "frame", vec![]);
    let button = |pressed, time_ms| InputEvent::PointerButton {
        button: 0x110,
        pressed,
        time_ms,
    };
    let moved = InputEvent::PointerMoved {
        dx: 1.5,
        dy: -2.0,
        time_ms: 5,
    };
    hears(
        &mut desk,
        &mut app,
        vec![moved, button(true, 6), button(false, 7)],
    );
}

#[test]
fn a_place_is_on_the_screen_that_the_pointer_was_made_for() {
    let mut desk = Desk::new();
    desk.screens(&[screen(1), screen(2)]);
    let mut app = desk.app();
    let manager = app.global(MANAGER);
    let name = app.globals["wl_output"][1].0;
    let output = app.bind("wl_output", name, 4);
    let make = "create_virtual_pointer_with_output";
    let on_screen = app.call(manager, make, vec![A::O(0), A::O(output)]);
    let on_all = app.call(manager, make, vec![A::O(0), A::O(0)]);
    let place = |app: &mut RawClient, object, [x, y, w, h]: [u32; 4]| {
        let all = [3, x, y, w, h].map(A::U);
        app.call(object, "motion_absolute", all.into());
    };
    let placed = |screen| InputEvent::PointerPlaced {
        x: 0.25,
        y: 0.5,
        screen,
        time_ms: 3,
    };
    place(&mut app, on_screen, [100, 100, 400, 200]);
    place(&mut app, on_all, [100, 100, 400, 200]);
    // A screen without a width has no place.
    place(&mut app, on_all, [1, 1, 0, 200]);
    place(&mut app, on_all, [1, 1, 400, 0]);
    let both = vec![placed(Some(OutputId(2))), placed(None)];
    hears(&mut desk, &mut app, both);
    // The host knows what to do when it is gone.
    desk.screens(&[screen(1)]);
    app.call(output, "release", vec![]);
    place(&mut app, on_screen, [100, 100, 400, 200]);
    hears(&mut desk, &mut app, vec![placed(Some(OutputId(2)))]);
}

#[test]
fn a_scroll_is_one_from_frame_to_frame() {
    const VERTICAL: u32 = 0;
    const HORIZONTAL: u32 = 1;
    let mut desk = Desk::new();
    let mut app = desk.app();
    let object = pointer(&mut app);
    let other = pointer(&mut app);
    let axis = |axis, value| vec![A::U(9), A::U(axis), A::F(value)];
    app.call(object, "axis", axis(VERTICAL, 2.0));
    app.call(object, "axis_source", vec![A::U(1)]);
    app.call(object, "axis", axis(VERTICAL, 3.0));
    app.call(object, "axis", axis(77, 3.0));
    app.call(object, "axis_stop", vec![A::U(10), A::U(HORIZONTAL)]);
    app.call(other, "axis", axis(HORIZONTAL, -1.0));
    desk.roundtrip(&mut app);
    assert_eq!(desk.heard(), [], "it is not over");
    app.call(object, "frame", vec![]);
    app.call(object, "frame", vec![]);
    let scroll = Scroll {
        time_ms: 9,
        source: Some(ScrollSource::Finger),
        horizontal: ScrollAxis {
            stopped: true,
            ..ScrollAxis::default()
        },
        vertical: ScrollAxis {
            value: 5.0,
            ..ScrollAxis::default()
        },
    };
    let scrolled = InputEvent::PointerScrolled;
    hears(&mut desk, &mut app, vec![scrolled(scroll)]);

    let steps = vec![A::U(11), A::U(VERTICAL), A::F(-30.0), A::I(-2)];
    app.call(object, "axis_discrete", steps);
    app.call(object, "frame", vec![]);
    app.call(other, "frame", vec![]);
    let steps = Scroll {
        time_ms: 11,
        vertical: ScrollAxis {
            value: -30.0,
            v120: Some(-240),
            stopped: false,
        },
        ..Scroll::default()
    };
    let of_other = Scroll {
        time_ms: 9,
        horizontal: ScrollAxis {
            value: -1.0,
            ..ScrollAxis::default()
        },
        ..Scroll::default()
    };
    hears(
        &mut desk,
        &mut app,
        vec![scrolled(steps), scrolled(of_other)],
    );
    desk.is_as_new();
}

#[test]
fn a_scroll_has_the_time_of_its_first_request_with_one() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let object = pointer(&mut app);
    // 0 is a time as any other: the clock of an app can start anywhere.
    for first in [9, 0] {
        app.call(object, "axis_source", vec![A::U(0)]);
        app.call(object, "axis", vec![A::U(first), A::U(0), A::F(2.0)]);
        app.call(object, "axis", vec![A::U(12), A::U(0), A::F(3.0)]);
        app.call(object, "frame", vec![]);
        let scroll = Scroll {
            time_ms: first,
            source: Some(ScrollSource::Wheel),
            vertical: ScrollAxis {
                value: 5.0,
                ..ScrollAxis::default()
            },
            ..Scroll::default()
        };
        hears(
            &mut desk,
            &mut app,
            vec![InputEvent::PointerScrolled(scroll)],
        );
    }
}

#[test]
fn each_source_is_said_by_its_word() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let object = pointer(&mut app);
    let all = [
        (0, ScrollSource::Wheel),
        (1, ScrollSource::Finger),
        (2, ScrollSource::Continuous),
        (3, ScrollSource::WheelTilt),
        (99, ScrollSource::Wheel),
    ];
    for (word, source) in all {
        app.call(object, "axis_source", vec![A::U(word)]);
        app.call(object, "frame", vec![]);
        let scroll = Scroll {
            source: Some(source),
            ..Scroll::default()
        };
        hears(
            &mut desk,
            &mut app,
            vec![InputEvent::PointerScrolled(scroll)],
        );
    }
}

#[test]
fn the_objects_go_in_any_order() {
    let start = |desk: &mut Desk| {
        desk.screens(&[screen(1)]);
        let mut app = desk.app();
        let manager = app.global(MANAGER);
        let output = app.global("wl_output");
        let make = "create_virtual_pointer_with_output";
        let object = app.call(manager, make, vec![A::O(0), A::O(output)]);
        app.call(object, "axis", vec![A::U(1), A::U(0), A::F(1.0)]);
        desk.roundtrip(&mut app);
        (app, [manager, output, object])
    };
    for order in orders() {
        let mut desk = Desk::new();
        let (mut app, objects) = start(&mut desk);
        for at in order {
            let request = ["destroy", "release", "destroy"][at];
            app.call(objects[at], request, vec![]);
            desk.roundtrip(&mut app);
        }
        assert_eq!(desk.heard(), [], "the scroll had no end");
    }
    let mut desk = Desk::new();
    let (app, _) = start(&mut desk);
    desk.crash(app);
    assert_eq!(desk.heard(), []);
}
