//! An app that changes the size of its window by itself: a floating window follows, a tile and a
//! size that the user chose do not.

use poise_config::PoiseConfig;
use poise_harness::HeadlessCompositor;
use poise_harness::common::run;
use poise_harness::raw_client::{A, RawClient, Window};
use poise_ipc::IpcTreeNode;

const COLOUR: u32 = 0xff20_40c0;

type Place = (i32, i32, i32, i32);

struct App {
    c: RawClient,
    w: Window,
    pointer: u32,
    title: &'static str,
}

fn find<'a>(node: &'a IpcTreeNode, title: &str) -> Option<&'a IpcTreeNode> {
    if node.name.as_deref() == Some(title) {
        return Some(node);
    }
    let mut inside = node.nodes.iter().chain(&node.floating_nodes);
    inside.find_map(|n| find(n, title))
}

fn desk() -> HeadlessCompositor {
    HeadlessCompositor::start(1280, 720)
}

impl App {
    fn connect(comp: &HeadlessCompositor) -> Self {
        let mut c = RawClient::connect(&comp.wayland_socket);
        let seat = c.global("wl_seat");
        let pointer = c.call(seat, "get_pointer", vec![]);
        let w = c.window("app");
        Self {
            c,
            w,
            pointer,
            title: "app",
        }
    }

    /// A floating window with a content of 300 x 200 at (100, 100).
    fn floating(comp: &HeadlessCompositor) -> Self {
        let mut app = Self::connect(comp);
        run(
            comp,
            "floating enable, border none, resize set 300 px 200 px",
        );
        run(comp, "move absolute position 100 px 100 px");
        app.c.roundtrip();
        app.draw(300, 200);
        assert_eq!(app.place(comp), (100, 100, 300, 200));
        app
    }

    fn draw(&mut self, w: i32, h: i32) {
        self.c.draw(self.w.surface, w, h, COLOUR);
        self.c.roundtrip();
    }

    /// The size says enough about what is new.
    fn draw_without_damage(&mut self, w: i32, h: i32) {
        let buffer = self.c.buffer_of(w, h, &vec![COLOUR; (w * h) as usize]);
        let args = vec![A::O(buffer), A::I(0), A::I(0)];
        self.c.call(self.w.surface, "attach", args);
        self.c.call(self.w.surface, "commit", vec![]);
        self.c.roundtrip();
    }

    /// Where Poise says the window is, once it has drawn what it knows.
    fn place(&mut self, comp: &HeadlessCompositor) -> Place {
        self.c.idle(std::time::Duration::from_millis(60));
        let r = find(&comp.get_tree(), self.title).expect("the window").rect;
        self.c.roundtrip();
        (r.x, r.y, r.width, r.height)
    }

    /// Every size that the app was asked for since `forget`.
    fn asked(&self) -> Vec<(i32, i32)> {
        let all = self.c.of(self.w.role, "configure");
        all.map(|e| (e.int(0), e.int(1))).collect()
    }

    fn forget(&mut self) {
        let role = self.w.role;
        self.c.roundtrip();
        self.c.events.retain(|e| e.object != role);
    }

    fn clicked(&mut self, comp: &HeadlessCompositor, x: i32, y: i32) -> bool {
        self.c.roundtrip();
        let before = self.c.count(self.pointer, "button");
        run(comp, &format!("poise_click {x} {y}"));
        self.c.roundtrip();
        self.c.count(self.pointer, "button") > before
    }
}

#[test]
fn a_floating_window_follows_its_app() {
    let comp = desk();
    let mut app = App::floating(&comp);
    app.forget();
    for (w, h) in [(420, 330), (150, 90), (300, 200)] {
        app.draw(w, h);
        let place = (100, 100, w, h);
        assert_eq!(app.place(&comp), place, "its corner stays");
        assert!(app.clicked(&comp, 100 + w - 5, 100 + h - 5));
        assert!(!app.clicked(&comp, 100 + w + 5, 100 + h + 5));
        // Told once what it has now: nothing asks it for the old size again.
        assert_eq!(app.asked().last(), Some(&(w, h)));
        assert!(
            app.asked().iter().all(|s| *s == (w, h)),
            "{:?}",
            app.asked()
        );
        app.forget();
    }
}

/// As with an animation: the app does not wait for an answer.
#[test]
fn a_window_that_grows_step_by_step_ends_as_large_as_its_app_draws_it() {
    let comp = desk();
    let mut app = App::floating(&comp);
    app.forget();
    for step in 1..=20 {
        app.c
            .draw(app.w.surface, 300 + step * 7, 200 + step * 3, COLOUR);
    }
    assert_eq!(app.place(&comp), (100, 100, 440, 260));
    assert_eq!(app.asked().last(), Some(&(440, 260)));
    // And that is the end of it.
    app.forget();
    assert_eq!(app.place(&comp), (100, 100, 440, 260));
    assert_eq!(app.asked(), []);
}

/// It answers what it was asked for before it heard of its newest size.
#[test]
fn a_late_answer_does_not_make_the_size_go_back_and_forth() {
    let comp = desk();
    let mut app = App::floating(&comp);
    app.c.polite = false;
    app.draw(400, 300);
    app.draw(500, 350);
    app.c.roundtrip();
    let serials: Vec<u32> = (app.c.of(app.w.xdg, "configure"))
        .map(|e| e.word(0))
        .collect();
    let [.., first, second] = serials[..] else {
        panic!("two sizes were confirmed: {serials:?}");
    };
    app.c.call(app.w.xdg, "ack_configure", vec![A::U(first)]);
    app.draw(400, 300);
    assert_eq!(app.place(&comp), (100, 100, 500, 350));
    app.c.call(app.w.xdg, "ack_configure", vec![A::U(second)]);
    app.draw(500, 350);
    app.c.polite = true;
    app.forget();
    assert_eq!(app.place(&comp), (100, 100, 500, 350));
    assert_eq!(app.asked(), []);
}

#[test]
fn a_tile_keeps_its_place() {
    let comp = desk();
    let mut app = App::connect(&comp);
    run(&comp, "border none");
    let tile = app.place(&comp);
    let (w, h) = (tile.2, tile.3);
    app.draw(w, h);
    app.forget();
    app.draw(w - 300, h - 200);
    app.draw(w + 100, h + 100);
    assert_eq!(app.place(&comp), tile);
    assert_eq!(app.asked(), []);
}

/// A terminal takes whole letters only.
#[test]
fn an_answer_in_another_size_does_not_change_the_size_that_the_user_chose() {
    let comp = desk();
    let mut app = App::floating(&comp);
    run(&comp, "resize set 500 px 400 px");
    app.c.roundtrip();
    app.draw(496, 390);
    assert_eq!(app.place(&comp).2, 500);
    assert_eq!(app.place(&comp).3, 400);
}

/// Sizes that it was asked for on the way, drawn late.
#[test]
fn an_app_that_is_behind_does_not_set_the_users_size_back() {
    let comp = desk();
    let mut app = App::floating(&comp);
    for w in [340, 380, 420] {
        run(&comp, &format!("resize set {w} px 200 px"));
    }
    run(&comp, "move absolute position 100 px 100 px");
    app.c.roundtrip();
    for w in [340, 380] {
        app.draw(w, 200);
        assert_eq!(app.place(&comp), (100, 100, 420, 200));
    }
    app.draw(420, 200);
    assert_eq!(app.place(&comp), (100, 100, 420, 200));
    // From then on it is the app's to change.
    app.draw(420, 320);
    assert_eq!(app.place(&comp), (100, 100, 420, 320));
}

#[test]
fn a_size_in_the_config_wins_over_the_one_that_the_app_opens_with() {
    let rule = "for_window [title=app] floating enable, border none, resize set 500 px 400 px\n";
    let config = PoiseConfig::from_sway_config(rule);
    let comp = HeadlessCompositor::start_with_config(1280, 720, config);
    let mut app = App::connect(&comp);
    app.draw(320, 240);
    let place = app.place(&comp);
    assert_eq!((place.2, place.3), (500, 400));
}

#[test]
fn a_fullscreen_window_stays_so_and_goes_back_to_the_users_size() {
    let comp = desk();
    let mut app = App::floating(&comp);
    run(&comp, "fullscreen enable");
    app.c.roundtrip();
    app.draw(1280, 720);
    app.draw(800, 600);
    assert_eq!(app.place(&comp), (0, 0, 1280, 720));
    run(&comp, "fullscreen disable");
    app.c.roundtrip();
    app.draw(300, 200);
    assert_eq!(app.place(&comp), (100, 100, 300, 200));
}

/// A dialog of a window at (100, 100), as large as its app draws it, in the middle of the screen.
fn dialog(comp: &HeadlessCompositor) -> App {
    let mut app = App::floating(comp);
    let parent = app.w;
    let shell = app.c.global("xdg_wm_base");
    let surface = app.c.surface();
    let xdg = app.c.call(shell, "get_xdg_surface", vec![A::O(surface)]);
    let role = app.c.call(xdg, "get_toplevel", vec![]);
    app.c.call(role, "set_title", vec![A::S("dialog")]);
    app.c.call(role, "set_parent", vec![A::O(parent.role)]);
    app.c.call(surface, "commit", vec![]);
    app.c.expect(xdg, "configure");
    app.w = Window { surface, xdg, role };
    app.title = "dialog";
    app.draw(320, 160);
    run(comp, "border none");
    app
}

fn middle(place: Place) -> (i32, i32) {
    (place.0 + place.2 / 2, place.1 + place.3 / 2)
}

#[test]
fn a_dialog_stays_in_the_middle_until_it_is_moved() {
    let comp = desk();
    let mut app = dialog(&comp);
    let at = app.place(&comp);
    assert_eq!((at.2, at.3), (320, 160));
    // "Details".
    app.draw(320, 400);
    let larger = app.place(&comp);
    assert_eq!((larger.2, larger.3), (320, 400));
    assert_eq!(middle(larger), middle(at));
    app.draw(320, 160);
    assert_eq!(app.place(&comp), at);
    run(&comp, "move absolute position 200 px 150 px");
    app.draw(320, 400);
    assert_eq!(app.place(&comp), (200, 150, 320, 400));
}

/// A pointer that does not move enters and leaves the window as it grows and shrinks; also when the
/// app is slow to hear what it was told (`polite`).
fn still_pointer(at: (i32, i32), polite: bool) {
    // Without a motion that would make Poise draw once more.
    let still = "animation_duration_ms 0\nsettle_hold_ms 0\ncorner_radius 0\n";
    let config = PoiseConfig::from_sway_config(still);
    let comp = HeadlessCompositor::start_with_config(1280, 720, config);
    run(&comp, "poise_engine floating");
    let mut app = App::floating(&comp);
    app.c.polite = polite;
    run(&comp, &format!("poise_motion_abs {} {}", at.0, at.1));
    app.c.roundtrip();
    // Nothing else happens: only the app can make Poise draw.
    let pointer = app.pointer;
    let on_it = |c: &RawClient| c.count(pointer, "enter") > c.count(pointer, "leave");
    assert!(!on_it(&app.c));
    app.draw_without_damage(420, 330);
    assert!(app.c.wait(on_it), "it grew under the pointer");
    let enter = app.c.of(pointer, "enter").last().expect("it entered");
    assert_eq!(
        (enter.fixed(2), enter.fixed(3)),
        (f64::from(at.0 - 100), f64::from(at.1 - 100))
    );
    app.draw_without_damage(150, 90);
    assert!(app.c.wait(|c| !on_it(c)), "it shrank away from it");
}

#[test]
fn a_still_pointer_is_on_the_window_that_grew_under_it() {
    still_pointer((450, 350), true);
}

#[test]
fn a_still_pointer_is_on_a_window_that_grew_and_does_not_answer() {
    still_pointer((450, 350), false);
}

/// There Poise has the pointer, to resize the window.
#[test]
fn a_still_pointer_on_the_corner_of_a_window_that_grew_is_on_the_window() {
    still_pointer((400, 300), true);
}

/// With the motions of the default config too: the app has drawn it already, and may be in a motion of
/// its own.
#[test]
fn the_new_size_shows_at_once() {
    let config = PoiseConfig {
        xwayland: poise_config::XwaylandMode::Disable,
        ..PoiseConfig::default()
    };
    let comp = HeadlessCompositor::start_with_gles(1280, 720, config, true);
    let mut app = App::floating(&comp);
    let width = || {
        let picture = comp.capture();
        let is_app = |x: &u32| {
            let [r, g, b, _] = picture.pixel(*x, 200);
            r.abs_diff(0x20) < 4 && g.abs_diff(0x40) < 4 && b.abs_diff(0xc0) < 4
        };
        (100..1280).take_while(is_app).count()
    };
    for _ in 0..60 {
        comp.tick_ms(16.0);
    }
    assert_eq!(width(), 300);
    app.draw(420, 330);
    comp.tick_ms(16.0);
    assert_eq!(width(), 420);
    for _ in 0..30 {
        comp.tick_ms(16.0);
        assert_eq!(width(), 420, "it stays so");
    }
    app.draw(150, 150);
    comp.tick_ms(16.0);
    assert_eq!(width(), 150);
}
