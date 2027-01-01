//! What two apps hear when one copies and the other pastes, or when something is dragged from one
//! to the other. Also for apps with an old version of the protocol.

use std::io::{Read as _, Write as _};
use std::os::fd::{AsRawFd as _, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use poise_harness::HeadlessCompositor;
use poise_harness::common::run;
use poise_harness::raw_client::{A, RawClient, Window};
use poise_harness::wait::wait_for;
use poise_host::wire::Arg;

const TEXT: &str = "text/plain";
const COPY: u32 = 1;

/// An app with one window, and what it needs to copy, paste, drag and drop.
struct App {
    c: RawClient,
    window: Window,
    manager: u32,
    device: u32,
    pointer: u32,
    keyboard: u32,
}

impl App {
    /// `version` is that of the clipboard and of dragging.
    fn new(comp: &HeadlessCompositor, title: &str, version: u32) -> Self {
        let mut c = RawClient::connect(&comp.wayland_socket);
        let seat = c.global("wl_seat");
        let pointer = c.call(seat, "get_pointer", vec![]);
        let keyboard = c.call(seat, "get_keyboard", vec![]);
        let (name, _) = c.globals["wl_data_device_manager"][0];
        let manager = c.bind("wl_data_device_manager", name, version);
        let device = c.call(manager, "get_data_device", vec![A::O(seat)]);
        let window = c.window(title);
        Self {
            c,
            window,
            manager,
            device,
            pointer,
            keyboard,
        }
    }

    fn source(&mut self) -> u32 {
        let source = self.c.call(self.manager, "create_data_source", vec![]);
        self.c.call(source, "offer", vec![A::S(TEXT)]);
        source
    }

    /// Copy with the serial of the last `enter` of the keyboard.
    fn copy(&mut self, source: u32) {
        let serial = self.c.expect(self.keyboard, "enter").word(0);
        let args = vec![A::O(source), A::U(serial)];
        self.c.call(self.device, "set_selection", args);
        self.c.roundtrip();
    }

    /// The offer in the last `event` of the clipboard; 0 is an empty one.
    fn offered(&mut self, event: &str) -> u32 {
        self.c.roundtrip();
        self.c.expect(self.device, event).word(0)
    }
}

/// Drag from the left window over the right one, with the `version` of the left app.
fn drag(comp: &HeadlessCompositor, left: &mut App, right: &mut App, version: u32) -> u32 {
    run(comp, "poise_motion_abs 300 360");
    run(comp, "poise_button 272 1");
    let serial = left.c.expect(left.pointer, "button").word(0);
    let source = left.source();
    if version >= 3 {
        left.c.call(source, "set_actions", vec![A::U(COPY)]);
    }
    let origin = left.window.surface;
    let args = vec![A::O(source), A::O(origin), A::O(0), A::U(serial)];
    left.c.call(left.device, "start_drag", args);
    left.c.roundtrip();
    // The window may still be on its way to its place.
    for x in 900..1100 {
        run(comp, &format!("poise_motion_abs {x} 360"));
        right.c.roundtrip();
        if right.c.count(right.device, "enter") > 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    source
}

/// Before version 3 an app names no action, and a drop is what it is.
#[test]
fn a_drop_works_between_old_and_new_apps() {
    for (from, to) in [(3, 3), (3, 2), (3, 1), (2, 3), (1, 1)] {
        let versions = format!("from version {from} to {to}");
        let comp = HeadlessCompositor::start(1280, 720);
        // Side by side.
        let mut source_app = App::new(&comp, "left", from);
        let mut target = App::new(&comp, "right", to);
        let source = drag(&comp, &mut source_app, &mut target, from);

        let enter = target.c.expect(target.device, "enter");
        let offer = enter.word(4);
        let args = vec![A::U(enter.word(0)), A::S(TEXT)];
        target.c.call(offer, "accept", args);
        target.c.roundtrip();
        source_app.c.roundtrip();
        let wanted = source_app.c.expect(source, "target").text(0);
        assert_eq!(wanted, TEXT, "{versions}");
        if to >= 3 {
            let args = vec![A::U(COPY), A::U(COPY)];
            target.c.call(offer, "set_actions", args);
        }
        target.c.roundtrip();
        run(&comp, "poise_button 272 0");
        target.c.roundtrip();
        assert_eq!(target.c.count(target.device, "drop"), 1, "{versions}");
        source_app.c.roundtrip();
        assert_eq!(source_app.c.count(source, "cancelled"), 0, "{versions}");

        let file = tempfile::tempfile().expect("a file");
        let args = vec![A::S(TEXT), A::Fd(file.into())];
        target.c.call(offer, "receive", args);
        target.c.roundtrip();
        source_app.c.expect(source, "send");
        if to >= 3 {
            target.c.call(offer, "finish", vec![]);
        }
        target.c.call(offer, "destroy", vec![]);
        target.c.roundtrip();
        source_app.c.roundtrip();
        let finished = source_app.c.count(source, "dnd_finished");
        assert_eq!(finished, usize::from(from >= 3), "{versions}");
    }
}

/// What is copied goes from app to app, and Poise only passes the file on. So one that ends in the middle
/// ends what the other reads, a slow reader holds up nobody, and however much it is, it arrives.
#[test]
fn an_app_that_ends_in_the_middle_of_a_paste_leaves_no_one_waiting() {
    for version in 1..=3 {
        let comp = HeadlessCompositor::start(1280, 720);
        let mut app = App::new(&comp, "app", version);
        let source = app.source();
        app.copy(source);
        let mut other = App::new(&comp, "other", version);
        let offer = other.offered("selection");
        let (mut read, write) = UnixStream::pair().unwrap();
        other
            .c
            .call(offer, "receive", vec![A::S(TEXT), A::Fd(write.into())]);
        other.c.roundtrip();
        let sent = app.c.expect(source, "send");
        let Arg::Fd(fd) = &sent.args[1] else {
            panic!("no file");
        };
        // SAFETY: `fd` is open as long as `sent`.
        let fd = unsafe { BorrowedFd::borrow_raw(fd.as_raw_fd()) };
        let mut to = UnixStream::from(fd.try_clone_to_owned().unwrap());
        let half = vec![7; 3_000_000];
        let writes = {
            let half = half.clone();
            std::thread::spawn(move || to.write_all(&half).unwrap())
        };
        // Nobody reads yet, and all goes on.
        other.c.roundtrip();
        app.c.roundtrip();
        let mut got = vec![0; half.len()];
        read.read_exact(&mut got).unwrap();
        writes.join().unwrap();
        assert_eq!(got, half);
        drop(sent);
        app.c.events.clear();
        drop(app);
        read.set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        assert_eq!(read.read(&mut got).unwrap(), 0, "version {version}");
        wait_for("the copy to be gone", || other.offered("selection") == 0);
    }
}

/// An app calls its drag off by taking the source away, or it ends in the middle of the drag.
#[test]
fn a_drag_ends_with_its_source() {
    for dies in [false, true] {
        let comp = HeadlessCompositor::start(1280, 720);
        let mut left = App::new(&comp, "left", 3);
        let mut right = App::new(&comp, "right", 3);
        let source = drag(&comp, &mut left, &mut right, 3);
        right.c.expect(right.device, "enter");
        if dies {
            drop(left);
        } else {
            left.c.call(source, "destroy", vec![]);
            left.c.roundtrip();
        }
        right.c.expect(right.device, "leave");
        assert_eq!(right.c.count(right.device, "drop"), 0);
        // The mouse is the apps' again.
        right.c.expect(right.pointer, "enter");
        run(&comp, "poise_button 272 0");
        run(&comp, "poise_button 272 1");
        right.c.expect(right.pointer, "button");
    }
}

/// GTK 3 copies the same thing again when another app reads it. Some apps take a new event for a
/// new clipboard, and stop reading.
#[test]
fn copying_the_same_thing_again_says_nothing() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut app = App::new(&comp, "app", 3);
    let source = app.source();
    app.copy(source);
    assert_ne!(app.offered("selection"), 0);
    let heard = app.c.count(app.device, "selection");
    app.copy(source);
    assert_eq!(app.c.count(app.device, "selection"), heard);
    assert_eq!(app.c.count(source, "cancelled"), 0);
    let source = app.source();
    app.copy(source);
    assert_eq!(app.c.count(app.device, "selection"), heard + 1);
}

/// A clipboard manager keeps what an app copied when that app closes: it has to hear of it.
#[test]
fn a_clipboard_is_empty_for_all_once_its_app_is_gone() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut app = App::new(&comp, "app", 3);
    let source = app.source();
    app.copy(source);
    let mut other = App::new(&comp, "other", 3);
    assert_ne!(other.offered("selection"), 0);

    let mut keeper = RawClient::connect(&comp.wayland_socket);
    let seat = keeper.global("wl_seat");
    let mut devices = Vec::new();
    for global in [
        "zwlr_data_control_manager_v1",
        "ext_data_control_manager_v1",
    ] {
        let manager = keeper.global(global);
        let device = keeper.call(manager, "get_data_device", vec![A::O(seat)]);
        assert_ne!(keeper.expect(device, "selection").word(0), 0, "{global}");
        devices.push((global, device));
    }
    // The app lives on, and only what it copied goes.
    app.c.call(source, "destroy", vec![]);
    app.c.roundtrip();
    assert_eq!(other.offered("selection"), 0);
    keeper.roundtrip();
    for (global, device) in devices {
        assert_eq!(keeper.expect(device, "selection").word(0), 0, "{global}");
    }
}
