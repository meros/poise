//! What an X11 app copies reaches a Wayland app, and the other way, through xwayland-satellite. See
//! `xwayland.rs` for what it needs.

use std::io::Read as _;
use std::os::fd::{AsRawFd as _, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use poise_config::{PoiseConfig, XwaylandMode};
use poise_harness::HeadlessCompositor;
use poise_harness::raw_client::{A, RawClient};
use poise_harness::wait::{wait_for, wait_for_some};
use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    AtomEnum, ConnectionExt as _, EventMask, PropMode, SELECTION_NOTIFY_EVENT,
    SelectionNotifyEvent, Window,
};
use x11rb::wrapper::ConnectionExt as _;

use super::xwayland::{X11Client, xwayland_available};

const UTF8: &str = "text/plain;charset=utf-8";

/// The two places for what is copied, by their names on either side.
const PLACES: [(&str, &str, &str, &str); 2] = [
    (
        "CLIPBOARD",
        "wl_data_device_manager",
        "get_data_device",
        "create_data_source",
    ),
    (
        "PRIMARY",
        "zwp_primary_selection_device_manager_v1",
        "get_device",
        "create_source",
    ),
];

/// An X11 app that gives `text` to who asks. Returns whether somebody asked what there is.
fn give(x: &X11Client, text: &str) -> bool {
    let mut asked = false;
    while let Some(event) = x.conn.poll_for_event().unwrap() {
        let Event::SelectionRequest(ask) = event else {
            continue;
        };
        let property = if ask.target == x.atom("TARGETS") {
            asked = true;
            let all = [x.atom("TARGETS"), x.atom(UTF8)];
            x.conn
                .change_property32(
                    PropMode::REPLACE,
                    ask.requestor,
                    ask.property,
                    AtomEnum::ATOM,
                    &all,
                )
                .unwrap();
            ask.property
        } else if ask.target == x.atom(UTF8) {
            x.conn
                .change_property8(
                    PropMode::REPLACE,
                    ask.requestor,
                    ask.property,
                    ask.target,
                    text.as_bytes(),
                )
                .unwrap();
            ask.property
        } else {
            0
        };
        let answer = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: ask.time,
            requestor: ask.requestor,
            selection: ask.selection,
            target: ask.target,
            property,
        };
        x.conn
            .send_event(false, ask.requestor, EventMask::NO_EVENT, answer)
            .unwrap();
        x.conn.flush().unwrap();
    }
    asked
}

/// What came of the last question, if it was answered.
fn got(x: &X11Client, window: Window) -> Option<Vec<u8>> {
    while let Some(event) = x.conn.poll_for_event().unwrap() {
        if let Event::SelectionNotify(answer) = event {
            if answer.property == 0 {
                return None;
            }
            let held = x
                .conn
                .get_property(true, window, answer.property, AtomEnum::ANY, 0, 1000)
                .unwrap();
            return Some(held.reply().unwrap().value);
        }
    }
    None
}

fn press(comp: &HeadlessCompositor) {
    for state in [1, 0] {
        comp.run_command(&format!("poise_key 30 {state}"));
    }
}

#[test]
fn what_is_copied_goes_between_x11_and_wayland() {
    if !xwayland_available() {
        return;
    }
    let config = PoiseConfig {
        xwayland: XwaylandMode::Enable,
        ..PoiseConfig::default()
    };
    let comp = HeadlessCompositor::start_with_config(1280, 720, config);
    let status = comp.run_command("poise_xwayland");
    let status: serde_json::Value = serde_json::from_str(&status).unwrap();
    let display = status[0]["display"].as_str().expect("a display");
    let mut app = RawClient::connect(&comp.wayland_socket);
    let seat = app.global("wl_seat");
    let keyboard = app.call(seat, "get_keyboard", vec![]);
    let devices = PLACES.map(|(_, manager, get, _)| {
        let manager = app.global(manager);
        app.call(manager, get, vec![A::O(seat)])
    });
    app.window("wayland");

    let x = X11Client::connect(display);
    let window = x.open("x11", "X11", None, None);
    for ((place, manager, _, make), device) in PLACES.into_iter().zip(devices) {
        // The X11 app copies while it has the keyboard.
        comp.run_command("[class=\"X11\"] focus");
        assert!(
            x.wait_focus_in(window, Duration::from_secs(10)),
            "the focus"
        );
        // Without a key satellite copies with the number of the keyboard's `enter`, which Poise does
        // not take.
        press(&comp);
        let atom = x.atom(place);
        x.conn.set_selection_owner(window, atom, 0u32).unwrap();
        x.conn.flush().unwrap();
        wait_for("somebody to see the copy", || give(&x, "from X11"));
        comp.run_command("[title=\"wayland\"] focus");
        let offer = wait_for_some(&format!("{place} from X11"), || {
            give(&x, "from X11");
            app.roundtrip();
            let offer = app.of(device, "selection").last()?.word(0);
            let text = app.of(offer, "offer").any(|e| e.text(0) == UTF8);
            (offer != 0 && text).then_some(offer)
        });
        let (mut read, write) = UnixStream::pair().unwrap();
        let args = vec![A::S(UTF8), A::Fd(OwnedFd::from(write))];
        app.call(offer, "receive", args);
        app.roundtrip();
        read.set_nonblocking(true).unwrap();
        let mut text = Vec::new();
        wait_for_some("the text", || {
            give(&x, "from X11");
            read.read_to_end(&mut text).is_ok().then_some(())
        });
        assert_eq!(text, b"from X11", "{place}");

        // The Wayland app copies.
        app.events.clear();
        press(&comp);
        let serial = app.expect(keyboard, "key").word(0);
        let manager = app.global(manager);
        let source = app.call(manager, make, vec![]);
        app.call(source, "offer", vec![A::S(UTF8)]);
        let args = vec![A::O(source), A::U(serial)];
        app.call(device, "set_selection", args);
        app.roundtrip();
        comp.run_command("[class=\"X11\"] focus");
        assert!(
            x.wait_focus_in(window, Duration::from_secs(10)),
            "the focus"
        );
        let text = wait_for_some(&format!("{place} from Wayland"), || {
            let to = x.atom("GOT");
            x.conn
                .convert_selection(window, atom, x.atom("UTF8_STRING"), to, 0u32)
                .unwrap();
            x.conn.flush().unwrap();
            for _ in 0..20 {
                app.roundtrip();
                while let Some(i) = app.events.iter().position(|e| e.name == "send") {
                    let sent = app.events.remove(i);
                    let poise_host::wire::Arg::Fd(fd) = &sent.args[1] else {
                        panic!("no file");
                    };
                    // SAFETY: `fd` is open as long as `sent`.
                    let fd = unsafe { BorrowedFd::borrow_raw(fd.as_raw_fd()) };
                    let mut to = std::fs::File::from(fd.try_clone_to_owned().unwrap());
                    std::io::Write::write_all(&mut to, b"from Wayland").unwrap();
                }
                if let Some(text) = got(&x, window) {
                    return Some(text);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            None
        });
        assert_eq!(text, b"from Wayland", "{place}");
    }
}
