//! Looking inside Poise is an IPC message of its own, and no command of sway's protocol.

use poise_harness::HeadlessCompositor;
use serde_json::Value;

fn json(text: &str) -> Value {
    serde_json::from_str(text).expect("json")
}

#[test]
fn every_part_can_be_asked_for() {
    let comp = HeadlessCompositor::start(1280, 720);
    for (what, has) in [
        ("dump", "tree"),
        ("overview", "previews"),
        ("visuals", "paint_node_count"),
        ("layers", "keyboard_focus_layer"),
        ("glass", "layer_effects"),
        ("v2", "session_locked"),
        ("input", "cursor_hidden"),
    ] {
        let reply = json(&comp.inspect(what));
        assert!(reply.get(has).is_some(), "{what} has no {has}: {reply}");
    }
}

#[test]
fn an_unknown_part_is_an_error() {
    let comp = HeadlessCompositor::start(1280, 720);
    let reply = json(&comp.inspect("nonsense"));
    assert_eq!(reply["success"], false, "{reply}");
}

#[test]
fn the_old_commands_fail_as_any_unknown_command() {
    let comp = HeadlessCompositor::start(1280, 720);
    for command in [
        "poise_debug_dump",
        "poise_inspect_layers",
        "poise_engine_debug",
    ] {
        let reply = json(&comp.run_command(command));
        assert_eq!(reply[0]["success"], false, "{command}: {reply}");
    }
}
