//! Two apps that copy, and the list of what they are told of it. As in `shell.rs`, nothing in here knows the
//! compositor.

use std::collections::HashMap;
use std::fmt::Write as _;

use fussy::client::{A, Event, RawClient, Window};

pub const TEXT: &str = "text/plain";
pub const HTML: &str = "text/html";
pub const COPY: u32 = 1;
pub const MOVE: u32 = 2;
pub const ASK: u32 = 4;

pub const CLIPBOARD: &str = "wl_data_device_manager";
pub const PRIMARY: &str = "zwp_primary_selection_device_manager_v1";
/// What the apps of this file ask of the compositor.
pub trait Desk {
    fn connect(&self) -> RawClient;
    /// The window that opened before the one with the keyboard gets it.
    fn focus_back(&self);
    /// Until what is on the screen is what the pointer meets.
    fn settled(&self);
}

/// An app and what it has of the clipboard.
pub struct App {
    pub name: &'static str,
    pub c: RawClient,
    pub keyboard: u32,
    pub pointer: u32,
    pub window: Option<Window>,
    /// What the lists call an object.
    pub names: HashMap<u32, String>,
    pub offers: u32,
}

impl App {
    pub fn new(mut c: RawClient, name: &'static str) -> Self {
        let seat = c.global("wl_seat");
        let pointer = c.call(seat, "get_pointer", vec![]);
        let keyboard = c.call(seat, "get_keyboard", vec![]);
        let names = [(pointer, "pointer"), (keyboard, "keyboard")];
        Self {
            name,
            c,
            keyboard,
            pointer,
            window: None,
            names: names.map(|(id, name)| (id, name.to_owned())).into(),
            offers: 0,
        }
    }

    pub fn windowed(c: RawClient, name: &'static str) -> Self {
        let mut app = Self::new(c, name);
        app.window = Some(app.c.window(name));
        app
    }

    pub fn named(&mut self, object: u32, name: &str) -> u32 {
        self.names.insert(object, name.into());
        object
    }

    /// The device of `global` in `version`, and the manager.
    pub fn device(&mut self, global: &str, version: u32, name: &str) -> (u32, u32) {
        let seat = self.c.global("wl_seat");
        let number = self.c.globals[global][0].0;
        let manager = self.c.bind(global, number, version);
        let request = match global {
            PRIMARY => "get_device",
            _ => "get_data_device",
        };
        let device = self.c.call(manager, request, vec![A::O(seat)]);
        (manager, self.named(device, name))
    }

    pub fn source(&mut self, manager: u32, name: &str, types: &[&str]) -> u32 {
        let request = match &*self.c.live()[&manager].0.name {
            PRIMARY => "create_source",
            _ => "create_data_source",
        };
        let source = self.c.call(manager, request, vec![]);
        for mime in types {
            self.c.call(source, "offer", vec![A::S(mime)]);
        }
        self.named(source, name)
    }

    /// The serial of the last `event` of `object`.
    pub fn serial(&mut self, object: u32, event: &str) -> u32 {
        self.c.expect(object, event);
        self.c.of(object, event).last().unwrap().word(0)
    }

    pub fn name_of(&self, object: u32) -> &str {
        match object {
            0 => "nothing",
            _ => self.names.get(&object).map_or("?", |n| n),
        }
    }

    pub fn line(&mut self, e: &Event) -> Option<String> {
        let of = self.names.get(&e.object)?.clone();
        let name = &*e.name;
        Some(match (&*e.interface, name) {
            (_, "data_offer") => {
                self.offers += 1;
                let offer = format!("offer {}", self.offers);
                self.names.insert(e.word(0), offer.clone());
                format!("{of}.{name} {offer}")
            }
            (_, "selection" | "primary_selection") => {
                format!("{of}.{name} {}", self.name_of(e.word(0)))
            }
            ("wl_data_device", "enter") => {
                let offer = self.name_of(e.word(4));
                format!("{of}.enter at {},{} {offer}", e.fixed(2), e.fixed(3))
            }
            ("wl_data_device", "motion") => format!("{of}.motion {},{}", e.fixed(1), e.fixed(2)),
            (_, "offer" | "send" | "target") => format!("{of}.{name} {:?}", e.text(0)),
            (_, "action" | "source_actions") => format!("{of}.{name} {}", actions(e.word(0))),
            ("wl_keyboard" | "wl_pointer", "enter" | "leave") => format!("{of}.{name}"),
            ("wl_keyboard" | "wl_pointer", _) => return None,
            _ => format!("{of}.{name}"),
        })
    }
}

pub fn actions(mask: u32) -> String {
    let all = [(COPY, "copy"), (MOVE, "move"), (ASK, "ask")];
    let set = all.iter().filter(|(bit, _)| mask & bit != 0);
    let set: Vec<_> = set.map(|(_, name)| *name).collect();
    if set.is_empty() {
        "none".into()
    } else {
        set.join(" ")
    }
}

/// What is done, and what each app is told after each step.
#[derive(Default)]
pub struct List(pub String);

impl List {
    /// `what` was done: note it, and what came of it.
    pub fn step(&mut self, what: &str, apps: &mut [&mut App]) {
        // What one is told can come from what another just asked for.
        for app in &mut *apps {
            app.c.roundtrip();
        }
        writeln!(self.0, "{what}").unwrap();
        for app in apps {
            app.c.roundtrip();
            for e in std::mem::take(&mut app.c.events) {
                if let Some(line) = app.line(&e) {
                    writeln!(self.0, "    {}: {line}", app.name).unwrap();
                }
            }
        }
    }
}

/// The clipboard (or the primary selection) of two apps, from the first copy to the last.
pub fn copies(desk: &dyn Desk, global: &str, newest: u32) -> String {
    let mut list = List::default();
    let mut left = App::windowed(desk.connect(), "left");
    let keys = left.serial(left.keyboard, "enter");
    let (makes, device) = left.device(global, newest, "device");
    list.step(
        "an app with the keyboard asks for its device",
        &mut [&mut left],
    );

    let first = left.source(makes, "first", &[TEXT, HTML]);
    let set = |app: &mut App, device, source, serial| {
        let args = vec![A::O(source), A::U(serial)];
        app.c.call(device, "set_selection", args);
    };
    set(&mut left, device, first, keys);
    list.step("it copies", &mut [&mut left]);
    set(&mut left, device, first, keys);
    list.step("it copies the same again", &mut [&mut left]);
    let (_, _) = left.device(global, newest, "second device");
    list.step("it asks for another device", &mut [&mut left]);

    let mut right = App::new(desk.connect(), "right");
    let (right_makes, right_device) = right.device(global, newest, "device");
    list.step(
        "another app asks for a device",
        &mut [&mut left, &mut right],
    );
    right.window = Some(right.c.window("right"));
    let right_keys = right.serial(right.keyboard, "enter");
    list.step("it gets the keyboard", &mut [&mut left, &mut right]);
    right.c.window("right too");
    desk.settled();
    list.step(
        "the keyboard goes to another window of it",
        &mut [&mut left, &mut right],
    );
    desk.focus_back();
    desk.focus_back();
    desk.settled();
    list.step(
        "it goes back to the first app",
        &mut [&mut left, &mut right],
    );

    let other = right.source(right_makes, "other", &[HTML]);
    set(&mut right, right_device, other, 1);
    list.step(
        "the other app copies with a number from long ago",
        &mut [&mut left, &mut right],
    );
    let other = right.source(right_makes, "late", &[HTML]);
    set(&mut right, right_device, other, right_keys);
    list.step(
        "the other app copies, just after it had the keyboard",
        &mut [&mut left, &mut right],
    );
    let plain = left.source(makes, "second", &[]);
    set(&mut left, device, plain, keys);
    list.step(
        "the first app copies nothing of any type",
        &mut [&mut left, &mut right],
    );
    set(&mut left, device, 0, keys);
    list.step("it empties the clipboard", &mut [&mut left, &mut right]);
    let third = left.source(makes, "third", &[TEXT]);
    set(&mut left, device, third, keys);
    list.step("it copies once more", &mut [&mut left, &mut right]);
    left.c.call(third, "destroy", vec![]);
    list.step("it takes that away", &mut [&mut left, &mut right]);
    list.0
}
