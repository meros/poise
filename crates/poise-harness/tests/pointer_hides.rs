//! `seat <name> hide_cursor when-typing enable|disable` and `hide_cursor <ms>`, as sway: the
//! pointer hides at a key press or when the mouse is not used, and is back at the first use.

use poise_config::{FocusFollowsMouse, PoiseConfig};
use poise_harness::HeadlessCompositor;
use poise_harness::common::{lock, run, unlock};
use poise_harness::hosted::HostedDesk;
use poise_harness::input_client::InputTestClient;
use serde_json::Value;

const KEY_A: u32 = 30;
const KEY_SHIFT: u32 = 42;
const KEY_SUPER: u32 = 125;
const KEY_F: u32 = 33;
const BTN_LEFT: u32 = 0x110;

struct Desk {
    comp: HeadlessCompositor,
    app: InputTestClient,
}

impl Desk {
    /// A window over the whole screen, with the pointer on it.
    fn start(seat: &str) -> Self {
        let written = PoiseConfig::from_sway_config(&format!("bindsym Mod4+f nop\n{seat}\n"));
        let config = PoiseConfig {
            focus_follows_mouse: FocusFollowsMouse::No,
            input: written.input,
            custom_keybindings: written.custom_keybindings,
            ..HeadlessCompositor::plain_config()
        };
        let comp = HeadlessCompositor::start_with_manual_clock(1280, 720, config);
        let mut app = InputTestClient::connect(&comp.wayland_socket);
        app.bind_pointer();
        app.bind_keyboard();
        app.bind_relative_pointer();
        app.open_toplevel("app");
        run(&comp, "poise_motion_abs 100 100");
        assert!(app.wait_until(|s| s.pointer_inside && s.keyboard_focused));
        Self { comp, app }
    }

    fn typing() -> Self {
        Self::start("seat * hide_cursor when-typing enable")
    }

    fn run(&self, command: &str) {
        run(&self.comp, command);
    }

    fn press(&self, key: u32) {
        self.run(&format!("poise_key {key} 1"));
    }

    fn tap(&self, key: u32) {
        self.press(key);
        self.run(&format!("poise_key {key} 0"));
    }

    fn hidden(&self) -> bool {
        let v: Value =
            serde_json::from_str(&self.comp.run_command("poise_inspect_input")).expect("json");
        v["cursor_hidden"].as_bool().expect("cursor_hidden")
    }

    /// Whether the app has the pointer, once it has heard all.
    fn inside(&mut self) -> bool {
        self.app.roundtrip();
        self.app.state.pointer_inside
    }

    fn wait_ms(&self, ms: f32) {
        self.comp.tick_ms(ms);
        // The loop looks at its times when it wakes: this wakes it once more.
        self.run("nop");
    }
}

#[test]
fn typing_does_not_hide_the_pointer_unless_asked() {
    for seat in ["", "seat * hide_cursor when-typing disable"] {
        let mut desk = Desk::start(seat);
        desk.tap(KEY_A);
        assert!(!desk.hidden(), "{seat}");
        assert!(desk.inside(), "{seat}");
    }
}

#[test]
fn typing_hides_the_pointer_until_the_mouse_moves() {
    let mut desk = Desk::typing();
    assert!(!desk.hidden());
    desk.press(KEY_A);
    assert!(desk.hidden());
    assert!(
        !desk.inside(),
        "as in sway, the app hears that the pointer left"
    );
    desk.run(&format!("poise_key {KEY_A} 0"));
    assert!(desk.hidden());
    // The first movement, however small.
    desk.run("poise_motion_rel 0.3 0");
    assert!(!desk.hidden());
    assert!(desk.inside());
    // The release of a key hides nothing.
    desk.press(KEY_A);
    desk.run("poise_motion_rel 5 0");
    desk.run(&format!("poise_key {KEY_A} 0"));
    assert!(!desk.hidden());
}

/// Sway hides it at every key press: `cursor_notify_key_press` runs before the bindings.
#[test]
fn modifiers_and_shortcuts_hide_it_too_as_in_sway() {
    let desk = Desk::typing();
    desk.tap(KEY_SHIFT);
    assert!(desk.hidden());
    desk.run("poise_motion_rel 5 0");
    desk.press(KEY_SUPER);
    desk.run("poise_motion_rel 5 0");
    assert!(!desk.hidden());
    desk.tap(KEY_F);
    assert!(desk.hidden());
}

#[test]
fn a_click_a_gesture_and_a_warp_bring_it_back() {
    let mut desk = Desk::typing();
    for back in [
        format!("poise_button {BTN_LEFT} 1, poise_button {BTN_LEFT} 0"),
        "poise_gesture pinch 2 0 0 1.2 0".to_string(),
        "seat - cursor move 5 5".to_string(),
    ] {
        desk.tap(KEY_A);
        assert!(desk.hidden(), "{back}");
        assert!(!desk.inside(), "{back}");
        for command in back.split(", ") {
            desk.run(command);
        }
        assert!(!desk.hidden(), "{back}");
        assert!(desk.inside(), "{back}: the app has the pointer again");
    }
}

/// A key while a button is down (Shift in a drag): the app keeps what it holds.
#[test]
fn an_app_keeps_the_pointer_while_a_button_is_down() {
    let mut desk = Desk::typing();
    desk.run(&format!("poise_button {BTN_LEFT} 1"));
    desk.tap(KEY_SHIFT);
    assert!(desk.hidden());
    assert!(desk.inside());
    desk.run("poise_motion_rel 5 0");
    assert!(!desk.hidden());
    desk.run(&format!("poise_button {BTN_LEFT} 0"));
}

#[test]
fn a_game_that_holds_the_pointer_keeps_it_while_keys_are_used() {
    let mut desk = Desk::typing();
    desk.app.lock_pointer();
    assert!(desk.app.wait_until(|s| s.constraint_events == ["locked"]));
    for step in 1..=3 {
        desk.tap(KEY_A);
        desk.run(&format!("poise_motion_rel {step} 0"));
        assert!(desk.inside());
    }
    let seen = &desk.app.state.relative_motions;
    assert!(
        seen.ends_with(&[(1.0, 0.0), (2.0, 0.0), (3.0, 0.0)]),
        "{seen:?}"
    );
    assert_eq!(desk.app.state.constraint_events, ["locked"]);
}

#[test]
fn it_hides_behind_the_lock_and_is_back_there() {
    let mut desk = Desk::typing();
    let mut locker = lock(&desk.comp);
    desk.run("poise_motion_rel 5 0");
    desk.tap(KEY_A);
    assert!(desk.hidden());
    desk.run("poise_motion_rel 5 0");
    assert!(!desk.hidden());
    assert!(!desk.inside());
    unlock(&mut locker);
}

#[test]
fn it_hides_when_the_mouse_is_not_used() {
    let mut desk = Desk::start("seat * hide_cursor 1000");
    desk.wait_ms(900.0);
    assert!(!desk.hidden());
    desk.run("poise_motion_rel 1 0");
    desk.wait_ms(900.0);
    assert!(!desk.hidden(), "the time starts again at each use");
    // Keys are no use of the mouse.
    desk.tap(KEY_A);
    desk.wait_ms(200.0);
    assert!(desk.hidden());
    assert!(!desk.inside());
    desk.run("poise_motion_rel 1 0");
    assert!(!desk.hidden());
    assert!(desk.inside());

    // Not while a button is down; the time starts when it comes up.
    desk.run(&format!("poise_button {BTN_LEFT} 1"));
    desk.wait_ms(5000.0);
    assert!(!desk.hidden());
    desk.run(&format!("poise_button {BTN_LEFT} 0"));
    desk.wait_ms(900.0);
    assert!(!desk.hidden());
    desk.wait_ms(200.0);
    assert!(desk.hidden());
}

/// The time runs out in a loop that sleeps: nothing else wakes it.
#[test]
fn the_time_runs_out_by_itself() {
    let mut config = HeadlessCompositor::plain_config();
    config.input.hide_cursor.after_ms = Some(300);
    let comp = HeadlessCompositor::start_with_config(1280, 720, config);
    let mut app = InputTestClient::connect(&comp.wayland_socket);
    app.bind_pointer();
    app.open_toplevel("app");
    run(&comp, "poise_motion_abs 100 100");
    assert!(app.wait_until(|s| s.pointer_inside));
    assert!(app.wait_until(|s| !s.pointer_inside), "it never hid");
}

#[test]
fn it_is_a_command_too() {
    let desk = Desk::start("");
    desk.run("seat seat0 hide_cursor when-typing enable");
    desk.tap(KEY_A);
    assert!(desk.hidden());
    desk.run("poise_motion_rel 1 0");
    desk.run("seat * hide_cursor when-typing disable");
    desk.tap(KEY_A);
    assert!(!desk.hidden());
    // Less than 100 ms counts as 100, and 0 is never.
    desk.run("seat * hide_cursor 1");
    desk.wait_ms(90.0);
    assert!(!desk.hidden());
    desk.wait_ms(20.0);
    assert!(desk.hidden());
    desk.run("poise_motion_rel 1 0");
    desk.run("seat * hide_cursor 0");
    desk.wait_ms(60_000.0);
    assert!(!desk.hidden());
    let reply = desk.comp.run_command("seat * hide_cursor soon");
    assert!(reply.contains("\"success\": false"), "{reply}");
}

#[test]
fn a_live_switch_keeps_what_the_command_said() {
    let desk = HostedDesk::start_with(&["--probation", "0"], &[]);
    let ok = |command: &str| {
        let reply = desk.command(command);
        assert!(!reply.contains("false"), "{command}: {reply}");
    };
    let hidden = || {
        let v: Value = serde_json::from_str(&desk.command("poise_inspect_input")).expect("json");
        v["cursor_hidden"] == true
    };
    ok("seat * hide_cursor when-typing enable");
    let (switched, reply) = desk.ctl(&["switch"]);
    assert!(switched, "{reply}");
    ok("poise_motion_rel 5 0");
    assert!(!hidden());
    ok(&format!("poise_key {KEY_A} 1"));
    assert!(hidden());
    ok(&format!("poise_key {KEY_A} 0"));
}
