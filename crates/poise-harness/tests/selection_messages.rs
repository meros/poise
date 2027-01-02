//! Every message about the clipboard, the primary selection and a drag that apps get, in order, and each
//! mistake that ends an app with the error that it is told.
//!
//! Toolkits are sensitive to the order of `data_offer`, `offer`, `enter` and `action`, and to what comes
//! before or after the keyboard. The lists are in `told/`. `POISE_UPDATE_GOLDENS=1` writes them anew:
//! look at each line that changed.

use std::fmt::Write as _;
use std::os::fd::OwnedFd;

use poise_harness::HeadlessCompositor;
use poise_harness::common::{run, still_config};
use poise_harness::raw_client::{A, RawClient};
use poise_harness::wait::wait_for;

use super::shell_messages::script::compare;

#[path = "told/copies.rs"]
mod script;
use script::{ASK, App, CLIPBOARD, COPY, Desk, HTML, List, MOVE, PRIMARY, TEXT, copies};

const WLR: &str = "zwlr_data_control_manager_v1";
const EXT: &str = "ext_data_control_manager_v1";

fn desk() -> HeadlessCompositor {
    HeadlessCompositor::start_with_config(1280, 720, still_config())
}

impl Desk for HeadlessCompositor {
    fn connect(&self) -> RawClient {
        RawClient::connect(&self.wayland_socket)
    }

    fn focus_back(&self) {
        run(self, "focus left");
    }

    fn settled(&self) {
        for _ in 0..2 {
            let _ = self.inspect("dump");
        }
    }
}

/// Two apps with a window each, the second one with the keyboard.
fn two(comp: &HeadlessCompositor) -> (App, App) {
    let mut left = App::windowed(comp.connect(), "left");
    left.c.expect(left.keyboard, "enter");
    let mut right = App::windowed(comp.connect(), "right");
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

#[test]
fn a_copy_from_first_to_last() {
    compare("clipboard", &copies(&desk(), CLIPBOARD, 3));
}

#[test]
fn a_marked_text_from_first_to_last() {
    compare("primary", &copies(&desk(), PRIMARY, 1));
}

/// Two managers at once, one for each protocol, beside an app that copies and one that pastes.
#[test]
fn clipboard_managers_hear_all_that_is_copied() {
    let comp = desk();
    let mut list = List::default();
    let mut app = App::windowed(comp.connect(), "app");
    let keys = app.serial(app.keyboard, "enter");
    let (makes, device) = app.device(CLIPBOARD, 3, "device");
    let (makes_primary, primary) = app.device(PRIMARY, 1, "primary device");
    let source = app.source(makes, "copied", &[TEXT, HTML]);
    app.c
        .call(device, "set_selection", vec![A::O(source), A::U(keys)]);
    list.step("an app copies", &mut [&mut app]);

    let mut old = App::new(comp.connect(), "wlr");
    let (old_makes, old_device) = old.device(WLR, 2, "device");
    let mut new = App::new(comp.connect(), "ext");
    let (new_makes, new_device) = new.device(EXT, 1, "device");
    let mut first = App::new(comp.connect(), "wlr 1");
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
    comp.settled();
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
    comp.settled();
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
