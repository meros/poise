//! Tier 3: a window that goes fades out from the picture it last had, however it went: its client
//! quit or crashed, took the window down, or detached its picture first. And nothing of it stays.
//!
//! `CLOSING_FRAMES=<dir>` keeps every frame as a PNG.

use poise_config::{LookKind, PoiseConfig, WallpaperConfig};
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use poise_render::{RendererPreference, RgbaFrame};
use serde_json::Value;

const W: u32 = 640;
const H: u32 = 400;
const RED: u32 = 0xFFC8_1E1E;
const GREEN: u32 = 0xFF1E_A01E;

struct Desk {
    comp: HeadlessCompositor,
    keep: Option<std::path::PathBuf>,
}

type Windows = Vec<Option<WaylandTestClient>>;

impl Desk {
    fn new(look: LookKind) -> Self {
        Self::with(look, RendererPreference::Gles)
    }

    fn with(look: LookKind, renderer: RendererPreference) -> Self {
        let mut config = PoiseConfig {
            xwayland: poise_config::XwaylandMode::Disable,
            wallpaper: WallpaperConfig {
                path: Some("#2828e6".into()),
                mode: "solid_color".to_string(),
            },
            ..PoiseConfig::default()
        };
        config.appearance.look = look;
        config.appearance.blur.enabled = false;
        config.appearance.shadow.enabled = false;
        let keep = std::env::var_os("CLOSING_FRAMES").map(|dir| {
            let test = std::thread::current().name().unwrap_or("t").to_string();
            let dir = std::path::PathBuf::from(dir).join(format!("{test}-{look:?}"));
            std::fs::create_dir_all(&dir).expect("a folder for the frames");
            dir
        });
        Self {
            comp: HeadlessCompositor::start_with_renderer(W, H, config, renderer),
            keep,
        }
    }

    fn open(&self, windows: &mut Windows, id: &str, argb: u32) {
        let mut client = WaylandTestClient::connect(&self.comp.wayland_socket);
        client.open_toplevel(id, id);
        client.commit_solid_shm_buffer(argb);
        windows.push(Some(client));
        self.settle(windows);
        // At its last size.
        for (client, argb) in windows.iter_mut().flatten().zip([RED, GREEN]) {
            client.commit_solid_shm_buffer(argb);
        }
        self.settle(windows);
    }

    fn step(&self, windows: &mut Windows) {
        windows
            .iter_mut()
            .flatten()
            .for_each(WaylandTestClient::turn);
        self.comp.tick_ms(16.0);
    }

    fn settle(&self, windows: &mut Windows) {
        for _ in 0..60 {
            self.step(windows);
        }
    }

    fn shot(&self, name: &str) -> RgbaFrame {
        let frame = self.comp.capture();
        if let Some(dir) = &self.keep {
            frame
                .save_png(dir.join(format!("{name}.png")))
                .expect("save the frame");
        }
        frame
    }

    /// What is held of clients: textures, buffers, and pictures of closed windows.
    fn held(&self) -> [Value; 3] {
        let dump: Value =
            serde_json::from_str(&self.comp.run_command("poise_debug_dump")).expect("json");
        let engine = &dump["engine"]["backend"];
        let backend = if engine.is_null() {
            &dump["backend"]
        } else {
            engine
        };
        assert!(backend["closing_pictures"].is_u64(), "{backend}");
        [
            backend["client_textures"].clone(),
            backend["client_buffers"].clone(),
            backend["closing_pictures"].clone(),
        ]
    }

    /// Wait until the window is gone from the layout, with the clock standing still.
    fn wait_gone(&self, app_id: &str) {
        for _ in 0..500 {
            if !self
                .comp
                .run_command("poise_debug_dump")
                .contains(&format!("\"{app_id}\""))
            {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("{app_id} does not close");
    }
}

/// How a window goes.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Goes {
    /// The client's connection breaks, as in a crash.
    Crash,
    /// Toplevel, then surface.
    Destroy,
    /// The surface first, which leaves the order to the compositor.
    NullBuffer,
    /// The key asks, and the client takes its window down.
    Key,
}

fn go(desk: &Desk, windows: &mut Windows, n: usize, app_id: &str, how: Goes) {
    if how == Goes::Key {
        desk.comp.run_command(&format!("[app_id={app_id}] kill"));
        let client = windows[n].as_mut().expect("open");
        assert!(client.pump_until(|s| s.close_requested), "asked to close");
    }
    match how {
        Goes::Crash => drop(windows[n].take()),
        Goes::Destroy | Goes::Key => {
            let client = windows[n].as_mut().expect("open");
            client.state.toplevel.take().expect("toplevel").destroy();
            client.state.xdg_surface.take().expect("xdg").destroy();
            client.state.surface.take().expect("surface").destroy();
            let _ = client.queue.roundtrip(&mut client.state);
        }
        Goes::NullBuffer => {
            let client = windows[n].as_mut().expect("open");
            let surface = client.state.surface.clone().expect("surface");
            surface.attach(None, 0, 0);
            surface.commit();
            let _ = client.queue.roundtrip(&mut client.state);
        }
    }
    desk.wait_gone(app_id);
}

/// How much of the way from the wallpaper to red.
fn redness(c: [u8; 4]) -> f32 {
    (f32::from(c[0]) - 40.0) / 160.0
}

fn red_box(frame: &RgbaFrame) -> Option<(u32, u32)> {
    let row = (0..W).filter(|&x| redness(frame.pixel(x, H / 2)) > 0.05);
    Some((row.clone().min()?, row.max()?))
}

/// One window goes `how` from an empty desktop.
fn fades_out(look: LookKind, how: Goes) {
    fades_out_on(&Desk::new(look), look, how);
}

fn fades_out_on(desk: &Desk, look: LookKind, how: Goes) {
    let empty = desk.held();
    let mut windows = Windows::new();
    desk.open(&mut windows, "one", RED);
    let rest = desk.shot("rest");
    let (l, r) = red_box(&rest).expect("the window");
    go(desk, &mut windows, 0, "one", how);

    let mut frames = Vec::new();
    for i in 0..24 {
        frames.push(desk.shot(&format!("{how:?}-{i:02}")));
        desk.step(&mut windows);
    }
    let at: Vec<f32> = frames
        .iter()
        .map(|f| redness(f.pixel(W / 2, H / 2)))
        .collect();
    assert!(at[0] > 0.8, "{look:?} {how:?}: cut on frame 0: {at:?}");
    assert!(
        at.windows(2)
            .all(|p| p[1] <= p[0] + 0.02 && p[0] - p[1] < 0.5),
        "{look:?} {how:?}: a jump in {at:?}"
    );
    let between = at.iter().filter(|a| (0.05..0.95).contains(*a)).count();
    assert!(between > 3, "{look:?} {how:?}: no fade: {at:?}");
    assert!(at[23].abs() < 0.03, "{look:?} {how:?}: stays: {at:?}");
    for f in &frames {
        if let Some((fl, fr)) = red_box(f) {
            assert!(fl + 1 >= l && fr <= r + 1, "{look:?} {how:?}: it grows");
        }
    }
    desk.settle(&mut windows);
    assert_eq!(desk.held(), empty, "{look:?} {how:?}: something stays");
}

#[test]
fn a_window_fades_out_when_its_client_crashes() {
    fades_out(LookKind::Edge, Goes::Crash);
    fades_out(LookKind::Fx, Goes::Crash);
}

#[test]
fn a_window_fades_out_when_its_client_takes_it_down() {
    fades_out(LookKind::Edge, Goes::Destroy);
    fades_out(LookKind::Fx, Goes::Destroy);
}

#[test]
fn a_window_fades_out_when_its_client_unmaps_it() {
    fades_out(LookKind::Edge, Goes::NullBuffer);
    fades_out(LookKind::Fx, Goes::NullBuffer);
}

#[test]
fn a_window_closed_by_key_fades_out() {
    fades_out(LookKind::Edge, Goes::Key);
    fades_out(LookKind::Fx, Goes::Key);
}

/// Its neighbour takes the room, as after any close, and is never seen through.
#[test]
fn the_neighbour_grows_meanwhile() {
    let desk = Desk::new(LookKind::Edge);
    let mut windows = Windows::new();
    desk.open(&mut windows, "one", RED);
    desk.open(&mut windows, "two", GREEN);
    let green = |f: &RgbaFrame| {
        (0..W)
            .filter(|&x| {
                let c = f.pixel(x, H / 2);
                c[1] > 140 && c[0] < 60 && c[2] < 60
            })
            .count()
    };
    let before = green(&desk.shot("rest"));
    go(&desk, &mut windows, 0, "one", Goes::Crash);
    let mut widths = Vec::new();
    let mut seen = 0;
    for i in 0..60 {
        let f = desk.shot(&format!("{i:02}"));
        widths.push(green(&f));
        // Not its neighbour's light ring.
        let red = |x| f.pixel(x, H / 2)[0] > 100 && f.pixel(x, H / 2)[1] < 60;
        seen += usize::from((0..W).any(red));
        desk.step(&mut windows);
        if i == 3 {
            // Its new size.
            let two = windows[1].as_mut().expect("open");
            two.commit_solid_shm_buffer(GREEN);
        }
    }
    assert!(seen > 3, "the closed window fades");
    assert!(widths.iter().all(|w| w + 2 >= before), "{widths:?}");
    assert!(*widths.last().unwrap() > before * 9 / 5, "{widths:?}");
}

/// A client that scales its buffer with a viewport takes the viewport away as it unmaps. The
/// picture keeps the size it was drawn at.
#[test]
fn a_viewport_that_goes_with_the_window_does_not_stretch_it() {
    let desk = Desk::new(LookKind::Edge);
    let mut windows = Windows::new();
    desk.open(&mut windows, "one", RED);
    let client = windows[0].as_mut().expect("open");
    let (w, h) = client.state.last_configure_size.expect("configured");
    // Twice as large as the window: red on the left, green on the right.
    let row = |x| {
        if x < w {
            [200, 30, 30, 255]
        } else {
            [30, 160, 30, 255]
        }
    };
    let pixels: Vec<u8> = (0..2 * h).flat_map(|_| (0..2 * w).flat_map(row)).collect();
    client.commit_rgba_shm_buffer(2 * w as u32, 2 * h as u32, &pixels);
    client.set_viewport((0.0, 0.0, f64::from(2 * w), f64::from(2 * h)), (w, h));
    desk.settle(&mut windows);
    let spots = [(W / 4, H / 2), (W * 3 / 4, H / 2)];
    let rest = desk.shot("rest");
    let at = |f: &RgbaFrame| spots.map(|(x, y)| f.pixel(x, y));
    assert!(
        at(&rest)[0][0] > 150 && at(&rest)[1][1] > 120,
        "{:?}",
        at(&rest)
    );

    let client = windows[0].as_mut().expect("open");
    client.state.viewport.take().expect("viewport").destroy();
    go(&desk, &mut windows, 0, "one", Goes::NullBuffer);
    let first = desk.shot("first");
    for (a, b) in at(&first).iter().zip(at(&rest)) {
        let same = a.iter().zip(&b).all(|(a, b)| a.abs_diff(*b) < 40);
        assert!(same, "{b:?} became {a:?}");
    }
}

/// The part of a window in a subsurface (a video, a browser's page) goes with the rest of it.
#[test]
fn a_subsurface_fades_with_its_window() {
    for how in [Goes::Crash, Goes::Destroy, Goes::NullBuffer] {
        let desk = Desk::new(LookKind::Edge);
        let empty = desk.held();
        let mut windows = Windows::new();
        desk.open(&mut windows, "one", RED);
        let client = windows[0].as_mut().unwrap();
        client.attach_child_subsurface(200, 100, 160, 120);
        client.commit_solid_shm_buffer(RED);
        desk.settle(&mut windows);
        let rest = desk.shot("rest");
        let spot = (W / 2 - 40, H / 2 - 30);
        let part = rest.pixel(spot.0, spot.1);
        assert!(
            redness(part) < 0.9 || part[1] > 60,
            "the part shows: {part:?}"
        );
        go(&desk, &mut windows, 0, "one", how);
        let first = desk.shot("first").pixel(spot.0, spot.1);
        assert!(
            first.iter().zip(&part).all(|(a, b)| a.abs_diff(*b) < 40),
            "{how:?}: {part:?} became {first:?} on frame 0"
        );
        desk.settle(&mut windows);
        // The client may live on with its subsurface, but no picture is kept.
        assert_eq!(desk.held()[2], 0, "{how:?}");
        drop(windows);
        for _ in 0..200 {
            desk.comp.tick_ms(16.0);
            if desk.held() == empty {
                break;
            }
        }
        assert_eq!(desk.held(), empty, "{how:?}");
    }
}

/// The harness draws GLES captures with textures of its own, which it never frees. Vulkan draws
/// with those of the session, so here a texture that goes too early shows.
#[test]
fn a_window_fades_out_the_same_on_vulkan() {
    let desk = Desk::with(LookKind::Edge, RendererPreference::Vulkan);
    fades_out_on(&desk, LookKind::Edge, Goes::Crash);
    let desk = Desk::with(LookKind::Edge, RendererPreference::Vulkan);
    fades_out_on(&desk, LookKind::Edge, Goes::NullBuffer);
}

/// Every frame is drawn, as on a screen, with the textures of the session.
#[test]
fn nothing_stays_of_many_windows_that_go_at_once() {
    let comp = HeadlessCompositor::start_drawing_on_the_gpu_with(1280, 800, |config| {
        config.appearance.animate_layout = true;
    });
    let desk = Desk { comp, keep: None };
    let empty = desk.held();
    let mut windows = Vec::new();
    for i in 0..10 {
        let mut client = WaylandTestClient::connect(&desk.comp.wayland_socket);
        client.open_toplevel(&format!("w{i}"), &format!("w{i}"));
        client.commit_solid_shm_buffer(RED);
        windows.push(client);
    }
    let wait_for = |what: &str, ok: &dyn Fn(&[Value; 3]) -> bool| {
        let mut patience = poise_harness::wait::Patience::new();
        while !ok(&desk.held()) {
            assert!(!patience.exhausted(), "{what}: {:?}", desk.held());
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };
    wait_for("open", &|h| h[0].as_u64() >= Some(10));
    drop(windows);
    wait_for("gone", &|h| *h == empty);
}

/// Lock the screen with no fade, and wait until the lock covers it.
fn lock(desk: &Desk) -> WaylandTestClient {
    let mut locker = WaylandTestClient::connect(&desk.comp.wayland_socket);
    let qh = locker.queue.handle();
    let state = &mut locker.state;
    let lock = state.session_lock_mgr.as_ref().unwrap().lock(&qh, ());
    let surface = state.compositor.as_ref().unwrap().create_surface(&qh, ());
    let output = state.output.as_ref().unwrap();
    state.lock_surface = Some(lock.get_lock_surface(&surface, output, &qh, ()));
    state.surface = Some(surface);
    state.session_lock = Some(lock);
    assert!(locker.pump_until(|s| s.pending_lock_configure.is_some()));
    let (serial, w, h) = locker.state.pending_lock_configure.take().unwrap();
    locker.state.last_configure_size = Some((w as i32, h as i32));
    let lock_surface = locker.state.lock_surface.as_ref().unwrap();
    lock_surface.ack_configure(serial);
    locker.commit_solid_shm_buffer(0xFF10_1014);
    assert!(locker.pump_until(|s| s.session_locked_event), "locked");
    locker
}

fn unlock(desk: &Desk, mut locker: WaylandTestClient) {
    locker
        .state
        .session_lock
        .take()
        .unwrap()
        .unlock_and_destroy();
    let _ = locker.queue.roundtrip(&mut locker.state);
    let dump = desk.comp.run_command("poise_debug_dump");
    let dump: Value = serde_json::from_str(&dump).expect("json");
    assert_eq!(dump["session_locked"], false);
}

/// `frame` is the empty desktop, pixel for pixel.
fn assert_empty(frame: &RgbaFrame, empty: &RgbaFrame, what: &str) {
    let other = frame
        .data
        .iter()
        .zip(&empty.data)
        .filter(|(a, b)| a.abs_diff(**b) > 2);
    let other = other.count();
    assert_eq!(other, 0, "{what} is not the empty desktop: something shows");
}

/// Nobody sees a window fade under the lock, so nothing of it is kept, and the unlock does not
/// show it.
#[test]
fn nothing_is_kept_of_a_window_that_goes_under_the_lock() {
    for how in [Goes::Crash, Goes::Destroy, Goes::NullBuffer] {
        let desk = Desk::new(LookKind::Edge);
        let mut windows = Windows::new();
        desk.settle(&mut windows);
        let empty = desk.shot("empty");
        desk.open(&mut windows, "secret", RED);
        assert!(red_box(&desk.shot("open")).is_some());

        let locker = lock(&desk);
        go(&desk, &mut windows, 0, "secret", how);
        // The clock stands still: a picture that was kept would still be here.
        assert_eq!(desk.held()[2], 0, "{how:?}: kept under the lock");
        unlock(&desk, locker);
        assert_eq!(desk.held()[2], 0, "{how:?}: kept after the lock");
        assert_empty(&desk.shot("unlocked"), &empty, "the first frame");
        desk.step(&mut windows);
        assert_empty(&desk.shot("next"), &empty, "the next frame");
    }
}

/// The lock covers a window that is fading: the fade ends under it, and is not taken up again.
#[test]
fn a_fade_that_the_lock_covers_ends_under_it() {
    let desk = Desk::new(LookKind::Edge);
    let mut windows = Windows::new();
    desk.settle(&mut windows);
    let empty = desk.shot("empty");
    desk.open(&mut windows, "secret", RED);
    go(&desk, &mut windows, 0, "secret", Goes::Crash);
    desk.step(&mut windows);
    desk.step(&mut windows);
    assert!(red_box(&desk.shot("fading")).is_some(), "it fades");
    assert_eq!(desk.held()[2], 1);

    let locker = lock(&desk);
    for _ in 0..30 {
        desk.step(&mut windows);
    }
    assert_eq!(desk.held()[2], 0, "kept though the fade is over");
    unlock(&desk, locker);
    assert_empty(&desk.shot("unlocked"), &empty, "the first frame");
}
