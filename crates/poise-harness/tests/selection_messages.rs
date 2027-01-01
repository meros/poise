//! Every message about the clipboard, the primary selection and a drag that apps get, in order, and each
//! mistake that ends an app with the error that it is told.
//!
//! Toolkits are sensitive to the order of `data_offer`, `offer`, `enter` and `action`, and to what comes
//! before or after the keyboard. The lists are in `told/`. `POISE_UPDATE_GOLDENS=1` writes them anew:
//! look at each line that changed.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::os::fd::OwnedFd;

use poise_harness::HeadlessCompositor;
use poise_harness::common::{run, still_config};
use poise_harness::raw_client::{A, Event, RawClient, Window};
use poise_harness::wait::wait_for;

use super::shell_messages::compare;

const TEXT: &str = "text/plain";
const HTML: &str = "text/html";
const COPY: u32 = 1;
const MOVE: u32 = 2;
const ASK: u32 = 4;

const CLIPBOARD: &str = "wl_data_device_manager";
const PRIMARY: &str = "zwp_primary_selection_device_manager_v1";
const WLR: &str = "zwlr_data_control_manager_v1";
const EXT: &str = "ext_data_control_manager_v1";

/// An app and what it has of the clipboard.
struct App {
    name: &'static str,
    c: RawClient,
    keyboard: u32,
    pointer: u32,
    window: Option<Window>,
    /// What the lists call an object.
    names: HashMap<u32, String>,
    offers: u32,
}

impl App {
    fn new(comp: &HeadlessCompositor, name: &'static str) -> Self {
        let mut c = RawClient::connect(&comp.wayland_socket);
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

    fn windowed(comp: &HeadlessCompositor, name: &'static str) -> Self {
        let mut app = Self::new(comp, name);
        app.window = Some(app.c.window(name));
        app
    }

    fn named(&mut self, object: u32, name: &str) -> u32 {
        self.names.insert(object, name.into());
        object
    }

    /// The device of `global` in `version`, and the manager.
    fn device(&mut self, global: &str, version: u32, name: &str) -> (u32, u32) {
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

    fn source(&mut self, manager: u32, name: &str, types: &[&str]) -> u32 {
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
    fn serial(&mut self, object: u32, event: &str) -> u32 {
        self.c.expect(object, event);
        self.c.of(object, event).last().unwrap().word(0)
    }

    fn name_of(&self, object: u32) -> &str {
        match object {
            0 => "nothing",
            _ => self.names.get(&object).map_or("?", |n| n),
        }
    }

    fn line(&mut self, e: &Event) -> Option<String> {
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

fn actions(mask: u32) -> String {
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
struct List(String);

impl List {
    /// `what` was done: note it, and what came of it.
    fn step(&mut self, what: &str, apps: &mut [&mut App]) {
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

fn desk() -> HeadlessCompositor {
    HeadlessCompositor::start_with_config(1280, 720, still_config())
}

/// Until what is on the screen is what the pointer meets.
fn settled(comp: &HeadlessCompositor) {
    for _ in 0..2 {
        let _ = comp.inspect("dump");
    }
}

/// Two apps with a window each, the second one with the keyboard.
fn two(comp: &HeadlessCompositor) -> (App, App) {
    let mut left = App::windowed(comp, "left");
    left.c.expect(left.keyboard, "enter");
    let mut right = App::windowed(comp, "right");
    right.c.expect(right.keyboard, "enter");
    left.c.expect(left.keyboard, "leave");
    // Until each is drawn in the half of the screen that is its now.
    let mut x = 1000;
    wait_for("the right window", || {
        left.c.roundtrip();
        x ^= 1;
        run(comp, &format!("poise_motion_abs {x} 360"));
        right.c.roundtrip();
        right.c.focus_of(right.pointer) == right.window.map(|w| w.surface)
    });
    (left, right)
}

/// The clipboard (or the primary selection) of two apps, from the first copy to the last.
fn copies(global: &str, newest: u32) -> String {
    let comp = desk();
    let mut list = List::default();
    let mut left = App::windowed(&comp, "left");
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

    let mut right = App::new(&comp, "right");
    let (right_makes, right_device) = right.device(global, newest, "device");
    list.step(
        "another app asks for a device",
        &mut [&mut left, &mut right],
    );
    right.window = Some(right.c.window("right"));
    let right_keys = right.serial(right.keyboard, "enter");
    list.step("it gets the keyboard", &mut [&mut left, &mut right]);
    right.c.window("right too");
    settled(&comp);
    list.step(
        "the keyboard goes to another window of it",
        &mut [&mut left, &mut right],
    );
    run(&comp, "focus left");
    run(&comp, "focus left");
    settled(&comp);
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

#[test]
fn a_copy_from_first_to_last() {
    compare("clipboard", &copies(CLIPBOARD, 3));
}

#[test]
fn a_marked_text_from_first_to_last() {
    compare("primary", &copies(PRIMARY, 1));
}

/// Two managers at once, one for each protocol, beside an app that copies and one that pastes.
#[test]
fn clipboard_managers_hear_all_that_is_copied() {
    let comp = desk();
    let mut list = List::default();
    let mut app = App::windowed(&comp, "app");
    let keys = app.serial(app.keyboard, "enter");
    let (makes, device) = app.device(CLIPBOARD, 3, "device");
    let (makes_primary, primary) = app.device(PRIMARY, 1, "primary device");
    let source = app.source(makes, "copied", &[TEXT, HTML]);
    app.c
        .call(device, "set_selection", vec![A::O(source), A::U(keys)]);
    list.step("an app copies", &mut [&mut app]);

    let mut old = App::new(&comp, "wlr");
    let (old_makes, old_device) = old.device(WLR, 2, "device");
    let mut new = App::new(&comp, "ext");
    let (new_makes, new_device) = new.device(EXT, 1, "device");
    let mut first = App::new(&comp, "wlr 1");
    first.device(WLR, 1, "device");
    let mut all = [&mut app, &mut old, &mut new, &mut first];
    list.step("three managers come", &mut all);

    let marked = app.source(makes_primary, "marked", &[TEXT]);
    app.c
        .call(primary, "set_selection", vec![A::O(marked), A::U(keys)]);
    let mut all = [&mut app, &mut old, &mut new, &mut first];
    list.step("the app marks text", &mut all);

    let kept = old.source(old_makes, "kept", &[HTML]);
    old.c.call(old_device, "set_selection", vec![A::O(kept)]);
    let mut all = [&mut app, &mut old, &mut new, &mut first];
    list.step("a manager puts something else there", &mut all);

    let kept = new.source(new_makes, "kept", &[TEXT]);
    new.c
        .call(new_device, "set_primary_selection", vec![A::O(kept)]);
    let mut all = [&mut app, &mut old, &mut new, &mut first];
    list.step("another one does so with the marked text", &mut all);

    new.c.call(new_device, "set_selection", vec![A::O(0)]);
    let mut all = [&mut app, &mut old, &mut new, &mut first];
    list.step("it empties the clipboard", &mut all);
    drop(new);
    let mut all = [&mut app, &mut old, &mut first];
    list.step("it ends, and with it what was marked", &mut all);
    let text = list.0;
    compare("clipboard_managers", &text);
}

/// The left app drags, and the right one is where it goes.
struct Drag {
    comp: HeadlessCompositor,
    list: List,
    left: App,
    right: App,
    makes: u32,
    from: u32,
    to: u32,
}

impl Drag {
    fn new(from: u32, to: u32) -> Self {
        let comp = desk();
        let (mut left, mut right) = two(&comp);
        let (makes, from) = left.device(CLIPBOARD, from, "device");
        let (_, to) = right.device(CLIPBOARD, to, "device");
        run(&comp, "poise_motion_abs 300 360");
        left.c.expect(left.pointer, "enter");
        for app in [&mut left, &mut right] {
            app.c.roundtrip();
            app.c.events.clear();
        }
        Self {
            comp,
            list: List::default(),
            left,
            right,
            makes,
            from,
            to,
        }
    }

    fn step(&mut self, what: &str) {
        self.list.step(what, &mut [&mut self.left, &mut self.right]);
    }

    fn press(&mut self) -> u32 {
        run(&self.comp, "poise_button 272 1");
        self.left.serial(self.left.pointer, "button")
    }

    /// `can`: the actions that the source names, if it does.
    fn begin(&mut self, can: Option<u32>) -> u32 {
        let serial = self.press();
        let source = self.left.source(self.makes, "source", &[TEXT, HTML]);
        if let Some(can) = can {
            self.left.c.call(source, "set_actions", vec![A::U(can)]);
        }
        self.start(source, serial);
        self.step("a drag begins");
        source
    }

    fn start(&mut self, source: u32, serial: u32) {
        let origin = self.left.window.unwrap().surface;
        let args = vec![A::O(source), A::O(origin), A::O(0), A::U(serial)];
        self.left.c.call(self.from, "start_drag", args);
    }

    fn go(&mut self, x: i32, what: &str) {
        run(&self.comp, &format!("poise_motion_abs {x} 360"));
        self.step(what);
    }

    fn over_right(&mut self) -> u32 {
        run(&self.comp, "poise_motion_abs 1000 360");
        self.right.c.roundtrip();
        let offer = self
            .right
            .c
            .of(self.to, "enter")
            .last()
            .map_or(0, |e| e.word(4));
        self.step("it is over the right app");
        assert_ne!(offer, 0, "{}", self.list.0);
        offer
    }

    fn accept(&mut self, offer: u32, mime: &str) {
        self.right
            .c
            .call(offer, "accept", vec![A::U(0), A::S(mime)]);
    }

    fn can(&mut self, offer: u32, all: u32, best: u32) {
        let args = vec![A::U(all), A::U(best)];
        self.right.c.call(offer, "set_actions", args);
    }

    fn receive(&mut self, offer: u32, mime: &str) {
        let file = tempfile::tempfile().expect("a file");
        let args = vec![A::S(mime), A::Fd(OwnedFd::from(file))];
        self.right.c.call(offer, "receive", args);
    }

    fn let_go(&mut self) {
        run(&self.comp, "poise_button 272 0");
        self.step("the button goes up");
    }
}

#[test]
fn a_drag_from_first_to_last() {
    let mut d = Drag::new(3, 3);
    d.begin(Some(COPY | MOVE));
    d.go(310, "it moves over its own app");
    d.go(320, "and on");
    let offer = d.over_right();
    d.accept(offer, HTML);
    d.step("the right app takes a type");
    d.accept(offer, "no/such");
    d.step("it takes a type that there is not");
    d.accept(offer, TEXT);
    d.can(offer, COPY | MOVE, MOVE);
    d.step("it takes another, and wants to move it");
    d.can(offer, COPY | MOVE, MOVE);
    d.step("it says so again");
    d.can(offer, COPY | ASK, ASK);
    d.step("it can copy or ask, and would ask");
    d.receive(offer, TEXT);
    d.step("it looks at what it is");
    d.go(1010, "the pointer moves");
    d.go(300, "it goes back");
    d.receive(offer, TEXT);
    d.can(offer, MOVE, MOVE);
    d.accept(offer, TEXT);
    d.step("the right app still asks for the old offer");
    let offer = d.over_right();
    d.accept(offer, TEXT);
    d.can(offer, MOVE, MOVE);
    d.step("it is taken, to be moved");
    d.let_go();
    d.receive(offer, TEXT);
    d.receive(offer, "no/such");
    d.step("the right app reads it, and a type that there is not");
    d.right.c.call(offer, "finish", vec![]);
    d.right.c.call(offer, "destroy", vec![]);
    d.step("it is done");
    d.go(1020, "the pointer moves");
    compare("drag", &d.list.0);
}

/// Each way for a drop to come to nothing, and what both hear then.
#[test]
fn drops_that_come_to_nothing() {
    type Act = fn(&mut Drag, u32);
    let cases: [(&str, Option<u32>, Act); 7] = [
        ("nobody took a type", Some(COPY), |d, offer| {
            d.can(offer, COPY, COPY);
        }),
        ("no type any more", Some(COPY), |d, offer| {
            d.accept(offer, TEXT);
            d.can(offer, COPY, COPY);
            d.accept(offer, "");
        }),
        ("no action", Some(COPY), |d, offer| d.accept(offer, TEXT)),
        ("no action that both can", Some(COPY), |d, offer| {
            d.accept(offer, TEXT);
            d.can(offer, MOVE, MOVE);
        }),
        ("the source names no action", None, |d, offer| {
            d.accept(offer, TEXT);
            d.can(offer, COPY, COPY);
        }),
        ("a drop that is not finished", Some(COPY), |d, offer| {
            d.accept(offer, TEXT);
            d.can(offer, COPY, COPY);
        }),
        (
            "a wish that is none of what it can",
            Some(COPY | MOVE),
            |d, offer| {
                d.accept(offer, TEXT);
                d.can(offer, COPY, MOVE);
            },
        ),
    ];
    let mut text = String::new();
    for (name, can, act) in cases {
        let mut d = Drag::new(3, 3);
        d.begin(can);
        let offer = d.over_right();
        act(&mut d, offer);
        d.step("the right app answers");
        d.let_go();
        d.right.c.call(offer, "destroy", vec![]);
        d.step("it lets go of the offer");
        writeln!(text, "# {name}\n{}", d.list.0).unwrap();
    }
    compare("drag_nothing", &text);
}

/// Before version 3 an app names no action, and cannot say that it is done.
#[test]
fn a_drag_between_old_and_new_apps() {
    let mut text = String::new();
    for (from, to) in [(3, 2), (2, 3), (1, 1)] {
        let mut d = Drag::new(from, to);
        d.begin((from >= 3).then_some(COPY | MOVE));
        let offer = d.over_right();
        d.accept(offer, TEXT);
        if to >= 3 {
            d.can(offer, COPY, COPY);
        }
        d.step("it is taken");
        d.let_go();
        d.receive(offer, TEXT);
        if to >= 3 {
            d.right.c.call(offer, "finish", vec![]);
        }
        d.right.c.call(offer, "destroy", vec![]);
        d.step("it is read, and done");
        writeln!(text, "# from version {from} to {to}\n{}", d.list.0).unwrap();
    }
    compare("drag_versions", &text);
}

/// The ends that nobody chose, and a drag that only its own app knows of.
#[test]
fn drags_that_end_early() {
    let mut text = String::new();
    let mut note = |name: &str, list: &List| writeln!(text, "# {name}\n{}", list.0).unwrap();

    let mut d = Drag::new(3, 3);
    d.begin(Some(COPY));
    let offer = d.over_right();
    d.accept(offer, TEXT);
    d.can(offer, COPY, COPY);
    d.step("it is taken");
    run(&d.comp, "poise_motion_abs 1000 360");
    let Drag {
        comp,
        mut list,
        mut left,
        right,
        ..
    } = d;
    drop(right);
    settled(&comp);
    list.step("the app under the pointer ends", &mut [&mut left]);
    run(&comp, "poise_button 272 0");
    list.step("the button goes up", &mut [&mut left]);
    note("the app that it goes to ends", &list);

    let mut d = Drag::new(3, 3);
    d.begin(Some(COPY));
    let offer = d.over_right();
    d.accept(offer, TEXT);
    d.can(offer, COPY, COPY);
    d.step("it is taken");
    d.let_go();
    let Drag {
        comp,
        mut list,
        left,
        mut right,
        ..
    } = d;
    drop(left);
    settled(&comp);
    let file = tempfile::tempfile().expect("a file");
    let args = vec![A::S(TEXT), A::Fd(OwnedFd::from(file))];
    right.c.call(offer, "receive", args);
    right.c.call(offer, "finish", vec![]);
    right.c.call(offer, "destroy", vec![]);
    list.step(
        "the app that it comes from ends, and it is read",
        &mut [&mut right],
    );
    note("the app that it comes from ends after the drop", &list);

    let mut d = Drag::new(3, 3);
    let source = d.begin(Some(COPY));
    d.over_right();
    d.left.c.call(source, "destroy", vec![]);
    d.step("its app calls it off");
    d.let_go();
    note("its app calls it off", &d.list);

    let mut d = Drag::new(3, 3);
    let serial = d.press();
    d.start(0, serial);
    d.step("a drag begins that only its own app knows of");
    d.go(310, "it moves over its own app");
    d.go(1000, "it is over the right app");
    d.go(300, "it goes back");
    d.let_go();
    note("without a source", &d.list);

    let mut d = Drag::new(3, 3);
    let serial = d.press();
    d.let_go();
    let source = d.left.source(d.makes, "source", &[TEXT]);
    d.start(source, serial);
    d.step("a drag is asked for when the button is up again");
    d.go(1000, "the pointer goes to the right app");
    note("too late", &d.list);

    let mut d = Drag::new(3, 3);
    d.begin(Some(COPY));
    let offer = d.over_right();
    d.accept(offer, TEXT);
    d.can(offer, COPY, COPY);
    d.step("it is taken");
    let mut locker = RawClient::connect(&d.comp.wayland_socket);
    let manager = locker.global("ext_session_lock_manager_v1");
    let lock = locker.call(manager, "lock", vec![]);
    locker.expect(lock, "locked");
    d.step("the screen locks");
    d.let_go();
    note("the screen locks", &d.list);
    compare("drag_ends", &text);
}

/// What an app does wrong, and the error that ends it.
#[test]
fn mistakes_with_what_is_copied_and_dragged() {
    type Act = fn(&mut Drag, u32, u32);
    let cases: [(&str, Act); 9] = [
        ("two wishes at once", |d, _, offer| {
            d.can(offer, COPY, COPY | MOVE)
        }),
        ("an action that there is not", |d, _, offer| {
            d.can(offer, 16, COPY)
        }),
        ("finish before the drop", |d, _, offer| {
            d.right.c.call(offer, "finish", vec![]);
        }),
        ("finish twice", |d, _, offer| {
            d.accept(offer, TEXT);
            d.can(offer, COPY, COPY);
            d.step("it is taken");
            d.let_go();
            d.right.c.call(offer, "finish", vec![]);
            d.right.c.call(offer, "finish", vec![]);
        }),
        ("finish after nothing came of it", |d, _, offer| {
            d.let_go();
            d.right.c.call(offer, "finish", vec![]);
        }),
        ("a type after the drop", |d, _, offer| {
            d.accept(offer, TEXT);
            d.can(offer, COPY, COPY);
            d.step("it is taken");
            d.let_go();
            d.accept(offer, HTML);
        }),
        ("actions of the source after the start", |d, source, _| {
            d.left.c.call(source, "set_actions", vec![A::U(MOVE)]);
        }),
        ("the source of a drag is copied too", |d, source, _| {
            let serial = d.left.serial(d.left.keyboard, "enter");
            let args = vec![A::O(source), A::U(serial)];
            d.left.c.call(d.from, "set_selection", args);
        }),
        ("an action of the source that there is not", |d, _, _| {
            let source = d.left.source(d.makes, "source", &[TEXT]);
            d.left.c.call(source, "set_actions", vec![A::U(16)]);
        }),
    ];
    let mut text = String::new();
    for (name, act) in cases {
        let mut d = Drag::new(3, 3);
        let source = d.begin(Some(COPY));
        let offer = d.over_right();
        if name == "the source of a drag is copied too" {
            run(&d.comp, "focus left");
        }
        act(&mut d, source, offer);
        for app in [&mut d.left, &mut d.right] {
            let goes_on = app.c.try_roundtrip();
            let end = app.c.error.clone().unwrap_or_else(|| "goes on".into());
            assert_eq!(goes_on, end == "goes on", "{name}");
            writeln!(text, "{name}, {}: {end}", app.name).unwrap();
        }
    }
    compare("selection_mistakes", &text);
}
