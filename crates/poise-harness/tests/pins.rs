//! Tier 3: pins, the small live pictures of a workspace or of a part of a window that Poise draws
//! over the desktop (docs/PINS.md): what they show and when, what the pointer does with them, and
//! what they are not in.
//!
//! `PIN_FRAMES=<dir>` keeps the pictures as PNG.

use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::time::Duration;

use poise_backend::counters::{FRAMES, SCENE_SYNCS};
use poise_config::{PoiseConfig, WallpaperConfig, XwaylandMode};
use poise_harness::common::{find_app, flat_config, lock, run, unlock};
use poise_harness::hosted::HostedDesk;
use poise_harness::taker::Taker;
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use poise_render::RgbaFrame;
use serde_json::Value;

const W: u32 = 1280;
const H: u32 = 800;
const RED: u32 = 0xFFE0_1818;
const GREEN: u32 = 0xFF20_A030;
const WHITE: u32 = 0xFFFF_FFFF;
const BLUE: u32 = 0xFF28_28E6;
const PLAIN: u32 = 0xFF3B_3B40;
const LEFT: u32 = 272;
const RIGHT: u32 = 273;
const A_WHILE: Duration = Duration::from_millis(250);
/// In the middle of the left and of the right half of the only pin.
const IN_LEFT: (u32, u32) = (950, 570);
const IN_RIGHT: (u32, u32) = (1150, 570);

/// The counters are process-wide, so with `cargo test` the tests that read them take turns.
static SERIAL: Mutex<()> = Mutex::new(());

fn config() -> PoiseConfig {
    PoiseConfig {
        xwayland: XwaylandMode::Disable,
        wallpaper: WallpaperConfig {
            path: Some("#2828e6".into()),
            mode: "solid_color".to_string(),
        },
        ..flat_config()
    }
}

fn desk() -> HeadlessCompositor {
    HeadlessCompositor::start_with_gles(W, H, config(), true)
}

/// Red at the left and green at the right.
fn halves(w: u32, h: u32) -> Vec<u8> {
    let px = |argb: u32| {
        let [a, r, g, b] = argb.to_be_bytes();
        [r, g, b, a]
    };
    (0..h)
        .flat_map(|_| (0..w).flat_map(|x| px(if x < w / 2 { RED } else { GREEN })))
        .collect()
}

/// A window red at the left and green at the right, alone on workspace 2, which does not show.
fn hidden_window(comp: &HeadlessCompositor) -> WaylandTestClient {
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("video", "video");
    app.pump_until(|s| s.configure_count > 0);
    app.commit_rgba_shm_buffer(W, H, &halves(W, H));
    app.pump(Duration::from_millis(40));
    run(comp, "move container to workspace 2");
    app.pump(Duration::from_millis(40));
    app
}

/// With workspace 2 pinned, and the pin not new any more.
fn pinned(comp: &HeadlessCompositor) -> WaylandTestClient {
    let app = hidden_window(comp);
    run(comp, "poise_pin on 2");
    comp.tick_ms(2000.0);
    app
}

fn shot(comp: &HeadlessCompositor, name: &str) -> RgbaFrame {
    comp.tick_ms(16.0);
    let frame = comp.capture();
    keep(name, &frame);
    frame
}

fn keep(name: &str, frame: &RgbaFrame) {
    if let Some(dir) = std::env::var_os("PIN_FRAMES") {
        let test = std::thread::current().name().unwrap_or("t").to_string();
        let file = format!("{}-{name}.png", test.replace("::", "-"));
        frame
            .save_png(std::path::Path::new(&dir).join(file))
            .expect("save");
    }
}

fn near(px: [u8; 4], argb: u32) -> bool {
    let [_, r, g, b] = argb.to_be_bytes();
    px.iter().zip([r, g, b]).all(|(a, b)| a.abs_diff(b) < 12)
}

#[track_caller]
fn at(frame: &RgbaFrame, (x, y): (u32, u32), argb: u32) {
    let px = frame.pixel(x, y);
    assert!(near(px, argb), "at {x},{y}: {px:?}, want {argb:08X}");
}

/// The pins on the screen: key, label and rect.
fn pins(comp: &HeadlessCompositor) -> Vec<(u64, String, [f64; 4])> {
    let state: Value = serde_json::from_str(&comp.inspect("overview")).expect("json");
    let pins = state["pins"].as_array().expect("pins").clone();
    pins.iter()
        .filter(|p| p["leaves"] == false)
        .map(|p| {
            let rect = [0, 1, 2, 3].map(|i| p["rect"][i].as_f64().expect("a number"));
            let label = p["label"].as_str().expect("a label").to_string();
            (p["key"].as_u64().expect("a key"), label, rect)
        })
        .collect()
}

fn rects(comp: &HeadlessCompositor) -> Vec<[f64; 4]> {
    pins(comp).into_iter().map(|(_, _, r)| r).collect()
}

fn workspace(comp: &HeadlessCompositor) -> String {
    let all = comp.get_workspaces();
    let focused = all.iter().find(|w| w.focused).expect("one has the focus");
    focused.name.clone()
}

fn point(comp: &HeadlessCompositor, (x, y): (f64, f64)) {
    run(comp, &format!("poise_motion_abs {x} {y}"));
    comp.tick_ms(16.0);
}

fn button(comp: &HeadlessCompositor, button: u32, down: bool) {
    run(comp, &format!("poise_button {button} {}", u8::from(down)));
    comp.tick_ms(16.0);
}

fn click(comp: &HeadlessCompositor, to: (f64, f64), which: u32) {
    point(comp, to);
    button(comp, which, true);
    button(comp, which, false);
}

fn middle([x, y, w, h]: [f64; 4]) -> (f64, f64) {
    (x + w / 2.0, y + h / 2.0)
}

#[test]
fn a_hidden_workspace_shows_live_and_not_where_it_is_in_sight() {
    let comp = desk();
    let mut app = pinned(&comp);
    // 400 x 250 with 8 around it and 32 below, 16 from the right and 64 from the bottom.
    assert_eq!(rects(&comp), [[848.0, 438.0, 416.0, 298.0]]);
    let frame = shot(&comp, "shown");
    at(&frame, IN_LEFT, RED);
    at(&frame, IN_RIGHT, GREEN);
    at(&frame, (780, 570), BLUE);
    // Nobody but the window did anything.
    app.commit_solid_shm_buffer(WHITE);
    at(&shot(&comp, "live"), IN_LEFT, WHITE);

    run(&comp, "workspace 2");
    assert_eq!(rects(&comp).len(), 0);
    run(&comp, "workspace 1");
    comp.tick_ms(500.0);
    assert_eq!(rects(&comp).len(), 1);
    run(&comp, "poise_pin off 2");
    at(&shot(&comp, "gone"), IN_LEFT, BLUE);
}

#[test]
fn a_new_pin_shows_where_it_lives_for_a_moment() {
    let comp = desk();
    let _app = hidden_window(&comp);
    run(&comp, "workspace 2");
    run(&comp, "poise_pin tuck on");
    run(&comp, "poise_pin");
    comp.tick_ms(1000.0);
    assert_eq!(rects(&comp).len(), 1, "at home and tucked, but new");
    comp.tick_ms(1000.0);
    comp.tick_ms(16.0);
    assert_eq!(rects(&comp).len(), 0);
    // Tucked they stay away, and are still there.
    run(&comp, "workspace 1");
    comp.tick_ms(500.0);
    assert_eq!(rects(&comp).len(), 0);
    run(&comp, "poise_pin tuck off");
    comp.tick_ms(500.0);
    assert_eq!(rects(&comp).len(), 1);
}

#[test]
fn a_click_goes_there_and_the_right_button_takes_it_away() {
    let comp = desk();
    let mut app = pinned(&comp);
    let card = rects(&comp)[0];
    app.clear_input_events();
    click(&comp, middle(card), LEFT);
    assert_eq!(workspace(&comp), "2");
    comp.tick_ms(500.0);
    assert_eq!(rects(&comp).len(), 0);

    run(&comp, "workspace 1");
    comp.tick_ms(500.0);
    // The cross at the end of the name comes with the pointer.
    point(&comp, middle(card));
    shot(&comp, "hover");
    let [x, y, w, h] = card;
    click(&comp, (x + w - 20.0, y + h - 20.0), LEFT);
    assert_eq!(workspace(&comp), "1");
    comp.tick_ms(500.0);
    assert_eq!(rects(&comp).len(), 0);
    run(&comp, "poise_pin on 2");
    comp.tick_ms(500.0);
    click(&comp, middle(card), RIGHT);
    comp.tick_ms(500.0);
    assert_eq!(rects(&comp).len(), 0);
    assert_eq!(workspace(&comp), "1");
}

#[test]
fn a_pin_is_dragged_and_stays_there() {
    let comp = desk();
    let _app = pinned(&comp);
    let card = rects(&comp)[0];
    let from = middle(card);
    point(&comp, from);
    button(&comp, LEFT, true);
    point(&comp, (from.0 - 300.0, from.1 - 100.0));
    point(&comp, (from.0 - 700.0, from.1 - 300.0));
    let frame = shot(&comp, "held");
    at(&frame, (250, 270), RED);
    // Escape gives it back.
    run(&comp, "poise_key 1 1");
    run(&comp, "poise_key 1 0");
    comp.tick_ms(500.0);
    assert_eq!(rects(&comp), [card]);
    button(&comp, LEFT, false);

    point(&comp, from);
    button(&comp, LEFT, true);
    point(&comp, (from.0 - 300.0, from.1 - 100.0));
    point(&comp, (from.0 - 700.0, from.1 - 300.0));
    button(&comp, LEFT, false);
    comp.tick_ms(500.0);
    let moved = [card[0] - 700.0, card[1] - 300.0, card[2], card[3]];
    assert_eq!(rects(&comp), [moved]);
    assert_eq!(workspace(&comp), "1", "a drag is no click");

    // Its own button lets it go with the others again.
    point(&comp, middle(moved));
    shot(&comp, "fixed");
    let key = pins(&comp)[0].0;
    run(&comp, &format!("poise_pin follow {key}"));
    comp.tick_ms(500.0);
    assert_eq!(rects(&comp), [card]);
}

#[test]
fn a_part_of_a_window_goes_with_the_window() {
    let comp = desk();
    let _app = hidden_window(&comp);
    run(&comp, "workspace 2");
    // The red quarter that ends in the middle.
    run(&comp, "poise_pin region 0.25 0.25 0.25 0.5");
    run(&comp, "workspace 1");
    comp.tick_ms(2000.0);
    let (_, label, rect) = pins(&comp)[0].clone();
    assert_eq!(label, "video · 2");
    // 320 x 400 of the window, 250 high.
    assert_eq!(rect, [1048.0, 438.0, 216.0, 298.0]);
    let frame = shot(&comp, "region");
    for x in [1060, 1150, 1250] {
        at(&frame, (x, 570), RED);
    }
    run(&comp, "poise_look retro");
    comp.tick_ms(500.0);
    at(&shot(&comp, "retro"), (1150, 570), RED);
    run(&comp, "poise_look edge");
    // It follows, and a click goes to the window.
    run(&comp, "[app_id=video] move container to workspace 3");
    comp.tick_ms(500.0);
    assert_eq!(pins(&comp)[0].1, "video · 3");
    click(&comp, middle(rect), LEFT);
    assert_eq!(workspace(&comp), "3");
    let tree = comp.get_tree();
    assert!(find_app(&tree, "video").is_some_and(|n| n.focused));
}

#[test]
fn a_pin_goes_with_its_window() {
    let comp = desk();
    let mut app = hidden_window(&comp);
    run(&comp, "workspace 2");
    run(&comp, "poise_pin region 0 0 0.5 0.5");
    run(&comp, "workspace 1");
    comp.tick_ms(2000.0);
    assert_eq!(rects(&comp).len(), 1);
    app.pump(Duration::from_millis(20));
    drop(app);
    for _ in 0..100 {
        if rects(&comp).is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
        comp.tick_ms(16.0);
    }
    assert!(rects(&comp).is_empty());
}

#[test]
fn pins_go_to_the_screen_with_the_focus_and_stay_off_what_is_fullscreen() {
    let comp = desk();
    let _app = pinned(&comp);
    run(&comp, "poise_add_virtual_output DP-1 1280 800");
    comp.tick_ms(100.0);
    run(&comp, "focus output DP-1");
    comp.tick_ms(500.0);
    let here = rects(&comp)[0];
    assert_eq!(here, [848.0 + 1280.0, 438.0, 416.0, 298.0]);
    run(&comp, "focus output HEADLESS-1");
    comp.tick_ms(500.0);
    assert_eq!(rects(&comp)[0][0], 848.0);

    let mut film = WaylandTestClient::connect(&comp.wayland_socket);
    film.open_toplevel("film", "film");
    film.commit_solid_shm_buffer(WHITE);
    film.pump(Duration::from_millis(40));
    run(&comp, "fullscreen enable");
    film.pump(Duration::from_millis(40));
    film.commit_solid_shm_buffer(WHITE);
    film.pump(Duration::from_millis(40));
    comp.tick_ms(500.0);
    assert_eq!(rects(&comp).len(), 0);
    run(&comp, "fullscreen disable");
    comp.tick_ms(500.0);
    assert_eq!(rects(&comp).len(), 1);
}

#[test]
fn pins_make_room_for_the_overview_and_for_a_panels_switcher() {
    let comp = desk();
    let _app = pinned(&comp);
    run(&comp, "poise_overview open");
    comp.tick_ms(500.0);
    assert_eq!(rects(&comp).len(), 0);
    run(&comp, "poise_overview close");
    for _ in 0..4 {
        comp.tick_ms(500.0);
    }
    assert_eq!(rects(&comp).len(), 1);
    // It is up for as long as Super is down.
    run(&comp, "poise_key 125 1");
    run(&comp, "poise_workspace_switcher next");
    comp.tick_ms(500.0);
    assert_eq!(rects(&comp).len(), 0);
    run(&comp, "poise_key 1 1");
    run(&comp, "poise_key 1 0");
    run(&comp, "poise_key 125 0");
    for _ in 0..4 {
        comp.tick_ms(500.0);
    }
    assert_eq!(workspace(&comp), "1");
    assert_eq!(rects(&comp).len(), 1);
    run(&comp, "workspace_transform 2 0.5 1 0 0");
    assert_eq!(rects(&comp).len(), 0);
    run(&comp, "workspace_transform 2 1 0 0 0");
    comp.tick_ms(500.0);
    assert_eq!(rects(&comp).len(), 1);
}

#[test]
fn a_private_window_is_covered_in_the_share_of_a_pin() {
    let comp = desk();
    let _app = pinned(&comp);
    run(&comp, "[app_id=video] poise_private on");
    at(&shot(&comp, "own"), IN_LEFT, RED);
    let shared = Taker::portal(&comp.wayland_socket).take("screen");
    keep("shared", &shared);
    at(&shared, IN_LEFT, PLAIN);
    at(&shared, IN_RIGHT, PLAIN);
}

/// A window under a pin is taken as it is, as with a panel over it.
#[test]
fn a_picture_of_a_window_has_no_pin_in_it() {
    let comp = desk();
    let _app = pinned(&comp);
    let mut below = WaylandTestClient::connect(&comp.wayland_socket);
    below.open_toplevel("below", "below");
    below.pump_until(|s| s.configure_count > 0);
    below.commit_solid_shm_buffer(WHITE);
    below.pump(Duration::from_millis(40));
    at(&shot(&comp, "screen"), IN_LEFT, RED);
    let frame = Taker::start(&comp.wayland_socket)
        .window("below")
        .expect("a picture");
    keep("window", &frame);
    let other = frame.data.chunks_exact(4).filter(|p| p[1] < 240).count();
    assert_eq!(other, 0);
}

#[test]
fn nothing_of_a_pin_shows_under_the_lock() {
    let comp = HeadlessCompositor::start_with_gles(W, H, config(), false);
    let mut app = hidden_window(&comp);
    run(&comp, "poise_pin on 2");
    std::thread::sleep(A_WHILE);
    let mut shot_of = Taker::start(&comp.wayland_socket);
    at(&shot_of.take("screen"), IN_LEFT, RED);
    let mut locker = lock(&comp);
    let locked = shot_of.take("screen");
    let red = locked.data.chunks_exact(4).filter(|p| p[0] > 60);
    assert_eq!(red.count(), 0);
    app.pump(A_WHILE);
    let frames = app.state.frames_done;
    app.request_frame();
    assert_eq!(app.frames_after(A_WHILE), frames, "drew under the lock");
    unlock(&mut locker);
    assert_eq!(app.wait_for_frames(frames + 1), frames + 1);
    let mut shot_of = Taker::start(&comp.wayland_socket);
    at(&shot_of.take("screen"), IN_LEFT, RED);
}

/// A new picture of the window for every frame while the pin shows, and nothing at all when the
/// window stands still or the pins are tucked.
#[test]
fn a_pin_costs_what_its_window_draws() {
    let _turn = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let counts = || {
        (
            FRAMES.load(Ordering::Relaxed),
            SCENE_SYNCS.load(Ordering::Relaxed),
        )
    };
    let comp = HeadlessCompositor::start_with_gles(W, H, config(), false);
    let mut app = hidden_window(&comp);
    run(&comp, "poise_pin on 2");
    // Until it is not new any more.
    app.pump(Duration::from_millis(1800));
    let rest = counts();
    app.pump(A_WHILE);
    assert_eq!(counts(), rest, "a pin at rest");

    let frames = app.state.frames_done;
    app.request_frame();
    for i in 1..=30 {
        assert_eq!(app.wait_for_frames(frames + i), frames + i);
        app.draw(if i % 2 == 0 { RED } else { GREEN });
    }
    let (_, syncs) = counts();
    assert_eq!(syncs, rest.1, "a new picture rebuilds nothing");

    run(&comp, "poise_pin tuck");
    app.pump(A_WHILE);
    let frames = app.state.frames_done;
    app.request_frame();
    assert_eq!(app.frames_after(A_WHILE), frames, "drew for a tucked pin");
}

#[test]
fn a_pin_survives_a_live_switch() {
    let desk = HostedDesk::start_with(&["--probation", "0"], &["--gles"]);
    let mut app = WaylandTestClient::connect(&desk.wayland_socket);
    app.open_toplevel("video", "video");
    app.pump_until(|s| s.configure_count > 0);
    app.commit_solid_shm_buffer(RED);
    app.pump(Duration::from_millis(80));
    for command in [
        "move container to workspace 2",
        "poise_pin_corner top_left",
        "poise_pin on 2",
    ] {
        let reply = desk.command(command);
        assert!(!reply.contains("false"), "{command}: {reply}");
    }
    let shows = |frame: Option<RgbaFrame>| frame.is_some_and(|f| near(f.pixel(100, 100), RED));
    let wait = |app: &mut WaylandTestClient, what: &str| {
        for _ in 0..100 {
            app.pump(Duration::from_millis(20));
            if shows(desk.picture()) {
                return;
            }
        }
        panic!("{what}: no pin");
    };
    wait(&mut app, "before");
    desk.kill_and_wait();
    wait(&mut app, "after");
}

/// It comes from the side of the screen and goes there, and is whole in between.
#[test]
fn a_pin_slides_in_and_out() {
    let mut config = config();
    config.appearance.animate_layout = true;
    let comp = HeadlessCompositor::start_with_gles(W, H, config, true);
    let _app = hidden_window(&comp);
    comp.tick_ms(1000.0);
    run(&comp, "poise_pin on 2");
    comp.tick_ms(16.0);
    comp.tick_ms(50.0);
    let px = shot(&comp, "coming").pixel(IN_LEFT.0, IN_LEFT.1);
    assert!(!near(px, BLUE) && !near(px, RED), "{px:?}");
    comp.tick_ms(3000.0);
    at(&shot(&comp, "there"), IN_LEFT, RED);
    run(&comp, "poise_pin off 2");
    comp.tick_ms(16.0);
    comp.tick_ms(50.0);
    let px = shot(&comp, "going").pixel(IN_LEFT.0, IN_LEFT.1);
    assert!(!near(px, BLUE) && !near(px, RED), "{px:?}");
    comp.tick_ms(3000.0);
    at(&shot(&comp, "gone"), IN_LEFT, BLUE);
}
