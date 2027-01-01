//! Tier 3: screen capture protocols (`zwlr_screencopy_manager_v1`, `ext-image-copy-capture-v1`
//! with output and foreign-toplevel sources) against the headless llvmpipe compositor.
//!
//! Regenerate goldens with `POISE_UPDATE_GOLDENS=1 cargo nextest run -p poise-harness`.

use std::path::PathBuf;
use std::time::Duration;

use poise_golden::Golden as _;
use poise_harness::capture::CaptureClient;
use poise_harness::common::flat_config;
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use poise_render::RgbaFrame;
use tempfile::TempDir;
use wayland_client::protocol::wl_shm;

const W: u32 = 320;
const H: u32 = 180;
const RED: u32 = 0xFFD0_3020;
const BLUE: u32 = 0xFF20_40D0;

fn golden(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("goldens")
        .join(name)
}

/// Two side-by-side tiles: red "left" and blue "right".
fn two_tiles(comp: &HeadlessCompositor) -> (WaylandTestClient, WaylandTestClient) {
    let mut left = WaylandTestClient::connect(&comp.wayland_socket);
    left.open_toplevel("left", "capture.left");
    let mut right = WaylandTestClient::connect(&comp.wayland_socket);
    right.open_toplevel("right", "capture.right");
    left.wait_for_size((W as i32 / 2, H as i32));
    right.wait_for_size((W as i32 / 2, H as i32));
    left.commit_solid_shm_buffer(RED);
    right.commit_solid_shm_buffer(BLUE);
    left.pump(Duration::from_millis(80));
    right.pump(Duration::from_millis(80));
    (left, right)
}

fn assert_reddish(frame: &RgbaFrame, x: u32, y: u32) {
    let px = frame.pixel(x, y);
    assert!(
        px[0] > 150 && px[2] < 90,
        "expected red at ({x},{y}): {px:?}"
    );
}

fn assert_bluish(frame: &RgbaFrame, x: u32, y: u32) {
    let px = frame.pixel(x, y);
    assert!(
        px[2] > 150 && px[0] < 90,
        "expected blue at ({x},{y}): {px:?}"
    );
}

#[test]
fn wlr_screencopy_matches_compositor_render_and_golden() {
    let comp = HeadlessCompositor::start_with_gles(W, H, flat_config(), true);
    let (_left, _right) = two_tiles(&comp);

    let mut cap = CaptureClient::connect(&comp.wayland_socket);
    let frame = cap.capture_wlr(None).expect("screencopy capture");
    let (fmt, w, h, stride) = cap.state.events.wlr_buffer.expect("buffer event");
    assert_eq!(fmt, u32::from(wl_shm::Format::Xrgb8888));
    assert_eq!((w, h, stride), (W, H, W * 4));
    assert!(cap.state.events.buffer_done, "v3 buffer_done");

    assert_reddish(&frame, 40, 90);
    assert_bluish(&frame, 280, 90);

    // Same pixels as the compositor's own offscreen render of the scene.
    let tmp = TempDir::new().unwrap();
    let (reference, _) = comp.capture_png(tmp.path().join("reference.png"));
    let mut reference = reference;
    for px in reference.data.chunks_exact_mut(4) {
        px[3] = 255; // Xrgb8888 drops alpha.
    }
    let (diff, _) = frame.diff(&reference, 2).unwrap();
    assert_eq!(
        diff.differing_pixels, 0,
        "screencopy differs from render: {diff:?}"
    );

    frame
        .assert_matches_golden(golden("screencopy_two_tiles.png"), 3, 0.002)
        .unwrap();
}

#[test]
fn wlr_screencopy_region_and_copy_with_damage() {
    let comp = HeadlessCompositor::start_with_gles(W, H, flat_config(), true);
    let (mut left, _right) = two_tiles(&comp);
    let mut cap = CaptureClient::connect(&comp.wayland_socket);

    // Logical region straddling both tiles.
    let region = cap
        .capture_wlr(Some((120, 40, 80, 50)))
        .expect("region capture");
    assert_eq!((region.width, region.height), (80, 50));
    assert_reddish(&region, 10, 25);
    assert_bluish(&region, 70, 25);

    // copy_with_damage waits for new content, then reports where it changed.
    let frame = cap.wlr_request(false, None);
    let (_, w, h, _) = cap.state.events.wlr_buffer.unwrap();
    let target = cap.create_shm_target(w, h, wl_shm::Format::Xrgb8888);
    frame.copy_with_damage(&target.buffer);
    assert!(
        !cap.holds_within(Duration::from_millis(250), |e| e.ready || e.failed),
        "copy_with_damage must wait for damage"
    );
    left.commit_solid_shm_buffer(BLUE);
    assert!(
        cap.wait_until(|e| e.ready || e.failed),
        "copy_with_damage must complete after a commit"
    );
    assert!(cap.state.events.ready, "frame failed");
    assert!(
        !cap.state.events.damage.is_empty(),
        "damage events expected"
    );
    let damaged_left = cap
        .state
        .events
        .damage
        .iter()
        .any(|&(x, _, dw, _)| x < (W / 2) as i32 && dw > 0);
    assert!(
        damaged_left,
        "damage should cover the left tile: {:?}",
        cap.state.events.damage
    );
    assert_bluish(&target.read_frame(), 40, 90);
}

/// What changes while a recorder handles a picture is in its next one, once (#387).
#[test]
fn a_recorder_gets_what_changed_between_two_pictures() {
    let comp = HeadlessCompositor::start_with_gles(W, H, flat_config(), true);
    let (mut left, _right) = two_tiles(&comp);
    let mut recorder = CaptureClient::connect(&comp.wayland_socket);
    let first = recorder.capture_wlr(None).expect("the first picture");
    assert_reddish(&first, 40, 90);

    left.commit_solid_shm_buffer(BLUE);
    // Somebody else sees that it is on the screen.
    let mut other = CaptureClient::connect(&comp.wayland_socket);
    poise_harness::wait::wait_for("the blue window", || {
        let seen = other.capture_wlr(None).expect("a picture");
        let pixel = &seen.data[(90 * W as usize + 40) * 4..][..3];
        pixel[2] > pixel[0]
    });

    let frame = recorder.wlr_request(false, None);
    let target = recorder.create_shm_target(W, H, wl_shm::Format::Xrgb8888);
    frame.copy_with_damage(&target.buffer);
    assert!(
        recorder.wait_until(|e| e.ready || e.failed),
        "the change of before counts"
    );
    assert!(recorder.state.events.ready, "frame failed");
    assert!(!recorder.state.events.damage.is_empty(), "it says where");
    assert_bluish(&target.read_frame(), 40, 90);

    let frame = recorder.wlr_request(false, None);
    frame.copy_with_damage(&target.buffer);
    assert!(
        !recorder.holds_within(Duration::from_millis(250), |e| e.ready || e.failed),
        "it counts once"
    );
}

#[test]
fn ext_image_copy_capture_output_and_toplevel_sources() {
    let comp = HeadlessCompositor::start_with_gles(W, H, flat_config(), true);
    let (_left, _right) = two_tiles(&comp);
    let mut cap = CaptureClient::connect(&comp.wayland_socket);

    // Output source: constraints, then a full frame matching zwlr_screencopy.
    let session = cap.ext_output_session();
    assert!(!cap.state.events.session_stopped);
    assert_eq!(cap.state.events.session_size, Some((W, H)));
    for fmt in [wl_shm::Format::Xrgb8888, wl_shm::Format::Argb8888] {
        assert!(
            cap.state
                .events
                .session_shm_formats
                .contains(&u32::from(fmt)),
            "missing shm format {fmt:?}"
        );
    }
    let (ext_frame, events) = cap
        .capture_ext(&session, wl_shm::Format::Argb8888)
        .expect("ext output capture");
    assert_eq!(
        events.damage,
        vec![(0, 0, W as i32, H as i32)],
        "first frame is fully damaged"
    );
    let wlr_frame = cap.capture_wlr(None).unwrap();
    let (diff, _) = ext_frame.diff(&wlr_frame, 2).unwrap();
    assert_eq!(
        diff.differing_pixels, 0,
        "ext and wlr captures differ: {diff:?}"
    );

    // Foreign toplevel source: just the right window's buffer, nothing around it.
    let session = cap.ext_toplevel_session("right");
    assert!(
        !cap.state.events.session_stopped,
        "toplevel session stopped"
    );
    assert_eq!(cap.state.events.session_size, Some((W / 2, H)));
    let (win, _) = cap
        .capture_ext(&session, wl_shm::Format::Argb8888)
        .expect("ext toplevel capture");
    assert_eq!((win.width, win.height), (W / 2, H));
    for (x, y) in [(2, 2), (80, 90), (W / 2 - 3, H - 3)] {
        assert_bluish(&win, x, y);
        assert_eq!(win.pixel(x, y)[3], 255);
    }
}

#[test]
fn session_lock_hides_all_content_from_capture() {
    let comp = HeadlessCompositor::start_with_gles(W, H, flat_config(), true);
    let (_left, _right) = two_tiles(&comp);

    let mut locker = WaylandTestClient::connect(&comp.wayland_socket);
    let qh = locker.queue.handle();
    let lock = locker
        .state
        .session_lock_mgr
        .as_ref()
        .expect("ext_session_lock_manager_v1")
        .lock(&qh, ());
    let surface = locker
        .state
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let lock_surface =
        lock.get_lock_surface(&surface, locker.state.output.as_ref().unwrap(), &qh, ());
    locker.state.surface = Some(surface);
    locker.state.session_lock = Some(lock);
    locker.state.lock_surface = Some(lock_surface);
    locker.pump(Duration::from_millis(120));
    assert!(locker.state.session_locked_event, "session must lock");
    let (serial, _, _) = locker
        .state
        .pending_lock_configure
        .take()
        .expect("lock configure");
    locker
        .state
        .lock_surface
        .as_ref()
        .unwrap()
        .ack_configure(serial);
    // A bright lock screen: it must not leak into captures either.
    locker.commit_solid_shm_buffer(0xFFF0_F0F0);
    locker.pump(Duration::from_millis(80));

    let mut cap = CaptureClient::connect(&comp.wayland_socket);
    let frame = cap.capture_wlr(None).expect("capture while locked");
    for (x, y) in [(10, 10), (40, 90), (280, 90), (W - 1, H - 1)] {
        let px = frame.pixel(x, y);
        assert!(
            px[0] < 8 && px[1] < 8 && px[2] < 8,
            "locked capture leaked content at ({x},{y}): {px:?}"
        );
    }
}

/// Apps that wait for a picture and are gone: a recorder, and one that follows a screen and a window.
/// Nobody else notices.
#[test]
fn an_app_goes_while_it_waits_for_a_picture() {
    let comp = HeadlessCompositor::start_with_gles(W, H, flat_config(), true);
    let (mut left, _right) = two_tiles(&comp);
    let mut stays = CaptureClient::connect(&comp.wayland_socket);
    assert_reddish(&stays.capture_wlr(None).expect("a picture"), 40, 90);

    for _ in 0..3 {
        let mut recorder = CaptureClient::connect(&comp.wayland_socket);
        let frame = recorder.wlr_request(false, None);
        let target = recorder.create_shm_target(W, H, wl_shm::Format::Xrgb8888);
        frame.copy_with_damage(&target.buffer);
        let _ = recorder.queue.roundtrip(&mut recorder.state);

        let mut follows_screen = CaptureClient::connect(&comp.wayland_socket);
        let screen = follows_screen.ext_output_session();
        let first = follows_screen.capture_ext(&screen, wl_shm::Format::Argb8888);
        first.expect("the first picture");
        let _waits = follows_screen.ask_ext(&screen);

        let mut follows_window = CaptureClient::connect(&comp.wayland_socket);
        let window = follows_window.ext_toplevel_session("left");
        let first = follows_window.capture_ext(&window, wl_shm::Format::Argb8888);
        first.expect("the first picture");
        let _waits = follows_window.ask_ext(&window);

        for app in [&recorder, &follows_screen, &follows_window] {
            assert!(!app.state.events.ready, "it has to wait");
        }
    }

    // All of them are gone, and now there would be something to show.
    left.commit_solid_shm_buffer(BLUE);
    poise_harness::wait::wait_for("the blue window", || {
        let seen = stays.capture_wlr(None).expect("a picture");
        let pixel = &seen.data[(90 * W as usize + 40) * 4..][..3];
        pixel[2] > pixel[0]
    });
    let session = stays.ext_toplevel_session("left");
    let (window, _) = (stays.capture_ext(&session, wl_shm::Format::Argb8888)).expect("a picture");
    assert_bluish(&window, 40, 90);
}
