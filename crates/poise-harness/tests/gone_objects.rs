//! What an app may do after it has destroyed one of its objects, and what it still hears then.

use poise_harness::HeadlessCompositor;
use poise_harness::raw_client::{A, RawClient};

/// GTK 4 closes a popover this way: the popup goes, and its surface is emptied and kept for the
/// next time.
#[test]
fn a_surface_may_be_emptied_after_its_popup_is_gone() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut app = RawClient::connect(&comp.wayland_socket);
    let w = app.window("app");
    let shell = app.global("xdg_wm_base");
    let popup = app.popup(w.xdg);
    for _ in 0..2 {
        app.call(popup.surface, "attach", vec![A::O(0), A::I(0), A::I(0)]);
        app.call(popup.surface, "commit", vec![]);
    }
    app.call(popup.role, "destroy", vec![]);
    app.call(popup.surface, "commit", vec![]);
    app.call(popup.xdg, "destroy", vec![]);
    app.call(popup.surface, "attach", vec![A::O(0), A::I(0), A::I(0)]);
    app.call(popup.surface, "commit", vec![]);
    app.roundtrip();

    // The same surface opens again.
    let positioner = app.call(shell, "create_positioner", vec![]);
    app.call(positioner, "set_size", vec![A::I(60), A::I(40)]);
    let rect = vec![A::I(5), A::I(5), A::I(10), A::I(10)];
    app.call(positioner, "set_anchor_rect", rect);
    let xdg = app.call(shell, "get_xdg_surface", vec![A::O(popup.surface)]);
    let role = app.call(xdg, "get_popup", vec![A::O(w.xdg), A::O(positioner)]);
    app.call(popup.surface, "commit", vec![]);
    app.expect(role, "configure");
    app.draw(popup.surface, 60, 40, 0xff00_ff00);
    app.roundtrip();
}

/// An app that destroys what has the keyboard, all in one go, hears that the keyboard left it.
#[test]
fn the_keyboard_leaves_a_window_that_is_destroyed() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut app = RawClient::connect(&comp.wayland_socket);
    let seat = app.global("wl_seat");
    let keyboard = app.call(seat, "get_keyboard", vec![]);
    let leaves = |app: &mut RawClient, what: &str, surface: u32, objects: &[u32]| {
        assert_eq!(app.expect(keyboard, "enter").word(1), surface, "{what}");
        app.events.clear();
        for object in objects {
            app.call(*object, "destroy", vec![]);
        }
        app.roundtrip();
        assert_eq!(app.expect(keyboard, "leave").word(1), surface, "{what}");
        app.events.clear();
    };
    let w = app.window("the only one");
    leaves(&mut app, "alone", w.surface, &[w.role, w.xdg, w.surface]);

    let mut other = RawClient::connect(&comp.wayland_socket);
    other.window("other");
    let w = app.window("app");
    leaves(
        &mut app,
        "beside another",
        w.surface,
        &[w.role, w.xdg, w.surface],
    );

    let shell = app.global("zwlr_layer_shell_v1");
    let surface = app.surface();
    let args = vec![A::O(surface), A::O(0), A::U(3), A::S("panel")];
    let layer = app.call(shell, "get_layer_surface", args);
    app.call(layer, "set_size", vec![A::U(100), A::U(100)]);
    app.call(layer, "set_keyboard_interactivity", vec![A::U(1)]);
    app.call(surface, "commit", vec![]);
    app.expect(layer, "configure");
    app.draw(surface, 100, 100, 0xff33_66aa);
    app.roundtrip();
    leaves(&mut app, "a panel", surface, &[layer, surface]);
    other.roundtrip();
}

/// A lock client with a picture on the only screen.
struct Locker {
    app: RawClient,
    lock: u32,
    output: u32,
}

impl Locker {
    fn new(comp: &HeadlessCompositor) -> Self {
        let mut app = RawClient::connect(&comp.wayland_socket);
        let manager = app.global("ext_session_lock_manager_v1");
        let output = app.global("wl_output");
        let lock = app.call(manager, "lock", vec![]);
        Self { app, lock, output }
    }

    /// A lock surface on `surface`, with its first picture.
    fn show(&mut self, surface: u32) -> u32 {
        let args = vec![A::O(surface), A::O(self.output)];
        let role = self.app.call(self.lock, "get_lock_surface", args);
        let configure = self.app.expect(role, "configure");
        let (w, h) = (configure.word(1), configure.word(2));
        self.app.draw(surface, w as i32, h as i32, 0xff10_1014);
        self.app.roundtrip();
        role
    }

    fn unlock(mut self) {
        self.app.call(self.lock, "unlock_and_destroy", vec![]);
        self.app.roundtrip();
    }
}

/// Without its lock client nothing but a new one gets the user out of a locked session.
#[test]
fn a_lock_surface_may_be_emptied_after_its_role_is_gone() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut locker = Locker::new(&comp);
    let surface = locker.app.surface();
    let role = locker.show(surface);
    locker.app.expect(locker.lock, "locked");
    let app = &mut locker.app;
    app.call(role, "destroy", vec![]);
    app.call(surface, "attach", vec![A::O(0), A::I(0), A::I(0)]);
    app.call(surface, "commit", vec![]);
    assert!(app.try_roundtrip(), "{:?}", app.error);
    locker.unlock();
}

/// A lock client makes its surface anew, as it does for a screen that was off.
#[test]
fn a_screen_can_get_another_lock_surface() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut locker = Locker::new(&comp);
    let surface = locker.app.surface();
    let role = locker.show(surface);
    locker.app.expect(locker.lock, "locked");
    locker.app.call(role, "destroy", vec![]);
    locker.app.call(surface, "destroy", vec![]);
    let surface = locker.app.surface();
    let role = locker.show(surface);

    // The same surface, once it is empty again. Its first commit waits for a configure of its own.
    let app = &mut locker.app;
    app.call(role, "destroy", vec![]);
    app.call(surface, "attach", vec![A::O(0), A::I(0), A::I(0)]);
    app.call(surface, "commit", vec![]);
    locker.show(surface);
    locker.unlock();
}

/// A client that Poise turned down has no say over the lock of another one.
#[test]
fn only_the_client_that_holds_the_lock_unlocks() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut locker = Locker::new(&comp);
    let surface = locker.app.surface();
    locker.show(surface);
    locker.app.expect(locker.lock, "locked");
    let mut other = Locker::new(&comp);
    other.app.expect(other.lock, "finished");
    other.app.call(other.lock, "unlock_and_destroy", vec![]);
    assert!(!other.app.try_roundtrip(), "the wrong client may unlock");
    let mut third = Locker::new(&comp);
    third.app.expect(third.lock, "finished");
    locker.unlock();
    let mut next = Locker::new(&comp);
    next.app.expect(next.lock, "locked");
}
