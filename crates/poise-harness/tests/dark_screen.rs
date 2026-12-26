//! What apps hear of a screen whose power is off: nothing that lets them draw, until it is on
//! again. Only the lock goes on.

use std::time::Duration;

use poise_harness::capture::CaptureClient;
use poise_harness::common::{flat_config, lock, run, still_config, unlock};
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use wayland_client::protocol::wl_shm::Format;

const RED: u32 = 0xFFD0_3020;
const BLUE: u32 = 0xFF20_40D0;
/// Long enough for several frames at 60 Hz.
const A_WHILE: Duration = Duration::from_millis(250);

fn open(comp: &HeadlessCompositor, name: &str) -> WaylandTestClient {
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel(name, name);
    app.commit_solid_shm_buffer(RED);
    app.pump(A_WHILE);
    app
}

/// Whether `app`, which asks for its next frame, gets it within a while.
fn may_draw(app: &mut WaylandTestClient) -> bool {
    let before = app.state.frames_done;
    app.draw(BLUE);
    app.frames_after(A_WHILE) > before
}

#[test]
fn a_dark_screen_lets_no_app_draw_and_a_lit_one_at_once() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut app = open(&comp, "video");
    assert!(may_draw(&mut app), "in sight");
    let frames = app.state.frames_done;
    for power in ["output * power off", "output * dpms off"] {
        run(&comp, power);
        assert!(!may_draw(&mut app), "{power}");
        // The app waits, as on a hidden workspace, and hears at once when it can go on.
        run(&comp, "output * power on");
        assert!(app.wait_for_frames(frames + 1) > frames, "after {power}");
        assert!(may_draw(&mut app), "goes on after {power}");
    }
}

#[test]
fn only_the_dark_one_of_two_screens_stops() {
    let comp = HeadlessCompositor::start_with_two_outputs(640, 360, still_config());
    let mut first = open(&comp, "first");
    run(&comp, "focus output HEADLESS-2");
    let mut second = open(&comp, "second");
    run(&comp, "output HEADLESS-2 power off");
    assert!(may_draw(&mut first), "on the lit screen");
    assert!(!may_draw(&mut second), "on the dark screen");
}

/// A lock that fades out before it unlocks counts its frames: without them it would never unlock.
#[test]
fn the_lock_goes_on_in_the_dark() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut app = open(&comp, "app");
    let mut locker = lock(&comp);
    run(&comp, "output * power off");
    assert!(may_draw(&mut locker), "the lock");
    assert!(!may_draw(&mut app), "the app behind it");
    unlock(&mut locker);
    run(&comp, "output * power on");
    assert!(may_draw(&mut app), "unlocked and lit");

    // One that starts in the dark.
    run(&comp, "output * power off");
    let mut locker = lock(&comp);
    assert!(may_draw(&mut locker), "a lock that starts in the dark");
}

/// A call that shares a window goes on when the screen turns off.
#[test]
fn a_window_whose_picture_is_awaited_draws_in_the_dark() {
    let comp = HeadlessCompositor::start_with_gles(640, 360, flat_config(), false);
    let mut app = open(&comp, "shared");
    let mut cap = CaptureClient::connect(&comp.wayland_socket);
    let session = cap.ext_toplevel_session("shared");
    cap.capture_ext(&session, Format::Argb8888).expect("first");
    run(&comp, "output * power off");
    let before = app.state.frames_done;
    app.request_frame();
    let (_frame, _target) = cap.ask_ext(&session);
    assert!(app.wait_for_frames(before + 1) > before);
}
