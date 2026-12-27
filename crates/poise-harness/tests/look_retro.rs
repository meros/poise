//! Tier 3: the i3 WM with the retro look (`appearance.look = "retro"`, `--look retro`).
//! Configures leave room for the retro title bar and border, presses on its parts reach the WM, and
//! the shell's system menu opens from the box.

use std::time::Duration;

use poise_config::{LookKind, PoiseConfig};
use poise_harness::input_client::InputTestClient;
use poise_harness::{AppBar, HeadlessCompositor, WaylandTestClient};

const W: u32 = 1280;
const H: u32 = 720;
/// Of the retro look at scale 1: the resize border, and the title bar with its line.
const BORDER: i32 = 5;
const TITLE: i32 = 21;
/// A row of the menu, and the line between two groups of them.
const ROW: i32 = 20;
const SEPARATOR: i32 = 8;

fn retro() -> HeadlessCompositor {
    let mut config = PoiseConfig::default();
    config.layout.inner_gap = 0.0;
    config.layout.outer_gap = 0.0;
    config.appearance.animate_layout = false;
    config.appearance.look = LookKind::Retro;
    config.xwayland = poise_config::XwaylandMode::Disable;
    HeadlessCompositor::start_with_config(W, H, config)
}

/// An app that leaves its title bar to the compositor.
fn open(app: &mut WaylandTestClient, title: &str, app_id: &str) {
    app.open_toplevel_asking(title, app_id, AppBar::Server);
    app.commit_solid_shm_buffer(0xFF33_66AA);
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
    let comp = retro();
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    open(&mut app, "Notes", "notes");
    let size = app.wait_for_size((W as i32 - 2 * BORDER, H as i32 - 2 * BORDER - TITLE));
    assert_eq!(size, (W as i32 - 2 * BORDER, H as i32 - 2 * BORDER - TITLE));
}

#[test]
fn a_title_click_focuses_and_a_double_click_on_the_box_closes() {
    let comp = retro();
    let mut left = WaylandTestClient::connect(&comp.wayland_socket);
    open(&mut left, "Editor", "editor");
    left.commit_solid_shm_buffer(0xffff_ffff);
    let mut right = WaylandTestClient::connect(&comp.wayland_socket);
    open(&mut right, "Cards", "cards");
    right.commit_solid_shm_buffer(0xffff_ffff);
    comp.tick_ms(16.0);
    assert_eq!(find(&tree(&comp), "cards").unwrap()["focused"], true);

    let mut ptr = InputTestClient::connect(&comp.wayland_socket);
    ptr.create_virtual_pointer();
    // The middle of the left tile's title bar.
    let title_y = (BORDER + TITLE / 2) as u32;
    click(&mut ptr, W / 4, title_y);
    comp.tick_ms(16.0);
    assert_eq!(find(&tree(&comp), "editor").unwrap()["focused"], true);

    // One click on the box opens the system menu and does not close; two close.
    let box_x = (BORDER + 9) as u32;
    click(&mut ptr, box_x, title_y);
    comp.tick_ms(16.0);
    left.pump(Duration::from_millis(50));
    assert!(!left.state.close_requested, "one click asked it to close");
    // Past the double-click time, so the next two clicks are a pair of their own.
    std::thread::sleep(Duration::from_millis(450));
    click(&mut ptr, box_x, title_y);
    click(&mut ptr, box_x, title_y);
    let closed = left.pump_until(|state| state.close_requested);
    assert!(
        closed,
        "a double click on the box did not ask the window to close"
    );
    assert!(!right.state.close_requested);
}

/// Drawn by the real compositor: the focused tile has a blue title bar, the other a grey one.
#[test]
fn the_compositor_draws_31_title_bars() {
    let mut config = PoiseConfig::default();
    config.layout.inner_gap = 0.0;
    config.layout.outer_gap = 0.0;
    config.appearance.animate_layout = false;
    config.appearance.look = LookKind::Retro;
    config.xwayland = poise_config::XwaylandMode::Disable;
    let comp = HeadlessCompositor::start_with_gles(W, H, config, true);
    let mut left = WaylandTestClient::connect(&comp.wayland_socket);
    open(&mut left, "Editor - letter", "editor");
    left.commit_solid_shm_buffer(0xffff_ffff);
    let mut right = WaylandTestClient::connect(&comp.wayland_socket);
    open(&mut right, "Cards", "cards");
    right.commit_solid_shm_buffer(0xffff_ffff);
    // The left window answers the configure that makes room for the right one: the layout
    // applies then (the settle rule).
    left.pump(Duration::from_millis(20));
    comp.tick_ms(16.0);
    let path = std::env::temp_dir().join("poise-retro-compositor.png");
    let (frame, _) = comp.capture_png(&path);
    let y = (BORDER + 3) as u32;
    let focused = frame.pixel(W * 3 / 4 + 100, y);
    let other = frame.pixel(W / 4 + 100, y);
    assert!(
        focused[2] > 100 && focused[0] < 40 && focused[1] < 60,
        "focused title {focused:?}"
    );
    assert!(
        other[..3].iter().all(|c| (180..200).contains(c)),
        "other title {other:?}"
    );
}

/// The middle of an entry of the menu, which opens at the top of the content, inside a line:
/// Restore, Move, Size, Minimize, Maximize, a separator, Close.
fn menu_entry_y(index: i32) -> u32 {
    let above = if index >= 6 {
        (index - 1) * ROW + SEPARATOR
    } else {
        index * ROW
    };
    (BORDER + TITLE + 1 + above + ROW / 2) as u32
}

#[test]
fn a_click_on_the_box_opens_the_system_menu_and_its_entries_act() {
    let comp = retro();
    let mut left = WaylandTestClient::connect(&comp.wayland_socket);
    open(&mut left, "Editor", "editor");
    left.commit_solid_shm_buffer(0xffff_ffff);
    let mut right = WaylandTestClient::connect(&comp.wayland_socket);
    open(&mut right, "Cards", "cards");
    right.commit_solid_shm_buffer(0xffff_ffff);
    comp.tick_ms(16.0);

    let mut ptr = InputTestClient::connect(&comp.wayland_socket);
    ptr.create_virtual_pointer();
    let title_y = (BORDER + TITLE / 2) as u32;
    let box_x = (BORDER + 9) as u32;
    click(&mut ptr, box_x, title_y);
    comp.tick_ms(16.0);
    assert_eq!(
        find(&tree(&comp), "editor").unwrap()["focused"],
        true,
        "opening the menu focuses its window"
    );

    // i3 cannot minimise a window: the entry is drawn, greyed, and does nothing.
    click(&mut ptr, 40, menu_entry_y(3));
    comp.tick_ms(16.0);
    left.pump(Duration::from_millis(50));
    assert!(!left.state.close_requested);

    // The menu is still open, and Close closes the window it belongs to.
    click(&mut ptr, 40, menu_entry_y(6));
    let closed = left.pump_until(|state| state.close_requested);
    assert!(closed, "Close in the system menu did not close the window");
    right.pump(Duration::from_millis(50));
    assert!(!right.state.close_requested);
}

#[test]
fn a_click_outside_closes_the_menu_and_maximize_makes_the_window_fullscreen() {
    let comp = retro();
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    open(&mut app, "Notes", "notes");
    app.commit_solid_shm_buffer(0xffff_ffff);
    comp.tick_ms(16.0);

    let mut ptr = InputTestClient::connect(&comp.wayland_socket);
    ptr.create_virtual_pointer();
    let title_y = (BORDER + TITLE / 2) as u32;
    let box_x = (BORDER + 9) as u32;
    click(&mut ptr, box_x, title_y);
    comp.tick_ms(16.0);
    // A click on the title closes the menu, and does nothing else.
    click(&mut ptr, W / 2, title_y);
    comp.tick_ms(16.0);
    // Where Close was is now the window's content.
    click(&mut ptr, 40, menu_entry_y(6));
    comp.tick_ms(16.0);
    app.pump(Duration::from_millis(50));
    assert!(!app.state.close_requested, "the menu stayed open");
    assert_eq!(find(&tree(&comp), "notes").unwrap()["fullscreen_mode"], 0);

    click(&mut ptr, box_x, title_y);
    comp.tick_ms(16.0);
    click(&mut ptr, 40, menu_entry_y(4));
    comp.tick_ms(16.0);
    assert_eq!(
        find(&tree(&comp), "notes").unwrap()["fullscreen_mode"],
        1,
        "Maximize makes the i3 window fullscreen"
    );
}

/// The keys of an open menu: Down marks the first entry that can act, here Maximize, and Return
/// chooses it. Escape closes the menu.
#[test]
fn the_keyboard_works_in_the_system_menu() {
    const ESCAPE: u32 = 1;
    const RETURN: u32 = 28;
    const DOWN: u32 = 108;
    let comp = retro();
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel_asking("Notes", "notes", AppBar::Server);
    app.commit_solid_shm_buffer(0xffff_ffff);
    comp.tick_ms(16.0);
    let mut ptr = InputTestClient::connect(&comp.wayland_socket);
    ptr.create_virtual_pointer();
    let press = |key: u32| {
        comp.run_command(&format!("poise_key {key} 1"));
        comp.run_command(&format!("poise_key {key} 0"));
        comp.tick_ms(16.0);
    };
    let fullscreen = || find(&tree(&comp), "notes").unwrap()["fullscreen_mode"].clone();
    let (box_x, title_y) = ((BORDER + 9) as u32, (BORDER + TITLE / 2) as u32);

    click(&mut ptr, box_x, title_y);
    comp.tick_ms(16.0);
    press(ESCAPE);
    press(DOWN);
    press(RETURN);
    assert_eq!(fullscreen(), 0, "Escape closed it");

    // Later than a double click, which closes the window.
    std::thread::sleep(std::time::Duration::from_millis(450));
    click(&mut ptr, box_x, title_y);
    comp.tick_ms(16.0);
    press(DOWN);
    press(RETURN);
    assert_eq!(fullscreen(), 1);
}

/// The title bar of a floating window hides what is behind it: an edge between two tiles, and the
/// tiles from Super and the left button.
#[test]
fn the_title_of_a_floating_window_hides_the_tiles_behind_it() {
    let comp = retro();
    let mut apps = Vec::new();
    for name in ["left", "right", "above"] {
        let mut app = WaylandTestClient::connect(&comp.wayland_socket);
        app.open_toplevel_asking(name, name, AppBar::Server);
        app.commit_solid_shm_buffer(0xffff_ffff);
        apps.push(app);
    }
    comp.run_command("floating enable, resize set 400 300, move absolute position 440 200");
    comp.tick_ms(16.0);
    let rect = |name: &str| {
        let tree = tree(&comp);
        let rect = &find(&tree, name).expect("open")["rect"];
        ["x", "y", "width"].map(|k| rect[k].as_i64().expect("a number"))
    };
    let (left, above) = (rect("left"), rect("above"));
    // As in sway, the title is above the rect.
    let title = i64::from(TITLE / 2);
    for modifier in [false, true] {
        let y = rect("above")[1] - title;
        comp.run_command(&format!("poise_motion_abs {} {y}", W / 2));
        comp.tick_ms(16.0);
        comp.run_command(&format!("poise_key 125 {}", u8::from(modifier)));
        comp.run_command("poise_button 272 1");
        comp.run_command("poise_key 125 0");
        comp.run_command(&format!("poise_motion_abs {} {}", W / 2, y + 40));
        comp.run_command("poise_button 272 0");
        comp.tick_ms(16.0);
    }
    assert_eq!(rect("left"), left, "the edge stays");
    assert_eq!(rect("above"), [above[0], above[1] + 80, above[2]]);
}
