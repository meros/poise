//! What a lock screen must be able to count on while screens, apps and lock screens come and go:
//! nothing of the session is seen or gets a key, and the lock screen can always be used.

use poise_harness::HeadlessCompositor;
use poise_harness::common::run;
use poise_harness::raw_client::{A, RawClient};
use serde_json::Value;

const KEY_A: u32 = 30;

/// An app that has asked for the lock.
struct Locker {
    app: RawClient,
    keyboard: u32,
    lock: u32,
}

/// A lock surface.
#[derive(Clone, Copy)]
struct Face {
    surface: u32,
    role: u32,
}

impl Locker {
    fn ask(socket: &std::path::Path) -> Self {
        let mut app = RawClient::connect(socket);
        let seat = app.global("wl_seat");
        let keyboard = app.call(seat, "get_keyboard", vec![]);
        let manager = app.global("ext_session_lock_manager_v1");
        let lock = app.call(manager, "lock", vec![]);
        app.flush();
        Self {
            app,
            keyboard,
            lock,
        }
    }

    /// The screen that was there `n`th, of those that are there now.
    fn screen(&mut self, n: usize) -> u32 {
        self.app.roundtrip();
        let (name, version) = self.app.globals["wl_output"][n];
        self.app.bind("wl_output", name, version)
    }

    fn face(&mut self, screen: u32) -> Face {
        let surface = self.app.surface();
        let args = vec![A::O(surface), A::O(screen)];
        let role = self.app.call(self.lock, "get_lock_surface", args);
        Face { surface, role }
    }

    fn draw(&mut self, face: Face) {
        let size = self.app.expect(face.role, "configure");
        let (w, h) = (size.int(1), size.int(2));
        self.app.draw(face.surface, w, h, 0xff10_1014);
        self.app.roundtrip();
    }

    /// A lock that holds, with a picture on each of `screens`.
    fn holds(comp: &HeadlessCompositor, screens: usize) -> (Self, Vec<Face>) {
        let mut locker = Self::ask(&comp.wayland_socket);
        let faces: Vec<Face> = (0..screens)
            .map(|n| {
                let screen = locker.screen(n);
                locker.face(screen)
            })
            .collect();
        for face in &faces {
            locker.draw(*face);
        }
        locker.app.expect(locker.lock, "locked");
        (locker, faces)
    }

    fn end(&mut self, face: Face) {
        self.app.call(face.role, "destroy", vec![]);
        self.app.call(face.surface, "destroy", vec![]);
        self.app.roundtrip();
    }

    fn unlock(&mut self) {
        self.app.call(self.lock, "unlock_and_destroy", vec![]);
        self.app.roundtrip();
    }

    /// A key reaches it on a surface that is there, so the user can give a password. A toolkit drops
    /// keys for a surface that it has destroyed.
    #[track_caller]
    fn can_be_typed_in(&mut self, comp: &HeadlessCompositor) {
        let before = self.app.count(self.keyboard, "key");
        tap(comp);
        let (keyboard, want) = (self.keyboard, before + 2);
        let came = self.app.wait(|c| c.count(keyboard, "key") == want);
        assert!(came, "the lock screen gets no key");
        let on = self.app.focus_of(keyboard);
        assert!(on.is_some(), "the keyboard is on no surface of it");
    }
}

fn tap(comp: &HeadlessCompositor) {
    run(comp, &format!("poise_key {KEY_A} 1"));
    run(comp, &format!("poise_key {KEY_A} 0"));
}

fn inspect(comp: &HeadlessCompositor, what: &str) -> Value {
    serde_json::from_str(&comp.inspect(what)).expect("json")
}

/// Whether the session is locked, and how many lock surfaces there are.
fn lock_state(comp: &HeadlessCompositor) -> (bool, u64) {
    let state = inspect(comp, "v2");
    let surfaces = state["lock_surface_count"].as_u64().unwrap_or(0);
    (state["session_locked"] == true, surfaces)
}

/// How many things are drawn, on all screens.
fn drawn(comp: &HeadlessCompositor) -> u64 {
    let visuals = inspect(comp, "visuals");
    visuals["paint_node_count"].as_u64().expect("a count")
}

/// An app with a window that has the keyboard, and counts the keys that it gets.
struct Session {
    app: RawClient,
    keyboard: u32,
}

impl Session {
    fn open(comp: &HeadlessCompositor) -> Self {
        let mut app = RawClient::connect(&comp.wayland_socket);
        let seat = app.global("wl_seat");
        let keyboard = app.call(seat, "get_keyboard", vec![]);
        app.window("secret");
        app.expect(keyboard, "enter");
        Self { app, keyboard }
    }

    #[track_caller]
    fn heard_no_key(&mut self) {
        self.app.roundtrip();
        assert_eq!(self.app.count(self.keyboard, "key"), 0);
    }
}

const PLUG: &str = "poise_add_virtual_output DP-1 1920 1080";
const UNPLUG: &str = "poise_remove_virtual_output DP-1";

/// The lock screen has a surface on each screen, and the keyboard on one of them. That one goes.
#[test]
fn the_keyboard_stays_with_the_lock_when_its_screen_goes() {
    for first in [0, 1] {
        let comp = HeadlessCompositor::start(1280, 720);
        run(&comp, PLUG);
        // The screen with the focus gets the keyboard.
        let focus = ["HEADLESS-1", "DP-1"][first];
        run(&comp, &format!("focus output {focus}"));
        let mut session = Session::open(&comp);
        let (mut locker, faces) = Locker::holds(&comp, 2);
        locker.can_be_typed_in(&comp);
        run(&comp, UNPLUG);
        locker.can_be_typed_in(&comp);
        // It hears that the screen is gone, and tidies up.
        locker.end(faces[1]);
        locker.can_be_typed_in(&comp);
        assert_eq!(lock_state(&comp), (true, 1));
        session.heard_no_key();
        locker.unlock();
        assert_eq!(lock_state(&comp), (false, 0));
    }
}

/// A laptop in a dock: every screen goes, another one comes.
#[test]
fn a_lock_outlives_all_screens() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut session = Session::open(&comp);
    let (mut locker, faces) = Locker::holds(&comp, 1);
    run(&comp, "poise_remove_virtual_output HEADLESS-1");
    locker.end(faces[0]);
    assert_eq!(lock_state(&comp), (true, 0));
    tap(&comp);
    session.heard_no_key();
    run(&comp, PLUG);
    assert_eq!(lock_state(&comp), (true, 0));
    let screen = locker.screen(0);
    let face = locker.face(screen);
    locker.draw(face);
    locker.can_be_typed_in(&comp);
    session.heard_no_key();
    locker.unlock();
    assert_eq!(lock_state(&comp), (false, 0));
}

/// A screen that is plugged in has nothing but the lock on it, with a lock surface and before.
#[test]
fn a_new_screen_shows_nothing_of_the_session() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut session = Session::open(&comp);
    let (mut locker, _) = Locker::holds(&comp, 1);
    let locked = drawn(&comp);
    run(&comp, PLUG);
    // The session's apps go on, and one opens another window.
    session.app.window("another");
    session.app.roundtrip();
    assert_eq!(drawn(&comp), locked, "only the lock on the first screen");
    locker.can_be_typed_in(&comp);
    let screen = locker.screen(1);
    let face = locker.face(screen);
    locker.draw(face);
    assert_eq!(lock_state(&comp), (true, 2));
    locker.can_be_typed_in(&comp);
    session.heard_no_key();
}

/// A lock screen that is slow to hear that a screen is gone makes a surface for it. That must not
/// take the place of another one.
#[test]
fn a_surface_for_a_screen_that_is_gone_covers_no_other() {
    let comp = HeadlessCompositor::start(1280, 720);
    run(&comp, PLUG);
    let (mut locker, _) = Locker::holds(&comp, 1);
    let locked = drawn(&comp);
    let gone = locker.screen(1);
    run(&comp, UNPLUG);
    let late = locker.face(gone);
    locker.app.roundtrip();
    assert_eq!(lock_state(&comp), (true, 1));
    assert_eq!(drawn(&comp), locked, "the first screen has its lock");
    locker.can_be_typed_in(&comp);
    locker.end(late);
    assert_eq!(lock_state(&comp), (true, 1));
    locker.can_be_typed_in(&comp);
    locker.unlock();
    assert_eq!(lock_state(&comp), (false, 0));
}

/// It starts, asks for the lock and crashes, before it hears of it or right after. Nobody can have
/// unlocked, so it holds, and the next one takes over.
#[test]
fn a_lock_screen_that_dies_at_once_leaves_it_locked() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut session = Session::open(&comp);
    let desktop = drawn(&comp);
    for hears in [false, true] {
        let mut locker = Locker::ask(&comp.wayland_socket);
        if hears {
            locker.app.expect(locker.lock, "locked");
        }
        drop(locker);
        // Another app asks, so the end of that one was handled.
        let mut next = Locker::ask(&comp.wayland_socket);
        next.app.expect(next.lock, "locked");
        drop(next);
        session.app.roundtrip();
        assert_eq!(lock_state(&comp), (true, 0), "heard: {hears}");
        assert!(drawn(&comp) < desktop);
        tap(&comp);
        session.heard_no_key();
        let (mut last, _) = Locker::holds(&comp, 1);
        last.can_be_typed_in(&comp);
        session.heard_no_key();
        last.unlock();
        assert_eq!(lock_state(&comp), (false, 0));
        assert_eq!(drawn(&comp), desktop);
    }
}

/// An app may think better of it before the lock holds. Poise hides the session by then, and has no
/// word that the user is there: it holds, and another lock screen ends it.
#[test]
fn a_lock_that_is_given_up_before_it_holds_stays() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut session = Session::open(&comp);
    let mut locker = Locker::ask(&comp.wayland_socket);
    locker.app.call(locker.lock, "destroy", vec![]);
    let alive = locker.app.try_roundtrip();
    // If `locked` was there first the app made a mistake, and it is the same as a crash.
    assert!(alive || locker.app.error.is_some());
    assert!(lock_state(&comp).0);
    tap(&comp);
    session.heard_no_key();
    let (mut next, _) = Locker::holds(&comp, 1);
    next.can_be_typed_in(&comp);
    next.unlock();
    assert_eq!(lock_state(&comp), (false, 0));
}

/// The same app locks again and again, as a shell with a lock screen of its own does.
#[test]
fn an_app_locks_again_after_it_unlocked() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut session = Session::open(&comp);
    let (mut locker, mut faces) = Locker::holds(&comp, 1);
    for _ in 0..3 {
        locker.can_be_typed_in(&comp);
        locker.unlock();
        assert_eq!(lock_state(&comp), (false, 0));
        let manager = locker.app.global("ext_session_lock_manager_v1");
        locker.lock = locker.app.call(manager, "lock", vec![]);
        let screen = locker.screen(0);
        let face = locker.face(screen);
        // What was left of the last one goes now.
        locker.end(faces[0]);
        locker.draw(face);
        locker.app.expect(locker.lock, "locked");
        assert_eq!(lock_state(&comp), (true, 1));
        faces = vec![face];
    }
    session.heard_no_key();
}

/// It asks for a second lock while it holds one, and is turned down for that one only.
#[test]
fn a_second_lock_of_the_same_app_changes_nothing() {
    let comp = HeadlessCompositor::start(1280, 720);
    let (mut locker, _) = Locker::holds(&comp, 1);
    let manager = locker.app.global("ext_session_lock_manager_v1");
    let second = locker.app.call(manager, "lock", vec![]);
    locker.app.expect(second, "finished");
    let before = drawn(&comp);
    let other = {
        let surface = locker.app.surface();
        let screen = locker.screen(0);
        let args = vec![A::O(surface), A::O(screen)];
        locker.app.call(second, "get_lock_surface", args)
    };
    locker.app.roundtrip();
    assert_eq!(drawn(&comp), before, "it does not cover the first");
    locker.app.call(other, "destroy", vec![]);
    locker.app.call(second, "destroy", vec![]);
    locker.app.roundtrip();
    assert_eq!(lock_state(&comp), (true, 1));
    locker.can_be_typed_in(&comp);
    locker.unlock();
    assert_eq!(lock_state(&comp), (false, 0));
}

/// An input method that holds the keyboard reads what is typed, and a password is not for it. The
/// key that is down as the lock comes still comes up for it.
#[test]
fn an_input_method_reads_no_key_behind_the_lock() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut session = Session::open(&comp);
    let mut method = RawClient::connect(&comp.wayland_socket);
    let seat = method.global("wl_seat");
    let manager = method.global("zwp_input_method_manager_v2");
    let object = method.call(manager, "get_input_method", vec![A::O(seat)]);
    let grab = method.call(object, "grab_keyboard", vec![]);
    let heard = |method: &mut RawClient| {
        method.roundtrip();
        let keys = method.of(grab, "key").map(|e| (e.word(2), e.word(3)));
        let keys: Vec<(u32, u32)> = keys.collect();
        method.events.clear();
        keys
    };
    heard(&mut method);
    run(&comp, "poise_key 48 1");
    assert_eq!(heard(&mut method), [(48, 1)]);
    let (mut locker, _) = Locker::holds(&comp, 1);
    locker.can_be_typed_in(&comp);
    assert_eq!(heard(&mut method), []);
    run(&comp, "poise_key 48 0");
    assert_eq!(heard(&mut method), [(48, 0)]);
    locker.can_be_typed_in(&comp);
    // One that starts behind the lock reads nothing either.
    method.call(grab, "release", vec![]);
    let again = method.call(object, "grab_keyboard", vec![]);
    method.roundtrip();
    locker.can_be_typed_in(&comp);
    method.roundtrip();
    assert_eq!(method.count(again, "key"), 0);

    locker.unlock();
    tap(&comp);
    method.expect(again, "key");
    session.heard_no_key();
}

/// The app takes a surface off the lock and keeps it, as GTK does with what it may need again.
#[test]
fn a_lock_surface_that_is_taken_away_goes_from_the_screen() {
    let comp = HeadlessCompositor::start(1280, 720);
    let (mut locker, faces) = Locker::holds(&comp, 1);
    assert_eq!(lock_state(&comp), (true, 1));
    let before = drawn(&comp);
    locker.app.call(faces[0].role, "destroy", vec![]);
    locker.app.roundtrip();
    assert_eq!(lock_state(&comp), (true, 0));
    assert!(drawn(&comp) < before, "its picture stays");
    // The user still gets in.
    let screen = locker.screen(0);
    let face = locker.face(screen);
    locker.draw(face);
    locker.can_be_typed_in(&comp);
    locker.unlock();
    assert_eq!(lock_state(&comp), (false, 0));
}
