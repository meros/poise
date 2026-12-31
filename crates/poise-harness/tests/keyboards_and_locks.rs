//! Keymaps, input methods, virtual keyboards and locks of the pointer, as an app hears of them.

use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;

use poise_harness::HeadlessCompositor;
use poise_harness::common::run;
use poise_harness::raw_client::{A, Event, RawClient};
use poise_host::wire::Arg;

const ONESHOT: u32 = 1;
const PERSISTENT: u32 = 2;

/// The keymap in a `keymap` event, as long as it says it is.
fn keymap(event: &Event) -> Vec<u8> {
    let file = event.args.iter().find_map(|arg| match arg {
        Arg::Fd(fd) => Some(format!("/proc/self/fd/{}", fd.as_raw_fd())),
        _ => None,
    });
    let file = std::fs::File::open(file.expect("a file")).expect("open");
    let mut text = vec![1; event.word(2) as usize];
    file.read_exact_at(&mut text, 0).expect("the keymap");
    text
}

/// Clients read it as a C string.
#[test]
fn a_keymap_ends_with_a_zero_for_all_versions() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut app = RawClient::connect(&comp.wayland_socket);
    let (name, newest) = app.globals["wl_seat"][0];
    for version in [1, 6, newest] {
        let seat = app.bind("wl_seat", name, version);
        let keyboard = app.call(seat, "get_keyboard", vec![]);
        let map = keymap(&app.expect(keyboard, "keymap"));
        assert_eq!(map.last(), Some(&0), "version {version}");
    }
}

#[test]
fn a_second_input_method_does_not_disturb_the_first() {
    let comp = HeadlessCompositor::start(1280, 720);
    let method = || {
        let mut c = RawClient::connect(&comp.wayland_socket);
        let seat = c.global("wl_seat");
        let manager = c.global("zwp_input_method_manager_v2");
        let method = c.call(manager, "get_input_method", vec![A::O(seat)]);
        c.roundtrip();
        (c, method)
    };
    let (mut first, first_method) = method();
    for _ in 0..2 {
        let (mut second, second_method) = method();
        assert_eq!(second.count(second_method, "unavailable"), 1);
        // It is told what it asks for, and nothing comes of it.
        let grab = second.call(second_method, "grab_keyboard", vec![]);
        second.call(grab, "release", vec![]);
        second.call(second_method, "destroy", vec![]);
        second.roundtrip();
    }
    first.roundtrip();
    assert_eq!(first.count(first_method, "unavailable"), 0);

    let grab = first.call(first_method, "grab_keyboard", vec![]);
    first.roundtrip();
    run(&comp, "poise_key 30 1");
    run(&comp, "poise_key 30 0");
    first.expect(grab, "key");
}

/// It reads the keys with the keymap it was told, and it holds the keyboard for hours.
#[test]
fn an_input_method_hears_of_another_layout_before_the_next_key() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut c = RawClient::connect(&comp.wayland_socket);
    let seat = c.global("wl_seat");
    let manager = c.global("zwp_input_method_manager_v2");
    let method = c.call(manager, "get_input_method", vec![A::O(seat)]);
    let grab = c.call(method, "grab_keyboard", vec![]);
    let before = keymap(&c.expect(grab, "keymap"));
    run(&comp, "input type:keyboard xkb_layout se");
    run(&comp, "poise_key 30 1");
    run(&comp, "poise_key 30 0");
    c.expect(grab, "key");
    let heard: Vec<&Event> = c.events.iter().filter(|e| e.object == grab).collect();
    let last_map = heard.iter().rposition(|e| e.name == "keymap").expect("one");
    let key = heard.iter().position(|e| e.name == "key").expect("one");
    assert!(last_map < key, "{heard:?}");
    assert_ne!(keymap(heard[last_map]), before);
    assert_eq!(heard[last_map + 1].name, "modifiers");
}

#[test]
fn each_virtual_keyboard_has_its_own_keymap() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut c = RawClient::connect(&comp.wayland_socket);
    let seat = c.global("wl_seat");
    let keyboard = c.call(seat, "get_keyboard", vec![]);
    c.window("app");
    let map = String::from_utf8(keymap(&c.expect(keyboard, "keymap"))).expect("text");
    let manager = c.global("zwp_virtual_keyboard_manager_v1");
    let mut make = |name: &str| {
        let map = map.replacen("xkb_symbols \"", &format!("xkb_symbols \"{name}"), 1);
        let file = tempfile::tempfile().expect("a file");
        file.write_all_at(map.as_bytes(), 0).expect("write");
        let keyboard = c.call(manager, "create_virtual_keyboard", vec![A::O(seat)]);
        let args = vec![A::U(1), A::Fd(file.into()), A::U(map.len() as u32)];
        c.call(keyboard, "keymap", args);
        keyboard
    };
    let (one, _two) = (make("one"), make("two"));
    c.call(one, "key", vec![A::U(0), A::U(30), A::U(1)]);
    c.roundtrip();
    c.expect(keyboard, "key");
    let map = String::from_utf8(keymap(&c.expect(keyboard, "keymap"))).expect("text");
    assert!(map.contains("xkb_symbols \"one"));
}

struct Game {
    c: RawClient,
    surface: u32,
    pointer: u32,
    manager: u32,
}

impl Game {
    fn new(comp: &HeadlessCompositor) -> Self {
        let mut c = RawClient::connect(&comp.wayland_socket);
        let seat = c.global("wl_seat");
        let pointer = c.call(seat, "get_pointer", vec![]);
        let manager = c.global("zwp_pointer_constraints_v1");
        let surface = c.window("game").surface;
        run(comp, "poise_motion_abs 640 360");
        c.expect(pointer, "enter");
        Self {
            c,
            surface,
            pointer,
            manager,
        }
    }

    fn lock(&mut self, lifetime: u32) -> u32 {
        let (surface, pointer) = (self.surface, self.pointer);
        let args = vec![A::O(surface), A::O(pointer), A::O(0), A::U(lifetime)];
        self.c.call(self.manager, "lock_pointer", args)
    }
}

/// A lock that ends for good with the focus keeps its object, and the game may ask for another
/// before it lets go of that one.
#[test]
fn a_lock_that_ended_does_not_take_the_next_one_with_it() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut game = Game::new(&comp);
    let ended = game.lock(ONESHOT);
    game.c.expect(ended, "locked");
    run(&comp, "workspace 2");
    game.c.expect(ended, "unlocked");
    let next = game.lock(ONESHOT);
    game.c.call(ended, "destroy", vec![]);
    game.c.roundtrip();
    run(&comp, "workspace 1");
    run(&comp, "poise_motion_abs 650 360");
    game.c.expect(next, "locked");
}

#[test]
fn a_game_locks_the_pointer_again_after_it_let_go() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut game = Game::new(&comp);
    for _ in 0..2 {
        let lock = game.lock(PERSISTENT);
        game.c.expect(lock, "locked");
        game.c.call(lock, "destroy", vec![]);
    }
}

/// The game asks for the place while it has the pointer, and ends the lock by itself. The pointer
/// has not moved since, and the game hears where it is.
#[test]
fn the_pointer_comes_back_where_the_game_asks_for_it() {
    for (hint, back) in [((40.0, 60.0), true), ((-300.0, 60.0), false)] {
        let comp = HeadlessCompositor::start(1280, 720);
        let mut game = Game::new(&comp);
        let lock = game.lock(PERSISTENT);
        game.c.expect(lock, "locked");
        let place = vec![A::F(hint.0), A::F(hint.1)];
        game.c.call(lock, "set_cursor_position_hint", place);
        game.c.call(game.surface, "commit", vec![]);
        game.c.call(lock, "destroy", vec![]);
        game.c.roundtrip();
        if back {
            let pointer = game.pointer;
            let there = |c: &RawClient| {
                let last = c.of(pointer, "motion").last();
                last.is_some_and(|e| (e.fixed(1), e.fixed(2)) == hint)
            };
            assert!(game.c.wait(there), "the pointer is not at {hint:?}");
        } else {
            let input: serde_json::Value =
                serde_json::from_str(&comp.inspect("input")).expect("json");
            assert_eq!(
                input["pointer"],
                serde_json::json!({"x": 640.0, "y": 360.0})
            );
        }
    }
}

#[test]
fn two_locks_at_once_end_only_their_app() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut game = Game::new(&comp);
    game.lock(PERSISTENT);
    game.lock(PERSISTENT);
    assert!(!game.c.try_roundtrip());
    let error = game.c.error.clone().expect("a reason");
    assert!(error.contains("zwp_pointer_constraints_v1"), "{error}");
    RawClient::connect(&comp.wayland_socket).window("other");
}
