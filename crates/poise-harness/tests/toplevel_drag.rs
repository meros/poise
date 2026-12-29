//! Tier 3: a tab that is dragged out of a browser (`xdg_toplevel_drag_v1`) is a window that follows
//! the pointer, takes no place before it lands, and goes back into a row of tabs. Whatever ends the
//! drag early leaves nothing stuck.

use poise_config::{PoiseConfig, XwaylandMode};
use poise_harness::HeadlessCompositor;
use poise_harness::raw_client::{A, RawClient, Window};
use serde_json::Value;

const KEY_ESC: u32 = 1;
const KEY_A: u32 = 30;
const TAB: (i32, i32) = (400, 300);
/// The point of a tab that the pointer has it by.
const HELD: (i32, i32) = (80, 20);

/// A browser in miniature: a window with a row of tabs, that answers every size it is asked for.
struct Browser {
    app: RawClient,
    windows: Vec<(Window, (i32, i32))>,
    pointer: u32,
    keyboard: u32,
    device: u32,
}

/// One drag of a tab.
#[derive(Clone, Copy)]
struct Drag {
    source: u32,
    drag: u32,
}

impl Browser {
    fn new(comp: &HeadlessCompositor) -> Self {
        let mut app = RawClient::connect(&comp.wayland_socket);
        let seat = app.global("wl_seat");
        let pointer = app.call(seat, "get_pointer", vec![]);
        let keyboard = app.call(seat, "get_keyboard", vec![]);
        let manager = app.global("wl_data_device_manager");
        let device = app.call(manager, "get_data_device", vec![A::O(seat)]);
        Self {
            app,
            windows: Vec::new(),
            pointer,
            keyboard,
            device,
        }
    }

    /// A toplevel that did not commit yet.
    fn toplevel(&mut self, title: &str) -> Window {
        let shell = self.app.global("xdg_wm_base");
        let surface = self.app.surface();
        let xdg = (self.app).call(shell, "get_xdg_surface", vec![A::O(surface)]);
        let role = self.app.call(xdg, "get_toplevel", vec![]);
        self.app.call(role, "set_title", vec![A::S(title)]);
        self.app.call(role, "set_app_id", vec![A::S(title)]);
        Window { surface, xdg, role }
    }

    /// The size that `w` was asked for last, or its own.
    fn asked(&self, w: Window) -> (i32, i32) {
        let last = self.app.of(w.role, "configure").last();
        let size = last.map_or((0, 0), |e| (e.word(0) as i32, e.word(1) as i32));
        if size.0 > 0 && size.1 > 0 { size } else { TAB }
    }

    fn map(&mut self, w: Window) {
        self.app.events.retain(|e| e.object != w.xdg);
        self.app.call(w.surface, "commit", vec![]);
        self.app.expect(w.xdg, "configure");
        let size = self.asked(w);
        self.app.draw(w.surface, size.0, size.1, 0xff33_66aa);
        self.app.roundtrip();
        self.windows.push((w, size));
    }

    fn open(&mut self, title: &str) -> Window {
        let w = self.toplevel(title);
        self.map(w);
        w
    }

    fn close(&mut self, w: Window) {
        self.windows.retain(|(other, _)| other.surface != w.surface);
        self.app.close_window(w);
        self.app.roundtrip();
    }

    /// It draws again in the sizes it was asked for.
    fn answer(&mut self) {
        self.app.roundtrip();
        for i in 0..self.windows.len() {
            let (w, size) = self.windows[i];
            let asked = self.asked(w);
            if asked != size {
                self.app.draw(w.surface, asked.0, asked.1, 0xff33_66aa);
                self.windows[i].1 = asked;
            }
        }
        self.app.roundtrip();
    }

    fn tab_source(&mut self) -> Drag {
        let manager = self.app.global("wl_data_device_manager");
        let source = self.app.call(manager, "create_data_source", vec![]);
        self.app.call(source, "offer", vec![A::S("x-test/tab")]);
        let moves = 2;
        self.app.call(source, "set_actions", vec![A::U(moves)]);
        let manager = self.app.global("xdg_toplevel_drag_manager_v1");
        let drag = (self.app).call(manager, "get_xdg_toplevel_drag", vec![A::O(source)]);
        Drag { source, drag }
    }

    fn attach(&mut self, d: Drag, w: Window) {
        let args = vec![A::O(w.role), A::I(HELD.0), A::I(HELD.1)];
        self.app.call(d.drag, "attach", args);
    }

    fn start(&mut self, d: Drag, origin: Window) {
        let serial = self.app.expect(self.pointer, "button").word(0);
        let args = vec![A::O(d.source), A::O(origin.surface), A::O(0), A::U(serial)];
        self.app.call(self.device, "start_drag", args);
        self.app.roundtrip();
    }

    /// A tab leaves its window: it is a new one in the hand.
    fn drag_out(&mut self, d: Drag) -> Window {
        let tab = self.toplevel("tab");
        self.attach(d, tab);
        self.map(tab);
        tab
    }

    /// The last offer, taken as a row of tabs takes it.
    fn accept(&mut self) -> u32 {
        let enter = self.app.expect(self.device, "enter");
        let (serial, offer) = (enter.word(0), enter.word(4));
        self.app
            .call(offer, "accept", vec![A::U(serial), A::S("x-test/tab")]);
        self.app.call(offer, "set_actions", vec![A::U(2), A::U(2)]);
        self.app.roundtrip();
        offer
    }

    /// The surface that the drag is over.
    fn over(&self) -> Option<u32> {
        let mut events = self.app.events.iter().filter(|e| e.object == self.device);
        let last = events.rfind(|e| e.name == "enter" || e.name == "leave")?;
        (last.name == "enter").then(|| last.word(1))
    }

    fn heard(&self, source: u32) -> Vec<&str> {
        let all = self.app.events.iter().filter(|e| e.object == source);
        let ends = all.filter(|e| !["target", "action", "send"].contains(&&*e.name));
        ends.map(|e| &*e.name).collect()
    }
}

struct Desk {
    comp: HeadlessCompositor,
    browser: Browser,
    window: Window,
}

impl Desk {
    /// A window of an editor to the left, the browser to the right of it.
    fn new() -> Self {
        Self::with("")
    }

    fn with(commands: &str) -> Self {
        let config = PoiseConfig {
            xwayland: XwaylandMode::Disable,
            ..PoiseConfig::default()
        };
        let comp = HeadlessCompositor::start_with_manual_clock(1280, 720, config);
        let mut browser = Browser::new(&comp);
        browser.open("editor");
        let window = browser.open("browser");
        let mut desk = Self {
            comp,
            browser,
            window,
        };
        if !commands.is_empty() {
            desk.run(commands);
        }
        desk.settle();
        desk
    }

    fn run(&self, command: &str) {
        let reply = self.comp.run_command(command);
        assert!(reply.contains("\"success\": true"), "{command}: {reply}");
    }

    fn settle(&mut self) {
        for _ in 0..80 {
            self.browser.answer();
            self.comp.tick_ms(16.0);
        }
    }

    /// The pointer goes to `at`, and one frame shows it.
    fn to(&mut self, at: (f64, f64)) {
        self.run(&format!("poise_motion_abs {} {}", at.0, at.1));
        self.comp.tick_ms(0.0);
        self.browser.app.roundtrip();
    }

    fn button(&mut self, pressed: bool) {
        self.run(&format!("poise_button 272 {}", u8::from(pressed)));
        self.browser.app.roundtrip();
    }

    fn key(&mut self, key: u32) {
        self.run(&format!("poise_key {key} 1"));
        self.run(&format!("poise_key {key} 0"));
        self.browser.app.roundtrip();
    }

    fn windows(&self) -> Vec<Value> {
        let v: Value = serde_json::from_str(&self.comp.inspect("overview")).expect("json");
        let mut windows = v["windows"].as_array().expect("windows").clone();
        windows.sort_by_key(|w| w["id"].as_u64());
        windows
    }

    /// Each window as drawn, in the order they opened.
    fn drawn(&self) -> Vec<[f64; 4]> {
        let rect = |w: &Value| [0, 1, 2, 3].map(|i| w["drawn"][i].as_f64().expect("a number"));
        self.windows().iter().map(rect).collect()
    }

    /// The window with the focus, the titles of all, and which of them float.
    fn tree(&self) -> (Option<String>, Vec<String>, Vec<String>) {
        let (mut focused, mut tiled, mut floating) = (None, Vec::new(), Vec::new());
        let mut left = vec![(self.comp.get_tree(), false)];
        while let Some((node, floats)) = left.pop() {
            left.extend(node.nodes.into_iter().rev().map(|n| (n, floats)));
            left.extend(node.floating_nodes.into_iter().map(|n| (n, true)));
            if let (Some(_), Some(name)) = (node.app_id, node.name) {
                if node.focused {
                    focused = Some(name.clone());
                }
                if floats { &mut floating } else { &mut tiled }.push(name);
            }
        }
        (focused, tiled, floating)
    }

    fn tiled(&self) -> Vec<String> {
        let (_, tiled, floating) = self.tree();
        assert_eq!(floating, [""; 0]);
        tiled
    }

    fn middle_of_browser(&self) -> (f64, f64) {
        let [x, y, w, h] = self.drawn()[1];
        (x + w / 2.0, y + h / 2.0)
    }

    /// The button goes down on the browser's tabs, and the app drags from there.
    fn start(&mut self) -> Drag {
        let at = self.middle_of_browser();
        self.to(at);
        self.button(true);
        let d = self.browser.tab_source();
        self.browser.start(d, self.window);
        d
    }

    fn drag_out(&mut self) -> (Drag, Window) {
        let d = self.start();
        let tab = self.browser.drag_out(d);
        self.comp.tick_ms(0.0);
        (d, tab)
    }

    /// Nothing holds the pointer: a click and a key reach the window under it.
    fn assert_free(&mut self) {
        self.settle();
        let at = self.middle_of_browser();
        self.to((at.0, at.1));
        self.to((at.0 + 3.0, at.1));
        let clicks = self.browser.app.count(self.browser.pointer, "button");
        self.button(true);
        self.button(false);
        let now = self.browser.app.count(self.browser.pointer, "button");
        assert_eq!(now, clicks + 2, "a click goes to the app");
        let keys = self.browser.app.count(self.browser.keyboard, "key");
        self.key(KEY_A);
        let now = self.browser.app.count(self.browser.keyboard, "key");
        assert_eq!(now, keys + 2, "a key goes to the app");
        let still = self.drawn();
        self.to((at.0 + 60.0, at.1 + 60.0));
        assert_close(&self.drawn(), &still);
    }
}

fn assert_close(a: &[[f64; 4]], b: &[[f64; 4]]) {
    let mut both = a.iter().flatten().zip(b.iter().flatten());
    let close = a.len() == b.len() && both.all(|(a, b)| (a - b).abs() < 0.1);
    assert!(close, "{a:?}, not {b:?}");
}

/// The pointer has the tab by the point that its app said, in this very frame.
fn assert_in_hand(drawn: [f64; 4], (w, h): (i32, i32), at: (f64, f64)) {
    let [x, y, dw, dh] = drawn;
    let (sx, sy) = (dw / f64::from(w), dh / f64::from(h));
    let held = (x + f64::from(HELD.0) * sx, y + f64::from(HELD.1) * sy);
    let off = (held.0 - at.0).hypot(held.1 - at.1);
    // The frame of the look is around the content that the app counts from.
    assert!(off < 6.0, "{off} from the pointer at {at:?}: {drawn:?}");
}

#[test]
fn a_tab_goes_out_follows_the_pointer_and_goes_back_in() {
    let mut d = Desk::new();
    let rest = d.drawn();
    let focus = d.tree().0;
    let (drag, tab) = d.drag_out();
    assert_eq!(d.browser.asked(tab), TAB, "it has the size it wants");
    let from = d.middle_of_browser();
    for i in 1..=40 {
        let t = f64::from(i) / 40.0;
        let at = (from.0 - 700.0 * t, from.1 + 120.0 * t);
        d.to(at);
        let now = d.drawn();
        assert_in_hand(now[2], TAB, at);
        assert_close(&now[..2], &rest);
        assert_ne!(d.browser.over(), Some(tab.surface), "it is no target");
        d.comp.tick_ms(8.0);
    }
    assert_eq!(d.tree().0, focus, "nobody gets the focus before the drop");
    assert_eq!(d.browser.over(), Some(d.browser.windows[0].0.surface));
    // Its own window heard that the pointer went out of it, not only that it is gone.
    let drags = d.browser.app.events.iter();
    let drags: Vec<_> = drags.filter(|e| e.object == d.browser.device).collect();
    let left = drags.iter().rposition(|e| e.name == "leave").expect("left");
    assert_eq!(drags[left - 1].name, "motion");
    assert!((drags[left - 1].word(1) as i32) < 0, "out to the left");

    // Over the row of tabs again it is a tab: its window goes, and the drag goes on.
    d.to(from);
    assert_eq!(d.browser.over(), Some(d.window.surface));
    let offer = d.browser.accept();
    d.browser.close(tab);
    d.comp.tick_ms(0.0);
    d.to((from.0 + 4.0, from.1));
    assert_eq!(d.browser.heard(drag.source), [""; 0]);
    d.button(false);
    assert_eq!(d.browser.heard(drag.source), ["dnd_drop_performed"]);
    assert_eq!(d.browser.app.count(d.browser.device, "drop"), 1);
    d.browser.app.call(offer, "finish", vec![]);
    d.browser.app.roundtrip();
    let heard = d.browser.heard(drag.source);
    assert_eq!(heard, ["dnd_drop_performed", "dnd_finished"]);
    d.browser.app.call(drag.drag, "destroy", vec![]);
    d.settle();
    assert_eq!(d.tiled(), ["editor", "browser"]);
    assert_close(&d.drawn(), &rest);
    d.assert_free();
}

#[test]
fn let_go_over_the_desktop_it_lands_as_a_tile_does() {
    let mut d = Desk::new();
    let (drag, _) = d.drag_out();
    let [x, y, w, h] = d.drawn()[0];
    // Near the left edge of the editor.
    d.to((x + w * 0.12, y + h / 2.0));
    d.button(false);
    // The app can tell this from a drag that was given up.
    let heard = d.browser.heard(drag.source);
    assert_eq!(heard, ["dnd_drop_performed", "cancelled"]);
    d.settle();
    assert_eq!(d.tiled(), ["tab", "editor", "browser"]);
    assert_eq!(d.tree().0.as_deref(), Some("tab"));
    d.assert_free();
}

#[test]
fn it_can_go_out_again_and_again_in_one_drag() {
    let mut d = Desk::new();
    let (drag, tab) = d.drag_out();
    let at = d.middle_of_browser();
    // Unmapped it is detached: when it maps again it is a window like others.
    d.browser
        .app
        .call(tab.surface, "attach", vec![A::O(0), A::I(0), A::I(0)]);
    d.browser.app.call(tab.surface, "commit", vec![]);
    d.browser.app.roundtrip();
    d.browser.windows.pop();
    assert_eq!(d.tiled(), ["editor", "browser"]);
    d.browser.map(tab);
    d.settle();
    assert_eq!(d.tiled(), ["editor", "browser", "tab"]);
    let rest = d.drawn();
    d.to((at.0 - 90.0, at.1));
    assert_close(&d.drawn(), &rest);
    d.browser.close(tab);
    d.settle();
    // And another one in the same drag is carried.
    let again = d.browser.drag_out(drag);
    assert_eq!(d.browser.asked(again), TAB);
    d.to((300.0, 300.0));
    assert_in_hand(d.drawn()[2], TAB, (300.0, 300.0));
    d.button(false);
    d.settle();
    assert_eq!(d.tiled().len(), 3);
    d.assert_free();
}

/// A window with one tab: the whole window goes along.
#[test]
fn a_window_that_is_there_already_is_carried_from_its_place() {
    let mut d = Desk::new();
    let at = d.middle_of_browser();
    d.to(at);
    d.button(true);
    let drag = d.browser.tab_source();
    d.browser.attach(drag, d.window);
    d.browser.start(drag, d.window);
    let [x, y, w, h] = d.drawn()[0];
    d.to((x + w * 0.12, y + h / 2.0));
    assert_eq!(d.tiled(), ["editor", "browser"], "its place stays empty");
    assert_eq!(d.browser.over(), Some(d.browser.windows[0].0.surface));
    d.button(false);
    d.settle();
    assert_eq!(d.tiled(), ["browser", "editor"]);
    d.assert_free();
}

#[test]
fn escape_gives_it_up() {
    let mut d = Desk::new();
    let rest = d.drawn();
    let (drag, tab) = d.drag_out();
    d.to((200.0, 200.0));
    let keys = d.browser.app.count(d.browser.keyboard, "key");
    d.key(KEY_ESC);
    assert_eq!(d.browser.heard(drag.source), ["cancelled"]);
    let now = d.browser.app.count(d.browser.keyboard, "key");
    assert_eq!(now, keys, "the key was for the drag");
    // It is a tile now, until its app closes it.
    assert_eq!(d.tiled().len(), 3);
    d.to((600.0, 300.0));
    d.browser.app.call(drag.drag, "destroy", vec![]);
    d.browser.close(tab);
    d.settle();
    assert_close(&d.drawn(), &rest);
    d.button(false);
    d.assert_free();
}

#[test]
fn an_app_that_goes_leaves_nothing_behind() {
    // Its source goes, and then all of it.
    let mut d = Desk::new();
    let (drag, _) = d.drag_out();
    d.to((200.0, 200.0));
    d.browser.app.call(drag.source, "destroy", vec![]);
    d.browser.app.roundtrip();
    assert_eq!(d.tiled().len(), 3);
    d.button(false);
    d.assert_free();

    let mut d = Desk::new();
    d.drag_out();
    d.to((200.0, 200.0));
    d.browser = Browser::new(&d.comp);
    poise_harness::wait::wait_for("the windows gone", || d.windows().is_empty());
    d.browser.open("editor");
    d.window = d.browser.open("browser");
    d.settle();
    assert_eq!(d.tiled(), ["editor", "browser"]);
    d.button(false);
    d.assert_free();
}

#[test]
fn a_lock_gives_it_up() {
    let mut d = Desk::new();
    let (drag, _) = d.drag_out();
    d.to((200.0, 200.0));
    let mut locker = RawClient::connect(&d.comp.wayland_socket);
    let manager = locker.global("ext_session_lock_manager_v1");
    let lock = locker.call(manager, "lock", vec![]);
    let (surface, output) = (locker.surface(), locker.global("wl_output"));
    let args = vec![A::O(surface), A::O(output)];
    let role = locker.call(lock, "get_lock_surface", args);
    locker.expect(role, "configure");
    locker.draw(surface, 1280, 720, 0xff10_1014);
    let locked = |c: &RawClient| c.count(lock, "locked") > 0;
    assert!(locker.wait(|c| {
        d.comp.tick_ms(16.0);
        locked(c)
    }));
    d.browser.app.roundtrip();
    assert_eq!(d.browser.heard(drag.source), ["cancelled"]);
    d.button(false);
    locker.call(lock, "unlock_and_destroy", vec![]);
    locker.roundtrip();
    d.settle();
    assert_eq!(d.tiled().len(), 3);
    d.assert_free();
}

#[test]
fn a_floating_window_moves_as_itself_and_stays_where_it_is_let_go() {
    let mut d = Desk::with("for_window [app_id=\"^tab$\"] floating enable");
    let (drag, _) = d.drag_out();
    for at in [(500.0, 300.0), (520.0, 330.0), (700.0, 250.0)] {
        d.to(at);
        let now = d.drawn()[2];
        assert_in_hand(now, TAB, at);
        assert!((now[2] - f64::from(TAB.0)).abs() < 1.0, "at full size");
        assert_ne!(d.browser.over(), None);
    }
    let held = d.drawn();
    d.button(false);
    d.settle();
    assert_close(&d.drawn(), &held);
    let (focused, tiled, floating) = d.tree();
    assert_eq!((focused.as_deref(), tiled.len()), (Some("tab"), 2));
    assert_eq!(floating, ["tab"]);
    let heard = d.browser.heard(drag.source);
    assert_eq!(heard, ["dnd_drop_performed", "cancelled"]);
}

#[test]
fn it_lands_on_another_workspace_and_on_another_screen() {
    let mut d = Desk::new();
    d.drag_out();
    d.to((400.0, 300.0));
    d.run("workspace 2");
    d.settle();
    d.to((410.0, 300.0));
    d.button(false);
    d.settle();
    let on = |d: &Desk, name: &str| {
        let all = d.comp.get_workspaces();
        let ws = all.into_iter().find(|w| w.name == name).expect("workspace");
        (ws.output, ws.focused)
    };
    assert!(on(&d, "2").1);
    assert_eq!(d.tree().0.as_deref(), Some("tab"));

    let mut d = Desk::new();
    d.run("poise_add_virtual_output TEST-2 1280 720");
    d.run("output HEADLESS-1 pos 0 0");
    d.run("output TEST-2 pos 1280 0");
    d.settle();
    d.drag_out();
    for x in [900.0, 1270.0, 1290.0, 1900.0] {
        d.to((x, 300.0));
        assert_in_hand(d.drawn()[2], TAB, (x, 300.0));
    }
    d.button(false);
    d.settle();
    assert!(d.drawn()[2][0] >= 1280.0, "{:?}", d.drawn());
    assert_eq!(d.tiled().len(), 3);
}

#[test]
fn reduced_motion_changes_nothing_in_the_hand() {
    let mut d = Desk::with("poise_reduced_motion on");
    d.drag_out();
    for at in [(300.0, 300.0), (301.0, 300.0), (900.0, 500.0)] {
        d.to(at);
        assert_in_hand(d.drawn()[2], TAB, at);
    }
    d.button(false);
    d.browser.answer();
    d.comp.tick_ms(0.0);
    d.browser.answer();
    d.comp.tick_ms(0.0);
    let landed = d.drawn();
    d.settle();
    assert_close(&landed, &d.drawn());
}

/// What the protocol calls an error, and what it does not.
#[test]
fn a_wrong_use_is_told() {
    type Wrong = fn(&mut Desk);
    let cases: [(&str, Wrong); 5] = [
        ("xdg_toplevel_drag_v1 error 0", |d| {
            let (drag, _) = d.drag_out();
            let (window, b) = (d.window, &mut d.browser);
            b.attach(drag, window);
        }),
        ("xdg_toplevel_drag_v1 error 1", |d| {
            let (drag, _) = d.drag_out();
            d.browser.app.call(drag.drag, "destroy", vec![]);
        }),
        ("xdg_toplevel_drag_manager_v1 error 0", |d| {
            let drag = d.browser.tab_source();
            let manager = d.browser.app.global("xdg_toplevel_drag_manager_v1");
            let args = vec![A::O(drag.source)];
            d.browser.app.call(manager, "get_xdg_toplevel_drag", args);
        }),
        ("xdg_toplevel_drag_manager_v1 error 0", |d| {
            let drag = d.browser.tab_source();
            let args = vec![A::O(drag.source), A::U(1)];
            d.browser.app.call(d.browser.device, "set_selection", args);
        }),
        ("xdg_toplevel_drag_manager_v1 error 0", |d| {
            let manager = d.browser.app.global("wl_data_device_manager");
            let source = d.browser.app.call(manager, "create_data_source", vec![]);
            let args = vec![A::O(source), A::U(1)];
            d.browser.app.call(d.browser.device, "set_selection", args);
            let manager = d.browser.app.global("xdg_toplevel_drag_manager_v1");
            (d.browser.app).call(manager, "get_xdg_toplevel_drag", vec![A::O(source)]);
        }),
    ];
    for (error, wrong) in cases {
        let mut d = Desk::new();
        wrong(&mut d);
        assert!(!d.browser.app.try_roundtrip(), "{error}");
        let told = d.browser.app.error.clone().unwrap_or_default();
        assert!(told.starts_with(error), "{told}, not {error}");
    }
    // A toplevel that did not map can make way for another, and a drag that never began ends well.
    let mut d = Desk::new();
    let drag = d.start();
    let never = d.browser.toplevel("never");
    d.browser.attach(drag, never);
    let tab = d.browser.drag_out(drag);
    d.to((300.0, 300.0));
    assert_in_hand(d.drawn()[2], TAB, (300.0, 300.0));
    d.button(false);
    d.browser.app.call(drag.drag, "destroy", vec![]);
    d.browser.close(tab);
    let unused = d.browser.tab_source();
    d.browser.app.call(unused.drag, "destroy", vec![]);
    // Without a button down no drag begins, and its app hears that.
    let late = d.browser.tab_source();
    let args = vec![A::O(late.source), A::O(d.window.surface), A::O(0), A::U(1)];
    d.browser.app.call(d.browser.device, "start_drag", args);
    d.browser.app.expect(late.source, "cancelled");
    d.assert_free();
}
