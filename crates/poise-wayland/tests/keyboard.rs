//! `wl_seat`, `wl_keyboard` and virtual keyboards. What a whole Poise says is in the lists of
//! `keyboard_messages.rs` of the harness.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::Write as _;
use std::os::unix::fs::{FileExt as _, MetadataExt as _};

use fussy::client::{A, RawClient};
use poise_types::SurfaceId;
use poise_wayland::{
    ClientEvent, FOCUS_STEPS, FocusStep, InputEvent, KeyModifiers, KeyStroke, KeyboardId,
};
use proptest::prelude::*;

use crate::support::Desk;

const SHIFT: KeyModifiers = KeyModifiers {
    held: 1,
    latched: 0,
    locked: 0,
    layout: 0,
};
const NONE: KeyModifiers = KeyModifiers { held: 0, ..SHIFT };
const SEAT: KeyboardId = KeyboardId::SEAT;

fn desk() -> Desk {
    let mut desk = Desk::new();
    desk.host.clients.set_keymap(SEAT, "us", NONE);
    desk.host.clients.set_repeat(25, 600);
    desk
}

/// An app with a surface and a `wl_keyboard`.
struct App {
    c: RawClient,
    surface: SurfaceId,
    keyboard: u32,
}

impl App {
    fn new(desk: &mut Desk) -> Self {
        let mut c = desk.app();
        let id = desk.last_app();
        let seat = c.global("wl_seat");
        let keyboard = c.call(seat, "get_keyboard", vec![]);
        let surface = c.surface();
        desk.roundtrip(&mut c);
        c.events.clear();
        let surface = desk.number(&id, surface);
        Self {
            c,
            surface,
            keyboard,
        }
    }

    /// What its keyboard said since the last time.
    fn told(&mut self, desk: &mut Desk) -> Vec<String> {
        self.told_of(desk, self.keyboard)
    }

    fn told_of(&mut self, desk: &mut Desk, keyboard: u32) -> Vec<String> {
        desk.roundtrip(&mut self.c);
        let all = std::mem::take(&mut self.c.events).into_iter();
        let mut text = Vec::new();
        for e in all.filter(|e| e.object == keyboard) {
            text.push(match &*e.name {
                "enter" => format!("enter {:?}", e.list(2)),
                "key" if e.word(3) == 1 => format!("{} down", e.word(2)),
                "key" => format!("{} up", e.word(2)),
                "modifiers" => format!("modifiers {} {}", e.word(1), e.word(4)),
                "keymap" => {
                    // Apps map it. To read it would move the place in a file that they share.
                    let mut keymap = vec![0; e.word(2) as usize];
                    File::from(e.file(1)).read_exact_at(&mut keymap, 0).unwrap();
                    let keymap = String::from_utf8(keymap).unwrap();
                    format!("keymap {}", keymap.trim_end_matches('\0'))
                }
                name => name.to_owned(),
            });
        }
        text
    }
}

fn focus(desk: &mut Desk, to: Option<SurfaceId>) -> bool {
    desk.host.clients.focus_keyboard(to, desk.host.now)
}

fn key(desk: &mut Desk, keyboard: KeyboardId, key: u32, pressed: bool) {
    desk.host.clients.key(keyboard, key, pressed, 7);
}

/// An app that types.
struct Typist {
    c: RawClient,
    keyboard: u32,
}

impl Typist {
    fn new(desk: &mut Desk) -> Self {
        let mut c = desk.app();
        let manager = c.global("zwp_virtual_keyboard_manager_v1");
        let seat = c.global("wl_seat");
        let keyboard = c.call(manager, "create_virtual_keyboard", vec![A::O(seat)]);
        desk.roundtrip(&mut c);
        Self { c, keyboard }
    }

    fn say(&mut self, desk: &mut Desk, request: &str, args: Vec<A<'_>>) {
        self.c.call(self.keyboard, request, args);
        desk.roundtrip(&mut self.c);
        answer(desk);
    }

    fn keymap(&mut self, desk: &mut Desk, text: &str) {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(text.as_bytes()).unwrap();
        let args = vec![A::U(1), A::Fd(file.into()), A::U(text.len() as u32)];
        self.say(desk, "keymap", args);
    }

    fn key(&mut self, desk: &mut Desk, key: u32, pressed: bool) {
        let args = vec![A::U(9), A::U(key), A::U(pressed.into())];
        self.say(desk, "key", args);
    }

    fn modifiers(&mut self, desk: &mut Desk, held: u32) {
        let args = vec![A::U(held), A::U(0), A::U(0), A::U(0)];
        self.say(desk, "modifiers", args);
    }
}

/// A host that lets everybody type.
fn answer(desk: &mut Desk) {
    for event in desk.heard() {
        let clients = &mut desk.host.clients;
        let ClientEvent::Input(event) = event else {
            continue;
        };
        match event {
            InputEvent::VirtualKeymap { keyboard, keymap } => {
                clients.set_keymap(keyboard, &keymap, NONE);
            }
            InputEvent::VirtualKey {
                keyboard,
                key,
                pressed,
                time_ms,
            } => {
                clients.key(keyboard, key, pressed, time_ms);
            }
            InputEvent::VirtualModifiers {
                keyboard,
                modifiers,
            } => clients.modifiers(keyboard, modifiers),
            _ => {}
        }
    }
}

/// One app goes, the next one comes, and each protocol says so in the order of the list.
#[test]
fn a_focus_change_is_told_in_one_order() {
    let mut desk = desk();
    let mut apps = [App::new(&mut desk), App::new(&mut desk)];
    for app in &mut apps {
        let seat = app.c.global("wl_seat");
        for (manager, make) in [
            ("wl_data_device_manager", "get_data_device"),
            ("zwp_text_input_manager_v3", "get_text_input"),
        ] {
            let manager = app.c.global(manager);
            app.c.call(manager, make, vec![A::O(seat)]);
        }
        desk.roundtrip(&mut app.c);
    }
    // Without an input method a field is told nothing.
    let mut c = desk.app();
    let (manager, seat) = (c.global("zwp_input_method_manager_v2"), c.global("wl_seat"));
    c.call(manager, "get_input_method", vec![A::O(seat)]);
    desk.roundtrip(&mut c);
    let [one, two] = &mut apps;
    assert!(focus(&mut desk, Some(one.surface)));
    desk.roundtrip(&mut one.c);
    one.c.events.clear();
    assert!(focus(&mut desk, Some(two.surface)));
    assert!(!focus(&mut desk, Some(two.surface)), "it has it");
    let mut step_of = |app: &mut App| -> Vec<FocusStep> {
        desk.roundtrip(&mut app.c);
        let steps = app.c.events.iter().filter_map(|e| {
            Some(match (&*e.interface, &*e.name) {
                ("wl_keyboard", "leave") => FocusStep::Leave,
                ("wl_data_device", "selection") => FocusStep::Copies,
                ("wl_keyboard", "enter" | "modifiers") => FocusStep::Enter,
                ("zwp_text_input_v3", _) => FocusStep::Text,
                _ => return None,
            })
        });
        let mut steps: Vec<_> = steps.collect();
        steps.dedup();
        steps
    };
    assert_eq!(step_of(one), [FocusStep::Leave, FocusStep::Text]);
    assert_eq!(step_of(two), FOCUS_STEPS[1..]);
}

#[test]
fn keys_go_along_and_are_heard_once() {
    let mut desk = desk();
    let (mut one, mut two) = (App::new(&mut desk), App::new(&mut desk));
    key(&mut desk, SEAT, 30, true);
    focus(&mut desk, Some(one.surface));
    key(&mut desk, SEAT, 31, true);
    let start = ["enter [30]", "modifiers 0 0", "31 down"];
    assert_eq!(one.told(&mut desk), start);
    desk.host.clients.modifiers(SEAT, SHIFT);
    focus(&mut desk, Some(two.surface));
    key(&mut desk, SEAT, 30, false);
    key(&mut desk, SEAT, 99, false);
    assert_eq!(one.told(&mut desk), ["modifiers 1 0", "leave"]);
    let there = ["enter [30, 31]", "modifiers 1 0", "30 up"];
    assert_eq!(two.told(&mut desk), there);
    desk.crash(one.c);
    desk.crash(two.c);
    key(&mut desk, SEAT, 31, false);
}

/// Toolkits make a second `wl_keyboard` when a window has the keyboard already.
#[test]
fn a_late_keyboard_hears_where_it_is() {
    let mut desk = desk();
    let mut app = App::new(&mut desk);
    focus(&mut desk, Some(app.surface));
    desk.host.clients.modifiers(SEAT, SHIFT);
    key(&mut desk, SEAT, 30, true);
    app.told(&mut desk);
    let seat = app.c.global("wl_seat");
    let late = app.c.call(seat, "get_keyboard", vec![]);
    let all = ["keymap us", "repeat_info", "enter [30]", "modifiers 1 0"];
    assert_eq!(app.told_of(&mut desk, late), all);
    app.c.call(late, "release", vec![]);
    key(&mut desk, SEAT, 30, false);
    assert_eq!(app.told(&mut desk), ["30 up"]);
}

#[test]
fn another_layout_with_a_key_held_moves_nothing() {
    let mut desk = desk();
    let (mut app, mut other) = (App::new(&mut desk), App::new(&mut desk));
    focus(&mut desk, Some(app.surface));
    key(&mut desk, SEAT, 30, true);
    app.told(&mut desk);
    let second = KeyModifiers { layout: 1, ..NONE };
    desk.host.clients.modifiers(SEAT, second);
    desk.host.clients.modifiers(SEAT, second);
    assert_eq!(app.told(&mut desk), ["modifiers 0 1"]);
    for _ in 0..2 {
        desk.host.clients.set_keymap(SEAT, "de", SHIFT);
    }
    key(&mut desk, SEAT, 30, false);
    let now = ["keymap de", "modifiers 1 0", "30 up"];
    assert_eq!(app.told(&mut desk), now);
    assert_eq!(other.told(&mut desk), ["keymap de"]);
}

/// The file is the same for all that only read it. Before version 7 an app may map it for writing.
#[test]
fn apps_share_the_file_of_the_keymap() {
    let mut desk = desk();
    let mut file = |version| {
        let mut c = desk.app();
        let name = c.globals["wl_seat"][0].0;
        let seat = c.bind("wl_seat", name, version);
        let keyboard = c.call(seat, "get_keyboard", vec![]);
        desk.roundtrip(&mut c);
        let keymap = c.of(keyboard, "keymap").next();
        File::from(keymap.expect("keymap").file(1))
    };
    let (one, two, old) = (file(9), file(7), file(6));
    let number = |file: &File| file.metadata().unwrap().ino();
    assert_eq!(number(&one), number(&two));
    assert_ne!(number(&one), number(&old));
    assert!((&one).write_all(b"x").is_err(), "nobody changes it");
    assert!(two.set_len(0).is_err());
    (&old).write_all(b"x").unwrap();
}

#[test]
fn a_virtual_keyboard_says_what_its_keys_mean() {
    let mut desk = desk();
    let (mut app, mut other) = (App::new(&mut desk), App::new(&mut desk));
    focus(&mut desk, Some(app.surface));
    app.told(&mut desk);
    let mut typist = Typist::new(&mut desk);
    typist.keymap(&mut desk, "emoji");
    assert_eq!(app.told(&mut desk), [""; 0], "it only came");
    typist.modifiers(&mut desk, 1);
    typist.key(&mut desk, 30, true);
    key(&mut desk, SEAT, 31, true);
    typist.key(&mut desk, 30, false);
    let all = [
        "keymap emoji",
        "modifiers 1 0",
        "30 down",
        "keymap us",
        "modifiers 0 0",
        "31 down",
        "keymap emoji",
        "modifiers 1 0",
        "30 up",
    ];
    assert_eq!(app.told(&mut desk), all);
    assert_eq!(other.told(&mut desk), [""; 0]);
}

#[test]
fn a_virtual_keyboard_that_goes_lets_go() {
    let mut desk = desk();
    let mut app = App::new(&mut desk);
    focus(&mut desk, Some(app.surface));
    let mut typist = Typist::new(&mut desk);
    typist.keymap(&mut desk, "us");
    typist.modifiers(&mut desk, 1);
    typist.key(&mut desk, 30, true);
    typist.key(&mut desk, 31, true);
    key(&mut desk, SEAT, 31, true);
    app.told(&mut desk);
    desk.crash(typist.c);
    let gone = ["30 up", "modifiers 0 0"];
    assert_eq!(app.told(&mut desk), gone, "31 is held on the real one");
    key(&mut desk, SEAT, 31, false);
    assert_eq!(app.told(&mut desk), ["31 up"]);
    let heard = desk.heard();
    let gone =
        |e: &ClientEvent| matches!(e, ClientEvent::Input(InputEvent::VirtualKeyboardGone(_)));
    assert!(heard.iter().any(gone), "{heard:?}");
}

#[test]
fn a_virtual_keyboard_without_a_keymap_may_not_type() {
    for (request, args) in [("key", vec![1, 30, 1]), ("modifiers", vec![0, 0, 0, 0])] {
        let mut desk = desk();
        let mut typist = Typist::new(&mut desk);
        let args = args.into_iter().map(A::U).collect();
        typist.c.call(typist.keyboard, request, args);
        desk.refuses(&mut typist.c, "zwp_virtual_keyboard_v1");
    }
}

/// A file that is shorter than the app says would end Poise, if it were mapped.
#[test]
fn a_keymap_that_cannot_be_read_is_none() {
    let mut desk = desk();
    let mut typist = Typist::new(&mut desk);
    for size in [100, u32::MAX] {
        let file = tempfile::tempfile().unwrap();
        file.set_len(10).unwrap();
        let args = vec![A::U(1), A::Fd(file.into()), A::U(size)];
        typist.c.call(typist.keyboard, "keymap", args);
        desk.roundtrip(&mut typist.c);
        assert_eq!(desk.heard(), []);
    }
}

#[test]
fn typing_into_another_app_leaves_the_keyboard_where_it_is() {
    let mut desk = desk();
    let (mut app, mut other) = (App::new(&mut desk), App::new(&mut desk));
    focus(&mut desk, Some(app.surface));
    app.told(&mut desk);
    let stroke = |key, pressed, held| KeyStroke {
        key,
        pressed,
        held,
        time_ms: 1,
    };
    let strokes = [stroke(30, true, 1), stroke(30, false, 1)];
    let heard = desk.host.clients.type_into(other.surface, &strokes);
    assert_eq!(heard, 1);
    let all = [
        "enter []",
        "modifiers 1 0",
        "30 down",
        "30 up",
        "modifiers 0 0",
        "leave",
    ];
    assert_eq!(other.told(&mut desk), all);
    assert_eq!(app.told(&mut desk), [""; 0]);
    assert_eq!(desk.host.clients.keyboard_focus(), Some(app.surface));
    desk.host.clients.type_into(app.surface, &strokes);
    let all = ["modifiers 1 0", "30 down", "30 up", "modifiers 0 0"];
    assert_eq!(app.told(&mut desk), all);
}

#[test]
fn a_touchscreen_is_announced_when_it_comes() {
    let mut desk = desk();
    let mut c = desk.app();
    let seat = c.global("wl_seat");
    desk.roundtrip(&mut c);
    for _ in 0..2 {
        desk.host.clients.add_touchscreen();
    }
    desk.roundtrip(&mut c);
    let told: Vec<_> = c.of(seat, "capabilities").map(|e| e.word(0)).collect();
    assert_eq!(told, [3, 7]);
    assert!(desk.host.clients.has_touchscreen());
}

#[derive(Debug, Clone)]
enum Step {
    /// By the real keyboard (0) or a virtual one.
    Key(u8, u32, bool),
    Focus(Option<u8>),
    /// The app of that number ends, and another one comes.
    Crash(u8),
    /// A virtual keyboard ends, and another one comes.
    Unplug(u8),
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        6 => (0..3u8, 30..33u32, any::<bool>()).prop_map(|(k, key, down)| Step::Key(k, key, down)),
        3 => proptest::option::weighted(0.8, 0..3u8).prop_map(Step::Focus),
        1 => (0..3u8).prop_map(Step::Crash),
        1 => (1..3u8).prop_map(Step::Unplug),
    ]
}

/// What an app believes is held, from all that it was told.
fn believe(app: &mut App, desk: &mut Desk, held: &mut BTreeSet<u32>) {
    desk.roundtrip(&mut app.c);
    for e in std::mem::take(&mut app.c.events) {
        match &*e.name {
            "enter" => *held = e.list(2).into_iter().collect(),
            "leave" => held.clear(),
            "key" if e.word(3) == 1 => {
                held.insert(e.word(2));
            }
            "key" => assert!(held.remove(&e.word(2)), "it never went down"),
            _ => {}
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// No app is left with a key that nobody holds, and the one with the keyboard knows of each real one.
    #[test]
    fn no_app_keeps_a_key(steps in proptest::collection::vec(step(), 1..40)) {
        let mut desk = desk();
        let mut apps: Vec<_> = (0..3).map(|_| (App::new(&mut desk), BTreeSet::new())).collect();
        let typist = |desk: &mut Desk| {
            let mut typist = Typist::new(desk);
            typist.keymap(desk, "us");
            typist
        };
        let mut typists = [typist(&mut desk), typist(&mut desk)];
        let mut real = BTreeSet::new();
        let mut has = None;
        for step in steps {
            match step {
                Step::Key(0, k, down) => {
                    key(&mut desk, SEAT, k, down);
                    if down { real.insert(k); } else { real.remove(&k); }
                }
                Step::Key(by, k, down) => typists[usize::from(by) - 1].key(&mut desk, k, down),
                Step::Focus(to) => {
                    has = to.map(usize::from);
                    focus(&mut desk, has.map(|at| apps[at].0.surface));
                }
                Step::Crash(at) => {
                    let at = usize::from(at);
                    let new = (App::new(&mut desk), BTreeSet::new());
                    desk.crash(std::mem::replace(&mut apps[at], new).0.c);
                    has = has.filter(|has| *has != at);
                }
                Step::Unplug(by) => {
                    let by = usize::from(by) - 1;
                    let new = typist(&mut desk);
                    desk.crash(std::mem::replace(&mut typists[by], new).c);
                }
            }
            for (at, (app, held)) in apps.iter_mut().enumerate() {
                believe(app, &mut desk, held);
                if has == Some(at) {
                    prop_assert!(held.is_superset(&real), "{held:?} {real:?}");
                } else {
                    prop_assert!(held.is_empty(), "{held:?}");
                }
            }
        }
        for k in real {
            key(&mut desk, SEAT, k, false);
        }
        for typist in typists {
            desk.crash(typist.c);
        }
        for (app, held) in &mut apps {
            believe(app, &mut desk, held);
            prop_assert!(held.is_empty(), "{held:?}");
        }
    }
}
