//! Tier 3: the title bars of floating windows with real clients, for each thing an app can say
//! about its own bar: how the window goes from tile to floating, maximised and fullscreen and back,
//! and what the mouse does on the bar and on the edges.

use std::time::Duration;

use poise_config::{LookKind, PoiseConfig, XwaylandMode};
use poise_harness::{AppBar, HeadlessCompositor, RecordedPointerEvent, WaylandTestClient};
use serde_json::Value;
use wayland_protocols::xdg::decoration::zv1::client::zxdg_toplevel_decoration_v1::Mode;

const W: u32 = 1280;
const H: u32 = 720;
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;
/// evdev's left Super key, the default `floating_modifier`.
const KEY_SUPER: u32 = 125;
/// `xdg_toplevel.wm_capabilities`.
const CAN_MAXIMISE: u32 = 2;
const CAN_MINIMISE: u32 = 4;

struct Desk {
    comp: HeadlessCompositor,
    apps: Vec<WaylandTestClient>,
    titles: Vec<&'static str>,
}

impl Desk {
    fn new(look: LookKind, scale: u32) -> Self {
        let mut config = PoiseConfig {
            xwayland: XwaylandMode::Disable,
            ..PoiseConfig::default()
        };
        config.appearance.look = look;
        config.appearance.animate_layout = false;
        let comp = HeadlessCompositor::start_with_manual_clock(W * scale, H * scale, config);
        let desk = Self {
            comp,
            apps: Vec::new(),
            titles: Vec::new(),
        };
        if scale > 1 {
            desk.run(&format!("output HEADLESS-1 scale {scale}"));
        }
        desk.run("floating_snap off");
        desk
    }

    fn run(&self, line: &str) {
        let reply = self.comp.run_command(line);
        assert!(reply.contains("\"success\": true"), "{line}: {reply}");
    }

    /// Open an app that draws `own` pixels when it may choose.
    fn open(&mut self, name: &'static str, asks: AppBar, own: (i32, i32)) -> usize {
        let mut app = WaylandTestClient::connect(&self.comp.wayland_socket);
        app.open_toplevel_asking(name, name, asks);
        app.state.last_configure_size.get_or_insert(own);
        app.commit_solid_shm_buffer(0xFFEE_EEEE);
        self.apps.push(app);
        self.titles.push(name);
        self.settle();
        self.apps.len() - 1
    }

    /// Every app draws what it was asked for, and Poise takes it in.
    fn settle(&mut self) {
        for _ in 0..4 {
            for app in &mut self.apps {
                app.turn();
                if app.state.pending_configure_serial.is_some() || app.state.surface.is_some() {
                    app.commit_solid_shm_buffer(0xFFEE_EEEE);
                }
            }
            self.comp.tick_ms(16.0);
        }
    }

    fn json(&self, what: &str) -> Value {
        serde_json::from_str(&self.comp.inspect(what)).expect("json")
    }

    fn cursor(&self) -> Option<String> {
        let v = self.json("input");
        v["shell_cursor"].as_str().map(str::to_owned)
    }

    fn node(&self, app: usize) -> Value {
        fn find(node: &Value, app_id: &str) -> Option<Value> {
            if node["app_id"] == app_id {
                return Some(node.clone());
            }
            ["nodes", "floating_nodes"]
                .iter()
                .filter_map(|list| node[list].as_array())
                .flatten()
                .find_map(|n| find(n, app_id))
        }
        let tree = serde_json::to_value(self.comp.get_tree()).expect("tree");
        find(&tree, self.titles[app]).expect("the window is in the tree")
    }

    fn focused(&self, app: usize) -> bool {
        self.node(app)["focused"] == true
    }

    /// Whether Poise draws a title bar on it.
    fn has_bar(&self, app: usize) -> bool {
        self.node(app)["deco_rect"]["height"].as_i64().unwrap() > 0
    }

    /// The content of a window as drawn: `[x, y, w, h]`.
    fn drawn(&self, app: usize) -> [f64; 4] {
        let v = self.json("overview");
        let mut windows: Vec<_> = v["windows"].as_array().expect("windows").iter().collect();
        windows.sort_by_key(|w| w["id"].as_u64());
        [0, 1, 2, 3].map(|i| windows[app]["drawn"][i].as_f64().expect("a number"))
    }

    /// The size that the app was last asked for.
    fn asked(&self, app: usize) -> (i32, i32) {
        self.apps[app].state.last_configure_size.expect("a size")
    }

    /// A point on the bar, `from_right` of its end: 0 is the last button.
    fn on_bar(&self, app: usize, from_right: f64) -> (f64, f64) {
        let [x, y, w, _] = self.drawn(app);
        (x + w - 14.0 - from_right, y - 12.0)
    }

    fn title(&self, app: usize) -> (f64, f64) {
        let [x, y, ..] = self.drawn(app);
        (x + 60.0, y - 12.0)
    }

    fn to(&self, (x, y): (f64, f64)) {
        self.comp.run_command(&format!("poise_motion_abs {x} {y}"));
        self.comp.tick_ms(0.0);
    }

    fn button(&self, button: u32, pressed: bool) {
        let pressed = u8::from(pressed);
        self.comp
            .run_command(&format!("poise_button {button} {pressed}"));
        self.comp.tick_ms(0.0);
    }

    fn click(&self, button: u32) {
        self.button(button, true);
        self.button(button, false);
    }

    /// No double click with what comes next.
    fn wait(&self) {
        self.comp.tick_ms(600.0);
    }

    /// Super and a button at `from`, the pointer to `to`, and the button up.
    fn super_drag(&mut self, button: u32, from: (f64, f64), to: (f64, f64)) {
        self.to(from);
        self.comp.run_command(&format!("poise_key {KEY_SUPER} 1"));
        self.button(button, true);
        self.comp.run_command(&format!("poise_key {KEY_SUPER} 0"));
        self.to(((from.0 + to.0) / 2.0, (from.1 + to.1) / 2.0));
        self.to(to);
        self.button(button, false);
        self.settle();
    }

    fn close_asked(&mut self, app: usize) -> bool {
        self.apps[app].pump(Duration::from_millis(30));
        self.apps[app].state.close_requested
    }

    fn buttons(&self, app: usize) -> usize {
        let events = &self.apps[app].state.pointer_events;
        let button = |e: &&RecordedPointerEvent| matches!(e, RecordedPointerEvent::Button { .. });
        events.iter().filter(button).count()
    }
}

fn close(a: [f64; 4], b: [f64; 4]) -> bool {
    a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.6)
}

/// The table of docs/internals/LAYOUT_ENGINE.md, section 4.
#[test]
fn every_app_has_one_bar_at_most_and_its_size_back() {
    for asks in [
        AppBar::Server,
        AppBar::Client,
        AppBar::LeavesOpen,
        AppBar::NeverAsks,
    ] {
        let mut d = Desk::new(LookKind::Edge, 1);
        d.open("back", AppBar::Server, (400, 300));
        let app = d.open("app", asks, (400, 300));
        let of_poise = matches!(asks, AppBar::Server | AppBar::LeavesOpen);
        let own_bar = !of_poise;
        let answer = match asks {
            AppBar::NeverAsks => None,
            AppBar::Client => Some(Mode::ClientSide),
            _ => Some(Mode::ServerSide),
        };
        // What it is like in each place, and when it comes there again.
        let mut seen: Vec<(&str, (i32, i32), [f64; 4])> = Vec::new();
        for (place, line) in [
            ("tile", "nop"),
            ("floating", "floating enable, resize set 500 320"),
            ("maximised", "poise_maximize enable"),
            ("fullscreen", "fullscreen enable"),
            ("maximised", "fullscreen disable"),
            ("floating", "poise_maximize disable"),
            ("fullscreen", "fullscreen enable"),
            ("floating", "fullscreen disable"),
            ("tile", "floating disable"),
        ] {
            d.run("[app_id=\"^app$\"] focus");
            d.run(line);
            d.settle();
            let bar = d.has_bar(app);
            let wanted = of_poise && matches!(place, "floating" | "maximised");
            assert_eq!(bar, wanted, "{asks:?} {place}: the bar of Poise");
            assert!(!(own_bar && bar), "{asks:?} {place}: two bars");
            assert_eq!(
                d.apps[app].state.decoration_mode, answer,
                "{asks:?} {place}: the answer never changes"
            );
            assert_eq!(d.apps[app].state.maximized, place == "maximised");
            assert_eq!(d.apps[app].state.fullscreen, place == "fullscreen");
            let (asked, drawn) = (d.asked(app), d.drawn(app));
            assert!((drawn[2] - f64::from(asked.0)).abs() < 0.6);
            assert!((drawn[3] - f64::from(asked.1)).abs() < 0.6);
            match seen.iter().find(|(p, ..)| *p == place) {
                Some((_, size, rect)) => {
                    assert_eq!(asked, *size, "{asks:?} {place} again");
                    assert!(close(drawn, *rect), "{place}: {drawn:?}, was {rect:?}");
                }
                None => seen.push((place, asked, drawn)),
            }
            if bar {
                // The last button of the bar closes it; let go beside it, it does not.
                d.to(d.on_bar(app, 0.0));
                d.button(BTN_LEFT, true);
                d.to((600.0, 400.0));
                d.button(BTN_LEFT, false);
                assert!(!d.close_asked(app));
            }
        }
        d.run("[app_id=\"^app$\"] kill");
        assert!(d.close_asked(app), "{asks:?}: every window can be closed");
    }
}

#[test]
fn the_bar_moves_maximises_and_closes_its_window() {
    for scale in [1, 2] {
        let mut d = Desk::new(LookKind::Edge, scale);
        let tile = d.open("back", AppBar::Server, (400, 300));
        let app = d.open("app", AppBar::Server, (400, 300));
        d.run("floating enable, resize set 500 320, move absolute position 200 150");
        d.run("[app_id=\"^back$\"] focus");
        d.settle();
        assert!(d.focused(tile));

        // It focuses, and follows.
        let was = d.drawn(app);
        let (x, y) = d.title(app);
        d.to((x, y));
        d.button(BTN_LEFT, true);
        assert!(d.focused(app));
        d.to((x + 50.0, y + 20.0));
        d.to((x + 130.0, y + 70.0));
        let [nx, ny, w, h] = d.drawn(app);
        assert!(close(
            [nx, ny, w, h],
            [was[0] + 130.0, was[1] + 70.0, was[2], was[3]]
        ));
        d.button(BTN_LEFT, false);
        d.wait();
        let was = d.drawn(app);

        // Other buttons do nothing.
        d.click(BTN_MIDDLE);
        d.wait();
        d.click(BTN_RIGHT);
        d.click(BTN_LEFT);
        d.settle();
        assert!(close(d.drawn(app), was), "one click is no double click");
        d.wait();

        // Two clicks fill the work area, and two give the size back.
        for _ in 0..2 {
            d.to(d.title(app));
            d.click(BTN_LEFT);
            // A hand is not quite still.
            let (x, y) = d.title(app);
            d.to((x + 1.0, y));
            d.click(BTN_LEFT);
            d.settle();
            d.wait();
            let maximised = d.apps[app].state.maximized;
            assert_eq!(maximised, !close(d.drawn(app), was));
            if maximised {
                let [x, _, w, _] = d.drawn(app);
                assert!(x < 4.0 && w > f64::from(W) - 8.0, "{:?}", d.drawn(app));
                assert!(d.has_bar(app));
            }
        }
        assert!(close(d.drawn(app), was), "{:?}, was {was:?}", d.drawn(app));

        // So does the button, and a drag from there gives the size back under the pointer.
        d.to(d.on_bar(app, 32.0));
        d.click(BTN_LEFT);
        d.settle();
        assert!(d.apps[app].state.maximized);
        d.wait();
        d.to((640.0, 18.0));
        d.button(BTN_LEFT, true);
        d.to((641.0, 18.0));
        assert!((d.drawn(app)[2] - f64::from(W)).abs() < 8.0, "not yet");
        d.to((700.0, 218.0));
        d.settle();
        let now = d.drawn(app);
        assert!(!d.apps[app].state.maximized);
        assert!((now[2] - was[2]).abs() < 0.6 && (now[3] - was[3]).abs() < 0.6);
        assert!(now[0] < 700.0 && now[0] + now[2] > 700.0, "{now:?}");
        d.button(BTN_LEFT, false);
        d.settle();
        d.wait();

        d.to(d.on_bar(app, 0.0));
        d.click(BTN_LEFT);
        assert!(d.close_asked(app));
        assert!(!d.close_asked(tile));
        assert_eq!(d.buttons(app), 0, "the app hears nothing of its bar");
        assert_eq!(d.buttons(tile), 0);
    }
}

/// Whose frame is under the pointer has one answer, in both looks: that of the window on top, never
/// the tile below.
#[test]
fn nothing_falls_through_a_title_bar() {
    for look in [LookKind::Edge, LookKind::Retro] {
        let mut d = Desk::new(look, 1);
        let left = d.open("left", AppBar::Server, (400, 300));
        d.open("right", AppBar::Server, (400, 300));
        let app = d.open("app", AppBar::Server, (400, 300));
        d.run("floating enable, resize set 400 300, move absolute position 100 200");
        d.settle();
        assert!(d.has_bar(app), "{look:?}");

        // Focus that follows the mouse.
        d.to((40.0, 600.0));
        d.settle();
        assert!(d.focused(left), "{look:?}");
        d.to(d.title(app));
        d.settle();
        assert!(
            d.focused(app),
            "{look:?}: the bar is of the floating window"
        );

        // The modifier moves it by its bar, and resizes it.
        let was = d.drawn(app);
        let (x, y) = d.title(app);
        d.super_drag(BTN_LEFT, (x, y), (x + 80.0, y + 60.0));
        let now = d.drawn(app);
        let moved = [was[0] + 80.0, was[1] + 60.0, was[2], was[3]];
        assert!(close(now, moved), "{look:?}: {now:?}, wanted {moved:?}");
        let (x, y) = d.title(app);
        d.super_drag(BTN_RIGHT, (x, y), (x - 40.0, y - 30.0));
        let now = d.drawn(app);
        let grown = [
            moved[0] - 40.0,
            moved[1] - 30.0,
            moved[2] + 40.0,
            moved[3] + 30.0,
        ];
        assert!(close(now, grown), "{look:?}: {now:?}, wanted {grown:?}");

        // Over the edge between two tiles the press is the bar's.
        let [lx, _, lw, _] = d.drawn(left);
        let edge = lx + lw + 2.0;
        d.run(&format!(
            "[app_id=\"^app$\"] move absolute position {} 200",
            edge as i32 - 60
        ));
        d.settle();
        let (_, y) = d.title(app);
        d.to((edge, y));
        assert_ne!(d.cursor().as_deref(), Some("ColResize"), "{look:?}");
        let was = d.drawn(app);
        d.button(BTN_LEFT, true);
        d.to((edge + 30.0, y + 30.0));
        d.to((edge + 60.0, y + 50.0));
        d.button(BTN_LEFT, false);
        d.settle();
        let now = d.drawn(app);
        assert!((now[0] - was[0] - 60.0).abs() < 0.6, "{look:?}: {now:?}");
        assert!((d.drawn(left)[2] - lw).abs() < 0.6, "the edge stays");
    }
}

/// An app with no bar at all is still moved, resized and closed.
#[test]
fn a_window_without_a_bar_has_edges_and_the_modifier() {
    let mut d = Desk::new(LookKind::Edge, 1);
    d.open("back", AppBar::Server, (400, 300));
    let app = d.open("app", AppBar::NeverAsks, (400, 300));
    d.run("floating enable, resize set 400 300, move absolute position 300 200");
    d.settle();
    let [x, y, w, h] = d.drawn(app);

    for (at, by, shape) in [
        ((x + w + 5.0, y + 150.0), (40.0, 0.0), "ResizeE"),
        ((x + 200.0, y + h + 5.0), (0.0, 30.0), "ResizeS"),
    ] {
        d.to(at);
        assert_eq!(d.cursor().as_deref(), Some(shape));
        d.button(BTN_LEFT, true);
        d.to((at.0 + by.0 / 2.0, at.1 + by.1 / 2.0));
        d.to((at.0 + by.0, at.1 + by.1));
        d.button(BTN_LEFT, false);
        d.settle();
    }
    let now = d.drawn(app);
    assert!(close(now, [x, y, w + 40.0, h + 30.0]), "{now:?}");
    d.to((x - 4.0, y - 4.0));
    assert_eq!(d.cursor().as_deref(), Some("ResizeNw"));
    // Inside, the app has the pointer again.
    d.to((x + 100.0, y + 100.0));
    assert_eq!(d.cursor(), None);
    assert!(!d.json("input")["pointer_focus_surface_id"].is_null());

    d.super_drag(BTN_LEFT, (x + 50.0, y + 50.0), (x + 90.0, y + 80.0));
    let now = d.drawn(app);
    assert!(
        close(now, [x + 40.0, y + 30.0, w + 40.0, h + 30.0]),
        "{now:?}"
    );
}

#[test]
fn a_floating_desktop_opens_apps_in_their_own_size() {
    let mut d = Desk::new(LookKind::Edge, 1);
    d.run("poise_engine floating");
    let a = d.open("a", AppBar::Server, (420, 260));
    let b = d.open("b", AppBar::Client, (360, 240));
    for (app, w, h) in [(a, 420.0, 260.0), (b, 360.0, 240.0)] {
        let [x, y, dw, dh] = d.drawn(app);
        assert_eq!((dw, dh), (w, h), "its own size");
        assert!(x > 0.0 && y > 0.0 && x + dw < f64::from(W) && y + dh < f64::from(H));
        let can = &d.apps[app].state.wm_capabilities;
        assert!(can.contains(&CAN_MAXIMISE), "{can:?}");
        assert!(!can.contains(&CAN_MINIMISE), "{can:?}");
    }
    assert!(!close(d.drawn(a), d.drawn(b)));

    // The buttons of an app's own bar work.
    let was = d.drawn(b);
    d.apps[b].state.toplevel.as_ref().unwrap().set_maximized();
    d.settle();
    d.settle();
    assert!(d.apps[b].state.maximized);
    assert!(d.asked(b).0 > W as i32 - 8);
    d.apps[b].state.toplevel.as_ref().unwrap().unset_maximized();
    d.settle();
    d.settle();
    assert!(!d.apps[b].state.maximized);
    assert!(close(d.drawn(b), was));

    // Away and back, and through the overview, all is as it was.
    let (wa, wb) = (d.drawn(a), d.drawn(b));
    d.run("workspace 2");
    d.settle();
    d.run("workspace 1");
    d.settle();
    d.run("poise_overview");
    d.settle();
    d.run("poise_overview");
    d.settle();
    assert!(close(d.drawn(a), wa) && close(d.drawn(b), wb));
    assert!(d.has_bar(a) && !d.has_bar(b));
}
