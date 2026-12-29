//! Tier 3: `poise_style`, with which a panel gives the parts that Poise draws beside the windows a
//! look of its own (docs/PANELS.md, `part_styles`): what it changes on the screen, that it goes
//! again, and what it leaves alone.
//!
//! `PART_FRAMES=<dir>` keeps the pictures as PNG.

use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::Duration;

use crate::edge_shot::draw_text;
use poise_config::sway::parse_sway_config;
use poise_config::{LookKind, PoiseConfig, WallpaperConfig, XwaylandMode};
use poise_harness::common::{flat_config, run};
use poise_harness::{AppBar, HeadlessCompositor, WaylandTestClient};
use poise_render::RgbaFrame;
use serde_json::Value;

const W: u32 = 1280;
const H: u32 = 800;
const RED: [u8; 3] = [0xe0, 0x18, 0x18];
const GREEN: [u8; 3] = [0x20, 0xa0, 0x30];

fn desk(look: LookKind) -> HeadlessCompositor {
    // The labels say with which key one goes there.
    let keys = "bindsym Mod4+1 workspace number 1\nbindsym Mod4+2 workspace number 2\n";
    let mut config = PoiseConfig {
        xwayland: XwaylandMode::Disable,
        wallpaper: WallpaperConfig {
            path: Some("#2828e6".into()),
            mode: "solid_color".to_string(),
        },
        ..flat_config()
    };
    config.custom_keybindings = parse_sway_config(keys).custom_keybindings;
    config.appearance.look = look;
    config.appearance.animate_layout = true;
    HeadlessCompositor::start_with_gles(W, H, config, true)
}

/// A white window on workspace 2, which does not show and is pinned.
fn pinned(comp: &HeadlessCompositor) -> WaylandTestClient {
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("app", "app");
    app.pump_until(|s| s.configure_count > 0);
    app.commit_solid_shm_buffer(0xFFFF_FFFF);
    app.pump(Duration::from_millis(40));
    run(comp, "move container to workspace 2");
    app.pump(Duration::from_millis(40));
    run(comp, "poise_pin on 2");
    comp.tick_ms(2000.0);
    app
}

/// After every fade.
fn settled(comp: &HeadlessCompositor) -> RgbaFrame {
    for _ in 0..100 {
        comp.tick_ms(16.0);
    }
    let frame = comp.capture();
    if let Some(dir) = std::env::var_os("PART_FRAMES") {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let test = std::thread::current().name().unwrap_or("t").to_string();
        let file = format!(
            "{}-{}.png",
            test.replace("::", "-"),
            NEXT.fetch_add(1, Relaxed)
        );
        let path = std::path::Path::new(&dir).join(file);
        frame.save_png(path).expect("save");
    }
    frame
}

fn near(px: [u8; 4], [r, g, b]: [u8; 3]) -> bool {
    [(px[0], r), (px[1], g), (px[2], b)]
        .iter()
        .all(|(is, want)| is.abs_diff(*want) < 4)
}

fn count(frame: &RgbaFrame, color: [u8; 3]) -> usize {
    let all = (0..H).flat_map(|y| (0..W).map(move |x| (x, y)));
    all.filter(|&(x, y)| near(frame.pixel(x, y), color)).count()
}

fn differ(a: &RgbaFrame, b: &RgbaFrame) -> usize {
    let all = (0..H).flat_map(|y| (0..W).map(move |x| (x, y)));
    all.filter(|&(x, y)| a.pixel(x, y) != b.pixel(x, y)).count()
}

/// In the frame of the only pin, left of its picture.
fn frame_of_the_pin(comp: &HeadlessCompositor) -> (u32, u32) {
    let state: Value = serde_json::from_str(&comp.inspect("overview")).expect("json");
    let rect = &state["pins"][0]["rect"];
    let side = |i: usize| rect[i].as_f64().expect("a number") as u32;
    (side(0) + 4, side(1) + side(3) / 2)
}

#[test]
fn a_pin_takes_a_style_fades_to_it_and_gives_it_back() {
    let comp = desk(LookKind::default());
    let _app = pinned(&comp);
    let (x, y) = frame_of_the_pin(&comp);
    let before = settled(&comp);
    assert!(!near(before.pixel(x, y), RED));

    run(&comp, r##"poise_style card "fill #e01818; shadow off""##);
    comp.tick_ms(48.0);
    let on_the_way = comp.capture().pixel(x, y);
    assert!(!near(on_the_way, RED), "at once: {on_the_way:?}");
    assert_ne!(on_the_way, before.pixel(x, y));
    let styled = settled(&comp).pixel(x, y);
    assert!(near(styled, RED), "{styled:?}");

    // The one part wins over its class, whichever came last.
    run(
        &comp,
        r##"poise_style card.pin "fill #20a030"; poise_style card "fill #e01818""##,
    );
    let pin = settled(&comp).pixel(x, y);
    assert!(near(pin, GREEN), "{pin:?}");

    run(&comp, "poise_style reset");
    assert_eq!(differ(&settled(&comp), &before), 0);
}

#[test]
fn the_labels_of_the_overview_take_one_and_their_keys_follow() {
    let comp = desk(LookKind::default());
    let _app = pinned(&comp);
    run(&comp, "poise_overview open");
    let before = settled(&comp);
    assert_eq!(count(&before, RED), 0);
    run(
        &comp,
        r##"poise_style label.overview "fill #e01818; line none""##,
    );
    let label = count(&settled(&comp), RED);
    assert!(label > 200, "{label}");
    // The key stands on the label and is filled with what goes with it, until it has its own.
    assert_eq!(count(&before, GREEN), 0);
    run(&comp, r##"poise_style key "fill #20a030""##);
    let key = count(&settled(&comp), GREEN);
    assert!(key > 20, "{key}");
    // The switcher has labels of its own.
    run(&comp, "poise_style reset");
    run(&comp, r##"poise_style label.switcher "fill #e01818""##);
    assert_eq!(differ(&settled(&comp), &before), 0);
}

fn window(comp: &HeadlessCompositor, name: &str) -> WaylandTestClient {
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel(name, name);
    app.pump_until(|s| s.configure_count > 0);
    app.commit_solid_shm_buffer(0xFFFF_FFFF);
    app.pump(Duration::from_millis(40));
    app
}

#[test]
fn the_tab_that_shows_takes_a_fill_and_another_with_the_focus() {
    let comp = desk(LookKind::default());
    let _tabs = [window(&comp, "one"), window(&comp, "two")];
    run(&comp, "layout tabbed");
    let before = settled(&comp);
    assert_eq!(count(&before, RED) + count(&before, GREEN), 0);

    run(&comp, r##"poise_style title.current "fill #e01818""##);
    comp.tick_ms(48.0);
    assert_eq!(count(&comp.capture(), RED), 0, "at once");
    let half = count(&settled(&comp), RED);
    // A pill 24 high, half as wide as the screen, without its corners and its text.
    assert!((10_000..16_000).contains(&half), "{half}");

    // With the focus it has its own, and without it that of every tab that shows.
    run(&comp, r##"poise_style title.focused "fill #20a030""##);
    let frame = settled(&comp);
    assert_eq!(count(&frame, RED), 0);
    assert!(count(&frame, GREEN) > 10_000);
    let _beside = {
        run(&comp, "focus parent; splith");
        window(&comp, "three")
    };
    let frame = settled(&comp);
    assert!(count(&frame, RED) > 3_000, "{}", count(&frame, RED));
    assert_eq!(count(&frame, GREEN), 0);
}

#[test]
fn a_title_bar_takes_the_fill_of_titles() {
    let comp = desk(LookKind::default());
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel_asking("app", "app", AppBar::Server);
    app.pump_until(|s| s.configure_count > 0);
    app.commit_solid_shm_buffer(0xFFFF_FFFF);
    app.pump(Duration::from_millis(40));
    run(
        &comp,
        "floating enable, border normal 2, resize set 600 400",
    );
    app.pump(Duration::from_millis(40));
    let before = settled(&comp);
    assert_eq!(count(&before, RED), 0);
    // Nothing is seen through it, however thin its glass is on tabs.
    run(&comp, r##"poise_style title "fill #e0181880""##);
    let bar = count(&settled(&comp), RED);
    assert!(bar > 3_000, "{bar}");
    run(&comp, "poise_style reset");
    assert_eq!(differ(&settled(&comp), &before), 0);
}

#[test]
fn what_is_not_known_is_skipped_and_what_is_wrong_changes_nothing() {
    let comp = desk(LookKind::default());
    let _app = pinned(&comp);
    let (x, y) = frame_of_the_pin(&comp);
    let before = settled(&comp);
    let reply = |command: &str| -> Value {
        let reply: Value = serde_json::from_str(&comp.run_command(command)).expect("json");
        reply[0].clone()
    };
    for wrong in [
        r##"poise_style card "fill #e01818; radius wide""##,
        "poise_style card",
        "poise_style",
    ] {
        assert_eq!(reply(wrong)["success"], false, "{wrong}");
    }
    assert_eq!(differ(&settled(&comp), &before), 0);

    let newer = reply(r##"poise_style card.of_tomorrow "fill #20a030""##);
    assert_eq!(newer["success"], true, "{newer}");
    assert!(newer["warning"].is_string(), "{newer}");
    assert_eq!(differ(&settled(&comp), &before), 0);

    let newer = reply(r##"poise_style card "glitter much; fill #e01818""##);
    assert_eq!(newer["success"], true, "{newer}");
    assert!(newer["warning"].is_string(), "{newer}");
    let pin = settled(&comp).pixel(x, y);
    assert!(near(pin, RED), "{pin:?}");
}

/// Its panels are made of bevels and grey, and a panel's colours do not go with those.
#[test]
fn the_look_retro_keeps_its_own() {
    let comp = desk(LookKind::Retro);
    let _app = pinned(&comp);
    let before = settled(&comp);
    run(&comp, r##"poise_style * "fill #e01818; text #20a030""##);
    assert_eq!(differ(&settled(&comp), &before), 0);
}

/// Not a check: the parts with the commands that a panel sends, one to a line in the file
/// `PART_STYLES`, over the picture `PART_WALLPAPER`. The PNGs go to `PART_FRAMES`.
#[test]
#[ignore = "draws pictures with given commands"]
fn the_parts_as_a_panel_wants_them() {
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name}"));
    let commands = std::fs::read_to_string(var("PART_STYLES")).expect("the commands");
    let comp = desk(LookKind::default());
    run(
        &comp,
        &format!("output * bg {} fill", var("PART_WALLPAPER")),
    );
    for command in commands.lines().filter(|l| !l.is_empty()) {
        run(&comp, command);
    }
    let mut apps = Vec::new();
    for (workspace, name, paper, ink) in [
        (1, "Terminal", [40, 40, 40], [168, 153, 132]),
        (1, "Browser", [242, 229, 188], [80, 73, 69]),
        (2, "Letters", [250, 249, 246], [60, 90, 140]),
        (2, "Editor", [29, 32, 33], [104, 157, 106]),
    ] {
        run(&comp, &format!("workspace number {workspace}"));
        let mut app = WaylandTestClient::connect(&comp.wayland_socket);
        app.open_toplevel(name, name);
        apps.push((app, paper, ink));
        for (app, paper, ink) in &mut apps {
            app.pump(Duration::from_millis(40));
            draw_text(app, *paper, *ink);
        }
    }
    run(&comp, "workspace number 3; poise_pin on 2");
    settled(&comp);
    let state: Value = serde_json::from_str(&comp.inspect("overview")).expect("json");
    let side = |i: usize| state["pins"][0]["rect"][i].as_f64().expect("a number");
    let middle = (side(0) + side(2) / 2.0, side(1) + side(3) / 2.0);
    run(
        &comp,
        &format!("poise_motion_abs {} {}", middle.0, middle.1),
    );
    settled(&comp);
    run(&comp, "poise_pin off 2; poise_overview open");
    settled(&comp);
    run(&comp, "poise_key 38 1");
    run(&comp, "poise_key 38 0");
    settled(&comp);
    run(&comp, "poise_overview close; workspace number 1");
    settled(&comp);
    run(&comp, "poise_key 125 1");
    run(&comp, "poise_workspace_switcher next");
    settled(&comp);
}
