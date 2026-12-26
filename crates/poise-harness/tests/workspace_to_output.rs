//! Tier 3: a workspace goes to a screen of another scale, with real clients. The screen it goes to
//! keeps what it shows until the workspace starts, and then fades that out below what arrives. The
//! look's own tests (`poise-look-edge/tests/workspace_to_output.rs`) check every part of the
//! motion; this one checks it with the engine's wait for the clients.
//!
//! `WORKSPACE_FRAMES=<dir>` keeps every frame as a PNG.

use std::path::PathBuf;
use std::time::Duration;

use poise_config::{PoiseConfig, WallpaperConfig};
use poise_harness::common::run;
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use poise_render::RgbaFrame;

const RED: u32 = 0xFFC8_1E1E;
const GREEN: u32 = 0xFF1E_A01E;
/// Of the three colours only the wallpaper is blue.
const WALLPAPER: &str = "#2828e6";

fn config() -> PoiseConfig {
    let mut config = PoiseConfig {
        xwayland: poise_config::XwaylandMode::Disable,
        wallpaper: WallpaperConfig {
            path: Some(WALLPAPER.into()),
            mode: "solid_color".to_string(),
        },
        ..PoiseConfig::default()
    };
    config.appearance.blur.enabled = false;
    config
}

fn open(comp: &HeadlessCompositor, name: &str, argb: u32) -> WaylandTestClient {
    let mut client = WaylandTestClient::connect(&comp.wayland_socket);
    client.open_toplevel(name, name);
    client.commit_solid_shm_buffer(argb);
    client.pump(Duration::from_millis(40));
    rest(comp);
    client
}

fn rest(comp: &HeadlessCompositor) {
    for _ in 0..90 {
        comp.tick_ms(16.0);
    }
}

/// The screen that has the focus.
fn shot(comp: &HeadlessCompositor, name: &str) -> RgbaFrame {
    match std::env::var("WORKSPACE_FRAMES") {
        Ok(dir) => {
            std::fs::create_dir_all(&dir).expect("a folder for the frames");
            comp.capture_png(PathBuf::from(dir).join(format!("{name}.png")))
                .0
        }
        Err(_) => comp.capture(),
    }
}

fn middle(frame: &RgbaFrame) -> [u8; 3] {
    let [r, g, b, _] = frame.pixel(frame.width / 2, frame.height / 2);
    [r, g, b]
}

fn is(px: [u8; 3], argb: u32) -> bool {
    let [_, r, g, b] = argb.to_be_bytes();
    [r, g, b]
        .iter()
        .zip(px)
        .all(|(want, got)| want.abs_diff(got) <= 8)
}

#[test]
fn the_screen_it_goes_to_waits_and_then_fades_below_it() {
    let comp = HeadlessCompositor::start_with_two_outputs_and_gles(640, 400, config());
    run(&comp, "output HEADLESS-2 scale 1.25");
    run(&comp, "focus output HEADLESS-2");
    let _covered = open(&comp, "covered", GREEN);
    run(&comp, "focus output HEADLESS-1");
    let _moved = open(&comp, "moved", RED);

    // The client does not draw its new size, so the engine waits as long as it may.
    run(&comp, "move workspace to output HEADLESS-2");
    let film: Vec<[u8; 3]> = (0..60)
        .map(|i| {
            let px = middle(&shot(&comp, &format!("target-{i:03}")));
            comp.tick_ms(16.0);
            px
        })
        .collect();
    assert!(is(film[0], GREEN), "it changes too early: {film:?}");
    assert!(is(film[59], RED), "it has arrived: {film:?}");
    let arrives = film.iter().position(|px| is(*px, RED)).unwrap();
    let mut fading = 0;
    for pair in film[..arrives].windows(2) {
        let ([_, g0, b0], [_, g1, b1]) = (pair[0], pair[1]);
        assert!(g1 <= g0 + 1 && b1 + 1 >= b0, "it only fades out: {film:?}");
        // Never gone from one frame to the next.
        assert!(g0 - g1.min(g0) < 60, "a cut: {film:?}");
        fading += usize::from(g1 < g0);
    }
    assert!(fading >= 2, "it fades: {film:?}");
}
