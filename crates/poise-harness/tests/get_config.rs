//! `GET_CONFIG` answers with the config text Poise loaded, as sway does.
//!
//! Clients read it to learn the session's bindings. swaypplet's held-Super sheet builds every row
//! from the `bindsym` lines in it; when Poise answered with its own TOML dump instead, the sheet
//! had no rows and showed as an empty glass card (dogfood #2, 2026-12-21).

use poise_harness::HeadlessCompositor;
use poise_ipc::protocol::MessageType;
use serde_json::Value;

fn get_config(comp: &HeadlessCompositor) -> String {
    let reply = comp
        .ipc()
        .send(MessageType::GetConfig, &[])
        .expect("get_config");
    let json: Value = serde_json::from_slice(&reply.payload).expect("get_config json");
    json["config"]
        .as_str()
        .expect("config is a string")
        .to_string()
}

const MAIN: &str = r#"# a sway config, as the owner writes it
set $mod Mod4
floating_modifier $mod
bindsym $mod+Return exec alacritty
bindsym --no-repeat $mod+Tab exec swaypplet-jump step
bindsym --release Caps_Lock exec swaypplet-osd --caps-lock
include conf.d/*.conf
"#;

#[test]
fn get_config_returns_the_loaded_sway_text_verbatim_and_follows_reload() {
    let dir = tempfile::tempdir().expect("tempdir");
    let conf_d = dir.path().join("conf.d");
    std::fs::create_dir_all(&conf_d).unwrap();
    std::fs::write(conf_d.join("10-more.conf"), "bindsym $mod+Escape kill\n").unwrap();
    let main_path = dir.path().join("config");
    std::fs::write(&main_path, MAIN).unwrap();

    let comp = HeadlessCompositor::start_with_config_file(1280, 720, main_path.clone());

    // Sway answers with the main file exactly as it was read: comments, variables and flags
    // untouched, includes not expanded.
    assert_eq!(get_config(&comp), MAIN);

    let next = MAIN.replace("exec alacritty", "exec foot");
    std::fs::write(&main_path, &next).unwrap();
    comp.run_command("reload");
    assert_eq!(get_config(&comp), next, "reload must refresh GET_CONFIG");
}
