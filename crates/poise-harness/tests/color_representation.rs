//! `wp_color_representation_v1`: what is offered and refused, and that a video has the colours that
//! its app means, also after a crash.
//!
//! The buffers are udmabufs, which the software renderers read. Without `/dev/udmabuf` the tests that
//! look at the screen say that they did not run.

use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::{Duration, Instant};

use poise_harness::hosted::HostedDesk;
use poise_harness::raw_client::{A, RawClient, Window};
use smithay::backend::allocator::Fourcc;

const MANAGER: &str = "wp_color_representation_manager_v1";
// Of the protocol.
const IDENTITY: u32 = 1;
const BT709: u32 = 2;
const FCC: u32 = 3;
const BT601: u32 = 4;
const BT2020: u32 = 6;
const FULL: u32 = 1;
const LIMITED: u32 = 2;

const SCREEN: (i32, i32) = (1280, 720);

fn gles_desk() -> HostedDesk {
    HostedDesk::start_with(&["--probation", "0"], &["--gles"])
}

/// A `wl_buffer` as large as the screen. Without `memory` nothing can draw it, which
/// is enough to commit it.
fn dmabuf(app: &mut RawClient, memory: Option<OwnedFd>, format: Fourcc) -> u32 {
    let (w, h) = SCREEN;
    let fd = memory.unwrap_or_else(|| memfd(LEN));
    let manager = app.global("zwp_linux_dmabuf_v1");
    let params = app.call(manager, "create_params", vec![]);
    let planes = match format {
        Fourcc::Nv12 => vec![(0, w), (w * h, w)],
        Fourcc::P010 => vec![(0, w * 2), (w * h * 2, w * 2)],
        _ => vec![(0, w * 4)],
    };
    for (i, (offset, stride)) in planes.into_iter().enumerate() {
        let fd = fd.try_clone().unwrap();
        let plane = vec![
            A::Fd(fd),
            A::U(i as u32),
            A::U(offset as u32),
            A::U(stride as u32),
            A::U(0),
            A::U(0),
        ];
        app.call(params, "add", plane);
    }
    let args = vec![A::I(w), A::I(h), A::U(format as u32), A::U(0)];
    let buffer = app.call(params, "create_immed", args);
    app.call(params, "destroy", vec![]);
    buffer
}

/// Enough for a screen in every format.
const LEN: usize = (SCREEN.0 * SCREEN.1 * 4) as usize;

fn memfd(len: usize) -> OwnedFd {
    // SAFETY: the name is a C string, and the new descriptor belongs to nobody else.
    unsafe {
        let flags = libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING;
        let fd = libc::memfd_create(c"dmabuf".as_ptr(), flags);
        assert!(fd >= 0, "no memory file");
        assert_eq!(libc::ftruncate(fd, len as i64), 0);
        assert_eq!(libc::fcntl(fd, libc::F_ADD_SEALS, libc::F_SEAL_SHRINK), 0);
        OwnedFd::from_raw_fd(fd)
    }
}

/// Memory with a screen of NV12 or P010 in the colour [`CODES`], as a dmabuf. The left half is black.
fn video(format: Fourcc) -> Option<OwnedFd> {
    #[repr(C)]
    struct Create {
        memfd: u32,
        flags: u32,
        offset: u64,
        size: u64,
    }
    /// `UDMABUF_CREATE`: `_IOW('u', 0x42, 24 bytes)`.
    const CREATE: u32 = 0x4018_7542;
    let device = match File::options().write(true).open("/dev/udmabuf") {
        Ok(device) => device,
        Err(err) => {
            eprintln!("NOT RUN: no /dev/udmabuf: {err}");
            return None;
        }
    };
    let len = LEN.next_multiple_of(4096);
    let memfd = memfd(len);
    let [y, cb, cr] = CODES;
    let half = SCREEN.0 as usize / 2;
    let luma = [vec![16; half], vec![y; half]].concat();
    let chroma = [vec![128; half], [cb, cr].repeat(half / 2)].concat();
    let rows = SCREEN.1 as usize;
    let mut bytes = [luma.repeat(rows), chroma.repeat(rows / 2)].concat();
    if format == Fourcc::P010 {
        // Ten bits at the top of sixteen.
        bytes = bytes.iter().flat_map(|b| [0, *b]).collect();
    }
    let file = File::from(memfd);
    std::os::unix::fs::FileExt::write_all_at(&file, &bytes, 0).expect("write");
    let create = Create {
        memfd: file.as_raw_fd() as u32,
        flags: 1,
        offset: 0,
        size: len as u64,
    };
    // SAFETY: the kernel reads `create` and returns a new descriptor.
    unsafe {
        let fd = libc::ioctl(device.as_raw_fd(), CREATE as libc::Ioctl, &raw const create);
        assert!(fd >= 0, "udmabuf: {}", std::io::Error::last_os_error());
        Some(OwnedFd::from_raw_fd(fd))
    }
}

fn representation(app: &mut RawClient, surface: u32) -> u32 {
    let manager = app.global(MANAGER);
    app.call(manager, "get_surface", vec![A::O(surface)])
}

fn say(app: &mut RawClient, object: u32, matrix: u32, range: u32) {
    let args = vec![A::U(matrix), A::U(range)];
    app.call(object, "set_coefficients_and_range", args);
}

fn show(app: &mut RawClient, surface: u32, buffer: u32) {
    app.call(surface, "attach", vec![A::O(buffer), A::I(0), A::I(0)]);
    let all = vec![A::I(0), A::I(0), A::I(SCREEN.0), A::I(SCREEN.1)];
    app.call(surface, "damage_buffer", all);
    app.call(surface, "commit", vec![]);
}

#[test]
fn what_is_offered() {
    let desk = HostedDesk::start();
    let mut app = RawClient::connect(&desk.wayland_socket);
    let manager = app.global(MANAGER);
    app.expect(manager, "done");
    let modes: Vec<u32> = app
        .of(manager, "supported_alpha_mode")
        .map(|e| e.word(0))
        .collect();
    assert_eq!(modes, [0], "premultiplied after encoding, and nothing else");
    let pairs: Vec<(u32, u32)> = app
        .of(manager, "supported_coefficients_and_ranges")
        .map(|e| (e.word(0), e.word(1)))
        .collect();
    let mut want = vec![(IDENTITY, FULL)];
    for matrix in [BT601, BT709, BT2020] {
        want.extend([(matrix, LIMITED), (matrix, FULL)]);
    }
    assert_eq!(pairs, want);
}

/// Runs `act` in a new app, and says how Poise disconnected it.
fn error_of(desk: &HostedDesk, act: impl FnOnce(&mut RawClient, Window)) -> Option<String> {
    let mut app = RawClient::connect(&desk.wayland_socket);
    let window = app.window("app");
    act(&mut app, window);
    app.try_roundtrip();
    app.error
}

#[test]
fn what_is_refused() {
    let desk = gles_desk();
    let object = "wp_color_representation_surface_v1";
    let refused = |interface: &str, code: u32, act: &dyn Fn(&mut RawClient, Window)| {
        let error = error_of(&desk, act).expect("an error");
        let want = format!("{interface} error {code}:");
        assert!(error.starts_with(&want), "{error}, not {want}");
    };
    refused(object, 2, &|app, w| {
        let object = representation(app, w.surface);
        say(app, object, FCC, LIMITED);
    });
    refused(object, 2, &|app, w| {
        let object = representation(app, w.surface);
        say(app, object, IDENTITY, LIMITED);
    });
    refused(object, 1, &|app, w| {
        let object = representation(app, w.surface);
        app.call(object, "set_alpha_mode", vec![A::U(2)]);
    });
    refused(object, 5, &|app, w| {
        let object = representation(app, w.surface);
        app.call(object, "set_chroma_location", vec![A::U(9)]);
    });
    refused(object, 4, &|app, _| {
        let surface = app.surface();
        let object = representation(app, surface);
        app.call(surface, "destroy", vec![]);
        say(app, object, BT709, LIMITED);
    });
    refused(MANAGER, 1, &|app, w| {
        representation(app, w.surface);
        representation(app, w.surface);
    });
    // The window shows RGB: with the buffer it has, and with a new one.
    refused(object, 3, &|app, w| {
        let object = representation(app, w.surface);
        say(app, object, BT709, LIMITED);
        app.call(w.surface, "commit", vec![]);
    });
    refused(object, 3, &|app, w| {
        let object = representation(app, w.surface);
        say(app, object, BT709, LIMITED);
        let buffer = dmabuf(app, None, Fourcc::Xrgb8888);
        show(app, w.surface, buffer);
    });
    refused(object, 3, &|app, w| {
        let object = representation(app, w.surface);
        say(app, object, IDENTITY, FULL);
        let buffer = dmabuf(app, None, Fourcc::Nv12);
        show(app, w.surface, buffer);
    });
}

#[test]
fn what_is_allowed() {
    let desk = gles_desk();
    let error = error_of(&desk, |app, w| {
        // As mpv does on each change: a new object right after the old one, with one commit.
        let old = representation(app, w.surface);
        say(app, old, IDENTITY, FULL);
        app.call(w.surface, "commit", vec![]);
        app.call(old, "destroy", vec![]);
        let object = representation(app, w.surface);
        say(app, object, BT2020, FULL);
        app.call(object, "set_alpha_mode", vec![A::U(0)]);
        app.call(object, "set_chroma_location", vec![A::U(1)]);
        let video = dmabuf(app, None, Fourcc::Nv12);
        show(app, w.surface, video);
        // Back to RGB: nothing is said any more.
        app.call(object, "destroy", vec![]);
        app.draw(w.surface, 100, 100, 0xffff_ffff);
        // Said before there is anything to show, and after the window is hidden.
        let object = representation(app, w.surface);
        say(app, object, BT709, FULL);
        app.call(w.surface, "attach", vec![A::O(0), A::I(0), A::I(0)]);
        app.call(w.surface, "commit", vec![]);
        let early = app.surface();
        let object = representation(app, early);
        say(app, object, BT709, FULL);
        app.call(early, "commit", vec![]);
        app.call(early, "destroy", vec![]);
        app.call(object, "destroy", vec![]);
    });
    assert_eq!(error, None);
}

/// The middle of the right half of the screen becomes `want`.
fn expect_color(desk: &HostedDesk, app: &mut RawClient, want: [u8; 3], when: &str) {
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        app.roundtrip();
        let have = desk.picture().map(|p| {
            let at = (p.height / 2 * p.width + p.width * 3 / 4) as usize * 4;
            [p.data[at], p.data[at + 1], p.data[at + 2]]
        });
        if have.is_some_and(|h| h.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 3)) {
            return;
        }
        assert!(Instant::now() < until, "{when}: {have:?}, not {want:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The same numbers in each coding. What they mean is worked out by hand from the standards.
const CODES: [u8; 3] = [120, 90, 170];
const AS_709_NARROW: [u8; 3] = [196, 107, 41];
const AS_601_NARROW: [u8; 3] = [188, 102, 44];
const AS_601_FULL: [u8; 3] = [179, 103, 53];
const AS_2020_NARROW: [u8; 3] = [192, 101, 40];

#[test]
fn a_video_has_the_colors_that_its_app_means() {
    say_and_see(&["--gles"]);
}

#[test]
fn a_video_has_the_colors_that_its_app_means_with_vulkan() {
    say_and_see(&["--gles", "--vulkan"]);
}

fn say_and_see(renderer: &[&str]) {
    let Some(memory) = video(Fourcc::Nv12) else {
        return;
    };
    let desk = HostedDesk::start_with(&["--probation", "0"], renderer);
    let mut app = RawClient::connect(&desk.wayland_socket);
    let w = app.window("video");
    let buffer = dmabuf(&mut app, Some(memory), Fourcc::Nv12);
    show(&mut app, w.surface, buffer);
    expect_color(&desk, &mut app, AS_709_NARROW, "nothing said");

    let object = representation(&mut app, w.surface);
    say(&mut app, object, BT601, FULL);
    app.roundtrip();
    expect_color(&desk, &mut app, AS_709_NARROW, "said and not committed");
    // The buffer stays, and what it means changes.
    app.call(w.surface, "commit", vec![]);
    expect_color(&desk, &mut app, AS_601_FULL, "committed");

    // Said before a crash, and kept, as is what was said without a commit.
    say(&mut app, object, BT601, LIMITED);
    app.roundtrip();
    for _ in 0..2 {
        desk.kill_and_wait();
        expect_color(&desk, &mut app, AS_601_FULL, "after a crash");
    }
    app.call(w.surface, "commit", vec![]);
    expect_color(&desk, &mut app, AS_601_NARROW, "committed after a crash");
    say(&mut app, object, BT2020, LIMITED);
    show(&mut app, w.surface, buffer);
    expect_color(&desk, &mut app, AS_2020_NARROW, "with a buffer");

    app.call(object, "destroy", vec![]);
    app.roundtrip();
    expect_color(&desk, &mut app, AS_2020_NARROW, "destroyed, not committed");
    app.call(w.surface, "commit", vec![]);
    expect_color(&desk, &mut app, AS_709_NARROW, "nothing said any more");
    assert_eq!(app.error, None);
}

/// A video wallpaper: ten bits on the background layer, of which a viewport shows a part, larger.
#[test]
fn a_video_on_a_layer_has_its_colors_too() {
    let Some(memory) = video(Fourcc::P010) else {
        return;
    };
    let desk = gles_desk();
    let mut app = RawClient::connect(&desk.wayland_socket);
    let shell = app.global("zwlr_layer_shell_v1");
    let surface = app.surface();
    let args = vec![A::O(surface), A::O(0), A::U(0), A::S("wallpaper")];
    let role = app.call(shell, "get_layer_surface", args);
    app.call(role, "set_anchor", vec![A::U(1 | 2 | 4 | 8)]);
    app.call(role, "set_exclusive_zone", vec![A::I(-1)]);
    app.call(surface, "commit", vec![]);
    app.expect(role, "configure");
    let (w, h) = SCREEN;
    let viewporter = app.global("wp_viewporter");
    let viewport = app.call(viewporter, "get_viewport", vec![A::O(surface)]);
    // The coloured half in all of the screen: its left half would be black otherwise.
    let (left, top) = (f64::from(w) / 2.0, 0.0);
    let (wide, high) = (f64::from(w) / 2.0, f64::from(h));
    let part = vec![A::F(left), A::F(top), A::F(wide), A::F(high)];
    app.call(viewport, "set_source", part);
    app.call(viewport, "set_destination", vec![A::I(w), A::I(h)]);
    let object = representation(&mut app, surface);
    say(&mut app, object, BT2020, LIMITED);
    let buffer = dmabuf(&mut app, Some(memory), Fourcc::P010);
    show(&mut app, surface, buffer);
    expect_color(&desk, &mut app, AS_2020_NARROW, "on the background");
    let picture = desk.picture().expect("a picture");
    let left = (h / 2 * w + w / 8) as usize * 4;
    let near = |a: u8, b: u8| a.abs_diff(b) <= 3;
    let have = &picture.data[left..left + 3];
    assert!(
        have.iter().zip(AS_2020_NARROW).all(|(a, b)| near(*a, b)),
        "the viewport cuts off the black half: {have:?}"
    );
    say(&mut app, object, BT601, LIMITED);
    app.call(surface, "commit", vec![]);
    expect_color(&desk, &mut app, AS_601_NARROW, "with the same buffer");
    desk.kill_and_wait();
    expect_color(&desk, &mut app, AS_601_NARROW, "after a crash");
    assert_eq!(app.error, None);
}

/// A crash while an app changes from RGB to a video: `poise-host` gives the new Poise the state of the
/// app, which must not be taken for a mistake.
#[test]
fn a_change_of_format_outlives_a_crash() {
    let desk = gles_desk();
    let mut app = RawClient::connect(&desk.wayland_socket);
    let w = app.window("app");
    let object = representation(&mut app, w.surface);
    say(&mut app, object, BT601, LIMITED);
    app.roundtrip();
    desk.kill_and_wait();
    app.roundtrip();
    let video = dmabuf(&mut app, None, Fourcc::Nv12);
    show(&mut app, w.surface, video);
    app.roundtrip();
    desk.kill_and_wait();
    app.roundtrip();
    assert_eq!(app.error, None);
    let surfaces = desk.inspect("color");
    assert!(surfaces.contains(r#""matrix": "bt601""#), "{surfaces}");
}
