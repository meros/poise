//! A menu that an app opened with a grab (`xdg_popup.grab`) has the keyboard, the innermost one
//! first, for as long as what it hangs from would have it. Closing it gives the keyboard back.

use poise_config::PoiseConfig;
use poise_harness::HeadlessCompositor;
use poise_harness::common::{lock, run, unlock};
use poise_harness::raw_client::{A, RawClient, Window};

const KEY_A: u32 = 30;
/// `xdg_toplevel.state.activated`
const ACTIVATED: u32 = 4;

struct App {
    c: RawClient,
    keyboard: u32,
    w: Window,
}

impl App {
    fn open(comp: &HeadlessCompositor, title: &str) -> Self {
        let mut app = Self::connect(comp);
        app.w = app.c.window(title);
        app.c.expect(app.keyboard, "enter");
        app
    }

    /// Without a window.
    fn connect(comp: &HeadlessCompositor) -> Self {
        let mut c = RawClient::connect(&comp.wayland_socket);
        let seat = c.global("wl_seat");
        let keyboard = c.call(seat, "get_keyboard", vec![]);
        let w = Window {
            surface: 0,
            xdg: 0,
            role: 0,
        };
        Self { c, keyboard, w }
    }

    /// A menu of 60 x 40 at (5, 15) on `parent`, an `xdg_surface`, or on `panel`.
    fn menu_on(&mut self, parent: u32, panel: Option<u32>, grab: bool) -> Window {
        let c = &mut self.c;
        let seat = c.global("wl_seat");
        let shell = c.global("xdg_wm_base");
        let positioner = c.call(shell, "create_positioner", vec![]);
        c.call(positioner, "set_size", vec![A::I(60), A::I(40)]);
        let rect = vec![A::I(5), A::I(5), A::I(10), A::I(10)];
        c.call(positioner, "set_anchor_rect", rect);
        // Below and to the right of it.
        c.call(positioner, "set_anchor", vec![A::U(6)]);
        c.call(positioner, "set_gravity", vec![A::U(8)]);
        let surface = c.surface();
        let xdg = c.call(shell, "get_xdg_surface", vec![A::O(surface)]);
        let role = c.call(xdg, "get_popup", vec![A::O(parent), A::O(positioner)]);
        if let Some(panel) = panel {
            c.call(panel, "get_popup", vec![A::O(role)]);
        }
        if grab {
            c.call(role, "grab", vec![A::O(seat), A::U(0)]);
        }
        c.call(surface, "commit", vec![]);
        c.expect(role, "configure");
        c.draw(surface, 60, 40, 0xff00_ff00);
        c.roundtrip();
        Window { surface, xdg, role }
    }

    fn menu(&mut self, parent: Window) -> Window {
        self.menu_on(parent.xdg, None, true)
    }

    /// The surface that has the keyboard, of this app.
    fn has_keys(&mut self) -> Option<u32> {
        self.c.roundtrip();
        let mut events = self.c.events.iter().rev();
        let last =
            events.find(|e| e.object == self.keyboard && matches!(&*e.name, "enter" | "leave"));
        last.filter(|e| e.name == "enter").map(|e| e.word(1))
    }

    fn keys_pressed(&mut self) -> usize {
        self.c.roundtrip();
        let keys = self.c.of(self.keyboard, "key");
        keys.filter(|e| e.word(3) == 1).count()
    }

    fn is_told_to_close(&self, menu: Window) -> bool {
        self.c.count(menu.role, "popup_done") > 0
    }

    /// Draw the window in the size it has now.
    fn fit(&mut self) {
        self.c.roundtrip();
        let last = self.c.of(self.w.role, "configure").last();
        let size = last.map(|e| (e.int(0), e.int(1))).expect("a size");
        self.c.draw(self.w.surface, size.0, size.1, 0xff20_40c0);
        self.c.roundtrip();
    }

    /// Whether the window should look as the active one.
    fn is_active(&mut self) -> bool {
        self.c.roundtrip();
        let last = self.c.of(self.w.role, "configure").last();
        last.expect("a configure").list(2).contains(&ACTIVATED)
    }
}

fn desk() -> HeadlessCompositor {
    HeadlessCompositor::start(1280, 720)
}

fn press_a(comp: &HeadlessCompositor) {
    run(comp, &format!("poise_key {KEY_A} 1"));
    run(comp, &format!("poise_key {KEY_A} 0"));
}

#[test]
fn a_menu_in_a_menu_has_the_keyboard_and_gives_it_back() {
    let comp = desk();
    let mut app = App::open(&comp, "app");
    let window = app.w;
    let first = app.menu(window);
    assert_eq!(app.has_keys(), Some(first.surface));
    let second = app.menu(first);
    assert_eq!(app.has_keys(), Some(second.surface));
    press_a(&comp);
    assert_eq!(app.keys_pressed(), 1);
    assert!(app.is_active(), "the window stays the active one");
    app.c.close_window(second);
    assert_eq!(app.has_keys(), Some(first.surface));
    app.c.close_window(first);
    assert_eq!(app.has_keys(), Some(window.surface));
}

/// Panels hear nothing of a menu, and Poise's own shortcuts work in it.
#[test]
fn the_window_of_a_menu_stays_the_focused_one() {
    const KEY_M: u32 = 50;
    const SUPER: u32 = 125;
    let config = PoiseConfig::from_sway_config("bindsym Mod4+m mark --toggle hit\n");
    let comp = HeadlessCompositor::start_with_config(1280, 720, config);
    let mut app = App::open(&comp, "app");
    let window = app.w;
    let mut events = comp.ipc();
    let reply = events.subscribe(&["window"]).expect("subscribe");
    assert!(reply.contains("true"), "{reply}");
    // The first event after `what`, which itself makes none, is that of the shortcut.
    let mut shortcut_after = |what: &str| {
        for (key, down) in [(SUPER, 1), (KEY_M, 1), (KEY_M, 0), (SUPER, 0)] {
            run(&comp, &format!("poise_key {key} {down}"));
        }
        let event = events.next_event().expect("an event");
        let event: serde_json::Value = serde_json::from_slice(&event.payload).expect("JSON");
        assert_eq!(event["change"], "mark", "{what}: {event}");
        assert_eq!(event["container"]["focused"], true, "{what}: {event}");
    };
    let menu = app.menu(window);
    assert_eq!(app.has_keys(), Some(menu.surface));
    shortcut_after("a menu opens");
    assert_eq!(app.has_keys(), Some(menu.surface));
    app.c.close_window(menu);
    assert_eq!(app.has_keys(), Some(window.surface));
    shortcut_after("a menu closes");
    let keys = app.c.of(app.keyboard, "key");
    assert_eq!(keys.filter(|e| e.word(2) == KEY_M).count(), 0);
}

#[test]
fn a_menu_without_a_grab_leaves_the_keyboard_where_it_is() {
    let comp = desk();
    let mut app = App::open(&comp, "app");
    let window = app.w;
    let tip = app.menu_on(window.xdg, None, false);
    assert_eq!(app.has_keys(), Some(window.surface));
    // Also on a menu that has it.
    app.c.close_window(tip);
    let menu = app.menu(window);
    app.menu_on(menu.xdg, None, false);
    assert_eq!(app.has_keys(), Some(menu.surface));
}

/// As with a menu bar: the next menu opens before the last one is gone.
#[test]
fn the_newest_of_two_menus_has_the_keyboard() {
    let comp = desk();
    let mut app = App::open(&comp, "app");
    let window = app.w;
    let file = app.menu(window);
    let edit = app.menu(window);
    assert_eq!(app.has_keys(), Some(edit.surface));
    app.c.close_window(file);
    assert_eq!(app.has_keys(), Some(edit.surface));
    app.c.close_window(edit);
    assert_eq!(app.has_keys(), Some(window.surface));
}

/// An app that keeps the objects of a menu it hides.
#[test]
fn a_menu_that_the_app_hides_gives_the_keyboard_back() {
    let comp = desk();
    let mut app = App::open(&comp, "app");
    let window = app.w;
    let menu = app.menu(window);
    let nothing = vec![A::O(0), A::I(0), A::I(0)];
    app.c.call(menu.surface, "attach", nothing);
    app.c.call(menu.surface, "commit", vec![]);
    app.c.roundtrip();
    assert_eq!(app.has_keys(), Some(window.surface));
}

/// Before the app has answered `popup_done`.
#[test]
fn a_press_outside_takes_the_keyboard_from_the_menu() {
    let comp = desk();
    let mut other = App::open(&comp, "other");
    let mut app = App::open(&comp, "app");
    other.fit();
    app.fit();
    let window = app.w;
    let menu = app.menu(window);
    assert_eq!(app.has_keys(), Some(menu.surface));
    run(&comp, "poise_click 1000 600");
    assert_eq!(app.has_keys(), Some(window.surface));
    assert!(app.is_told_to_close(menu));
    app.c.close_window(menu);

    let menu = app.menu(window);
    run(&comp, "poise_click 200 600");
    assert_eq!(app.has_keys(), None);
    assert!(app.is_told_to_close(menu));
    assert_eq!(other.has_keys(), Some(other.w.surface));
    app.c.close_window(menu);
    assert_eq!(app.has_keys(), None);
    assert_eq!(other.has_keys(), Some(other.w.surface));
}

#[test]
fn a_menu_of_another_window_does_not_take_the_keyboard() {
    let comp = desk();
    let mut behind = App::open(&comp, "behind");
    let mut app = App::open(&comp, "app");
    let its_window = behind.w;
    let menu = behind.menu(its_window);
    assert_eq!(behind.has_keys(), None);
    assert_eq!(app.has_keys(), Some(app.w.surface));
    // With its window, it gets it.
    run(&comp, "focus left");
    assert_eq!(app.has_keys(), None);
    assert_eq!(behind.has_keys(), Some(menu.surface));
    run(&comp, "focus right");
    assert_eq!(behind.has_keys(), None);
    assert_eq!(app.has_keys(), Some(app.w.surface));
}

#[test]
fn an_app_that_dies_with_its_menus_leaves_the_keyboard_to_the_next_window() {
    let comp = desk();
    let mut other = App::open(&comp, "other");
    let mut app = App::open(&comp, "app");
    let first = app.menu(app.w);
    let second = app.menu(first);
    assert_eq!(app.has_keys(), Some(second.surface));
    drop(app);
    let window = other.w.surface;
    let enters = |c: &RawClient| c.count(other.keyboard, "enter");
    assert!(other.c.wait(|c| enters(c) == 2));
    assert_eq!(other.has_keys(), Some(window));
    press_a(&comp);
    assert_eq!(other.keys_pressed(), 1);
}

#[test]
fn a_menu_has_no_keyboard_while_the_session_is_locked() {
    let comp = desk();
    let mut app = App::open(&comp, "app");
    let window = app.w;
    let menu = app.menu(window);
    let mut locker = lock(&comp);
    assert_eq!(app.has_keys(), None);
    // Neither one that was there, nor a new one, nor one that closes.
    let inner = app.menu(menu);
    assert_eq!(app.has_keys(), None);
    app.c.close_window(inner);
    assert_eq!(app.has_keys(), None);
    press_a(&comp);
    assert_eq!(app.keys_pressed(), 0);
    unlock(&mut locker);
    assert_eq!(app.has_keys(), Some(menu.surface));
    let mut locker = lock(&comp);
    app.c.close_window(menu);
    assert_eq!(app.has_keys(), None);
    unlock(&mut locker);
    assert_eq!(app.has_keys(), Some(window.surface));
}

#[test]
fn the_overview_takes_the_keyboard_from_a_menu() {
    let comp = desk();
    let mut app = App::open(&comp, "app");
    let window = app.w;
    let menu = app.menu(window);
    run(&comp, "poise_overview open");
    app.c.expect(menu.role, "popup_done");
    let before = app.has_keys();
    assert_ne!(before, Some(menu.surface));
    app.c.close_window(menu);
    assert_eq!(app.has_keys(), before);
    run(&comp, "poise_overview close");
    assert!(app.c.wait(|c| c.of(app.keyboard, "enter").count() > 1));
    assert_eq!(app.has_keys(), Some(window.surface));
}

/// The input method hears of the text in the menu, and its hold on the keys lasts.
#[test]
fn an_input_method_follows_the_keyboard_into_a_menu_and_back() {
    let comp = desk();
    let mut method = RawClient::connect(&comp.wayland_socket);
    let seat = method.global("wl_seat");
    let manager = method.global("zwp_input_method_manager_v2");
    let role = method.call(manager, "get_input_method", vec![A::O(seat)]);
    let grab = method.call(role, "grab_keyboard", vec![]);
    method.roundtrip();

    let mut app = App::connect(&comp);
    let seat = app.c.global("wl_seat");
    let manager = app.c.global("zwp_text_input_manager_v3");
    let text = app.c.call(manager, "get_text_input", vec![A::O(seat)]);
    app.w = app.c.window("app");
    let window = app.w;
    let at = |app: &mut App| {
        app.c.roundtrip();
        let enters = app.c.of(text, "enter").count();
        assert_eq!(enters, app.c.count(text, "leave") + 1);
        app.c.of(text, "enter").last().map(|e| e.word(0))
    };
    assert_eq!(at(&mut app), Some(window.surface));
    let menu = app.menu(window);
    assert_eq!(app.has_keys(), Some(menu.surface));
    assert_eq!(at(&mut app), Some(menu.surface));
    app.c.call(text, "enable", vec![]);
    app.c.call(text, "commit", vec![]);
    app.c.roundtrip();
    method.expect(role, "activate");
    press_a(&comp);
    method.roundtrip();
    assert_eq!(method.of(grab, "key").count(), 2);
    assert_eq!(app.keys_pressed(), 0);
    app.c.close_window(menu);
    assert_eq!(app.has_keys(), Some(window.surface));
    assert_eq!(at(&mut app), Some(window.surface));
}

/// A viewer of another computer that has all keys keeps them while its own menu is open, as in sway.
#[test]
fn an_app_that_took_the_shortcuts_keeps_them_in_its_menu() {
    let comp = desk();
    let mut app = App::open(&comp, "app");
    let window = app.w;
    let seat = app.c.global("wl_seat");
    let manager = app.c.global("zwp_keyboard_shortcuts_inhibit_manager_v1");
    let args = vec![A::O(window.surface), A::O(seat)];
    let all = app.c.call(manager, "inhibit_shortcuts", args);
    app.c.expect(all, "active");
    let menu = app.menu(window);
    assert_eq!(app.has_keys(), Some(menu.surface));
    app.c.close_window(menu);
    app.c.roundtrip();
    assert_eq!(app.c.count(all, "inactive"), 0);
}

/// `interactivity` is `keyboard_interactivity` of the layer surface.
fn panel(app: &mut App, interactivity: u32) -> (u32, u32) {
    let c = &mut app.c;
    let shell = c.global("zwlr_layer_shell_v1");
    let surface = c.surface();
    let args = vec![A::O(surface), A::O(0), A::U(2), A::S("panel")];
    let role = c.call(shell, "get_layer_surface", args);
    c.call(role, "set_size", vec![A::U(200), A::U(100)]);
    // Top left.
    c.call(role, "set_anchor", vec![A::U(1 | 4)]);
    c.call(
        role,
        "set_keyboard_interactivity",
        vec![A::U(interactivity)],
    );
    c.call(surface, "commit", vec![]);
    c.expect(role, "configure");
    c.draw(surface, 200, 100, 0xff33_66aa);
    c.roundtrip();
    (surface, role)
}

#[test]
fn a_menu_of_a_panel_has_the_keyboard_when_the_panel_has() {
    let comp = desk();
    let mut app = App::open(&comp, "app");
    let mut bar = App::connect(&comp);
    // One that takes no keys, as most bars.
    let (_, role) = panel(&mut bar, 0);
    let menu = bar.menu_on(0, Some(role), true);
    assert_eq!(bar.has_keys(), None);
    assert_eq!(app.has_keys(), Some(app.w.surface));
    bar.c.close_window(menu);

    // One that takes them when it is clicked. A click in its menu leaves them there.
    let (surface, role) = panel(&mut bar, 2);
    run(&comp, "poise_click 150 80");
    assert_eq!(bar.has_keys(), Some(surface));
    let menu = bar.menu_on(0, Some(role), true);
    assert_eq!(bar.has_keys(), Some(menu.surface));
    run(&comp, "poise_click 30 30");
    assert!(!bar.is_told_to_close(menu));
    assert_eq!(bar.has_keys(), Some(menu.surface));
    bar.c.close_window(menu);
    assert_eq!(bar.has_keys(), Some(surface));
    assert_eq!(app.has_keys(), None);
}
