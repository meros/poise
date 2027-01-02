//! Who may bring a window forward (`xdg_activation_v1`), and where the window of an app that was
//! started a while ago opens.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use poise_config::{FocusFollowsMouse, FocusOnWindowActivation, PoiseConfig};
use poise_harness::common::{find_app, run};
use poise_harness::raw_client::{A, RawClient, Window};
use poise_harness::{HeadlessCompositor, wait};
use poise_ipc::IpcTreeNode;

const FINGER: &str = "1:2:Finger";
const PEN: &str = "1:3:Pen";
const KEY_A: u32 = 30;

fn config(policy: FocusOnWindowActivation) -> PoiseConfig {
    let mut config = HeadlessCompositor::plain_config();
    config.focus_follows_mouse = FocusFollowsMouse::No;
    config.focus_on_window_activation = policy;
    config
}

struct Desk(HeadlessCompositor);

impl Desk {
    /// 1000x1000, with sway's default for `focus_on_window_activation`.
    fn start() -> Self {
        Self::with(FocusOnWindowActivation::Smart)
    }

    fn with(policy: FocusOnWindowActivation) -> Self {
        Self(HeadlessCompositor::start_with_config(
            1000,
            1000,
            config(policy),
        ))
    }

    fn run(&self, command: &str) {
        run(&self.0, command);
    }

    fn app(&self, name: &str) -> App {
        let mut app = App::connect(&self.0.wayland_socket);
        app.open(name);
        app
    }

    /// An app that has its connection but no window yet.
    fn starting(&self) -> App {
        App::connect(&self.0.wayland_socket)
    }

    fn focused(&self) -> String {
        fn find(n: &IpcTreeNode) -> Option<String> {
            if n.focused {
                return n.app_id.clone().or_else(|| n.name.clone());
            }
            n.nodes.iter().chain(&n.floating_nodes).find_map(find)
        }
        find(&self.0.get_tree()).unwrap_or_default()
    }

    fn urgent(&self, name: &str) -> bool {
        find_app(&self.0.get_tree(), name).expect("window").urgent
    }

    /// The workspace that `name` is on.
    fn workspace_of(&self, name: &str) -> Option<String> {
        fn find(n: &IpcTreeNode, name: &str) -> Option<String> {
            if n.node_type == "workspace" {
                return find_app(n, name).and(n.name.clone());
            }
            n.nodes.iter().find_map(|n| find(n, name))
        }
        find(&self.0.get_tree(), name)
    }

    fn workspace(&self) -> String {
        let all = self.0.get_workspaces();
        all.into_iter().find(|w| w.focused).expect("focused").name
    }

    /// The activation token that `exec` gives an app.
    fn exec_token(&self, dir: &Path) -> String {
        let out = dir.join("token");
        let _ = std::fs::remove_file(&out);
        self.run(&format!(
            "exec printf %s \"$XDG_ACTIVATION_TOKEN\" > {0}.tmp && mv {0}.tmp {0}",
            out.display()
        ));
        wait::wait_for("the command to run", || out.exists());
        std::fs::read_to_string(out).expect("token")
    }
}

struct App {
    c: RawClient,
    w: Option<Window>,
    pointer: u32,
    keyboard: u32,
    touch: u32,
    tablets: u32,
}

impl App {
    fn connect(socket: &Path) -> Self {
        let mut c = RawClient::connect(socket);
        let seat = c.global("wl_seat");
        let pointer = c.call(seat, "get_pointer", vec![]);
        let keyboard = c.call(seat, "get_keyboard", vec![]);
        let touch = c.call(seat, "get_touch", vec![]);
        let manager = c.global("zwp_tablet_manager_v2");
        let tablets = c.call(manager, "get_tablet_seat", vec![A::O(seat)]);
        c.roundtrip();
        Self {
            c,
            w: None,
            pointer,
            keyboard,
            touch,
            tablets,
        }
    }

    fn open(&mut self, name: &str) {
        let w = self.c.window(name);
        // Large enough for its tile, wherever that is.
        self.c.draw(w.surface, 1000, 1000, 0xff33_66aa);
        self.c.roundtrip();
        self.w = Some(w);
    }

    /// Ask for a token, as a click or a key with `serial` would.
    fn token(&mut self, serial: Option<u32>) -> String {
        let manager = self.c.global("xdg_activation_v1");
        let seat = self.c.global("wl_seat");
        let token = self.c.call(manager, "get_activation_token", vec![]);
        if let Some(serial) = serial {
            self.c
                .call(token, "set_serial", vec![A::U(serial), A::O(seat)]);
        }
        self.c.call(token, "commit", vec![]);
        self.c.expect(token, "done").text(0)
    }

    fn activate_surface(&mut self, token: &str, surface: u32) {
        let manager = self.c.global("xdg_activation_v1");
        self.c
            .call(manager, "activate", vec![A::S(token), A::O(surface)]);
        self.c.roundtrip();
    }

    /// Ask that the window come forward.
    fn activate(&mut self, token: &str) {
        let surface = self.w.expect("window").surface;
        self.activate_surface(token, surface);
    }

    /// Open a window that hands its token over before it is up, as GTK and Qt do.
    fn open_with(&mut self, name: &str, token: &str) {
        let shell = self.c.global("xdg_wm_base");
        let surface = self.c.surface();
        let xdg = self.c.call(shell, "get_xdg_surface", vec![A::O(surface)]);
        let role = self.c.call(xdg, "get_toplevel", vec![]);
        self.c.call(role, "set_app_id", vec![A::S(name)]);
        self.activate_surface(token, surface);
        self.c.call(surface, "commit", vec![]);
        self.c.expect(xdg, "configure");
        self.c.draw(surface, 1000, 1000, 0xff33_66aa);
        self.c.roundtrip();
        self.w = Some(Window { surface, xdg, role });
    }

    fn clicked(&mut self) -> u32 {
        let pointer = self.pointer;
        self.c.expect(pointer, "button").word(0)
    }
}

/// A chat and a browser beside each other; the browser has the focus.
fn chat_and_browser(desk: &Desk) -> (App, App) {
    let (chat, browser) = (desk.app("chat"), desk.app("browser"));
    assert_eq!(desk.focused(), "browser");
    (chat, browser)
}

// Who may come forward.

#[test]
fn a_clicked_link_brings_the_browser_forward() {
    let desk = Desk::start();
    let (mut chat, mut browser) = chat_and_browser(&desk);
    desk.run("poise_click 200 500");
    assert_eq!(desk.focused(), "chat");
    let serial = chat.clicked();
    let token = chat.token(Some(serial));
    browser.activate(&token);
    assert_eq!(desk.focused(), "browser");
    assert!(!desk.urgent("browser"));
}

#[test]
fn a_key_a_finger_and_a_pen_count_like_a_click() {
    let desk = Desk::start();
    desk.run(&format!("poise_test_screen_device add touch {FINGER}"));
    desk.run(&format!("poise_test_screen_device add pen {PEN}"));
    let (mut chat, mut browser) = chat_and_browser(&desk);

    desk.run("[app_id=\"^chat$\"] focus");
    desk.run(&format!("poise_key {KEY_A} 1"));
    desk.run(&format!("poise_key {KEY_A} 0"));
    let key = chat.c.expect(chat.keyboard, "key").word(0);
    let token = chat.token(Some(key));
    browser.activate(&token);
    assert_eq!(desk.focused(), "browser", "key");

    desk.run(&format!("poise_test_touch {FINGER} down 0 0.2 0.5"));
    desk.run(&format!("poise_test_touch {FINGER} frame"));
    desk.run(&format!("poise_test_touch {FINGER} up 0"));
    desk.run(&format!("poise_test_touch {FINGER} frame"));
    assert_eq!(desk.focused(), "chat");
    let finger = chat.c.expect(chat.touch, "down").word(0);
    let token = chat.token(Some(finger));
    browser.activate(&token);
    assert_eq!(desk.focused(), "browser", "touch");

    desk.run(&format!("poise_test_pen {PEN} pen in 0.2 0.5"));
    desk.run(&format!("poise_test_pen {PEN} pen down 0.2 0.5 0.5 0 0"));
    desk.run(&format!("poise_test_pen {PEN} pen up 0.2 0.5"));
    assert_eq!(desk.focused(), "chat");
    let tool = chat.c.expect(chat.tablets, "tool_added").word(0);
    let tip = chat.c.expect(tool, "down").word(0);
    let token = chat.token(Some(tip));
    browser.activate(&token);
    assert_eq!(desk.focused(), "browser", "pen");
}

/// Firefox, Chrome and Xwayland can name the serial with which they got the keyboard.
#[test]
fn the_serial_of_the_keyboard_focus_counts_only_with_a_key_or_click_after_it() {
    let desk = Desk::start();
    let (mut chat, mut browser) = chat_and_browser(&desk);
    desk.run("[app_id=\"^chat$\"] focus");
    // Not the one from when it opened.
    chat.c.roundtrip();
    let enter = chat.c.expect(chat.keyboard, "enter").word(0);
    let token = chat.token(Some(enter));
    browser.activate(&token);
    assert_eq!(desk.focused(), "chat", "nobody touched anything");
    assert!(desk.urgent("browser"));

    desk.run(&format!("poise_key {KEY_A} 1"));
    desk.run(&format!("poise_key {KEY_A} 0"));
    let token = chat.token(Some(enter));
    browser.activate(&token);
    assert_eq!(desk.focused(), "browser");
    assert!(!desk.urgent("browser"));
}

#[test]
fn an_app_that_asks_by_itself_is_marked_urgent() {
    let desk = Desk::start();
    let (mut chat, mut browser) = chat_and_browser(&desk);
    desk.run("poise_click 200 500");
    let serial = chat.clicked();

    // No serial at all: how a client says that it only wants attention.
    let token = browser.token(None);
    browser.activate(&token);
    assert_eq!(desk.focused(), "chat");
    assert!(desk.urgent("browser"));

    // A made-up serial, one from the future, and one that another app got.
    for serial in [0, 1, serial + 100_000, serial] {
        desk.run("[app_id=\"^browser$\"] urgent disable");
        let token = browser.token(Some(serial));
        browser.activate(&token);
        assert_eq!(desk.focused(), "chat", "serial {serial}");
        assert!(desk.urgent("browser"), "serial {serial}");
    }
}

#[test]
fn a_click_counts_for_ten_seconds() {
    let desk = Desk(HeadlessCompositor::start_with_manual_clock(
        1000,
        1000,
        config(FocusOnWindowActivation::Smart),
    ));
    let (mut chat, mut browser) = chat_and_browser(&desk);
    desk.run("poise_click 200 500");
    let serial = chat.clicked();
    let early = chat.token(Some(serial));
    desk.0.tick_ms(11_000.0);
    let late = chat.token(Some(serial));
    for token in [early, late] {
        desk.run("[app_id=\"^browser$\"] urgent disable");
        browser.activate(&token);
        assert_eq!(desk.focused(), "chat");
        assert!(desk.urgent("browser"));
    }
}

#[test]
fn a_token_brings_one_window_forward_once() {
    let desk = Desk::start();
    let (mut chat, mut browser) = chat_and_browser(&desk);
    desk.run("poise_click 200 500");
    let serial = chat.clicked();
    let token = chat.token(Some(serial));
    browser.activate(&token);
    assert_eq!(desk.focused(), "browser");
    desk.run("[app_id=\"^chat$\"] focus");
    browser.activate(&token);
    assert_eq!(desk.focused(), "chat");
}

/// Commit makes the token. Its object can only be destroyed then.
#[test]
fn a_token_object_makes_one_token() {
    let desk = Desk::start();
    for request in ["set_serial", "set_app_id", "set_surface", "commit"] {
        let mut app = desk.starting();
        let manager = app.c.global("xdg_activation_v1");
        let seat = app.c.global("wl_seat");
        let surface = app.c.surface();
        let token = app.c.call(manager, "get_activation_token", vec![]);
        app.c.call(token, "commit", vec![]);
        app.c.expect(token, "done");
        let args = match request {
            "set_serial" => vec![A::U(1), A::O(seat)],
            "set_app_id" => vec![A::S("app")],
            "set_surface" => vec![A::O(surface)],
            _ => vec![],
        };
        app.c.call(token, request, args);
        assert!(!app.c.try_roundtrip(), "{request}");
        let error = app.c.error.clone().unwrap_or_default();
        assert!(error.contains("xdg_activation_token_v1"), "{error}");
        assert!(error.contains("already"), "{error}");
    }
}

/// The word is what counts, not the object, the manager or the app that it came from.
#[test]
fn a_token_outlives_what_made_it() {
    let desk = Desk::start();
    for gone in ["object", "manager", "app"] {
        let mut browser = desk.app("browser");
        let mut chat = desk.app("chat");
        desk.run(&format!("poise_key {KEY_A} 1"));
        desk.run(&format!("poise_key {KEY_A} 0"));
        let serial = chat.c.expect(chat.keyboard, "key").word(0);
        let manager = chat.c.global("xdg_activation_v1");
        let seat = chat.c.global("wl_seat");
        let token = chat.c.call(manager, "get_activation_token", vec![]);
        chat.c
            .call(token, "set_serial", vec![A::U(serial), A::O(seat)]);
        if gone == "manager" {
            chat.c.call(manager, "destroy", vec![]);
        }
        chat.c.call(token, "commit", vec![]);
        let word = chat.c.expect(token, "done").text(0);
        if gone == "object" {
            chat.c.call(token, "destroy", vec![]);
            chat.c.roundtrip();
        }
        let _other = (gone == "app").then(|| {
            let other = desk.app("other");
            drop(chat);
            wait::wait_for("the app to go", || {
                find_app(&desk.0.get_tree(), "chat").is_none()
            });
            other
        });
        browser.activate(&word);
        assert_eq!(desk.focused(), "browser", "{gone}");
    }
}

#[test]
fn a_word_that_is_no_token_does_nothing() {
    let desk = Desk::start();
    let (_chat, mut browser) = chat_and_browser(&desk);
    desk.run("[app_id=\"^chat$\"] focus");
    // Destroyed before its commit: there never was one.
    let manager = browser.c.global("xdg_activation_v1");
    let token = browser.c.call(manager, "get_activation_token", vec![]);
    browser.c.call(token, "destroy", vec![]);
    for word in ["", "made up", &"x".repeat(3000)] {
        browser.activate(word);
        assert_eq!(desk.focused(), "chat");
        assert!(!desk.urgent("browser"));
    }
}

/// `smart`: focus on a workspace that shows, else urgent. `focus`: go there. `urgent` and `none`:
/// never. An app that asks by itself is urgent, but for `none`.
#[test]
fn the_setting_means_what_it_means_in_sway() {
    use FocusOnWindowActivation::{Focus, None as Never, Smart, Urgent};
    for (policy, comes, marked) in [
        (Smart, false, true),
        (Focus, true, false),
        (Urgent, false, true),
        (Never, false, false),
    ] {
        let desk = Desk::with(policy);
        let mut browser = desk.app("browser");
        desk.run("workspace 2");
        let mut chat = desk.app("chat");

        let token = browser.token(None);
        browser.activate(&token);
        assert_eq!(desk.workspace(), "2", "{policy:?}, by itself");
        assert_eq!(desk.urgent("browser"), policy != Never, "{policy:?}");
        desk.run("[app_id=\"^browser$\"] urgent disable");

        desk.run("poise_click 200 500");
        let serial = chat.clicked();
        let token = chat.token(Some(serial));
        browser.activate(&token);
        let shown = if comes { "1" } else { "2" };
        assert_eq!(desk.workspace(), shown, "{policy:?}, clicked");
        assert_eq!(desk.urgent("browser"), marked, "{policy:?}, clicked");
    }
}

/// A window hidden in the scratchpad is on no workspace, also while the one it was on last shows,
/// and the same goes for a window inside a hidden container.
#[test]
fn a_window_hidden_in_the_scratchpad_asks_as_in_sway() {
    use FocusOnWindowActivation::{Focus, None as Never, Smart, Urgent};
    for (policy, comes, marked) in [
        (Smart, false, true),
        (Focus, true, false),
        (Urgent, false, true),
        (Never, false, false),
    ] {
        for (split, elsewhere) in [(false, false), (false, true), (true, false), (true, true)] {
            let what = format!("{policy:?}, in a split: {split}, elsewhere: {elsewhere}");
            let desk = Desk::with(policy);
            let mut chat = desk.app("chat");
            let mut browser = desk.app("browser");
            let _beside = split.then(|| {
                desk.run("splitv");
                let beside = desk.app("beside");
                desk.run("focus parent");
                beside
            });
            desk.run("move scratchpad");
            if elsewhere {
                desk.run("[app_id=\"^chat$\"] move workspace 2; workspace 2");
            }
            assert_eq!(desk.focused(), "chat", "{what}");
            let hidden = desk.workspace_of("browser");
            assert_eq!(hidden.as_deref(), Some("__i3_scratch"), "{what}");

            desk.run("poise_click 200 500");
            let serial = chat.clicked();
            let token = chat.token(Some(serial));
            let mut events = desk.0.ipc();
            events.subscribe(&["window"]).expect("subscribe");
            browser.activate(&token);
            assert_eq!(desk.urgent("browser"), marked, "{what}");
            if marked {
                let event = events.next_event().expect("event");
                let body: serde_json::Value = serde_json::from_slice(&event.payload).expect("json");
                assert_eq!(body["change"], "urgent", "{what}");
                assert_eq!(body["container"]["app_id"], "browser", "{what}");
                assert_eq!(body["container"]["urgent"], true, "{what}");
            }
            let focused = if comes { "browser" } else { "chat" };
            assert_eq!(desk.focused(), focused, "{what}");
            let here = if elsewhere { "2" } else { "1" };
            let place = if comes { here } else { "__i3_scratch" };
            assert_eq!(
                desk.workspace_of("browser").as_deref(),
                Some(place),
                "{what}"
            );
            assert_eq!(desk.workspace(), here, "{what}");
            // No workspace shows the mark of a window that is on none.
            let marked_workspace = desk.0.get_workspaces().iter().any(|w| w.urgent);
            assert!(!marked_workspace, "{what}");
        }
    }
}

/// Shown from the scratchpad, it is a window like any other.
#[test]
fn a_window_shown_from_the_scratchpad_comes_forward() {
    let desk = Desk::start();
    let (mut chat, mut browser) = chat_and_browser(&desk);
    desk.run("move scratchpad; scratchpad show");
    desk.run("[app_id=\"^chat$\"] focus");
    desk.run(&format!("poise_key {KEY_A} 1"));
    desk.run(&format!("poise_key {KEY_A} 0"));
    let key = chat.c.expect(chat.keyboard, "key").word(0);
    let token = chat.token(Some(key));
    browser.activate(&token);
    assert_eq!(desk.focused(), "browser");
    assert!(!desk.urgent("browser"));
}

/// `smart` looks at what shows, not only at the screen with the focus.
#[test]
fn smart_focuses_a_window_on_the_other_screen() {
    let desk = Desk::start();
    let mut browser = desk.app("browser");
    desk.run("poise_add_virtual_output TEST-2 1000 1000 S1");
    desk.run("focus output TEST-2");
    let mut chat = desk.app("chat");
    assert_ne!(desk.workspace_of("chat"), desk.workspace_of("browser"));
    desk.run(&format!("poise_key {KEY_A} 1"));
    desk.run(&format!("poise_key {KEY_A} 0"));
    let key = chat.c.expect(chat.keyboard, "key").word(0);
    let token = chat.token(Some(key));
    browser.activate(&token);
    assert_eq!(desk.focused(), "browser");
}

/// A notification: a click on a layer surface that never has the keyboard.
#[test]
fn a_click_on_a_notification_opens_its_app() {
    let desk = Desk::start();
    let (_chat, mut browser) = chat_and_browser(&desk);
    desk.run("[app_id=\"^chat$\"] focus");
    let mut cards = desk.starting();
    let shell = cards.c.global("zwlr_layer_shell_v1");
    let surface = cards.c.surface();
    let args = vec![A::O(surface), A::O(0), A::U(3), A::S("notifications")];
    let layer = cards.c.call(shell, "get_layer_surface", args);
    cards.c.call(layer, "set_size", vec![A::U(300), A::U(100)]);
    // Top and right.
    cards.c.call(layer, "set_anchor", vec![A::U(1 | 8)]);
    cards.c.call(surface, "commit", vec![]);
    cards.c.expect(layer, "configure");
    cards.c.draw(surface, 300, 100, 0xffaa_3333);
    cards.c.roundtrip();

    desk.run("poise_click 900 50");
    let serial = cards.clicked();
    let token = cards.token(Some(serial));
    browser.activate(&token);
    assert_eq!(desk.focused(), "browser");
}

/// The launcher runs `exec`; the app is up already and its new process hands the token over.
#[test]
fn an_app_started_again_comes_forward() {
    let desk = Desk::start();
    let dir = tempfile::tempdir().expect("dir");
    let (_chat, mut browser) = chat_and_browser(&desk);
    desk.run("[app_id=\"^chat$\"] focus");
    let token = desk.exec_token(dir.path());
    assert!(!token.is_empty(), "exec gives a token");
    browser.activate(&token);
    assert_eq!(desk.focused(), "browser");
}

// Where an app opens.

#[test]
fn a_slow_app_opens_where_it_was_started() {
    let desk = Desk::start();
    let dir = tempfile::tempdir().expect("dir");
    let _here = desk.app("editor");
    let token = desk.exec_token(dir.path());
    desk.run("workspace 2");
    let _other = desk.app("chat");
    let mut slow = desk.starting();
    slow.open_with("slow", &token);
    assert_eq!(desk.workspace_of("slow").as_deref(), Some("1"));
    assert_eq!(desk.workspace(), "2", "it does not pull");
    assert_eq!(desk.focused(), "chat");
    desk.run("workspace 1");
    assert_eq!(desk.focused(), "slow", "it is what was opened there last");

    // The token was for that window.
    desk.run("workspace 3");
    let mut next = desk.starting();
    next.open_with("next", &token);
    assert_eq!(desk.workspace_of("next").as_deref(), Some("3"));
    assert_eq!(desk.focused(), "next");
}

/// With `focus`, an app that is up may take you along. One that opens elsewhere may not, whether
/// it asks before its window is up or after.
#[test]
fn a_slow_app_does_not_pull_with_any_setting() {
    let desk = Desk::with(FocusOnWindowActivation::Focus);
    let dir = tempfile::tempdir().expect("dir");
    let _here = desk.app("editor");
    let token = desk.exec_token(dir.path());
    desk.run("workspace 2");
    let mut slow = desk.starting();
    slow.open_with("slow", &token);
    slow.activate(&token);
    assert_eq!(desk.workspace_of("slow").as_deref(), Some("1"));
    assert_eq!(desk.workspace(), "2");
}

/// You started it on an empty workspace, which went away when you left it.
#[test]
fn the_workspace_comes_back_for_a_slow_app() {
    let desk = Desk::start();
    let dir = tempfile::tempdir().expect("dir");
    let _here = desk.app("editor");
    desk.run("workspace 5:mail");
    let token = desk.exec_token(dir.path());
    desk.run("workspace 1");
    let gone = desk.0.get_workspaces().iter().all(|w| w.name != "5:mail");
    assert!(gone, "an empty workspace goes away");
    let mut slow = desk.starting();
    slow.open_with("slow", &token);
    assert_eq!(desk.workspace_of("slow").as_deref(), Some("5:mail"));
    assert_eq!(desk.workspace(), "1");
}

#[test]
fn an_assign_rule_wins() {
    let mut config = config(FocusOnWindowActivation::Smart);
    let rule = poise_wm::parse_assign_rule("assign [app_id=\"^slow$\"] workspace 7");
    config.window_assigns.push(rule.expect("rule"));
    let desk = Desk(HeadlessCompositor::start_with_config(1000, 1000, config));
    let dir = tempfile::tempdir().expect("dir");
    let _here = desk.app("editor");
    let token = desk.exec_token(dir.path());
    desk.run("workspace 2");
    let mut slow = desk.starting();
    slow.open_with("slow", &token);
    assert_eq!(desk.workspace_of("slow").as_deref(), Some("7"));
    assert_eq!(desk.workspace(), "2");
}

/// `no_focus` is about the opening alone. The name may come at any time before the first picture,
/// and the window comes forward for who may bring it.
#[test]
fn a_window_that_opens_without_the_focus_gets_it_when_you_ask() {
    let mut config = config(FocusOnWindowActivation::Smart);
    let rule = poise_wm::parse_no_focus_rule("no_focus [app_id=\"^quiet$\"]");
    config.no_focus.push(rule.expect("rule"));
    let desk = Desk(HeadlessCompositor::start_with_config(1000, 1000, config));
    let mut editor = desk.app("editor");
    let mut quiet = desk.starting();
    let shell = quiet.c.global("xdg_wm_base");
    let surface = quiet.c.surface();
    let xdg = quiet.c.call(shell, "get_xdg_surface", vec![A::O(surface)]);
    let role = quiet.c.call(xdg, "get_toplevel", vec![]);
    quiet.c.call(surface, "commit", vec![]);
    quiet.c.expect(xdg, "configure");
    quiet.c.call(role, "set_app_id", vec![A::S("quiet")]);
    quiet.c.draw(surface, 1000, 1000, 0xff33_66aa);
    quiet.c.roundtrip();
    quiet.w = Some(Window { surface, xdg, role });
    assert_eq!(desk.focused(), "editor");

    desk.run("poise_click 200 500");
    let serial = editor.clicked();
    let token = quiet.token(None);
    quiet.activate(&token);
    assert_eq!(desk.focused(), "editor", "it asks by itself");
    let token = editor.token(Some(serial));
    quiet.activate(&token);
    assert_eq!(desk.focused(), "quiet", "a clicked link");
    desk.run("poise_click 200 500");
    assert_eq!(desk.focused(), "editor");
    // An app that says its name this late is asked for another size, and is not in its place
    // before it answers or Poise stops waiting.
    wait::wait_for("a click to focus the window", || {
        desk.run("poise_click 800 500");
        desk.focused() == "quiet"
    });
}

/// A click in a panel that starts an app itself, with a token of its own.
#[test]
fn a_token_that_a_client_made_says_where_too() {
    let desk = Desk::start();
    let mut chat = desk.app("chat");
    desk.run("poise_click 200 500");
    let serial = chat.clicked();
    let token = chat.token(Some(serial));
    desk.run("workspace 2");
    let mut browser = desk.starting();
    browser.open_with("browser", &token);
    assert_eq!(desk.workspace_of("browser").as_deref(), Some("1"));
    assert_eq!(desk.workspace(), "2");
}

const APP: &str = "POISE_TEST_APP";

/// Not a test: the app that [`an_app_without_tokens_is_known_by_its_process`] starts. It waits
/// for the file `go`, opens a window, and closes it when the file `stop` is there.
#[test]
#[ignore = "started by another test"]
fn app_process() {
    let Some(dir) = std::env::var_os(APP).map(PathBuf::from) else {
        return;
    };
    let until = |name: &str| {
        let start = Instant::now();
        while !dir.join(name).exists() && start.elapsed() < Duration::from_secs(60) {
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    until("go");
    let socket = std::fs::read_to_string(dir.join("socket")).expect("socket");
    let mut app = App::connect(Path::new(&socket));
    app.open("process");
    until("stop");
}

#[test]
fn an_app_without_tokens_is_known_by_its_process() {
    let desk = Desk::start();
    let dir = tempfile::tempdir().expect("dir");
    let socket = desk.0.wayland_socket.to_str().expect("path");
    std::fs::write(dir.path().join("socket"), socket).expect("write");
    let _here = desk.app("editor");
    // In a shell in a shell: not the process that Poise started.
    let me = std::env::current_exe().expect("exe");
    desk.run(&format!(
        "exec sh -c '{APP}={} {} --ignored --exact activation::app_process && true' && true",
        dir.path().display(),
        me.display()
    ));
    desk.run("workspace 2");
    std::fs::write(dir.path().join("go"), "").expect("write");
    let place = wait::wait_for_some("the app's window", || desk.workspace_of("process"));
    std::fs::write(dir.path().join("stop"), "").expect("write");
    assert_eq!(place, "1");
    assert_eq!(desk.workspace(), "2");
}
