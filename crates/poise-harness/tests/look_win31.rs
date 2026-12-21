//! Tier 3: the i3 WM with the Windows 3.1 look (`appearance.look = "win31"`, `--look win31`).
//! Configures leave room for the 3.1 title bar and border, and presses on its parts reach the WM.

use std::time::Duration;

use poise_config::{LookKind, PoiseConfig};
use poise_harness::input_client::InputTestClient;
use poise_harness::{HeadlessCompositor, WaylandTestClient};

const W: u32 = 1280;
const H: u32 = 720;
/// Of the 3.1 look at scale 1: the resize border, and the title bar with its line.
const BORDER: i32 = 4;
const TITLE: i32 = 19;

fn win31() -> HeadlessCompositor {
    let mut config = PoiseConfig::default();
    config.layout.inner_gap = 0.0;
    config.layout.outer_gap = 0.0;
    config.appearance.animate_layout = false;
    config.appearance.look = LookKind::Win31;
    config.xwayland = poise_config::XwaylandMode::Disable;
    HeadlessCompositor::start_with_config(W, H, config)
}

fn find<'a>(node: &'a serde_json::Value, app_id: &str) -> Option<&'a serde_json::Value> {
    if node["app_id"] == app_id {
        return Some(node);
    }
    node["nodes"]
        .as_array()
        .into_iter()
        .chain(node["floating_nodes"].as_array())
        .flatten()
        .find_map(|n| find(n, app_id))
}

fn tree(comp: &HeadlessCompositor) -> serde_json::Value {
    serde_json::to_value(comp.get_tree()).expect("tree")
}

fn click(ptr: &mut InputTestClient, x: u32, y: u32) {
    ptr.virtual_pointer_motion_absolute(x, y, W, H);
    ptr.virtual_pointer_button(0x110, true);
    ptr.virtual_pointer_button(0x110, false);
}

#[test]
fn a_lone_window_is_told_the_size_inside_the_31_frame() {
    let comp = win31();
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("Notepad", "notepad");
    let size = app.wait_for_size(
        (W as i32 - 2 * BORDER, H as i32 - 2 * BORDER - TITLE),
        Duration::from_secs(5),
    );
    assert_eq!(size, (W as i32 - 2 * BORDER, H as i32 - 2 * BORDER - TITLE));
}

#[test]
fn a_title_click_focuses_and_a_double_click_on_the_box_closes() {
    let comp = win31();
    let mut left = WaylandTestClient::connect(&comp.wayland_socket);
    left.open_toplevel("Write", "write");
    left.commit_solid_shm_buffer(0xffff_ffff);
    let mut right = WaylandTestClient::connect(&comp.wayland_socket);
    right.open_toplevel("Cardfile", "cardfile");
    right.commit_solid_shm_buffer(0xffff_ffff);
    comp.tick_ms(16.0);
    assert_eq!(find(&tree(&comp), "cardfile").unwrap()["focused"], true);

    let mut ptr = InputTestClient::connect(&comp.wayland_socket);
    ptr.create_virtual_pointer();
    // The middle of the left tile's title bar.
    let title_y = (BORDER + TITLE / 2) as u32;
    click(&mut ptr, W / 4, title_y);
    comp.tick_ms(16.0);
    assert_eq!(find(&tree(&comp), "write").unwrap()["focused"], true);

    // One click on the box does not close; two do, as in 3.1.
    let box_x = (BORDER + 9) as u32;
    click(&mut ptr, box_x, title_y);
    comp.tick_ms(16.0);
    left.pump(Duration::from_millis(50));
    assert!(!left.state.close_requested, "one click asked it to close");
    // Past the double-click time, so the next two clicks are a pair of their own.
    std::thread::sleep(Duration::from_millis(450));
    click(&mut ptr, box_x, title_y);
    click(&mut ptr, box_x, title_y);
    let mut closed = false;
    for _ in 0..100 {
        left.pump(Duration::from_millis(10));
        if left.state.close_requested {
            closed = true;
            break;
        }
    }
    assert!(
        closed,
        "a double click on the box did not ask the window to close"
    );
    assert!(!right.state.close_requested);
}

/// Drawn by the real compositor: the focused tile has a blue title bar, the other a white one.
#[test]
fn the_compositor_draws_31_title_bars() {
    let mut config = PoiseConfig::default();
    config.layout.inner_gap = 0.0;
    config.layout.outer_gap = 0.0;
    config.appearance.animate_layout = false;
    config.appearance.look = LookKind::Win31;
    config.xwayland = poise_config::XwaylandMode::Disable;
    let comp = HeadlessCompositor::start_with_gles(W, H, config, true);
    let mut left = WaylandTestClient::connect(&comp.wayland_socket);
    left.open_toplevel("Write - LETTER.WRI", "write");
    left.commit_solid_shm_buffer(0xffff_ffff);
    let mut right = WaylandTestClient::connect(&comp.wayland_socket);
    right.open_toplevel("Cardfile", "cardfile");
    right.commit_solid_shm_buffer(0xffff_ffff);
    comp.tick_ms(16.0);
    let path = std::env::var_os("POISE_WIN31_SHOT").map_or_else(
        || std::env::temp_dir().join("poise-win31-compositor.png"),
        std::path::PathBuf::from,
    );
    let (frame, _) = comp.capture_png(&path);
    let y = (BORDER + 3) as u32;
    let focused = frame.pixel(W * 3 / 4 + 100, y);
    let other = frame.pixel(W / 4 + 100, y);
    assert!(
        focused[2] > 100 && focused[0] < 30 && focused[1] < 30,
        "focused title {focused:?}"
    );
    assert!(other[..3].iter().all(|c| *c > 230), "other title {other:?}");
}
