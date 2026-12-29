//! Tier 3: the size and hot spot of an app's pointer. Over an X11 app it is as large as everywhere
//! else, and a picture that the app drew itself keeps its pixels. A Wayland app says its size.
//!
//! The clients are real X11 ones, through xwayland-satellite and Xwayland; see `xwayland.rs`.

use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use poise_config::XwaylandMode;
use poise_harness::capture::CaptureClient;
use poise_harness::common::run;
use poise_harness::raw_client::{A, RawClient};
use poise_harness::{HeadlessCompositor, wait};
use serde_json::{Value, json};
use x11rb::connection::Connection;
use x11rb::protocol::render::{Animcursorelt, ConnectionExt as _, PictType};
use x11rb::protocol::xfixes::ConnectionExt as _;
use x11rb::protocol::xproto::{
    ChangeWindowAttributesAux, ConnectionExt as _, CreateGCAux, Cursor, EventMask, GrabMode,
    GrabStatus, ImageFormat, Window,
};
use x11rb::rust_connection::RustConnection;

use crate::xwayland::{X11Client, all_windows, xwayland_available};

/// The theme's pointer, each size in a colour of its own.
const SMALL: (u16, u32) = (32, 0xffff_0000);
const SIZES: [(u16, u32); 3] = [SMALL, (48, 0xff00_ff00), (64, 0xffff_ff00)];
const HOT: (u16, u16) = (8, 4);
/// A crosshair that the app drew itself.
const OWN: u32 = 0xff00_00ff;

/// The second picture of the busy pointer.
const TICK: [(u16, u32); 3] = [(32, 0xffc0_00c0), (48, 0xff00_c0c0), (64, 0xffc0_c000)];

fn write_theme(dir: &Path) {
    let cursors = dir.join("poise-test/cursors");
    std::fs::create_dir_all(&cursors).unwrap();
    std::fs::write(cursors.join("left_ptr"), xcursor_file(&SIZES)).unwrap();
    let busy = [SIZES, TICK].concat();
    std::fs::write(cursors.join("watch"), xcursor_file(&busy)).unwrap();
}

fn xcursor_file(images: &[(u16, u32)]) -> Vec<u8> {
    let mut words = vec![16, 0x1_0000, images.len() as u32];
    let mut at = 16 + images.len() as u32 * 12;
    for (size, _) in images {
        let size = u32::from(*size);
        words.extend([0xfffd_0002, size, at]);
        at += 36 + size * size * 4;
    }
    for (size, colour) in images {
        let size = u32::from(*size);
        let hot = (u32::from(HOT.0) * size / 32, u32::from(HOT.1) * size / 32);
        words.extend([36, 0xfffd_0002, size, 1, size, size, hot.0, hot.1, 50]);
        words.extend((0..size * size).map(|_| *colour));
    }
    let mut file = b"Xcur".to_vec();
    file.extend(words.iter().flat_map(|w| w.to_le_bytes()));
    file
}

/// What libXcursor and Chromium do with an image of a theme or of the app: a cursor by RENDER.
fn cursor(conn: &RustConnection, root: Window, size: u16, colour: u32) -> Cursor {
    let formats = conn.render_query_pict_formats().unwrap().reply().unwrap();
    let argb = formats.formats.iter().find(|f| {
        f.type_ == PictType::DIRECT
            && f.depth == 32
            && f.direct.alpha_shift == 24
            && f.direct.red_shift == 16
    });
    let ids: [u32; 4] = std::array::from_fn(|_| conn.generate_id().unwrap());
    let [pixmap, gc, picture, cursor] = ids;
    conn.create_pixmap(32, pixmap, root, size, size).unwrap();
    conn.create_gc(gc, pixmap, &CreateGCAux::new()).unwrap();
    let pixels = colour
        .to_le_bytes()
        .repeat(usize::from(size) * usize::from(size));
    conn.put_image(
        ImageFormat::Z_PIXMAP,
        pixmap,
        gc,
        size,
        size,
        0,
        0,
        0,
        32,
        &pixels,
    )
    .unwrap();
    let format = argb.expect("an ARGB format").id;
    conn.render_create_picture(picture, pixmap, format, &Default::default())
        .unwrap();
    conn.render_create_cursor(cursor, picture, HOT.0, HOT.1)
        .unwrap()
        .check()
        .unwrap();
    cursor
}

/// A desk whose theme is the one above.
struct Desk {
    comp: HeadlessCompositor,
    theme: tempfile::TempDir,
}

/// The same with an X11 app.
struct X11Desk {
    desk: Desk,
    x: X11Client,
    window: Window,
}

impl std::ops::Deref for X11Desk {
    type Target = Desk;

    fn deref(&self) -> &Desk {
        &self.desk
    }
}

impl X11Desk {
    fn new(scale: &str) -> Self {
        let desk = Desk::new(scale);
        let x = X11Client::connect(&desk.display());
        let window = x.open("pointer", "PoiseX11Pointer", None, None);
        Self { desk, x, window }
    }

    fn set(&self, cursor: Cursor) {
        let conn = &self.x.conn;
        let set = ChangeWindowAttributesAux::new().cursor(cursor);
        conn.change_window_attributes(self.window, &set).unwrap();
        conn.flush().unwrap();
    }

    fn show(&self, size: u16, colour: u32) {
        self.set(cursor(&self.x.conn, self.x.root(), size, colour));
    }
}

impl Desk {
    fn new(scale: &str) -> Self {
        let theme = tempfile::tempdir().unwrap();
        write_theme(theme.path());
        // SAFETY: nextest runs each test in a process of its own, and no other thread runs yet.
        unsafe {
            std::env::set_var("XCURSOR_PATH", theme.path());
            std::env::set_var("XCURSOR_THEME", "poise-test");
            std::env::set_var("XCURSOR_SIZE", "32");
        }
        let comp = HeadlessCompositor::start_drawing_in_software_with(1280, 720, |config| {
            config.xwayland = XwaylandMode::Enable;
        });
        run(&comp, &format!("output HEADLESS-1 scale {scale}"));
        Self { comp, theme }
    }

    fn display(&self) -> String {
        let status: Value = serde_json::from_str(&self.comp.run_command("poise_xwayland")).unwrap();
        status[0]["display"].as_str().expect("an X display").into()
    }

    /// Whether `app` opens a window. It may end first, or take too long.
    fn has_x11_window(&self, app: &mut Child) -> bool {
        let until = Instant::now() + Duration::from_secs(20).mul_f64(wait::scale());
        while Instant::now() < until && app.try_wait().unwrap().is_none() {
            let mut windows = Vec::new();
            all_windows(&self.comp.get_tree(), false, &mut windows);
            if (windows.iter()).any(|(w, _)| w.shell.as_deref() == Some("xwayland")) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    fn picture(&self) -> Value {
        let input: Value = serde_json::from_str(&self.comp.inspect("input")).unwrap();
        input["pointer_picture"].clone()
    }

    /// The pointer over the window is `size` pixels with its hot spot at `hot`.
    fn expect(&self, size: u32, hot: (f32, f32), from_theme: bool) {
        self.expect_at((150, 100), size, hot, from_theme);
    }

    fn expect_at(&self, (x, y): (i32, i32), size: u32, hot: (f32, f32), from_theme: bool) {
        let expected =
            json!({ "size": [size, size], "hotspot": [hot.0, hot.1], "from_theme": from_theme });
        let mut last = Value::Null;
        wait::wait_for(&format!("the pointer {expected}"), || {
            run(&self.comp, &format!("seat - cursor set {x} {y}"));
            run(&self.comp, "seat - cursor move 1 1");
            let picture = self.picture();
            if last != picture {
                eprintln!("pointer: {picture}");
                last = picture;
            }
            last == expected
        });
    }

    /// Where the pixels of `colour` are on the screen, pointer included: left, top, width, height.
    fn drawn(&self, colour: u32) -> (u32, u32, u32, u32) {
        self.find(colour).expect("the pointer is on the screen")
    }

    fn find(&self, colour: u32) -> Option<(u32, u32, u32, u32)> {
        let mut client = CaptureClient::connect(&self.comp.wayland_socket);
        let frame = client.capture_wlr_with_pointer().unwrap();
        let [b, g, r, _] = colour.to_le_bytes();
        let near = |a: u8, b: u8| a.abs_diff(b) < 40;
        let mut found: Option<(u32, u32, u32, u32)> = None;
        for y in 0..frame.height {
            for x in 0..frame.width {
                let at = ((y * frame.width + x) * 4) as usize;
                let px = &frame.data[at..at + 3];
                if near(px[0], r) && near(px[1], g) && near(px[2], b) {
                    let (x0, y0, x1, y1) = found.unwrap_or((x, y, x, y));
                    found = Some((x0.min(x), y0.min(y), x1.max(x), y1.max(y)));
                }
            }
        }
        found.map(|(x0, y0, x1, y1)| (x0, y0, x1 - x0 + 1, y1 - y0 + 1))
    }
}

/// The pointer is at (151, 101) in `expect`.
#[test]
fn a_theme_pointer_of_an_x11_app_has_the_size_of_every_other() {
    if !xwayland_available() {
        return;
    }
    let desk = X11Desk::new("2");
    desk.show(SMALL.0, SMALL.1);
    desk.expect(64, (16.0, 8.0), true);
    assert_eq!(desk.drawn(SMALL.1), (302 - 16, 202 - 8, 64, 64));

    // The app runs on while the scale changes.
    run(&desk.comp, "output HEADLESS-1 scale 1");
    desk.expect(32, (8.0, 4.0), true);
    assert_eq!(desk.drawn(SMALL.1), (151 - 8, 101 - 4, 32, 32));

    run(&desk.comp, "output HEADLESS-1 scale 1.5");
    desk.expect(48, (12.0, 6.0), true);
}

#[test]
fn a_pointer_that_an_x11_app_drew_keeps_its_pixels_and_hot_spot() {
    if !xwayland_available() {
        return;
    }
    let desk = X11Desk::new("2");
    desk.show(32, OWN);
    desk.expect(32, (8.0, 4.0), false);
    assert_eq!(desk.drawn(OWN), (302 - 8, 202 - 4, 32, 32));

    run(&desk.comp, "output HEADLESS-1 scale 1");
    desk.expect(32, (8.0, 4.0), false);
    assert_eq!(desk.drawn(OWN), (151 - 8, 101 - 4, 32, 32));

    // From its own picture to the theme's.
    run(&desk.comp, "output HEADLESS-1 scale 2");
    desk.show(SMALL.0, SMALL.1);
    desk.expect(64, (16.0, 8.0), true);
}

/// `POISE_X11_ENLARGE=1` says of an app what satellite sees by itself for Wine: it ignores the scale.
/// Satellite reads it from the process, so this test starts itself again with it.
#[test]
fn a_window_of_an_app_that_ignores_the_scale_is_enlarged() {
    if !xwayland_available() {
        return;
    }
    if std::env::var_os("POISE_X11_ENLARGE").is_none() {
        let name = "x11_pointer::a_window_of_an_app_that_ignores_the_scale_is_enlarged";
        let again = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .env("POISE_X11_ENLARGE", "1")
            .status()
            .unwrap();
        assert!(again.success());
        return;
    }
    let desk = X11Desk::new("2");
    let size = || {
        let geometry = desk.x.conn.get_geometry(desk.window).unwrap();
        let geometry = geometry.reply().unwrap();
        (geometry.width, geometry.height)
    };
    let expect = |what: &str, scale: f32| {
        wait::wait_for(what, || {
            let mut windows = Vec::new();
            all_windows(&desk.comp.get_tree(), false, &mut windows);
            let Some(rect) = windows.first().map(|(window, _)| window.window_rect) else {
                return false;
            };
            let along = |length: i32| (length as f32 * scale) as i32;
            let size = size();
            (i32::from(size.0), i32::from(size.1)) == (along(rect.width), along(rect.height))
        });
    };
    expect("a tile in logical pixels", 1.0);
    // Its own pointer grows with it, and one of the theme has the size of every other.
    desk.show(32, OWN);
    desk.expect(64, (16.0, 8.0), false);
    assert_eq!(desk.drawn(OWN), (302 - 16, 202 - 8, 64, 64));
    desk.show(SMALL.0, SMALL.1);
    desk.expect(64, (16.0, 8.0), true);

    // Xwayland locks the pointer of a game that hides it and keeps it in its window. The game turns
    // as far for the same motion of the mouse in a window as in fullscreen.
    let conn = &desk.x.conn;
    conn.xfixes_query_version(5, 0).unwrap().reply().unwrap();
    conn.xfixes_hide_cursor(desk.window).unwrap();
    let looks_around = |scale: i32| {
        let window = desk.window;
        let at = || {
            let pointer = conn.query_pointer(window).unwrap().reply().unwrap();
            i32::from(pointer.win_x)
        };
        run(&desk.comp, "seat - cursor set 150 100");
        run(&desk.comp, "seat - cursor move 1 1");
        wait::wait_for("the pointer in the app's pixels", || {
            let mut windows = Vec::new();
            all_windows(&desk.comp.get_tree(), false, &mut windows);
            let window = &windows[0].0;
            at() == (151 - window.rect.x - window.window_rect.x) * scale
        });
        let (none, sync) = (x11rb::NONE, GrabMode::ASYNC);
        let motion = EventMask::POINTER_MOTION;
        let grab = conn.grab_pointer(true, window, motion, sync, sync, window, none, 0u32);
        assert_eq!(grab.unwrap().reply().unwrap().status, GrabStatus::SUCCESS);
        wait::wait_for(&format!("the lock at {scale}"), || {
            let input: Value = serde_json::from_str(&desk.comp.inspect("input")).unwrap();
            input["constraint"]["kind"] == "locked"
        });
        let from = at();
        run(&desk.comp, "poise_motion_rel 30 0");
        wait::wait_for("motion", || at() != from);
        let moved = at() - from;
        conn.ungrab_pointer(0u32).unwrap();
        conn.flush().unwrap();
        moved
    };
    assert_eq!(looks_around(1), 30);

    run(&desk.comp, "[class=PoiseX11Pointer] focus");
    run(&desk.comp, "fullscreen enable");
    wait::wait_for("all pixels in fullscreen", || size() == (1280, 720));
    assert_eq!(looks_around(2), 30);
    conn.xfixes_show_cursor(desk.window).unwrap();
    desk.show(32, OWN);
    desk.expect(32, (8.0, 4.0), false);
    run(&desk.comp, "fullscreen disable");
    expect("a tile again", 1.0);

    run(&desk.comp, "output HEADLESS-1 scale 1.5");
    expect("a tile at scale 1.5", 1.0);
    desk.expect(48, (12.0, 6.0), false);

    run(&desk.comp, "output HEADLESS-1 pos 0 0");
    run(&desk.comp, "poise_add_virtual_output DP-1 1280 720");
    run(&desk.comp, "output DP-1 scale 1 pos 854 0");
    run(&desk.comp, "move container to output DP-1");
    expect("a tile on a screen at scale 1", 1.0);
    desk.expect_at((1200, 300), 32, (8.0, 4.0), false);
}

#[test]
fn every_picture_of_the_busy_pointer_has_the_right_size() {
    if !xwayland_available() {
        return;
    }
    let desk = X11Desk::new("2");
    let conn = &desk.x.conn;
    let frames = [SIZES[0], TICK[0]].map(|(size, colour)| Animcursorelt {
        cursor: cursor(conn, desk.x.root(), size, colour),
        delay: 50,
    });
    let busy = conn.generate_id().unwrap();
    conn.render_create_anim_cursor(busy, &frames).unwrap();
    desk.set(busy);
    desk.expect(64, (16.0, 8.0), true);
    // Both pictures come by, and neither in another size.
    let mut seen = [false; 2];
    wait::wait_for("both pictures", || {
        let picture = desk.picture();
        assert_eq!(picture["size"], json!([64, 64]), "{picture}");
        assert_eq!(picture["hotspot"], json!([16.0, 8.0]), "{picture}");
        for (seen, colour) in seen.iter_mut().zip([SIZES[0].1, TICK[0].1]) {
            if let Some(at) = desk.find(colour) {
                assert_eq!(at, (302 - 16, 202 - 8, 64, 64));
                *seen = true;
            }
        }
        seen == [true; 2]
    });
}

#[test]
fn an_x11_pointer_fits_the_screen_it_is_on() {
    if !xwayland_available() {
        return;
    }
    let desk = X11Desk::new("2");
    run(&desk.comp, "output HEADLESS-1 pos 0 0");
    run(&desk.comp, "poise_add_virtual_output DP-1 1280 720");
    run(&desk.comp, "output DP-1 scale 1 pos 640 0");
    desk.show(SMALL.0, SMALL.1);
    desk.expect(64, (16.0, 8.0), true);
    run(&desk.comp, "[class=PoiseX11Pointer] focus");
    run(&desk.comp, "move container to output DP-1");
    desk.expect_at((1000, 300), 32, (8.0, 4.0), true);
    desk.show(32, OWN);
    desk.expect_at((1000, 300), 32, (8.0, 4.0), false);
}

/// By the protocol a surface has a size in logical pixels: its buffer's by the buffer scale, or
/// what its viewport says.
#[test]
fn a_wayland_pointer_has_the_size_that_its_app_says() {
    let desk = Desk::new("2");
    let mut app = RawClient::connect(&desk.comp.wayland_socket);
    let seat = app.global("wl_seat");
    let pointer = app.call(seat, "get_pointer", vec![]);
    app.window("app");
    run(&desk.comp, "seat - cursor set 150 100");
    let enter = app.expect(pointer, "enter").word(0);
    // Buffer, buffer scale and viewport of a pointer that is 32 in size.
    for (buffer, scale, viewport) in [(32, 1, None), (64, 2, None), (96, 1, Some(32))] {
        let cursor = app.surface();
        let args = vec![A::U(enter), A::O(cursor), A::I(8), A::I(4)];
        app.call(pointer, "set_cursor", args);
        app.call(cursor, "set_buffer_scale", vec![A::I(scale)]);
        if let Some(size) = viewport {
            let viewporter = app.global("wp_viewporter");
            let view = app.call(viewporter, "get_viewport", vec![A::O(cursor)]);
            app.call(view, "set_destination", vec![A::I(size), A::I(size)]);
        }
        app.draw(cursor, buffer, buffer, OWN);
        app.roundtrip();
        for (scale, size, hot) in [
            ("2", 64, (16.0, 8.0)),
            ("1.5", 48, (12.0, 6.0)),
            ("1", 32, (8.0, 4.0)),
        ] {
            run(&desk.comp, &format!("output HEADLESS-1 scale {scale}"));
            desk.expect(size, hot, false);
            let (at, factor) = (desk.drawn(OWN), size as f32 / 32.0);
            assert_eq!((at.2, at.3), (size, size), "{buffer} at scale {scale}");
            let expected = [(151.0 - 8.0) * factor, (101.0 - 4.0) * factor];
            let off = [at.0 as f32 - expected[0], at.1 as f32 - expected[1]];
            assert!(off.iter().all(|d| d.abs() <= 1.0), "{at:?} {expected:?}");
        }
    }
}

/// Steam's window is Chromium's, which asks GTK for the theme before `XCURSOR_THEME`. Skipped where
/// there is no Chrome, or one that opens no window (its sandbox needs what some systems forbid).
#[test]
fn the_pointer_of_an_x11_chrome_is_the_themes() {
    let chrome = ["google-chrome-stable", "google-chrome", "chromium"];
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut found = std::env::split_paths(&path).flat_map(|d| chrome.map(|name| d.join(name)));
    let Some(chrome) = found.find(|program| program.is_file()) else {
        eprintln!("skipping: no Chrome on PATH");
        return;
    };
    if !xwayland_available() {
        return;
    }
    let desk = Desk::new("2");
    let home = tempfile::tempdir().unwrap();
    let cursors = desk.theme.path().join("poise-gtk/cursors");
    std::fs::create_dir_all(&cursors).unwrap();
    std::fs::write(cursors.join("left_ptr"), xcursor_file(&TICK)).unwrap();
    for gtk in ["gtk-3.0", "gtk-4.0"] {
        std::fs::create_dir_all(home.path().join(gtk)).unwrap();
        let settings = "[Settings]\ngtk-cursor-theme-name=poise-gtk\n";
        std::fs::write(home.path().join(gtk).join("settings.ini"), settings).unwrap();
    }
    let mut child = Command::new(chrome)
        .args(["--ozone-platform=x11", "--no-first-run", "--disable-gpu"])
        .args([
            "--no-default-browser-check",
            "--disable-background-networking",
        ])
        .arg(format!(
            "--user-data-dir={}",
            home.path().join("p").display()
        ))
        .arg("data:text/html,<body style='height:100vh;margin:0;background:white'>")
        .env("DISPLAY", desk.display())
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path())
        .env("DBUS_SESSION_BUS_ADDRESS", "disabled:")
        .env_remove("WAYLAND_DISPLAY")
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(home.path().join("log")).unwrap())
        .process_group(0)
        .spawn()
        .expect("start Chrome");
    let group = -i32::try_from(child.id()).unwrap();
    let shown = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let opened = desk.has_x11_window(&mut child);
        if opened {
            desk.expect_at((300, 250), 64, (16.0, 8.0), true);
        }
        opened
    }));
    // SAFETY: a signal to the process group made above.
    unsafe { libc::kill(group, libc::SIGKILL) };
    let _ = child.wait();
    match shown {
        Ok(true) => {}
        Ok(false) => {
            let log = std::fs::read_to_string(home.path().join("log")).unwrap_or_default();
            eprintln!("skipping: Chrome opened no window:\n{log}");
        }
        Err(panic) => std::panic::resume_unwind(panic),
    }
}
