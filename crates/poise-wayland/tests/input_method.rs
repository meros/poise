//! `zwp_input_method_v2` with `zwp_text_input_v3`. Who writes to whom is tested in `seat/writing.rs`, and all of
//! it with a whole Poise in `keyboard_messages.rs` and `fcitx5.rs` of the harness.

use fussy::client::{A, RawClient};
use poise_math::Rect;
use poise_types::SurfaceId;
use poise_wayland::{ClientEvent, InputEvent, KeyModifiers, KeyboardId, TextCursor};

use crate::support::{Desk, orders};

const SHIFT: KeyModifiers = KeyModifiers {
    held: 1,
    latched: 0,
    locked: 0,
    layout: 0,
};

/// An app with a text field, and the keyboard.
struct Mail {
    c: RawClient,
    surface: SurfaceId,
    field: u32,
}

impl Mail {
    fn new(desk: &mut Desk) -> Self {
        let mut c = desk.app();
        let id = desk.last_app();
        let (manager, seat) = (c.global("zwp_text_input_manager_v3"), c.global("wl_seat"));
        let field = c.call(manager, "get_text_input", vec![A::O(seat)]);
        let surface = c.surface();
        desk.roundtrip(&mut c);
        let surface = desk.number(&id, surface);
        focus(desk, Some(surface));
        Self { c, surface, field }
    }

    fn turn(&mut self, desk: &mut Desk, on: bool) {
        let word = if on { "enable" } else { "disable" };
        self.c.call(self.field, word, vec![]);
        self.c.call(self.field, "commit", vec![]);
        desk.roundtrip(&mut self.c);
    }
}

fn focus(desk: &mut Desk, to: Option<SurfaceId>) {
    (desk.host.clients).focus_keyboard(to, desk.host.now);
}

fn method(desk: &mut Desk) -> (RawClient, u32) {
    let mut c = desk.app();
    let (manager, seat) = (c.global("zwp_input_method_manager_v2"), c.global("wl_seat"));
    let method = c.call(manager, "get_input_method", vec![A::O(seat)]);
    desk.roundtrip(&mut c);
    (c, method)
}

/// What `app` was told of `object` since the last time, with the first `words` words of each.
fn told(desk: &mut Desk, app: &mut RawClient, object: u32, words: usize) -> Vec<String> {
    desk.roundtrip(app);
    let all = std::mem::take(&mut app.events).into_iter();
    all.filter(|e| e.object == object)
        .map(|e| {
            let words = (0..words.min(e.args.len())).map(|i| format!(" {}", e.word(i)));
            e.name.clone() + &words.collect::<String>()
        })
        .collect()
}

/// What is kept of text fields and input methods. Who had the keyboard is remembered longer, for the clipboard.
fn writing(desk: &Desk) -> String {
    let all = desk.state();
    let part = |name: &str| {
        let lines = all.lines().skip_while(|l| !l.starts_with(name));
        let lines = lines.take_while(|l| *l != "    },").collect::<Vec<_>>();
        assert!(lines.len() > 1, "{name} has another name now");
        lines.join("\n")
    };
    part("    text_fields: ") + &part("    input_method: ")
}

/// Whether the input method heard it, and not the app.
fn key(desk: &mut Desk, key: u32, pressed: bool) -> bool {
    (desk.host.clients).key(KeyboardId::SEAT, key, pressed, 7);
    desk.state().contains("to_method: true")
}

fn keymap(desk: &mut Desk, text: &str, modifiers: KeyModifiers) {
    (desk.host.clients).set_keymap(KeyboardId::SEAT, text, modifiers);
}

fn modifiers(desk: &mut Desk, now: KeyModifiers) {
    desk.host.clients.modifiers(KeyboardId::SEAT, now);
}

#[test]
fn it_writes_only_for_the_text_that_it_was_told_of() {
    let mut desk = Desk::new();
    let mut mail = Mail::new(&mut desk);
    mail.turn(&mut desk, true);
    let (mut c, method) = method(&mut desk);
    assert_eq!(told(&mut desk, &mut c, method, 0), [""; 0], "it came later");
    mail.turn(&mut desk, true);
    let on = ["activate", "done"];
    assert_eq!(told(&mut desk, &mut c, method, 0), on);
    // The field counts both commits. The first number is of this round, the second is not.
    for (round, want) in [(1, "done 2"), (0, "done 0")] {
        c.call(method, "commit_string", vec![A::S("a")]);
        c.call(method, "commit", vec![A::U(round)]);
        desk.roundtrip(&mut c);
        desk.roundtrip(&mut mail.c);
        let done = mail.c.of(mail.field, "done").last().expect("done");
        assert_eq!(format!("done {}", done.word(0)), want);
        assert_eq!(mail.c.count(mail.field, "commit_string"), 1);
        mail.c.events.clear();
    }
    focus(&mut desk, None);
    c.call(method, "commit_string", vec![A::S("late")]);
    desk.roundtrip(&mut c);
    assert_eq!(told(&mut desk, &mut mail.c, mail.field, 0), ["leave"]);
}

#[test]
fn a_second_one_hears_and_does_nothing() {
    let mut desk = Desk::new();
    let mut mail = Mail::new(&mut desk);
    let (_first, _) = method(&mut desk);
    let (mut c, second) = method(&mut desk);
    assert_eq!(told(&mut desk, &mut c, second, 0), ["unavailable"]);
    mail.turn(&mut desk, true);
    desk.heard();
    let keys = c.call(second, "grab_keyboard", vec![]);
    let surface = c.surface();
    let args = vec![A::O(surface)];
    c.call(second, "get_input_popup_surface", args);
    c.call(second, "commit_string", vec![A::S("no")]);
    assert_eq!(told(&mut desk, &mut c, keys, 0), [""; 0]);
    assert!(!key(&mut desk, 30, true));
    assert_eq!(desk.host.clients.choosers().count(), 0);
    c.call(second, "destroy", vec![]);
    desk.roundtrip(&mut c);
    assert_eq!(desk.heard(), []);
    let field = told(&mut desk, &mut mail.c, mail.field, 0);
    assert_eq!(field, ["enter"], "and the first one is still there");
}

#[test]
fn who_hears_a_key_go_down_hears_it_come_up() {
    let mut desk = Desk::new();
    let (mut c, method) = method(&mut desk);
    assert!(!key(&mut desk, 30, true), "nobody took the keyboard");
    let keys = c.call(method, "grab_keyboard", vec![]);
    let start = ["repeat_info 0 0", "modifiers"];
    let first = told(&mut desk, &mut c, keys, 2);
    assert_eq!(first[0], start[0]);
    assert!(first[1].starts_with(start[1]), "{first:?}");
    assert!(!key(&mut desk, 30, false), "the app heard it go down");
    assert!(key(&mut desk, 31, true));
    assert!(key(&mut desk, 32, true));
    assert!(key(&mut desk, 31, false));
    assert_eq!(told(&mut desk, &mut c, keys, 0), ["key", "key", "key"]);
    desk.crash(c);
    assert!(key(&mut desk, 32, false), "and not the app");
    assert!(!key(&mut desk, 32, true));
    assert!(!key(&mut desk, 32, false));
    desk.is_as_new();
}

#[test]
fn it_hears_each_change_of_the_keyboard_once() {
    let mut desk = Desk::new();
    let (mut c, method) = method(&mut desk);
    keymap(&mut desk, "one", KeyModifiers::default());
    desk.host.clients.set_repeat(25, 600);
    let keys = c.call(method, "grab_keyboard", vec![]);
    let all = ["repeat_info", "keymap", "modifiers"];
    assert_eq!(told(&mut desk, &mut c, keys, 0), all);
    for _ in 0..2 {
        modifiers(&mut desk, SHIFT);
        desk.host.clients.set_repeat(25, 600);
        keymap(&mut desk, "one", SHIFT);
    }
    assert_eq!(told(&mut desk, &mut c, keys, 0), ["modifiers"]);
    keymap(&mut desk, "two", SHIFT);
    assert_eq!(told(&mut desk, &mut c, keys, 0), ["keymap", "modifiers"]);
    desk.host.clients.set_repeat(30, 600);
    assert_eq!(told(&mut desk, &mut c, keys, 0), ["repeat_info"]);
}

#[test]
fn it_reads_nothing_behind_the_lock() {
    let mut desk = Desk::new();
    let (mut c, method) = method(&mut desk);
    let keys = c.call(method, "grab_keyboard", vec![]);
    desk.roundtrip(&mut c);
    assert!(key(&mut desk, 30, true));
    let mut locker = desk.app();
    let manager = locker.global("ext_session_lock_manager_v1");
    locker.call(manager, "lock", vec![]);
    desk.roundtrip(&mut locker);
    desk.roundtrip(&mut c);
    c.events.clear();
    assert!(!key(&mut desk, 31, true));
    modifiers(&mut desk, SHIFT);
    assert!(!key(&mut desk, 31, false));
    assert!(key(&mut desk, 30, false), "it waits for that one");
    assert_eq!(told(&mut desk, &mut c, keys, 0), ["key"]);
    desk.crash(locker);
    assert!(desk.host.clients.is_locked());
}

#[test]
fn the_text_cursor_can_be_read_and_the_chooser_hears_of_it() {
    let mut desk = Desk::new();
    let mut mail = Mail::new(&mut desk);
    let (mut c, method) = method(&mut desk);
    let surface = c.surface();
    let args = vec![A::O(surface)];
    let chooser = c.call(method, "get_input_popup_surface", args);
    desk.roundtrip(&mut c);
    let opened = desk.heard();
    let [ClientEvent::Input(InputEvent::ChooserOpened(shown))] = opened.as_slice() else {
        panic!("{opened:?}");
    };
    assert_eq!(desk.host.clients.choosers().collect::<Vec<_>>(), [*shown]);
    assert_eq!(desk.host.clients.text_cursor(), None);

    let moved = || ClientEvent::from(InputEvent::TextCursorMoved);
    mail.turn(&mut desk, true);
    let nowhere = TextCursor {
        surface: mail.surface,
        place: None,
    };
    assert_eq!(desk.host.clients.text_cursor(), Some(nowhere));
    assert_eq!(desk.heard(), [moved()]);
    // Twice the same is one move, and what has no size is no place.
    for (w, h) in [(0, 20), (0, 20), (0, 0), (-1, 20)] {
        let place = vec![A::I(3), A::I(4), A::I(w), A::I(h)];
        mail.c.call(mail.field, "set_cursor_rectangle", place);
        mail.c.call(mail.field, "commit", vec![]);
        desk.roundtrip(&mut mail.c);
    }
    assert_eq!(desk.heard(), [moved()]);
    let there = TextCursor {
        place: Some(Rect::new(3.0, 4.0, 0.0, 20.0)),
        ..nowhere
    };
    assert_eq!(desk.host.clients.text_cursor(), Some(there));
    let places = told(&mut desk, &mut c, chooser, 4);
    assert_eq!(places, ["text_input_rectangle 3 4 0 20"; 2]);
    mail.turn(&mut desk, false);
    assert_eq!(desk.heard(), [moved()]);
    assert_eq!(desk.host.clients.text_cursor(), None);
}

#[test]
fn the_objects_go_in_any_order() {
    for order in orders() {
        let mut desk = Desk::new();
        let mut mail = Mail::new(&mut desk);
        let (mut c, method) = method(&mut desk);
        let surface = c.surface();
        let keys = c.call(method, "grab_keyboard", vec![]);
        let args = vec![A::O(surface)];
        let chooser = c.call(method, "get_input_popup_surface", args);
        mail.turn(&mut desk, true);
        desk.roundtrip(&mut c);
        assert!(key(&mut desk, 30, true));
        for at in order {
            let (object, word) = [(method, "destroy"), (keys, "release"), (chooser, "destroy")][at];
            c.call(object, word, vec![]);
            desk.roundtrip(&mut c);
        }
        assert!(key(&mut desk, 30, false));
        assert_eq!(desk.host.clients.text_cursor(), None);
        let heard = desk.heard();
        let closed =
            |e: &&ClientEvent| matches!(e, ClientEvent::Input(InputEvent::ChooserClosed(_)));
        assert_eq!(heard.iter().filter(closed).count(), 1);
        desk.crash(c);
        desk.crash(mail.c);
        focus(&mut desk, None);
        assert_eq!(writing(&desk), writing(&Desk::new()));
    }
}

#[test]
fn nothing_is_kept_of_apps_that_crash() {
    let mut desk = Desk::new();
    let mut mail = Mail::new(&mut desk);
    let (mut c, method) = method(&mut desk);
    let surface = c.surface();
    c.call(method, "grab_keyboard", vec![]);
    let args = vec![A::O(surface)];
    c.call(method, "get_input_popup_surface", args);
    desk.roundtrip(&mut c);
    mail.turn(&mut desk, true);
    desk.crash(mail.c);
    assert_eq!(desk.host.clients.text_cursor(), None);
    desk.crash(c);
    focus(&mut desk, None);
    assert_eq!(writing(&desk), writing(&Desk::new()));
}

#[test]
fn a_surface_with_another_role_shows_no_choice() {
    let mut desk = Desk::new();
    let (mut c, method) = method(&mut desk);
    let (base, surface) = (c.global("xdg_wm_base"), c.surface());
    let role = c.call(base, "get_xdg_surface", vec![A::O(surface)]);
    c.call(role, "get_toplevel", vec![]);
    c.call(method, "get_input_popup_surface", vec![A::O(surface)]);
    desk.refuses(&mut c, "zwp_input_method_v2");
}
