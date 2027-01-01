//! `wp_color_representation_v1`. What holds for all that an app says of a surface: `said.rs`.

use fussy::client::{A, RawClient};
use poise_math::{YuvCoding, YuvMatrix, YuvRange};
use poise_types::SurfaceId;
use poise_wayland::{BufferChange, Coding};

use crate::support::Desk;

const MANAGER: &str = "wp_color_representation_manager_v1";
const NV12: BufferChange = BufferChange::New { yuv: true };
const RGB: BufferChange = BufferChange::New { yuv: false };
/// What the protocol calls it: identity with full range, and BT.709 with limited.
const SAY_RGB: [u32; 2] = [1, 1];
const SAY_YUV: [u32; 2] = [2, 2];

/// An app with a surface that has the object for it.
fn start(desk: &mut Desk) -> (RawClient, u32, u32) {
    let mut app = desk.app();
    let surface = app.surface();
    let manager = app.global(MANAGER);
    let object = app.call(manager, "get_surface", vec![A::O(surface)]);
    desk.roundtrip(&mut app);
    (app, surface, object)
}

fn say(app: &mut RawClient, object: u32, matrix_and_range: [u32; 2]) {
    let args = matrix_and_range.map(A::U).into();
    app.call(object, "set_coefficients_and_range", args);
}

fn refused(desk: &mut Desk, app: &mut RawClient, code: u32) {
    let error = format!("wp_color_representation_surface_v1 error {code}");
    desk.refuses(app, &error);
}

#[test]
fn what_is_offered_is_taken_and_nothing_else() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let manager = app.global(MANAGER);
    desk.roundtrip(&mut app);
    let modes: Vec<u32> = app
        .of(manager, "supported_alpha_mode")
        .map(|e| e.word(0))
        .collect();
    assert_eq!(modes, [0], "premultiplied after encoding, and nothing else");
    let offered: Vec<[u32; 2]> = app
        .of(manager, "supported_coefficients_and_ranges")
        .map(|e| [e.word(0), e.word(1)])
        .collect();
    assert_eq!(app.count(manager, "done"), 1);
    assert_eq!(offered.len(), 7);
    for matrix in 0..10 {
        for range in 0..4 {
            let (mut app, surface, object) = start(&mut desk);
            say(&mut app, object, [matrix, range]);
            app.call(surface, "commit", vec![]);
            if offered.contains(&[matrix, range]) {
                desk.roundtrip(&mut app);
                let said = desk.host.clients.said(desk.only_surface(), |s| s.coding);
                let yuv = matches!(said, Some(Some(Coding::Yuv(_))));
                assert_eq!(yuv, matrix != 1, "{matrix} {range}: {said:?}");
            } else {
                refused(&mut desk, &mut app, 2);
            }
            desk.crash(app);
        }
    }
}

#[test]
fn each_matrix_is_the_one_that_was_meant() {
    let yuv = |matrix, range| Some(Some(Coding::Yuv(YuvCoding::new(matrix, range))));
    for (said, is) in [
        ([2, 2], yuv(YuvMatrix::Bt709, YuvRange::Narrow)),
        ([2, 1], yuv(YuvMatrix::Bt709, YuvRange::Full)),
        ([4, 2], yuv(YuvMatrix::Bt601, YuvRange::Narrow)),
        ([4, 1], yuv(YuvMatrix::Bt601, YuvRange::Full)),
        ([6, 2], yuv(YuvMatrix::Bt2020, YuvRange::Narrow)),
        ([6, 1], yuv(YuvMatrix::Bt2020, YuvRange::Full)),
    ] {
        let mut desk = Desk::new();
        let (mut app, surface, object) = start(&mut desk);
        say(&mut app, object, said);
        app.call(surface, "commit", vec![]);
        desk.roundtrip(&mut app);
        let id = desk.only_surface();
        assert_eq!(desk.host.clients.said(id, |s| s.coding), is);
    }
}

#[test]
fn the_other_words_are_checked_and_change_nothing() {
    for (request, word, error) in [
        ("set_alpha_mode", 0, None),
        ("set_alpha_mode", 1, Some(1)),
        ("set_alpha_mode", 2, Some(1)),
        ("set_alpha_mode", 9, Some(1)),
        ("set_chroma_location", 0, Some(5)),
        ("set_chroma_location", 1, None),
        ("set_chroma_location", 6, None),
        ("set_chroma_location", 7, Some(5)),
    ] {
        let mut desk = Desk::new();
        let (mut app, surface, object) = start(&mut desk);
        app.call(object, request, vec![A::U(word)]);
        app.call(surface, "commit", vec![]);
        if let Some(error) = error {
            refused(&mut desk, &mut app, error);
        } else {
            desk.roundtrip(&mut app);
            let said = desk.host.clients.said(desk.only_surface(), |s| s.coding);
            assert_eq!(said, None, "{request} {word}");
        }
    }
}

/// What the host does before each commit, here with a buffer that nobody has.
fn check(desk: &mut Desk, surface: SurfaceId, buffer: BufferChange, replayed: bool) {
    desk.host.clients.check_coding(surface, buffer, replayed);
}

#[test]
fn the_matrix_has_to_fit_the_buffer() {
    for (said, buffer, fits) in [
        (SAY_RGB, RGB, true),
        (SAY_RGB, NV12, false),
        (SAY_YUV, NV12, true),
        (SAY_YUV, RGB, false),
        (SAY_YUV, BufferChange::Removed, true),
        (SAY_YUV, BufferChange::Same, true),
    ] {
        for replayed in [false, true] {
            let mut desk = Desk::new();
            let (mut app, _, object) = start(&mut desk);
            let id = desk.only_surface();
            say(&mut app, object, said);
            desk.roundtrip(&mut app);
            check(&mut desk, id, buffer, replayed);
            if fits || replayed {
                desk.roundtrip(&mut app);
            } else {
                refused(&mut desk, &mut app, 3);
            }
        }
    }
}

#[test]
fn a_buffer_from_before_counts_until_it_is_taken_away() {
    let mut desk = Desk::new();
    let (mut app, _, object) = start(&mut desk);
    let id = desk.only_surface();
    // Nothing is said, so anything goes.
    check(&mut desk, id, NV12, false);
    check(&mut desk, id, RGB, false);
    check(&mut desk, id, BufferChange::Removed, false);
    say(&mut app, object, SAY_YUV);
    desk.roundtrip(&mut app);
    check(&mut desk, id, BufferChange::Same, false);
    desk.roundtrip(&mut app);

    // Nothing is said once the object is gone, with no commit in between.
    app.call(object, "destroy", vec![]);
    desk.roundtrip(&mut app);
    check(&mut desk, id, RGB, false);
    desk.roundtrip(&mut app);

    let manager = app.global(MANAGER);
    let surface = *app
        .live()
        .iter()
        .find(|(_, o)| o.0.name == "wl_surface")
        .unwrap()
        .0;
    let object = app.call(manager, "get_surface", vec![A::O(surface)]);
    say(&mut app, object, SAY_YUV);
    desk.roundtrip(&mut app);
    check(&mut desk, id, BufferChange::Same, false);
    refused(&mut desk, &mut app, 3);
}
