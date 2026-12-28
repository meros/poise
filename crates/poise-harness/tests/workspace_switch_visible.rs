//! Tier 3: the workspace that the switcher left is drawn again when a binding or IPC switches to
//! it, on the owner's desk (a panel at scale 2, a monitor at 1.25), also with a lock and an unlock
//! in between.

use std::time::Duration;

use poise_config::PoiseConfig;
use poise_harness::common::{lock, run, unlock};
use poise_harness::{HeadlessCompositor, WaylandTestClient, wait};
use poise_render::RgbaFrame;
use tempfile::TempDir;

const RED: u32 = 0xFFD0_3020;
const GREEN: u32 = 0xFF20_C040;

fn desk() -> HeadlessCompositor {
    let config = PoiseConfig {
        xwayland: poise_config::XwaylandMode::Disable,
        ..PoiseConfig::default()
    };
    let comp = HeadlessCompositor::start_with_gles(2560, 1440, config, true);
    run(&comp, "poise_add_virtual_output DP-1 2560 1440");
    run(&comp, "output HEADLESS-1 scale 2 pos 0 0");
    run(&comp, "output DP-1 scale 1.25 pos 1280 0");
    wait::wait_for("the outputs to get their scales", || {
        let scales: Vec<f64> = comp
            .get_outputs()
            .iter()
            .map(|o| f64::from(o.scale))
            .collect();
        scales.contains(&2.0) && scales.contains(&1.25)
    });
    run(&comp, "focus output HEADLESS-1");
    comp
}

fn open(comp: &HeadlessCompositor, name: &str, argb: u32) -> WaylandTestClient {
    let mut client = WaylandTestClient::connect(&comp.wayland_socket);
    client.open_toplevel(name, name);
    client.commit_solid_shm_buffer(argb);
    client.pump(Duration::from_millis(40));
    client
}

/// Let every spring settle, then the colour in the middle of the panel.
fn middle(comp: &HeadlessCompositor, dir: &TempDir, name: &str) -> [u8; 4] {
    for _ in 0..90 {
        comp.tick_ms(16.0);
    }
    let frame: RgbaFrame = comp.capture_png(dir.path().join(name)).0;
    frame.pixel(frame.width / 4, frame.height / 2)
}

fn is(px: [u8; 4], argb: u32) -> bool {
    let want = [(argb >> 16) as u8, (argb >> 8) as u8, argb as u8];
    px[..3]
        .iter()
        .zip(want)
        .all(|(&got, want)| got.abs_diff(want) < 24)
}

#[test]
fn a_workspace_the_switcher_left_is_drawn_when_switched_to() {
    switch_back(false);
}

#[test]
fn a_workspace_the_switcher_left_is_drawn_when_switched_to_after_an_unlock() {
    switch_back(true);
}

fn switch_back(with_lock: bool) {
    let comp = desk();
    let dir = TempDir::new().unwrap();
    let mut term = open(&comp, "term", RED);
    // DP-1 took workspace 2 when it came, and the switcher shows only the workspaces of its own
    // output: workspace 5 is on the panel too.
    run(&comp, "workspace 5");
    let mut spotify = open(&comp, "spotify", GREEN);
    run(&comp, "workspace 1");
    let px = middle(&comp, &dir, "start.png");
    assert!(is(px, RED), "workspace 1 at the start: {px:?}");

    // Super+Tab to workspace 5, and let go of Super.
    for cmd in [
        "poise_key 125 1",
        "poise_workspace_switcher next",
        "poise_key 125 0",
    ] {
        run(&comp, cmd);
        for _ in 0..30 {
            comp.tick_ms(16.0);
        }
    }
    let px = middle(&comp, &dir, "committed.png");
    assert!(is(px, GREEN), "workspace 5 after the switcher: {px:?}");

    // Back with a binding's command over IPC, maybe through a lock and an unlock.
    if with_lock {
        let mut locker = lock(&comp);
        unlock(&mut locker);
    }
    run(&comp, "workspace 1");
    term.pump(Duration::from_millis(40));
    let px = middle(&comp, &dir, "back.png");
    assert!(is(px, RED), "workspace 1 after `workspace 1`: {px:?}");

    run(&comp, "workspace 5");
    spotify.pump(Duration::from_millis(40));
    let px = middle(&comp, &dir, "again.png");
    assert!(is(px, GREEN), "workspace 5 after `workspace 5`: {px:?}");
}
