//! The clipboard, the primary selection and clipboard managers.

use std::io::{Read as _, Write as _};
use std::os::unix::net::UnixStream;

use fussy::client::{A, RawClient};
use poise_types::SurfaceId;
use poise_wayland::Serial;

use crate::support::Desk;

const TEXT: &str = "text/plain";

/// The names of a protocol: its manager, and the requests for a source and a device.
struct Names(&'static str, &'static str, &'static str);

const CLIPBOARD: Names = Names(
    "wl_data_device_manager",
    "create_data_source",
    "get_data_device",
);
const PRIMARY: Names = Names(
    "zwp_primary_selection_device_manager_v1",
    "create_source",
    "get_device",
);
const EXT: Names = Names(
    "ext_data_control_manager_v1",
    "create_data_source",
    "get_data_device",
);
const WLR: Names = Names(
    "zwlr_data_control_manager_v1",
    "create_data_source",
    "get_data_device",
);

/// An app with a device of one protocol.
struct App {
    c: RawClient,
    surface: SurfaceId,
    names: Names,
    manager: u32,
    device: u32,
}

impl App {
    fn new(desk: &mut Desk, names: Names) -> Self {
        let mut c = desk.app();
        let id = desk.last_app();
        let manager = c.global(names.0);
        let seat = c.global("wl_seat");
        let device = c.call(manager, names.2, vec![A::O(seat)]);
        let surface = c.surface();
        desk.roundtrip(&mut c);
        Self {
            c,
            surface: desk.number(&id, surface),
            names,
            manager,
            device,
        }
    }

    fn source(&mut self, types: &[&str]) -> u32 {
        let source = self.c.call(self.manager, self.names.1, vec![]);
        for mime in types {
            self.c.call(source, "offer", vec![A::S(mime)]);
        }
        source
    }

    /// With the keyboard's number.
    fn copy(&mut self, desk: &mut Desk, source: u32, serial: Serial) {
        let args = vec![A::O(source), A::U(serial.raw())];
        self.c.call(self.device, "set_selection", args);
        desk.roundtrip(&mut self.c);
    }

    fn manage(&mut self, desk: &mut Desk, request: &str, source: u32) {
        self.c.call(self.device, request, vec![A::O(source)]);
        desk.roundtrip(&mut self.c);
    }

    /// The offers that it was told of by `event`, in order. 0: there is nothing.
    fn told(&mut self, desk: &mut Desk, event: &str) -> Vec<u32> {
        desk.roundtrip(&mut self.c);
        self.c.of(self.device, event).map(|e| e.word(0)).collect()
    }

    /// The types of `offer`.
    fn types(&self, offer: u32) -> Vec<String> {
        self.c.of(offer, "offer").map(|e| e.text(0)).collect()
    }
}

/// Returns the number of something that the app does with the keyboard.
fn focus(desk: &mut Desk, app: Option<&App>) -> Serial {
    let surface = app.map(|app| app.surface);
    (desk.host.clients).focus_keyboard(surface, desk.host.now);
    Serial::next()
}

/// What `app` copied as `source` gets to who has `offer`, if it does.
fn paste(desk: &mut Desk, from: (&mut App, u32), to: (&mut App, u32), mime: &str) -> bool {
    let (mut read, write) = UnixStream::pair().unwrap();
    let args = vec![A::S(mime), A::Fd(write.into())];
    to.0.c.call(to.1, "receive", args);
    desk.roundtrip(&mut to.0.c);
    desk.roundtrip(&mut from.0.c);
    let sent = from
        .0
        .c
        .events
        .iter()
        .position(|e| e.object == from.1 && e.name == "send");
    if let Some(at) = sent {
        let event = from.0.c.events.remove(at);
        assert_eq!(event.text(0), mime);
        UnixStream::from(event.file(1)).write_all(b"it").unwrap();
    }
    let mut got = String::new();
    read.read_to_string(&mut got).unwrap();
    assert_eq!(got == "it", sent.is_some());
    sent.is_some()
}

#[test]
fn who_gets_the_keyboard_hears_what_was_copied_and_reads_it() {
    for names in [CLIPBOARD, PRIMARY] {
        let again = || Names(names.0, names.1, names.2);
        let mut desk = Desk::new();
        let (mut one, mut two) = (App::new(&mut desk, again()), App::new(&mut desk, again()));
        let keys = focus(&mut desk, Some(&one));
        assert_eq!(one.told(&mut desk, "selection"), [0]);
        let source = one.source(&[TEXT, "text/html"]);
        one.copy(&mut desk, source, keys);
        assert_eq!(one.told(&mut desk, "selection").len(), 2, "its own copy");
        assert!(two.told(&mut desk, "selection").is_empty(), "no keyboard");

        focus(&mut desk, Some(&two));
        let offer = two.told(&mut desk, "selection")[0];
        assert_eq!(two.types(offer), [TEXT, "text/html"]);
        assert!(paste(
            &mut desk,
            (&mut one, source),
            (&mut two, offer),
            TEXT
        ));
        assert!(!paste(
            &mut desk,
            (&mut one, source),
            (&mut two, offer),
            "image/png"
        ));

        // The source goes: nothing is there, and the offer gives nothing.
        one.c.call(source, "destroy", vec![]);
        desk.roundtrip(&mut one.c);
        assert_eq!(two.told(&mut desk, "selection"), [offer, 0]);
        assert!(!paste(
            &mut desk,
            (&mut one, source),
            (&mut two, offer),
            TEXT
        ));
    }
}

#[test]
fn the_end_of_an_app_is_the_end_of_what_it_copied() {
    let mut desk = Desk::new();
    let (mut one, mut two) = (
        App::new(&mut desk, CLIPBOARD),
        App::new(&mut desk, CLIPBOARD),
    );
    let mut manager = App::new(&mut desk, EXT);
    let keys = focus(&mut desk, Some(&one));
    let source = one.source(&[TEXT]);
    one.copy(&mut desk, source, keys);
    focus(&mut desk, Some(&two));
    desk.crash(one.c);
    assert_eq!(two.told(&mut desk, "selection").len(), 2);
    assert_eq!(two.told(&mut desk, "selection")[1], 0);
    assert_eq!(manager.told(&mut desk, "selection").last(), Some(&0));
}

/// A later copy takes the place of the one before, whose app is told.
#[test]
fn the_newest_copy_counts() {
    let mut desk = Desk::new();
    let mut app = App::new(&mut desk, CLIPBOARD);
    let mut before = App::new(&mut desk, CLIPBOARD);
    let first = focus(&mut desk, Some(&before));
    let second = focus(&mut desk, Some(&app));
    let (a, b, c) = (
        before.source(&[TEXT]),
        app.source(&[TEXT]),
        app.source(&[TEXT]),
    );
    app.copy(&mut desk, b, second);
    before.copy(&mut desk, a, first);
    assert_eq!(app.c.count(b, "cancelled"), 0, "the older one came late");
    app.copy(&mut desk, b, second);
    assert_eq!(app.told(&mut desk, "selection").len(), 2, "the same again");
    app.copy(&mut desk, c, second);
    assert_eq!(app.c.count(b, "cancelled"), 1);
    app.copy(&mut desk, 0, second);
    assert_eq!(app.c.count(c, "cancelled"), 1);
    assert_eq!(app.told(&mut desk, "selection").last(), Some(&0));
}

#[test]
fn only_who_had_the_keyboard_copies() {
    let mut desk = Desk::new();
    let (mut one, mut two) = (
        App::new(&mut desk, CLIPBOARD),
        App::new(&mut desk, CLIPBOARD),
    );
    let keys = focus(&mut desk, Some(&one));
    let theirs = two.source(&[TEXT]);
    two.copy(&mut desk, theirs, keys);
    focus(&mut desk, Some(&two));
    assert_eq!(two.told(&mut desk, "selection"), [0]);
    // A number from before, by who lost the keyboard a moment ago.
    let source = one.source(&[TEXT]);
    one.copy(&mut desk, source, keys);
    assert_eq!(two.told(&mut desk, "selection").len(), 2);
    // It may not empty the clipboard, though.
    one.copy(&mut desk, 0, keys);
    assert_eq!(two.told(&mut desk, "selection").len(), 2);
    desk.host.now += 60_000;
    let late = one.source(&[TEXT]);
    one.copy(&mut desk, late, keys);
    assert_eq!(two.told(&mut desk, "selection").len(), 2);
}

/// A device that an app with the keyboard asks for late hears of a copy that is there already.
#[test]
fn a_late_device_hears_what_is_there() {
    let mut desk = Desk::new();
    let mut app = App::new(&mut desk, CLIPBOARD);
    let keys = focus(&mut desk, Some(&app));
    let seat = app.c.global("wl_seat");
    let empty = app.c.call(app.manager, "get_data_device", vec![A::O(seat)]);
    let source = app.source(&[TEXT]);
    app.copy(&mut desk, source, keys);
    let late = app.c.call(app.manager, "get_data_device", vec![A::O(seat)]);
    desk.roundtrip(&mut app.c);
    assert_eq!(app.c.count(empty, "selection"), 1);
    assert_eq!(app.c.count(late, "selection"), 1);
}

#[test]
fn managers_read_and_copy_without_the_keyboard() {
    for names in [EXT, WLR] {
        let mut desk = Desk::new();
        let (mut app, mut marks) = (App::new(&mut desk, CLIPBOARD), App::new(&mut desk, PRIMARY));
        let mut manager = App::new(&mut desk, names);
        for event in ["selection", "primary_selection"] {
            assert_eq!(manager.told(&mut desk, event), [0], "it knows at once");
        }
        let keys = focus(&mut desk, Some(&app));
        let source = app.source(&[TEXT]);
        app.copy(&mut desk, source, keys);
        let offer = manager.told(&mut desk, "selection")[1];
        assert!(paste(
            &mut desk,
            (&mut app, source),
            (&mut manager, offer),
            TEXT
        ));
        assert_eq!(manager.told(&mut desk, "primary_selection").len(), 1);

        focus(&mut desk, Some(&marks));
        let marked = manager.source(&[TEXT]);
        manager.manage(&mut desk, "set_primary_selection", marked);
        let offer = marks.told(&mut desk, "selection")[1];
        assert!(paste(
            &mut desk,
            (&mut manager, marked),
            (&mut marks, offer),
            TEXT
        ));
        let kept = manager.source(&["text/html"]);
        manager.manage(&mut desk, "set_selection", kept);
        desk.roundtrip(&mut app.c);
        assert_eq!(app.c.count(source, "cancelled"), 1);
        manager.manage(&mut desk, "set_selection", 0);
        assert_eq!(manager.c.count(kept, "cancelled"), 1);
        assert_eq!(manager.told(&mut desk, "selection").last(), Some(&0));
    }
}

/// The first `zwlr_data_control_v1` knows no primary selection, and would take it for a mistake.
#[test]
fn an_old_manager_hears_of_the_clipboard_only() {
    let mut desk = Desk::new();
    let mut c = desk.app();
    let (name, _) = c.globals["zwlr_data_control_manager_v1"][0];
    let manager = c.bind("zwlr_data_control_manager_v1", name, 1);
    let seat = c.global("wl_seat");
    let device = c.call(manager, "get_data_device", vec![A::O(seat)]);
    desk.roundtrip(&mut c);
    assert_eq!(c.count(device, "selection"), 1);
    assert_eq!(c.count(device, "primary_selection"), 0);
}

#[test]
fn nothing_is_left_of_an_app() {
    let mut desk = Desk::new();
    for names in [CLIPBOARD, PRIMARY, EXT, WLR] {
        let mut app = App::new(&mut desk, names);
        app.source(&[TEXT]);
        desk.roundtrip(&mut app.c);
        desk.crash(app.c);
    }
    desk.is_as_new();
}
