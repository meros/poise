//! `--renderer vulkan`: the same pictures as GLES through the whole compositor, and GLES when Vulkan
//! cannot start. And what `auto` takes. On Lavapipe and llvmpipe.

use std::time::Duration;

use poise_config::PoiseConfig;
use poise_golden::Golden as _;
use poise_harness::capture::CaptureClient;
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use poise_render::{RendererPreference, RgbaFrame};
use tempfile::TempDir;

const W: u32 = 480;
const H: u32 = 270;

struct Desk {
    comp: HeadlessCompositor,
    left: WaylandTestClient,
    _right: WaylandTestClient,
}

/// Two windows with the default borders, shadows and rounded corners.
fn desk(renderer: RendererPreference) -> Desk {
    let mut config = PoiseConfig::default();
    config.appearance.animate_layout = false;
    let comp = HeadlessCompositor::start_with_renderer(W, H, config, renderer);
    let mut clients = [("left", 0xFFD0_3020), ("right", 0x8020_4060)].map(|(name, color)| {
        let mut client = WaylandTestClient::connect(&comp.wayland_socket);
        client.open_toplevel(name, name);
        (client, color)
    });
    for (client, color) in &mut clients {
        client.pump(Duration::from_millis(80));
        client.commit_solid_shm_buffer(*color);
        client.pump(Duration::from_millis(80));
    }
    comp.tick_ms(2000.0);
    let [(left, _), (right, _)] = clients;
    Desk {
        comp,
        left,
        _right: right,
    }
}

impl Desk {
    fn renderer(&self) -> serde_json::Value {
        let dump = self.comp.inspect("dump");
        let dump: serde_json::Value = serde_json::from_str(&dump).expect("debug dump");
        find(&dump, "renderer").expect("the dump names the renderer")
    }

    fn png(&self) -> RgbaFrame {
        let tmp = TempDir::new().unwrap();
        self.comp.capture_png(tmp.path().join("shot.png")).0
    }

    fn capture(&self, region: Option<(i32, i32, i32, i32)>) -> RgbaFrame {
        CaptureClient::connect(&self.comp.wayland_socket)
            .capture_wlr(region)
            .expect("a capture")
    }
}

/// The object `key` that names an active renderer, wherever the shell puts the engine's part.
fn find(value: &serde_json::Value, key: &str) -> Option<serde_json::Value> {
    let map = value.as_object()?;
    if let Some(found) = map.get(key).filter(|v| v.get("active").is_some()) {
        return Some(found.clone());
    }
    map.values().find_map(|v| find(v, key))
}

/// The looser half of the renderers' own comparison (`poise-render/tests/support/mirror.rs`): the
/// windows have shadows.
fn assert_same(what: &str, vulkan: &RgbaFrame, gles: &RgbaFrame) {
    let (diff, _) = vulkan.diff(gles, 4).expect("pictures of one size");
    let most = (vulkan.width * vulkan.height) as usize / 1000;
    assert!(
        diff.differing_pixels <= most,
        "{what}: Vulkan does not match GLES: {diff:?}"
    );
}

#[test]
fn a_vulkan_session_looks_as_a_gles_session() {
    let mut vulkan = desk(RendererPreference::Vulkan);
    let mut gles = desk(RendererPreference::Gles);
    assert_eq!(vulkan.renderer()["active"], "vulkan");
    assert_eq!(gles.renderer()["active"], "gles", "auto is GLES");
    assert_same("the desktop", &vulkan.png(), &gles.png());
    assert_same("a capture", &vulkan.capture(None), &gles.capture(None));
    let region = Some((150, 40, 201, 97));
    assert_same("a part", &vulkan.capture(region), &gles.capture(region));

    // A new picture in the same buffer reaches the renderer.
    let before = vulkan.png();
    for desk in [&mut vulkan, &mut gles] {
        desk.left.commit_solid_shm_buffer(0xFF20_C040);
        desk.left.pump(Duration::from_millis(120));
    }
    let after = vulkan.png();
    assert!(after.diff(&before, 20).unwrap().0.differing_pixels > 1000);
    assert_same("after a commit", &after, &gles.png());
}

/// Each test has a process of its own under nextest, so the variable reaches no other.
fn falls_back(how: &str) {
    // SAFETY: set before this process starts another thread that reads the environment.
    unsafe { std::env::set_var("POISE_VULKAN_FAIL", how) };
    let desk = desk(RendererPreference::Vulkan);
    let renderer = desk.renderer();
    assert_eq!(renderer["asked_for"], "vulkan");
    assert_eq!(renderer["active"], "gles");
    let why = renderer["why_not"].as_str().expect("a reason");
    assert!(why.contains(how), "{why}");
    // It draws: the red window is there.
    let red = |p: [u8; 4]| p[0] > 150 && p[2] < 90;
    let shot = desk.png();
    assert!((0..W).any(|x| red(shot.pixel(x, H / 2))), "no window");
}

#[test]
fn gles_draws_when_vulkan_has_no_device() {
    falls_back("start");
}

#[test]
fn gles_draws_when_vulkans_first_frame_fails() {
    falls_back("frame");
}

/// The renderer that `asked_for` leads to, with or without the user's `no-vulkan` file, where `auto`
/// may take a software Vulkan as it takes a real GPU.
fn chosen(asked_for: RendererPreference, no_vulkan: bool) -> serde_json::Value {
    let home = TempDir::new().unwrap();
    // SAFETY: as in `falls_back`.
    unsafe {
        std::env::set_var("POISE_TEST_AUTO_SOFTWARE", "1");
        std::env::set_var("XDG_CONFIG_HOME", home.path());
    }
    if no_vulkan {
        std::fs::create_dir(home.path().join("poise")).unwrap();
        std::fs::write(home.path().join("poise/no-vulkan"), "").unwrap();
    }
    desk(asked_for).renderer()
}

#[test]
fn auto_is_vulkan() {
    let renderer = chosen(RendererPreference::Auto, false);
    assert_eq!(renderer["asked_for"], "auto");
    assert_eq!(renderer["active"], "vulkan", "{renderer}");
}

#[test]
fn auto_is_gles_while_the_file_no_vulkan_exists() {
    let renderer = chosen(RendererPreference::Auto, true);
    assert_eq!(renderer["active"], "gles", "{renderer}");
    let why = renderer["why_not"].as_str().expect("a reason");
    assert!(why.contains("no-vulkan"), "{why}");
}

#[test]
fn a_chosen_vulkan_wins_over_the_file() {
    let renderer = chosen(RendererPreference::Vulkan, true);
    assert_eq!(renderer["active"], "vulkan", "{renderer}");
}

#[test]
fn auto_takes_no_software_vulkan_by_itself() {
    let renderer = desk(RendererPreference::Auto).renderer();
    assert_eq!(renderer["active"], "gles", "{renderer}");
    assert!(renderer["why_not"].is_string(), "{renderer}");
}
