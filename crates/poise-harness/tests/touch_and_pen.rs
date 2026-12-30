//! Touchscreens (`wl_touch`) and pens (`zwp_tablet_v2`), seen by strict clients.

use poise_config::{DeviceSettings, FocusFollowsMouse, PoiseConfig};
use poise_harness::hosted::HostedDesk;
use poise_harness::raw_client::{A, Event, RawClient, Window};
use poise_harness::{HeadlessCompositor, wait};
use serde_json::Value;

const FINGER: &str = "1:2:Finger";
const PEN: &str = "1:3:Pen";
const LEFT: u32 = 0x110;
const RIGHT: u32 = 0x111;

fn mapped(input: &str, output: &str) -> PoiseConfig {
    let mut config = HeadlessCompositor::plain_config();
    config.focus_follows_mouse = FocusFollowsMouse::No;
    let set = DeviceSettings {
        map_to_output: Some(output.into()),
        ..DeviceSettings::default()
    };
    config.input.set_for(input, &set);
    config
}

struct Desk(HeadlessCompositor);

impl Desk {
    /// 1000x1000, so places are easy.
    fn start() -> Self {
        let mut config = HeadlessCompositor::plain_config();
        config.focus_follows_mouse = FocusFollowsMouse::No;
        Self::with(config)
    }

    fn with(config: PoiseConfig) -> Self {
        let desk = Self(HeadlessCompositor::start_with_config(1000, 1000, config));
        desk.ok(&format!("poise_test_screen_device add touch {FINGER}"));
        desk.ok(&format!("poise_test_screen_device add pen {PEN}"));
        desk
    }

    fn ok(&self, cmd: &str) {
        let reply = self.0.run_command(cmd);
        assert!(reply.contains("\"success\": true"), "{cmd}: {reply}");
    }

    fn touch(&self, what: &str) {
        self.ok(&format!("poise_test_touch {FINGER} {what}"));
        self.ok(&format!("poise_test_touch {FINGER} frame"));
    }

    fn pen(&self, what: &str) {
        self.ok(&format!("poise_test_pen {PEN} pen {what}"));
    }

    fn app(&self, title: &str) -> App {
        App::open(RawClient::connect(&self.0.wayland_socket), title, true)
    }

    /// An app that knows only the mouse.
    fn mouse_app(&self, title: &str) -> App {
        App::open(RawClient::connect(&self.0.wayland_socket), title, false)
    }

    /// Two windows beside each other: both draw at their new size.
    fn two_apps(&self) -> (App, App) {
        let (mut a, mut b) = (self.app("a"), self.app("b"));
        for app in [&mut a, &mut b] {
            app.sync();
            let surface = app.w.surface;
            app.c.draw(surface, 500, 1000, 0xff33_66aa);
            app.sync();
        }
        a.moused();
        b.moused();
        (a, b)
    }

    fn input(&self) -> Value {
        serde_json::from_str(&self.0.inspect("input")).expect("json")
    }

    fn focused(&self) -> String {
        fn find(n: &poise_ipc::IpcTreeNode) -> Option<String> {
            if n.focused {
                return n.name.clone();
            }
            n.nodes.iter().chain(&n.floating_nodes).find_map(find)
        }
        find(&self.0.get_tree()).unwrap_or_default()
    }

    fn second_output(&self, scale: &str, more: &str) {
        self.ok("poise_add_virtual_output TEST-2 1200 600 S123");
        self.ok("output HEADLESS-1 pos 0 0");
        self.ok(&format!("output TEST-2 scale {scale} pos 1000 0 {more}"));
        self.ok("focus output TEST-2");
    }
}

struct App {
    c: RawClient,
    w: Window,
    touch: u32,
    pointer: u32,
    tablets: u32,
}

impl App {
    fn open(mut c: RawClient, title: &str, screens: bool) -> Self {
        let seat = c.global("wl_seat");
        let pointer = c.call(seat, "get_pointer", vec![]);
        let (mut touch, mut tablets) = (0, 0);
        if screens {
            touch = c.call(seat, "get_touch", vec![]);
            let manager = c.global("zwp_tablet_manager_v2");
            tablets = c.call(manager, "get_tablet_seat", vec![A::O(seat)]);
        }
        let w = c.window(title);
        c.draw(w.surface, 1500, 1500, 0xff33_66aa);
        c.roundtrip();
        Self {
            c,
            w,
            touch,
            pointer,
            tablets,
        }
    }

    fn sync(&mut self) {
        self.c.roundtrip();
    }

    /// What happened to the `wl_touch` since the last call, in short.
    fn touched(&mut self) -> Vec<String> {
        self.sync();
        let touch = self.touch;
        let mut out = Vec::new();
        for e in &self.c.events {
            // An id may have named something else before.
            if (e.object, &*e.interface) != (touch, "wl_touch") {
                continue;
            }
            let px = |i: usize| f64::from(e.word(i) as i32) / 256.0;
            out.push(match &*e.name {
                "down" => format!("down {} {:.0},{:.0}", e.word(3), px(4), px(5)),
                "motion" => format!("motion {} {:.0},{:.0}", e.word(1), px(2), px(3)),
                "up" => format!("up {}", e.word(2)),
                other => other.to_owned(),
            });
        }
        self.c.events.retain(|e| e.object != touch);
        out
    }

    /// The same for all pen tools, without the frames.
    fn penned(&mut self) -> Vec<String> {
        self.sync();
        let mut out = Vec::new();
        for e in &self.c.events {
            if e.interface != "zwp_tablet_tool_v2" {
                continue;
            }
            let px = |i: usize| f64::from(e.word(i) as i32) / 256.0;
            out.push(match &*e.name {
                "proximity_in" => "in".into(),
                "proximity_out" => "out".into(),
                "motion" => format!("motion {:.0},{:.0}", px(0), px(1)),
                "pressure" => format!("pressure {}", e.word(0)),
                "tilt" => format!("tilt {:.0},{:.0}", px(0), px(1)),
                "button" => format!("button {:#x} {}", e.word(1), e.word(2)),
                "down" => "down".into(),
                "up" => "up".into(),
                "removed" => "removed".into(),
                // What the tool is, and `frame`.
                _ => continue,
            });
        }
        self.c
            .events
            .retain(|e| e.interface != "zwp_tablet_tool_v2" || e.name == "type");
        out
    }

    fn buttons(&mut self) -> Vec<(u32, u32)> {
        self.sync();
        self.c
            .of(self.pointer, "button")
            .map(|e| (e.word(2), e.word(3)))
            .collect()
    }

    /// How often the mouse did something in the app since the last call.
    fn moused(&mut self) -> usize {
        self.sync();
        let pointer = self.pointer;
        let before = self.c.events.len();
        self.c
            .events
            .retain(|e| e.object != pointer || !["enter", "motion", "button"].contains(&&*e.name));
        before - self.c.events.len()
    }
}

const NONE: [&str; 0] = [];

// Fingers.

#[test]
fn each_finger_belongs_to_the_surface_it_went_down_on() {
    let desk = Desk::start();
    let (mut a, mut b) = desk.two_apps();
    assert_eq!(desk.focused(), "b");
    desk.touch("down 0 0.1 0.2");
    assert_eq!(desk.focused(), "a", "a touch focuses the window");
    desk.touch("down 1 0.6 0.5");
    assert_eq!(desk.focused(), "b");
    assert_eq!(a.touched(), ["down 0 100,200", "frame"]);
    assert_eq!(b.touched(), ["down 1 100,500", "frame"]);
    // Out of its window, over the other.
    desk.touch("motion 0 0.7 0.3");
    desk.touch("up 0");
    desk.touch("motion 1 0.6 0.6");
    assert_eq!(a.touched(), ["motion 0 700,300", "frame", "up 0", "frame"]);
    assert_eq!(b.touched(), ["motion 1 100,600", "frame"]);
    desk.touch("down 5 0.6 0.1");
    desk.touch("up 1");
    desk.touch("up 5");
    assert_eq!(
        b.touched(),
        ["down 0 100,100", "frame", "up 1", "frame", "up 0", "frame"]
    );
    assert!(a.buttons().is_empty() && b.buttons().is_empty());
}

#[test]
fn a_touch_hides_the_pointer_until_the_mouse_moves() {
    let desk = Desk::start();
    let mut app = desk.app("a");
    desk.ok("poise_motion_abs 300 300");
    app.c.expect(app.pointer, "enter");
    desk.touch("down 0 0.5 0.5");
    app.sync();
    assert_eq!(app.c.count(app.pointer, "leave"), 1);
    assert_eq!(desk.input()["cursor_hidden"], true);
    desk.touch("up 0");
    // Something changes under it: still away.
    let w = app.w;
    app.moused();
    app.c.draw(w.surface, 1400, 1400, 0xff00_00ff);
    app.sync();
    assert_eq!(app.moused(), 0);
    desk.ok("poise_motion_abs 310 300");
    app.sync();
    assert_eq!(app.c.count(app.pointer, "enter"), 1);
    assert_eq!(desk.input()["cursor_hidden"], false);

    // A click without a motion is at the pointer, not at the finger.
    desk.touch("down 0 0.5 0.5");
    desk.touch("up 0");
    desk.ok("poise_button 272 1");
    desk.ok("poise_button 272 0");
    assert_eq!(app.buttons(), [(LEFT, 1), (LEFT, 0)]);
    assert_eq!(app.c.count(app.pointer, "enter"), 2);
}

#[test]
fn an_app_without_touch_gets_a_mouse() {
    let desk = Desk::start();
    let mut app = desk.mouse_app("old");
    desk.touch("down 0 0.25 0.5");
    desk.touch("down 1 0.75 0.5");
    desk.touch("motion 1 0.8 0.5");
    desk.touch("motion 0 0.3 0.5");
    desk.touch("up 1");
    assert_eq!(app.buttons(), [(LEFT, 1)], "one finger is the button");
    desk.touch("up 0");
    assert_eq!(app.buttons(), [(LEFT, 1), (LEFT, 0)]);
    let enter = app.c.expect(app.pointer, "enter");
    assert_eq!((enter.word(2) >> 8, enter.word(3) >> 8), (250, 500));
    let motion = app.c.expect(app.pointer, "motion");
    assert_eq!((motion.word(1) >> 8, motion.word(2) >> 8), (300, 500));
    assert_eq!(desk.input()["cursor_hidden"], true);
}

#[test]
fn places_are_right_with_scale_and_transform() {
    for (scale, transform, size, want) in [
        ("1.5", "normal", (800.0, 400.0), (0.25, 0.1)),
        ("2", "normal", (600.0, 300.0), (0.25, 0.1)),
        // As sway: the picture is turned with the clock.
        ("1.5", "90", (400.0, 800.0), (0.1, 0.75)),
        ("2", "180", (600.0, 300.0), (0.75, 0.9)),
        ("2", "270", (300.0, 600.0), (0.9, 0.25)),
        ("2", "flipped-90", (300.0, 600.0), (0.9, 0.75)),
    ] {
        let desk = Desk::with(mapped("*", "TEST-2"));
        let mut other = desk.app("other");
        desk.second_output(scale, &format!("transform {transform}"));
        let mut app = desk.app("app");
        app.touched();
        desk.touch("down 0 0.25 0.1");
        desk.touch("up 0");
        let place = format!("{:.0},{:.0}", size.0 * want.0, size.1 * want.1);
        let what = format!("scale {scale} transform {transform}");
        assert_eq!(
            app.touched(),
            [&*format!("down 0 {place}"), "frame", "up 0", "frame"],
            "{what}"
        );
        desk.pen("in 0.25 0.1");
        assert!(app.penned().contains(&format!("motion {place}")), "{what}");
        assert_eq!(other.touched(), NONE);
        assert_eq!(other.penned(), NONE);
    }
}

#[test]
fn a_device_follows_its_screen_by_make_model_and_serial() {
    let probe = Desk::start();
    probe.second_output("1", "");
    let outputs = probe.0.get_outputs();
    let o = outputs.iter().find(|o| o.name == "TEST-2").expect("TEST-2");
    let id = format!("{} {} {}", o.make, o.model, o.serial);
    drop(probe);

    let desk = Desk::with(mapped(FINGER, id.trim()));
    let mut left = desk.app("left");
    left.moused();
    // Its screen is not there: the finger does nothing, and does not land on another screen.
    desk.touch("down 0 0.5 0.5");
    desk.touch("up 0");
    assert_eq!(left.touched(), NONE);
    assert_eq!(left.moused(), 0);
    for _ in 0..2 {
        desk.second_output("1", "");
        let mut right = desk.app("right");
        desk.touch("down 0 0.5 0.5");
        desk.touch("up 0");
        assert_eq!(
            right.touched(),
            ["down 0 600,300", "frame", "up 0", "frame"]
        );
        drop(right);
        desk.ok("poise_remove_virtual_output TEST-2");
        desk.touch("down 0 0.5 0.5");
        desk.touch("up 0");
        assert_eq!(left.touched(), NONE);
    }
}

#[test]
fn a_builtin_touchscreen_belongs_to_the_builtin_panel() {
    let desk = Desk::start();
    desk.ok("poise_add_virtual_output eDP-1 800 800");
    desk.ok("output HEADLESS-1 pos 0 0");
    desk.ok("output eDP-1 pos 1000 0");
    desk.ok("focus output eDP-1");
    let mut app = desk.app("app");
    desk.ok("poise_test_screen_device add touch 9:9:Panel builtin");
    desk.ok("poise_test_touch 9:9:Panel down 0 0.5 0.5");
    desk.ok("poise_test_touch 9:9:Panel frame");
    assert_eq!(app.touched(), ["down 0 400,400", "frame"]);
}

#[test]
fn unplugging_cancels_and_keeps_the_capability() {
    let desk = Desk::start();
    let mut app = desk.app("app");
    desk.touch("down 0 0.5 0.5");
    desk.touch("down 1 0.6 0.5");
    app.touched();
    desk.ok(&format!("poise_test_screen_device remove touch {FINGER}"));
    assert_eq!(app.touched(), ["cancel"]);
    // GTK 4 crashes when touch goes away while an event of it is queued.
    desk.ok(&format!("poise_test_screen_device add touch {FINGER}"));
    app.sync();
    let lost = |e: &&Event| e.name == "capabilities" && e.word(0) & 4 == 0;
    assert_eq!(app.c.events.iter().filter(lost).count(), 0);
    desk.touch("motion 0 0.1 0.1");
    desk.touch("down 0 0.5 0.5");
    assert_eq!(app.touched(), ["down 0 500,500", "frame"]);
    // A palm.
    desk.touch("cancel 0");
    assert_eq!(app.touched(), ["cancel"]);
}

#[test]
fn a_touch_outside_a_menu_closes_it() {
    let desk = Desk::start();
    let (mut app, mut other) = desk.two_apps();
    let seat = app.c.global("wl_seat");
    desk.touch("down 0 0.1 0.1");
    let serial = app.c.expect(app.touch, "down").word(0);
    // As `RawClient::popup`, with a grab on the finger's serial.
    let shell = app.c.global("xdg_wm_base");
    let positioner = app.c.call(shell, "create_positioner", vec![]);
    app.c.call(positioner, "set_size", vec![A::I(60), A::I(40)]);
    let rect = vec![A::I(5), A::I(5), A::I(10), A::I(10)];
    app.c.call(positioner, "set_anchor_rect", rect);
    let surface = app.c.surface();
    let xdg = app.c.call(shell, "get_xdg_surface", vec![A::O(surface)]);
    let args = vec![A::O(app.w.xdg), A::O(positioner)];
    let menu = app.c.call(xdg, "get_popup", args);
    app.c.call(menu, "grab", vec![A::O(seat), A::U(serial)]);
    app.c.call(surface, "commit", vec![]);
    app.c.expect(xdg, "configure");
    app.c.draw(surface, 60, 40, 0xff00_ff00);
    app.sync();
    desk.touch("up 0");
    // On the menu.
    app.touched();
    desk.touch("down 0 0.02 0.02");
    desk.touch("up 0");
    app.sync();
    assert_eq!(app.c.count(menu, "popup_done"), 0);
    let down = app.c.expect(app.touch, "down");
    assert_eq!(down.word(2), surface);
    desk.touch("down 0 0.8 0.8");
    app.c.expect(menu, "popup_done");
    other.sync();
    eprintln!(
        "{:?}",
        other.c.events.iter().rev().take(8).collect::<Vec<_>>()
    );
    assert_eq!(other.touched(), ["down 0 300,800", "frame"]);
}

#[test]
fn a_panel_gets_touches() {
    let desk = Desk::start();
    let _app = desk.app("app");
    let mut bar = RawClient::connect(&desk.0.wayland_socket);
    let seat = bar.global("wl_seat");
    let touch = bar.call(seat, "get_touch", vec![]);
    let shell = bar.global("zwlr_layer_shell_v1");
    let surface = bar.surface();
    let args = vec![A::O(surface), A::O(0), A::U(2), A::S("bar")];
    let role = bar.call(shell, "get_layer_surface", args);
    bar.call(role, "set_size", vec![A::U(0), A::U(100)]);
    bar.call(role, "set_anchor", vec![A::U(2 | 4 | 8)]);
    bar.call(surface, "commit", vec![]);
    bar.expect(role, "configure");
    bar.draw(surface, 1000, 100, 0xff11_2233);
    bar.roundtrip();
    desk.touch("down 0 0.5 0.95");
    let down = bar.expect(touch, "down");
    assert_eq!(
        (down.word(2), down.word(4) >> 8, down.word(5) >> 8),
        (surface, 500, 50)
    );
}

/// `xdg_toplevel.move` starts a drag that ends with a button's release; a finger has none.
#[test]
fn an_app_cannot_start_a_drag_from_a_finger() {
    let desk = Desk::start();
    let mut app = desk.app("app");
    desk.ok("floating enable");
    let seat = app.c.global("wl_seat");
    desk.touch("down 0 0.5 0.5");
    let serial = app.c.expect(app.touch, "down").word(0);
    let role = app.w.role;
    app.c.call(role, "move", vec![A::O(seat), A::U(serial)]);
    app.sync();
    desk.touch("motion 0 0.6 0.6");
    desk.touch("up 0");
    let seen = app.touched();
    assert!(seen.iter().any(|e| e.starts_with("motion")), "{seen:?}");
    assert_eq!(seen[seen.len() - 2..], ["up 0", "frame"]);
    desk.ok("poise_motion_abs 500 500");
    app.c.expect(app.pointer, "enter");
}

// The lock, dark screens, idle.

struct Locker {
    app: RawClient,
    lock: u32,
    surface: u32,
    role: u32,
    touch: u32,
    pointer: u32,
}

impl Locker {
    fn lock(desk: &Desk) -> Self {
        let mut app = RawClient::connect(&desk.0.wayland_socket);
        let seat = app.global("wl_seat");
        let touch = app.call(seat, "get_touch", vec![]);
        let pointer = app.call(seat, "get_pointer", vec![]);
        let manager = app.global("ext_session_lock_manager_v1");
        let output = app.global("wl_output");
        let surface = app.surface();
        let lock = app.call(manager, "lock", vec![]);
        let role = app.call(lock, "get_lock_surface", vec![A::O(surface), A::O(output)]);
        app.expect(role, "configure");
        app.draw(surface, 1000, 1000, 0xffff_0000);
        app.expect(lock, "locked");
        Self {
            app,
            lock,
            surface,
            role,
            touch,
            pointer,
        }
    }

    fn unlock(&mut self) {
        self.app.call(self.lock, "unlock_and_destroy", vec![]);
        self.app.call(self.role, "destroy", vec![]);
        self.app.call(self.surface, "destroy", vec![]);
        self.app.roundtrip();
    }
}

#[test]
fn while_locked_only_the_lock_gets_input() {
    let desk = Desk::start();
    let mut app = desk.app("app");
    desk.touch("down 0 0.5 0.5");
    desk.pen("in 0.5 0.5");
    desk.pen("down 0.5 0.5 0.5 0 0");
    app.touched();
    app.penned();
    app.moused();
    let mut locker = Locker::lock(&desk);
    assert_eq!(app.touched(), ["cancel"], "the finger is gone for the app");
    assert_eq!(app.penned(), ["pressure 0", "up", "out"]);
    // The old finger is still on the glass; it is nobody's.
    desk.touch("motion 0 0.6 0.5");
    desk.touch("up 0");
    locker.app.roundtrip();
    assert_eq!(locker.app.count(locker.touch, "down"), 0);

    desk.touch("down 0 0.3 0.4");
    let down = locker.app.expect(locker.touch, "down");
    assert_eq!(
        (down.word(2), down.word(4) >> 8, down.word(5) >> 8),
        (locker.surface, 300, 400)
    );
    // It knows no pens: a mouse.
    desk.pen("move 0.2 0.2");
    desk.pen("down 0.2 0.2 0.5 0 0");
    desk.pen("up 0.2 0.2");
    locker.app.expect(locker.pointer, "button");
    assert_eq!(app.touched(), NONE);
    assert_eq!(app.penned(), NONE);
    assert_eq!(app.moused(), 0);

    locker.unlock();
    app.touched();
    desk.touch("motion 0 0.6 0.6");
    desk.touch("up 0");
    assert_eq!(app.touched(), NONE, "a finger from the lock");
    desk.touch("down 0 0.5 0.5");
    assert_eq!(app.touched(), ["down 0 500,500", "frame"]);
}

#[test]
fn a_touch_that_wakes_a_dark_screen_reaches_nobody() {
    let desk = Desk::start();
    let mut app = desk.app("app");
    let mut idle = RawClient::connect(&desk.0.wayland_socket);
    let seat = idle.global("wl_seat");
    let notifier = idle.global("ext_idle_notifier_v1");
    let args = vec![A::U(50), A::O(seat)];
    let idler = idle.call(notifier, "get_idle_notification", args);
    idle.expect(idler, "idled");
    desk.ok("output HEADLESS-1 power off");
    app.moused();
    desk.touch("down 0 0.5 0.5");
    idle.expect(idler, "resumed");
    desk.ok("output HEADLESS-1 power on");
    // The screen is on, but the finger is still the one that woke it.
    desk.touch("motion 0 0.6 0.5");
    desk.touch("up 0");
    assert_eq!(app.touched(), NONE);
    assert_eq!(app.moused(), 0);

    let mut locker = Locker::lock(&desk);
    desk.ok("output HEADLESS-1 power off");
    desk.touch("down 0 0.5 0.5");
    desk.pen("in 0.5 0.5");
    desk.pen("down 0.5 0.5 0.5 0 0");
    desk.pen("up 0.5 0.5");
    desk.ok("output HEADLESS-1 power on");
    desk.touch("motion 0 0.6 0.5");
    desk.touch("up 0");
    locker.app.roundtrip();
    assert_eq!(locker.app.count(locker.touch, "down"), 0);
    assert_eq!(locker.app.count(locker.pointer, "button"), 0);
}

#[test]
fn touch_and_pen_are_activity() {
    let desk = Desk::start();
    let _app = desk.app("app");
    let mut idle = RawClient::connect(&desk.0.wayland_socket);
    let seat = idle.global("wl_seat");
    let notifier = idle.global("ext_idle_notifier_v1");
    let args = vec![A::U(50), A::O(seat)];
    let idler = idle.call(notifier, "get_idle_notification", args);
    for (n, act) in [
        "down 0 0.5 0.5",
        "motion 0 0.6 0.5",
        "up 0",
        "pen in 0.5 0.5",
    ]
    .iter()
    .enumerate()
    {
        assert!(idle.wait(|c| c.count(idler, "idled") == n + 1), "{act}");
        match act.strip_prefix("pen ") {
            Some(pen) => desk.pen(pen),
            None => desk.touch(act),
        }
        assert!(idle.wait(|c| c.count(idler, "resumed") == n + 1), "{act}");
    }
}

/// evdev's left Super key, the default `floating_modifier`.
const KEY_SUPER: u32 = 125;
const KEY_ESC: u32 = 1;

/// Super and a finger, or the tip of a pen, hold a tile as Super and the left button do.
#[test]
fn a_tile_held_by_a_finger_or_pen_is_given_back_by_a_lock_and_by_escape() {
    let desk = Desk::start();
    let mut apps = [desk.mouse_app("a"), desk.mouse_app("b")];
    let settle = |apps: &mut [App; 2]| {
        for app in apps {
            app.sync();
            let surface = app.w.surface;
            app.c.draw(surface, 500, 1000, 0xff33_66aa);
            app.sync();
        }
    };
    let places = || {
        fn find(n: &poise_ipc::IpcTreeNode, out: &mut Vec<(String, i32)>) {
            if n.nodes.is_empty() && matches!(n.name.as_deref(), Some("a" | "b")) {
                out.push((n.name.clone().unwrap_or_default(), n.rect.x));
            }
            n.nodes.iter().for_each(|n| find(n, out));
        }
        let mut out = Vec::new();
        find(&desk.0.get_tree(), &mut out);
        out.sort();
        out
    };
    let held = || {
        let dump: Value = serde_json::from_str(&desk.0.inspect("overview")).expect("json");
        // The held tile is drawn as a small copy.
        let small = |w: &Value| w["drawn"][3].as_f64().is_some_and(|h| h < 900.0);
        dump["windows"]
            .as_array()
            .expect("windows")
            .iter()
            .any(small)
    };
    settle(&mut apps);
    let rest = places();
    assert_eq!(rest, [("a".into(), 0), ("b".into(), 500)]);
    for pen in [false, true] {
        let act = |finger: &str, tip: &str| {
            if pen {
                desk.pen(tip)
            } else {
                desk.touch(finger)
            }
        };
        let grab = || {
            if pen {
                desk.pen("in 0.75 0.5");
            }
            desk.ok(&format!("poise_key {KEY_SUPER} 1"));
            act("down 0 0.75 0.5", "down 0.75 0.5 0.5 0 0");
            desk.ok(&format!("poise_key {KEY_SUPER} 0"));
            act("motion 0 0.3 0.5", "move 0.3 0.5");
            act("motion 0 0.2 0.5", "move 0.2 0.5");
            wait::wait_for("the tile to be held", held);
        };
        apps.iter_mut().for_each(|a| drop(a.buttons()));
        let buttons = apps.each_mut().map(|a| a.buttons().len());

        grab();
        let mut locker = Locker::lock(&desk);
        act("motion 0 0.4 0.5", "move 0.4 0.5");
        act("up 0", "up 0.4 0.5");
        locker.unlock();
        wait::wait_for("the tile to be back", || !held());
        settle(&mut apps);
        assert_eq!(places(), rest, "locked, pen: {pen}");

        grab();
        desk.ok(&format!("poise_key {KEY_ESC} 1"));
        desk.ok(&format!("poise_key {KEY_ESC} 0"));
        act("motion 0 0.4 0.5", "move 0.4 0.5");
        act("up 0", "up 0.4 0.5");
        wait::wait_for("the tile to be back", || !held());
        assert_eq!(places(), rest, "Escape, pen: {pen}");
        assert_eq!(
            apps.each_mut().map(|a| a.buttons().len()),
            buttons,
            "no app hears of it, pen: {pen}"
        );

        // Let go over the other half, it lands there; and back.
        grab();
        act("up 0", "up 0.2 0.5");
        wait::wait_for("the tile to land", || places() != rest);
        desk.ok("[app_id=\"b\"] move right");
        settle(&mut apps);
        assert_eq!(places(), rest);
    }
}

// Pens.

#[test]
fn a_pen_draws_with_pressure_and_tilt() {
    let desk = Desk::start();
    let (mut a, mut b) = desk.two_apps();
    let tablet = a.c.expect(a.tablets, "tablet_added").word(0);
    assert_eq!(a.c.expect(tablet, "name").text(0), "Pen");
    let id = a.c.expect(tablet, "id");
    assert_eq!((id.word(0), id.word(1)), (1, 3), "vendor and product");

    desk.pen("in 0.1 0.2");
    assert_eq!(a.penned(), ["in", "motion 100,200"]);
    let tool = a.c.expect(a.tablets, "tool_added").word(0);
    assert_eq!(a.c.expect(tool, "type").word(0), 0x140);
    assert_eq!(desk.focused(), "b");
    desk.pen("down 0.1 0.2 0.5 10 -20");
    assert_eq!(desk.focused(), "a", "the tip focuses the window");
    let seen = a.penned();
    for want in ["pressure 32768", "tilt 10,-20", "down"] {
        assert!(seen.iter().any(|e| e == want), "no {want} in {seen:?}");
    }
    desk.pen("press 0.1 0.2 331");
    desk.pen("release 0.1 0.2 331");
    // The stroke goes on over the other window.
    desk.pen("move 0.7 0.2 1 10 -20");
    desk.pen("up 0.7 0.2");
    let seen = a.penned();
    assert_eq!(
        seen.iter()
            .filter(|e| !e.starts_with("motion 100"))
            .collect::<Vec<_>>(),
        [
            "button 0x14b 1",
            "button 0x14b 0",
            "motion 700,200",
            "pressure 65535",
            "tilt 10,-20",
            "motion 700,200",
            // Wine and MyPaint draw on after `up` without this.
            "pressure 0",
            "up"
        ]
    );
    assert_eq!(b.penned(), NONE);
    desk.pen("move 0.7 0.3");
    assert_eq!(a.penned(), ["out"]);
    assert_eq!(b.penned(), ["in", "motion 200,300"]);
    desk.pen("out 0.7 0.3");
    assert_eq!(b.penned(), ["out"]);
    assert!(a.buttons().is_empty() && b.buttons().is_empty());
}

#[test]
fn the_eraser_is_a_tool_of_its_own() {
    let desk = Desk::start();
    let mut app = desk.app("app");
    desk.pen("in 0.5 0.5");
    desk.pen("out 0.5 0.5");
    desk.ok(&format!("poise_test_pen {PEN} eraser in 0.5 0.5"));
    app.sync();
    let types: Vec<u32> = app
        .c
        .events
        .iter()
        .filter(|e| e.interface == "zwp_tablet_tool_v2" && e.name == "type")
        .map(|e| e.word(0))
        .collect();
    assert_eq!(types, [0x140, 0x141]);
}

#[test]
fn an_app_without_pens_gets_a_mouse() {
    let desk = Desk::start();
    let mut app = desk.mouse_app("old");
    desk.pen("in 0.25 0.5");
    let motion = app.c.expect(app.pointer, "motion");
    assert_eq!((motion.word(1) >> 8, motion.word(2) >> 8), (250, 500));
    desk.pen("down 0.25 0.5 0.5 0 0");
    desk.pen("move 0.3 0.5 0.6 0 0");
    desk.pen("up 0.3 0.5");
    desk.pen("press 0.3 0.5 331");
    desk.pen("press 0.3 0.5 332");
    desk.pen("release 0.3 0.5 331");
    desk.pen("release 0.3 0.5 332");
    assert_eq!(
        app.buttons(),
        [(LEFT, 1), (LEFT, 0), (RIGHT, 1), (RIGHT, 0)]
    );
    // Away while the tip is down: the button does not stick.
    desk.pen("down 0.3 0.5 0.5 0 0");
    desk.pen("out 0.3 0.5");
    assert_eq!(app.buttons()[4..], [(LEFT, 1), (LEFT, 0)]);
}

#[test]
fn the_app_under_the_pen_sets_the_cursor() {
    let desk = Desk::start();
    let mut app = desk.app("app");
    desk.ok("poise_motion_abs 300 300");
    app.c.expect(app.pointer, "enter");
    desk.pen("in 0.5 0.5");
    app.sync();
    assert_eq!(app.c.count(app.pointer, "leave"), 1, "one of the two");
    assert_eq!(desk.input()["pointer"]["x"], 500.0);
    assert_eq!(desk.input()["cursor_hidden"], false);
    let tool = app.c.expect(app.tablets, "tool_added").word(0);
    let serial = app.c.expect(tool, "proximity_in").word(0);
    let none = vec![A::U(serial), A::O(0), A::I(0), A::I(0)];
    app.c.call(tool, "set_cursor", none);
    app.sync();
    assert_eq!(desk.input()["cursor_hidden"], true);
    desk.pen("out 0.5 0.5");
    assert_eq!(desk.input()["cursor_hidden"], false);
}

#[test]
fn an_unplugged_pen_lets_go_and_works_again() {
    let desk = Desk::start();
    let mut app = desk.app("app");
    desk.pen("in 0.5 0.5");
    desk.pen("down 0.5 0.5 0.5 0 0");
    app.penned();
    desk.ok(&format!("poise_test_screen_device remove pen {PEN}"));
    assert_eq!(app.penned(), ["pressure 0", "up", "out"]);
    desk.ok(&format!("poise_test_screen_device add pen {PEN}"));
    desk.pen("in 0.5 0.5");
    assert_eq!(app.penned(), ["in", "motion 500,500"]);
    assert_eq!(app.c.count(app.tablets, "tablet_added"), 1);
}

#[test]
fn a_pen_that_leaves_mid_stroke_presses_no_more() {
    let desk = Desk::start();
    let mut app = desk.app("app");
    desk.pen("in 0.5 0.5");
    desk.pen("down 0.5 0.5 0.5 0 0");
    app.penned();
    desk.pen("out 0.5 0.5");
    assert_eq!(app.penned(), ["pressure 0", "up", "out"]);
}

/// GTK takes `proximity_in` at once and `proximity_out` with its frame. With both in one frame the
/// menu under the pen would lose it again, and the tap with it.
#[test]
fn a_pen_leaves_a_window_before_it_enters_its_menu() {
    let desk = Desk::start();
    let mut app = desk.app("app");
    let menu = app.c.popup(app.w.xdg);
    desk.pen("in 0.5 0.5");
    app.penned();
    desk.pen("move 0.02 0.02");
    app.sync();
    let events = app.c.events.iter();
    let pen: Vec<_> = events
        .filter(|e| e.interface == "zwp_tablet_tool_v2" && e.name != "motion")
        .collect();
    let names: Vec<_> = pen.iter().map(|e| &*e.name).collect();
    // Before these: what the tool is, and the frame of the window.
    let names = &names[names.len() - 4..];
    assert_eq!(names, ["proximity_out", "frame", "proximity_in", "frame"]);
    assert_eq!(pen[pen.len() - 2].word(2), menu.surface);
}

#[test]
fn an_app_that_asks_late_for_pens_gets_the_one_that_is_over_it() {
    let desk = Desk::start();
    let mut app = desk.mouse_app("app");
    desk.pen("in 0.5 0.5");
    assert!(app.moused() > 0, "a mouse until then");
    let seat = app.c.global("wl_seat");
    let manager = app.c.global("zwp_tablet_manager_v2");
    app.c.call(manager, "get_tablet_seat", vec![A::O(seat)]);
    app.sync();
    desk.pen("move 0.5 0.4");
    assert_eq!(app.penned(), ["in", "motion 500,400"]);
}

#[test]
fn an_app_that_goes_away_mid_stroke_harms_nothing() {
    let desk = Desk::start();
    let mut stays = desk.app("stays");
    for _ in 0..2 {
        let app = desk.app("goes");
        desk.touch("down 0 0.7 0.5");
        desk.pen("in 0.7 0.5");
        desk.pen("down 0.7 0.5 0.5 0 0");
        drop(app);
        stays.sync();
        desk.touch("motion 0 0.6 0.5");
        desk.pen("move 0.6 0.5 0.5 0 0");
        desk.pen("up 0.6 0.5");
        desk.touch("up 0");
    }
    desk.touch("down 0 0.2 0.5");
    let seen = stays.touched();
    assert_eq!(seen[seen.len() - 2..], ["down 0 200,500", "frame"]);
}

// Who may do this.

#[test]
fn an_installed_poise_takes_no_test_input() {
    let comp = HeadlessCompositor::start_as_installed(1000, 1000);
    let mut app = App::open(RawClient::connect(&comp.wayland_socket), "app", true);
    for cmd in [
        format!("poise_test_screen_device add touch {FINGER}"),
        format!("poise_test_touch {FINGER} down 0 0.5 0.5"),
        format!("poise_test_screen_device add pen {PEN}"),
        format!("poise_test_pen {PEN} pen in 0.5 0.5"),
    ] {
        let reply = comp.run_command(&cmd);
        assert!(reply.contains("\"success\": false"), "{cmd}: {reply}");
    }
    assert_eq!(app.touched(), NONE);
    assert_eq!(app.penned(), NONE);
    let seat = app.c.global("wl_seat");
    assert_eq!(app.c.expect(seat, "capabilities").word(0) & 4, 0);
}

// A live switch.

fn hosted(desk: &HostedDesk, cmd: &str) {
    let reply = desk.command(cmd);
    assert!(reply.contains("\"success\": true"), "{cmd}: {reply}");
}

#[test]
fn a_live_switch_ends_strokes_and_the_next_ones_work() {
    let desk = HostedDesk::start();
    let devices = || {
        hosted(
            &desk,
            &format!("poise_test_screen_device add touch {FINGER}"),
        );
        hosted(&desk, &format!("poise_test_screen_device add pen {PEN}"));
    };
    devices();
    let mut app = App::open(RawClient::connect(&desk.wayland_socket), "app", true);
    for round in 0..3 {
        hosted(&desk, &format!("poise_test_touch {FINGER} down 0 0.5 0.5"));
        hosted(&desk, &format!("poise_test_touch {FINGER} frame"));
        hosted(&desk, &format!("poise_test_pen {PEN} pen in 0.25 0.5"));
        hosted(
            &desk,
            &format!("poise_test_pen {PEN} pen down 0.25 0.5 0.5 0 0"),
        );
        assert_eq!(app.touched(), ["down 0 640,360", "frame"], "round {round}");
        let seen = app.penned();
        assert!(seen.iter().any(|e| e == "down"), "round {round}: {seen:?}");
        desk.kill_and_wait();
        app.sync();
        assert_eq!(app.touched(), ["cancel"], "round {round}");
        assert_eq!(app.penned(), ["pressure 0", "up", "out"], "round {round}");
        // It ends again before the devices are back, and has saved its state meanwhile.
        desk.kill_and_wait();
        std::thread::sleep(std::time::Duration::from_millis(50));
        desk.kill_and_wait();
        app.sync();
        let lost = |e: &&Event| e.name == "capabilities" && e.word(0) & 4 == 0;
        assert_eq!(app.c.events.iter().filter(lost).count(), 0, "round {round}");
        devices();
    }
}

/// GTK 4 gives each pen device a surface for its cursor, with a `wp_fractional_scale_v1` that it
/// never destroys. After `zwp_tablet_v2.removed` a scale there makes it use freed memory.
#[test]
fn a_live_switch_sends_no_scale_for_the_cursor_of_a_removed_pen() {
    for destroyed in [false, true] {
        let desk = HostedDesk::start_with(&["--probation", "0"], &["--second-output"]);
        hosted(&desk, "output * scale 1.5");
        let devices = || {
            for device in [format!("touch {FINGER}"), format!("pen {PEN}")] {
                hosted(&desk, &format!("poise_test_screen_device add {device}"));
            }
        };
        devices();
        let mut app = App::open(RawClient::connect(&desk.wayland_socket), "app", true);
        let manager = app.c.global("wp_fractional_scale_manager_v1");
        let scale_of = |app: &mut App, surface| {
            app.c
                .call(manager, "get_fractional_scale", vec![A::O(surface)])
        };
        let window = app.w.surface;
        let window_scale = scale_of(&mut app, window);
        let cursor = app.c.surface();
        let cursor_scale = scale_of(&mut app, cursor);
        app.sync();
        assert_eq!(app.c.count(cursor_scale, "preferred_scale"), 0, "no role");
        for round in 0..3 {
            app.c.events.clear();
            desk.kill_and_wait();
            app.sync();
            if destroyed && round == 0 {
                app.c.call(cursor, "destroy", vec![]);
            }
            devices();
            hosted(&desk, "output * scale 1.25");
            app.sync();
            let seen = app.c.count(cursor_scale, "preferred_scale");
            assert_eq!(seen, 0, "destroyed {destroyed}, round {round}");
            assert!(app.c.count(window_scale, "preferred_scale") > 0);
            hosted(&desk, "output * scale 1.5");
            app.sync();
        }
    }
}

#[test]
fn a_mapping_that_fits_no_screen_is_logged_once() {
    let args = ["--map-input", "eDP-9"];
    let desk = HostedDesk::start_with(&["--probation", "0"], &args);
    hosted(
        &desk,
        &format!("poise_test_screen_device add touch {FINGER}"),
    );
    for _ in 0..3 {
        hosted(&desk, &format!("poise_test_touch {FINGER} down 0 0.5 0.5"));
        hosted(&desk, &format!("poise_test_touch {FINGER} up 0"));
    }
    // The log comes through a pipe; the next line in it ends the wait.
    hosted(&desk, "poise_test_screen_device add touch 5:5:Last");
    wait::wait_for("the log", || desk.log().contains("5:5:Last"));
    let log = desk.log();
    let lines: Vec<&str> = log
        .lines()
        .filter(|l| l.contains("input of this device is dropped"))
        .collect();
    assert_eq!(lines.len(), 1, "{lines:?}");
    for part in [FINGER, "eDP-9", "HEADLESS-1"] {
        assert!(lines[0].contains(part), "no {part}: {}", lines[0]);
    }
}

/// Poise saves its state at most every 16 ms, and apps hear of touch at once. One that died in
/// between left the next one without the touchscreen, and apps lost `wl_touch` for a moment, at
/// which GTK 4 can crash.
#[test]
fn a_touchscreen_that_was_just_added_outlives_poise() {
    for round in 0..5 {
        let desk = HostedDesk::start();
        let mut app = RawClient::connect(&desk.wayland_socket);
        let seat = app.global("wl_seat");
        app.roundtrip();
        // The kill comes a different time after the last save each round.
        std::thread::sleep(std::time::Duration::from_millis(17 + 3 * round));
        hosted(&desk, "nop");
        hosted(
            &desk,
            &format!("poise_test_screen_device add touch {FINGER}"),
        );
        // The command is answered before the state is saved and the app hears of touch. A Poise
        // that dies before that takes nothing away, so the kill comes right after it.
        let touch = |app: &RawClient| -> Vec<bool> {
            app.of(seat, "capabilities")
                .map(|e| e.word(0) & 4 != 0)
                .collect()
        };
        assert!(
            app.wait(|app| touch(app).contains(&true)),
            "round {round}: the app does not hear of touch"
        );
        let next = desk.kill();
        desk.wait_for(next);
        app.roundtrip();
        // The next Poise tells it once more.
        assert_eq!(touch(&app), [false, true, true], "round {round}");
    }
}
