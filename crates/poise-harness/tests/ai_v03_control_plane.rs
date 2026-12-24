//! Tier 3 E2E tests of the AI control plane: off-workspace capture, dry run and undo, MCP, events
//! and waits, the tags on windows, scoped tokens and the audit log.

use std::time::Duration;

use poise_harness::{HeadlessCompositor, WaylandTestClient};
use poise_render::RgbaFrame;

#[test]
fn tier3_ai_control_plane_off_workspace_capture_dry_run_undo_and_mcp() {
    use std::io::Cursor;

    use poise_ai::{
        AgentCapabilities, AiClientError, ERR_PERMISSION_DENIED, JsonRpcResponse, McpServer,
        RESOURCE_DESKTOP_HISTORY, RESOURCE_DESKTOP_SNAPSHOT, SocketMcpBridge, base64,
    };

    let comp = HeadlessCompositor::start(1280, 720);

    // Workspace 1: editor window with distinctive teal RGBA pixels.
    let mut c1 = WaylandTestClient::connect(&comp.wayland_socket);
    c1.open_toplevel("main.rs - Neovim", "nvim");
    let teal = [32u8, 210, 185, 255];
    let mut buf1 = Vec::with_capacity(160 * 100 * 4);
    for _ in 0..(160 * 100) {
        buf1.extend_from_slice(&teal);
    }
    c1.commit_rgba_shm_buffer(160, 100, &buf1);

    // Switch to workspace 2 and open browser + terminal windows.
    assert!(
        comp.run_command("workspace 2")
            .contains("\"success\": true")
    );
    let mut c2 = WaylandTestClient::connect(&comp.wayland_socket);
    c2.open_toplevel("PR #99 - Firefox", "firefox");
    let crimson = [220u8, 44, 72, 255];
    let mut buf2 = Vec::with_capacity(120 * 80 * 4);
    for _ in 0..(120 * 80) {
        buf2.extend_from_slice(&crimson);
    }
    c2.commit_rgba_shm_buffer(120, 80, &buf2);

    let mut c3 = WaylandTestClient::connect(&comp.wayland_socket);
    c3.open_toplevel("cargo test", "foot");
    let gold = [240u8, 195, 40, 255];
    let mut buf3 = Vec::with_capacity(100 * 60 * 4);
    for _ in 0..(100 * 60) {
        buf3.extend_from_slice(&gold);
    }
    c3.commit_rgba_shm_buffer(100, 60, &buf3);

    // 1. Semantic desktop snapshot over POISE_AI_SOCK across both workspaces.
    let mut ai = comp.ai();
    let snap = ai.get_desktop().expect("get_desktop");
    assert_eq!(snap.outputs.len(), 1);
    assert_eq!(snap.workspaces.len(), 2);
    assert_eq!(snap.windows.len(), 3);
    assert_eq!(snap.active_workspace.as_deref(), Some("2"));

    let win_a = snap
        .windows
        .iter()
        .find(|w| w.app_id == "nvim")
        .expect("nvim window");
    let win_b = snap
        .windows
        .iter()
        .find(|w| w.app_id == "firefox")
        .expect("firefox window");
    let win_c = snap
        .windows
        .iter()
        .find(|w| w.app_id == "foot")
        .expect("foot window");

    assert_eq!(win_a.workspace, "1");
    assert!(!win_a.visible, "ws 1 window should be off-workspace");
    assert!(win_a.has_buffer);
    assert_eq!(win_b.workspace, "2");
    assert_eq!(win_c.workspace, "2");
    assert_eq!(snap.focused_window, Some(win_c.id));

    // 2. Capability-scoped read-only session enforcement.
    let mut ro_ai = comp.ai();
    let hello = ro_ai
        .hello(Some(AgentCapabilities::read_only()))
        .expect("hello read_only");
    assert!(hello.capabilities.read_tree);
    assert!(hello.capabilities.capture_window);
    assert!(!hello.capabilities.arrange_windows);
    assert!(ro_ai.get_desktop().is_ok());
    match ro_ai.run_commands("split v", None, false) {
        Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
        other => panic!("expected permission denied on read-only session, got {other:?}"),
    }

    // 3. Capture inactive/off-workspace window (win_a on workspace 1) without switching
    //    workspaces or stealing focus!
    let cap_full = ai
        .capture_window(win_a.id, None)
        .expect("capture off-workspace window full");
    assert_eq!(cap_full.width, 160);
    assert_eq!(cap_full.height, 100);
    assert_eq!(cap_full.mime_type, "image/png");
    let decoded_full =
        RgbaFrame::decode_png(&base64::decode(&cap_full.png_base64).expect("decode full base64"))
            .expect("decode full png");
    assert_eq!(decoded_full.pixel(80, 50), teal);

    let cap_scaled = ai
        .capture_window(win_a.id, Some(80))
        .expect("capture off-workspace window scaled");
    assert_eq!(cap_scaled.width, 80);
    assert_eq!(cap_scaled.height, 50);
    assert_eq!(cap_scaled.original_width, 160);
    assert_eq!(cap_scaled.original_height, 100);
    let decoded_scaled = RgbaFrame::decode_png(
        &base64::decode(&cap_scaled.png_base64).expect("decode scaled base64"),
    )
    .expect("decode scaled png");
    assert_eq!(decoded_scaled.pixel(40, 25), teal);

    // Confirm active workspace & focus were NOT disturbed by off-workspace capture.
    let after_cap = ai.get_desktop().expect("snapshot after capture");
    assert_eq!(after_cap.active_workspace.as_deref(), Some("2"));
    assert_eq!(after_cap.focused_window, Some(win_c.id));

    // 4. Dry-run transaction returns accurate LayoutDiff without mutating live state.
    let dry = ai
        .run_commands(
            "move container to workspace 1; workspace 1",
            Some("preview-move"),
            true,
        )
        .expect("dry_run run_commands");
    assert!(dry.dry_run);
    assert!(dry.checkpoint_id.is_none());
    assert!(dry.diff.changed);
    assert_eq!(dry.diff.workspace_changes.len(), 1);
    assert_eq!(dry.diff.workspace_changes[0].before.as_deref(), Some("2"));
    assert_eq!(dry.diff.workspace_changes[0].after.as_deref(), Some("1"));
    assert!(
        dry.diff
            .window_changes
            .iter()
            .any(|wc| wc.window.raw() == win_c.id)
    );

    let still_unchanged = ai
        .get_desktop()
        .expect("live state unchanged after dry_run");
    assert_eq!(still_unchanged.active_workspace.as_deref(), Some("2"));
    assert_eq!(still_unchanged.focused_window, Some(win_c.id));
    assert_eq!(still_unchanged.history.undo_depth, 0);

    // 5. Apply commands as one transaction, then undo and verify exact prior state restoration.
    let applied = ai
        .run_commands(
            &format!(
                "[con_id={}] move container to workspace 1; workspace 1",
                win_b.node_id
            ),
            Some("review-pr"),
            false,
        )
        .expect("run_commands");
    assert!(!applied.dry_run);
    assert!(applied.checkpoint_id.is_some());
    assert!(applied.diff.changed);

    let after_run = ai.get_desktop().expect("desktop after run_commands");
    assert_eq!(after_run.active_workspace.as_deref(), Some("1"));
    assert_eq!(after_run.history.undo_depth, 1);
    let b_after = after_run
        .windows
        .iter()
        .find(|w| w.id == win_b.id)
        .expect("win_b after run_commands");
    assert_eq!(b_after.workspace, "1");

    let undo_res = ai.undo().expect("undo run_commands");
    assert!(undo_res.applied);
    assert_eq!(undo_res.undo_depth, 0);
    assert_eq!(undo_res.redo_depth, 1);

    let restored = ai.get_desktop().expect("desktop after undo");
    assert_eq!(restored.active_workspace.as_deref(), Some("2"));
    assert_eq!(restored.focused_window, Some(win_c.id));
    let b_restored = restored
        .windows
        .iter()
        .find(|w| w.id == win_b.id)
        .expect("win_b restored");
    assert_eq!(b_restored.workspace, "2");
    assert!(b_restored.annotations.is_empty());

    // 6. End-to-end MCP stdio server connected to live POISE_AI_SOCK.
    let bridge = SocketMcpBridge::connect(&comp.ai_socket).expect("connect MCP bridge");
    let mut mcp = McpServer::new(bridge);
    let mcp_script = format!(
        concat!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2024-11-05"}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","method":"notifications/initialized","params":{{}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":2,"method":"ping","params":{{}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/list","params":{{}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":4,"method":"resources/list","params":{{}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":5,"method":"resources/read","params":{{"uri":"{snap_uri}"}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":6,"method":"resources/read","params":{{"uri":"{hist_uri}"}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"poise_capture_window","arguments":{{"window_id":{win_a_id}}}}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"poise_annotate_window","arguments":{{"window_id":{win_a_id},"badge":"AGENT","status":"checked"}}}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"poise_undo","arguments":{{}}}}}}"#,
            "\n"
        ),
        snap_uri = RESOURCE_DESKTOP_SNAPSHOT,
        hist_uri = RESOURCE_DESKTOP_HISTORY,
        win_a_id = win_a.id,
    );

    let mut mcp_out = Vec::new();
    mcp.serve_stdio(Cursor::new(mcp_script.as_bytes()), &mut mcp_out)
        .expect("mcp serve_stdio");
    assert!(mcp.is_initialized());

    let responses: Vec<JsonRpcResponse> = String::from_utf8(mcp_out)
        .expect("utf8 mcp output")
        .lines()
        .map(|l| serde_json::from_str(l).expect("valid mcp json-rpc response"))
        .collect();
    assert_eq!(responses.len(), 9);
    assert!(responses.iter().all(|r| r.error.is_none()));

    // Every tool and resource is listed.
    assert_eq!(
        responses[2].result.as_ref().unwrap()["tools"]
            .as_array()
            .unwrap()
            .len(),
        poise_ai::mcp_tool_definitions().len()
    );
    assert_eq!(
        responses[3].result.as_ref().unwrap()["resources"]
            .as_array()
            .unwrap()
            .len(),
        4
    );

    // Verify MCP capture_window image block decodes to exact teal pixels of off-workspace win_a.
    let cap_blocks = responses[6].result.as_ref().unwrap()["content"]
        .as_array()
        .unwrap();
    assert_eq!(cap_blocks[0]["type"], "image");
    let mcp_png_b64 = cap_blocks[0]["data"].as_str().unwrap();
    let mcp_frame =
        RgbaFrame::decode_png(&base64::decode(mcp_png_b64).unwrap()).expect("decode mcp png");
    assert_eq!(mcp_frame.width, 160);
    assert_eq!(mcp_frame.height, 100);
    assert_eq!(mcp_frame.pixel(10, 10), teal);

    // Verify MCP annotate followed by MCP undo left win_a annotation clean again and workspace untouched.
    let final_snap = ai.get_desktop().expect("final desktop snapshot");
    assert_eq!(final_snap.active_workspace.as_deref(), Some("2"));
    assert_eq!(final_snap.focused_window, Some(win_c.id));
    let win_a_final = final_snap
        .windows
        .iter()
        .find(|w| w.id == win_a.id)
        .unwrap();
    assert!(win_a_final.annotations.is_empty());
}

#[test]
fn tier3_m2_events_waits_and_workspace_scope() {
    use std::io::Cursor;

    use poise_ai::{
        AgentCapabilities, AiClientError, ERR_PERMISSION_DENIED, JsonRpcResponse, McpServer,
        RESOURCE_DESKTOP_SNAPSHOT, SocketMcpBridge, WaitForWindowParams, base64,
    };

    let comp = HeadlessCompositor::start(1280, 720);

    // 1. Connect persistent POISE_AI_SOCK subscriber (zero polling).
    let mut sub = comp.ai();
    let sub_res = sub
        .subscribe(&["window", "workspace", "focus", "annotation", "mode"])
        .expect("ai.subscribe");
    assert_eq!(sub_res.topics.len(), 5);
    sub.set_read_timeout(Some(poise_harness::wait::ipc_timeout()))
        .expect("set_read_timeout");

    // Open user's primary Wayland client on workspace "1".
    let mut user_client = WaylandTestClient::connect(&comp.wayland_socket);
    user_client.open_toplevel("src/main.rs - Neovim", "nvim");
    assert_eq!(user_client.wait_for_size((1280, 720)), (1280, 720));

    // Drain live notifications from subscriber and assert window.opened + focus.changed arrived!
    let mut seen_kinds: Vec<String> = Vec::new();
    for _ in 0..8 {
        if seen_kinds.iter().any(|k| k == "window.opened")
            && seen_kinds.iter().any(|k| k == "focus.changed")
        {
            break;
        }
        let ev = sub.next_event().expect("expected live AiEvent");
        seen_kinds.push(ev.kind);
    }
    assert!(
        seen_kinds.iter().any(|k| k == "window.opened"),
        "expected window.opened in {seen_kinds:?}"
    );
    assert!(
        seen_kinds.iter().any(|k| k == "focus.changed"),
        "expected focus.changed in {seen_kinds:?}"
    );

    let mut ai = comp.ai();
    let initial_snap = ai.get_desktop().expect("initial snapshot");
    let user_win_id = initial_snap
        .windows
        .iter()
        .find(|w| w.app_id == "nvim")
        .expect("user nvim window")
        .id;
    assert_eq!(initial_snap.active_workspace.as_deref(), Some("1"));
    assert_eq!(initial_snap.focused_window, Some(user_win_id));

    // 2. Arm ai.wait_for_window on a background thread BEFORE the matching Wayland client maps.
    // The wait is armed when `ai_call_armed` returns; its deadline only guards against a hang.
    let wait_ms = poise_harness::wait::guard().as_millis() as u64;
    let waiter_handle = comp.ai_call_armed(
        "ai.wait_for_window",
        serde_json::to_value(WaitForWindowParams {
            app_id: Some("agent-browser".to_string()),
            title_contains: Some("Dashboard".to_string()),
            timeout_ms: Some(wait_ms),
            ..WaitForWindowParams::default()
        })
        .unwrap(),
        Duration::from_millis(wait_ms),
    );

    let mut agent_client = WaylandTestClient::connect(&comp.wayland_socket);
    agent_client.open_toplevel("Agent Dashboard", "agent-browser");
    let crimson = [215u8, 42u8, 86u8, 255u8];
    let mut pixels = Vec::with_capacity(120 * 80 * 4);
    for _ in 0..(120 * 80) {
        pixels.extend_from_slice(&crimson);
    }
    agent_client.commit_rgba_shm_buffer(120, 80, &pixels);

    let wait_res: poise_ai::WaitResult =
        serde_json::from_value(waiter_handle.join().unwrap().expect("wait_for_window"))
            .expect("wait result");
    assert!(
        wait_res.matched && !wait_res.timed_out && !wait_res.from_existing,
        "expected immediate wait match: {wait_res:?}"
    );
    let agent_win = wait_res.window.expect("matched semantic window");
    assert_eq!(agent_win.app_id, "agent-browser");
    assert!(agent_win.title.contains("Dashboard"));

    // Verify wait_for_window bounded timeout resolves cleanly when nothing matches.
    let timeout_res = ai
        .wait_for_window(&WaitForWindowParams {
            app_id: Some("nonexistent-app-xyz".to_string()),
            timeout_ms: Some(80),
            ..WaitForWindowParams::default()
        })
        .expect("wait timeout");
    assert!(!timeout_res.matched && timeout_res.timed_out);

    // 3. Move the agent's window to a workspace that no output shows: the user's workspace and
    //    focus stay as they are.
    poise_harness::ai_move_window(&mut ai, agent_win.id, "agent-sandbox");

    let after_move = ai.get_desktop().expect("desktop after move");
    assert_eq!(after_move.active_workspace.as_deref(), Some("1"));
    assert_eq!(after_move.focused_window, Some(user_win_id));
    let agent_win_snap = after_move
        .windows
        .iter()
        .find(|w| w.id == agent_win.id)
        .expect("agent window in snapshot");
    assert_eq!(agent_win_snap.workspace, "agent-sandbox");
    assert!(!agent_win_snap.visible, "agent window must be offscreen");

    // 4. Capture the hidden window's exact RGBA pixels without switching focus!
    let cap = ai
        .capture_window(agent_win.id, None)
        .expect("capture offscreen agent window");
    let decoded = RgbaFrame::decode_png(&base64::decode(&cap.png_base64).expect("decode b64"))
        .expect("decode png");
    assert_eq!(decoded.width, 120);
    assert_eq!(decoded.height, 80);
    assert_eq!(decoded.pixel(60, 40), crimson);

    // 5. Workspace-scoped capability enforcement: allow inside agent-sandbox, deny outside!
    let mut scoped_ai = comp.ai();
    let hello = scoped_ai
        .hello(Some(
            AgentCapabilities::full().with_allowed_workspaces(vec!["agent-sandbox".to_string()]),
        ))
        .expect("scoped hello");
    assert_eq!(
        hello.capabilities.allowed_workspaces.as_deref(),
        Some(&["agent-sandbox".to_string()][..])
    );

    // Allowed: annotate agent_win inside agent-sandbox.
    let ann = scoped_ai
        .annotate_window(
            agent_win.id,
            Some("SANDBOX"),
            Some("running"),
            Some("claude-m2"),
            None,
            false,
        )
        .expect("annotate inside sandbox");
    assert_eq!(ann.annotations.status.as_deref(), Some("running"));

    // Verify persistent subscriber receives the live `annotation.updated` notification!
    let mut saw_annotation = false;
    for _ in 0..32 {
        let ev = sub.next_event().expect("subscriber event");
        if ev.kind == "annotation.updated" && ev.window_id == Some(agent_win.id) {
            assert_eq!(ev.annotation_status.as_deref(), Some("running"));
            saw_annotation = true;
            break;
        }
    }
    assert!(
        saw_annotation,
        "subscriber must receive live annotation.updated notification"
    );

    // Denied: mutating user_win on workspace "1" returns ERR_PERMISSION_DENIED!
    match scoped_ai.annotate_window(user_win_id, Some("NOPE"), None, None, None, false) {
        Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
        other => {
            panic!("expected permission denied on cross-workspace annotate, got {other:?}")
        }
    }
    match scoped_ai.focus_window(user_win_id) {
        Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
        other => panic!("expected permission denied on cross-workspace focus, got {other:?}"),
    }

    // 6. The same through the MCP server.
    let bridge = SocketMcpBridge::connect(&comp.ai_socket).expect("connect MCP bridge");
    let mut mcp = McpServer::new(bridge);
    let mcp_script = format!(
        concat!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2024-11-05"}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":2,"method":"resources/subscribe","params":{{"uri":"{snap_uri}"}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"poise_wait_for_window","arguments":{{"app_id":"agent-browser","workspace":"agent-sandbox","include_existing":true}}}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":4,"method":"resources/unsubscribe","params":{{"uri":"{snap_uri}"}}}}"#,
            "\n"
        ),
        snap_uri = RESOURCE_DESKTOP_SNAPSHOT,
    );
    let mut mcp_out = Vec::new();
    mcp.serve_stdio(Cursor::new(mcp_script.as_bytes()), &mut mcp_out)
        .expect("mcp serve_stdio");

    let mcp_responses: Vec<JsonRpcResponse> = String::from_utf8(mcp_out)
        .unwrap()
        .lines()
        .filter_map(|l| serde_json::from_str::<JsonRpcResponse>(l).ok())
        .collect();
    assert_eq!(mcp_responses.len(), 4);
    assert!(mcp_responses.iter().all(|r| r.error.is_none()));

    // Final check: user's workspace "1" and nvim focus were NEVER disturbed across the entire test!
    let final_snap = ai.get_desktop().expect("final snapshot");
    assert_eq!(final_snap.active_workspace.as_deref(), Some("1"));
    assert_eq!(final_snap.focused_window, Some(user_win_id));
}

#[test]
fn tier3_m3_tags_provenance_and_undo() {
    let comp = HeadlessCompositor::start(1280, 720);

    // Open two real Wayland clients tiled side-by-side on workspace "1" with SHM buffers.
    let mut client_a = WaylandTestClient::connect(&comp.wayland_socket);
    client_a.open_toplevel("src/lib.rs - Helix", "helix");
    let blue = [52u8, 128u8, 224u8, 255u8];
    let mut pixels_a = Vec::with_capacity(160 * 100 * 4);
    for _ in 0..(160 * 100) {
        pixels_a.extend_from_slice(&blue);
    }
    client_a.commit_rgba_shm_buffer(160, 100, &pixels_a);

    let mut client_b = WaylandTestClient::connect(&comp.wayland_socket);
    client_b.open_toplevel("cargo nextest", "foot");
    let green = [48u8, 196u8, 132u8, 255u8];
    let mut pixels_b = Vec::with_capacity(160 * 100 * 4);
    for _ in 0..(160 * 100) {
        pixels_b.extend_from_slice(&green);
    }
    client_b.commit_rgba_shm_buffer(160, 100, &pixels_b);

    assert_eq!(client_a.wait_for_size((640, 720)), (640, 720));
    assert_eq!(client_b.wait_for_size((640, 720)), (640, 720));

    let mut ai = comp.ai();
    let snap0 = ai.get_desktop().expect("initial desktop snapshot");
    let win_a = snap0
        .windows
        .iter()
        .find(|w| w.app_id == "helix")
        .expect("helix window")
        .clone();
    let win_b = snap0
        .windows
        .iter()
        .find(|w| w.app_id == "foot")
        .expect("foot window")
        .clone();
    let orig_a_rect = win_a.rect;

    let inspect_visuals = || -> serde_json::Value {
        let mut ipc = comp.ipc();
        let reply = ipc
            .send(poise_ipc::MessageType::RunCommand, b"poise_inspect_visuals")
            .expect("poise_inspect_visuals");
        serde_json::from_str(reply.payload_str().unwrap()).expect("valid visuals json")
    };

    // 1. Annotate windows: each gets a tag of glass, and the one that asks a ring.
    ai.annotate_window(
        win_a.id,
        Some("AGENT"),
        Some("working"),
        Some("claude"),
        None,
        false,
    )
    .expect("annotate win_a working");
    ai.annotate_window(
        win_b.id,
        Some("REVIEW"),
        Some("needs_approval"),
        Some("claude"),
        None,
        false,
    )
    .expect("annotate win_b needs_approval");

    let vis_ann = inspect_visuals();
    let win_a_vis = vis_ann["windows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["window_id"].as_u64() == Some(win_a.id))
        .expect("win_a visuals");
    let win_b_vis = vis_ann["windows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["window_id"].as_u64() == Some(win_b.id))
        .expect("win_b visuals");
    assert_eq!(win_a_vis["status"].as_str(), Some("working"));
    assert_eq!(win_a_vis["tag_visible"].as_bool(), Some(true));
    assert_eq!(win_b_vis["status"].as_str(), Some("needs_approval"));
    assert_eq!(win_b_vis["ring_visible"].as_bool(), Some(true));
    assert_eq!(win_b_vis["tag_visible"].as_bool(), Some(true));
    assert!(
        vis_ann["glass_count"].as_u64().unwrap_or(0) >= 2,
        "expected a tag of glass on both windows, got {vis_ann}"
    );

    // 2. Capture win_a -> verify Visual Provenance Pulse triggers on win_a!
    let _cap = ai
        .capture_window(win_a.id, None)
        .expect("capture win_a triggers provenance pulse");
    let vis_pulse = inspect_visuals();
    let win_a_pulse = vis_pulse["windows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["window_id"].as_u64() == Some(win_a.id))
        .expect("win_a pulse visuals");
    assert_eq!(win_a_pulse["provenance_kind"].as_str(), Some("capture"));
    assert!(
        win_a_pulse["provenance_intensity"].as_f64().unwrap_or(0.0) > 0.0,
        "capture provenance pulse should have positive intensity"
    );

    // 3. A command changes the layout as one step, and undo takes it back.
    let split = ai
        .run_commands("layout splitv", Some("vertical"), false)
        .expect("layout splitv");
    assert!(split.checkpoint_id.is_some());
    let rect_of_a = |snap: &poise_ai::SemanticDesktopSnapshot| {
        snap.windows.iter().find(|w| w.id == win_a.id).unwrap().rect
    };
    let rect = rect_of_a(&ai.get_desktop().expect("snapshot after splitv"));
    assert!(
        (rect.w - 1280.0).abs() < 2.0 && (rect.h - 360.0).abs() < 2.0,
        "expected SplitV 1280x360 rect, got {rect:?}"
    );
    assert!(ai.undo().expect("undo").applied);
    assert_eq!(
        rect_of_a(&ai.get_desktop().expect("snapshot after undo")),
        orig_a_rect
    );
}

#[test]
fn tier3_m4_scoped_tokens_and_audit() {
    use std::io::Cursor;
    use std::thread;

    use poise_ai::{
        AiClient, AiClientError, AuditLogResult, AuditOutcome, AuditQueryParams,
        ERR_PERMISSION_DENIED, JsonRpcResponse, McpServer, RESOURCE_DESKTOP_AUDIT, SocketMcpBridge,
        base64,
    };

    let comp = HeadlessCompositor::start(1280, 720);

    let solid_buf = |w: u32, h: u32, rgba: [u8; 4]| -> Vec<u8> {
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..(w * h) {
            out.extend_from_slice(&rgba);
        }
        out
    };

    // 1. Human workspace "1" with real Wayland client.
    let sapphire = [36u8, 92, 218, 255];
    let mut human_client = WaylandTestClient::connect(&comp.wayland_socket);
    human_client.open_toplevel("human-notes.md - Neovim", "human-nvim");
    human_client.commit_rgba_shm_buffer(120, 80, &solid_buf(120, 80, sapphire));
    assert_eq!(human_client.wait_for_size((1280, 720)), (1280, 720));

    let mut admin = comp.ai();
    let snap0 = admin.get_desktop().expect("initial snapshot");
    let human_win = snap0
        .windows
        .iter()
        .find(|w| w.app_id == "human-nvim")
        .expect("human window")
        .id;
    assert_eq!(snap0.active_workspace.as_deref(), Some("1"));
    assert_eq!(snap0.focused_window, Some(human_win));

    // 2. Spawn real Wayland clients for Agent Alpha (3 windows) and Agent Beta (2 windows)
    //    and move each to the workspace of its agent.
    let alpha_color = [28u8, 198, 168, 255];
    let beta_color = [214u8, 86, 48, 255];

    let mut a_c1 = WaylandTestClient::connect(&comp.wayland_socket);
    a_c1.open_toplevel("alpha-primary", "alpha.editor");
    a_c1.commit_rgba_shm_buffer(100, 60, &solid_buf(100, 60, alpha_color));

    let mut a_c2 = WaylandTestClient::connect(&comp.wayland_socket);
    a_c2.open_toplevel("alpha-secondary", "alpha.term");
    a_c2.commit_rgba_shm_buffer(100, 60, &solid_buf(100, 60, alpha_color));

    let mut a_c3 = WaylandTestClient::connect(&comp.wayland_socket);
    a_c3.open_toplevel("alpha-docs", "alpha.docs");
    a_c3.commit_rgba_shm_buffer(100, 60, &solid_buf(100, 60, alpha_color));

    let mut b_c1 = WaylandTestClient::connect(&comp.wayland_socket);
    b_c1.open_toplevel("beta-browser", "beta.browser");
    b_c1.commit_rgba_shm_buffer(100, 60, &solid_buf(100, 60, beta_color));

    let mut b_c2 = WaylandTestClient::connect(&comp.wayland_socket);
    b_c2.open_toplevel("beta-logs", "beta.logs");
    b_c2.commit_rgba_shm_buffer(100, 60, &solid_buf(100, 60, beta_color));

    let snap_all = admin.get_desktop().expect("snapshot with all clients");
    let find_win = |app: &str| -> u64 {
        snap_all
            .windows
            .iter()
            .find(|w| w.app_id == app)
            .unwrap_or_else(|| panic!("missing window {app}"))
            .id
    };
    let a_w1 = find_win("alpha.editor");
    let a_w2 = find_win("alpha.term");
    let a_w3 = find_win("alpha.docs");
    let b_w1 = find_win("beta.browser");
    let b_w2 = find_win("beta.logs");

    for wid in [a_w1, a_w2, a_w3] {
        poise_harness::ai_move_window(&mut admin, wid, "agent:alpha");
    }
    for wid in [b_w1, b_w2] {
        poise_harness::ai_move_window(&mut admin, wid, "agent:beta");
    }
    let node = |id: u64| {
        snap_all
            .windows
            .iter()
            .find(|w| w.id == id)
            .unwrap()
            .node_id
    };
    let [a_n2, a_n3, b_n1, b_n2] = [a_w2, a_w3, b_w1, b_w2].map(node);

    // Restore human focus cleanly on workspace "1" before concurrent agent runs.
    admin.focus_window(human_win).expect("focus human window");
    let pre_snap = admin.get_desktop().expect("pre-concurrent snapshot");
    assert_eq!(pre_snap.active_workspace.as_deref(), Some("1"));
    assert_eq!(pre_snap.focused_window, Some(human_win));

    // 4. Mint scoped capability tokens locked to agent:alpha and agent:beta respectively.
    let tok_alpha = admin
        .mint_token(
            "alpha",
            None,
            Some(vec!["agent:alpha".to_string()]),
            Some(60_000),
        )
        .expect("mint alpha token");
    let tok_beta = admin
        .mint_token(
            "beta",
            None,
            Some(vec!["agent:beta".to_string()]),
            Some(60_000),
        )
        .expect("mint beta token");

    let sessions = admin.list_sessions().expect("list_sessions");
    assert_eq!(sessions.tokens.len(), 2);
    let serialized_sessions = serde_json::to_string(&sessions).unwrap();
    assert!(!serialized_sessions.contains(&tok_alpha.token));
    assert!(!serialized_sessions.contains(&tok_beta.token));

    // 5. Run two concurrent scoped agent sessions in parallel threads!
    let sock_alpha = comp.ai_socket.clone();
    let sock_beta = comp.ai_socket.clone();
    let alpha_secret = tok_alpha.token.clone();
    let beta_secret = tok_beta.token.clone();

    let alpha_thread = thread::spawn(move || -> AiClient {
        let mut client =
            AiClient::connect_with_timeout(&sock_alpha, poise_harness::wait::ipc_timeout())
                .expect("alpha connect");
        let auth = client.authenticate(&alpha_secret).expect("alpha auth");
        assert!(auth.authenticated);
        assert_eq!(auth.agent_id, "alpha");

        // Scoped desktop view only reveals agent:alpha.
        let desk = client.get_desktop().expect("alpha get_desktop");
        assert_eq!(desk.workspaces.len(), 1);
        assert_eq!(desk.workspaces[0].name, "agent:alpha");
        assert_eq!(desk.windows.len(), 3);
        assert!(desk.windows.iter().all(|w| w.workspace == "agent:alpha"));

        // Dry-run then live command on its own hidden window.
        let float = format!("[con_id={a_n2}] floating enable");
        let dry = client
            .run_commands(&float, None, true)
            .expect("alpha dry run");
        assert!(dry.dry_run);
        assert!(dry.diff.changed);
        let live = client
            .run_commands(&float, None, false)
            .expect("alpha live command");
        assert!(!live.dry_run);
        assert!(live.checkpoint_id.is_some());

        // Annotate & capture own offscreen window!
        let ann = client
            .annotate_window(
                a_w1,
                Some("ALPHA"),
                Some("working"),
                Some("alpha"),
                None,
                false,
            )
            .expect("alpha annotate own window");
        assert_eq!(ann.annotations.badge.as_deref(), Some("ALPHA"));

        let cap = client
            .capture_window(a_w1, None)
            .expect("alpha capture own window");
        let frame = RgbaFrame::decode_png(&base64::decode(&cap.png_base64).unwrap()).expect("png");
        assert_eq!(frame.pixel(50, 30), alpha_color);

        // Cross-sandbox isolation attacks MUST ALL BE DENIED!
        match client.capture_window(b_w1, None) {
            Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
            other => panic!("expected denied cross-sandbox capture of beta, got {other:?}"),
        }
        match client.annotate_window(human_win, Some("INTRUDE"), None, None, None, false) {
            Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
            other => panic!("expected denied cross-sandbox annotate of human, got {other:?}"),
        }
        for command in [
            format!("[con_id={b_n1}] floating enable"),
            format!("[con_id={a_n3}] move container to workspace agent:beta"),
        ] {
            match client.run_commands(&command, None, false) {
                Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
                other => panic!("expected `{command}` denied, got {other:?}"),
            }
        }
        match client.mint_token("escalated", None, None, None) {
            Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
            other => panic!("expected denied token mint from scoped session, got {other:?}"),
        }

        client
    });

    let beta_thread = thread::spawn(move || -> AiClient {
        let mut client =
            AiClient::connect_with_timeout(&sock_beta, poise_harness::wait::ipc_timeout())
                .expect("beta connect");
        let auth = client.authenticate(&beta_secret).expect("beta auth");
        assert!(auth.authenticated);
        assert_eq!(auth.agent_id, "beta");

        // Scoped desktop view only reveals agent:beta.
        let desk = client.get_desktop().expect("beta get_desktop");
        assert_eq!(desk.workspaces.len(), 1);
        assert_eq!(desk.workspaces[0].name, "agent:beta");
        assert_eq!(desk.windows.len(), 2);
        assert!(desk.windows.iter().all(|w| w.workspace == "agent:beta"));

        let live = client
            .run_commands(&format!("[con_id={b_n2}] floating enable"), None, false)
            .expect("beta live command");
        assert!(live.checkpoint_id.is_some());

        // Annotate & capture own offscreen window!
        let ann = client
            .annotate_window(b_w1, Some("BETA"), Some("done"), Some("beta"), None, false)
            .expect("beta annotate own window");
        assert_eq!(ann.annotations.status.as_deref(), Some("done"));

        let cap = client
            .capture_window(b_w1, None)
            .expect("beta capture own window");
        let frame = RgbaFrame::decode_png(&base64::decode(&cap.png_base64).unwrap()).expect("png");
        assert_eq!(frame.pixel(50, 30), beta_color);

        // Cross-sandbox attacks against Alpha & Human MUST BE DENIED!
        match client.capture_window(a_w1, None) {
            Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
            other => panic!("expected denied cross-sandbox capture of alpha, got {other:?}"),
        }
        match client.focus_window(human_win) {
            Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
            other => panic!("expected denied cross-sandbox focus of human, got {other:?}"),
        }

        client
    });

    let mut alpha_client = alpha_thread.join().expect("alpha thread");
    let mut beta_client = beta_thread.join().expect("beta thread");

    // 6. Verify human focus was NEVER stolen and each agent changed only its own windows!
    let post_snap = admin.get_desktop().expect("post-concurrent snapshot");
    assert_eq!(post_snap.active_workspace.as_deref(), Some("1"));
    assert_eq!(post_snap.focused_window, Some(human_win));
    for (id, floating) in [
        (a_w2, true),
        (b_w2, true),
        (a_w3, false),
        (b_w1, false),
        (human_win, false),
    ] {
        let win = post_snap.windows.iter().find(|w| w.id == id).unwrap();
        assert_eq!(win.floating, floating, "{}", win.app_id);
    }

    // 7. Live-revoke Agent Beta's token -> Beta is immediately rejected while Alpha stays active!
    let rev = admin
        .revoke_token(&tok_beta.token_id)
        .expect("revoke beta token");
    assert!(rev.revoked);
    assert_eq!(rev.agent_id.as_deref(), Some("beta"));

    match beta_client.get_desktop() {
        Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
        other => panic!("expected revoked beta get_desktop denied, got {other:?}"),
    }
    match beta_client.capture_window(b_w1, None) {
        Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
        other => panic!("expected revoked beta capture denied, got {other:?}"),
    }
    // Alpha's non-revoked session still works!
    assert!(alpha_client.get_desktop().is_ok());

    // 8. Verify structured AI audit journal recorded all Allowed, DryRun, and Denied events!
    let denied_log = admin
        .audit_log(&AuditQueryParams {
            outcome: Some(AuditOutcome::Denied),
            ..AuditQueryParams::default()
        })
        .expect("query denied audit log");
    assert!(
        denied_log
            .entries
            .iter()
            .any(|e| e.agent_id == "alpha" && e.method == "poise.capture_window"),
        "missing alpha denied capture_window in {:?}",
        denied_log.entries
    );
    assert!(
        denied_log
            .entries
            .iter()
            .any(|e| e.agent_id == "alpha" && e.method == "poise.annotate_window"),
        "missing alpha denied annotate_window in {:?}",
        denied_log.entries
    );
    assert!(
        denied_log
            .entries
            .iter()
            .any(|e| e.agent_id == "beta" && e.method == "poise.capture_window"),
        "missing beta denied capture_window in {:?}",
        denied_log.entries
    );
    assert!(
        denied_log
            .entries
            .iter()
            .any(|e| e.agent_id == "beta" && e.method == "poise.get_desktop"),
        "missing post-revoke beta denied get_desktop in {:?}",
        denied_log.entries
    );

    let dry_log = admin
        .audit_log(&AuditQueryParams {
            agent_id: Some("alpha".to_string()),
            outcome: Some(AuditOutcome::DryRun),
            ..AuditQueryParams::default()
        })
        .expect("query dry_run audit log");
    assert!(
        dry_log
            .entries
            .iter()
            .any(|e| e.method == "poise.run_commands"),
        "missing alpha dry_run run_commands in {:?}",
        dry_log.entries
    );

    // 9. The same through the MCP server.
    let bridge = SocketMcpBridge::connect(&comp.ai_socket).expect("connect MCP bridge");
    let mut mcp = McpServer::new(bridge);
    let mcp_script = format!(
        concat!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2024-11-05"}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{{}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":3,"method":"resources/list","params":{{}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"poise_run_commands","arguments":{{"commands":"[con_id={a_n2}] floating disable","dry_run":true}}}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"poise_get_audit_log","arguments":{{"outcome":"denied","limit":20}}}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":6,"method":"resources/read","params":{{"uri":"{audit_uri}"}}}}"#,
            "\n",
        ),
        a_n2 = a_n2,
        audit_uri = RESOURCE_DESKTOP_AUDIT,
    );
    let mut mcp_out = Vec::new();
    mcp.serve_stdio(Cursor::new(mcp_script.as_bytes()), &mut mcp_out)
        .expect("mcp serve_stdio");

    let mcp_responses: Vec<JsonRpcResponse> = String::from_utf8(mcp_out)
        .unwrap()
        .lines()
        .filter_map(|l| serde_json::from_str::<JsonRpcResponse>(l).ok())
        .collect();
    assert_eq!(mcp_responses.len(), 6);
    assert!(mcp_responses.iter().all(|r| r.error.is_none()));
    assert_eq!(
        mcp_responses[1].result.as_ref().unwrap()["tools"]
            .as_array()
            .unwrap()
            .len(),
        poise_ai::mcp_tool_definitions().len()
    );
    assert_eq!(
        mcp_responses[2].result.as_ref().unwrap()["resources"]
            .as_array()
            .unwrap()
            .len(),
        4
    );

    let run_text = mcp_responses[3].result.as_ref().unwrap()["content"][0]["text"]
        .as_str()
        .unwrap();
    let run_val: serde_json::Value = serde_json::from_str(run_text).unwrap();
    assert_eq!(run_val["dry_run"], true);

    // Verify poise_get_audit_log tool returned the denied cross-sandbox entries.
    let audit_tool_text = mcp_responses[4].result.as_ref().unwrap()["content"][0]["text"]
        .as_str()
        .unwrap();
    let audit_tool_res: AuditLogResult = serde_json::from_str(audit_tool_text).unwrap();
    assert!(
        audit_tool_res
            .entries
            .iter()
            .any(|e| e.agent_id == "alpha" && e.outcome == AuditOutcome::Denied)
    );

    // Verify poise://desktop/audit MCP resource returns full JSON audit journal.
    let audit_res_contents = &mcp_responses[5].result.as_ref().unwrap()["contents"][0];
    assert_eq!(audit_res_contents["uri"], RESOURCE_DESKTOP_AUDIT);
    let audit_resource: AuditLogResult =
        serde_json::from_str(audit_res_contents["text"].as_str().unwrap()).unwrap();
    assert!(audit_resource.total_recorded >= 10);
    assert!(
        audit_resource
            .entries
            .iter()
            .any(|e| e.agent_id == "beta" && e.outcome == AuditOutcome::Denied)
    );
}
