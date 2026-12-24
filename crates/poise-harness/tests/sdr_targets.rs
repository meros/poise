//! A real Poise start on an SDR output draws into sRGB8 targets and keeps half-size frost copies
//! (G2). Both are the renderer's defaults, so no backend has a setting to forget: G2's first
//! landing made them as settings that no backend called, and the session kept RGBA16F targets
//! and full-size frost for weeks while every test passed.

use std::time::Duration;

use poise_harness::{HeadlessCompositor, WaylandTestClient};

const W: u64 = 1280;
const H: u64 = 800;

fn renderer_memory(comp: &HeadlessCompositor) -> serde_json::Value {
    let dump: serde_json::Value =
        serde_json::from_str(&comp.run_command("poise_debug_dump")).expect("debug dump json");
    dump["backend"]["gpu_memory"]["renderer"].clone()
}

#[test]
fn an_sdr_output_holds_srgb8_targets_and_half_size_frost() {
    let mut config = poise_config::PoiseConfig {
        xwayland: poise_config::XwaylandMode::Disable,
        ..poise_config::PoiseConfig::default()
    };
    config.appearance.animate_layout = false;
    let comp = HeadlessCompositor::start_with_gles(W as u32, H as u32, config, false);

    let mut client = WaylandTestClient::connect(&comp.wayland_socket);
    client.open_toplevel("glassy", "glassy");
    let reply = comp.run_command("blur enable");
    assert!(reply.contains("\"success\": true"), "{reply}");
    for _ in 0..3 {
        client.pump(Duration::from_millis(30));
        // Translucent, so the blur behind it is drawn.
        client.commit_solid_shm_buffer(0x8020_2020);
    }
    comp.tick_ms(100.0);
    let _ = comp.capture_png(std::env::temp_dir().join("poise-sdr-targets.png"));

    let memory = renderer_memory(&comp);
    let bytes = |kind: &str| {
        memory[kind]
            .as_u64()
            .unwrap_or_else(|| panic!("{kind}: {memory}"))
    };
    let full = W * H * 4;
    let frost = W.div_ceil(2) * H.div_ceil(2) * 4;
    assert_eq!(
        bytes("scene"),
        full,
        "the scene is sRGB8, 4 bytes a pixel: {memory}"
    );
    let glass = bytes("glass");
    assert!(
        glass == full + frost || glass == full + 2 * frost,
        "a full sharp copy and half-size frost copies: {memory}"
    );
    assert!(bytes("blur_pyramid") > 0, "the blur was drawn: {memory}");
}
