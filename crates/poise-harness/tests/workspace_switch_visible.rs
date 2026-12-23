//! Tier 3: a workspace that swaypplet's Meta+Tab switcher left faded out is drawn again when a
//! binding or IPC switches to it, on the owner's desk (a panel at scale 2, a monitor at 1.25),
//! also with a lock and an unlock in between.
//!
//! The switcher ends by fading out every workspace it did not pick (`workspace_transform <ws>
//! 0.8 0 <dx> 0`), the one it came from included, while that one is still shown. Poise kept that
//! transform, so a later `workspace 1` showed the workspace at opacity 0: no window was drawn.

use std::time::Duration;

use poise_config::PoiseConfig;
use poise_harness::{HeadlessCompositor, WaylandTestClient, wait};
use poise_render::RgbaFrame;
use tempfile::TempDir;

const RED: u32 = 0xFFD0_3020;
const GREEN: u32 = 0xFF20_C040;

fn run(comp: &HeadlessCompositor, command: &str) {
    let reply = comp.run_command(command);
    assert!(!reply.contains("\"success\":false"), "{command}: {reply}");
}

fn desk() -> HeadlessCompositor {
    let mut config = PoiseConfig {
        xwayland: poise_config::XwaylandMode::Disable,
        ..PoiseConfig::default()
    };
    config.appearance.look = poise_config::LookKind::Fx;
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
    client.wait_for_configure();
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

/// Lock the session with a drawn lock surface and wait for `locked`.
fn lock(comp: &HeadlessCompositor) -> WaylandTestClient {
    let mut locker = WaylandTestClient::connect(&comp.wayland_socket);
    let qh = locker.queue.handle();
    let state = &mut locker.state;
    let lock = state.session_lock_mgr.as_ref().unwrap().lock(&qh, ());
    let surface = state.compositor.as_ref().unwrap().create_surface(&qh, ());
    let lock_surface = lock.get_lock_surface(&surface, state.output.as_ref().unwrap(), &qh, ());
    state.surface = Some(surface);
    state.session_lock = Some(lock);
    state.lock_surface = Some(lock_surface);
    assert!(
        locker.pump_until(|s| s.session_locked_event && s.pending_lock_configure.is_some()),
        "session must lock"
    );
    let (serial, _, _) = locker.state.pending_lock_configure.take().unwrap();
    locker
        .state
        .lock_surface
        .as_ref()
        .unwrap()
        .ack_configure(serial);
    locker.commit_solid_shm_buffer(0xFF10_1014);
    locker
}

fn unlock(locker: &mut WaylandTestClient) {
    locker
        .state
        .session_lock
        .take()
        .unwrap()
        .unlock_and_destroy();
    locker.pump(Duration::from_millis(60));
}

#[test]
fn a_workspace_the_switcher_faded_out_is_drawn_when_switched_to() {
    switch_back(false);
}

#[test]
fn a_workspace_the_switcher_faded_out_is_drawn_when_switched_to_after_an_unlock() {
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

    // swaypplet-jump on the panel: open the row, Tab to workspace 5, release Super.
    for cmd in [
        r#"workspace_transform "5" 0.8 0 1061 0"#,
        r#"workspace_transform "1" 0.8 1 0 0; workspace_transform "5" 0.8 0.85 1061 0"#,
        r#"workspace_transform "1" 0.8 0.85 -1061 0; workspace_transform "5" 0.8 1 0 0"#,
        r#"workspace_transform "1" 0.8 0 -1061 0; workspace 5; workspace_transform "5" 1 1 0 0"#,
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
