//! The window switcher (`poise_window_switcher`): a tap goes to the window used last, and only
//! letting go of the modifier goes there. Nothing is drawn for a tap; what shows when the key is held
//! is tested in `window_row.rs`.

use std::time::Duration;

use poise_config::PoiseConfig;
use poise_harness::common::{lock, run, unlock};
use poise_harness::hosted::HostedDesk;
use poise_harness::input_client::InputTestClient;
use poise_harness::{HeadlessCompositor, RecordedKeyboardEvent, WaylandTestClient};
use serde_json::{Value, json};

use crate::sway_shortcuts::{keymap, type_virtually};

const W: u32 = 1280;
const H: u32 = 720;

const ESCAPE: u32 = 1;
const TAB: u32 = 15;
const A: u32 = 30;
const X: u32 = 45;
const SHIFT: u32 = 42;
const ALT: u32 = 56;
const SUPER: u32 = 125;
const LEFT_BUTTON: u32 = 272;

const KEYS: &str = "bindsym Mod1+Tab poise_window_switcher next\n\
    bindsym Mod1+Shift+Tab poise_window_switcher prev\n\
    bindsym Mod4+Tab poise_workspace_switcher next\n\
    bindsym Mod1+x workspace 9\n";

struct Desk {
    comp: HeadlessCompositor,
    clients: Vec<WaylandTestClient>,
}

impl Desk {
    /// Windows `app1` to `app<n>` side by side, each used after the one before it.
    fn new(n: usize) -> Self {
        Self::with(n, "focus_follows_mouse no\n")
    }

    fn with(n: usize, more: &str) -> Self {
        let mut config: PoiseConfig =
            poise_config::sway::parse_sway_config(&format!("{KEYS}{more}"));
        config.layout.inner_gap = 0.0;
        config.layout.outer_gap = 0.0;
        config.appearance.border_width = 0.0;
        config.xwayland = poise_config::XwaylandMode::Disable;
        let mut desk = Self {
            comp: HeadlessCompositor::start_with_manual_clock(W, H, config),
            clients: Vec::new(),
        };
        for i in 1..=n {
            desk.open(&format!("app{i}"));
            desk.rest();
        }
        desk
    }

    fn open(&mut self, name: &str) {
        let mut client = WaylandTestClient::connect(&self.comp.wayland_socket);
        client.open_toplevel(name, name);
        client.commit_solid_shm_buffer(0xFF80_2020);
        client.pump(Duration::from_millis(30));
        self.comp.tick_ms(16.0);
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

    fn tap(&self) {
        self.key(ALT, true);
        self.press(TAB);
        self.key(ALT, false);
    }

    fn point(&self, x: u32) {
        self.run(&format!("poise_motion_abs {x} {}", H / 2));
    }

    fn click(&self) {
        self.run(&format!("poise_button {LEFT_BUTTON} 1"));
        self.run(&format!("poise_button {LEFT_BUTTON} 0"));
    }

    /// Longer than it takes for the focused window to count as used.
    fn rest(&self) {
        for _ in 0..4 {
            self.comp.tick_ms(500.0);
        }
        // Something has to happen for the clock to be read.
        self.press(SHIFT);
    }

    fn look(&self) -> Value {
        serde_json::from_str(&self.comp.inspect("overview")).expect("json")
    }

    fn is_up(&self) -> bool {
        !self.look()["window_switcher"].is_null()
    }

    /// The window with the focus in the window manager, by its app id.
    fn here(&self) -> String {
        fn focused(node: &poise_ipc::IpcTreeNode) -> Option<String> {
            if node.focused {
                return Some(node.app_id.clone().unwrap_or_default());
            }
            let below = node.nodes.iter().chain(&node.floating_nodes);
            below.into_iter().find_map(focused)
        }
        focused(&self.comp.get_tree()).unwrap_or_default()
    }
}

#[test]
fn a_tap_goes_to_the_window_used_last_and_the_next_one_returns() {
    let desk = Desk::new(3);
    for want in ["app2", "app3", "app2"] {
        desk.tap();
        assert_eq!((desk.here().as_str(), desk.is_up()), (want, false));
    }
}

#[test]
fn nothing_is_focused_or_drawn_until_the_modifier_comes_up() {
    let desk = Desk::new(3);
    desk.rest();
    let before = desk.look();
    desk.key(ALT, true);
    desk.press(TAB);
    desk.comp.tick_ms(150.0);
    let state = desk.look();
    assert!(desk.is_up());
    assert_eq!(desk.here(), "app3");
    for what in ["windows", "texts", "mode", "window_row"] {
        assert_eq!(state[what], before[what], "{what}");
    }
    // Held for longer it shows where to go, and still goes nowhere.
    desk.press(TAB);
    desk.rest();
    let state = desk.look();
    assert_eq!(desk.here(), "app3");
    assert_eq!(state["windows"], before["windows"]);
    assert_eq!(state["mode"], "switcher");
    // Shift turns the direction round.
    desk.key(SHIFT, true);
    desk.press(TAB);
    desk.key(SHIFT, false);
    assert!(desk.is_up());
    desk.key(ALT, false);
    assert_eq!((desk.here().as_str(), desk.is_up()), ("app2", false));
}

#[test]
fn escape_goes_nowhere_and_other_keys_do_nothing_meanwhile() {
    let desk = Desk::new(2);
    desk.key(ALT, true);
    desk.press(TAB);
    desk.press(X);
    desk.press(A);
    assert_eq!((desk.here().as_str(), desk.is_up()), ("app2", true));
    desk.press(ESCAPE);
    assert!(!desk.is_up());
    desk.key(ALT, false);
    assert_eq!(desk.here(), "app2");
    desk.tap();
    assert_eq!(desk.here(), "app1");
}

/// Alt that goes down and up with nothing in between opens the menu bar of many apps.
#[test]
fn no_app_hears_alt_alone() {
    let mut desk = Desk::new(2);
    for client in &mut desk.clients {
        client.pump(Duration::from_millis(30));
        client.clear_input_events();
    }
    desk.tap();
    assert_eq!(desk.here(), "app1");
    let mut heard = |at: usize| {
        let client: &mut WaylandTestClient = &mut desk.clients[at];
        client.pump(Duration::from_millis(60));
        let events = client.state.keyboard_events.iter().filter_map(|e| match e {
            RecordedKeyboardEvent::Enter => Some("enter".to_string()),
            RecordedKeyboardEvent::Leave => Some("leave".to_string()),
            RecordedKeyboardEvent::Key { key, pressed } => Some(format!("{key} {pressed}")),
            _ => None,
        });
        events.collect::<Vec<_>>()
    };
    assert_eq!(heard(1), ["56 true", "leave"]);
    assert_eq!(heard(0), ["enter"]);
}

#[test]
fn after_escape_the_app_has_the_keyboard_again() {
    let mut desk = Desk::new(2);
    desk.key(ALT, true);
    desk.press(TAB);
    desk.press(ESCAPE);
    desk.key(ALT, false);
    let app = &mut desk.clients[1];
    app.pump(Duration::from_millis(30));
    app.clear_input_events();
    desk.press(A);
    let app = &mut desk.clients[1];
    app.pump(Duration::from_millis(60));
    let typed = RecordedKeyboardEvent::Key {
        key: A,
        pressed: true,
    };
    assert!(app.state.keyboard_events.contains(&typed));
}

/// `wtype -M alt -k Tab`: its modifier comes up without a key.
#[test]
fn a_virtual_keyboard_taps_too() {
    const MOD1: u32 = 8;
    let desk = Desk::new(2);
    type_virtually(&desk.comp.wayland_socket, &keymap(), MOD1, &[TAB]);
    assert_eq!((desk.here().as_str(), desk.is_up()), ("app1", false));
}

#[test]
fn passing_over_windows_does_not_fill_the_list_and_a_click_or_a_key_does() {
    let desk = Desk::with(4, "focus_follows_mouse yes\n");
    // From the fourth over the third and the second to the first.
    for x in [W - 100, W * 5 / 8, W * 3 / 8, 100] {
        desk.point(x);
        desk.comp.tick_ms(50.0);
    }
    assert_eq!(desk.here(), "app1");
    desk.tap();
    assert_eq!(desk.here(), "app4", "not the second");
    // A click counts at once, and so does a key that the app gets.
    desk.point(W * 3 / 8);
    desk.click();
    desk.point(W * 5 / 8);
    desk.press(A);
    desk.point(100);
    desk.tap();
    assert_eq!(desk.here(), "app3");
    desk.key(ALT, true);
    desk.press(TAB);
    desk.press(TAB);
    desk.key(ALT, false);
    assert_eq!(desk.here(), "app2");
}

#[test]
fn a_mouse_that_moves_meanwhile_takes_the_focus_nowhere() {
    let desk = Desk::with(3, "focus_follows_mouse yes\nmouse_warping none\n");
    desk.point(W - 100);
    desk.rest();
    assert_eq!(desk.here(), "app3");
    desk.key(ALT, true);
    desk.press(TAB);
    desk.point(100);
    assert_eq!((desk.here().as_str(), desk.is_up()), ("app3", true));
    desk.key(ALT, false);
    assert_eq!(desk.here(), "app2");
    // It is in the first one still, and enters nothing.
    desk.point(110);
    assert_eq!(desk.here(), "app2");
    desk.point(W - 100);
    assert_eq!(desk.here(), "app3");
}

#[test]
fn a_click_meanwhile_gives_it_up_and_does_what_it_does() {
    let desk = Desk::new(3);
    desk.key(ALT, true);
    desk.press(TAB);
    desk.point(100);
    desk.click();
    assert_eq!((desk.here().as_str(), desk.is_up()), ("app1", false));
    desk.key(ALT, false);
    assert_eq!(desk.here(), "app1");
}

#[test]
fn it_goes_under_fullscreen_behind_tabs_and_to_other_workspaces_and_screens() {
    for setup in [
        "fullscreen enable",
        "fullscreen enable global",
        "layout tabbed",
        "move container to workspace 5; workspace 5",
        "poise_add_virtual_output DP-1 1280 720; move container to output DP-1; focus output DP-1",
    ] {
        let desk = Desk::new(2);
        for command in setup.split("; ") {
            desk.run(command);
        }
        assert_eq!(desk.here(), "app2", "{setup}");
        desk.tap();
        assert_eq!(desk.here(), "app1", "{setup}");
        desk.tap();
        assert_eq!(desk.here(), "app2", "{setup}");
    }
}

#[test]
fn a_window_put_away_is_skipped_until_it_is_brought_out() {
    let desk = Desk::new(3);
    desk.run("move scratchpad");
    assert_eq!(desk.here(), "app2");
    desk.tap();
    assert_eq!(desk.here(), "app1");
    desk.run("scratchpad show");
    assert_eq!(desk.here(), "app3");
    desk.tap();
    assert_eq!(desk.here(), "app1");
    desk.tap();
    assert_eq!(desk.here(), "app3");
    // Put away while it is the last used.
    desk.run("scratchpad show");
    assert_ne!(desk.here(), "app3");
    desk.tap();
    assert_ne!(desk.here(), "app3");
}

#[test]
fn a_window_that_closes_meanwhile_is_skipped() {
    let mut desk = Desk::new(3);
    desk.key(ALT, true);
    desk.press(TAB);
    drop(desk.clients.remove(1));
    desk.clients[0].pump(Duration::from_millis(60));
    desk.comp.tick_ms(16.0);
    assert!(desk.is_up());
    desk.key(ALT, false);
    assert_eq!(desk.here(), "app1");
}

#[test]
fn a_private_window_is_there_like_any_other() {
    let desk = Desk::new(2);
    desk.run("[app_id=app1] poise_private on");
    desk.tap();
    assert_eq!(desk.here(), "app1");
    assert!(!desk.look()["window_switcher"].to_string().contains("app"));
}

/// A remote desktop or a virtual machine that takes the shortcuts has these keys too.
#[test]
fn an_app_that_takes_the_shortcuts_gets_the_keys() {
    let desk = Desk::new(2);
    let mut app = InputTestClient::connect(&desk.comp.wayland_socket);
    app.open_toplevel("remote");
    app.bind_keyboard();
    app.inhibit_shortcuts();
    assert!(app.wait_until(|s| s.inhibitor_active == Some(true)));
    desk.tap();
    assert!(app.wait_until(|s| s.keys.contains(&(ALT, false))));
    assert!(app.state.keys.contains(&(TAB, true)));
    assert!(!desk.is_up());
    assert!(app.state.keyboard_focused);
}

#[test]
fn a_command_without_a_modifier_is_a_tap() {
    let desk = Desk::new(2);
    desk.run("poise_window_switcher next");
    assert_eq!((desk.here().as_str(), desk.is_up()), ("app1", false));
}

#[test]
fn from_an_empty_workspace_it_goes_to_the_window_used_last() {
    let desk = Desk::new(2);
    desk.run("workspace 3");
    assert_eq!(desk.here(), "");
    desk.tap();
    assert_eq!(desk.here(), "app2");
}

#[test]
fn input_that_is_held_back_and_the_lock_end_it() {
    let desk = Desk::new(2);
    desk.key(ALT, true);
    desk.press(TAB);
    desk.run("poise_hold_input 1");
    desk.key(ALT, false);
    desk.run("poise_hold_input 0");
    assert_eq!((desk.here().as_str(), desk.is_up()), ("app2", false));

    desk.key(ALT, true);
    desk.press(TAB);
    let mut locker = lock(&desk.comp);
    assert!(!desk.is_up());
    desk.comp.run_command("poise_window_switcher next");
    assert!(!desk.is_up());
    desk.key(ALT, false);
    unlock(&mut locker);
    assert_eq!(desk.here(), "app2");
}

#[test]
fn it_and_the_other_views_exclude_each_other() {
    let desk = Desk::new(2);
    let mode = || desk.look()["mode"].clone();
    desk.run("poise_overview open");
    desk.run("poise_window_switcher next");
    assert_eq!((mode(), desk.here().as_str()), (json!("overview"), "app2"));
    desk.run("poise_overview close");
    desk.rest();

    desk.run("move container to workspace 2; workspace 2");
    desk.key(ALT, true);
    desk.press(TAB);
    desk.run("poise_overview open");
    desk.key(SUPER, true);
    desk.press(TAB);
    desk.key(SUPER, false);
    assert_eq!((mode(), desk.is_up()), (json!("normal"), true));
    desk.key(ALT, false);
    assert_eq!(desk.here(), "app1");
}

#[test]
fn the_order_survives_a_live_switch_and_the_held_key_does_not() {
    let desk = HostedDesk::start();
    let mut apps = Vec::new();
    for name in ["one", "two", "three"] {
        let mut app = InputTestClient::connect(&desk.wayland_socket);
        app.open_toplevel(name);
        app.roundtrip();
        // A key that it gets.
        let _ = desk.command("poise_key 30 1");
        let _ = desk.command("poise_key 30 0");
        apps.push(app);
    }
    let here = || {
        let all = desk.windows();
        all.into_iter().find(|w| w.3).map(|w| w.0)
    };
    assert_eq!(here().as_deref(), Some("three"));
    let _ = desk.command("poise_key 56 1");
    let _ = desk.command("poise_window_switcher next");
    assert!(desk.ctl(&["switch"]).0);
    for app in &mut apps {
        app.roundtrip();
    }
    let _ = desk.command("poise_key 56 0");
    assert_eq!(here().as_deref(), Some("three"));
    for want in ["two", "three", "two"] {
        let _ = desk.command("poise_window_switcher next");
        assert_eq!(here().as_deref(), Some(want));
    }
}
