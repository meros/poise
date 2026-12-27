//! Tier 3: the edges between tiles under the mouse, with real clients: the edge is under the
//! pointer in every frame, no client hears of the pointer or the button on it, and what holds the
//! pointer already keeps it.

use poise_config::{PoiseConfig, XwaylandMode};
use poise_harness::HeadlessCompositor;
use poise_harness::input_client::InputTestClient;
use serde_json::Value;

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const KEY_ESC: u32 = 1;
const KEY_SUPER: u32 = 125;

struct Desk {
    comp: HeadlessCompositor,
    apps: Vec<InputTestClient>,
}

impl Desk {
    /// Two tiles beside each other. Animations are on, as in a session: a spring would show.
    fn new() -> Self {
        let config = PoiseConfig {
            xwayland: XwaylandMode::Disable,
            ..PoiseConfig::default()
        };
        let mut desk = Self {
            comp: HeadlessCompositor::start_with_manual_clock(1280, 720, config),
            apps: Vec::new(),
        };
        for i in 0..2 {
            let mut app = InputTestClient::connect(&desk.comp.wayland_socket);
            app.open_toplevel(&format!("w{i}"));
            app.bind_pointer();
            app.bind_keyboard();
            desk.apps.push(app);
            desk.settle();
        }
        desk
    }

    fn settle(&mut self) {
        for _ in 0..80 {
            for app in &mut self.apps {
                app.roundtrip();
            }
            self.comp.tick_ms(16.0);
        }
    }

    fn to(&self, x: f64, y: f64) {
        self.comp.run_command(&format!("poise_motion_abs {x} {y}"));
        self.comp.tick_ms(0.0);
    }

    fn button(&self, button: u32, pressed: bool) {
        let pressed = u8::from(pressed);
        self.comp
            .run_command(&format!("poise_button {button} {pressed}"));
        self.comp.tick_ms(0.0);
    }

    fn key(&self, key: u32, pressed: bool) {
        let pressed = u8::from(pressed);
        self.comp.run_command(&format!("poise_key {key} {pressed}"));
    }

    fn json(&self, what: &str) -> Value {
        serde_json::from_str(&self.comp.inspect(what)).expect("json")
    }

    fn cursor(&self) -> Option<String> {
        let v = self.json("input");
        v["shell_cursor"].as_str().map(str::to_owned)
    }

    fn has_pointer(&self) -> bool {
        !self.json("input")["pointer_focus_surface_id"].is_null()
    }

    /// Each window's content as drawn now, in the order they opened: `[x, y, w, h]`.
    fn drawn(&self) -> Vec<[f64; 4]> {
        let v = self.json("overview");
        let mut windows: Vec<_> = v["windows"].as_array().expect("windows").iter().collect();
        windows.sort_by_key(|w| w["id"].as_u64());
        let rect = |w: &Value| [0, 1, 2, 3].map(|i| w["drawn"][i].as_f64().expect("a number"));
        windows.into_iter().map(rect).collect()
    }

    /// The middle between the two windows as drawn.
    fn edge(&self) -> f64 {
        let d = self.drawn();
        (d[0][0] + d[0][2] + d[1][0]) / 2.0
    }

    fn buttons(&mut self) -> usize {
        let count = |app: &mut InputTestClient| {
            app.roundtrip();
            app.state.buttons.len()
        };
        self.apps.iter_mut().map(count).sum()
    }
}

#[test]
fn the_edge_is_under_the_pointer_in_every_frame_and_clients_hear_nothing() {
    let mut d = Desk::new();
    let start = d.edge();
    d.to(300.0, 300.0);
    assert_eq!(d.cursor(), None);
    assert!(d.has_pointer());

    d.to(start + 1.0, 300.0);
    assert_eq!(d.cursor().as_deref(), Some("ColResize"));
    assert!(!d.has_pointer(), "the window beside it has not");
    d.button(BTN_LEFT, true);
    for i in 0..60 {
        let x = start + 1.0 + f64::from(i) * 3.7 * if i % 20 < 10 { 1.0 } else { 0.6 };
        d.to(x, 300.0 + f64::from(i));
        let off = d.edge() - x;
        assert!((off + 1.0).abs() < 1.1, "step {i}: {off} from the pointer");
        d.comp.tick_ms(8.0);
        assert!((d.edge() - x - off).abs() < 0.01, "nothing moves by itself");
    }
    let held = d.drawn();
    d.button(BTN_LEFT, false);
    d.settle();
    for (now, then) in d.drawn().iter().zip(&held) {
        let close = now.iter().zip(then).all(|(a, b)| (a - b).abs() < 0.6);
        assert!(close, "it stays where it was let go: {now:?}, was {then:?}");
    }
    assert_eq!(d.buttons(), 0);
    // Each client was asked for the size that it has now.
    for (app, now) in d.apps.iter().zip(d.drawn()) {
        let (w, _) = app.state.configure_size.expect("a size");
        assert!((f64::from(w) - now[2]).abs() < 1.1, "{w}, drawn {now:?}");
    }

    d.to(200.0, 300.0);
    assert_eq!(d.cursor(), None);
    assert!(d.has_pointer(), "the window has the pointer again");
    d.comp.run_command("poise_undo");
    d.settle();
    assert!((d.edge() - start).abs() < 0.6, "one step to undo");
}

#[test]
fn escape_gives_the_edge_back_and_a_second_click_evens_out() {
    let mut d = Desk::new();
    let start = d.edge();
    d.to(start, 300.0);
    d.button(BTN_LEFT, true);
    d.to(start + 200.0, 300.0);
    d.key(KEY_ESC, true);
    d.key(KEY_ESC, false);
    d.button(BTN_LEFT, false);
    d.settle();
    assert!((d.edge() - start).abs() < 0.6);
    assert_eq!(d.buttons(), 0);
    assert_eq!(d.cursor(), None);

    d.to(start, 300.0);
    d.button(BTN_LEFT, true);
    d.to(start + 200.0, 300.0);
    d.button(BTN_LEFT, false);
    d.settle();
    let x = d.edge();
    assert!((x - start - 200.0).abs() < 1.1);
    d.to(x, 300.0);
    for _ in 0..2 {
        d.button(BTN_LEFT, true);
        d.button(BTN_LEFT, false);
    }
    d.settle();
    assert!((d.edge() - start).abs() < 0.6, "{}", d.edge());
    assert_eq!(d.buttons(), 0);
}

#[test]
fn super_and_the_right_button_move_the_nearest_edge_from_inside_a_tile() {
    let mut d = Desk::new();
    let start = d.edge();
    d.to(900.0, 400.0);
    d.key(KEY_SUPER, true);
    d.button(BTN_RIGHT, true);
    d.key(KEY_SUPER, false);
    d.to(820.0, 380.0);
    assert!((d.edge() - start + 80.0).abs() < 1.1, "{}", d.edge());
    d.button(BTN_RIGHT, false);
    d.settle();
    assert!((d.edge() - start + 80.0).abs() < 1.1, "{}", d.edge());
    assert_eq!(d.buttons(), 0);
    assert!(d.has_pointer());
}

/// A swipe and the overview take the screen from under an edge in the hand: it stays where it is,
/// as one step to undo, and the button does nothing more.
#[test]
fn an_edge_held_while_the_workspaces_move_stays_and_can_be_undone() {
    let swipe = ["poise_gesture_begin swipe 4", "poise_gesture_update -40 0"];
    for take in [&["poise_overview open"][..], &swipe[..]] {
        let mut d = Desk::new();
        let start = d.edge();
        d.to(start, 300.0);
        d.button(BTN_LEFT, true);
        d.to(start + 150.0, 300.0);
        for command in take {
            d.comp.run_command(command);
        }
        d.to(start + 300.0, 300.0);
        d.button(BTN_LEFT, false);
        d.comp.run_command("poise_gesture_end cancel");
        d.comp.run_command("poise_overview close");
        d.settle();
        let off = d.edge() - start;
        assert!((off - 150.0).abs() < 1.1, "{take:?}: it moved by {off}");
        d.comp.run_command("poise_undo");
        d.settle();
        assert!((d.edge() - start).abs() < 0.6, "{take:?}: undone");
        assert_eq!(d.buttons(), 0, "{take:?}");
    }
}

#[test]
fn a_button_that_a_client_holds_and_a_window_above_keep_the_pointer() {
    let mut d = Desk::new();
    let start = d.edge();
    // Text is selected, over the edge and beyond.
    d.to(300.0, 300.0);
    d.button(BTN_LEFT, true);
    d.to(start, 300.0);
    assert_eq!(d.cursor(), None);
    d.button(BTN_LEFT, false);
    assert_eq!(d.buttons(), 2);

    // A floating window lies over the edge.
    let mut app = InputTestClient::connect(&d.comp.wayland_socket);
    app.open_toplevel("above");
    d.apps.push(app);
    d.settle();
    d.comp
        .run_command("floating enable, resize set 400 300, move position center");
    d.settle();
    let start = 640.0;
    d.to(start, 360.0);
    assert_eq!(d.cursor(), None);
    // Beside it the edge is there.
    d.to(start, 40.0);
    assert_eq!(d.cursor().as_deref(), Some("ColResize"));
    // Fullscreen over it: it goes without a motion.
    d.comp.run_command("fullscreen enable");
    d.settle();
    assert_eq!(d.cursor(), None);
}
