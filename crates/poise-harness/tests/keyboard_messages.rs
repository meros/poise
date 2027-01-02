//! Every message about keys, text fields and input methods that apps get, in order.
//!
//! Toolkits and input methods rely on the order of `leave`, `enter` and what comes with them: fcitx5 once
//! chased the keyboard for ever. The lists are in `told/`, as in `selection_messages.rs`.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::os::unix::fs::FileExt as _;

use poise_config::FocusFollowsMouse;
use poise_harness::HeadlessCompositor;
use poise_harness::common::{run, still_config};
use poise_harness::raw_client::{A, Event, RawClient, Window};
use poise_harness::wait::poll_for;
use xkbcommon::xkb;

use super::shell_messages::script::compare;

const A_KEY: u32 = 30;
const S_KEY: u32 = 31;
const SHIFT: u32 = 42;
const SUPER: u32 = 125;

struct App {
    name: &'static str,
    c: RawClient,
    seat: u32,
    windows: Vec<Window>,
    /// What the lists call an object.
    names: HashMap<u32, String>,
}

impl App {
    fn new(comp: &HeadlessCompositor, name: &'static str) -> Self {
        let mut c = RawClient::connect(&comp.wayland_socket);
        let seat = c.global("wl_seat");
        Self {
            name,
            c,
            seat,
            windows: Vec::new(),
            names: HashMap::new(),
        }
    }

    fn open(&mut self, title: &str) {
        let window = self.c.window(title);
        self.named(window.surface, title);
        self.windows.push(window);
    }

    fn named(&mut self, object: u32, name: &str) -> u32 {
        self.names.insert(object, name.into());
        object
    }

    /// What `request` of `global` gives for the seat.
    fn ask(&mut self, global: &str, request: &str, name: &str) -> u32 {
        let seat = self.seat;
        let manager = match global {
            "wl_seat" => seat,
            _ => self.c.global(global),
        };
        let args = match global {
            "wl_seat" => vec![],
            _ => vec![A::O(seat)],
        };
        let object = self.c.call(manager, request, args);
        self.named(object, name)
    }

    fn keyboard(&mut self, name: &str) -> u32 {
        self.ask("wl_seat", "get_keyboard", name)
    }

    fn clipboard(&mut self) {
        self.ask("wl_data_device_manager", "get_data_device", "clipboard");
    }

    fn field(&mut self, name: &str) -> u32 {
        self.ask("zwp_text_input_manager_v3", "get_text_input", name)
    }

    fn says(&mut self, object: u32, requests: &[(&str, Vec<A<'_>>)]) {
        for (request, args) in requests {
            let args = args.iter().map(same).collect();
            self.c.call(object, request, args);
        }
    }

    fn line(&mut self, e: &Event) -> Option<String> {
        if e.interface == "wl_callback" {
            return None;
        }
        let of = self.names.get(&e.object)?;
        let name = |id| self.names.get(&id).map_or("?", |n| n);
        let says = match (&*e.interface, &*e.name) {
            ("wl_keyboard", "enter") => format!("{} {:?}", name(e.word(1)), e.list(2)),
            ("wl_keyboard", "leave") => name(e.word(1)).into(),
            ("wl_keyboard", "key") => format!("{} {}", e.word(2), e.word(3)),
            ("zwp_input_method_keyboard_grab_v2", "key") => {
                format!("{} {}", e.word(2), e.word(3))
            }
            ("wl_keyboard" | "zwp_input_method_keyboard_grab_v2", "modifiers") => {
                let all: Vec<_> = (1..5).map(|i| e.word(i).to_string()).collect();
                all.join(" ")
            }
            ("wl_keyboard" | "zwp_input_method_keyboard_grab_v2", "repeat_info") => {
                format!("{} {}", e.word(0), e.word(1))
            }
            ("wl_keyboard" | "zwp_input_method_keyboard_grab_v2", "keymap") => {
                format!("of {}", layouts(e))
            }
            ("zwp_text_input_v3", "enter" | "leave") => name(e.word(0)).into(),
            ("zwp_text_input_v3", "preedit_string") => {
                format!("{:?} {} {}", e.text(0), e.int(1), e.int(2))
            }
            ("zwp_text_input_v3", "commit_string") => format!("{:?}", e.text(0)),
            ("zwp_text_input_v3", "delete_surrounding_text") => {
                format!("{} {}", e.word(0), e.word(1))
            }
            ("zwp_text_input_v3", "done") => e.word(0).to_string(),
            ("zwp_input_method_v2", "surrounding_text") => {
                format!("{:?} {} {}", e.text(0), e.word(1), e.word(2))
            }
            ("zwp_input_method_v2", "text_change_cause") => e.word(0).to_string(),
            ("zwp_input_method_v2", "content_type") => format!("{} {}", e.word(0), e.word(1)),
            ("zwp_input_popup_surface_v2", "text_input_rectangle") => {
                let all: Vec<_> = (0..4).map(|i| e.int(i).to_string()).collect();
                all.join(" ")
            }
            _ => String::new(),
        };
        let line = format!("{of}.{} {says}", e.name);
        Some(line.trim_end().to_owned())
    }
}

fn same<'a>(arg: &A<'a>) -> A<'a> {
    match arg {
        A::U(n) => A::U(*n),
        A::I(n) => A::I(*n),
        A::O(n) => A::O(*n),
        A::S(s) => A::S(s),
        _ => unreachable!("not used here"),
    }
}

fn read_keymap(e: &Event) -> String {
    let mut text = vec![0; e.word(2) as usize];
    let file = std::fs::File::from(e.file(1));
    file.read_exact_at(&mut text, 0).expect("the keymap");
    assert_eq!(text.pop(), Some(0));
    String::from_utf8(text).expect("text")
}

fn layouts(e: &Event) -> String {
    let keymap = xkb::Keymap::new_from_string(
        &xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
        read_keymap(e),
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    );
    let keymap = keymap.expect("a keymap");
    keymap.layouts().collect::<Vec<_>>().join(", ")
}

/// What is done, and what each app is told after each step.
struct List {
    comp: HeadlessCompositor,
    text: String,
}

impl List {
    fn start() -> Self {
        let mut config = still_config();
        config.focus_follows_mouse = FocusFollowsMouse::No;
        Self {
            comp: HeadlessCompositor::start_with_config(1000, 1000, config),
            text: String::new(),
        }
    }

    /// `what` was done: note it, and what came of it.
    fn step(&mut self, what: &str, apps: &mut [&mut App]) {
        // What one is told can come from what another just asked for.
        for app in &mut *apps {
            app.c.roundtrip();
        }
        writeln!(self.text, "{what}").unwrap();
        for app in apps {
            app.c.roundtrip();
            for e in std::mem::take(&mut app.c.events) {
                if let Some(line) = app.line(&e) {
                    writeln!(self.text, "    {}: {line}", app.name).unwrap();
                }
            }
        }
    }

    fn key(&mut self, key: u32, down: bool, apps: &mut [&mut App]) {
        run(&self.comp, &format!("poise_key {key} {}", u32::from(down)));
        let what = if down { "down" } else { "up" };
        self.step(&format!("key {key} {what}"), apps);
    }

    fn command(&mut self, command: &str, apps: &mut [&mut App]) {
        run(&self.comp, command);
        self.step(command, apps);
    }
}

#[test]
fn keys_from_first_to_last() {
    let mut list = List::start();
    let mut left = App::new(&list.comp, "left");
    left.keyboard("keyboard");
    left.keyboard("second keyboard");
    left.clipboard();
    list.step("an app asks for the keyboard", &mut [&mut left]);
    left.open("window");
    list.step("it opens a window", &mut [&mut left]);
    for (key, down) in [
        (SHIFT, true),
        (A_KEY, true),
        (A_KEY, false),
        (SHIFT, false),
        (A_KEY, true),
    ] {
        list.key(key, down, &mut [&mut left]);
    }

    let mut right = App::new(&list.comp, "right");
    right.keyboard("keyboard");
    right.clipboard();
    right.open("window");
    let mut both = [&mut left, &mut right];
    list.step("another app opens a window", &mut both);
    list.key(S_KEY, true, &mut both);
    list.key(A_KEY, false, &mut both);
    list.command("focus left", &mut both);
    list.key(S_KEY, false, &mut both);
    list.key(SHIFT, true, &mut both);
    list.command("focus right", &mut both);
    list.key(SHIFT, false, &mut both);

    // The workspace is empty, and the key that went there is none of theirs.
    list.key(SUPER, true, &mut both);
    list.key(3, true, &mut both);
    list.key(3, false, &mut both);
    list.key(SUPER, false, &mut both);
    list.command("workspace 2", &mut both);
    list.key(A_KEY, true, &mut both);
    list.command("workspace 1", &mut both);
    list.key(A_KEY, false, &mut both);

    list.key(A_KEY, true, &mut both);
    list.command("input type:keyboard xkb_layout \"us,se\"", &mut both);
    list.key(A_KEY, false, &mut both);
    list.command("input type:keyboard xkb_switch_layout 1", &mut both);
    list.key(A_KEY, true, &mut both);
    list.key(A_KEY, false, &mut both);
    list.command("input type:keyboard repeat_rate 30", &mut both);
    compare("keys", &list.text);
}

#[test]
fn a_virtual_keyboard_from_first_to_last() {
    let mut list = List::start();
    let mut app = App::new(&list.comp, "app");
    let keyboard = app.keyboard("keyboard");
    app.open("window");
    let map = read_keymap(&app.c.expect(keyboard, "keymap"));
    list.step("an app has the keyboard", &mut [&mut app]);
    let mut typer = App::new(&list.comp, "typer");
    let global = "zwp_virtual_keyboard_manager_v1";
    let hands = {
        let manager = typer.c.global(global);
        let seat = typer.seat;
        typer
            .c
            .call(manager, "create_virtual_keyboard", vec![A::O(seat)])
    };
    let file = tempfile::tempfile().expect("a file");
    file.write_all_at(map.as_bytes(), 0).expect("written");
    let args = vec![A::U(1), A::Fd(file.into()), A::U(map.len() as u32)];
    typer.c.call(hands, "keymap", args);
    let mut both = [&mut app, &mut typer];
    list.step("a virtual keyboard comes", &mut both);
    for (what, request, args) in [
        ("it types", "key", [1, A_KEY, 1].as_slice()),
        ("it lets go", "key", &[2, A_KEY, 0]),
        ("it holds shift", "modifiers", &[1, 0, 0, 0]),
        ("it types once more", "key", &[3, S_KEY, 1]),
    ] {
        let args = args.iter().map(|n| A::U(*n)).collect();
        both[1].c.call(hands, request, args);
        list.step(what, &mut both);
    }
    list.key(A_KEY, true, &mut both);
    list.key(A_KEY, false, &mut both);
    both[1].c.call(hands, "destroy", vec![]);
    list.step("it ends with a key held", &mut both);
    compare("virtual_keyboard", &list.text);
}

#[test]
fn an_input_method_from_first_to_last() {
    let mut list = List::start();
    let mut mail = App::new(&list.comp, "mail");
    mail.keyboard("keyboard");
    mail.clipboard();
    let field = mail.field("field");
    mail.open("window");
    let mut all = [&mut mail];
    list.step("an app with a text field", &mut all);
    let enable = [
        ("enable", vec![]),
        ("set_surrounding_text", vec![A::S("some"), A::I(4), A::I(2)]),
        ("set_text_change_cause", vec![A::U(0)]),
        ("set_content_type", vec![A::U(3), A::U(9)]),
        (
            "set_cursor_rectangle",
            vec![A::I(100), A::I(50), A::I(2), A::I(20)],
        ),
        ("commit", vec![]),
    ];
    all[0].says(field, &enable);
    list.step("it turns it on before anybody can type into it", &mut all);

    let mut ime = App::new(&list.comp, "method");
    let method = ime.ask(
        "zwp_input_method_manager_v2",
        "get_input_method",
        "input method",
    );
    let mut all = [&mut mail, &mut ime];
    list.step("an input method comes", &mut all);
    all[0].says(field, &enable);
    list.step("the field is turned on", &mut all);
    let keys = all[1].c.call(method, "grab_keyboard", vec![]);
    all[1].named(keys, "keys");
    let picture = all[1].c.surface();
    let popup = all[1]
        .c
        .call(method, "get_input_popup_surface", vec![A::O(picture)]);
    all[1].named(popup, "popup");
    all[1].c.draw(picture, 80, 40, 0xffff_0000);
    list.step("the input method takes the keys", &mut all);
    list.key(A_KEY, true, &mut all);
    let writes = [
        ("set_preedit_string", vec![A::S("あ"), A::I(0), A::I(3)]),
        ("commit", vec![A::U(1)]),
    ];
    all[1].says(method, &writes);
    list.step("it shows what it makes of the key", &mut all);
    list.key(A_KEY, false, &mut all);
    list.key(SHIFT, true, &mut all);
    list.key(SHIFT, false, &mut all);
    let writes = [
        ("delete_surrounding_text", vec![A::U(2), A::U(0)]),
        ("commit_string", vec![A::S("亜")]),
        ("commit", vec![A::U(1)]),
    ];
    all[1].says(method, &writes);
    list.step("it writes", &mut all);
    let old = [
        ("commit_string", vec![A::S("late")]),
        ("commit", vec![A::U(0)]),
    ];
    all[1].says(method, &old);
    list.step("it writes for what was before", &mut all);
    let moved = [
        (
            "set_cursor_rectangle",
            vec![A::I(120), A::I(50), A::I(2), A::I(20)],
        ),
        ("commit", vec![]),
    ];
    all[0].says(field, &moved);
    list.step("the text cursor moves", &mut all);

    // Another app, without a text field and then with one.
    let mut chat = App::new(&list.comp, "chat");
    chat.keyboard("keyboard");
    chat.clipboard();
    chat.open("window");
    let mut all = [&mut mail, &mut chat, &mut ime];
    list.step("another app opens a window", &mut all);
    list.key(A_KEY, true, &mut all);
    let other = all[1].field("field");
    all[1].field("unused field");
    list.step("it makes two text fields", &mut all);
    all[1].says(other, &enable);
    list.step("it turns one on", &mut all);
    all[0].says(field, &enable);
    list.step("so does the app without the keyboard", &mut all);
    list.command("focus left", &mut all);
    list.key(A_KEY, false, &mut all);
    all[0].says(field, &enable);
    list.step("the field is turned on again", &mut all);
    let off = [("disable", vec![]), ("commit", vec![])];
    all[0].says(field, &off);
    list.step("it is turned off", &mut all);
    all[0].says(field, &enable);
    list.step("and on", &mut all);
    all[0].c.call(field, "destroy", vec![]);
    list.step("the field goes", &mut all);

    list.command("focus right", &mut all);
    all[1].says(other, &enable);
    list.step("the other field is on", &mut all);
    all[2].c.call(keys, "release", vec![]);
    list.step("the input method gives the keys back", &mut all);
    list.key(A_KEY, true, &mut all);
    list.key(A_KEY, false, &mut all);
    let keys = all[2].c.call(method, "grab_keyboard", vec![]);
    all[2].named(keys, "new keys");
    list.step("it takes them again", &mut all);
    list.key(A_KEY, true, &mut all);
    drop(ime);
    let mut all = [&mut mail, &mut chat];
    list.step("it dies with a key held", &mut all);
    list.key(A_KEY, false, &mut all);
    list.key(S_KEY, true, &mut all);
    list.key(S_KEY, false, &mut all);
    compare("input_method", &list.text);
}

#[test]
fn an_app_takes_the_shortcuts() {
    let mut list = List::start();
    let mut app = App::new(&list.comp, "app");
    app.keyboard("keyboard");
    app.open("window");
    app.open("other window");
    let inhibit = |app: &mut App, window: usize, name: &str| {
        let manager = app.c.global("zwp_keyboard_shortcuts_inhibit_manager_v1");
        let args = vec![A::O(app.windows[window].surface), A::O(app.seat)];
        let inhibitor = app.c.call(manager, "inhibit_shortcuts", args);
        app.named(inhibitor, name)
    };
    let first = inhibit(&mut app, 0, "inhibitor");
    list.step("for the window without the keyboard", &mut [&mut app]);
    list.command("focus left", &mut [&mut app]);
    inhibit(&mut app, 1, "other inhibitor");
    list.step("and for the other one", &mut [&mut app]);
    list.command("focus right", &mut [&mut app]);
    list.command("focus left", &mut [&mut app]);
    list.key(SUPER, true, &mut [&mut app]);
    list.key(3, true, &mut [&mut app]);
    list.key(3, false, &mut [&mut app]);
    list.key(SUPER, false, &mut [&mut app]);
    app.c.call(first, "destroy", vec![]);
    list.step("it gives them back", &mut [&mut app]);
    let again = inhibit(&mut app, 0, "third inhibitor");
    list.step("it takes them once more", &mut [&mut app]);
    let window = app.windows[0];
    app.c.close_window(window);
    list.step("its window goes", &mut [&mut app]);
    app.c.call(again, "destroy", vec![]);
    list.step("and then the inhibitor", &mut [&mut app]);
    inhibit(&mut app, 1, "one too many");
    assert!(!app.c.try_roundtrip());
    let error = app.c.error.clone().expect("a reason");
    writeln!(list.text, "twice for one window\n    {error}").unwrap();
    compare("shortcuts", &list.text);
}

/// What to choose from shows below the text cursor, and follows it.
#[test]
fn the_popup_of_an_input_method_is_at_the_text_cursor() {
    let comp = HeadlessCompositor::start_with_gles(1000, 1000, still_config(), false);
    let mut mail = App::new(&comp, "mail");
    let field = mail.field("field");
    mail.open("window");
    let surface = mail.windows[0].surface;
    let mut ime = App::new(&comp, "method");
    let method = ime.ask("zwp_input_method_manager_v2", "get_input_method", "method");
    ime.c.roundtrip();
    mail.c.expect(field, "enter");
    mail.c.draw(surface, 1000, 1000, 0xff00_00ff);
    let picture = ime.c.surface();
    let args = vec![A::O(picture)];
    ime.c.call(method, "get_input_popup_surface", args);
    ime.c.draw(picture, 80, 40, 0xffff_0000);
    ime.c.roundtrip();
    // Below it, above it at the lower edge, and gone with the field. The window begins at 6, 6.
    for (place, want) in [
        ((300, 200), Some((306, 226))),
        ((500, 970), Some((506, 936))),
        ((300, 200), None),
    ] {
        let on = want.is_some();
        let place = vec![A::I(place.0), A::I(place.1), A::I(2), A::I(20)];
        mail.says(
            field,
            &[
                (if on { "enable" } else { "disable" }, vec![]),
                ("set_cursor_rectangle", place),
                ("commit", vec![]),
            ],
        );
        mail.c.roundtrip();
        let red = || {
            let frame = comp.capture();
            let at = |i: usize| (i as u32 % 1000, i as u32 / 1000);
            let mut pixels = frame.data.chunks_exact(4);
            pixels.position(|p| p[0] > 200 && p[2] < 60).map(at)
        };
        let mut seen = None;
        let there = poll_for(|| {
            seen = red();
            (seen == want).then_some(())
        });
        assert!(there.is_some(), "{seen:?} and not {want:?}");
    }
}
