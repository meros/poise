//! Somebody without a config: a note with the keys, until the first window or a config of their own.

use poise_config::PoiseConfig;
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use poise_ipc::MessageType;

const W: u32 = 1280;
const H: u32 = 720;

/// `XDG_CONFIG_HOME` is an empty folder, which is returned: no config of this computer counts.
fn newcomer() -> (HeadlessCompositor, tempfile::TempDir) {
    let home = tempfile::tempdir().expect("dir");
    // SAFETY: nextest gives this test a process of its own, and no thread runs yet.
    unsafe { std::env::set_var("XDG_CONFIG_HOME", home.path()) };
    let (config, path) = PoiseConfig::load_auto(None).expect("settings");
    assert!(config.first_run.is_some());
    assert_eq!(path, None);
    let comp = HeadlessCompositor::start_with_gles(W, H, config, true);
    comp.tick_ms(1000.0);
    (comp, home)
}

/// The paper of the note, left of its text and above the middle: even, and unlike the desktop.
fn shows_note(comp: &HeadlessCompositor) -> bool {
    comp.tick_ms(500.0);
    let frame = comp.capture();
    if let Ok(path) = std::env::var("POISE_FIRST_RUN_SHOT") {
        frame.save_png(path).expect("the picture");
    }
    let (note, desktop) = (frame.pixel(W / 2, H / 2 - 80), frame.pixel(20, H / 2 - 80));
    note.iter().zip(desktop).any(|(a, b)| a.abs_diff(b) > 24)
}

#[test]
fn the_keys_are_on_the_screen_until_the_first_window() {
    let (comp, _home) = newcomer();
    assert!(shows_note(&comp));
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("app", "app");
    app.commit_solid_shm_buffer(0xFF20_4080);
    comp.tick_ms(1000.0);
    // It ends, and its window with it.
    drop(app);
    comp.tick_ms(1000.0);
    assert!(!shows_note(&comp));
}

#[test]
fn a_config_written_meanwhile_counts_from_the_next_reload() {
    let (comp, home) = newcomer();
    let text = || {
        let reply = comp.ipc().send(MessageType::GetConfig, &[]);
        let reply = reply.expect("the config").payload;
        let json: serde_json::Value = serde_json::from_slice(&reply).expect("json");
        json["config"].as_str().expect("text").to_string()
    };
    assert!(text().contains("bindsym $mod+Shift+e exit"));
    assert!(comp.run_command("reload").contains("true"));
    assert!(shows_note(&comp), "still no config");

    let own = home.path().join("poise");
    std::fs::create_dir(&own).expect("dir");
    std::fs::write(own.join("config"), "bogus 1\n").expect("write");
    assert!(comp.run_command("reload").contains("bogus"));
    let config = "bindsym Mod4+x exit\n";
    std::fs::write(own.join("config"), config).expect("write");
    assert!(comp.run_command("reload").contains("true"));
    assert_eq!(text(), config);
    assert!(!shows_note(&comp));
}
