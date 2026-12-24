//! Tier 3: `lock_fade` lets the lock client fade its surface over the live desktop. Whatever goes
//! wrong ends in a lock without the desktop, and `locked` never comes before that.

use std::time::{Duration, Instant};

use poise_harness::input_client::InputTestClient;
use poise_harness::{HeadlessCompositor, RecordedPointerEvent, WaylandTestClient, wait};
use serde_json::Value;

fn dump(comp: &HeadlessCompositor) -> Value {
    serde_json::from_str(&comp.run_command("poise_debug_dump")).expect("debug dump json")
}

fn phase(comp: &HeadlessCompositor) -> String {
    let dump = dump(comp);
    dump["lock_fade"].as_str().expect("lock_fade").to_owned()
}

#[track_caller]
fn wait_for_phase(comp: &HeadlessCompositor, want: &str) {
    let mut patience = wait::Patience::new();
    while phase(comp) != want {
        assert!(!patience.exhausted(), "still {}, want {want}", phase(comp));
        std::thread::sleep(wait::POLL);
    }
}

fn arm(comp: &HeadlessCompositor, ms: u32) {
    let reply = comp.run_command(&format!("lock_fade on {ms}"));
    assert_eq!(reply, r#"[ { "success": true } ]"#);
}

/// Ask for the lock and get its surface configured, without drawing.
fn request_lock(comp: &HeadlessCompositor) -> WaylandTestClient {
    let mut locker = WaylandTestClient::connect(&comp.wayland_socket);
    let qh = locker.queue.handle();
    let state = &mut locker.state;
    let lock = state.session_lock_mgr.as_ref().unwrap().lock(&qh, ());
    let surface = state.compositor.as_ref().unwrap().create_surface(&qh, ());
    let lock_surface = lock.get_lock_surface(&surface, state.output.as_ref().unwrap(), &qh, ());
    state.surface = Some(surface);
    state.session_lock = Some(lock);
    state.lock_surface = Some(lock_surface);
    assert!(
        locker.pump_until(|s| s.pending_lock_configure.is_some()),
        "the lock surface must be configured"
    );
    let (serial, w, h) = locker.state.pending_lock_configure.take().unwrap();
    locker.state.last_configure_size = Some((w as i32, h as i32));
    locker
        .state
        .lock_surface
        .as_ref()
        .unwrap()
        .ack_configure(serial);
    locker
}

fn draw(locker: &mut WaylandTestClient, alpha: f32) {
    locker.set_alpha_multiplier(alpha);
    locker.commit_solid_shm_buffer(0xFF10_1014);
}

fn locked_event(locker: &mut WaylandTestClient) -> bool {
    locker.pump(Duration::from_millis(80));
    locker.state.session_locked_event
}

fn unlock(locker: &mut WaylandTestClient) {
    let lock = locker.state.session_lock.take().unwrap();
    lock.unlock_and_destroy();
    locker.pump(Duration::from_millis(60));
}

#[test]
fn the_client_fades_the_lock_in_and_out() {
    let comp = HeadlessCompositor::start_with_patient_lock(640, 360, false);
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("app", "demo");
    arm(&comp, 60_000);
    let mut locker = request_lock(&comp);

    // Invisible, but the client must get its frame callbacks or the fade never moves.
    draw(&mut locker, 0.0);
    let frames = locker.state.frames_done;
    locker.request_frame();
    assert!(locker.wait_for_frames(frames + 1) > frames, "no frame at 0");
    draw(&mut locker, 0.5);
    assert_eq!(phase(&comp), "in");
    assert!(
        !locked_event(&mut locker),
        "locked while the desktop is still on screen"
    );
    assert_eq!(dump(&comp)["session_locked"], true, "input is cut at once");

    draw(&mut locker, 1.0);
    assert!(
        locker.pump_until(|s| s.session_locked_event),
        "locked once the lock covers the desktop"
    );
    assert_eq!(phase(&comp), "held");

    draw(&mut locker, 0.5);
    assert_eq!(phase(&comp), "out");
    assert_eq!(dump(&comp)["session_locked"], true);
    draw(&mut locker, 0.0);
    unlock(&mut locker);
    assert_eq!(phase(&comp), "off");
    assert_eq!(dump(&comp)["session_locked"], false);

    // One lock takes one arming.
    let mut locker = request_lock(&comp);
    assert_eq!(phase(&comp), "off");
    assert!(locked_event(&mut locker));
}

#[test]
fn a_client_that_draws_nothing_gets_a_cut() {
    let comp = HeadlessCompositor::start(640, 360);
    arm(&comp, 60_000);
    let mut locker = request_lock(&comp);
    wait_for_phase(&comp, "cut");
    assert!(locker.pump_until(|s| s.session_locked_event));
}

/// The first lock of a session on a busy machine: its first frame took longer than 250 ms.
#[test]
fn a_client_that_is_slow_to_draw_still_fades() {
    let mut patience = wait::Patience::new();
    loop {
        let comp = HeadlessCompositor::start(640, 360);
        arm(&comp, 60_000);
        let asked = Instant::now();
        let mut locker = request_lock(&comp);
        std::thread::sleep(Duration::from_millis(300));
        draw(&mut locker, 0.5);
        let phase = phase(&comp);
        // A loaded machine can miss the 500 ms limit too; such a round says nothing.
        if phase == "cut" && asked.elapsed() >= Duration::from_millis(500) {
            assert!(!patience.exhausted(), "never drawn within 500 ms");
            continue;
        }
        assert_eq!(phase, "in");
        draw(&mut locker, 1.0);
        assert!(locker.pump_until(|s| s.session_locked_event));
        return;
    }
}

#[test]
fn a_fade_that_stops_is_cut_at_its_deadline_and_may_still_fade_out() {
    let comp = HeadlessCompositor::start(640, 360);
    arm(&comp, 400);
    let mut locker = request_lock(&comp);
    draw(&mut locker, 0.5);
    wait_for_phase(&comp, "cut");
    assert!(locker.pump_until(|s| s.session_locked_event));
    // A lower alpha after the cut does not bring the desktop back; full alpha hands it back.
    draw(&mut locker, 0.2);
    assert_eq!(phase(&comp), "cut");
    draw(&mut locker, 1.0);
    assert_eq!(phase(&comp), "held");
    draw(&mut locker, 0.9);
    assert_eq!(phase(&comp), "out");
    wait_for_phase(&comp, "cut");
}

#[test]
fn a_client_that_dies_in_its_fade_leaves_no_desktop_and_the_next_one_cuts() {
    let comp = HeadlessCompositor::start_with_patient_lock(640, 360, false);
    arm(&comp, 60_000);
    let mut locker = request_lock(&comp);
    draw(&mut locker, 0.5);
    assert_eq!(phase(&comp), "in");
    drop(locker);
    wait_for_phase(&comp, "cut");
    assert_eq!(dump(&comp)["session_locked"], true);

    arm(&comp, 60_000);
    let mut next = request_lock(&comp);
    assert_eq!(phase(&comp), "off", "no fade over an older lock");
    assert!(next.pump_until(|s| s.session_locked_event));
}

/// The desktop is on screen while the lock fades in and out, but only as a picture.
#[test]
fn no_input_and_no_capture_goes_through_a_fading_lock() {
    const BTN_LEFT: u32 = 0x110;
    const KEY_X: u32 = 45;
    let comp = HeadlessCompositor::start_with_patient_lock(640, 360, true);
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("secrets", "demo");
    let win = comp.ai().get_desktop().unwrap().windows[0].id;
    let mut vnc = InputTestClient::connect(&comp.wayland_socket);
    vnc.create_virtual_pointer();
    vnc.virtual_pointer_motion_absolute(320, 180, 640, 360);
    vnc.virtual_pointer_button(BTN_LEFT, true);
    vnc.virtual_pointer_button(BTN_LEFT, false);
    vnc.roundtrip();
    app.pump(Duration::from_millis(60));
    let pressed = RecordedPointerEvent::Button {
        button: BTN_LEFT,
        pressed: true,
    };
    assert!(
        app.state.pointer_events.contains(&pressed),
        "the input works"
    );

    arm(&comp, 60_000);
    let mut locker = request_lock(&comp);
    let mut ai = comp.ai();
    let mut check = |app: &mut WaylandTestClient, want: &str| {
        assert_eq!(phase(&comp), want);
        app.pump(Duration::from_millis(40));
        app.clear_input_events();
        vnc.virtual_pointer_motion_absolute(300, 170, 640, 360);
        vnc.virtual_pointer_button(BTN_LEFT, true);
        vnc.virtual_pointer_button(BTN_LEFT, false);
        vnc.roundtrip();
        for down in [1, 0] {
            comp.run_command(&format!("poise_key {KEY_X} {down}"));
        }
        app.pump(Duration::from_millis(60));
        assert_eq!(app.state.pointer_events, vec![], "pointer, fading {want}");
        assert_eq!(app.state.keyboard_events, vec![], "keys, fading {want}");
        assert!(
            ai.capture_window(win, None).is_err(),
            "capture, fading {want}"
        );
        assert_eq!(phase(&comp), want, "still fading");
    };
    draw(&mut locker, 0.5);
    check(&mut app, "in");
    draw(&mut locker, 1.0);
    assert!(locker.pump_until(|s| s.session_locked_event));
    draw(&mut locker, 0.5);
    check(&mut app, "out");
    draw(&mut locker, 0.0);
    unlock(&mut locker);
}

/// Screens that turn off (lid, idle) end the fade, and come back on with the lock.
#[test]
fn a_screen_that_turns_off_during_the_fade_cuts() {
    let comp = HeadlessCompositor::start_with_patient_lock(640, 360, false);
    arm(&comp, 60_000);
    let mut locker = request_lock(&comp);
    draw(&mut locker, 0.5);
    assert_eq!(phase(&comp), "in");
    comp.run_command("output * power off");
    wait_for_phase(&comp, "cut");
    comp.run_command("output * power on");
    locker.pump(Duration::from_millis(60));
    assert_eq!(phase(&comp), "cut");
    assert!(locker.state.session_locked_event);
}
