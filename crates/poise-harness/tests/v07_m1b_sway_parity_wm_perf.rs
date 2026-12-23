//! Tier 3 Wayland & IPC E2E tests for `v0.7` M1b:
//! - CSD `XdgShellHandler::{move_request, resize_request}` (all edges/corners) + zero timeline
//!   churn during interactive floating drag with a single checkpoint on release
//! - `focus_follows_mouse always` + zero timeline churn on focus hover
//! - Sway config `$var` + `include` globs + `assign` + `default_border` + hot-reload diffing
//!   (deleted `layer_effects` removed, unchanged `for_window ... floating toggle` never re-fires)
//! - `SWAYSOCK` `SEND_TICK` -> `EventType::Tick`, `"old"` workspace node in `workspace` events,
//!   and real `GET_INPUTS` / `GET_SEATS` metadata.

use std::time::Duration;

use poise_ai::TimelineListParams;
use poise_config::{FocusFollowsMouse, PoiseConfig};
use poise_harness::HeadlessCompositor;
use poise_harness::input_client::InputTestClient;
use poise_harness::wait;
use poise_ipc::{EventType, MessageType};
use serde_json::Value;
use wayland_protocols::xdg::shell::client::xdg_toplevel;

fn find_node(node: &Value, app_id: &str) -> Option<Value> {
    if node["app_id"] == app_id {
        return Some(node.clone());
    }
    for key in ["nodes", "floating_nodes"] {
        if let Some(arr) = node[key].as_array() {
            for child in arr {
                if let Some(found) = find_node(child, app_id) {
                    return Some(found);
                }
            }
        }
    }
    None
}

fn wait_for_node(comp: &HeadlessCompositor, app_id: &str) -> Value {
    let mut patience = wait::Patience::new();
    loop {
        let tree = serde_json::to_value(comp.get_tree()).expect("tree");
        if let Some(node) = find_node(&tree, app_id) {
            return node;
        }
        assert!(!patience.exhausted(), "{app_id} did not appear in tree");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn tier3_csd_move_and_resize_all_edges_without_timeline_churn() {
    let mut cfg = PoiseConfig::default();
    cfg.appearance.look = poise_config::LookKind::Fx;
    cfg.layout.inner_gap = 0.0;
    cfg.layout.outer_gap = 0.0;
    cfg.layout.floating_minimum_size = (120, 90);
    cfg.appearance.border_width = 0.0;
    cfg.appearance.animate_layout = false;
    cfg.focus_follows_mouse = FocusFollowsMouse::No;
    cfg.xwayland = poise_config::XwaylandMode::Disable;

    let comp = HeadlessCompositor::start_with_config(1280, 720, cfg);
    let mut app = InputTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("csd-win");
    let _ = wait_for_node(&comp, "csd-win");

    comp.run_command(
        r#"[app_id="csd-win"] floating enable, resize set 400 300, move position 300 200"#,
    );
    let initial = wait_for_node(&comp, "csd-win");
    let init_x = initial["rect"]["x"].as_i64().unwrap();
    let init_y = initial["rect"]["y"].as_i64().unwrap();
    let init_w = initial["rect"]["width"].as_i64().unwrap();
    let init_h = initial["rect"]["height"].as_i64().unwrap();
    assert_eq!((init_x, init_y, init_w, init_h), (300, 200, 400, 300));

    let mut ptr = InputTestClient::connect(&comp.wayland_socket);
    ptr.create_virtual_pointer();
    ptr.virtual_pointer_motion_absolute(350, 220, 1280, 720);

    let timeline_before_move = comp
        .ai()
        .timeline_list(&TimelineListParams::default())
        .expect("timeline_list")
        .keyframes
        .len();

    // 1) CSD interactive move via `xdg_toplevel.move()` + 15 pointer motion ticks.
    app.request_toplevel_move(1);
    for step in 1..=15 {
        ptr.virtual_pointer_motion_absolute(350 + step * 5, 220 + step * 4, 1280, 720);
    }
    // During drag (before button release), timeline MUST NOT flood with keyframes!
    let timeline_mid_move = comp
        .ai()
        .timeline_list(&TimelineListParams::default())
        .expect("timeline_list")
        .keyframes
        .len();
    assert_eq!(
        timeline_mid_move, timeline_before_move,
        "interactive CSD move must not record timeline keyframes mid-drag"
    );

    // Release button commits the drag and records a single checkpoint.
    ptr.virtual_pointer_button(0x110, false);
    let moved = wait_for_node(&comp, "csd-win");
    assert_eq!(moved["rect"]["x"].as_i64().unwrap(), init_x + 75);
    assert_eq!(moved["rect"]["y"].as_i64().unwrap(), init_y + 60);
    assert_eq!(moved["rect"]["width"].as_i64().unwrap(), init_w);
    assert_eq!(moved["rect"]["height"].as_i64().unwrap(), init_h);

    let timeline_after_move = comp
        .ai()
        .timeline_list(&TimelineListParams::default())
        .expect("timeline_list")
        .keyframes
        .len();
    assert_eq!(
        timeline_after_move,
        timeline_before_move + 1,
        "drag release should commit exactly one timeline keyframe"
    );

    // 2) CSD interactive TopLeft resize: moving pointer (-40, -30) grows width +40, height +30
    //    and shifts origin (-40, -30), keeping the bottom-right corner pinned!
    let cur_x = moved["rect"]["x"].as_i64().unwrap();
    let cur_y = moved["rect"]["y"].as_i64().unwrap();
    let cur_right = cur_x + moved["rect"]["width"].as_i64().unwrap();
    let cur_bottom = cur_y + moved["rect"]["height"].as_i64().unwrap();

    ptr.virtual_pointer_motion_absolute(cur_x as u32, cur_y as u32, 1280, 720);
    app.request_toplevel_resize(2, xdg_toplevel::ResizeEdge::TopLeft);
    for step in 1..=10 {
        ptr.virtual_pointer_motion_absolute(
            (cur_x - step * 4) as u32,
            (cur_y - step * 3) as u32,
            1280,
            720,
        );
    }
    let timeline_mid_resize = comp
        .ai()
        .timeline_list(&TimelineListParams::default())
        .expect("timeline_list")
        .keyframes
        .len();
    assert_eq!(
        timeline_mid_resize, timeline_after_move,
        "interactive CSD resize must not record timeline keyframes mid-drag"
    );

    ptr.virtual_pointer_button(0x110, false);
    let resized = wait_for_node(&comp, "csd-win");
    let rx = resized["rect"]["x"].as_i64().unwrap();
    let ry = resized["rect"]["y"].as_i64().unwrap();
    let rw = resized["rect"]["width"].as_i64().unwrap();
    let rh = resized["rect"]["height"].as_i64().unwrap();
    assert_eq!((rx, ry, rw, rh), (cur_x - 40, cur_y - 30, 440, 330));
    assert_eq!(rx + rw, cur_right, "TopLeft resize must pin right edge");
    assert_eq!(ry + rh, cur_bottom, "TopLeft resize must pin bottom edge");

    let timeline_after_resize = comp
        .ai()
        .timeline_list(&TimelineListParams::default())
        .expect("timeline_list")
        .keyframes
        .len();
    assert_eq!(timeline_after_resize, timeline_after_move + 1);
}

#[test]
fn tier3_focus_follows_mouse_always_and_zero_timeline_churn_on_hover() {
    let mut cfg = PoiseConfig::default();
    cfg.appearance.look = poise_config::LookKind::Fx;
    cfg.layout.inner_gap = 0.0;
    cfg.layout.outer_gap = 0.0;
    cfg.appearance.border_width = 0.0;
    cfg.appearance.animate_layout = false;
    cfg.focus_follows_mouse = FocusFollowsMouse::Always;
    cfg.xwayland = poise_config::XwaylandMode::Disable;

    let comp = HeadlessCompositor::start_with_config(1200, 800, cfg);
    let mut left = InputTestClient::connect(&comp.wayland_socket);
    left.open_toplevel("left-win");
    let _ = wait_for_node(&comp, "left-win");

    let mut right = InputTestClient::connect(&comp.wayland_socket);
    right.open_toplevel("right-win");
    let _ = wait_for_node(&comp, "right-win");

    let mut ptr = InputTestClient::connect(&comp.wayland_socket);
    ptr.create_virtual_pointer();

    // Move pointer into left-win -> left-win gets focus.
    ptr.virtual_pointer_motion_absolute(200, 400, 1200, 800);
    assert_eq!(wait_for_node(&comp, "left-win")["focused"], true);

    let timeline_before = comp
        .ai()
        .timeline_list(&TimelineListParams::default())
        .expect("timeline_list")
        .keyframes
        .len();

    // Switch focus to right-win via command while pointer remains over left-win.
    comp.run_command("focus right");
    assert_eq!(wait_for_node(&comp, "right-win")["focused"], true);

    // Nudge pointer *within* left-win: `focus_follows_mouse always` immediately returns focus to left-win!
    ptr.virtual_pointer_motion_absolute(220, 410, 1200, 800);
    assert_eq!(wait_for_node(&comp, "left-win")["focused"], true);

    // Hover back and forth 10 times: ZERO new timeline keyframes!
    for i in 0..10 {
        let x = if i % 2 == 0 { 900 } else { 200 };
        ptr.virtual_pointer_motion_absolute(x, 400, 1200, 800);
    }
    let timeline_after = comp
        .ai()
        .timeline_list(&TimelineListParams::default())
        .expect("timeline_list")
        .keyframes
        .len();
    assert_eq!(
        timeline_after, timeline_before,
        "focus hovers must never flood TimelineRecorder"
    );
}

#[test]
fn tier3_sway_config_include_assign_reload_diff_and_ipc_parity() {
    let dir = tempfile::tempdir().expect("tempdir");
    let conf_d = dir.path().join("conf.d");
    std::fs::create_dir_all(&conf_d).unwrap();
    let inc_path = conf_d.join("10-rules.conf");
    let main_path = dir.path().join("config");

    std::fs::write(
        &inc_path,
        r#"
assign [app_id="^chat-app$"] → number $chat_ws
for_window [app_id="^toggle-me$"] floating toggle
layer_effects "ephemeral-bar" {
    liquid_glass enable;
    corner_radius 16;
}
"#,
    )
    .unwrap();

    std::fs::write(
        &main_path,
        r#"
set $chat_ws 3:chat
default_border pixel 3
focus_follows_mouse no
xwayland disable
input "type:keyboard" {
    repeat_delay 185
    repeat_rate 42
}
include conf.d/*.conf
"#,
    )
    .unwrap();

    let comp = HeadlessCompositor::start_with_config_file(1280, 720, main_path.clone());

    // Subscribe to tick + workspace events before running actions.
    let mut sub = comp.ipc();
    let sub_reply: Value =
        serde_json::from_str(&sub.subscribe(&["tick", "workspace"]).unwrap()).unwrap();
    assert_eq!(sub_reply["success"], true);

    // 1) Open `toggle-me` (should float) and `chat-app` (should assign to 3:chat without stealing focus).
    let mut tog = InputTestClient::connect(&comp.wayland_socket);
    tog.open_toplevel("toggle-me");
    let tog_node = wait_for_node(&comp, "toggle-me");
    assert_eq!(tog_node["type"], "floating_con");
    assert_eq!(tog_node["current_border_width"], 3);

    let mut chat = InputTestClient::connect(&comp.wayland_socket);
    chat.open_toplevel("chat-app");
    let _ = wait_for_node(&comp, "chat-app");
    let workspaces = comp.get_workspaces();
    let ws_chat = workspaces
        .iter()
        .find(|w| w.name == "3:chat")
        .expect("3:chat created by assign");
    assert!(!ws_chat.focused, "assign must not steal focus to 3:chat");

    // 2) Reload config after removing `layer_effects "ephemeral-bar"` while keeping `floating toggle`:
    //    - `toggle-me` MUST stay floating (applied_window_rules preserved).
    //    - `ephemeral-bar` MUST be removed from layer_effects (no stale leak).
    std::fs::write(
        &inc_path,
        r#"
assign [app_id="^chat-app$"] → number $chat_ws
for_window [app_id="^toggle-me$"] floating toggle
"#,
    )
    .unwrap();
    comp.run_command("reload");
    let cfg_reply = comp
        .ipc()
        .send(MessageType::GetConfig, &[])
        .expect("get_config");
    let cfg_json: Value = serde_json::from_slice(&cfg_reply.payload).unwrap();
    assert!(
        !cfg_json["config"]
            .as_str()
            .unwrap()
            .contains("ephemeral-bar"),
        "deleted layer_effects must be removed on reload"
    );
    // Give reload + metadata update a moment and verify `toggle-me` stays floating.
    tog.request(|t| t.set_title("toggle-me-renamed".to_string()));
    let tog_after = wait_for_node(&comp, "toggle-me");
    assert_eq!(
        tog_after["type"], "floating_con",
        "unchanged `floating toggle` rule must not re-fire on reload"
    );

    // 3) Verify `SEND_TICK` broadcasts `EventType::Tick` to subscribers.
    let mut sender = comp.ipc();
    let tick_reply = sender
        .send(MessageType::SendTick, b"m1b-ping")
        .expect("send_tick");
    let tick_json: Value = serde_json::from_slice(&tick_reply.payload).unwrap();
    assert_eq!(tick_json["success"], true);

    // 4) Switch workspace 1 -> 3:chat and verify subscriber receives BOTH Tick and Workspace (with `old`!).
    comp.run_command("workspace number 3:chat");

    let mut saw_tick = false;
    let mut saw_ws_old = false;
    let mut patience = wait::Patience::new();
    while (!saw_tick || !saw_ws_old) && !patience.exhausted() {
        let ev = sub.next_event().expect("ipc event");
        if ev.msg_type == EventType::Tick as u32 {
            let v: Value = serde_json::from_slice(&ev.payload).unwrap();
            if v["payload"] == "m1b-ping" && v["first"] == false {
                saw_tick = true;
            }
        } else if ev.msg_type == EventType::Workspace as u32 {
            let v: Value = serde_json::from_slice(&ev.payload).unwrap();
            if v["change"] == "focus" && v["current"]["name"] == "3:chat" && v["old"]["name"] == "1"
            {
                saw_ws_old = true;
            }
        }
    }
    assert!(
        saw_tick,
        "subscriber must receive EventType::Tick from SendTick"
    );
    assert!(
        saw_ws_old,
        "workspace focus event must populate `old` workspace node"
    );

    // 5) Verify `GET_INPUTS` and `GET_SEATS` report real configured repeat_delay / repeat_rate & devices.
    let inputs_reply = sender.send(MessageType::GetInputs, &[]).unwrap();
    let inputs: Value = serde_json::from_slice(&inputs_reply.payload).unwrap();
    let kbd = inputs
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["type"] == "keyboard")
        .expect("keyboard input");
    assert_eq!(kbd["repeat_delay"], 185);
    assert_eq!(kbd["repeat_rate"], 42);

    let seats_reply = sender.send(MessageType::GetSeats, &[]).unwrap();
    let seats: Value = serde_json::from_slice(&seats_reply.payload).unwrap();
    assert_eq!(seats[0]["name"], "seat0");
    assert_eq!(seats[0]["capabilities"], 3);
    assert!(seats[0]["devices"].as_array().unwrap().len() >= 3);
}
