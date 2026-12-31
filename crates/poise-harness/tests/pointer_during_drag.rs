//! While Poise moves or resizes a window the pointer is Poise's: the app hears that it left, as in
//! sway, and gets it back after.

use poise_harness::HeadlessCompositor;
use poise_harness::common::run;
use poise_harness::raw_client::{A, RawClient, Window};

/// `xdg_toplevel.resize_edge.bottom_right`
const BOTTOM_RIGHT: u32 = 10;

struct App {
    c: RawClient,
    w: Window,
    pointer: u32,
}

impl App {
    /// An app with the pointer over it.
    fn new(comp: &HeadlessCompositor) -> Self {
        let mut c = RawClient::connect(&comp.wayland_socket);
        let seat = c.global("wl_seat");
        let pointer = c.call(seat, "get_pointer", vec![]);
        let w = c.window("app");
        run(comp, "poise_motion_abs 640 360");
        c.expect(pointer, "enter");
        Self { c, w, pointer }
    }

    fn floats(&mut self, comp: &HeadlessCompositor) {
        run(
            comp,
            "floating enable; resize set 600 400; move position center",
        );
        self.c.roundtrip();
    }

    fn heard(&self) -> [usize; 4] {
        ["enter", "leave", "button", "motion"].map(|name| self.c.count(self.pointer, name))
    }

    /// The button goes down in the app, and the app asks for `request`.
    fn asks(&mut self, comp: &HeadlessCompositor, request: &str) {
        run(comp, "poise_button 272 1");
        let press = self.c.expect(self.pointer, "button").word(0);
        let seat = self.c.global("wl_seat");
        let mut args = vec![A::O(seat), A::U(press)];
        if request == "resize" {
            args.push(A::U(BOTTOM_RIGHT));
        }
        self.c.call(self.w.role, request, args);
        self.c.roundtrip();
    }

    /// The pointer left, and what it does now is not the app's.
    fn has_no_pointer(&mut self, comp: &HeadlessCompositor) {
        self.c.expect(self.pointer, "leave");
        let before = self.heard();
        for x in [650, 660, 670] {
            run(comp, &format!("poise_motion_abs {x} 370"));
        }
        self.c.roundtrip();
        assert_eq!(self.heard(), before, "it hears of a pointer that left");
    }

    /// The pointer is back without a mouse that moves, and a click is a whole one.
    fn has_it_again(&mut self, comp: &HeadlessCompositor) {
        let [enters, leaves, buttons, _] = self.heard();
        run(comp, "poise_button 272 0");
        let pointer = self.pointer;
        let back = self.c.wait(|c| c.count(pointer, "enter") > enters);
        assert!(back, "no enter after the drag");
        self.c.roundtrip();
        let now = self.heard();
        assert_eq!(now[..3], [enters + 1, leaves, buttons], "enter alone");
        run(comp, "poise_button 272 1");
        run(comp, "poise_button 272 0");
        assert!(self.c.wait(|c| c.count(pointer, "button") == buttons + 2));
        assert_eq!(self.heard()[..2], [enters + 1, leaves]);
    }
}

#[test]
fn an_app_that_asks_to_be_dragged_loses_the_pointer_meanwhile() {
    for request in ["move", "resize"] {
        let comp = HeadlessCompositor::start(1280, 720);
        let mut app = App::new(&comp);
        app.floats(&comp);
        app.asks(&comp, request);
        app.has_no_pointer(&comp);
        app.has_it_again(&comp);
    }
}

/// Poise moves only a floating window for its app. A tile keeps the pointer, and the button.
#[test]
fn an_app_that_is_not_dragged_keeps_the_pointer() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut app = App::new(&comp);
    let [enters, ..] = app.heard();
    app.asks(&comp, "move");
    run(&comp, "poise_motion_abs 650 370");
    run(&comp, "poise_button 272 0");
    app.c.roundtrip();
    assert_eq!(app.heard()[..3], [enters, 0, 2]);
}

/// The same when the user takes the window with a key held.
#[test]
fn an_app_that_the_user_drags_loses_the_pointer_meanwhile() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut app = App::new(&comp);
    app.floats(&comp);
    run(&comp, "poise_key 125 1");
    run(&comp, "poise_button 272 1");
    run(&comp, "poise_key 125 0");
    app.has_no_pointer(&comp);
    app.has_it_again(&comp);
}
