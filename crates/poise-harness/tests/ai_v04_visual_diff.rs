//! Tier 3 E2E test of captures that say what changed: conditional capture, the diff to the last
//! one, and waiting for a change without polling.

use std::time::Duration;

use poise_harness::{HeadlessCompositor, WaylandTestClient};

#[test]
fn tier3_v04_m3_visual_diff() {
    use std::io::Cursor;

    use poise_ai::{JsonRpcResponse, McpServer, SocketMcpBridge};
    use poise_math::Point;

    let comp = HeadlessCompositor::start(1280, 720);
    let mut admin = comp.ai();

    // 1. Map a client on a workspace that no output shows, and commit a uniform
    //    160x120 dark-slate RGBA SHM buffer.
    let mut agent_client = WaylandTestClient::connect(&comp.wayland_socket);
    agent_client.open_toplevel("Agent Browser", "agent-browser");

    let frame_w = 160u32;
    let frame_h = 120u32;
    let base_rgba: Vec<u8> = [24u8, 36, 58, 255]
        .into_iter()
        .cycle()
        .take((frame_w * frame_h * 4) as usize)
        .collect();
    agent_client.commit_rgba_shm_buffer(frame_w, frame_h, &base_rgba);
    agent_client.pump(Duration::from_millis(60));
    let agent_win_id = admin.get_desktop().expect("snapshot").windows[0].id;
    poise_harness::ai_move_window(&mut admin, agent_win_id, "agent:web");

    // 2. Capture `agent-browser` to get `dhash64`; re-call with `if_changed_since_hash` and
    //    assert short-circuit (`unchanged == true`, empty `png_base64`).
    let cap1 = admin
        .capture_window(agent_win_id, None)
        .expect("initial capture_window");
    assert!(!cap1.unchanged);
    assert!(!cap1.png_base64.is_empty());
    assert_eq!(cap1.dhash64.len(), 16);
    let initial_hash = cap1.dhash64.clone();

    let cap2 = admin
        .capture_window_if_changed(agent_win_id, None, Some(&initial_hash))
        .expect("conditional capture_window");
    assert!(cap2.unchanged);
    assert!(cap2.png_base64.is_empty());
    assert_eq!(cap2.dhash64, initial_hash);

    let diff_same = admin
        .capture_window_diff(agent_win_id, None, Some(true), Some(16))
        .expect("unchanged capture_window_diff");
    assert!(diff_same.has_previous);
    assert!(diff_same.unchanged);
    assert_eq!(diff_same.diff.changed_pixel_ratio, 0.0);
    assert!(diff_same.diff.dirty_regions.is_empty());
    assert!(diff_same.png_base64.is_none());

    // 3. Arm `ai.wait_for_visual_change` on a second POISE_AI_SOCK connection, commit a
    //    modified RGBA SHM buffer with a localized bright yellow rectangle, and assert
    //    immediate wakeup with accurate `dirty_regions`, updated `dhash64`, and
    //    `changed_pixel_ratio > 0.0`.
    // The wait is armed when `ai_call_armed` returns; its deadline only guards against a hang,
    // and `timed_out` below tells a wake on the commit from one at the deadline.
    let wait = poise_harness::wait::guard();
    let waiter_handle = comp.ai_call_armed(
        "ai.wait_for_visual_change",
        serde_json::json!({
            "window_id": agent_win_id,
            "since_hash": initial_hash,
            "min_change_ratio": 0.01,
            "timeout_ms": wait.as_millis() as u64,
        }),
        wait,
    );

    // Paint a 48x32 bright golden rectangle at (32, 24).
    let mut modified_rgba = base_rgba.clone();
    for y in 24u32..56 {
        for x in 32u32..80 {
            let idx = ((y as usize) * (frame_w as usize) + (x as usize)) * 4;
            modified_rgba[idx..idx + 4].copy_from_slice(&[250, 215, 50, 255]);
        }
    }
    agent_client.commit_rgba_shm_buffer(frame_w, frame_h, &modified_rgba);
    agent_client.pump(Duration::from_millis(40));

    let visual_res: poise_ai::VisualChangeWaitResult = serde_json::from_value(
        waiter_handle
            .join()
            .unwrap()
            .expect("wait_for_visual_change"),
    )
    .expect("visual wait result");
    assert!(visual_res.changed);
    assert!(
        !visual_res.timed_out,
        "wait_for_visual_change should wake on the commit"
    );
    let updated_hash = visual_res
        .dhash64
        .as_deref()
        .expect("updated dhash64")
        .to_string();
    assert_ne!(updated_hash, initial_hash);

    let vdiff = visual_res.diff.expect("VisualDiff on wakeup");
    assert!(vdiff.changed_pixel_ratio > 0.0);
    let expected_ratio = (48.0 * 32.0) / ((frame_w * frame_h) as f32);
    assert!(
        (vdiff.changed_pixel_ratio - expected_ratio).abs() < 0.01,
        "unexpected changed_pixel_ratio: {} (expected ~{expected_ratio})",
        vdiff.changed_pixel_ratio
    );
    assert!(!vdiff.dirty_regions.is_empty());
    for rect in &vdiff.dirty_regions {
        assert!(rect.x >= 0.0 && rect.y >= 0.0);
        assert!(rect.right() <= frame_w as f32 && rect.bottom() <= frame_h as f32);
    }
    assert!(
        vdiff
            .dirty_regions
            .iter()
            .any(|r| r.contains(Point::new(56.0, 40.0))),
        "dirty_regions {:?} should cover edited box center (56, 40)",
        vdiff.dirty_regions
    );

    // Primary session's `capture_window_diff` compares against its cached initial frame and
    // returns both VisualDiff and PNG!
    let cap_diff = admin
        .capture_window_diff(agent_win_id, Some(80), Some(true), Some(16))
        .expect("changed capture_window_diff");
    assert!(cap_diff.has_previous);
    assert!(!cap_diff.unchanged);
    assert_eq!(cap_diff.dhash64, updated_hash);
    assert!(cap_diff.diff.changed_pixel_ratio > 0.0);
    assert!(cap_diff.png_base64.is_some());
    assert_eq!(cap_diff.width, 80);

    // 4. The same through the MCP server.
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
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"poise_capture_window","arguments":{{"window_id":{agent_win},"if_changed_since_hash":"{hash}"}}}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"poise_capture_window_diff","arguments":{{"window_id":{agent_win},"include_png":false}}}}}}"#,
            "\n",
        ),
        agent_win = agent_win_id,
        hash = updated_hash,
    );
    let mut mcp_out = Vec::new();
    mcp.serve_stdio(Cursor::new(mcp_script.as_bytes()), &mut mcp_out)
        .expect("mcp serve_stdio");

    let mcp_responses: Vec<JsonRpcResponse> = String::from_utf8(mcp_out)
        .unwrap()
        .lines()
        .filter_map(|l| serde_json::from_str::<JsonRpcResponse>(l).ok())
        .collect();
    assert_eq!(mcp_responses.len(), 5);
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

    // Conditional MCP capture with matching `if_changed_since_hash` omits the image block!
    let cap_content = mcp_responses[3].result.as_ref().unwrap()["content"]
        .as_array()
        .unwrap();
    assert_eq!(cap_content.len(), 1);
    assert_eq!(cap_content[0]["type"], "text");
    let cap_meta: serde_json::Value =
        serde_json::from_str(cap_content[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(cap_meta["unchanged"], true);
    assert_eq!(cap_meta["dhash64"], updated_hash);

    // `poise_capture_window_diff` succeeded cleanly.
    assert_eq!(mcp_responses[4].result.as_ref().unwrap()["isError"], false);
}
