//! Tier 3: while the session is locked nothing reads or drives the windows behind the lock screen,
//! whoever asks and over whichever socket.

use std::time::Duration;

use poise_ai::{
    AiClient, AiClientError, ERR_SESSION_LOCKED, KeyAction, PointerAction, VirtualPointerButton,
    VisualChangeWaitResult,
};
use poise_config::sway::parse_sway_config;
use poise_harness::common::unlock;
use poise_harness::input_client::InputTestClient;
use poise_harness::{
    HeadlessCompositor, RecordedKeyboardEvent, RecordedPointerEvent, WaylandTestClient, wait,
};
use serde_json::{Value, json};

const BTN_LEFT: u32 = 0x110;

/// Lock the session with a drawn lock surface and wait for `locked`.
fn lock(comp: &HeadlessCompositor) -> WaylandTestClient {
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
        locker.pump_until(|s| s.session_locked_event && s.pending_lock_configure.is_some()),
        "session must lock"
    );
    let (serial, _, _) = locker.state.pending_lock_configure.take().unwrap();
    let lock_surface = locker.state.lock_surface.as_ref().unwrap();
    lock_surface.ack_configure(serial);
    locker.commit_solid_shm_buffer(0xFF10_1014);
    locker
}

fn open_app(comp: &HeadlessCompositor) -> (WaylandTestClient, u64) {
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("secrets", "demo");
    let id = comp.ai().get_desktop().unwrap().windows[0].id;
    (app, id)
}

#[track_caller]
fn assert_refused<T: std::fmt::Debug>(what: &str, result: Result<T, AiClientError>) {
    match result {
        Err(AiClientError::Rpc { code, message }) => {
            assert_eq!(code, ERR_SESSION_LOCKED, "{what}: {message}");
            assert!(message.contains("session is locked"), "{what}: {message}");
        }
        other => panic!("{what} must be refused while locked, got {other:?}"),
    }
}

#[test]
fn locked_session_refuses_every_capture() {
    let comp = HeadlessCompositor::start_with_gles(640, 360, Default::default(), false);
    let (mut app, win) = open_app(&comp);
    let mut ai = comp.ai();
    let before = ai
        .capture_window(win, None)
        .expect("capture while unlocked");

    let mut locker = lock(&comp);
    assert_refused("capture", ai.capture_window(win, None));
    assert_refused(
        "capture if changed",
        ai.capture_window_if_changed(win, None, Some(&before.dhash64)),
    );
    assert_refused("diff", ai.capture_window_diff(win, None, Some(true), None));
    // A content hash is content: asking "is it still this one?" must not be answered.
    assert_refused(
        "visual wait",
        ai.wait_for_visual_change(win, Some("ffffffffffffffff"), None, Some(200)),
    );
    let png = tempfile::tempdir().unwrap();
    for cmd in ["poise_capture_png", "poise_screenshot"] {
        let path = png.path().join(cmd);
        let reply = comp.run_command(&format!("{cmd} {}", path.display()));
        assert!(reply.contains("session is locked"), "{cmd}: {reply}");
        std::thread::sleep(Duration::from_millis(50));
        assert!(!path.exists(), "{cmd} wrote a picture");
    }

    unlock(&mut locker);
    app.pump(Duration::from_millis(20));
    ai.capture_window(win, None).expect("capture after unlock");
}

/// A wait armed before the lock must not report what happens behind it, and must not lose it.
#[test]
fn visual_wait_is_silent_while_locked_and_wakes_after_unlock() {
    let comp = HeadlessCompositor::start(640, 360);
    let (mut app, win) = open_app(&comp);
    // Armed when `ai_call_armed` returns; the deadline only guards against a hang.
    let guard = wait::guard();
    let waiter = comp.ai_call_armed(
        "ai.wait_for_visual_change",
        json!({ "window_id": win, "timeout_ms": guard.as_millis() as u64 }),
        guard,
    );

    let mut locker = lock(&comp);
    app.commit_solid_shm_buffer(0xFFEE_DD22);
    app.pump(Duration::from_millis(150));
    assert!(!waiter.is_finished(), "the wait answered while locked");

    unlock(&mut locker);
    let res: VisualChangeWaitResult =
        serde_json::from_value(waiter.join().unwrap().expect("wait result")).unwrap();
    assert!(res.changed && !res.timed_out, "{res:?}");
}

/// At its deadline a wait is refused too: no hash of the window, and no claim that nothing changed.
#[test]
fn visual_wait_that_ends_while_locked_is_refused() {
    // The wait must outlast the lock. A loaded machine can take longer than the deadline to
    // lock; then the wait timed out before the lock, which tests nothing, so try a longer one.
    let mut deadline_ms = 600;
    loop {
        let comp = HeadlessCompositor::start(640, 360);
        let (mut app, win) = open_app(&comp);
        let waiter = comp.ai_call_armed(
            "ai.wait_for_visual_change",
            json!({ "window_id": win, "timeout_ms": deadline_ms }),
            Duration::from_millis(deadline_ms),
        );
        let _locker = lock(&comp);
        app.commit_solid_shm_buffer(0xFFEE_DD22);
        app.pump(Duration::from_millis(20));
        let result = waiter.join().unwrap();
        let ended_before_the_lock = result
            .as_ref()
            .is_ok_and(|v| v["timed_out"] == true && v["changed"] == false);
        if ended_before_the_lock && deadline_ms < 60_000 {
            deadline_ms *= 4;
            continue;
        }
        assert_refused("wait at its deadline", result);
        break;
    }
}

#[test]
fn locked_session_refuses_injected_input() {
    let comp = HeadlessCompositor::start(640, 360);
    let (mut app, win) = open_app(&comp);
    let mut locker = lock(&comp);
    app.pump(Duration::from_millis(40));
    app.clear_input_events();

    let mut ai = comp.ai();
    let click = |ai: &mut AiClient| {
        ai.click_window(
            win,
            5.0,
            5.0,
            VirtualPointerButton::Left,
            PointerAction::Click,
        )
    };
    assert_refused("click", click(&mut ai));
    assert_refused("scroll", ai.scroll_window(win, 5.0, 5.0, 0.0, 15.0));
    assert_refused("key", ai.send_key(win, "Return", &[], KeyAction::Tap));
    assert_refused("text", ai.type_text(win, "rm -rf"));
    app.pump(Duration::from_millis(60));
    assert_eq!(app.state.pointer_events, vec![]);
    assert_eq!(app.state.keyboard_events, vec![]);

    unlock(&mut locker);
    click(&mut ai).expect("click after unlock");
}

/// The window under the pointer keeps no pointer focus: a click or scroll without a motion first
/// would reach it behind the lock screen.
#[test]
fn lock_takes_the_pointer_away_from_the_window_under_it() {
    let comp = HeadlessCompositor::start(640, 360);
    let (mut app, _) = open_app(&comp);
    let mut vnc = InputTestClient::connect(&comp.wayland_socket);
    vnc.create_virtual_pointer();
    vnc.virtual_pointer_motion_absolute(320, 180, 640, 360);
    // Held over the lock: the grab must go as well.
    vnc.virtual_pointer_button(BTN_LEFT, true);
    vnc.roundtrip();
    app.pump(Duration::from_millis(60));
    let pressed = RecordedPointerEvent::Button {
        button: BTN_LEFT,
        pressed: true,
    };
    assert!(app.state.pointer_events.contains(&pressed));

    let mut locker = lock(&comp);
    app.pump(Duration::from_millis(40));
    assert!(
        app.state
            .pointer_events
            .contains(&RecordedPointerEvent::Leave)
    );
    app.clear_input_events();
    locker.clear_input_events();
    vnc.virtual_pointer_button(BTN_LEFT, false);
    vnc.virtual_pointer_button(BTN_LEFT, true);
    vnc.virtual_pointer_button(BTN_LEFT, false);
    vnc.roundtrip();
    app.pump(Duration::from_millis(60));
    locker.pump(Duration::from_millis(20));
    assert_eq!(app.state.pointer_events, vec![]);
    assert!(locker.state.pointer_events.contains(&pressed));

    // And it comes back without a motion.
    unlock(&mut locker);
    app.pump(Duration::from_millis(40));
    app.clear_input_events();
    vnc.virtual_pointer_button(BTN_LEFT, true);
    vnc.virtual_pointer_button(BTN_LEFT, false);
    vnc.roundtrip();
    app.pump(Duration::from_millis(60));
    assert!(app.state.pointer_events.contains(&pressed));
}

/// A button that comes up behind the lock is done with: the next time the shell takes it, the app
/// hears nothing. One that goes down there comes up after the unlock too, so the pointer is free.
#[test]
fn a_button_that_is_down_over_a_lock_or_an_unlock_leaves_nothing_behind() {
    let comp = HeadlessCompositor::start(1200, 600);
    let mut tiles = pointer_on_the_first_keyboard_on_the_third(&comp);
    let run = |command: &str| comp.run_command(command);
    run("poise_button 272 1");
    assert!(tiles[0].wait_until(|s| s.buttons == [(272, true)]));
    let mut locker = lock(&comp);
    run("poise_button 272 0");
    unlock(&mut locker);
    assert!(tiles[0].wait_until(|s| s.pointer_inside));
    tiles[0].state.buttons.clear();
    // The shell's: a move that goes nowhere.
    run("poise_key 125 1");
    run("poise_button 272 1");
    run("poise_button 272 0");
    run("poise_key 125 0");
    tiles[0].pump_for(Duration::from_millis(60));
    assert_eq!(tiles[0].state.buttons, []);

    let mut locker = lock(&comp);
    run("poise_button 272 1");
    unlock(&mut locker);
    run("poise_button 272 0");
    run("poise_motion_abs 600 300");
    assert!(tiles[1].wait_until(|s| s.pointer_inside));
}

/// A lock that comes during a drag cancels it; the files must not land in the window under it.
#[test]
fn lock_cancels_a_drag_and_drop() {
    let comp = HeadlessCompositor::start(640, 360);
    let mut app = InputTestClient::connect(&comp.wayland_socket);
    app.bind_pointer();
    app.open_toplevel("files");
    let mut vnc = InputTestClient::connect(&comp.wayland_socket);
    vnc.create_virtual_pointer();
    vnc.virtual_pointer_motion_absolute(320, 180, 640, 360);
    vnc.virtual_pointer_button(BTN_LEFT, true);
    assert!(app.wait_until(|s| s.last_button_serial.is_some()));
    app.start_drag();
    vnc.virtual_pointer_motion_absolute(330, 190, 640, 360);
    // The drop would be taken from here on.
    assert!(
        app.wait_until(|s| s.drag_events.contains(&"action")),
        "{:?}",
        app.state.drag_events
    );

    let _locker = lock(&comp);
    app.wait_until(|s| {
        s.drag_events
            .iter()
            .any(|e| ["cancelled", "performed"].contains(e))
    });
    let events = &app.state.drag_events;
    assert!(events.contains(&"cancelled"), "{events:?}");
    assert!(!events.contains(&"drop"), "{events:?}");
}

#[test]
fn locked_bindings_still_run_and_others_do_not() {
    const VOLUME_UP: u32 = 115;
    const X: u32 = 45;
    let config = parse_sway_config(
        "xwayland disable\n\
         bindsym --locked XF86AudioRaiseVolume workspace locked-ok\n\
         bindsym x workspace open\n",
    );
    let comp = HeadlessCompositor::start_with_config(640, 360, config);
    let (mut app, _) = open_app(&comp);
    let mut locker = lock(&comp);
    app.pump(Duration::from_millis(40));
    app.clear_input_events();
    for key in [X, VOLUME_UP] {
        comp.run_command(&format!("poise_key {key} 1"));
        comp.run_command(&format!("poise_key {key} 0"));
    }
    app.pump(Duration::from_millis(40));
    locker.pump(Duration::from_millis(40));
    let names: Vec<String> = comp.get_workspaces().into_iter().map(|w| w.name).collect();
    assert!(names.contains(&"locked-ok".to_string()), "{names:?}");
    assert!(!names.contains(&"open".to_string()), "{names:?}");
    assert_eq!(app.state.keyboard_events, vec![]);
    assert!(
        locker
            .state
            .keyboard_events
            .iter()
            .any(|e| matches!(e, RecordedKeyboardEvent::Key { key, .. } if *key == X))
    );
}

/// Behind the lock no key event reaches the shell: the engine matches the locked
/// bindings itself and sends the shell only those.
#[test]
fn behind_the_lock_the_shell_gets_no_key_and_locked_bindings_run() {
    const VOLUME_UP: u32 = 115;
    const X: u32 = 45;
    let config = parse_sway_config(
        "xwayland disable\n\
         bindsym --locked XF86AudioRaiseVolume workspace locked-ok\n\
         bindsym x workspace open\n",
    );
    let comp = HeadlessCompositor::start_with_config(640, 360, config);
    let (_app, _) = open_app(&comp);
    let mut locker = lock(&comp);
    let dump = |comp: &HeadlessCompositor| -> Value {
        serde_json::from_str(&comp.inspect("dump")).expect("dump json")
    };
    let before = dump(&comp);
    for key in [X, VOLUME_UP, X] {
        comp.run_command(&format!("poise_key {key} 1"));
        comp.run_command(&format!("poise_key {key} 0"));
    }
    locker.pump(Duration::from_millis(40));
    let after = dump(&comp);
    assert_eq!(
        after["keys_to_shell"], before["keys_to_shell"],
        "no key event reaches the shell behind the lock"
    );
    let matched = |d: &Value| d["locked_bindings_matched"].as_u64().expect("count");
    assert!(
        matched(&after) > matched(&before),
        "the locked binding was matched: {after}"
    );
    let names: Vec<String> = comp.get_workspaces().into_iter().map(|w| w.name).collect();
    assert!(names.contains(&"locked-ok".to_string()), "{names:?}");
    assert!(!names.contains(&"open".to_string()), "{names:?}");

    unlock(&mut locker);
    let unlocked = dump(&comp);
    comp.run_command(&format!("poise_key {X} 1"));
    comp.run_command(&format!("poise_key {X} 0"));
    let typed = dump(&comp);
    let keys = |d: &Value| d["keys_to_shell"].as_u64().expect("count");
    assert_eq!(
        keys(&typed),
        keys(&unlocked) + 2,
        "unlocked, the shell hears keys again"
    );
}

/// Three tiles side by side, each with its own client. They opened under a pointer that did not
/// move: it rests on the first, and the keyboard is on the third, the newest. The shell never
/// heard that the pointer is over the first, so a motion there would focus it.
fn pointer_on_the_first_keyboard_on_the_third(comp: &HeadlessCompositor) -> [InputTestClient; 3] {
    comp.run_command("poise_motion_abs 200 300");
    let mut tiles = ["win-a", "win-b", "win-c"].map(|title| {
        let mut client = InputTestClient::connect(&comp.wayland_socket);
        client.bind_pointer();
        client.bind_keyboard();
        client.open_toplevel(title);
        client
    });
    assert!(tiles[2].wait_until(|s| s.keyboard_focused));
    assert!(tiles[0].wait_until(|s| !s.keyboard_focused && s.pointer_inside));
    tiles
}

/// The pointer comes back to the first tile and the keyboard to `focused`, and both stay.
#[track_caller]
fn assert_unlocked_with_keyboard_on(focused: usize, tiles: &mut [InputTestClient]) {
    assert!(
        tiles[focused].wait_until(|s| s.keyboard_focused),
        "the keyboard comes back to window {focused}"
    );
    assert!(
        tiles[0].wait_until(|s| s.pointer_inside),
        "the pointer enters what is under it"
    );
    for tile in tiles.iter_mut() {
        tile.pump_for(Duration::from_millis(100));
    }
    let keyboards: Vec<bool> = tiles.iter().map(|t| t.state.keyboard_focused).collect();
    let wanted: Vec<bool> = (0..tiles.len()).map(|i| i == focused).collect();
    assert_eq!(keyboards, wanted, "only window {focused} has the keyboard");
}

/// The mouse did not move, so it takes no focus: as in sway, the window that had the keyboard
/// before the lock has it after it, wherever the pointer is.
#[test]
fn an_unlock_gives_the_keyboard_back_to_the_window_that_had_it() {
    let comp = HeadlessCompositor::start(1200, 600);
    let mut tiles = pointer_on_the_first_keyboard_on_the_third(&comp);
    let mut locker = lock(&comp);
    assert!(tiles[0].wait_until(|s| !s.pointer_inside));
    assert!(tiles[2].wait_until(|s| !s.keyboard_focused));
    unlock(&mut locker);
    assert_unlocked_with_keyboard_on(2, &mut tiles);

    // A real motion focuses again, also into the window the pointer was on all the time.
    comp.run_command("poise_motion_abs 600 300");
    assert!(tiles[1].wait_until(|s| s.keyboard_focused));
    comp.run_command("poise_motion_abs 200 300");
    assert!(tiles[0].wait_until(|s| s.keyboard_focused));
}

/// The mouse moved behind the lock to another window. That takes no focus at the unlock, and
/// the next motion does.
#[test]
fn a_mouse_that_moved_behind_the_lock_focuses_with_its_next_motion() {
    let comp = HeadlessCompositor::start(1200, 600);
    let mut tiles = pointer_on_the_first_keyboard_on_the_third(&comp);
    let mut locker = lock(&comp);
    comp.run_command("poise_motion_abs 600 300");
    unlock(&mut locker);
    assert!(tiles[1].wait_until(|s| s.pointer_inside));
    assert!(tiles[2].wait_until(|s| s.keyboard_focused));
    tiles[1].pump_for(Duration::from_millis(100));
    assert!(!tiles[1].state.keyboard_focused);

    comp.run_command("poise_motion_abs 602 300");
    assert!(tiles[1].wait_until(|s| s.keyboard_focused));
}

/// The window that had the keyboard closed behind the lock: the one focused before it has it.
#[test]
fn an_unlock_after_the_focused_window_closed_goes_to_the_one_before_it() {
    let comp = HeadlessCompositor::start(1200, 600);
    let [a, b, c] = pointer_on_the_first_keyboard_on_the_third(&comp);
    let mut locker = lock(&comp);
    drop(c);
    wait::wait_for("the window that closed behind the lock is gone", || {
        !format!("{:?}", comp.get_tree()).contains("win-c")
    });
    unlock(&mut locker);
    assert_unlocked_with_keyboard_on(1, &mut [a, b]);
}

/// A lock client that dies and the one that takes over change nothing about that.
#[test]
fn an_unlock_by_a_second_lock_client_gives_the_keyboard_back_too() {
    let comp = HeadlessCompositor::start(1200, 600);
    let mut tiles = pointer_on_the_first_keyboard_on_the_third(&comp);
    drop(lock(&comp));
    wait::wait_for("the dead lock client's surface is gone", || {
        let state: Value = serde_json::from_str(&comp.inspect("v2")).expect("inspect json");
        state["lock_surface_count"] == 0
    });
    let mut second = lock(&comp);
    unlock(&mut second);
    assert_unlocked_with_keyboard_on(2, &mut tiles);
}
