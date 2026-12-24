//! A picture of title bars as a sway config makes them: tiled, tabbed and stacked windows with
//! focused, focused-inactive, unfocused and urgent titles, through the llvmpipe renderer.
//!
//! Not a check: it runs only when asked, with the config to draw.
//!
//! ```sh
//! POISE_TITLE_SHOT_CONFIG=~/.config/sway/config POISE_TITLE_SHOT_OUT=/tmp/titles.png \
//!   cargo nextest run -p poise-harness --test title_bars_shot --run-ignored only
//! ```

use std::path::PathBuf;
use std::time::Duration;

use poise_harness::{HeadlessCompositor, WaylandTestClient};

#[test]
#[ignore = "draws a picture of a given config; see the module docs"]
fn title_bars_of_a_sway_config() {
    let config_path = PathBuf::from(
        std::env::var("POISE_TITLE_SHOT_CONFIG").expect("POISE_TITLE_SHOT_CONFIG: a sway config"),
    );
    let out = PathBuf::from(
        std::env::var("POISE_TITLE_SHOT_OUT").expect("POISE_TITLE_SHOT_OUT: where the PNG goes"),
    );
    let mut config = poise_config::PoiseConfig::load_file(&config_path).expect("load the config");
    // Draw it, start nothing from it.
    config.startup_exec.clear();
    config.startup_exec_always.clear();
    config.xwayland = poise_config::XwaylandMode::Disable;
    config.appearance.animate_layout = false;
    // The host's fonts and the config's `font`, as `poise` itself starts.
    poise_render::font::configure_fonts(poise_render::font::FontSettings {
        source: poise_render::font::FontSource::System,
        description: config.appearance.font.clone(),
    });

    let comp = HeadlessCompositor::start_with_gles(1280, 720, config, false);
    let run = |cmd: &str| {
        let reply = comp.run_command(cmd);
        assert!(reply.contains("\"success\": true"), "{cmd}: {reply}");
    };
    let mut clients: Vec<(WaylandTestClient, u32)> = Vec::new();
    let open = |clients: &mut Vec<(WaylandTestClient, u32)>, title: &str, color: u32| {
        let mut client = WaylandTestClient::connect(&comp.wayland_socket);
        client.open_toplevel(title, title);
        clients.push((client, color));
    };

    // H[ tiled, T[ focused, urgent ], S[ unfocused, focused inactive ] ]
    open(&mut clients, "tiled", 0xFF28_2828);
    open(&mut clients, "focused tab", 0xFF32_302F);
    run("splitv");
    run("layout tabbed");
    open(&mut clients, "urgent tab", 0xFF3C_3836);
    run("focus parent");
    open(&mut clients, "unfocused stack", 0xFF32_302F);
    run("splitv");
    run("layout stacking");
    open(&mut clients, "focused-inactive stack", 0xFF28_2828);
    run("[app_id=\"^focused tab$\"] focus");
    run("[app_id=\"^urgent tab$\"] urgent enable");

    // Every client draws at the size it was last configured to.
    for _ in 0..3 {
        for (client, color) in &mut clients {
            client.pump(Duration::from_millis(30));
            client.commit_solid_shm_buffer(*color);
        }
    }
    comp.tick_ms(1000.0);
    let (frame, _) = comp.capture_png(&out);
    assert_eq!((frame.width, frame.height), (1280, 720));
    eprintln!("title bars: {}", out.display());
}
