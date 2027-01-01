//! `wp_presentation`.

use std::time::Duration;

use fussy::client::{A, RawClient};
use poise_wayland::{Flip, Refresh, Shown};
use smithay::output::{Output, PhysicalProperties, Subpixel};

use crate::support::Desk;

const MS: Duration = Duration::from_millis(1);

const SHOWN: Shown = Shown {
    at: Duration::new(5, 6),
    refresh: Refresh::Every(MS),
    count: 7,
    flip: None,
};

fn screen() -> Output {
    let of = PhysicalProperties {
        size: (0, 0).into(),
        subpixel: Subpixel::Unknown,
        make: String::new(),
        model: String::new(),
    };
    Output::new("screen".into(), of)
}

fn ask(app: &mut RawClient, surface: u32) -> u32 {
    let presentation = app.global("wp_presentation");
    app.call(presentation, "feedback", vec![A::O(surface)])
}

/// How often `object` was told that it was shown, and that it never will be.
fn told(app: &RawClient, object: u32) -> (usize, usize) {
    (
        app.count(object, "presented"),
        app.count(object, "discarded"),
    )
}

/// An app with a surface that the host knows.
fn start(desk: &mut Desk) -> (RawClient, u32) {
    let mut app = desk.app();
    let surface = app.surface();
    let manager = app.global("wp_content_type_manager_v1");
    app.call(manager, "get_surface_content_type", vec![A::O(surface)]);
    desk.roundtrip(&mut app);
    (app, surface)
}

#[test]
fn a_picture_is_told_of_once_when_it_was_committed() {
    let mut desk = Desk::new();
    let (mut app, surface) = start(&mut desk);
    let id = desk.only_surface();
    let presentation = app.global("wp_presentation");
    let (one, other) = (ask(&mut app, surface), ask(&mut app, surface));
    desk.roundtrip(&mut app);
    assert_eq!(app.expect(presentation, "clock_id").word(0), 1);
    assert!(!desk.host.clients.waits_to_be_shown(id));
    desk.host.clients.shown(id, &screen(), &SHOWN);
    desk.roundtrip(&mut app);
    assert_eq!(told(&app, one), (0, 0), "before the commit");

    app.call(surface, "commit", vec![]);
    desk.roundtrip(&mut app);
    assert!(desk.host.clients.waits_to_be_shown(id));
    for _ in 0..2 {
        desk.host.clients.shown(id, &screen(), &SHOWN);
        assert!(!desk.host.clients.waits_to_be_shown(id));
        desk.roundtrip(&mut app);
        assert_eq!((told(&app, one), told(&app, other)), ((1, 0), (1, 0)));
    }
}

#[test]
fn what_is_told() {
    const VSYNC: u32 = 1;
    const HW_CLOCK: u32 = 2;
    const HW_COMPLETION: u32 = 4;
    const ZERO_COPY: u32 = 8;
    let far = Duration::new((3 << 32) + 4, 5);
    let flip = |hw_clock, direct| Some(Flip { hw_clock, direct });
    let real = VSYNC | HW_COMPLETION;
    // The version, the frame, and then the refresh and the flags that the app reads.
    let table = [
        (2, Refresh::Every(MS), None, 1_000_000, VSYNC),
        (
            2,
            Refresh::AfterAtLeast(MS),
            flip(false, false),
            1_000_000,
            real,
        ),
        (
            1,
            Refresh::AfterAtLeast(MS),
            flip(true, false),
            0,
            real | HW_CLOCK,
        ),
        (
            1,
            Refresh::Every(MS),
            flip(false, true),
            1_000_000,
            real | ZERO_COPY,
        ),
        (
            2,
            Refresh::Unknown,
            flip(true, true),
            0,
            real | HW_CLOCK | ZERO_COPY,
        ),
        (2, Refresh::Every(60 * 1000 * MS), None, u32::MAX, VSYNC),
    ];
    for (version, refresh, flip, refresh_told, flags) in table {
        let mut desk = Desk::new();
        let (mut app, surface) = start(&mut desk);
        let name = app.globals["wp_presentation"][0].0;
        let presentation = app.bind("wp_presentation", name, version);
        let object = app.call(presentation, "feedback", vec![A::O(surface)]);
        app.call(surface, "commit", vec![]);
        desk.roundtrip(&mut app);
        let shown = Shown {
            at: far,
            refresh,
            count: (8 << 32) + 9,
            flip,
        };
        desk.host
            .clients
            .shown(desk.only_surface(), &screen(), &shown);
        desk.roundtrip(&mut app);
        let event = app.expect(object, "presented");
        let words: Vec<_> = (0..7).map(|i| event.word(i)).collect();
        assert_eq!(words, [3, 4, 5, refresh_told, 8, 9, flags], "{shown:?}");
    }
}

#[test]
fn a_picture_that_was_replaced_is_never_shown() {
    let mut desk = Desk::new();
    let (mut app, surface) = start(&mut desk);
    let old = ask(&mut app, surface);
    app.call(surface, "commit", vec![]);
    // Nobody asks about this one, so the question before it stays.
    app.call(surface, "commit", vec![]);
    desk.roundtrip(&mut app);
    assert_eq!(told(&app, old), (0, 0));
    let new = ask(&mut app, surface);
    app.call(surface, "commit", vec![]);
    desk.roundtrip(&mut app);
    assert_eq!((told(&app, old), told(&app, new)), ((0, 1), (0, 0)));
}

#[test]
fn a_surface_that_goes_was_never_shown() {
    let mut desk = Desk::new();
    for committed in [false, true] {
        let (mut app, surface) = start(&mut desk);
        let id = desk.only_surface();
        let object = ask(&mut app, surface);
        if committed {
            app.call(surface, "commit", vec![]);
        }
        let presentation = app.global("wp_presentation");
        app.call(presentation, "destroy", vec![]);
        app.call(surface, "destroy", vec![]);
        desk.roundtrip(&mut app);
        assert_eq!(told(&app, object), (0, 1));
        assert!(!desk.host.clients.waits_to_be_shown(id));
        desk.host.clients.shown(id, &screen(), &SHOWN);
        desk.roundtrip(&mut app);
        assert_eq!(told(&app, object), (0, 1));
        desk.crash(app);
        desk.is_as_new();
    }
    let (mut app, surface) = start(&mut desk);
    ask(&mut app, surface);
    app.call(surface, "commit", vec![]);
    desk.roundtrip(&mut app);
    desk.crash(app);
    desk.is_as_new();
}
