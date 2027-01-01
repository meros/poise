//! `scanout-window CARD`: a fullscreen window whose picture can go straight to the screen.
//!
//! It draws 30 times a second into buffers of the card itself (dumb buffers, so any KMS driver
//! takes them), in a format with alpha, as Chrome and mpv do. A line on stdin says how:
//! - `opaque`: the opaque region covers the window. The pixels have alpha 0 all the same, so
//!   whatever reads their alpha shows black;
//! - `solid`: the same with alpha 1, for a picture that is drawn (a screenshot);
//! - `hole`: the region leaves a corner out;
//! - `video`: NV12, and nothing said about how it is coded;
//! - `video-601-full`: the same, and said to be BT.601 in full range;
//! - `half`: opaque, with buffers of half the size that a viewport enlarges;
//! - `window` and `fullscreen`: leave and enter fullscreen;
//! - `unseen`: opaque, and only a strip that its viewport cuts off ever changes;
//! - `note` and `no-note`: a small panel above everything comes and goes, as a notification or a
//!   volume display does.
//!
//! It keeps Chrome's rule: a picture counts as shown when the buffer of the one before it is back,
//! and no more than two wait for that. So a buffer that the screen never gives back stops it for good.
//!
//! Ends with stdin. `dev/run-vkms.sh` runs it on the virtual card.

use std::fs::File;
use std::io::BufRead;
use std::os::fd::{AsFd, BorrowedFd};
use std::path::Path;
use std::sync::mpsc::{TryRecvError, channel};
use std::time::Duration;

use poise_harness::raw_client::{A, RawClient};
use smithay::reexports::drm;
use smithay::reexports::drm::buffer::{Buffer as _, DrmFourcc};
use smithay::reexports::drm::control::Device as _;

struct Card(File);

impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}
impl drm::Device for Card {}
impl drm::control::Device for Card {}

/// Rows at the bottom of each buffer of `unseen` that its viewport leaves out.
const CUT_OFF: u32 = 8;

/// Green, a little different in each buffer.
const fn pixel(i: u32, solid: bool) -> u32 {
    let alpha = if solid { 0xff00_0000 } else { 0 };
    alpha | (0x0010_c020 + i * 8)
}

/// Three `wl_buffer`s of `w` x `h` in ARGB8888.
fn buffers(app: &mut RawClient, card: &Card, (w, h): (u32, u32), solid: bool) -> Vec<u32> {
    let dmabuf = app.global("zwp_linux_dmabuf_v1");
    (0..3)
        .map(|i| {
            let mut dumb = card
                .create_dumb_buffer((w, h), DrmFourcc::Argb8888, 32)
                .expect("dumb buffer");
            let stride = dumb.pitch();
            card.map_dumb_buffer(&mut dumb)
                .expect("map")
                .chunks_exact_mut(4)
                .for_each(|p| p.copy_from_slice(&pixel(i, solid).to_ne_bytes()));
            let flags = drm::CLOEXEC | drm::RDWR;
            let fd = card
                .buffer_to_prime_fd(dumb.handle(), flags)
                .expect("dmabuf");
            let params = app.call(dmabuf, "create_params", vec![]);
            let plane = vec![A::Fd(fd), A::U(0), A::U(0), A::U(stride), A::U(0), A::U(0)];
            app.call(params, "add", plane);
            let args = vec![
                A::I(w as i32),
                A::I(h as i32),
                A::U(DrmFourcc::Argb8888 as u32),
                A::U(0),
            ];
            let buffer = app.call(params, "create_immed", args);
            app.call(params, "destroy", vec![]);
            buffer
        })
        .collect()
}

/// Three `wl_buffer`s of `w` x `h` in NV12, each a grey of its own.
fn video_buffers(app: &mut RawClient, card: &Card, (w, h): (u32, u32)) -> Vec<u32> {
    let (w, h) = (w & !1, h & !1);
    let dmabuf = app.global("zwp_linux_dmabuf_v1");
    (0..3)
        .map(|i| {
            // Bytes: the rows of the brightness, and half as many of the colour.
            let mut dumb = card
                .create_dumb_buffer((w, h * 3 / 2), DrmFourcc::R8, 8)
                .expect("dumb buffer");
            let stride = dumb.pitch();
            let luma = (stride * h) as usize;
            let mut map = card.map_dumb_buffer(&mut dumb).expect("map");
            map[..luma].fill(100 + i * 8);
            map[luma..].fill(128);
            drop(map);
            let flags = drm::CLOEXEC | drm::RDWR;
            let fd = card
                .buffer_to_prime_fd(dumb.handle(), flags)
                .expect("dmabuf");
            let params = app.call(dmabuf, "create_params", vec![]);
            for (plane, offset) in [(0, 0), (1, stride * h)] {
                let fd = fd.try_clone().expect("dup");
                let (plane, offset) = (A::U(plane), A::U(offset));
                let args = vec![A::Fd(fd), plane, offset, A::U(stride), A::U(0), A::U(0)];
                app.call(params, "add", args);
            }
            let format = A::U(DrmFourcc::Nv12 as u32);
            let args = vec![A::I(w as i32), A::I(h as i32), format, A::U(0)];
            let buffer = app.call(params, "create_immed", args);
            app.call(params, "destroy", vec![]);
            buffer
        })
        .collect()
}

/// A blue panel in the corner of the screen, above everything. Its surface and its role.
fn note(app: &mut RawClient) -> (u32, u32) {
    const OVERLAY: u32 = 3;
    const TOP_RIGHT: u32 = 1 | 8;
    let shell = app.global("zwlr_layer_shell_v1");
    let surface = app.surface();
    let args = vec![A::O(surface), A::O(0), A::U(OVERLAY), A::S("note")];
    let role = app.call(shell, "get_layer_surface", args);
    app.call(role, "set_size", vec![A::U(200), A::U(100)]);
    app.call(role, "set_anchor", vec![A::U(TOP_RIGHT)]);
    app.call(surface, "commit", vec![]);
    app.expect(role, "configure");
    app.draw(surface, 200, 100, 0xff20_20ff);
    (surface, role)
}

fn main() {
    let card = std::env::args().nth(1).expect("usage: scanout-window CARD");
    let card = File::options().read(true).write(true).open(card);
    let card = Card(card.expect("the card"));
    let dir = std::env::var("XDG_RUNTIME_DIR").expect("XDG_RUNTIME_DIR");
    let name = std::env::var("WAYLAND_DISPLAY").expect("WAYLAND_DISPLAY");
    let mut app = RawClient::connect(&Path::new(&dir).join(name));
    let window = app.window("scanout");
    app.call(window.role, "set_fullscreen", vec![A::O(0)]);
    let viewporter = app.global("wp_viewporter");
    let view = app.call(viewporter, "get_viewport", vec![A::O(window.surface)]);
    let (line, lines) = channel();
    std::thread::spawn(move || {
        for l in std::io::stdin().lock().lines().map_while(Result::ok) {
            let _ = line.send(l);
        }
    });

    let mut how = "opaque".to_owned();
    let mut panel = None;
    let mut shown = (0, 0, false, false, false, false);
    // The buffers that are not back, oldest first. The last one is the newest.
    let mut out: Vec<u32> = Vec::new();
    let mut representation = None;
    let mut pictures = Vec::new();
    while !app.closed {
        match lines.try_recv() {
            Ok(l) if l == "window" => {
                app.call(window.role, "unset_fullscreen", vec![]);
            }
            Ok(l) if l == "fullscreen" => {
                app.call(window.role, "set_fullscreen", vec![A::O(0)]);
            }
            Ok(l) if l == "note" => panel = Some(note(&mut app)),
            Ok(l) if l == "no-note" => {
                if let Some((surface, role)) = panel.take() {
                    app.call(role, "destroy", vec![]);
                    app.call(surface, "destroy", vec![]);
                }
            }
            Ok(l) => how = l,
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => break,
        }
        let told = app.of(window.role, "configure").last();
        let (w, h) = told.map_or((0, 0), |e| (e.word(0), e.word(1)));
        let (w, h) = (w.max(64), h.max(64));
        let half = how == "half";
        let solid = how == "solid";
        let unseen = how == "unseen";
        let video = how.starts_with("video");
        if (how == "video-601-full") != representation.is_some() {
            if let Some(object) = representation.take() {
                app.call(object, "destroy", vec![]);
            } else {
                let manager = app.global("wp_color_representation_manager_v1");
                let object = app.call(manager, "get_surface", vec![A::O(window.surface)]);
                let coding = vec![A::U(4), A::U(1)];
                app.call(object, "set_coefficients_and_range", coding);
                representation = Some(object);
            }
        }
        // In order: one that stays away holds up all after it.
        while out.len() > 1 && app.count(out[0], "release") > 0 {
            out.remove(0);
        }
        if out.len() > 2 {
            app.idle(Duration::from_millis(33));
            continue;
        }
        if shown != (w, h, half, solid, video, unseen) {
            for b in pictures.drain(..) {
                app.call(b, "destroy", vec![]);
            }
            out.clear();
            let size = if half {
                (w / 2, h / 2)
            } else if unseen {
                (w, h + CUT_OFF)
            } else {
                (w, h)
            };
            pictures = if video {
                video_buffers(&mut app, &card, size)
            } else {
                buffers(&mut app, &card, size, solid)
            };
            shown = (w, h, half, solid, video, unseen);
            let source = if unseen {
                [0, 0, w as i32 * 256, h as i32 * 256]
            } else {
                [-256; 4]
            };
            app.call(view, "set_source", source.map(A::I).into());
        }
        let size = vec![A::I(w as i32), A::I(h as i32)];
        app.call(view, "set_destination", size);
        let compositor = app.global("wl_compositor");
        let region = app.call(compositor, "create_region", vec![]);
        let left_out = if how == "hole" { 40 } else { 0 };
        let covered = vec![A::I(0), A::I(0), A::I(w as i32), A::I(h as i32 - left_out)];
        app.call(region, "add", covered);
        app.call(window.surface, "set_opaque_region", vec![A::O(region)]);
        app.call(region, "destroy", vec![]);
        let free = pictures.iter().copied().find(|b| !out.contains(b));
        let picture = free.expect("one of three is free");
        app.events
            .retain(|e| !(e.object == picture && e.name == "release"));
        out.push(picture);
        let at = vec![A::O(picture), A::I(0), A::I(0)];
        app.call(window.surface, "attach", at);
        let (top, rows) = if unseen { (h, CUT_OFF) } else { (0, h) };
        let changed = vec![A::I(0), A::I(top as i32), A::I(w as i32), A::I(rows as i32)];
        app.call(window.surface, "damage_buffer", changed);
        app.call(window.surface, "commit", vec![]);
        app.idle(Duration::from_millis(33));
    }
    if let Some(err) = &app.error {
        eprintln!("disconnected: {err}");
        std::process::exit(1);
    }
}
