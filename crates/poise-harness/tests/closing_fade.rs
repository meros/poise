//! Tier 3: a window that goes fades out from the picture it last had, however it went: its client
//! quit or crashed, took the window down, or detached its picture first. And nothing of it stays.
//!
//! `CLOSING_FRAMES=<dir>` keeps every frame as a PNG.

use poise_config::{LookKind, PoiseConfig, WallpaperConfig};
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use poise_render::RgbaFrame;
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
            comp: HeadlessCompositor::start_with_gles(W, H, config, true),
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

    /// What is held of clients: textures, their bytes, buffers, and pictures of closed windows.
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
            backend["gpu_memory"]["client_textures"].clone(),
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

#[test]
fn a_window_fades_out_however_it_goes() {
    for look in [LookKind::Edge, LookKind::Fx] {
        for how in [Goes::Crash, Goes::Destroy, Goes::NullBuffer, Goes::Key] {
            let desk = Desk::new(look);
            let empty = desk.held();
            let mut windows = Windows::new();
            desk.open(&mut windows, "one", RED);
            let rest = desk.shot("rest");
            let (l, r) = red_box(&rest).expect("the window");
            go(&desk, &mut windows, 0, "one", how);

            let mut frames = Vec::new();
            for i in 0..40 {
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
            assert!(at[39].abs() < 0.03, "{look:?} {how:?}: stays: {at:?}");
            for f in &frames {
                if let Some((fl, fr)) = red_box(f) {
                    assert!(fl + 1 >= l && fr <= r + 1, "{look:?} {how:?}: it grows");
                }
            }
            desk.settle(&mut windows);
            assert_eq!(desk.held(), empty, "{look:?} {how:?}: something stays");
        }
    }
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
        seen += usize::from(red_box(&f).is_some());
        desk.step(&mut windows);
    }
    assert!(seen > 3, "the closed window fades");
    assert!(widths.iter().all(|w| w + 2 >= before), "{widths:?}");
    assert!(*widths.last().unwrap() > before * 9 / 5, "{widths:?}");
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

#[test]
fn nothing_stays_of_many_windows_that_go_at_once() {
    let desk = Desk::new(LookKind::Edge);
    let empty = desk.held();
    let mut windows = Windows::new();
    for i in 0..10 {
        let mut client = WaylandTestClient::connect(&desk.comp.wayland_socket);
        client.open_toplevel(&format!("w{i}"), &format!("w{i}"));
        client.commit_solid_shm_buffer(RED);
        windows.push(Some(client));
    }
    desk.settle(&mut windows);
    assert_ne!(desk.held(), empty);
    drop(windows);
    for i in 0..10 {
        desk.wait_gone(&format!("w{i}"));
    }
    desk.settle(&mut Windows::new());
    assert_eq!(desk.held(), empty);
}
