//! `zwlr_screencopy_manager_v1`, `ext_image_capture_source_v1` and `ext_image_copy_capture_v1`.

use std::time::Duration;

use fussy::client::{A, RawClient};
use poise_math::Rect;
use poise_types::{OutputId, WindowId};
use poise_wayland::{
    CaptureEvent, CaptureFormats, CaptureId, CaptureSource, ClientEvent, PictureDone,
    PictureFailure, PictureId, PictureWhen,
};

use crate::support::{Desk, orders, screen};

const XRGB: u32 = u32::from_le_bytes(*b"XR24");
const ABGR: u32 = u32::from_le_bytes(*b"AB24");

const SOURCES: &str = "ext_output_image_capture_source_manager_v1";
const WINDOW_SOURCES: &str = "ext_foreign_toplevel_image_capture_source_manager_v1";

fn desk() -> Desk {
    let mut desk = Desk::new();
    desk.screens(&[screen(1)]);
    desk
}

fn output(app: &mut RawClient) -> u32 {
    let name = app.globals["wl_output"][0].0;
    app.bind("wl_output", name, 4)
}

/// A frame of wlroots, of the whole screen.
fn frame(app: &mut RawClient) -> u32 {
    let screen = output(app);
    let manager = app.global("zwlr_screencopy_manager_v1");
    app.call(manager, "capture_output", vec![A::I(0), A::O(screen)])
}

fn session_of(app: &mut RawClient, source: u32, options: u32) -> u32 {
    let manager = app.global("ext_image_copy_capture_manager_v1");
    let args = vec![A::O(source), A::U(options)];
    app.call(manager, "create_session", args)
}

/// A session of the screen.
fn session(app: &mut RawClient) -> u32 {
    let screen = output(app);
    let sources = app.global(SOURCES);
    let source = app.call(sources, "create_source", vec![A::O(screen)]);
    session_of(app, source, 0)
}

/// Asks `session` for a picture: the frame and its buffer.
fn ask(app: &mut RawClient, session: u32) -> (u32, u32) {
    let frame = app.call(session, "create_frame", vec![]);
    let buffer = app.buffer(4, 4, 0);
    app.call(frame, "attach_buffer", vec![A::O(buffer)]);
    app.call(frame, "capture", vec![]);
    (frame, buffer)
}

/// The names of all events of `object`, in their order.
fn told(app: &RawClient, object: u32) -> Vec<String> {
    let of = app.events.iter().filter(|e| e.object == object);
    of.map(|e| e.name.to_string()).collect()
}

fn words(app: &RawClient, object: u32, event: &str, count: usize) -> Vec<Vec<u32>> {
    let of = app.of(object, event);
    of.map(|e| (0..count).map(|i| e.word(i)).collect())
        .collect()
}

/// The capture that started, and nothing else was heard.
#[track_caller]
fn started(desk: &mut Desk) -> CaptureId {
    match &desk.heard()[..] {
        [ClientEvent::Capture(CaptureEvent::Started { capture, .. })] => *capture,
        other => panic!("{other:?}"),
    }
}

/// The picture that was asked for, and nothing else was heard.
#[track_caller]
fn asked(desk: &mut Desk, of: CaptureId, wants: PictureWhen) -> PictureId {
    match &desk.heard()[..] {
        [
            ClientEvent::Capture(CaptureEvent::PictureAsked {
                capture,
                picture,
                when,
                ..
            }),
        ] => {
            assert_eq!((*capture, *when), (of, wants));
            *picture
        }
        other => panic!("{other:?}"),
    }
}

fn done() -> PictureDone {
    PictureDone {
        changed: vec![(1, 2, 3, 4), (5, 6, 7, 8)],
        at: Duration::new((3 << 32) + 7, 9),
    }
}

fn cards_formats() -> CaptureFormats {
    CaptureFormats {
        device: 0x0102,
        formats: vec![(ABGR, vec![1]), (XRGB, vec![2, 3])],
    }
}

#[test]
fn a_frame_is_of_the_screen_or_a_part() {
    let mut desk = desk();
    let mut app = desk.app();
    let screen = output(&mut app);
    let manager = app.global("zwlr_screencopy_manager_v1");
    app.call(manager, "capture_output", vec![A::I(1), A::O(screen)]);
    let corner = [40, 60, -30, -40].map(A::I);
    let mut args = vec![A::I(0), A::O(screen)];
    args.extend(corner);
    app.call(manager, "capture_output_region", args);
    desk.roundtrip(&mut app);
    let heard = desk.heard().into_iter().map(|e| match e {
        ClientEvent::Capture(CaptureEvent::Started {
            source,
            part,
            pointer,
            follows,
            ..
        }) => (source, part, pointer, follows),
        other => panic!("{other:?}"),
    });
    let of = CaptureSource::Screen(OutputId(1));
    let part = Rect::new(10.0, 20.0, 30.0, 40.0);
    assert_eq!(
        heard.collect::<Vec<_>>(),
        [(of, None, true, false), (of, Some(part), false, false)]
    );
}

#[test]
fn a_frame_says_its_buffer_then_has_one_picture() {
    let mut desk = desk();
    desk.host.clients.set_capture_formats(Some(cards_formats()));
    let mut app = desk.app();
    let frame = frame(&mut app);
    desk.roundtrip(&mut app);
    let capture = started(&mut desk);
    assert!(told(&app, frame).is_empty(), "nobody knows the size yet");

    desk.host.clients.set_capture_size(capture, (4, 4));
    desk.host.clients.set_capture_size(capture, (8, 8)); // It was told, and does not change.
    desk.roundtrip(&mut app);
    assert_eq!(told(&app, frame), ["buffer", "linux_dmabuf", "buffer_done"]);
    assert_eq!(words(&app, frame, "buffer", 4), [[1, 4, 4, 16]]);
    assert_eq!(words(&app, frame, "linux_dmabuf", 3), [[XRGB, 4, 4]]);

    app.events.clear();
    let buffer = app.buffer(4, 4, 0);
    app.call(frame, "copy_with_damage", vec![A::O(buffer)]);
    desk.roundtrip(&mut app);
    let picture = asked(&mut desk, capture, PictureWhen::Changed);
    desk.host.clients.picture_ready(picture, &done());
    desk.host.clients.picture_ready(picture, &done()); // Once is enough.
    desk.roundtrip(&mut app);
    assert_eq!(told(&app, frame), ["flags", "damage", "damage", "ready"]);
    let damage = words(&app, frame, "damage", 4);
    assert_eq!(damage, [[1, 2, 3, 4], [5, 6, 7, 8]]);
    assert_eq!(words(&app, frame, "ready", 3), [[3, 7, 9]]);

    app.call(frame, "destroy", vec![]);
    desk.roundtrip(&mut app);
    assert_eq!(desk.heard(), [CaptureEvent::Ended { capture }.into()]);
}

#[test]
fn a_plain_copy_hears_of_no_damage() {
    let mut desk = desk();
    let mut app = desk.app();
    let frame = frame(&mut app);
    desk.roundtrip(&mut app);
    let capture = started(&mut desk);
    desk.host.clients.set_capture_size(capture, (4, 4));
    let buffer = app.buffer(4, 4, 0);
    app.call(frame, "copy", vec![A::O(buffer)]);
    desk.roundtrip(&mut app);
    let picture = asked(&mut desk, capture, PictureWhen::Now);
    desk.host.clients.picture_ready(picture, &done());
    desk.roundtrip(&mut app);
    let all = ["buffer", "buffer_done", "flags", "ready"];
    assert_eq!(told(&app, frame), all);
}

/// The first versions have no `damage`, `linux_dmabuf` and `buffer_done`.
#[test]
fn old_frames_hear_only_what_they_know() {
    for version in [1, 2] {
        let mut desk = desk();
        desk.host.clients.set_capture_formats(Some(cards_formats()));
        let mut app = desk.app();
        let screen = output(&mut app);
        let name = app.globals["zwlr_screencopy_manager_v1"][0].0;
        let manager = app.bind("zwlr_screencopy_manager_v1", name, version);
        let frame = app.call(manager, "capture_output", vec![A::I(0), A::O(screen)]);
        desk.roundtrip(&mut app);
        let capture = started(&mut desk);
        desk.host.clients.set_capture_size(capture, (4, 4));
        desk.roundtrip(&mut app);
        assert_eq!(told(&app, frame), ["buffer"], "version {version}");
    }
}

#[test]
fn a_frame_without_a_source_fails_also_later() {
    let mut desk = desk();
    let mut app = desk.app();
    let frame = frame(&mut app);
    desk.roundtrip(&mut app);
    let capture = started(&mut desk);
    desk.host.clients.end_capture(capture);
    desk.roundtrip(&mut app);
    assert_eq!(told(&app, frame), ["failed"]);
    let buffer = app.buffer(4, 4, 0);
    app.call(frame, "copy", vec![A::O(buffer)]);
    desk.roundtrip(&mut app);
    assert_eq!(told(&app, frame), ["failed", "failed"]);
    app.call(frame, "destroy", vec![]);
    desk.roundtrip(&mut app);
    assert!(desk.heard().is_empty(), "the host ended it itself");
}

#[test]
fn a_frame_is_used_once_and_with_the_right_buffer() {
    let mut desk = desk();
    let mut app = desk.app();
    let first = frame(&mut app);
    let buffer = app.buffer(4, 4, 0);
    app.call(first, "copy", vec![A::O(buffer)]);
    app.call(first, "copy", vec![A::O(buffer)]);
    desk.refuses(&mut app, "zwlr_screencopy_frame_v1 error 0");

    let mut app = desk.app();
    desk.heard();
    let frame = frame(&mut app);
    desk.roundtrip(&mut app);
    let capture = started(&mut desk);
    desk.host.clients.set_capture_size(capture, (4, 4));
    let buffer = app.buffer(5, 4, 0);
    app.call(frame, "copy", vec![A::O(buffer)]);
    desk.roundtrip(&mut app);
    let picture = asked(&mut desk, capture, PictureWhen::Now);
    let why = PictureFailure::WrongBuffer;
    desk.host.clients.picture_failed(picture, why);
    desk.refuses(&mut app, "zwlr_screencopy_frame_v1 error 1");
}

/// The size that it was told is no longer right: that is not its fault.
#[test]
fn a_frame_fails_without_an_error_for_the_rest() {
    for why in [
        PictureFailure::Ended,
        PictureFailure::OldSize,
        PictureFailure::Unknown,
    ] {
        let mut desk = desk();
        let mut app = desk.app();
        let frame = frame(&mut app);
        desk.roundtrip(&mut app);
        let capture = started(&mut desk);
        let buffer = app.buffer(4, 4, 0);
        app.call(frame, "copy", vec![A::O(buffer)]);
        desk.roundtrip(&mut app);
        let picture = asked(&mut desk, capture, PictureWhen::Now);
        desk.host.clients.picture_failed(picture, why);
        desk.roundtrip(&mut app);
        assert_eq!(told(&app, frame), ["failed"], "{why:?}");
    }
}

#[test]
fn a_session_says_its_buffers_again_when_the_size_changes() {
    let mut desk = desk();
    let mut app = desk.app();
    let session = session(&mut app);
    desk.roundtrip(&mut app);
    let capture = started(&mut desk);
    for size in [(4, 4), (4, 4), (8, 4)] {
        desk.host.clients.set_capture_size(capture, size);
    }
    desk.roundtrip(&mut app);
    let once = ["buffer_size", "shm_format", "shm_format", "done"];
    assert_eq!(told(&app, session), [once, once].concat());
    assert_eq!(words(&app, session, "buffer_size", 2), [[4, 4], [8, 4]]);
    assert_eq!(words(&app, session, "shm_format", 1)[..2], [[1], [0]]);

    // A screen that goes.
    desk.host.clients.end_capture(capture);
    desk.host.clients.end_capture(capture);
    desk.host.clients.set_capture_size(capture, (9, 9));
    app.events.clear();
    desk.roundtrip(&mut app);
    assert_eq!(told(&app, session), ["stopped"]);
    let (frame, _) = ask(&mut app, session);
    desk.roundtrip(&mut app);
    assert_eq!(told(&app, frame), ["failed"]);
    assert_eq!(words(&app, frame, "failed", 1), [[2]], "stopped");
    app.call(session, "destroy", vec![]);
    desk.roundtrip(&mut app);
    assert!(desk.heard().is_empty(), "the host ended it itself");
}

#[test]
fn a_session_says_what_the_card_can_draw_into() {
    let mut desk = desk();
    desk.host.clients.set_capture_formats(Some(cards_formats()));
    let mut app = desk.app();
    let session = session(&mut app);
    desk.roundtrip(&mut app);
    let capture = started(&mut desk);
    desk.host.clients.set_capture_size(capture, (4, 4));
    desk.roundtrip(&mut app);
    let all = told(&app, session);
    let card = ["dmabuf_device", "dmabuf_format", "dmabuf_format", "done"];
    assert_eq!(all[3..], card);
    let formats: Vec<_> = (app.of(session, "dmabuf_format"))
        .map(|e| (e.word(0), e.list(1)))
        .collect();
    // Modifiers are 64 bits wide.
    let wide = |m: &[u64]| -> Vec<u32> {
        let halves = m.iter().flat_map(|m| m.to_ne_bytes());
        let bytes: Vec<u8> = halves.collect();
        let words = bytes.chunks_exact(4);
        words
            .map(|b| u32::from_ne_bytes([b[0], b[1], b[2], b[3]]))
            .collect()
    };
    assert_eq!(formats, [(ABGR, wide(&[1])), (XRGB, wide(&[2, 3]))]);
}

#[test]
fn a_session_gives_one_picture_after_the_other() {
    let mut desk = desk();
    let mut app = desk.app();
    let session = session(&mut app);
    desk.roundtrip(&mut app);
    let capture = started(&mut desk);
    for _ in 0..2 {
        app.events.clear();
        let (frame, _) = ask(&mut app, session);
        desk.roundtrip(&mut app);
        let picture = asked(&mut desk, capture, PictureWhen::Changed);
        desk.host.clients.picture_ready(picture, &done());
        desk.roundtrip(&mut app);
        app.call(frame, "destroy", vec![]);
        desk.roundtrip(&mut app);
        let all = [
            "transform",
            "damage",
            "damage",
            "presentation_time",
            "ready",
        ];
        assert_eq!(told(&app, frame), all);
        assert_eq!(words(&app, frame, "presentation_time", 3), [[3, 7, 9]]);
        assert!(desk.heard().is_empty(), "it has its picture");
    }
}

#[test]
fn why_a_session_has_no_picture() {
    for (why, says) in [
        (PictureFailure::Unknown, 0),
        (PictureFailure::WrongBuffer, 1),
        (PictureFailure::OldSize, 1),
        (PictureFailure::Ended, 2),
    ] {
        let mut desk = desk();
        let mut app = desk.app();
        let session = session(&mut app);
        desk.roundtrip(&mut app);
        let capture = started(&mut desk);
        let (frame, _) = ask(&mut app, session);
        desk.roundtrip(&mut app);
        let picture = asked(&mut desk, capture, PictureWhen::Changed);
        desk.host.clients.picture_failed(picture, why);
        desk.roundtrip(&mut app);
        assert_eq!(words(&app, frame, "failed", 1), [[says]], "{why:?}");
    }
}

#[test]
fn a_picture_that_is_given_up_is_told_and_not_answered() {
    let mut desk = desk();
    let mut app = desk.app();
    let session = session(&mut app);
    desk.roundtrip(&mut app);
    let capture = started(&mut desk);
    let (frame, _) = ask(&mut app, session);
    desk.roundtrip(&mut app);
    let picture = asked(&mut desk, capture, PictureWhen::Changed);
    app.call(frame, "destroy", vec![]);
    desk.roundtrip(&mut app);
    let given_up = CaptureEvent::PictureGivenUp { picture };
    assert_eq!(desk.heard(), [given_up.into()]);
    // The answer was on its way.
    desk.host.clients.picture_ready(picture, &done());
    let (next, _) = ask(&mut app, session);
    desk.roundtrip(&mut app);
    assert!(told(&app, next).is_empty());
    assert_ne!(asked(&mut desk, capture, PictureWhen::Changed), picture);
}

/// The protocol lets a frame live on. The host answers what the app still waits for.
#[test]
fn a_session_that_goes_before_its_frame() {
    let mut desk = desk();
    let mut app = desk.app();
    let session = session(&mut app);
    desk.roundtrip(&mut app);
    let capture = started(&mut desk);
    let (frame, _) = ask(&mut app, session);
    desk.roundtrip(&mut app);
    let picture = asked(&mut desk, capture, PictureWhen::Changed);
    app.call(session, "destroy", vec![]);
    desk.roundtrip(&mut app);
    assert_eq!(desk.heard(), [CaptureEvent::Ended { capture }.into()]);
    let why = PictureFailure::Ended;
    desk.host.clients.picture_failed(picture, why);
    desk.roundtrip(&mut app);
    assert_eq!(told(&app, frame), ["failed"]);
    app.call(frame, "destroy", vec![]);
    desk.roundtrip(&mut app);
    assert!(desk.heard().is_empty());
}

#[test]
fn what_a_frame_of_a_session_may_not_do() {
    let frame = "ext_image_copy_capture_frame_v1";
    type Mistake = fn(&mut RawClient, u32);
    let mistakes: [(&str, Mistake); 6] = [
        (" error 1", |app, session| {
            let frame = app.call(session, "create_frame", vec![]);
            app.call(frame, "capture", vec![]);
        }),
        (" error 2", |app, session| {
            let frame = app.call(session, "create_frame", vec![]);
            let (x, y, w, h) = (A::I(0), A::I(0), A::I(0), A::I(1));
            app.call(frame, "damage_buffer", vec![x, y, w, h]);
        }),
        (" error 3", |app, session| {
            let (frame, _) = ask(app, session);
            app.call(frame, "capture", vec![]);
        }),
        (" error 3", |app, session| {
            let (frame, buffer) = ask(app, session);
            app.call(frame, "attach_buffer", vec![A::O(buffer)]);
        }),
        (" error 3", |app, session| {
            let (frame, _) = ask(app, session);
            let (x, y, w, h) = (A::I(0), A::I(0), A::I(1), A::I(1));
            app.call(frame, "damage_buffer", vec![x, y, w, h]);
        }),
        ("session", |app, session| {
            app.call(session, "create_frame", vec![]);
            app.call(session, "create_frame", vec![]);
        }),
    ];
    for (error, mistake) in mistakes {
        let mut desk = desk();
        let mut app = desk.app();
        let session = session(&mut app);
        mistake(&mut app, session);
        let error = match error {
            "session" => "ext_image_copy_capture_session_v1 error 1".to_owned(),
            code => format!("{frame}{code}"),
        };
        desk.refuses(&mut app, &error);
    }
}

#[test]
fn an_option_that_does_not_exist() {
    let mut desk = desk();
    let mut app = desk.app();
    let screen = output(&mut app);
    let sources = app.global(SOURCES);
    let source = app.call(sources, "create_source", vec![A::O(screen)]);
    session_of(&mut app, source, 1);
    desk.roundtrip(&mut app);
    match &desk.heard()[..] {
        [
            ClientEvent::Capture(CaptureEvent::Started {
                pointer, follows, ..
            }),
        ] => {
            assert!(*pointer && *follows);
        }
        other => panic!("{other:?}"),
    }
    session_of(&mut app, source, 2);
    desk.refuses(&mut app, "ext_image_copy_capture_manager_v1 error 1");
}

/// Poise gives no pictures of the pointer alone.
#[test]
fn a_pointer_has_one_session_and_it_has_ended() {
    let mut desk = desk();
    let mut app = desk.app();
    let screen = output(&mut app);
    let sources = app.global(SOURCES);
    let source = app.call(sources, "create_source", vec![A::O(screen)]);
    let seat = app.global("wl_seat");
    let pointer = app.call(seat, "get_pointer", vec![]);
    let manager = app.global("ext_image_copy_capture_manager_v1");
    let args = vec![A::O(source), A::O(pointer)];
    let cursor = app.call(manager, "create_pointer_cursor_session", args);
    let session = app.call(cursor, "get_capture_session", vec![]);
    let (frame, _) = ask(&mut app, session);
    desk.roundtrip(&mut app);
    assert_eq!(told(&app, session), ["stopped"]);
    assert_eq!(told(&app, frame), ["failed"]);
    assert!(desk.heard().is_empty());
    app.call(cursor, "get_capture_session", vec![]);
    desk.refuses(&mut app, "ext_image_copy_capture_cursor_session_v1 error 1");
}

#[test]
fn a_session_of_a_window_by_its_place_in_the_list() {
    let mut desk = desk();
    let clients = &mut desk.host.clients;
    clients.list_window(WindowId(7), "w-7".into(), "Seven", "app");
    let mut app = desk.app();
    let list = app.global("ext_foreign_toplevel_list_v1");
    desk.roundtrip(&mut app);
    let handle = app.of(list, "toplevel").next().expect("a window").word(0);
    let sources = app.global(WINDOW_SOURCES);
    let source = app.call(sources, "create_source", vec![A::O(handle)]);
    session_of(&mut app, source, 0);
    desk.roundtrip(&mut app);
    match &desk.heard()[..] {
        [ClientEvent::Capture(CaptureEvent::Started { source, .. })] => {
            assert_eq!(*source, CaptureSource::Window(WindowId(7)));
        }
        other => panic!("{other:?}"),
    }
}

/// An app that waits for a picture and disconnects: the host hears it once, and nothing is kept.
#[test]
fn nothing_is_left_of_an_app_that_is_gone() {
    for order in orders() {
        let mut desk = Desk::new();
        desk.screens(&[screen(1)]);
        let mut app = desk.app();
        let session = session(&mut app);
        let (waits, buffer) = ask(&mut app, session);
        desk.roundtrip(&mut app);
        desk.heard();
        for i in order {
            app.call([session, waits, buffer][i], "destroy", vec![]);
        }
        desk.roundtrip(&mut app);
        let heard = desk.heard();
        let ends = |e: &&ClientEvent| matches!(e, ClientEvent::Capture(CaptureEvent::Ended { .. }));
        assert_eq!(heard.iter().filter(ends).count(), 1, "{order:?}");

        let frame = frame(&mut app);
        let buffer = app.buffer(4, 4, 0);
        app.call(frame, "copy_with_damage", vec![A::O(buffer)]);
        let second = self::session(&mut app);
        ask(&mut app, second);
        desk.roundtrip(&mut app);
        desk.heard();
        desk.crash(app);
        let heard = desk.heard();
        assert_eq!(heard.iter().filter(ends).count(), 2, "{heard:?}");

        // So that only what the apps left is compared.
        desk.screens(&[]);
        desk.host.now = 1_000_000;
        desk.screens(&[]);
        desk.is_as_new();
    }
}
