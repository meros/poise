//! `mouse_warping output|container|none`, as sway: the pointer goes along with a focus that a key
//! or a command moved, and never with one that it gave itself.

use poise_config::{FocusFollowsMouse, MouseWarping, PoiseConfig};
use poise_harness::common::{find_app, lock, run, unlock};
use poise_harness::input_client::InputTestClient;
use poise_harness::{HeadlessCompositor, WaylandTestClient, wait};
use serde_json::Value;

const BTN_LEFT: u32 = 0x110;
const KEY_ENTER: u32 = 28;
const KEY_RIGHT: u32 = 106;

/// Two screens side by side: windows `a` and `b` on the left one, `c` and `d` on the right one.
/// The focus is on `a`, and the pointer at (100, 100).
struct Desk {
    comp: HeadlessCompositor,
    apps: Vec<WaylandTestClient>,
}

impl Desk {
    fn start(mouse_warping: MouseWarping) -> Self {
        Self::start_with(mouse_warping, FocusFollowsMouse::Yes)
    }

    fn start_with(mouse_warping: MouseWarping, focus_follows_mouse: FocusFollowsMouse) -> Self {
        let mut config = PoiseConfig {
            focus_follows_mouse,
            mouse_warping,
            ..HeadlessCompositor::plain_config()
        };
        // The apps here never draw at a new size: do not wait for them.
        config.layout.settle_hold_ms = 0;
        let mut desk = Self {
            comp: HeadlessCompositor::start_with_config(1000, 800, config),
            apps: Vec::new(),
        };
        desk.run("poise_add_virtual_output DP-1 1000 800");
        desk.run("output HEADLESS-1 pos 0 0, output DP-1 pos 1000 0");
        desk.run("focus output HEADLESS-1");
        desk.open("a");
        desk.open("b");
        desk.run("focus output DP-1");
        desk.open("c");
        desk.open("d");
        desk.run("[app_id=a] focus");
        desk.put(100.0, 100.0);
        desk.is_at("a", [100.0, 100.0]);
        desk
    }

    fn open(&mut self, name: &str) {
        let mut app = WaylandTestClient::connect(&self.comp.wayland_socket);
        app.open_toplevel(name, name);
        app.commit_solid_shm_buffer(0xFF80_2020);
        self.apps.push(app);
        wait::wait_for("the window has the focus", || self.focused() == name);
    }

    fn run(&self, command: &str) {
        run(&self.comp, command);
    }

    fn put(&self, x: f64, y: f64) {
        self.run(&format!("poise_motion_abs {x} {y}"));
    }

    /// The app that has the focus, or the workspace.
    fn focused(&self) -> String {
        fn find(node: &Value) -> Option<String> {
            if node["focused"] == true {
                let name = node["app_id"].as_str().or(node["name"].as_str());
                return Some(name.unwrap_or("a split").to_string());
            }
            let below = ["nodes", "floating_nodes"].iter();
            below
                .filter_map(|k| node[k].as_array())
                .flatten()
                .find_map(find)
        }
        find(&serde_json::to_value(self.comp.get_tree()).expect("json")).unwrap_or_default()
    }

    fn pointer(&self) -> [f64; 2] {
        let input: Value = serde_json::from_str(&self.comp.inspect("input")).expect("json");
        ["x", "y"].map(|k| input["pointer"][k].as_f64().expect("a number"))
    }

    #[track_caller]
    fn is_at(&self, focused: &str, pointer: [f64; 2]) {
        assert_eq!(
            (self.focused().as_str(), self.pointer()),
            (focused, pointer)
        );
    }

    fn key(&self, code: u32) {
        self.run(&format!("poise_key {code} 1"));
        self.run(&format!("poise_key {code} 0"));
    }
}

#[test]
fn with_output_the_pointer_goes_to_the_other_screen_only() {
    let mut desk = Desk::start(MouseWarping::default());
    desk.run("focus right");
    desk.is_at("b", [100.0, 100.0]);
    desk.run("focus right");
    desk.is_at("c", [1250.0, 400.0]);
    desk.run("focus right");
    desk.is_at("d", [1250.0, 400.0]);
    desk.run("focus output HEADLESS-1");
    desk.is_at("b", [750.0, 400.0]);
    desk.run("[app_id=d] focus");
    desk.is_at("d", [1750.0, 400.0]);
    desk.run("workspace 1");
    desk.is_at("b", [750.0, 400.0]);
    // An empty workspace: the middle of it.
    desk.run("focus output DP-1; workspace 7; focus output HEADLESS-1");
    desk.run("workspace 7");
    desk.is_at("7", [1500.0, 400.0]);
    // A window that opens where the focus is, and one that closes there.
    desk.put(100.0, 100.0);
    desk.is_at("a", [100.0, 100.0]);
    desk.run("workspace 7; seat - cursor set 1100 100");
    desk.open("e");
    desk.is_at("e", [1100.0, 100.0]);
    // As in sway, what a window is moved to does not get the pointer.
    desk.run("move container to output HEADLESS-1");
    desk.is_at("7", [1100.0, 100.0]);
}

#[test]
fn with_container_it_goes_to_the_middle_of_what_gets_the_focus() {
    let mut desk = Desk::start(MouseWarping::Container);
    desk.run("focus right");
    desk.is_at("b", [750.0, 400.0]);
    desk.run("focus left");
    desk.is_at("a", [250.0, 400.0]);
    // It is in there already.
    desk.run("seat - cursor set 10 10; focus right; focus left");
    desk.is_at("a", [10.0, 10.0]);
    desk.run("focus parent");
    assert_eq!(
        desk.pointer(),
        [500.0, 400.0],
        "the workspace has no window"
    );
    desk.run("[app_id=a] focus");
    // A new window, and what has the focus after it.
    desk.open("e");
    let third = 1000.0 / 3.0;
    let [x, y] = desk.pointer();
    assert!((x - 1.5 * third).abs() < 1.0 && y == 400.0, "{x} {y}");
    desk.apps.pop();
    wait::wait_for("e is gone", || desk.focused() == "a");
    desk.is_at("a", [250.0, 400.0]);
    // One that did not have the focus closes: nothing moves.
    desk.put(260.0, 410.0);
    desk.apps.remove(1);
    wait::wait_for("b is gone", || {
        find_app(&desk.comp.get_tree(), "b").is_none()
    });
    desk.is_at("a", [260.0, 410.0]);
}

/// A floating window can be over the middle of the tile that gets the focus. The pointer goes
/// there all the same, and the focus stays when the mouse then moves a little.
#[test]
fn between_the_layers_it_moves_also_within_and_the_focus_stays() {
    let desk = Desk::start(MouseWarping::Container);
    desk.run("[app_id=b] focus; floating enable; resize set 400 300; move position 300 250");
    desk.run("focus tiling");
    desk.is_at("a", [500.0, 400.0]);
    desk.run("seat - cursor set 310 260; [app_id=a] focus");
    desk.run("focus mode_toggle");
    desk.is_at("b", [500.0, 400.0]);
    desk.run("focus mode_toggle");
    desk.is_at("a", [500.0, 400.0]);
    desk.run("poise_motion_rel 3 0");
    desk.is_at("a", [503.0, 400.0]);
}

#[test]
fn with_none_it_stays() {
    let desk = Desk::start(MouseWarping::None);
    for command in [
        "focus right",
        "focus output DP-1",
        "workspace 1",
        "focus tiling",
    ] {
        desk.run(command);
        assert_eq!(desk.pointer(), [100.0, 100.0], "{command}");
    }
}

#[test]
fn a_focus_that_the_pointer_gave_leaves_it_where_it_is() {
    let desk = Desk::start(MouseWarping::Container);
    desk.put(990.0, 20.0);
    desk.is_at("b", [990.0, 20.0]);
    desk.run("poise_motion_rel 20 0");
    desk.is_at("c", [1010.0, 20.0]);
    let desk = Desk::start_with(MouseWarping::Container, FocusFollowsMouse::No);
    desk.put(1900.0, 20.0);
    desk.is_at("a", [1900.0, 20.0]);
    desk.run("poise_click 1900 20");
    desk.is_at("d", [1900.0, 20.0]);
}

/// The pointer is over another window for a moment, while a workspace fades out under it.
#[test]
fn the_focus_does_not_follow_a_pointer_that_followed_it() {
    let config = PoiseConfig {
        mouse_warping: MouseWarping::Container,
        xwayland: poise_config::XwaylandMode::Disable,
        ..PoiseConfig::default()
    };
    let comp = HeadlessCompositor::start_with_manual_clock(1000, 800, config);
    let mut desk = Desk {
        comp,
        apps: Vec::new(),
    };
    desk.open("a");
    desk.run("workspace 2");
    desk.open("b");
    desk.open("c");
    for (command, focused) in [
        ("focus left", "b"),
        ("workspace 1", "a"),
        ("workspace 2", "b"),
        ("focus right", "c"),
        ("workspace 3", "3"),
    ] {
        desk.run(command);
        for _ in 0..4 {
            assert_eq!(desk.focused(), focused, "{command}");
            desk.comp.tick_ms(8.0);
            desk.run("poise_motion_rel 1 0");
        }
        for _ in 0..4 {
            desk.comp.tick_ms(500.0);
        }
        assert_eq!(desk.focused(), focused, "{command}");
    }
}

#[test]
fn it_stays_while_a_button_is_down_and_behind_the_lock() {
    let desk = Desk::start(MouseWarping::Output);
    desk.run(&format!("poise_button {BTN_LEFT} 1"));
    desk.run("focus output DP-1");
    desk.is_at("d", [100.0, 100.0]);
    desk.run(&format!("poise_button {BTN_LEFT} 0"));
    desk.is_at("d", [100.0, 100.0]);
    // The next command moves it, though the focus is there already.
    desk.run("focus output DP-1");
    desk.is_at("d", [1750.0, 400.0]);

    // A window that the pointer drags.
    desk.run("floating enable; move position 200 200; resize set 300 300");
    let at = desk.pointer();
    desk.run("poise_key 125 1");
    desk.run(&format!("poise_button {BTN_LEFT} 1"));
    desk.run("poise_motion_rel 5 5");
    desk.run("focus output HEADLESS-1");
    assert_eq!(desk.pointer(), [at[0] + 5.0, at[1] + 5.0]);
    desk.run(&format!("poise_button {BTN_LEFT} 0"));
    desk.run("poise_key 125 0");

    desk.run("focus output DP-1");
    let at = desk.pointer();
    let mut locker = lock(&desk.comp);
    let _ = desk.comp.run_command("focus output HEADLESS-1");
    assert_eq!(desk.pointer(), at);
    unlock(&mut locker);
}

/// A game that holds the pointer keeps it while it has the focus. When a key takes the focus to
/// another screen, the game has let go, and the pointer goes along.
#[test]
fn a_game_keeps_the_pointer_until_the_focus_leaves_it() {
    let desk = Desk::start(MouseWarping::Container);
    let mut game = InputTestClient::connect(&desk.comp.wayland_socket);
    game.open_toplevel("game");
    game.bind_pointer();
    game.bind_keyboard();
    assert!(game.wait_until(|s| s.keyboard_focused && s.pointer_inside));
    desk.put(400.0, 100.0);
    game.lock_pointer();
    assert!(game.wait_until(|s| s.constraint_events == ["locked"]));
    // `focus tiling` moves it also inside of the window.
    desk.run("focus tiling");
    assert_eq!(desk.pointer(), [400.0, 100.0]);
    desk.run("focus output DP-1");
    assert!(game.wait_until(|s| s.constraint_events == ["locked", "unlocked"]));
    desk.is_at("d", [1750.0, 400.0]);
}

/// The overview goes to a window: with a key the pointer comes along, with a click it is there.
#[test]
fn out_of_the_overview_it_follows_a_key() {
    let desk = Desk::start(MouseWarping::Container);
    desk.run("poise_overview");
    desk.key(KEY_RIGHT);
    assert_eq!(desk.pointer(), [100.0, 100.0], "the overview is open");
    desk.key(KEY_ENTER);
    desk.is_at("b", [750.0, 400.0]);
}
