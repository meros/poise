//! A menu that asked for it (`xdg_positioner.set_reactive`) is placed anew when what it has to fit
//! in changes, as when its window moves, and its app is told.

use poise_harness::HeadlessCompositor;
use poise_harness::common::run;
use poise_harness::raw_client::{A, RawClient, Window};

const SLIDE: u32 = 1 | 2;
const FLIP: u32 = 4 | 8;
const RESIZE: u32 = 16 | 32;

struct App {
    c: RawClient,
    pointer: u32,
    w: Window,
}

type Place = (i32, i32, i32, i32);

/// On a screen of 1280 x 720.
fn desk() -> HeadlessCompositor {
    HeadlessCompositor::start(1280, 720)
}

impl App {
    /// A floating window of 300 x 200.
    fn open(comp: &HeadlessCompositor) -> Self {
        let mut c = RawClient::connect(&comp.wayland_socket);
        let seat = c.global("wl_seat");
        let pointer = c.call(seat, "get_pointer", vec![]);
        let w = c.window("app");
        run(comp, "floating enable, resize set 300 px 200 px");
        c.roundtrip();
        c.draw(w.surface, 300, 200, 0xff20_40c0);
        c.roundtrip();
        let app = Self { c, pointer, w };
        app.move_to(comp, 100, 100);
        app
    }

    fn move_to(&self, comp: &HeadlessCompositor, x: i32, y: i32) {
        run(comp, &format!("move absolute position {x} px {y} px"));
    }

    fn positioner(&mut self, adjust: u32, reactive: bool) -> u32 {
        let c = &mut self.c;
        let shell = c.global("xdg_wm_base");
        let positioner = c.call(shell, "create_positioner", vec![]);
        c.call(positioner, "set_size", vec![A::I(200), A::I(150)]);
        let rect = vec![A::I(10), A::I(10), A::I(50), A::I(20)];
        c.call(positioner, "set_anchor_rect", rect);
        // At its lower left corner, to the lower right.
        c.call(positioner, "set_anchor", vec![A::U(6)]);
        c.call(positioner, "set_gravity", vec![A::U(8)]);
        let adjust = vec![A::U(adjust)];
        c.call(positioner, "set_constraint_adjustment", adjust);
        if reactive {
            c.call(positioner, "set_reactive", vec![]);
        }
        positioner
    }

    fn menu(&mut self, parent: Window, adjust: u32, reactive: bool) -> Window {
        let positioner = self.positioner(adjust, reactive);
        let c = &mut self.c;
        let shell = c.global("xdg_wm_base");
        let surface = c.surface();
        let xdg = c.call(shell, "get_xdg_surface", vec![A::O(surface)]);
        let args = vec![A::O(parent.xdg), A::O(positioner)];
        let role = c.call(xdg, "get_popup", args);
        c.call(surface, "commit", vec![]);
        c.expect(role, "configure");
        c.draw(surface, 200, 150, 0xff00_ff00);
        c.roundtrip();
        let menu = Window { surface, xdg, role };
        assert_eq!(self.told(menu, 1), [(10, 30, 200, 150)]);
        menu
    }

    /// The `n` places that the app was told of, and any that comes soon after them.
    fn told(&mut self, menu: Window, n: usize) -> Vec<Place> {
        let all = move |c: &RawClient| c.count(menu.xdg, "configure") >= n;
        assert!(self.c.wait(all), "the app is told of fewer than {n}");
        self.c.idle(std::time::Duration::from_millis(80));
        let places = self.c.of(menu.role, "configure");
        let places: Vec<Place> = places
            .map(|e| (e.int(0), e.int(1), e.int(2), e.int(3)))
            .collect();
        assert_eq!(self.c.count(menu.xdg, "configure"), places.len());
        places
    }

    /// The surface under the pointer there, and where on it.
    fn under(&mut self, comp: &HeadlessCompositor, x: i32, y: i32) -> (u32, f64, f64) {
        run(comp, "poise_click 1270 10");
        self.c.roundtrip();
        self.c.events.retain(|e| e.object != self.pointer);
        run(comp, &format!("poise_click {x} {y}"));
        let enter = self.c.expect(self.pointer, "enter");
        (enter.word(1), enter.fixed(2), enter.fixed(3))
    }
}

#[test]
fn a_menu_stays_on_the_screen_when_its_window_moves() {
    let comp = desk();
    let mut app = App::open(&comp);
    let menu = app.menu(app.w, SLIDE, true);
    // It still fits: nothing to tell.
    app.move_to(&comp, 600, 300);
    assert_eq!(app.told(menu, 1).len(), 1);
    // 100 px too far to the right, and 60 px too far down.
    app.move_to(&comp, 1170, 600);
    assert_eq!(app.told(menu, 2)[1..], [(-90, -30, 200, 150)]);
    let hit = app.under(&comp, 1100, 580);
    assert_eq!(hit, (menu.surface, 20.0, 10.0));
    // Back where there is room.
    app.move_to(&comp, 100, 100);
    assert_eq!(app.told(menu, 3)[2..], [(10, 30, 200, 150)]);
    assert_eq!(app.c.count(menu.role, "repositioned"), 0);
}

#[test]
fn a_menu_is_flipped_or_made_smaller_as_it_asked() {
    let comp = desk();
    let mut app = App::open(&comp);
    let flips = app.menu(app.w, FLIP, true);
    let shrinks = app.menu(app.w, RESIZE, true);
    app.move_to(&comp, 200, 600);
    assert_eq!(app.told(flips, 2)[1..], [(10, -140, 200, 150)]);
    assert_eq!(app.told(shrinks, 2)[1..], [(10, 30, 200, 90)]);
}

#[test]
fn a_menu_that_did_not_ask_keeps_its_place() {
    let comp = desk();
    let mut app = App::open(&comp);
    let menu = app.menu(app.w, SLIDE, false);
    app.move_to(&comp, 1170, 600);
    assert_eq!(app.told(menu, 1).len(), 1);
}

#[test]
fn a_menu_in_a_menu_follows_it() {
    let comp = desk();
    let mut app = App::open(&comp);
    let first = app.menu(app.w, SLIDE, true);
    let second = app.menu(first, SLIDE, true);
    app.move_to(&comp, 1000, 600);
    // The first one is 60 px higher, at 570: the second would end at 750.
    assert_eq!(app.told(first, 2)[1..], [(10, -30, 200, 150)]);
    assert_eq!(app.told(second, 2)[1..], [(10, 0, 200, 150)]);
}

/// The top left corner of the window is on no screen then.
#[test]
fn a_menu_stays_on_the_screen_of_its_window() {
    let comp = desk();
    run(&comp, "poise_add_virtual_output DP-1 1920 1080");
    run(&comp, "output HEADLESS-1 pos 0 0");
    run(&comp, "output DP-1 pos 1280 0");
    run(&comp, "focus output DP-1");
    let mut app = App::open(&comp);
    app.move_to(&comp, 1500, 100);
    let menu = app.menu(app.w, SLIDE, true);
    run(&comp, "move absolute position 2400 px -60 px");
    assert_eq!(app.told(menu, 2)[1..], [(10, 60, 200, 150)]);
}

/// What is only drawn elsewhere for a while has not moved, and what nobody sees is not told.
#[test]
fn the_overview_and_a_hidden_workspace_move_no_menu() {
    let comp = desk();
    let mut app = App::open(&comp);
    let menu = app.menu(app.w, SLIDE, true);
    app.move_to(&comp, 1170, 600);
    assert_eq!(app.told(menu, 2).len(), 2);
    for command in [
        "poise_overview open",
        "poise_overview close",
        "workspace 2",
        "workspace 1",
    ] {
        run(&comp, command);
        app.c.idle(std::time::Duration::from_millis(300));
        assert_eq!(app.told(menu, 2).len(), 2, "{command}");
    }
}

#[test]
fn a_new_place_that_the_app_asks_for_is_told_once() {
    let comp = desk();
    let mut app = App::open(&comp);
    let menu = app.menu(app.w, SLIDE, true);
    let positioner = app.positioner(SLIDE, true);
    app.c.call(positioner, "set_offset", vec![A::I(5), A::I(5)]);
    let args = vec![A::O(positioner), A::U(7)];
    app.c.call(menu.role, "reposition", args);
    assert_eq!(app.told(menu, 2)[1..], [(15, 35, 200, 150)]);
    assert_eq!(app.c.count(menu.role, "repositioned"), 1);
}
