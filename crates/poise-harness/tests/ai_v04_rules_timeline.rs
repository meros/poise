//! Tier 3 E2E tests for v0.4 M3-M4: semantic auto-routing rules, visual diff triggers,
//! JSON/TOML config roundtrip, deterministic time-travel timeline, scrubbing, and telemetry.

use std::time::{Duration, Instant};

use poise_ai::AiClient;
use poise_harness::{HeadlessCompositor, RecordedKeyboardEvent, WaylandTestClient};

#[test]
fn tier3_v04_m3_semantic_rules_visual_diff_and_config_roundtrip() {
    use std::collections::BTreeMap;
    use std::io::Cursor;

    use poise_ai::{
        AgentAnnotation, ConfigFormat, FocusPolicy, JsonRpcResponse, McpServer,
        RESOURCE_DESKTOP_RULES, RuleAction, RuleListResult, RuleMatcher, SemanticRule,
        SocketMcpBridge,
    };
    use poise_math::Point;

    let comp = HeadlessCompositor::start(1280, 720);
    let mut admin = comp.ai();

    // 1. Open a real Human Wayland client on Workspace 1 and verify it holds keyboard focus.
    let mut human_client = WaylandTestClient::connect(&comp.wayland_socket);
    human_client.open_toplevel("Human Editor", "zed");
    human_client.pump(Duration::from_millis(60));

    let snap0 = admin.get_desktop().expect("initial desktop snapshot");
    let human_win = snap0
        .windows
        .iter()
        .find(|w| w.app_id == "zed")
        .expect("human zed window");
    assert_eq!(human_win.workspace, "1");
    assert_eq!(snap0.focused_window, Some(human_win.id));
    let human_id = human_win.id;

    // Clear recorded Wayland input events on Human client so we can assert zero focus theft.
    human_client.clear_input_events();

    // 2. Register a SemanticRule matching `agent-*` -> auto-create `agent:web` (`NoFocus` +
    //    `working` annotation + mark).
    let rule = SemanticRule {
        id: "route-agent-web".to_string(),
        description: Some("Isolate agent browsers offscreen without stealing focus".into()),
        matcher: RuleMatcher {
            app_id_glob: Some("agent-*".to_string()),
            title_contains: None,
            initial_only: true,
        },
        action: RuleAction {
            assign_workspace: Some("agent:web".to_string()),
            auto_create_agent_workspace: true,
            floating: Some(false),
            mark: Some("agent-web".to_string()),
            annotation: Some(AgentAnnotation {
                badge: Some("WEB".to_string()),
                status: Some("working".to_string()),
                owner: Some("web-agent".to_string()),
                tags: BTreeMap::from([("sandbox".to_string(), "web".to_string())]),
            }),
            focus_policy: FocusPolicy::NoFocus,
        },
        priority: 10,
    };
    let added = admin.add_rule(&rule).expect("ai.add_rule");
    assert_eq!(added.rule.id, "route-agent-web");

    // 3. Map a real Wayland client with `app_id = "agent-browser"` and commit a uniform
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
    human_client.pump(Duration::from_millis(60));

    // Verify agent-browser landed directly on auto-created `WorkspaceKind::Agent` `agent:web`
    // with its `working` annotation, while the Human client on Workspace 1 kept focus 100%!
    let snap1 = admin.get_desktop().expect("snapshot after agent open");
    assert_eq!(snap1.active_workspace.as_deref(), Some("1"));
    assert_eq!(snap1.focused_window, Some(human_id));
    assert!(
        !human_client
            .state
            .keyboard_events
            .iter()
            .any(|ev| matches!(ev, RecordedKeyboardEvent::Leave)),
        "Human client must NEVER lose keyboard focus when NoFocus agent rule routes a window: {:?}",
        human_client.state.keyboard_events
    );

    let agent_ws = snap1
        .workspaces
        .iter()
        .find(|ws| ws.name == "agent:web")
        .expect("auto-created agent:web workspace");
    assert_eq!(agent_ws.kind, "agent");

    let agent_win = snap1
        .windows
        .iter()
        .find(|w| w.app_id == "agent-browser")
        .expect("agent-browser window");
    assert_eq!(agent_win.workspace, "agent:web");
    assert_eq!(agent_win.annotations.status.as_deref(), Some("working"));
    assert_eq!(agent_win.annotations.badge.as_deref(), Some("WEB"));
    assert_eq!(agent_win.annotations.owner.as_deref(), Some("web-agent"));
    assert!(agent_win.marks.contains(&"agent-web".to_string()));
    let agent_win_id = agent_win.id;

    // 4. Capture `agent-browser` to get `dhash64`; re-call with `if_changed_since_hash` and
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

    // 5. Arm `ai.wait_for_visual_change` on a second POISE_AI_SOCK connection, commit a
    //    modified RGBA SHM buffer with a localized bright yellow rectangle, and assert
    //    immediate wakeup with accurate `dirty_regions`, updated `dhash64`, and
    //    `changed_pixel_ratio > 0.0`.
    let ai_sock_path = comp.ai_socket.clone();
    let initial_hash_for_waiter = initial_hash.clone();
    let waiter_handle = std::thread::spawn(move || {
        let mut waiter = AiClient::connect(&ai_sock_path).expect("connect waiter");
        waiter
            .wait_for_visual_change(
                agent_win_id,
                Some(&initial_hash_for_waiter),
                Some(0.01),
                Some(5_000),
            )
            .expect("wait_for_visual_change")
    });

    // Give the waiter thread a brief moment to register its trigger inside the compositor.
    std::thread::sleep(Duration::from_millis(80));

    // Paint a 48x32 bright golden rectangle at (32, 24).
    let mut modified_rgba = base_rgba.clone();
    for y in 24u32..56 {
        for x in 32u32..80 {
            let idx = ((y as usize) * (frame_w as usize) + (x as usize)) * 4;
            modified_rgba[idx..idx + 4].copy_from_slice(&[250, 215, 50, 255]);
        }
    }
    let commit_started = Instant::now();
    agent_client.commit_rgba_shm_buffer(frame_w, frame_h, &modified_rgba);
    agent_client.pump(Duration::from_millis(40));

    let visual_res = waiter_handle.join().expect("waiter thread joined");
    assert!(
        commit_started.elapsed() < Duration::from_secs(2),
        "wait_for_visual_change should wake immediately on commit"
    );
    assert!(visual_res.changed);
    assert!(!visual_res.timed_out);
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

    // 6. Persistent config export/import round-trip (JSON & TOML):
    //    save custom profile + active rule -> export -> clear -> import -> assert restored!
    let saved_prof = admin
        .save_profile("m3-persisted", Some("M3 config bundle test"), Some("1"))
        .expect("save custom profile");
    assert_eq!(saved_prof.profile.name, "m3-persisted");

    let exported_json = admin
        .export_config(ConfigFormat::Json, false)
        .expect("export JSON config");
    assert_eq!(exported_json.rule_count, 1);
    assert_eq!(exported_json.profile_count, 1);

    let exported_toml = admin
        .export_config(ConfigFormat::Toml, false)
        .expect("export TOML config");
    assert_eq!(exported_toml.rule_count, 1);
    assert_eq!(exported_toml.profile_count, 1);

    // Clear rule and custom profile.
    assert!(admin.remove_rule("route-agent-web").unwrap().removed);
    assert!(admin.delete_profile("m3-persisted").unwrap().deleted);
    assert_eq!(admin.list_rules().unwrap().count, 0);
    assert!(
        !admin
            .list_profiles()
            .unwrap()
            .profiles
            .iter()
            .any(|p| p.name == "m3-persisted")
    );

    // Import back from TOML text with `replace: true` and assert exact restoration!
    let imported = admin
        .import_config_text(&exported_toml.encoded, Some(ConfigFormat::Toml), true)
        .expect("import TOML config");
    assert!(imported.replaced);
    assert_eq!(imported.imported_rules, 1);
    assert_eq!(imported.imported_profiles, 1);

    let rules_after = admin.list_rules().expect("list_rules after import");
    assert_eq!(rules_after.count, 1);
    assert_eq!(rules_after.rules[0].id, "route-agent-web");
    assert_eq!(
        rules_after.rules[0].action.assign_workspace.as_deref(),
        Some("agent:web")
    );
    assert!(
        admin
            .list_profiles()
            .unwrap()
            .profiles
            .iter()
            .any(|p| p.name == "m3-persisted")
    );

    // 7. End-to-end MCP verification of new M3 tools + `poise://desktop/rules` resource!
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
            r#"{{"jsonrpc":"2.0","id":4,"method":"resources/read","params":{{"uri":"{rules_uri}"}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"poise_list_rules","arguments":{{}}}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"poise_add_rule","arguments":{{"id":"mcp-temp-rule","matcher":{{"app_id_glob":"tmp-*"}},"action":{{"assign_workspace":"agent:web","focus_policy":"no_focus"}}}}}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"poise_remove_rule","arguments":{{"id":"mcp-temp-rule"}}}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"poise_capture_window","arguments":{{"window_id":{agent_win},"if_changed_since_hash":"{hash}"}}}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"poise_capture_window_diff","arguments":{{"window_id":{agent_win},"include_png":false}}}}}}"#,
            "\n",
        ),
        rules_uri = RESOURCE_DESKTOP_RULES,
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
    assert_eq!(mcp_responses.len(), 9);
    assert!(mcp_responses.iter().all(|r| r.error.is_none()));
    assert_eq!(
        mcp_responses[1].result.as_ref().unwrap()["tools"]
            .as_array()
            .unwrap()
            .len(),
        62
    );
    assert_eq!(
        mcp_responses[2].result.as_ref().unwrap()["resources"]
            .as_array()
            .unwrap()
            .len(),
        10
    );

    let rules_res = &mcp_responses[3].result.as_ref().unwrap()["contents"][0];
    assert_eq!(rules_res["uri"], RESOURCE_DESKTOP_RULES);
    let parsed_rules: RuleListResult =
        serde_json::from_str(rules_res["text"].as_str().unwrap()).unwrap();
    assert_eq!(parsed_rules.count, 1);
    assert_eq!(parsed_rules.rules[0].id, "route-agent-web");

    // Conditional MCP capture with matching `if_changed_since_hash` omits the image block!
    let cap_content = mcp_responses[7].result.as_ref().unwrap()["content"]
        .as_array()
        .unwrap();
    assert_eq!(cap_content.len(), 1);
    assert_eq!(cap_content[0]["type"], "text");
    let cap_meta: serde_json::Value =
        serde_json::from_str(cap_content[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(cap_meta["unchanged"], true);
    assert_eq!(cap_meta["dhash64"], updated_hash);

    // `poise_capture_window_diff` succeeded cleanly.
    assert_eq!(mcp_responses[8].result.as_ref().unwrap()["isError"], false);
}

#[test]
fn tier3_v04_m4_timeline_time_travel_and_telemetry() {
    use std::io::Cursor;

    use poise_ai::{
        AiClient, AiClientError, DesktopTelemetrySnapshot, ERR_PERMISSION_DENIED, JsonRpcResponse,
        McpServer, RESOURCE_DESKTOP_TELEMETRY, RESOURCE_DESKTOP_TIMELINE, SocketMcpBridge,
        TimelineListParams, TimelineListResult,
    };

    let comp = HeadlessCompositor::start(1280, 720);

    let solid_buf = |w: u32, h: u32, rgba: [u8; 4]| -> Vec<u8> {
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..(w * h) {
            out.extend_from_slice(&rgba);
        }
        out
    };

    // 1. Open two real Wayland clients on human workspace "1" in SplitH layout.
    let mut c1 = WaylandTestClient::connect(&comp.wayland_socket);
    c1.open_toplevel("editor.rs - Helix", "helix");
    c1.commit_rgba_shm_buffer(120, 80, &solid_buf(120, 80, [48, 128, 224, 255]));
    assert_eq!(
        c1.wait_for_size((1280, 720), Duration::from_secs(2)),
        (1280, 720)
    );

    let mut c2 = WaylandTestClient::connect(&comp.wayland_socket);
    c2.open_toplevel("cargo nextest", "foot");
    c2.commit_rgba_shm_buffer(120, 80, &solid_buf(120, 80, [52, 196, 152, 255]));
    assert_eq!(
        c2.wait_for_size((640, 720), Duration::from_secs(2)),
        (640, 720)
    );

    let mut admin = comp.ai();
    let snap_splith = admin.get_desktop().expect("splith snapshot");
    let w1 = snap_splith
        .windows
        .iter()
        .find(|w| w.app_id == "helix")
        .expect("w1")
        .id;
    let w2 = snap_splith
        .windows
        .iter()
        .find(|w| w.app_id == "foot")
        .expect("w2")
        .id;
    let r1_splith = snap_splith
        .windows
        .iter()
        .find(|w| w.id == w1)
        .unwrap()
        .rect;
    let r2_splith = snap_splith
        .windows
        .iter()
        .find(|w| w.id == w2)
        .unwrap()
        .rect;

    // 2. Explicit timeline mark + layout mutation to SplitV + second mark.
    let mark_splith = admin
        .timeline_mark("baseline-splith")
        .expect("timeline mark splith");
    assert_eq!(mark_splith.keyframe.label, "mark:baseline-splith");
    assert_eq!(mark_splith.keyframe.window_count, 2);

    let tx_splitv = admin
        .run_commands("layout splitv", Some("switch-to-splitv"), false)
        .expect("run_commands splitv");
    assert!(tx_splitv.diff.changed);
    let snap_splitv = admin.get_desktop().expect("splitv snapshot");
    let r1_splitv = snap_splitv
        .windows
        .iter()
        .find(|w| w.id == w1)
        .unwrap()
        .rect;
    assert!(
        (r1_splitv.w - 1280.0).abs() < 2.0 && (r1_splitv.h - 360.0).abs() < 2.0,
        "expected SplitV 1280x360, got {r1_splitv:?}"
    );

    let mark_splitv = admin
        .timeline_mark("after-splitv")
        .expect("timeline mark splitv");
    assert!(mark_splitv.keyframe.seq > mark_splith.keyframe.seq);

    // 3. Verify ordered timeline_list and accurate pure timeline_diff without mutating state.
    let listed = admin
        .timeline_list(&TimelineListParams::default())
        .expect("timeline_list");
    assert!(
        listed.keyframes.len() >= 4,
        "expected init + opens + marks/layout in timeline, got {:?}",
        listed.keyframes
    );
    assert!(
        listed
            .keyframes
            .windows(2)
            .all(|pair| pair[0].seq < pair[1].seq),
        "timeline keyframes must be strictly ordered by seq"
    );

    let diff_res = admin
        .timeline_diff(mark_splith.keyframe.seq, mark_splitv.keyframe.seq)
        .expect("timeline_diff");
    assert!(diff_res.diff.changed);
    assert_eq!(diff_res.diff.window_changes.len(), 2);

    // 4. Verify timeline_restore: dry_run -> preview (+ cancel & commit) -> direct restore + undo!
    let dry_res = admin
        .timeline_restore(mark_splith.keyframe.seq, true, false)
        .expect("timeline_restore dry_run");
    assert!(dry_res.dry_run);
    assert!(!dry_res.restored);
    assert!(dry_res.diff.changed);
    assert_eq!(dry_res.diff.window_changes.len(), 2);
    // Live desktop must still be SplitV!
    let still_splitv = admin
        .get_desktop()
        .unwrap()
        .windows
        .into_iter()
        .find(|w| w.id == w1)
        .unwrap()
        .rect;
    assert!((still_splitv.h - 360.0).abs() < 2.0);

    // preview: true enters non-destructive Ghost Layout Preview Mode!
    let prev_res = admin
        .timeline_restore(mark_splith.keyframe.seq, false, true)
        .expect("timeline_restore preview");
    assert!(prev_res.preview);
    assert!(!prev_res.restored);
    assert_eq!(prev_res.composition_mode.as_deref(), Some("layout_preview"));
    assert_eq!(
        admin.get_desktop().unwrap().composition_mode,
        "layout_preview"
    );
    // Live desktop STILL untouched while in Ghost Layout Preview!
    let still_splitv_preview = admin
        .get_desktop()
        .unwrap()
        .windows
        .into_iter()
        .find(|w| w.id == w1)
        .unwrap()
        .rect;
    assert!((still_splitv_preview.h - 360.0).abs() < 2.0);

    // Cancel preview cleanly -> returns to normal mode with zero mutation.
    let cancel = admin.cancel_preview().expect("cancel preview");
    assert!(cancel.cancelled);
    assert_eq!(cancel.composition_mode, "normal");

    // Re-enter preview and commit atomically -> restores historical SplitH geometry!
    let _ = admin
        .timeline_restore(mark_splith.keyframe.seq, false, true)
        .expect("re-enter timeline preview");
    let committed = admin.commit_preview().expect("commit timeline preview");
    assert!(committed.committed);
    assert!(committed.checkpoint_id.is_some());
    let after_commit = admin.get_desktop().unwrap();
    let r1_restored = after_commit
        .windows
        .iter()
        .find(|w| w.id == w1)
        .unwrap()
        .rect;
    let r2_restored = after_commit
        .windows
        .iter()
        .find(|w| w.id == w2)
        .unwrap()
        .rect;
    assert!((r1_restored.w - r1_splith.w).abs() < 2.0 && (r1_restored.h - r1_splith.h).abs() < 2.0);
    assert!((r2_restored.w - r2_splith.w).abs() < 2.0 && (r2_restored.h - r2_splith.h).abs() < 2.0);

    // Undo reverses the preview-committed restore back to SplitV!
    let undone_preview = admin.undo().expect("undo preview restore");
    assert!(undone_preview.applied);
    let after_undo_preview = admin
        .get_desktop()
        .unwrap()
        .windows
        .into_iter()
        .find(|w| w.id == w1)
        .unwrap()
        .rect;
    assert!((after_undo_preview.h - 360.0).abs() < 2.0);

    // Direct live restore + ai.undo!
    let direct = admin
        .timeline_restore(mark_splith.keyframe.seq, false, false)
        .expect("direct timeline restore");
    assert!(direct.restored);
    assert!(direct.checkpoint_id.is_some());
    let r1_direct = admin
        .get_desktop()
        .unwrap()
        .windows
        .into_iter()
        .find(|w| w.id == w1)
        .unwrap()
        .rect;
    assert!((r1_direct.w - r1_splith.w).abs() < 2.0);

    let undone_direct = admin.undo().expect("undo direct restore");
    assert!(undone_direct.applied);
    let r1_after_undo = admin
        .get_desktop()
        .unwrap()
        .windows
        .into_iter()
        .find(|w| w.id == w1)
        .unwrap()
        .rect;
    assert!((r1_after_undo.h - 360.0).abs() < 2.0);

    // 5. Non-destructive Interactive Timeline Scrubbing Mode (`ai.scrub_timeline`).
    let scrub_on = admin
        .scrub_timeline(Some(true), Some(mark_splith.keyframe.seq))
        .expect("enable timeline scrub");
    assert!(scrub_on.active);
    assert_eq!(scrub_on.composition_mode, "timeline_scrub");
    assert_eq!(
        scrub_on.selected_keyframe.as_ref().map(|k| k.seq),
        Some(mark_splith.keyframe.seq)
    );
    // Live WM geometry remains untouched during scrub!
    let r1_during_scrub = admin
        .get_desktop()
        .unwrap()
        .windows
        .into_iter()
        .find(|w| w.id == w1)
        .unwrap()
        .rect;
    assert!((r1_during_scrub.h - 360.0).abs() < 2.0);

    let scrub_off = admin
        .scrub_timeline(Some(false), None)
        .expect("disable timeline scrub");
    assert!(!scrub_off.active);
    assert_eq!(scrub_off.composition_mode, "normal");

    // 6. Exercise telemetry signals: agent workspace, scoped session + denial, capture cache hit.
    let _ = admin
        .create_agent_workspace("agent:obs", "observer", 960.0, 600.0)
        .expect("create agent:obs");
    let tok = admin
        .mint_token(
            "observer",
            None,
            Some(vec!["agent:obs".to_string()]),
            Some(60_000),
        )
        .expect("mint scoped token");
    let mut scoped_client = AiClient::connect(&comp.ai_socket).expect("scoped connect");
    scoped_client.authenticate(&tok.token).expect("scoped auth");
    // Trigger a scoped denial so denied_calls increments cleanly!
    match scoped_client.timeline_restore(mark_splith.keyframe.seq, false, false) {
        Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
        other => panic!("expected scoped timeline_restore denied, got {other:?}"),
    }

    // Capture w1 once (miss), then again with if_changed_since_hash (cache hit!).
    let cap1 = admin
        .capture_window_if_changed(w1, None, None)
        .expect("cap1");
    assert!(!cap1.unchanged);
    let cap2 = admin
        .capture_window_if_changed(w1, None, Some(&cap1.dhash64))
        .expect("cap2 cache hit");
    assert!(cap2.unchanged);

    let tel = admin.get_telemetry().expect("get_telemetry");
    assert_eq!(tel.compositor.active_outputs, 1);
    assert_eq!(tel.compositor.active_windows, 2);
    assert_eq!(tel.compositor.active_agent_workspaces, 1);
    assert!(tel.compositor.total_frames_rendered >= 1);
    assert!(tel.ai.total_rpc_calls >= 15);
    assert_eq!(tel.ai.capture_window_total, 2);
    assert_eq!(tel.ai.capture_window_cache_hits, 1);
    assert_eq!(tel.ai.active_scoped_sessions, 1);
    assert!(tel.ai.denied_calls >= 1);
    assert!(tel.ai.dry_run_calls >= 1);
    assert!(
        tel.ai
            .per_method_calls
            .get("ai.timeline_restore")
            .copied()
            .unwrap_or(0)
            >= 4
    );

    // 7. End-to-end MCP verification of new M4 tools + `poise://desktop/timeline` &
    //    `poise://desktop/telemetry` resources!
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
            r#"{{"jsonrpc":"2.0","id":4,"method":"resources/read","params":{{"uri":"{timeline_uri}"}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":5,"method":"resources/read","params":{{"uri":"{telemetry_uri}"}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"poise_timeline_mark","arguments":{{"label":"mcp-checkpoint"}}}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"poise_timeline_list","arguments":{{"limit":3}}}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"poise_timeline_diff","arguments":{{"from_seq":{from_seq},"to_seq":{to_seq}}}}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"poise_scrub_timeline","arguments":{{"enabled":true,"seq":{from_seq}}}}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{{"name":"poise_scrub_timeline","arguments":{{"enabled":false}}}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{{"name":"poise_timeline_restore","arguments":{{"seq":{from_seq},"dry_run":true}}}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{{"name":"poise_get_telemetry","arguments":{{}}}}}}"#,
            "\n",
        ),
        timeline_uri = RESOURCE_DESKTOP_TIMELINE,
        telemetry_uri = RESOURCE_DESKTOP_TELEMETRY,
        from_seq = mark_splith.keyframe.seq,
        to_seq = mark_splitv.keyframe.seq,
    );
    let mut mcp_out = Vec::new();
    mcp.serve_stdio(Cursor::new(mcp_script.as_bytes()), &mut mcp_out)
        .expect("mcp serve_stdio");

    let mcp_responses: Vec<JsonRpcResponse> = String::from_utf8(mcp_out)
        .unwrap()
        .lines()
        .filter_map(|l| serde_json::from_str::<JsonRpcResponse>(l).ok())
        .collect();
    assert_eq!(mcp_responses.len(), 12);
    assert!(mcp_responses.iter().all(|r| r.error.is_none()));
    assert_eq!(
        mcp_responses[1].result.as_ref().unwrap()["tools"]
            .as_array()
            .unwrap()
            .len(),
        62
    );
    assert_eq!(
        mcp_responses[2].result.as_ref().unwrap()["resources"]
            .as_array()
            .unwrap()
            .len(),
        10
    );

    let tl_res = &mcp_responses[3].result.as_ref().unwrap()["contents"][0];
    assert_eq!(tl_res["uri"], RESOURCE_DESKTOP_TIMELINE);
    let parsed_tl: TimelineListResult =
        serde_json::from_str(tl_res["text"].as_str().unwrap()).unwrap();
    assert!(parsed_tl.keyframes.len() >= 4);

    let tel_res = &mcp_responses[4].result.as_ref().unwrap()["contents"][0];
    assert_eq!(tel_res["uri"], RESOURCE_DESKTOP_TELEMETRY);
    let parsed_tel: DesktopTelemetrySnapshot =
        serde_json::from_str(tel_res["text"].as_str().unwrap()).unwrap();
    assert_eq!(parsed_tel.ai.capture_window_cache_hits, 1);
    assert_eq!(parsed_tel.compositor.active_agent_workspaces, 1);

    for (idx, resp) in mcp_responses.iter().enumerate().skip(5) {
        assert_eq!(
            resp.result.as_ref().unwrap()["isError"],
            false,
            "MCP tool call index {idx} failed: {resp:?}",
        );
    }

    drop(scoped_client);
}
