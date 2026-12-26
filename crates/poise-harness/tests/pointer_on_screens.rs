//! The pointer cannot leave the screens. It used to be kept in one box around all of them, so
//! beside a smaller screen it went to where nothing is and was gone from sight.
//!
//! The rule itself is `poise_input::screens`; here it is every way that the pointer moves.

use poise_config::{FocusFollowsMouse, PoiseConfig};
use poise_harness::common::run;
use poise_harness::input_client::InputTestClient;
use poise_harness::{HeadlessCompositor, wait};
use serde_json::Value;

const BTN_LEFT: u32 = 0x110;
const KEY_SUPER: u32 = 125;
/// `[x, y, w, h]`: a big screen, and a laptop's to the right of it, in the middle of its height.
const BIG: [f64; 4] = [0.0, 0.0, 2560.0, 1440.0];
const LAPTOP: [f64; 4] = [2560.0, 300.0, 1440.0, 900.0];

struct Desk(HeadlessCompositor);

impl Desk {
    fn start() -> Self {
        let config = PoiseConfig {
            focus_follows_mouse: FocusFollowsMouse::No,
            ..HeadlessCompositor::plain_config()
        };
        let desk = Self(HeadlessCompositor::start_with_config(2560, 1440, config));
        desk.run("poise_add_virtual_output DP-1 1440 900");
        desk.run("output HEADLESS-1 pos 0 0, output DP-1 pos 2560 300");
        desk.wait_screens(&[BIG, LAPTOP]);
        desk.run("focus output HEADLESS-1");
        desk
    }

    fn run(&self, command: &str) {
        run(&self.0, command);
    }

    fn screens(&self) -> Vec<[f64; 4]> {
        let v2: Value =
            serde_json::from_str(&self.0.run_command("poise_inspect_v2")).expect("json");
        let outputs = v2["outputs"].as_array().expect("outputs");
        let mut all: Vec<_> = outputs
            .iter()
            .map(|o| ["x", "y", "w", "h"].map(|k| o["logical_rect"][k].as_f64().expect("a number")))
            .collect();
        all.sort_by(|a, b| a[0].total_cmp(&b[0]));
        all
    }

    fn wait_screens(&self, wanted: &[[f64; 4]]) {
        wait::wait_for("the screens to be in their places", || {
            self.screens() == wanted
        });
    }

    fn input(&self) -> Value {
        serde_json::from_str(&self.0.run_command("poise_inspect_input")).expect("json")
    }

    /// Where the pointer is, which is always on a screen.
    #[track_caller]
    fn pointer(&self) -> [f64; 2] {
        let input = self.input();
        let at = ["x", "y"].map(|k| input["pointer"][k].as_f64().expect("a number"));
        let on = |s: &[f64; 4]| {
            (s[0]..s[0] + s[2]).contains(&at[0]) && (s[1]..s[1] + s[3]).contains(&at[1])
        };
        let screens = self.screens();
        assert!(screens.iter().any(on), "{at:?} is on none of {screens:?}");
        at
    }

    fn put(&self, x: f64, y: f64) {
        self.run(&format!("poise_motion_abs {x} {y}"));
    }

    /// Move the mouse, and look where the pointer is then.
    #[track_caller]
    fn mouse(&self, dx: f64, dy: f64) -> [f64; 2] {
        self.run(&format!("poise_motion_rel {dx} {dy}"));
        self.pointer()
    }

    fn button(&self, down: bool) {
        self.run(&format!("poise_button {BTN_LEFT} {}", u8::from(down)));
    }
}

#[track_caller]
fn near(at: [f64; 2], wanted: [f64; 2]) {
    let off = (at[0] - wanted[0]).abs().max((at[1] - wanted[1]).abs());
    assert!(off < 0.02, "{at:?}, not {wanted:?}");
}

#[test]
fn the_mouse_slides_along_an_edge_and_crosses_where_screens_touch() {
    let desk = Desk::start();
    // Above the laptop's screen there is nothing.
    desk.put(2500.0, 100.0);
    near(desk.mouse(200.0, 20.0), [2560.0, 120.0]);
    // A fast flick, whose end is nearer to the laptop than to where it left.
    near(desk.mouse(1200.0, 10.0), [2560.0, 130.0]);
    // Beside it there is.
    near(desk.mouse(0.0, 400.0), [2560.0, 530.0]);
    near(desk.mouse(100.0, 0.0), [2660.0, 530.0]);
    // Up and down from there: the laptop's edges.
    near(desk.mouse(30.0, -900.0), [2690.0, 300.0]);
    near(desk.mouse(30.0, 2000.0), [2720.0, 1200.0]);
    near(desk.mouse(-400.0, 0.0), [2320.0, 1200.0]);
    near(desk.mouse(0.0, 900.0), [2320.0, 1440.0]);
}

#[test]
fn a_pointer_that_is_put_beside_a_screen_lands_on_it() {
    let desk = Desk::start();
    desk.put(3000.0, 100.0);
    near(desk.pointer(), [3000.0, 300.0]);
    desk.run("seat - cursor set 3000 1400");
    near(desk.pointer(), [3000.0, 1200.0]);
    // As the mouse: the way there leaves the big screen where nothing touches it.
    desk.run("seat - cursor set 2500 100");
    desk.run("seat - cursor move 1200 0");
    near(desk.pointer(), [2560.0, 100.0]);
}

#[test]
fn it_goes_with_its_screen_and_to_another_one_when_that_goes() {
    let desk = Desk::start();
    desk.put(3900.0, 1100.0);
    // The screen moves: the same place on it.
    desk.run("output DP-1 pos 2560 0");
    desk.wait_screens(&[BIG, [2560.0, 0.0, 1440.0, 900.0]]);
    near(desk.pointer(), [3900.0, 800.0]);
    // The screens change places in one command.
    desk.run("output HEADLESS-1 pos 1440 0, output DP-1 pos 0 0");
    desk.wait_screens(&[[0.0, 0.0, 1440.0, 900.0], [1440.0, 0.0, 2560.0, 1440.0]]);
    near(desk.pointer(), [1340.0, 800.0]);
    // A larger scale leaves less room.
    desk.run("output HEADLESS-1 pos 720 0, output DP-1 scale 2");
    desk.wait_screens(&[[0.0, 0.0, 720.0, 450.0], [720.0, 0.0, 2560.0, 1440.0]]);
    near(desk.pointer(), [720.0, 450.0]);
    // Unplugged.
    desk.put(100.0, 440.0);
    desk.run("poise_remove_virtual_output DP-1");
    desk.wait_screens(&[[720.0, 0.0, 2560.0, 1440.0]]);
    near(desk.pointer(), [720.0, 440.0]);
}

#[test]
fn the_window_under_the_pointer_after_a_screen_went_has_it() {
    let desk = Desk::start();
    desk.run("focus output DP-1");
    let mut app = InputTestClient::connect(&desk.0.wayland_socket);
    app.bind_pointer();
    app.open_toplevel("on-the-laptop");
    desk.put(2000.0, 500.0);
    app.roundtrip();
    assert!(!app.state.pointer_inside);
    desk.run("output HEADLESS-1 disable");
    desk.wait_screens(&[LAPTOP]);
    near(desk.pointer(), [2560.0, 500.0]);
    assert!(app.wait_until(|s| s.pointer_inside), "no wl_pointer.enter");
}

#[test]
fn what_is_dragged_stays_on_the_screens_too() {
    let desk = Desk::start();
    let mut a = InputTestClient::connect(&desk.0.wayland_socket);
    a.open_toplevel("a");
    let mut b = InputTestClient::connect(&desk.0.wayland_socket);
    b.open_toplevel("b");
    let flicks = |what: &str| {
        for (dx, dy) in [
            (300.0, 0.0),
            (1500.0, -40.0),
            (0.0, 500.0),
            (900.0, 0.0),
            (0.0, 3000.0),
            (5000.0, -9000.0),
            (-4500.0, 300.0),
        ] {
            let at = desk.mouse(dx, dy);
            println!("{what}: {at:?}");
            desk.0.tick_ms(16.0);
        }
    };
    // A tile, then a floating window, then a picture in the overview.
    for (what, before) in [
        ("tile", "floating disable"),
        ("window", "floating enable, move absolute position 1900 40"),
    ] {
        desk.run(before);
        desk.put(2300.0, 100.0);
        desk.run(&format!("poise_key {KEY_SUPER} 1"));
        desk.button(true);
        flicks(what);
        desk.button(false);
        desk.run(&format!("poise_key {KEY_SUPER} 0"));
        desk.pointer();
    }
    desk.run("floating disable");
    desk.run("poise_overview open");
    for _ in 0..60 {
        desk.0.tick_ms(16.0);
    }
    desk.put(1900.0, 700.0);
    desk.button(true);
    flicks("overview");
    desk.button(false);
    desk.pointer();
}

#[test]
fn a_confined_pointer_stays_on_the_screens_and_games_get_all_motion() {
    let desk = Desk::start();
    let mut game = InputTestClient::connect(&desk.0.wayland_socket);
    game.bind_pointer();
    game.bind_keyboard();
    game.bind_relative_pointer();
    game.open_toplevel("game");
    // It hangs over the big screen's right edge, above the laptop's.
    desk.run("floating enable, resize set 600 200, move absolute position 2300 50");
    desk.put(2400.0, 150.0);
    assert!(game.wait_until(|s| s.pointer_inside && s.keyboard_focused));

    // Against an edge the pointer stands, and the game hears the whole motion.
    near(desk.mouse(700.0, 3.0), [2560.0, 153.0]);
    assert!(game.wait_until(|s| s.relative_motions.contains(&(700.0, 3.0))));

    game.confine_pointer();
    assert!(game.wait_until(|s| s.constraint_events == ["confined"]));
    near(desk.mouse(-60.0, 0.0), [2500.0, 153.0]);
    near(desk.mouse(200.0, 4.0), [2560.0, 157.0]);
    assert!(game.wait_until(|s| s.relative_motions.contains(&(200.0, 4.0))));
}

#[test]
fn a_locked_pointer_keeps_its_place_on_a_screen_that_moves() {
    let desk = Desk::start();
    desk.run("focus output DP-1");
    let mut game = InputTestClient::connect(&desk.0.wayland_socket);
    game.bind_pointer();
    game.bind_keyboard();
    game.bind_relative_pointer();
    game.open_toplevel("game");
    desk.put(3000.0, 700.0);
    assert!(game.wait_until(|s| s.pointer_inside && s.keyboard_focused));
    game.lock_pointer();
    assert!(game.wait_until(|s| s.constraint_events == ["locked"]));
    near(desk.mouse(5000.0, 0.0), [3000.0, 700.0]);
    assert!(game.wait_until(|s| s.relative_motions.contains(&(5000.0, 0.0))));

    desk.run("output DP-1 pos 2560 0");
    desk.wait_screens(&[BIG, [2560.0, 0.0, 1440.0, 900.0]]);
    desk.0.tick_ms(16.0);
    near(desk.mouse(40.0, 0.0), [3000.0, 400.0]);
    assert!(game.wait_until(|s| s.relative_motions.contains(&(40.0, 0.0))));
    assert_eq!(game.state.constraint_events, ["locked"]);
}
