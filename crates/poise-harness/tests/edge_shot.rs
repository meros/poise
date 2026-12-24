//! Pictures of the look "Edge, lift, glass" (docs/LOOK_EDGE.md) as a sway config makes it, to
//! hold beside the mockup. A config with `poise_look` is drawn in the look that it names.
//!
//! Not a check: it runs only when asked, with the config to draw and a folder for the PNGs.
//!
//! ```sh
//! POISE_EDGE_SHOT_CONFIG=~/.config/sway/config POISE_EDGE_SHOT_DIR=/tmp/edge \
//!   cargo nextest run -p poise-harness --test edge_shot --run-ignored only
//! ```

use std::path::PathBuf;
use std::time::Duration;

use poise_harness::{HeadlessCompositor, WaylandTestClient};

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
        assert!(reply.contains("\"success\":true"), "{line}: {reply}");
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
