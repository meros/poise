//! Pictures of the look "Edge, lift, glass" (docs/LOOK_EDGE.md) as a sway config makes it, to
//! hold beside the mockup. A config with `poise_look` is drawn in the look that it names.
//!
//! Not a check: it runs only when asked, with the config to draw and a folder for the PNGs.
//!
//! ```sh
//! POISE_EDGE_SHOT_CONFIG=~/.config/sway/config POISE_EDGE_SHOT_DIR=/tmp/edge \
//!   cargo nextest run -p poise-harness edge_shot:: --run-ignored only
//! ```

use std::path::PathBuf;
use std::time::Duration;

use poise_harness::{AppBar, HeadlessCompositor, WaylandTestClient};

#[test]
#[ignore = "draws pictures of a given config; see the module docs"]
fn the_edge_look_of_a_sway_config() {
    let var = |name: &str| PathBuf::from(std::env::var(name).unwrap_or_else(|_| panic!("{name}")));
    let dir = var("POISE_EDGE_SHOT_DIR");
    std::fs::create_dir_all(&dir).expect("the folder for the pictures");
    let mut config = poise_config::PoiseConfig::load_file(var("POISE_EDGE_SHOT_CONFIG"))
        .expect("load the config");
    // Draw it, start nothing from it.
    config.startup_exec.clear();
    config.startup_exec_always.clear();
    config.xwayland = poise_config::XwaylandMode::Disable;
    config.appearance.animate_layout = false;
    poise_render::font::configure_fonts(poise_render::font::FontSettings {
        source: poise_render::font::FontSource::System,
        description: config.appearance.font.clone(),
    });

    let comp = HeadlessCompositor::start_with_gles(1440, 900, config, false);
    let mut clients: Vec<(WaylandTestClient, u32)> = Vec::new();
    let open = |clients: &mut Vec<(WaylandTestClient, u32)>, title: &str, color: u32| {
        let mut client = WaylandTestClient::connect(&comp.wayland_socket);
        client.open_toplevel(title, title);
        clients.push((client, color));
    };
    let run = |line: &str| {
        let reply = comp.run_command(line);
        assert!(reply.contains("\"success\": true"), "{line}: {reply}");
    };
    // Every client draws at the size it was last configured to.
    let shoot = |clients: &mut Vec<(WaylandTestClient, u32)>, name: &str| {
        for _ in 0..3 {
            for (client, color) in clients.iter_mut() {
                client.pump(Duration::from_millis(30));
                client.commit_solid_shm_buffer(*color);
            }
        }
        comp.tick_ms(100.0);
        let out = dir.join(format!("{name}.png"));
        comp.capture_png(&out);
        eprintln!("{}", out.display());
    };

    open(&mut clients, "editor", 0xFF28_2828);
    shoot(&mut clients, "1-lone");
    open(&mut clients, "terminal", 0xFFF2_E5BC);
    run("splitv");
    shoot(&mut clients, "2-split-mark");
    open(&mut clients, "log", 0xFF32_302F);
    shoot(&mut clients, "3-three-tiles");
    run("focus parent");
    shoot(&mut clients, "4-focus-parent");
    run("focus child");
    run("layout tabbed");
    run("[app_id=\"^terminal$\"] urgent enable");
    comp.tick_ms(2500.0);
    shoot(&mut clients, "5-tabs-urgent");
    run("layout stacking");
    shoot(&mut clients, "6-stacked");
    run("resize grow left 5 ppt");
    shoot(&mut clients, "7-resize-key");
    open(&mut clients, "mixer", 0xFF50_4945);
    run("floating enable");
    run("sticky enable");
    shoot(&mut clients, "8-floating-sticky");
    run("move scratchpad");
    run("scratchpad show");
    shoot(&mut clients, "9-scratchpad");
}

/// The tile drag (docs/internals/LAYOUT_ENGINE.md) with the same config: a drop at an edge, one in the
/// centre and one on tabs, each with the pointer still down and after it was let go.
#[test]
#[ignore = "draws pictures of a given config; see the module docs"]
fn a_tile_dragged_with_the_mouse() {
    let var = |name: &str| PathBuf::from(std::env::var(name).unwrap_or_else(|_| panic!("{name}")));
    let dir = var("POISE_EDGE_SHOT_DIR");
    std::fs::create_dir_all(&dir).expect("the folder for the pictures");
    let mut config = poise_config::PoiseConfig::load_file(var("POISE_EDGE_SHOT_CONFIG"))
        .expect("load the config");
    config.startup_exec.clear();
    config.startup_exec_always.clear();
    config.xwayland = poise_config::XwaylandMode::Disable;
    poise_render::font::configure_fonts(poise_render::font::FontSettings {
        source: poise_render::font::FontSource::System,
        description: config.appearance.font.clone(),
    });
    let comp = HeadlessCompositor::start_with_gles(1440, 900, config, true);
    let mut clients: Vec<(WaylandTestClient, [u8; 3], [u8; 3])> = Vec::new();
    let settle = |clients: &mut Vec<(WaylandTestClient, [u8; 3], [u8; 3])>| {
        for _ in 0..4 {
            for (client, paper, ink) in clients.iter_mut() {
                client.pump(Duration::from_millis(20));
                draw_text(client, *paper, *ink);
            }
            for _ in 0..30 {
                comp.tick_ms(16.0);
            }
        }
    };
    let shoot = |name: &str| {
        let out = dir.join(format!("drag-{name}.png"));
        comp.capture_png(&out);
        eprintln!("{}", out.display());
    };
    for (title, paper, ink) in [
        ("editor", [40, 40, 40], [168, 153, 132]),
        ("terminal", [242, 229, 188], [80, 73, 69]),
        ("log", [29, 32, 33], [104, 157, 106]),
    ] {
        let mut client = WaylandTestClient::connect(&comp.wayland_socket);
        client.open_toplevel(title, title);
        clients.push((client, paper, ink));
        settle(&mut clients);
        if title == "terminal" {
            comp.run_command("splitv");
        }
    }
    let to = |x: f32, y: f32| {
        comp.run_command(&format!("poise_motion_abs {x} {y}"));
        comp.tick_ms(16.0);
    };
    let grab = || {
        comp.run_command("poise_key 125 1");
        comp.run_command("poise_button 272 1");
        comp.run_command("poise_key 125 0");
    };
    let let_go = || comp.run_command("poise_button 272 0");

    shoot("0-before");
    // The log, bottom right, over the lower edge of the editor, and let go there.
    to(1000.0, 600.0);
    grab();
    to(980.0, 600.0);
    for _ in 0..3 {
        comp.tick_ms(16.0);
    }
    shoot("1-picked-up");
    for (x, y) in [(700.0, 640.0), (420.0, 760.0)] {
        to(x, y);
    }
    settle(&mut clients);
    shoot("2-edge-held");
    let_go();
    for _ in 0..7 {
        comp.tick_ms(16.0);
    }
    shoot("3-edge-landing");
    settle(&mut clients);
    shoot("4-edge-dropped");

    // From there into the centre of the terminal: the two change places.
    to(300.0, 650.0);
    grab();
    to(700.0, 500.0);
    to(1080.0, 450.0);
    settle(&mut clients);
    shoot("5-centre-held");
    let_go();
    settle(&mut clients);
    shoot("6-centre-dropped");

    // Onto the titles of tabs.
    comp.run_command("[app_id=\"^editor$\"] focus");
    comp.run_command("layout tabbed");
    settle(&mut clients);
    to(1080.0, 450.0);
    grab();
    to(700.0, 200.0);
    to(300.0, 26.0);
    settle(&mut clients);
    shoot("7-tabs-held");
    let_go();
    settle(&mut clients);
    shoot("8-tabs-dropped");
}

/// Lines like those of a text, at the size the client was last asked for.
pub(crate) fn draw_text(client: &mut WaylandTestClient, paper: [u8; 3], ink: [u8; 3]) {
    let (w, h) = client.state.last_configure_size.unwrap_or((600, 400));
    let (w, h) = (w.max(1) as usize, h.max(1) as usize);
    let mut rgba = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        let line = y.saturating_sub(18) / 20;
        // Words and gaps, another row of them on each line.
        let end = 120 + line * 97 % 330;
        let written = y >= 18 && y % 20 < 7 && y + 24 < h && line % 7 != 5;
        for x in 0..w {
            let word = (x + line * 31) % 67 < 56;
            let on = written && x >= 20 + line % 3 * 16 && x < end.min(w - 1) && word;
            let [r, g, b] = if on { ink } else { paper };
            rgba.extend_from_slice(&[r, g, b, 255]);
        }
    }
    client.commit_rgba_shm_buffer(w as u32, h as u32, &rgba);
}

/// Where the next window opens (docs/LOOK_EDGE.md), frame by frame: it comes, stays a moment and
/// goes, changes sides, is turned round on its way, and a window opens there.
/// `POISE_EDGE_SHOT_LIGHT` takes light colours, `POISE_EDGE_SHOT_RUN` is more commands to run first,
/// and `POISE_EDGE_SHOT_STILLS` leaves out the frames. A capture has scale 1; the golden pictures of
/// poise-render have the others.
#[test]
#[ignore = "draws pictures of a given config; see the module docs"]
fn where_the_next_window_opens() {
    type Clients = Vec<(WaylandTestClient, [u8; 3], [u8; 3])>;
    let var = |name: &str| PathBuf::from(std::env::var(name).unwrap_or_else(|_| panic!("{name}")));
    let dir = var("POISE_EDGE_SHOT_DIR");
    std::fs::create_dir_all(&dir).expect("the folder for the pictures");
    let mut config = poise_config::PoiseConfig::load_file(var("POISE_EDGE_SHOT_CONFIG"))
        .expect("load the config");
    config.startup_exec.clear();
    config.startup_exec_always.clear();
    config.xwayland = poise_config::XwaylandMode::Disable;
    let light = std::env::var_os("POISE_EDGE_SHOT_LIGHT").is_some();
    let comp = HeadlessCompositor::start_with_gles(1000, 640, config, true);
    if light {
        comp.run_command("client.focused #2b5f3d #2b5f3d #ffffff #2b5f3d #2b5f3d");
        comp.run_command("client.unfocused #dbd8d1 #dbd8d1 #282624 #dbd8d1 #dbd8d1");
    }
    if let Ok(commands) = std::env::var("POISE_EDGE_SHOT_RUN") {
        comp.run_command(&commands);
    }
    comp.tick_ms(600.0);
    let mut clients: Clients = Vec::new();
    let settle = |clients: &mut Clients| {
        for _ in 0..4 {
            for (client, paper, ink) in clients.iter_mut() {
                client.pump(Duration::from_millis(20));
                draw_text(client, *paper, *ink);
            }
            for _ in 0..40 {
                comp.tick_ms(16.0);
            }
        }
    };
    let open = |clients: &mut Clients, title: &str| {
        let (paper, ink) = match (title, light) {
            ("editor", false) => ([40, 40, 40], [168, 153, 132]),
            ("editor", true) => ([252, 250, 246], [80, 73, 69]),
            (_, false) => ([29, 32, 33], [104, 157, 106]),
            (_, true) => ([244, 240, 230], [43, 95, 61]),
        };
        let mut client = WaylandTestClient::connect(&comp.wayland_socket);
        client.open_toplevel(title, title);
        clients.push((client, paper, ink));
    };
    let shoot = |name: &str| {
        comp.capture_png(dir.join(format!("{name}.png")));
    };
    // The frames of `ms`, 62.5 a second, raw in one file: PNGs cost a debug build a second each.
    // `ffmpeg -f rawvideo -pixel_format rgba -video_size 1000x640 -framerate 62.5 -i in-out.rgba`
    let film = |name: &str, ms: u32| {
        let mut frames = Vec::new();
        for _ in 0..ms / 16 {
            frames.extend_from_slice(&comp.capture().data);
            comp.tick_ms(16.0);
        }
        std::fs::write(dir.join(format!("{name}.rgba")), frames).expect("write the frames");
    };
    let only = std::env::var("POISE_EDGE_SHOT_STILLS").is_ok();

    open(&mut clients, "editor");
    settle(&mut clients);
    shoot("0-lone");
    comp.run_command("layout toggle split");
    for _ in 0..40 {
        comp.tick_ms(16.0);
    }
    shoot("1-lone-split");
    settle(&mut clients);
    comp.run_command("layout toggle split");
    settle(&mut clients);
    open(&mut clients, "terminal");
    settle(&mut clients);
    shoot("2-two");
    comp.run_command("splith");
    for _ in 0..40 {
        comp.tick_ms(16.0);
    }
    shoot("3-right");
    comp.run_command("splitv");
    for _ in 0..40 {
        comp.tick_ms(16.0);
    }
    shoot("4-below");
    if only {
        comp.run_command("resize set width 160 px");
        settle(&mut clients);
        comp.run_command("splith");
        for _ in 0..40 {
            comp.tick_ms(16.0);
        }
        shoot("5-small");
        return;
    }
    settle(&mut clients);
    comp.run_command("splith");
    film("in-out", 1900);
    settle(&mut clients);
    comp.run_command("splith");
    film("turn-a", 500);
    comp.run_command("splitv");
    film("turn-b", 500);
    settle(&mut clients);
    comp.run_command("splith");
    film("half-a", 80);
    comp.run_command("splitv");
    film("half-b", 80);
    comp.run_command("focus left");
    film("half-c", 300);
    comp.run_command("focus right");
    settle(&mut clients);
    comp.run_command("splitv");
    film("open-a", 400);
    open(&mut clients, "log");
    film("open-b", 64);
    for (client, paper, ink) in &mut clients {
        client.pump(Duration::from_millis(30));
        draw_text(client, *paper, *ink);
    }
    film("open-c", 700);
}

/// The workspace switcher with the same config: on its way in, after one step and two, and at the
/// start again.
#[test]
#[ignore = "draws pictures of a given config; see the module docs"]
fn the_workspace_switcher() {
    let var = |name: &str| PathBuf::from(std::env::var(name).unwrap_or_else(|_| panic!("{name}")));
    let dir = var("POISE_EDGE_SHOT_DIR");
    std::fs::create_dir_all(&dir).expect("the folder for the pictures");
    let mut config = poise_config::PoiseConfig::load_file(var("POISE_EDGE_SHOT_CONFIG"))
        .expect("load the config");
    config.startup_exec.clear();
    config.startup_exec_always.clear();
    config.xwayland = poise_config::XwaylandMode::Disable;
    if let Ok(path) = std::env::var("POISE_EDGE_SHOT_WALLPAPER") {
        config.wallpaper.path = Some(path.into());
        config.wallpaper.mode = "fill".to_string();
    }
    poise_render::font::configure_fonts(poise_render::font::FontSettings {
        source: poise_render::font::FontSource::System,
        description: config.appearance.font.clone(),
    });
    let names = config.bound_workspaces().into_iter().map(|w| w.name);
    let names: Vec<String> = names.take(3).collect();
    let comp = HeadlessCompositor::start_with_gles(1440, 900, config, true);
    let mut clients: Vec<(WaylandTestClient, [u8; 3], [u8; 3])> = Vec::new();
    let settle = |clients: &mut Vec<(WaylandTestClient, [u8; 3], [u8; 3])>| {
        for (client, paper, ink) in clients.iter_mut() {
            client.pump(Duration::from_millis(20));
            draw_text(client, *paper, *ink);
        }
        for _ in 0..60 {
            comp.tick_ms(16.0);
        }
    };
    let shoot = |name: &str| {
        let out = dir.join(format!("switcher-{name}.png"));
        comp.capture_png(&out);
        eprintln!("{}", out.display());
    };
    let windows = [
        (0, "Alacritty", [40, 40, 40], [168, 153, 132]),
        (0, "google-chrome", [242, 229, 188], [80, 73, 69]),
        (1, "org.gnome.Evince", [250, 249, 246], [60, 90, 140]),
        (2, "Alacritty", [29, 32, 33], [104, 157, 106]),
        (2, "code", [40, 40, 40], [168, 153, 132]),
    ];
    for (workspace, app, paper, ink) in windows {
        comp.run_command(&format!("workspace {}", names[workspace]));
        let mut client = WaylandTestClient::connect(&comp.wayland_socket);
        client.open_toplevel(app, app);
        clients.push((client, paper, ink));
        settle(&mut clients);
    }
    comp.run_command(&format!(
        "poise_workspace_title \"{}\" Taxes 2026",
        names[1]
    ));
    settle(&mut clients);
    comp.run_command("poise_key 125 1");
    comp.run_command("poise_workspace_switcher next");
    for (i, ms) in [48, 64].into_iter().enumerate() {
        comp.tick_ms(ms as f32);
        shoot(&format!("0-opens-{i}"));
    }
    settle(&mut clients);
    shoot("1-one-back");
    comp.run_command("poise_key 25 1");
    comp.run_command("poise_key 25 0");
    settle(&mut clients);
    shoot("1-one-back-pinned");
    comp.run_command("poise_key 25 1");
    comp.run_command("poise_key 25 0");
    comp.run_command("poise_workspace_switcher next");
    settle(&mut clients);
    shoot("2-two-back");
    comp.run_command("poise_workspace_switcher prev; poise_workspace_switcher prev");
    settle(&mut clients);
    shoot("3-start");
    comp.run_command("poise_workspace_switcher next");
    settle(&mut clients);
    comp.run_command("poise_key 125 0");
    comp.tick_ms(64.0);
    shoot("4-goes");
    settle(&mut clients);
    shoot("5-there");
}

/// The overview of the workspaces (docs/OVERVIEW.md) with the same config: open, on the way, a
/// mark on another workspace, a window that is carried to another one and to the empty last
/// place, and one of them on its way there.
#[test]
#[ignore = "draws pictures of a given config; see the module docs"]
fn the_overview_of_the_workspaces() {
    let var = |name: &str| PathBuf::from(std::env::var(name).unwrap_or_else(|_| panic!("{name}")));
    let dir = var("POISE_EDGE_SHOT_DIR");
    std::fs::create_dir_all(&dir).expect("the folder for the pictures");
    let mut config = poise_config::PoiseConfig::load_file(var("POISE_EDGE_SHOT_CONFIG"))
        .expect("load the config");
    config.startup_exec.clear();
    config.startup_exec_always.clear();
    config.xwayland = poise_config::XwaylandMode::Disable;
    if let Ok(path) = std::env::var("POISE_EDGE_SHOT_WALLPAPER") {
        config.wallpaper.path = Some(path.into());
        config.wallpaper.mode = "fill".to_string();
    }
    poise_render::font::configure_fonts(poise_render::font::FontSettings {
        source: poise_render::font::FontSource::System,
        description: config.appearance.font.clone(),
    });
    let mut names = config.bound_workspaces().into_iter().map(|w| w.name);
    let names: Vec<String> = names.by_ref().take(5).collect();
    let vulkan = std::env::var_os("POISE_EDGE_SHOT_VULKAN").is_some();
    let comp = if vulkan {
        let vulkan = poise_render::RendererPreference::Vulkan;
        HeadlessCompositor::start_with_renderer(1440, 900, config, vulkan)
    } else {
        HeadlessCompositor::start_with_gles(1440, 900, config, true)
    };
    let mut clients: Vec<(WaylandTestClient, [u8; 3], [u8; 3])> = Vec::new();
    let settle = |clients: &mut Vec<(WaylandTestClient, [u8; 3], [u8; 3])>| {
        for _ in 0..3 {
            for (client, paper, ink) in clients.iter_mut() {
                client.pump(Duration::from_millis(20));
                draw_text(client, *paper, *ink);
            }
            for _ in 0..30 {
                comp.tick_ms(16.0);
            }
        }
    };
    let shoot = |name: &str| {
        let out = dir.join(format!("step-back-{name}.png"));
        comp.capture_png(&out);
        eprintln!("{}", out.display());
    };
    let papers = [
        ([40, 40, 40], [168, 153, 132]),
        ([242, 229, 188], [80, 73, 69]),
        ([29, 32, 33], [104, 157, 106]),
        ([250, 249, 246], [60, 90, 140]),
    ];
    let titles = [
        "editor", "terminal", "Letters", "log", "Browser", "mixer", "notes",
    ];
    let mut next = 0;
    for (i, count) in [2, 1, 3, 1, 0].into_iter().enumerate() {
        comp.run_command(&format!("workspace {}", names[i]));
        for n in 0..count {
            let (paper, ink) = papers[next % papers.len()];
            let mut client = WaylandTestClient::connect(&comp.wayland_socket);
            client.open_toplevel(titles[next], titles[next]);
            next += 1;
            clients.push((client, paper, ink));
            settle(&mut clients);
            if n == 1 {
                comp.run_command("splitv");
            }
        }
    }
    comp.run_command(&format!(
        "poise_workspace_title \"{}\" Taxes 2026",
        names[1]
    ));
    comp.run_command(&format!("workspace {}", names[2]));
    settle(&mut clients);
    shoot("0-before");
    comp.run_command("poise_overview open");
    for (i, ms) in [48, 64, 96].into_iter().enumerate() {
        comp.tick_ms(ms as f32);
        shoot(&format!("1-opens-{i}"));
    }
    settle(&mut clients);
    shoot("2-open");
    // By a command: the focused window flies to the first workspace once the clients have drawn.
    comp.run_command(&format!("move container to workspace {}", names[0]));
    for (client, paper, ink) in &mut clients {
        client.pump(Duration::from_millis(20));
        draw_text(client, *paper, *ink);
    }
    for i in 0..4 {
        comp.tick_ms(40.0);
        shoot(&format!("2-open-flies-{i}"));
    }
    settle(&mut clients);
    shoot("2-open-flown");
    // The focused window goes to the first workspace, and from there to the empty place.
    let rects = |of: &str, rect: &str| -> Vec<(u64, [f64; 4])> {
        let reply = comp.inspect("overview");
        let state: serde_json::Value = serde_json::from_str(&reply).expect("overview");
        let list = state[of].as_array().expect("a list").iter();
        list.map(|w| {
            let side = |i: usize| w[rect][i].as_f64().expect("a number");
            (w["id"].as_u64().unwrap_or(0), [0, 1, 2, 3].map(side))
        })
        .collect()
    };
    let reply = comp.inspect("overview");
    let state: serde_json::Value = serde_json::from_str(&reply).expect("overview");
    let window = state["focused"].as_u64().expect("a focused window");
    let point = |x: f64, y: f64| comp.run_command(&format!("poise_motion_abs {x} {y}"));
    let take = |clients: &mut Vec<_>| {
        let windows = rects("windows", "drawn");
        let (_, r) = windows.iter().find(|(id, _)| *id == window).expect("drawn");
        point(r[0] + r[2] * 0.6, r[1] + r[3] * 0.3);
        comp.run_command("poise_button 272 1");
        point(r[0] + r[2] * 0.6 + 20.0, r[1] + r[3] * 0.3);
        settle(clients);
    };
    take(&mut clients);
    let first = rects("pictures", "rect")[0].1;
    point(first[0] + first[2] * 0.95, first[1] + first[3] * 0.4);
    settle(&mut clients);
    shoot("2-open-carried");
    comp.run_command("poise_button 272 0");
    for i in 0..3 {
        comp.tick_ms(48.0);
        shoot(&format!("2-open-lands-{i}"));
    }
    settle(&mut clients);
    shoot("2-open-dropped");
    take(&mut clients);
    let place = rects("new_places", "rect")[0].1;
    point(place[0] + place[2] * 0.5, place[1] + place[3] * 0.5);
    settle(&mut clients);
    shoot("2-open-new-place");
    comp.run_command("poise_button 272 0");
    settle(&mut clients);
    shoot("2-open-new-workspace");
    // Typed: `l`, `e`.
    for code in [38, 18] {
        comp.run_command(&format!("poise_key {code} 1"));
        comp.run_command(&format!("poise_key {code} 0"));
    }
    settle(&mut clients);
    shoot("2-open-typed");
    // `br` instead, in a picture with other windows.
    for code in [14, 14, 48, 19] {
        comp.run_command(&format!("poise_key {code} 1"));
        comp.run_command(&format!("poise_key {code} 0"));
    }
    settle(&mut clients);
    shoot("2-open-typed-again");
    comp.run_command("poise_key 1 1");
    comp.run_command("poise_key 1 0");
    settle(&mut clients);
    // Down (108): the picture below.
    comp.run_command("poise_key 108 1");
    comp.run_command("poise_key 108 0");
    settle(&mut clients);
    shoot("3-down");
    // Return (28): goes there.
    comp.run_command("poise_key 28 1");
    comp.run_command("poise_key 28 0");
    comp.tick_ms(80.0);
    shoot("4-goes-there");
    settle(&mut clients);
    shoot("5-there");
}

/// The overview with workspaces that scroll sideways, from one that is a little too wide to five long
/// ones.
#[test]
#[ignore = "draws pictures of a given config; see the module docs"]
fn the_overview_of_strips() {
    let var = |name: &str| PathBuf::from(std::env::var(name).unwrap_or_else(|_| panic!("{name}")));
    let dir = var("POISE_EDGE_SHOT_DIR");
    std::fs::create_dir_all(&dir).expect("the folder for the pictures");
    let papers = [
        ([40, 40, 40], [168, 153, 132]),
        ([242, 229, 188], [80, 73, 69]),
        ([29, 32, 33], [104, 157, 106]),
        ([250, 249, 246], [60, 90, 140]),
    ];
    let cases: [(&str, &[usize]); 4] = [
        ("one", &[1, 3, 2]),
        ("some", &[1, 7, 2, 4, 1]),
        ("long", &[2, 20, 1]),
        ("many", &[10, 8, 12, 6, 10, 1]),
    ];
    for (case, counts) in cases {
        let mut config = poise_config::PoiseConfig::load_file(var("POISE_EDGE_SHOT_CONFIG"))
            .expect("load the config");
        config.startup_exec.clear();
        config.startup_exec_always.clear();
        config.xwayland = poise_config::XwaylandMode::Disable;
        if let Ok(path) = std::env::var("POISE_EDGE_SHOT_WALLPAPER") {
            config.wallpaper.path = Some(path.into());
            config.wallpaper.mode = "fill".to_string();
        }
        poise_render::font::configure_fonts(poise_render::font::FontSettings {
            source: poise_render::font::FontSource::System,
            description: config.appearance.font.clone(),
        });
        let names = config.bound_workspaces().into_iter().map(|w| w.name);
        let names: Vec<String> = names.take(counts.len()).collect();
        let comp = HeadlessCompositor::start_with_gles(1440, 900, config, true);
        let mut clients = Vec::new();
        for (name, count) in names.iter().zip(counts) {
            comp.run_command(&format!("workspace {name}"));
            if *count > 2 {
                comp.run_command("poise_engine scrolling");
            }
            for _ in 0..*count {
                let (paper, ink) = papers[clients.len() % papers.len()];
                let title = format!("window {}", clients.len() + 1);
                let mut client = WaylandTestClient::connect(&comp.wayland_socket);
                client.open_toplevel(&title, &title);
                client.pump(Duration::from_millis(5));
                draw_text(&mut client, paper, ink);
                clients.push((client, paper, ink));
            }
        }
        comp.run_command(&format!("workspace {}", names[1]));
        let mut settle = || {
            for _ in 0..3 {
                for (client, paper, ink) in &mut clients {
                    client.pump(Duration::from_millis(5));
                    draw_text(client, *paper, *ink);
                }
                for _ in 0..30 {
                    comp.tick_ms(16.0);
                }
            }
        };
        let shoot = |name: &str| {
            let out = dir.join(format!("strips-{case}-{name}.png"));
            comp.capture_png(&out);
            eprintln!("{}", out.display());
        };
        settle();
        shoot("0-before");
        comp.run_command("poise_overview open");
        comp.tick_ms(80.0);
        shoot("1-opens");
        settle();
        shoot("2-open");
    }
}

/// The mouse on the edges between tiles, with the same config: resting on one, holding it, and
/// holding two where they meet.
#[test]
#[ignore = "draws pictures of a given config; see the module docs"]
fn the_edges_between_tiles_under_the_mouse() {
    let var = |name: &str| PathBuf::from(std::env::var(name).unwrap_or_else(|_| panic!("{name}")));
    let dir = var("POISE_EDGE_SHOT_DIR");
    std::fs::create_dir_all(&dir).expect("the folder for the pictures");
    let mut config = poise_config::PoiseConfig::load_file(var("POISE_EDGE_SHOT_CONFIG"))
        .expect("load the config");
    config.startup_exec.clear();
    config.startup_exec_always.clear();
    config.xwayland = poise_config::XwaylandMode::Disable;
    poise_render::font::configure_fonts(poise_render::font::FontSettings {
        source: poise_render::font::FontSource::System,
        description: config.appearance.font.clone(),
    });
    let comp = HeadlessCompositor::start_with_gles(1280, 800, config, true);
    let mut clients: Vec<(WaylandTestClient, [u8; 3], [u8; 3])> = Vec::new();
    let settle = |clients: &mut Vec<(WaylandTestClient, [u8; 3], [u8; 3])>| {
        for _ in 0..4 {
            for (client, paper, ink) in clients.iter_mut() {
                client.pump(Duration::from_millis(20));
                draw_text(client, *paper, *ink);
            }
            for _ in 0..30 {
                comp.tick_ms(16.0);
            }
        }
    };
    for (title, paper, ink) in [
        ("editor", [40, 40, 40], [168, 153, 132]),
        ("terminal", [242, 229, 188], [80, 73, 69]),
        ("log", [29, 32, 33], [104, 157, 106]),
    ] {
        let mut client = WaylandTestClient::connect(&comp.wayland_socket);
        client.open_toplevel(title, title);
        clients.push((client, paper, ink));
        settle(&mut clients);
        if title == "terminal" {
            comp.run_command("splitv");
        }
    }
    let shoot = |clients: &mut Vec<(WaylandTestClient, [u8; 3], [u8; 3])>, name: &str| {
        settle(clients);
        let out = dir.join(format!("seam-{name}.png"));
        comp.capture_png(&out);
        eprintln!("{}", out.display());
    };
    let to = |x: f32, y: f32| {
        comp.run_command(&format!("poise_motion_abs {x} {y}"));
        comp.tick_ms(16.0);
    };
    let button = |on: u8| comp.run_command(&format!("poise_button 272 {on}"));
    // Both gaps are found by where the cursor changes.
    let on = |x: f32, y: f32| {
        to(x, y);
        comp.inspect("input").contains("Resize")
    };
    let x = (600..680).map(|x| x as f32).find(|x| on(*x, 200.0));
    let x = x.expect("an upright edge") + 5.0;
    let y = (360..440).map(|y| y as f32).find(|y| on(900.0, *y));
    let y = y.expect("a level edge") + 5.0;
    to(x, 220.0);
    shoot(&mut clients, "1-hover");
    button(1);
    to(x + 90.0, 240.0);
    shoot(&mut clients, "2-held");
    to(x, 240.0);
    button(0);
    to(x, y);
    shoot(&mut clients, "3-corner");
    button(1);
    to(x - 80.0, y + 70.0);
    shoot(&mut clients, "4-corner-held");
    button(0);
}

/// Title bars of floating windows (docs/LOOK_EDGE.md): some windows over each other with and
/// without the focus, a long title, one below the pointer, one that is maximised, and zoomed.
/// `POISE_EDGE_SHOT_LIGHT` takes light colours.
#[test]
#[ignore = "draws pictures of a given config; see the module docs"]
fn title_bars_of_floating_windows() {
    type Clients = Vec<(WaylandTestClient, [u8; 3], [u8; 3])>;
    let var = |name: &str| PathBuf::from(std::env::var(name).unwrap_or_else(|_| panic!("{name}")));
    let dir = var("POISE_EDGE_SHOT_DIR");
    std::fs::create_dir_all(&dir).expect("the folder for the pictures");
    let mut config = poise_config::PoiseConfig::load_file(var("POISE_EDGE_SHOT_CONFIG"))
        .expect("load the config");
    config.startup_exec.clear();
    config.startup_exec_always.clear();
    config.xwayland = poise_config::XwaylandMode::Disable;
    let light = std::env::var_os("POISE_EDGE_SHOT_LIGHT").is_some();
    let comp = HeadlessCompositor::start_with_gles(1200, 760, config, true);
    if light {
        comp.run_command("client.focused #2b5f3d #2b5f3d #ffffff #2b5f3d #2b5f3d");
        comp.run_command("client.unfocused #dbd8d1 #dbd8d1 #282624 #dbd8d1 #dbd8d1");
    }
    comp.tick_ms(600.0);
    let mut clients: Clients = Vec::new();
    let settle = |clients: &mut Clients| {
        for _ in 0..3 {
            for (client, paper, ink) in clients.iter_mut() {
                client.pump(Duration::from_millis(20));
                draw_text(client, *paper, *ink);
            }
            for _ in 0..40 {
                comp.tick_ms(16.0);
            }
        }
    };
    let look = if light { "light" } else { "dark" };
    let shoot = |name: &str| {
        let out = dir.join(format!("bars-{look}-{name}.png"));
        comp.capture_png(&out);
        eprintln!("{}", out.display());
    };
    let run = |line: &str| {
        let reply = comp.run_command(line);
        assert!(reply.contains("\"success\": true"), "{line}: {reply}");
    };
    let windows = [
        ("notes", "Notes", [242, 229, 188], [80, 73, 69]),
        (
            "editor",
            "render.rs – poise – a title that is much too long for the bar that it is on, and goes on",
            [252, 250, 246],
            [80, 73, 69],
        ),
        ("terminal", "~/src/poise", [29, 32, 33], [104, 157, 106]),
        ("player", "Player", [40, 40, 40], [168, 153, 132]),
    ];
    run("poise_engine floating");
    for (app, title, paper, ink) in windows {
        let mut client = WaylandTestClient::connect(&comp.wayland_socket);
        client.open_toplevel_asking(title, app, AppBar::Server);
        client.state.last_configure_size = Some((420, 300));
        clients.push((client, paper, ink));
        settle(&mut clients);
    }
    for (app, size, at) in [
        ("notes", "480 360", "40 60"),
        ("editor", "560 330", "420 40"),
        ("terminal", "560 340", "200 340"),
        ("player", "300 200", "840 470"),
    ] {
        run(&format!("[app_id=\"^{app}$\"] resize set {size}"));
        run(&format!("[app_id=\"^{app}$\"] move absolute position {at}"));
    }
    run("[app_id=\"^terminal$\"] focus");
    settle(&mut clients);
    shoot("1-four-windows");
    run("[app_id=\"^player$\"] urgent enable");
    comp.run_command("poise_motion_abs 747 355");
    settle(&mut clients);
    shoot("2-pointer-on-close");
    run("poise_maximize enable");
    settle(&mut clients);
    shoot("3-maximised");
    run("poise_maximize disable");
    run("[app_id=\"^terminal$\"] border none");
    run("[app_id=\"^editor$\"] border pixel");
    run("[app_id=\"^notes$\"] focus");
    settle(&mut clients);
    shoot("4-other-borders");
    // The bar grows out of a tile that starts to float.
    run("[app_id=\"^notes$\"] floating disable");
    settle(&mut clients);
    run("[app_id=\"^notes$\"] floating enable");
    for at in ["a", "b", "c"] {
        for (client, paper, ink) in &mut clients {
            client.pump(Duration::from_millis(5));
            draw_text(client, *paper, *ink);
        }
        for _ in 0..3 {
            comp.tick_ms(16.0);
        }
        shoot(&format!("5-gliding-{at}"));
    }
}

/// Windows that come and go, frame by frame: a title bar that leaves its window and comes back, and
/// a window that leaves a tab for a tile and goes back, also when it is turned round on its way.
/// 125 frames a second, raw in one file each:
/// `ffmpeg -f rawvideo -pixel_format rgba -video_size 1000x640 -framerate 125 -i to-tile.rgba`
#[test]
#[ignore = "draws pictures; see the module docs"]
fn windows_that_come_and_go() {
    type Clients = Vec<(WaylandTestClient, [u8; 3], [u8; 3])>;
    let dir = PathBuf::from(std::env::var("POISE_EDGE_SHOT_DIR").expect("POISE_EDGE_SHOT_DIR"));
    std::fs::create_dir_all(&dir).expect("the folder for the pictures");
    let mut config = poise_config::PoiseConfig {
        xwayland: poise_config::XwaylandMode::Disable,
        ..poise_config::PoiseConfig::default()
    };
    config.wallpaper.path = Some("#3a4048".into());
    config.wallpaper.mode = "solid_color".to_string();
    let comp = HeadlessCompositor::start_with_gles(1000, 640, config, true);
    let mut clients: Clients = Vec::new();
    let settle = |clients: &mut Clients| {
        for _ in 0..3 {
            for (client, paper, ink) in clients.iter_mut() {
                client.pump(Duration::from_millis(20));
                draw_text(client, *paper, *ink);
            }
            for _ in 0..30 {
                comp.tick_ms(16.0);
            }
        }
    };
    // The apps answer as soon as they are asked.
    let film = |clients: &mut Clients, name: &str, command: &str, ms: u32| {
        let reply = comp.run_command(command);
        assert!(reply.contains("\"success\": true"), "{command}: {reply}");
        for (client, paper, ink) in clients.iter_mut() {
            client.pump(Duration::from_millis(20));
            draw_text(client, *paper, *ink);
        }
        let mut frames = Vec::new();
        for _ in 0..ms / 8 {
            comp.tick_ms(8.0);
            frames.extend_from_slice(&comp.capture().data);
        }
        std::fs::write(dir.join(format!("{name}.rgba")), frames).expect("write the frames");
    };
    for (title, paper, ink) in [
        ("editor", [250, 249, 246], [60, 90, 140]),
        ("terminal", [40, 40, 40], [168, 153, 132]),
    ] {
        let mut client = WaylandTestClient::connect(&comp.wayland_socket);
        client.open_toplevel_asking(title, title, AppBar::Server);
        clients.push((client, paper, ink));
        settle(&mut clients);
    }

    comp.run_command("[app_id=\"^editor$\"] focus");
    comp.run_command("floating toggle");
    settle(&mut clients);
    film(&mut clients, "to-tile", "floating toggle", 480);
    settle(&mut clients);
    film(&mut clients, "to-floating", "floating toggle", 480);
    settle(&mut clients);
    comp.run_command("floating toggle");
    comp.run_command("layout tabbed");
    comp.run_command("[app_id=\"^terminal$\"] focus");
    settle(&mut clients);
    film(&mut clients, "tabs-to-tiles", "layout splith", 480);
    settle(&mut clients);
    film(&mut clients, "tiles-to-tabs", "layout tabbed", 480);
    settle(&mut clients);
    film(&mut clients, "turned-a", "layout splith", 96);
    film(&mut clients, "turned-b", "layout tabbed", 480);
}

/// A bar while something fullscreen comes and goes: a window that becomes it, a switch by key, and
/// fingers that go there, half way back and there. 125 frames a second, raw in one file each, as
/// in [`windows_that_come_and_go`].
#[test]
#[ignore = "draws pictures; see the module docs"]
fn a_bar_and_something_fullscreen() {
    use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::Anchor;
    let dir = PathBuf::from(std::env::var("POISE_EDGE_SHOT_DIR").expect("POISE_EDGE_SHOT_DIR"));
    std::fs::create_dir_all(&dir).expect("the folder for the pictures");
    let mut config = poise_config::PoiseConfig {
        xwayland: poise_config::XwaylandMode::Disable,
        ..poise_config::PoiseConfig::default()
    };
    config.wallpaper.path = Some("#3a4048".into());
    config.wallpaper.mode = "solid_color".to_string();
    let comp = HeadlessCompositor::start_with_gles(1000, 640, config, true);
    let mut bar = WaylandTestClient::connect(&comp.wayland_socket);
    let top = Anchor::Top | Anchor::Left | Anchor::Right;
    bar.open_layer_surface_anchored("bar", top, 0, 32, 32);
    bar.state.last_configure_size = Some((1000, 32));
    bar.commit_solid_shm_buffer(0xFFE0_A030);
    let mut clients: Vec<(WaylandTestClient, [u8; 3], [u8; 3])> = Vec::new();
    let run = |command: &str| {
        let reply = comp.run_command(command);
        assert!(!reply.contains("\"success\": false"), "{command}: {reply}");
    };
    let answer = |clients: &mut Vec<(WaylandTestClient, [u8; 3], [u8; 3])>| {
        for (client, paper, ink) in clients.iter_mut() {
            client.pump(Duration::from_millis(20));
            draw_text(client, *paper, *ink);
        }
    };
    let settle = |clients: &mut Vec<(WaylandTestClient, [u8; 3], [u8; 3])>| {
        for _ in 0..3 {
            answer(clients);
            (0..30).for_each(|_| comp.tick_ms(16.0));
        }
    };
    for (ws, title, paper, ink) in [
        ("1", "editor", [250, 249, 246], [60, 90, 140]),
        ("1", "terminal", [40, 40, 40], [168, 153, 132]),
        ("2", "film", [22, 44, 60], [120, 180, 200]),
    ] {
        run(&format!("workspace {ws}"));
        let mut client = WaylandTestClient::connect(&comp.wayland_socket);
        client.open_toplevel(title, title);
        clients.push((client, paper, ink));
        settle(&mut clients);
    }
    run("fullscreen enable; workspace 1");
    settle(&mut clients);

    let film = |frames: &mut Vec<u8>, n: usize, each: &dyn Fn(usize)| {
        for i in 0..n {
            each(i);
            comp.tick_ms(8.0);
            frames.extend_from_slice(&comp.capture().data);
        }
    };
    let save = |name: &str, frames: Vec<u8>| {
        std::fs::write(dir.join(format!("{name}.rgba")), frames).expect("write the frames");
    };
    for (name, there, back) in [
        ("toggle", "fullscreen enable", "fullscreen disable"),
        ("key", "workspace 2", "workspace 1"),
    ] {
        let mut frames = Vec::new();
        for command in [there, back] {
            run(command);
            answer(&mut clients);
            film(&mut frames, 90, &|_| {});
        }
        save(name, frames);
        settle(&mut clients);
    }
    let mut frames = Vec::new();
    run("poise_gesture_begin swipe 4");
    let go = |dx: i32| move |_: usize| run(&format!("poise_gesture_update {dx} 0"));
    film(&mut frames, 70, &go(-10));
    film(&mut frames, 45, &go(10));
    film(&mut frames, 40, &go(-14));
    run("poise_gesture_end");
    film(&mut frames, 60, &|_| {});
    save("swipe", frames);
}

/// The windows that are put away in the overview (docs/OVERVIEW.md), with the same config: 3 and 12
/// of them, one marked, one that asks for attention, and one on its way to a workspace.
#[test]
#[ignore = "draws pictures of a given config; see the module docs"]
fn the_overview_with_windows_put_away() {
    let var = |name: &str| PathBuf::from(std::env::var(name).unwrap_or_else(|_| panic!("{name}")));
    let dir = var("POISE_EDGE_SHOT_DIR");
    std::fs::create_dir_all(&dir).expect("the folder for the pictures");
    let mut config = poise_config::PoiseConfig::load_file(var("POISE_EDGE_SHOT_CONFIG"))
        .expect("load the config");
    config.startup_exec.clear();
    config.startup_exec_always.clear();
    config.xwayland = poise_config::XwaylandMode::Disable;
    poise_render::font::configure_fonts(poise_render::font::FontSettings {
        source: poise_render::font::FontSource::System,
        description: config.appearance.font.clone(),
    });
    let comp = HeadlessCompositor::start_with_gles(1440, 900, config, true);
    let mut clients: Vec<(WaylandTestClient, [u8; 3], [u8; 3])> = Vec::new();
    let settle = |clients: &mut Vec<(WaylandTestClient, [u8; 3], [u8; 3])>| {
        for _ in 0..3 {
            for (client, paper, ink) in clients.iter_mut() {
                client.pump(Duration::from_millis(10));
                draw_text(client, *paper, *ink);
            }
            for _ in 0..30 {
                comp.tick_ms(16.0);
            }
        }
    };
    let shoot = |name: &str| {
        let out = dir.join(format!("put-away-{name}.png"));
        comp.capture_png(&out);
        eprintln!("{}", out.display());
    };
    let run = |line: &str| {
        let reply = comp.run_command(line);
        assert!(reply.contains("\"success\": true"), "{line}: {reply}");
    };
    const COLOURS: [([u8; 3], [u8; 3]); 5] = [
        ([40, 40, 40], [168, 153, 132]),
        ([242, 229, 188], [80, 73, 69]),
        ([29, 32, 33], [104, 157, 106]),
        ([69, 45, 60], [211, 134, 155]),
        ([38, 60, 70], [131, 165, 152]),
    ];
    let open = |clients: &mut Vec<_>, title: &str| {
        let (paper, ink) = COLOURS[clients.len() % COLOURS.len()];
        let mut client = WaylandTestClient::connect(&comp.wayland_socket);
        client.open_toplevel(title, title);
        clients.push((client, paper, ink));
        settle(clients);
    };
    for (workspace, titles) in [
        ("1", &["Editor", "Terminal"][..]),
        ("2", &["Reader"]),
        ("3", &["Log", "Tasks", "Build"]),
    ] {
        run(&format!("workspace {workspace}"));
        titles.iter().for_each(|title| open(&mut clients, title));
    }
    let away = |clients: &mut Vec<_>, title: &str, (w, h): (u32, u32)| {
        open(clients, title);
        run(&format!("floating enable, resize set {w} {h}"));
        settle(clients);
        run("move scratchpad");
        settle(clients);
    };
    away(&mut clients, "Calculator", (420, 560));
    away(&mut clients, "Music", (900, 560));
    away(&mut clients, "Notes", (700, 620));
    run("workspace 1");
    settle(&mut clients);
    run("poise_overview open");
    comp.tick_ms(60.0);
    shoot("0-opens");
    settle(&mut clients);
    shoot("1-three");
    let place = |i: usize| {
        let state: serde_json::Value =
            serde_json::from_str(&comp.inspect("overview")).expect("json");
        let r = state["put_away"]["places"][i]["rect"].clone();
        let of = |i: usize| r[i].as_f64().expect("a number");
        (of(0) + of(2) / 2.0, of(1) + of(3) / 2.0)
    };
    let point = |(x, y): (f64, f64)| run(&format!("poise_motion_abs {x} {y}"));
    point(place(1));
    settle(&mut clients);
    shoot("2-marked");
    run("[title=^Calculator$] urgent enable");
    settle(&mut clients);
    shoot("3-attention");
    run("poise_button 272 1");
    point((690.0, 160.0));
    settle(&mut clients);
    shoot("4-carried-out");
    run("poise_button 272 0");
    settle(&mut clients);
    shoot("5-a-tile");
    point((690.0, 160.0));
    run("poise_button 272 1");
    point(place(0));
    settle(&mut clients);
    shoot("6-carried-in");
    run("poise_button 272 0");
    settle(&mut clients);
    shoot("7-put-away");
    run("poise_overview close");
    for i in 0..9 {
        let size = [(900, 560), (420, 560), (700, 620), (1000, 500)][i % 4];
        away(&mut clients, &format!("Window {}", i + 1), size);
    }
    run("poise_overview open");
    settle(&mut clients);
    point(place(8));
    settle(&mut clients);
    shoot("8-twelve");
}

/// What typing finds in the overview (docs/OVERVIEW.md), with the same config, dark and light: a few
/// windows, one of them behind a tab, one in front of others and three put away, and then thirty.
#[test]
#[ignore = "draws pictures of a given config; see the module docs"]
fn the_names_of_what_is_found() {
    let var = |name: &str| PathBuf::from(std::env::var(name).unwrap_or_else(|_| panic!("{name}")));
    let dir = var("POISE_EDGE_SHOT_DIR");
    std::fs::create_dir_all(&dir).expect("the folder for the pictures");
    let mut config = poise_config::PoiseConfig::load_file(var("POISE_EDGE_SHOT_CONFIG"))
        .expect("load the config");
    config.startup_exec.clear();
    config.startup_exec_always.clear();
    config.xwayland = poise_config::XwaylandMode::Disable;
    poise_render::font::configure_fonts(poise_render::font::FontSettings {
        source: poise_render::font::FontSource::System,
        description: config.appearance.font.clone(),
    });
    let comp = HeadlessCompositor::start_with_gles(1440, 900, config, true);
    let mut clients: Vec<(WaylandTestClient, [u8; 3], [u8; 3])> = Vec::new();
    let settle = |clients: &mut Vec<(WaylandTestClient, [u8; 3], [u8; 3])>| {
        for _ in 0..3 {
            for (client, paper, ink) in clients.iter_mut() {
                client.pump(Duration::from_millis(5));
                draw_text(client, *paper, *ink);
            }
            for _ in 0..30 {
                comp.tick_ms(16.0);
            }
        }
    };
    let run = |line: &str| {
        let reply = comp.run_command(line);
        assert!(reply.contains("\"success\": true"), "{line}: {reply}");
    };
    let shoot = |name: &str| {
        let out = dir.join(format!("names-{name}.png"));
        comp.capture_png(&out);
        eprintln!("{}", out.display());
    };
    const COLOURS: [([u8; 3], [u8; 3]); 5] = [
        ([40, 40, 40], [168, 153, 132]),
        ([250, 249, 246], [60, 90, 140]),
        ([29, 32, 33], [104, 157, 106]),
        ([242, 229, 188], [80, 73, 69]),
        ([38, 60, 70], [131, 165, 152]),
    ];
    let open = |clients: &mut Vec<_>, title: &str| {
        let (paper, ink) = COLOURS[clients.len() % COLOURS.len()];
        let mut client = WaylandTestClient::connect(&comp.wayland_socket);
        client.open_toplevel(title, title);
        clients.push((client, paper, ink));
        settle(clients);
    };
    let type_in = |keys: &[u32]| {
        for key in keys {
            run(&format!("poise_key {key} 1"));
            run(&format!("poise_key {key} 0"));
        }
    };
    let both = |clients: &mut Vec<_>, name: &str| {
        for tone in ["dark", "light"] {
            let line = if tone == "dark" { "#504945" } else { "#d5c4a1" };
            run(&format!(
                "client.unfocused {line} {line} #a89984 {line} {line}"
            ));
            settle(clients);
            shoot(&format!("{name}-{tone}"));
        }
    };
    run("workspace 1");
    open(&mut clients, "Letter to the tax office");
    open(&mut clients, "Terminal");
    open(&mut clients, "Letters, 2026");
    run("workspace 2");
    open(&mut clients, "Letters - Mail");
    run("layout tabbed");
    open(&mut clients, "Calendar");
    run("workspace 3");
    open(&mut clients, "Editor: letter.md");
    open(&mut clients, "Letter of thanks");
    run("floating enable, resize set 620 420, move position 700 430");
    for (title, (w, h)) in [
        ("Letter scan", (420, 560)),
        ("Music", (900, 560)),
        ("Old letters", (700, 620)),
    ] {
        open(&mut clients, title);
        run(&format!("floating enable, resize set {w} {h}"));
        settle(&mut clients);
        run("move scratchpad");
    }
    run("workspace 1");
    settle(&mut clients);
    run("poise_overview open");
    settle(&mut clients);
    // `let`, and then to the row.
    type_in(&[38, 18, 20]);
    both(&mut clients, "few");
    type_in(&[108]);
    settle(&mut clients);
    shoot("row-marked");
    run("poise_style label.overview \"fill #1d3557e6; text #f1faee; radius 4; line #a8dadc 1\"");
    settle(&mut clients);
    shoot("styled");
    run("poise_style reset");
    run("poise_overview close");
    clients.clear();
    comp.tick_ms(1000.0);
    for i in 0..30 {
        if i % 3 == 0 {
            run(&format!("workspace {}", i / 3 + 1));
        }
        const WHAT: [&str; 5] = ["Letter", "Log of the build", "Notes", "Mail", "Reader"];
        open(&mut clients, &format!("{} {}", WHAT[i % 5], i + 1));
        if i % 3 == 1 {
            run("splitv");
        }
    }
    run("poise_overview open");
    settle(&mut clients);
    // `e` finds most of them.
    type_in(&[18]);
    both(&mut clients, "many");
}
