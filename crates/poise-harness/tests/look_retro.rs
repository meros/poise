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

/// The middle of the entries of the menu of a tile, which opens at the top of the content, inside a
/// line: Minimize, Maximize, a separator, Close.
const fn menu_entry_y(rows: i32, separators: i32) -> u32 {
    (BORDER + TITLE + 1 + rows * ROW + separators * SEPARATOR + ROW / 2) as u32
}
const MINIMISE: u32 = menu_entry_y(0, 0);
const MAXIMISE: u32 = menu_entry_y(1, 0);
const CLOSE: u32 = menu_entry_y(2, 1);
/// Between Maximize and Close.
const BETWEEN: u32 = CLOSE - (ROW + SEPARATOR) as u32 / 2;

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

    // The line between two entries does nothing.
    click(&mut ptr, 40, BETWEEN);
    comp.tick_ms(16.0);
    left.pump(Duration::from_millis(50));
    assert!(!left.state.close_requested);

    // The menu is still open, and Close closes the window it belongs to.
    click(&mut ptr, 40, CLOSE);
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
    click(&mut ptr, 40, CLOSE);
    comp.tick_ms(16.0);
    app.pump(Duration::from_millis(50));
    assert!(!app.state.close_requested, "the menu stayed open");
    assert_eq!(find(&tree(&comp), "notes").unwrap()["fullscreen_mode"], 0);

    click(&mut ptr, box_x, title_y);
    comp.tick_ms(16.0);
    click(&mut ptr, 40, MAXIMISE);
    comp.tick_ms(16.0);
    assert_eq!(
        find(&tree(&comp), "notes").unwrap()["fullscreen_mode"],
        1,
        "Maximize makes the i3 window fullscreen"
    );
}

/// The keys of an open menu: Down marks the first entry, here Minimize, then Maximize, and
/// Return chooses it. Escape closes the menu.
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

/// Some windows with server bars, and a pointer and keys that a device makes.
struct Desk {
    comp: HeadlessCompositor,
    apps: Vec<(String, WaylandTestClient)>,
}

const LEFT: u32 = 272;
const RIGHT: u32 = 273;

impl Desk {
    fn new(look: LookKind, names: &[&str]) -> Self {
        let mut config = PoiseConfig::default();
        config.layout.inner_gap = 0.0;
        config.layout.outer_gap = 0.0;
        config.appearance.animate_layout = false;
        config.appearance.look = look;
        config.xwayland = poise_config::XwaylandMode::Disable;
        let mut desk = Self {
            comp: HeadlessCompositor::start_with_config(W, H, config),
            apps: Vec::new(),
        };
        for name in names {
            let mut app = WaylandTestClient::connect(&desk.comp.wayland_socket);
            open(&mut app, name, name);
            desk.apps.push((name.to_string(), app));
        }
        desk.settle();
        desk
    }

    fn settle(&mut self) {
        for _ in 0..3 {
            for (_, app) in &mut self.apps {
                app.pump(Duration::from_millis(10));
            }
            self.comp.tick_ms(16.0);
        }
    }

    fn run(&mut self, command: &str) {
        let reply = self.comp.run_command(command);
        assert!(reply.contains("\"success\": true"), "{command}: {reply}");
        self.settle();
    }

    fn to(&self, x: i32, y: i32) {
        self.comp.run_command(&format!("poise_motion_abs {x} {y}"));
        self.comp.tick_ms(16.0);
    }

    fn button(&self, button: u32, down: bool) {
        let down = u8::from(down);
        self.comp
            .run_command(&format!("poise_button {button} {down}"));
        self.comp.tick_ms(16.0);
    }

    fn click(&mut self, button: u32, x: i32, y: i32) {
        self.to(x, y);
        self.button(button, true);
        self.button(button, false);
        self.settle();
    }

    /// A drag with the left button, in steps as a hand makes it.
    fn drag(&mut self, from: (i32, i32), to: (i32, i32)) {
        self.to(from.0, from.1);
        self.button(LEFT, true);
        for step in 1..=4 {
            let at = |a: i32, b: i32| a + (b - a) * step / 4;
            self.to(at(from.0, to.0), at(from.1, to.1));
        }
        self.button(LEFT, false);
        self.settle();
    }

    fn node(&self, name: &str) -> serde_json::Value {
        find(&tree(&self.comp), name).expect("open").clone()
    }

    fn x(&self, name: &str) -> i64 {
        self.node(name)["rect"]["x"].as_i64().expect("a number")
    }

    fn focused(&self) -> String {
        let names = self.apps.iter().map(|(name, _)| name);
        let mut on = names.filter(|name| self.node(name)["focused"] == true);
        on.next().cloned().unwrap_or_default()
    }

    fn asked_to_close(&mut self, name: &str) -> bool {
        self.settle();
        let mut apps = self.apps.iter();
        let (_, app) = apps.find(|(n, _)| n == name).expect("open");
        app.state.close_requested
    }
}

const TITLE_Y: i32 = BORDER + TITLE / 2;

/// Without a modifier: a press on the title of a tile focuses it, and a drag puts it elsewhere. A
/// hand that shakes a little moves nothing.
#[test]
fn a_tile_goes_where_its_title_is_dragged() {
    let mut desk = Desk::new(LookKind::Retro, &["one", "two"]);
    assert_eq!(desk.focused(), "two");
    desk.to(200, TITLE_Y);
    desk.button(LEFT, true);
    assert_eq!(desk.focused(), "one", "at once, not on release");
    desk.to(202, TITLE_Y);
    desk.button(LEFT, false);
    desk.settle();
    assert!(desk.x("one") < desk.x("two"));

    let half = W as i32 / 2;
    desk.drag((200, TITLE_Y), (half + half * 9 / 10, H as i32 / 2));
    assert!(desk.x("one") > desk.x("two"), "it lies on the other side");
    assert_eq!(desk.focused(), "one");
    desk.run("poise_undo");
    assert!(desk.x("one") < desk.x("two"));
}

/// Tabs are the same to the pointer in every look: a click shows one, the wheel goes on to the
/// next, the middle button closes, and a drag takes its window out.
#[test]
fn tabs_work_the_same_in_both_looks() {
    for look in [LookKind::Edge, LookKind::Retro] {
        let mut desk = Desk::new(look, &["one", "two", "three"]);
        desk.run("layout tabbed");
        let third = W as i32 / 3;
        let middle = |i: i32| third * i + third / 2;
        desk.click(LEFT, middle(0), 8);
        assert_eq!(desk.focused(), "one", "{look:?}");

        let mut wheel = InputTestClient::connect(&desk.comp.wayland_socket);
        wheel.create_virtual_pointer();
        wheel.virtual_pointer_motion_absolute(middle(0) as u32, 8, W, H);
        wheel.virtual_pointer_scroll(15.0);
        desk.settle();
        assert_eq!(desk.focused(), "two", "{look:?}: the wheel");

        desk.click(274, middle(1), 8);
        assert!(desk.asked_to_close("two"), "{look:?}: the middle button");
        assert!(!desk.asked_to_close("one"), "{look:?}");

        // To the right edge of the screen: beside the others now.
        desk.drag((middle(2), 8), (W as i32 - 4, H as i32 / 2));
        assert_eq!(desk.focused(), "three", "{look:?}");
        assert!(desk.x("three") > desk.x("one"), "{look:?}: out of the tabs");
    }
}

/// The right button on a title or a tab opens the menu there, and so does `poise_window_menu`, also
/// for a window that has no title.
#[test]
fn the_menu_opens_from_a_title_a_tab_and_a_command() {
    let mut desk = Desk::new(LookKind::Retro, &["one", "two"]);
    let half = W as i32 / 2;
    let close = CLOSE as i32;
    desk.click(RIGHT, 200, TITLE_Y);
    assert_eq!(desk.focused(), "one");
    desk.click(LEFT, 40, close);
    assert!(desk.asked_to_close("one"));

    // Below the tabs, whose windows have a border and no bar.
    desk.run("layout tabbed");
    desk.click(RIGHT, half + 100, 8);
    assert_eq!(desk.focused(), "two");
    // The menu begins as high as with a title of its own.
    desk.click(LEFT, 40, close);
    assert!(desk.asked_to_close("two"));

    let mut desk = Desk::new(LookKind::Retro, &["plain"]);
    desk.run("border pixel 5");
    desk.run("poise_window_menu");
    desk.run("poise_window_menu");
    desk.click(LEFT, 40, close - TITLE);
    assert!(!desk.asked_to_close("plain"), "twice closes the menu");
    desk.run("poise_window_menu");
    desk.click(LEFT, 40, close - TITLE);
    assert!(desk.asked_to_close("plain"));
}

/// "Minimize" is the scratchpad, and `scratchpad show` brings the window back.
#[test]
fn minimize_sends_a_window_to_the_scratchpad() {
    let mut desk = Desk::new(LookKind::Retro, &["one", "two"]);
    desk.click(LEFT, BORDER + 9, TITLE_Y);
    desk.click(LEFT, 40, MINIMISE as i32);
    assert_eq!(desk.node("one")["visible"], false);
    assert_eq!(desk.focused(), "two");
    desk.run("scratchpad show");
    assert_eq!(desk.node("one")["visible"], true);
    assert_eq!(desk.focused(), "one");
}

/// The size that a lone window is told: what the frame and the title leave.
fn told(app: &mut WaylandTestClient, border: i32, title: i32) {
    let size = (W as i32 - 2 * border, H as i32 - 2 * border - title);
    assert_eq!(app.wait_for_size(size), size);
}

/// What the config and commands say about frames and titles counts in this look, at once and after
/// another look had the screen.
#[test]
fn settings_change_the_frame_and_the_title() {
    let mut desk = Desk::new(LookKind::Retro, &["notes"]);
    let mut check = |command: &str, border: i32, title: i32| {
        desk.run(command);
        told(&mut desk.apps[0].1, border, title);
    };
    check("nop", BORDER, TITLE);
    check("default_border normal 2", 2, TITLE);
    // 24 px of text, and room around it.
    check("font pango:Sans 18", 2, 34);
    check("poise_look edge", 2, 0);
    check("poise_look retro", 2, 34);
}

/// A wallpaper program draws below the windows and above the desktop of the look.
#[test]
fn a_wallpaper_program_is_seen() {
    use wayland_protocols_wlr::layer_shell::v1::client::{
        zwlr_layer_shell_v1::Layer, zwlr_layer_surface_v1::KeyboardInteractivity,
    };
    let mut config = PoiseConfig::default();
    config.appearance.look = LookKind::Retro;
    config.xwayland = poise_config::XwaylandMode::Disable;
    let comp = HeadlessCompositor::start_with_gles(W, H, config, true);
    let bare = comp.capture().pixel(W / 2, 40);
    assert!(
        bare[1].abs_diff(0x4f) <= 1,
        "the desktop of the look: {bare:?}"
    );
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_layer_surface_configured(
        Layer::Background,
        "wallpaper",
        wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::Anchor::all(),
        (0, 0, 0, 0),
        (W, H),
        -1,
        KeyboardInteractivity::None,
        None,
    );
    app.commit_solid_shm_buffer(0xFFCC_3311);
    app.pump(Duration::from_millis(20));
    comp.tick_ms(16.0);
    let seen = comp.capture().pixel(W / 2, 40);
    assert_eq!(seen[..3], [0xCC, 0x33, 0x11]);
}
