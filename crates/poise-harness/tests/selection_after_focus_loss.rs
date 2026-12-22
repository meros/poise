//! A copy made just after the keyboard left: a screenshot tool (swaypplet's selector, grim and
//! slurp front-ends) hides its exclusive layer surface and then puts the shot on the clipboard
//! with the serial of the key or click that ended the selection. By then the keyboard is back on
//! the window underneath. Sway takes that copy; Poise must too, and must still refuse a client
//! that never had the keyboard.

use std::io::{Read, Write};
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use poise_harness::HeadlessCompositor;
use poise_harness::raw_client::{A, RawClient};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n not really a picture";

/// Which clipboard a test copies to.
#[derive(Clone, Copy)]
enum Board {
    Clipboard,
    Primary,
}

impl Board {
    fn manager(self) -> &'static str {
        match self {
            Self::Clipboard => "wl_data_device_manager",
            Self::Primary => "zwp_primary_selection_device_manager_v1",
        }
    }

    fn device(self, app: &mut RawClient) -> u32 {
        let manager = app.global(self.manager());
        let seat = app.global("wl_seat");
        let request = match self {
            Self::Clipboard => "get_data_device",
            Self::Primary => "get_device",
        };
        app.call(manager, request, vec![A::O(seat)])
    }

    fn offer(self, app: &mut RawClient, mime: &str) -> u32 {
        let manager = app.global(self.manager());
        let request = match self {
            Self::Clipboard => "create_data_source",
            Self::Primary => "create_source",
        };
        let source = app.call(manager, request, vec![]);
        app.call(source, "offer", vec![A::S(mime)]);
        source
    }
}

fn keyboard(app: &mut RawClient) -> u32 {
    let seat = app.global("wl_seat");
    app.call(seat, "get_keyboard", vec![])
}

fn settle(comp: &HeadlessCompositor, apps: &mut [&mut RawClient]) {
    for _ in 0..2 {
        for app in &mut *apps {
            app.roundtrip();
        }
        let _ = comp.run_command("poise_debug_dump");
    }
}

fn tap(comp: &HeadlessCompositor, key: u32) {
    for down in [1, 0] {
        let reply = comp.run_command(&format!("poise_key {key} {down}"));
        assert!(reply.contains("true"), "poise_key: {reply}");
    }
}

/// A full-screen overlay that takes the keyboard, like a region selector. Returns its surface.
fn selector(app: &mut RawClient) -> u32 {
    let shell = app.global("zwlr_layer_shell_v1");
    let surface = app.surface();
    let overlay = 3;
    let layer = app.call(
        shell,
        "get_layer_surface",
        vec![A::O(surface), A::O(0), A::U(overlay), A::S("selector")],
    );
    app.call(layer, "set_anchor", vec![A::U(15)]);
    app.call(layer, "set_keyboard_interactivity", vec![A::U(1)]);
    app.call(surface, "commit", vec![]);
    let serial = app.expect(layer, "configure").word(0);
    app.call(layer, "ack_configure", vec![A::U(serial)]);
    app.draw(surface, 640, 360, 0x4000_0000);
    app.roundtrip();
    surface
}

/// The offer `board` shows `paster` now, or 0.
fn current_offer(paster: &RawClient, device: u32) -> u32 {
    paster
        .of(device, "selection")
        .last()
        .map_or(0, |e| e.word(0))
}

/// Paste `mime` from `device`: `copier` answers the send on `source` with `bytes`.
fn paste(
    paster: &mut RawClient,
    device: u32,
    mime: &str,
    copier: &mut RawClient,
    source: u32,
    bytes: &[u8],
) -> Vec<u8> {
    let offer = current_offer(paster, device);
    assert_ne!(offer, 0, "the clipboard is empty");
    let types: Vec<String> = paster.of(offer, "offer").map(|e| e.text(0)).collect();
    assert!(types.iter().any(|t| t == mime), "offered: {types:?}");
    let (mut read, write) = UnixStream::pair().unwrap();
    paster.call(
        offer,
        "receive",
        vec![A::S(mime), A::Fd(OwnedFd::from(write))],
    );
    paster.roundtrip();
    let sent = copier.expect(source, "send");
    assert_eq!(sent.text(0), mime);
    {
        let poise_host::wire::Arg::Fd(fd) = sent.args[1].clone() else {
            panic!("no descriptor");
        };
        // SAFETY: `fd` is open until the end of this block.
        let fd = unsafe { BorrowedFd::borrow_raw(fd.as_raw_fd()) };
        let mut out = UnixStream::from(fd.try_clone_to_owned().unwrap());
        out.write_all(bytes).unwrap();
    }
    // The reader sees the end only once every copy of the write end is closed.
    drop(sent);
    copier.events.retain(|e| e.name != "send");
    let mut got = Vec::new();
    read.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    read.read_to_end(&mut got).unwrap();
    got
}

/// A tiled paster with the keyboard, then a selector that takes it, gets a key, and hides.
/// Returns (paster, its device, shooter, its device, the key's serial).
fn shot_then_hide(
    comp: &HeadlessCompositor,
    board: Board,
) -> (RawClient, u32, RawClient, u32, u32) {
    let mut paster = RawClient::connect(&comp.wayland_socket);
    let paste_keys = keyboard(&mut paster);
    let paste_device = board.device(&mut paster);
    paster.window("paster");
    paster.expect(paste_keys, "enter");

    let mut shooter = RawClient::connect(&comp.wayland_socket);
    let keys = keyboard(&mut shooter);
    let device = board.device(&mut shooter);
    let surface = selector(&mut shooter);
    shooter.expect(keys, "enter");
    tap(comp, 30);
    let serial = shooter.expect(keys, "key").word(0);

    // Hidden, not destroyed: GTK unmaps the window it may show again.
    shooter.call(surface, "attach", vec![A::O(0), A::I(0), A::I(0)]);
    shooter.call(surface, "commit", vec![]);
    settle(comp, &mut [&mut shooter, &mut paster]);
    assert!(
        paster.wait(|p| p.count(paste_keys, "enter") == 2),
        "the keyboard goes back to the window"
    );
    assert_eq!(shooter.count(keys, "leave"), 1);
    (paster, paste_device, shooter, device, serial)
}

fn copy_after_hide(board: Board) {
    let comp = HeadlessCompositor::start(640, 360);
    let (mut paster, paste_device, mut shooter, device, serial) = shot_then_hide(&comp, board);
    let source = board.offer(&mut shooter, "image/png");
    shooter.call(device, "set_selection", vec![A::O(source), A::U(serial)]);
    settle(&comp, &mut [&mut shooter, &mut paster]);
    let got = paste(
        &mut paster,
        paste_device,
        "image/png",
        &mut shooter,
        source,
        PNG,
    );
    assert_eq!(got, PNG);
    assert_eq!(shooter.count(source, "cancelled"), 0);
}

#[test]
fn a_copy_right_after_the_selector_hides_reaches_the_window() {
    copy_after_hide(Board::Clipboard);
}

#[test]
fn a_primary_copy_right_after_the_selector_hides_reaches_the_window() {
    copy_after_hide(Board::Primary);
}

#[test]
fn a_client_that_never_had_the_keyboard_cannot_copy() {
    let comp = HeadlessCompositor::start(640, 360);
    let board = Board::Clipboard;
    let (mut paster, paste_device, mut shooter, device, serial) = shot_then_hide(&comp, board);
    let source = board.offer(&mut shooter, "image/png");
    shooter.call(device, "set_selection", vec![A::O(source), A::U(serial)]);
    settle(&comp, &mut [&mut shooter, &mut paster]);
    let before = current_offer(&paster, paste_device);
    assert_ne!(before, 0);

    // A newer key, seen by the window only: the sneak guesses its serial.
    tap(&comp, 31);
    let mut sneak = RawClient::connect(&comp.wayland_socket);
    let sneak_device = board.device(&mut sneak);
    let guess = serial + 4;
    let theirs = board.offer(&mut sneak, "text/plain");
    sneak.call(
        sneak_device,
        "set_selection",
        vec![A::O(theirs), A::U(guess)],
    );
    settle(&comp, &mut [&mut sneak, &mut shooter, &mut paster]);

    assert_eq!(current_offer(&paster, paste_device), before, "unchanged");
    assert_eq!(shooter.count(source, "cancelled"), 0);
    let got = paste(
        &mut paster,
        paste_device,
        "image/png",
        &mut shooter,
        source,
        PNG,
    );
    assert_eq!(got, PNG);
}
