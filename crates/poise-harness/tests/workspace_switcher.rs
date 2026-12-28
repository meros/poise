//! The workspace switcher (`poise_workspace_switcher`): steps show where the user would go, and
//! only letting go of the modifier goes there, whatever happens in between.

use std::time::Duration;

use poise_config::PoiseConfig;
use poise_harness::common::{lock, run, unlock};
use poise_harness::hosted::HostedDesk;
use poise_harness::input_client::InputTestClient;
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use serde_json::{Value, json};

use crate::sway_shortcuts::{keymap, type_virtually};

const W: f64 = 1280.0;
const H: f64 = 720.0;

const ESCAPE: u32 = 1;
const TAB: u32 = 15;
const P: u32 = 25;
const SHIFT: u32 = 42;
const ALT: u32 = 56;
const X: u32 = 45;
const SUPER: u32 = 125;
const LEFT_BUTTON: u32 = 272;

const KEYS: &str = "set $mod Mod4\n\
    bindsym $mod+Tab poise_workspace_switcher next\n\
    bindsym $mod+Shift+Tab poise_workspace_switcher prev\n\
    bindsym Mod1+Tab poise_workspace_switcher next\n\
    bindsym $mod+p nop pinned\n\
    bindsym $mod+Escape nop escaped\n\
    bindsym $mod+x workspace 1\n";

struct Desk {
    comp: HeadlessCompositor,
    clients: Vec<WaylandTestClient>,
}

impl Desk {
    /// Workspaces 1 to `n` with a window each. The last one is shown.
    fn new(n: usize) -> Self {
        let parsed = poise_config::sway::parse_sway_config(KEYS);
        let mut config = PoiseConfig::default();
        config.layout.inner_gap = 0.0;
        config.layout.outer_gap = 0.0;
        config.appearance.border_width = 0.0;
        config.xwayland = poise_config::XwaylandMode::Disable;
        config.custom_keybindings = parsed.custom_keybindings;
        let mut desk = Self {
            comp: HeadlessCompositor::start_with_manual_clock(W as u32, H as u32, config),
            clients: Vec::new(),
        };
        for i in 1..=n {
            desk.run(&format!("workspace {i}"));
            desk.open(&format!("app{i}"));
        }
        desk
    }

    fn open(&mut self, name: &str) {
        let mut client = WaylandTestClient::connect(&self.comp.wayland_socket);
        client.open_toplevel(name, name);
        client.commit_solid_shm_buffer(0xFF80_2020);
        client.pump(Duration::from_millis(30));
        self.comp.tick_ms(400.0);
        self.clients.push(client);
    }

    fn run(&self, command: &str) {
        run(&self.comp, command);
    }

    fn key(&self, code: u32, down: bool) {
        self.run(&format!("poise_key {code} {}", u8::from(down)));
    }

    fn press(&self, code: u32) {
        self.key(code, true);
        self.key(code, false);
    }

    fn click(&self, x: f64, y: f64) {
        self.run(&format!("poise_motion_abs {x} {y}"));
        self.run(&format!("poise_button {LEFT_BUTTON} 1"));
        self.run(&format!("poise_button {LEFT_BUTTON} 0"));
    }

    fn rest(&self) {
        for _ in 0..4 {
            self.comp.tick_ms(500.0);
        }
    }

    fn look(&self) -> Value {
        serde_json::from_str(&self.comp.inspect("overview")).expect("json")
    }

    fn is_up(&self) -> bool {
        self.look()["mode"] == "switcher"
    }

    fn picked(&self) -> Value {
        self.look()["switcher"]["picked"].clone()
    }

    /// The workspace that the WM shows on the focused output.
    fn shown(&self) -> String {
        let all: Value = serde_json::from_str(&self.comp.inspect("dump")).expect("json");
        let focused = &all["workspaces"];
        let list = focused.as_array().unwrap_or_else(|| panic!("{all}"));
        let ws = list.iter().find(|w| w["focused"] == true);
        ws.expect("a focused workspace")["name"]
            .as_str()
            .expect("a name")
            .to_string()
    }

    /// Where the window of workspace `n` is drawn.
    fn drawn(&self, n: usize) -> [f64; 4] {
        let state = self.look();
        let mut windows = state["windows"].as_array().unwrap().clone();
        windows.sort_by_key(|w| w["id"].as_u64());
        let at = &windows[n - 1]["drawn"];
        [0, 1, 2, 3].map(|i| at[i].as_f64().unwrap())
    }
}

#[test]
fn a_tap_goes_back_one_before_anything_is_drawn() {
    let desk = Desk::new(3);
    for want in ["2", "3", "2"] {
        desk.key(SUPER, true);
        desk.press(TAB);
        desk.key(SUPER, false);
        assert_eq!(desk.shown(), want);
        assert!(!desk.is_up());
    }
    desk.rest();
    assert_eq!(desk.drawn(2), [0.0, 0.0, W, H]);
}

#[test]
fn steps_show_the_row_and_switch_nothing_until_the_modifier_comes_up() {
    let desk = Desk::new(4);
    desk.key(SUPER, true);
    desk.press(TAB);
    desk.press(TAB);
    desk.rest();
    let state = desk.look();
    assert_eq!(state["switcher"]["row"], json!(["4", "3", "2", "1"]));
    assert_eq!(state["switcher"]["picked"], "2");
    assert_eq!(state["active"], false, "not the overview");
    assert_eq!(desk.shown(), "4");
    // The picked one is in the middle at 0.8, and its neighbours peek in on both sides.
    let [x, _, w, _] = desk.drawn(2);
    assert!(
        (x - W * 0.1).abs() < 1.0 && (w - W * 0.8).abs() < 1.0,
        "{x} {w}"
    );
    let ([left, _, lw, _], [right, ..]) = (desk.drawn(3), desk.drawn(1));
    assert!(left < 0.0 && left + lw > 0.0, "{left}");
    assert!(right > x + w && right < W, "{right}");
    let texts = state["texts"].to_string();
    assert!(
        texts.contains("app2"),
        "the caption names the apps: {texts}"
    );

    desk.key(SHIFT, true);
    desk.press(TAB);
    desk.key(SHIFT, false);
    assert!(desk.is_up(), "shift only turns the direction");
    assert_eq!(desk.picked(), "3");
    desk.key(SUPER, false);
    assert_eq!(desk.shown(), "3");
    desk.rest();
    assert_eq!(desk.drawn(3), [0.0, 0.0, W, H]);
    assert_eq!(desk.look()["mode"], "normal");
}

#[test]
fn a_step_back_opens_nothing_and_the_start_goes_nowhere() {
    let desk = Desk::new(2);
    desk.key(SUPER, true);
    desk.key(SHIFT, true);
    desk.press(TAB);
    desk.key(SHIFT, false);
    assert!(!desk.is_up());
    desk.press(TAB);
    desk.key(SHIFT, true);
    desk.press(TAB);
    desk.key(SHIFT, false);
    desk.key(SUPER, false);
    assert_eq!(desk.shown(), "2");
    // A tap still goes back one: nothing was visited.
    desk.key(SUPER, true);
    desk.press(TAB);
    desk.key(SUPER, false);
    assert_eq!(desk.shown(), "1");
}

#[test]
fn it_works_with_another_modifier() {
    let desk = Desk::new(3);
    desk.key(ALT, true);
    desk.press(TAB);
    desk.press(TAB);
    // Another one that comes and goes ends nothing.
    desk.press(SUPER);
    assert!(desk.is_up());
    desk.key(ALT, false);
    assert_eq!(desk.shown(), "1");
}

#[test]
fn every_key_is_its_own_while_it_is_up() {
    let desk = Desk::new(3);
    desk.key(SUPER, true);
    desk.press(TAB);
    // Bound to something else, or to nothing.
    desk.press(X);
    desk.press(P);
    assert!(desk.is_up());
    assert_eq!((desk.shown().as_str(), desk.picked()), ("3", json!("2")));
    desk.press(ESCAPE);
    assert!(!desk.is_up());
    desk.key(SUPER, false);
    assert_eq!(desk.shown(), "3");
    desk.rest();
    assert_eq!(desk.drawn(3), [0.0, 0.0, W, H]);
    // Now its binding works again.
    desk.key(SUPER, true);
    desk.press(X);
    desk.key(SUPER, false);
    assert_eq!(desk.shown(), "1");
}

/// `p` pins the picked workspace. No pin shows while the row is up, or on the way to where it goes.
#[test]
fn p_pins_the_picked_workspace_and_its_pin_does_not_flash() {
    let desk = Desk::new(3);
    let pins = || desk.look()["pins"].clone();
    let drawn = || pins()["drawn"].as_array().expect("a list").len();
    desk.key(SUPER, true);
    desk.press(TAB);
    desk.press(P);
    desk.comp.tick_ms(16.0);
    assert_eq!(desk.look()["switcher"]["pinned"], true, "{}", desk.look());
    assert!(desk.is_up());
    assert_eq!(drawn(), 0);
    desk.key(SUPER, false);
    assert_eq!(desk.shown(), "2");
    for _ in 0..60 {
        desk.comp.tick_ms(16.0);
        assert_eq!(drawn(), 0, "the user is there");
    }
    // Seen from another workspace it is in its corner.
    desk.key(SUPER, true);
    desk.press(TAB);
    desk.key(SUPER, false);
    desk.rest();
    assert_eq!((desk.shown().as_str(), drawn()), ("3", 1));
    // And a second `p` takes it away.
    desk.key(SUPER, true);
    desk.press(TAB);
    desk.press(P);
    desk.comp.tick_ms(16.0);
    assert_eq!(desk.look()["switcher"]["pinned"], false);
    desk.press(ESCAPE);
    desk.key(SUPER, false);
    desk.rest();
    assert_eq!((desk.shown().as_str(), drawn()), ("3", 0));
}

#[test]
fn clicks_step_beside_the_middle_and_go_in_it() {
    let desk = Desk::new(4);
    desk.key(SUPER, true);
    desk.press(TAB);
    desk.rest();
    desk.click(W - 20.0, H / 2.0);
    assert_eq!(desk.picked(), "2");
    desk.click(20.0, H / 2.0);
    desk.click(20.0, H / 2.0);
    assert_eq!(desk.picked(), "4");
    desk.click(W - 20.0, H / 2.0);
    assert_eq!((desk.shown().as_str(), desk.is_up()), ("4", true));
    desk.click(W / 2.0, H / 2.0);
    assert_eq!((desk.shown().as_str(), desk.is_up()), ("3", false));
    desk.key(SUPER, false);
    assert_eq!(desk.shown(), "3");
}

#[test]
fn a_command_without_a_modifier_is_a_tap() {
    let desk = Desk::new(3);
    desk.run("poise_workspace_switcher next");
    assert_eq!((desk.shown().as_str(), desk.is_up()), ("2", false));
}

/// The input goes away (VT switch, a hung GPU): that is no release by the user.
#[test]
fn input_that_is_held_back_goes_nowhere() {
    let desk = Desk::new(3);
    desk.key(SUPER, true);
    desk.press(TAB);
    desk.run("poise_hold_input 1");
    desk.key(SUPER, false);
    desk.run("poise_hold_input 0");
    assert_eq!((desk.shown().as_str(), desk.is_up()), ("3", false));
}

#[test]
fn the_lock_ends_it_and_nothing_opens_it_there() {
    let desk = Desk::new(3);
    desk.key(SUPER, true);
    desk.press(TAB);
    let mut locker = lock(&desk.comp);
    assert!(!desk.is_up());
    desk.key(SUPER, false);
    desk.key(SUPER, true);
    desk.press(TAB);
    desk.comp.run_command("poise_workspace_switcher next");
    assert!(!desk.is_up());
    desk.key(SUPER, false);
    unlock(&mut locker);
    assert_eq!((desk.shown().as_str(), desk.is_up()), ("3", false));
}

#[test]
fn a_workspace_that_goes_away_leaves_the_row() {
    let mut desk = Desk::new(3);
    desk.key(SUPER, true);
    desk.press(TAB);
    // Its only window closes, and the next one takes its place.
    drop(desk.clients.remove(1));
    desk.clients[0].pump(Duration::from_millis(60));
    desk.comp.tick_ms(16.0);
    let state = desk.look();
    assert_eq!(state["switcher"]["row"], json!(["3", "1"]), "{state}");
    desk.key(SUPER, false);
    assert_eq!(desk.shown(), "1");
}

#[test]
fn it_shows_one_screen_and_ends_with_it() {
    let mut desk = Desk::new(3);
    desk.run("poise_add_virtual_output DP-1 1280 720");
    desk.run("focus output DP-1");
    for n in ["8", "9"] {
        desk.run(&format!("workspace {n}"));
        desk.open(n);
    }
    desk.key(SUPER, true);
    desk.press(TAB);
    assert_eq!(desk.look()["switcher"]["row"], json!(["9", "8"]));
    desk.run("poise_remove_virtual_output DP-1");
    assert!(!desk.is_up());
    let shown = desk.shown();
    desk.key(SUPER, false);
    assert_eq!(desk.shown(), shown);
}

#[test]
fn it_ends_when_the_focus_goes_to_another_screen() {
    let desk = Desk::new(3);
    desk.run("poise_add_virtual_output DP-1 1280 720");
    desk.key(SUPER, true);
    desk.press(TAB);
    assert!(desk.is_up());
    desk.run("focus output DP-1");
    assert!(!desk.is_up());
    let shown = desk.shown();
    desk.key(SUPER, false);
    assert_eq!(desk.shown(), shown);
}

/// `wtype -M logo -k Tab`: the modifier of a virtual keyboard comes up without a key, and the one
/// that is down on the real keyboard is not the one that counts.
#[test]
fn a_virtual_keyboard_lets_go_of_its_own_modifier() {
    const LOGO: u32 = 64;
    let desk = Desk::new(3);
    let keymap = keymap();
    desk.key(SUPER, true);
    type_virtually(&desk.comp.wayland_socket, &keymap, LOGO, &[TAB]);
    assert_eq!((desk.shown().as_str(), desk.is_up()), ("2", false));
    desk.key(SUPER, false);
    // And the other way round: it does not end what the real one holds.
    desk.key(SUPER, true);
    desk.press(TAB);
    type_virtually(&desk.comp.wayland_socket, &keymap, LOGO, &[]);
    assert!(desk.is_up());
    desk.key(SUPER, false);
    assert_eq!(desk.shown(), "3");
}

#[test]
fn a_switch_by_someone_else_ends_it() {
    let desk = Desk::new(3);
    desk.key(SUPER, true);
    desk.press(TAB);
    desk.run("workspace 1");
    assert!(!desk.is_up());
    desk.key(SUPER, false);
    assert_eq!(desk.shown(), "1");
}

/// One of the two has the screen until it ends, whoever asks for the other.
#[test]
fn the_overview_does_not_open_over_the_switcher() {
    let desk = Desk::new(3);
    desk.key(SUPER, true);
    desk.press(TAB);
    desk.rest();
    for command in ["open", "toggle", "close"] {
        desk.run(&format!("poise_overview {command}"));
        assert_eq!((desk.is_up(), desk.picked()), (true, json!("2")));
    }
    desk.key(SUPER, false);
    assert_eq!(desk.shown(), "2");
    desk.rest();
    assert_eq!(desk.drawn(2), [0.0, 0.0, W, H]);
}

#[test]
fn the_switcher_does_not_open_over_the_overview() {
    let desk = Desk::new(3);
    let overview = || desk.look()["mode"] == "overview";
    desk.run("poise_overview open");
    // On its way in, and when it is there.
    for _ in 0..2 {
        desk.key(SUPER, true);
        desk.press(TAB);
        desk.press(TAB);
        assert!(overview() && !desk.is_up());
        desk.key(SUPER, false);
        assert!(overview());
        assert_eq!(desk.shown(), "3");
        desk.rest();
    }
    desk.press(ESCAPE);
    desk.rest();
    assert_eq!(desk.drawn(3), [0.0, 0.0, W, H]);

    // Fingers hold it half open.
    desk.run("poise_gesture_begin swipe 4");
    desk.run("poise_gesture_update 0 -100");
    desk.key(SUPER, true);
    desk.press(TAB);
    assert!(overview() && !desk.is_up());
    desk.key(SUPER, false);
    desk.run("poise_gesture_update 0 100");
    desk.run("poise_gesture_end");
    desk.rest();
    assert_eq!(desk.shown(), "3");
    assert_eq!(desk.drawn(3), [0.0, 0.0, W, H]);
}

/// Neither has to wait until the other is back in its place.
#[test]
fn each_opens_right_after_the_other_has_ended() {
    let desk = Desk::new(3);
    desk.run("poise_overview open");
    desk.rest();
    desk.press(ESCAPE);
    desk.comp.tick_ms(32.0);
    desk.key(SUPER, true);
    desk.press(TAB);
    assert!(desk.is_up());
    desk.key(SUPER, false);
    assert_eq!(desk.shown(), "2");
    desk.comp.tick_ms(32.0);
    desk.run("poise_overview open");
    desk.rest();
    assert_eq!(desk.look()["mode"], "overview");
    desk.run("poise_overview close");
    desk.rest();
    assert_eq!(desk.look()["mode"], "normal");
    assert_eq!(desk.drawn(2), [0.0, 0.0, W, H]);
}

#[test]
fn fingers_do_nothing_to_it() {
    let desk = Desk::new(3);
    desk.key(SUPER, true);
    desk.press(TAB);
    for (fingers, dx, dy) in [(4, 0, -300), (4, -300, 0), (3, -300, 0)] {
        desk.run(&format!("poise_gesture_begin swipe {fingers}"));
        desk.run(&format!("poise_gesture_update {dx} {dy}"));
        desk.run("poise_gesture_end");
        assert!(desk.is_up(), "{fingers} {dx} {dy}");
        assert_eq!((desk.shown().as_str(), desk.picked()), ("3", json!("2")));
    }
    desk.key(SUPER, false);
    assert_eq!(desk.shown(), "2");
}

/// Fingers that hold the workspaces between two lose them to the switcher.
#[test]
fn it_opens_over_a_swipe() {
    let desk = Desk::new(3);
    desk.run("poise_gesture_begin swipe 4");
    desk.run("poise_gesture_update 100 0");
    desk.key(SUPER, true);
    desk.press(TAB);
    assert!(desk.is_up());
    desk.run("poise_gesture_update 300 0");
    desk.run("poise_gesture_end");
    assert_eq!((desk.shown().as_str(), desk.is_up()), ("3", true));
    desk.key(SUPER, false);
    assert_eq!(desk.shown(), "2");
    desk.rest();
    assert_eq!(desk.drawn(2), [0.0, 0.0, W, H]);
}

/// The new Poise knows nothing of a switcher, so nothing waits for a release that went to the old.
#[test]
fn a_live_switch_ends_it() {
    let desk = HostedDesk::start();
    let mut app = InputTestClient::connect(&desk.wayland_socket);
    app.open_toplevel("app");
    let shown = || {
        let all = desk.workspaces();
        let ws = all.iter().find(|w| w.focused).expect("a focused workspace");
        ws.name.clone()
    };
    let mode = || {
        let state: Value = serde_json::from_str(&desk.inspect("overview")).expect("json");
        state["mode"].clone()
    };
    let _ = desk.command("workspace 2");
    let _ = desk.command("poise_key 125 1");
    let _ = desk.command("poise_workspace_switcher next");
    assert_eq!(mode(), "switcher");
    assert!(desk.ctl(&["switch"]).0);
    app.roundtrip();
    assert_eq!((shown().as_str(), mode()), ("2", json!("normal")));
    let _ = desk.command("poise_key 125 0");
    assert_eq!(shown(), "2");
}
