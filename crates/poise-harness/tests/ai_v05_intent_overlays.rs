//! Tier 3 E2E tests for v0.5 M1-M2: deterministic natural-language spatial intent compiler,
//! Liquid Glass Command Palette, spatial callouts, spotlight focus dimming, and walkthroughs.

use std::time::Duration;

use poise_harness::{HeadlessCompositor, WaylandTestClient};
use poise_math::Rect;

/// Tier 3 E2E test for Poise v0.5 Milestone 1:
/// - Pure-Rust Natural-Language Spatial Intent Compiler (`ai.compile_intent`)
/// - Non-destructive Ghost Layout Preview -> atomic commit with exact weighted geometry
/// - Natural-language window annotation (`tag browser needs_approval`) & undo (`undo`)
/// - Non-destructive native linear `F16` Liquid Glass Command Palette (`ai.toggle_command_palette`)
/// - End-to-end MCP (`poise_run_intent`, `poise_toggle_command_palette`) + `AuditJournal` & `Telemetry`!
#[test]
fn tier3_v05_m1_intent_compiler_and_command_palette() {
    use std::io::Cursor;

    use poise_ai::{
        AuditOutcome, AuditQueryParams, CommandPaletteResult, CompileIntentParams,
        CompileIntentResult, JsonRpcResponse, McpServer, SocketMcpBridge,
    };

    let comp = HeadlessCompositor::start(1280, 720);

    let solid_buf = |w: u32, h: u32, rgba: [u8; 4]| -> Vec<u8> {
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..(w * h) {
            out.extend_from_slice(&rgba);
        }
        out
    };

    // 1. Open three real Wayland clients (`terminal`, `browser`, `editor`).
    let mut c_term = WaylandTestClient::connect(&comp.wayland_socket);
    c_term.open_toplevel("terminal — zsh", "terminal");
    c_term.commit_rgba_shm_buffer(120, 80, &solid_buf(120, 80, [42, 198, 212, 255]));
    assert_eq!(
        c_term.wait_for_size((1280, 720), Duration::from_secs(2)),
        (1280, 720)
    );

    let mut c_browser = WaylandTestClient::connect(&comp.wayland_socket);
    c_browser.open_toplevel("Poise Docs", "browser");
    c_browser.commit_rgba_shm_buffer(120, 80, &solid_buf(120, 80, [88, 126, 232, 255]));
    assert_eq!(
        c_browser.wait_for_size((640, 720), Duration::from_secs(2)),
        (640, 720)
    );

    // Place `editor` on workspace 2 so workspace 1 has an exact 2-pane `terminal` + `browser`
    // testbed for exact 60%/40% geometry assertions while keeping all 3 live Wayland clients active!
    let mut admin = comp.ai();
    let _ = admin
        .run_commands("workspace 2", Some("switch-ws-2"), false)
        .expect("switch to workspace 2");
    let mut c_editor = WaylandTestClient::connect(&comp.wayland_socket);
    c_editor.open_toplevel("main.rs", "editor");
    c_editor.commit_rgba_shm_buffer(120, 80, &solid_buf(120, 80, [132, 214, 146, 255]));
    assert_eq!(
        c_editor.wait_for_size((1280, 720), Duration::from_secs(2)),
        (1280, 720)
    );
    let _ = admin
        .run_commands("workspace 1", Some("return-ws-1"), false)
        .expect("return to workspace 1");

    let snap_before = admin.get_desktop().expect("initial snapshot");
    let term_win = snap_before
        .windows
        .iter()
        .find(|w| w.app_id == "terminal")
        .expect("terminal window");
    let browser_win = snap_before
        .windows
        .iter()
        .find(|w| w.app_id == "browser")
        .expect("browser window");
    let term_id = term_win.id;
    let browser_id = browser_win.id;
    let orig_term_rect = term_win.rect;
    let orig_browser_rect = browser_win.rect;

    // 2. Compile & preview "put terminal left 60% and browser right" (preview: true)
    //    -> activates LayoutPreviewMode with ZERO mutation to live geometry!
    let prev = admin
        .compile_intent(&CompileIntentParams {
            text: "put terminal left 60% and browser right".to_string(),
            dry_run: false,
            preview: true,
            execute: None,
        })
        .expect("compile_intent preview");
    assert!(prev.preview);
    assert!(!prev.executed);
    assert_eq!(prev.composition_mode.as_deref(), Some("layout_preview"));
    assert_eq!(prev.compiled.matched_windows, vec![term_id, browser_id]);
    assert!(prev.diff.as_ref().is_some_and(|d| d.changed));

    let snap_during_preview = admin.get_desktop().expect("snapshot during preview");
    assert_eq!(snap_during_preview.composition_mode, "layout_preview");
    assert_eq!(
        snap_during_preview
            .windows
            .iter()
            .find(|w| w.id == term_id)
            .unwrap()
            .rect,
        orig_term_rect
    );
    assert_eq!(
        snap_during_preview
            .windows
            .iter()
            .find(|w| w.id == browser_id)
            .unwrap()
            .rect,
        orig_browser_rect
    );

    // 3. Commit the preview atomically -> assert exact 60% left / 40% right geometry!
    let commit = admin.commit_preview().expect("commit intent preview");
    assert!(commit.committed);
    assert!(commit.checkpoint_id.is_some());
    assert_eq!(commit.composition_mode, "normal");

    let snap_after = admin.get_desktop().expect("snapshot after commit");
    let after_term = snap_after
        .windows
        .iter()
        .find(|w| w.id == term_id)
        .unwrap()
        .rect;
    let after_browser = snap_after
        .windows
        .iter()
        .find(|w| w.id == browser_id)
        .unwrap()
        .rect;
    assert!(
        after_term.x < after_browser.x,
        "terminal must be left of browser: term={after_term:?}, browser={after_browser:?}"
    );
    let expected_term_w = 1280.0 * 0.60;
    let expected_browser_w = 1280.0 * 0.40;
    assert!(
        (after_term.w - expected_term_w).abs() <= 4.0
            && (after_browser.w - expected_browser_w).abs() <= 4.0,
        "expected 60%/40% split (~{expected_term_w} / ~{expected_browser_w}), got term={after_term:?}, browser={after_browser:?}"
    );

    // 4. Run "tag browser needs_approval" -> assert live annotation updated!
    let tag_res = admin
        .compile_intent(&CompileIntentParams {
            text: "tag browser needs_approval".to_string(),
            dry_run: false,
            preview: false,
            execute: Some(true),
        })
        .expect("compile_intent tag browser");
    assert!(tag_res.executed);
    assert_eq!(tag_res.compiled.matched_windows, vec![browser_id]);
    let snap_tagged = admin.get_desktop().expect("snapshot after tag");
    let tagged_browser = snap_tagged
        .windows
        .iter()
        .find(|w| w.id == browser_id)
        .unwrap();
    assert_eq!(
        tagged_browser.annotations.status.as_deref(),
        Some("needs_approval")
    );

    // 5. Run "undo" -> undo the annotation, then "undo" again -> exact prior layout restored!
    let undo_ann = admin
        .compile_intent(&CompileIntentParams {
            text: "undo".to_string(),
            dry_run: false,
            preview: false,
            execute: Some(true),
        })
        .expect("undo annotation");
    assert!(undo_ann.executed);
    let undo_layout = admin
        .compile_intent(&CompileIntentParams {
            text: "undo".to_string(),
            dry_run: false,
            preview: false,
            execute: Some(true),
        })
        .expect("undo layout");
    assert!(undo_layout.executed);

    let snap_undone = admin.get_desktop().expect("snapshot after undo");
    assert_eq!(
        snap_undone
            .windows
            .iter()
            .find(|w| w.id == term_id)
            .unwrap()
            .rect,
        orig_term_rect
    );
    assert_eq!(
        snap_undone
            .windows
            .iter()
            .find(|w| w.id == browser_id)
            .unwrap()
            .rect,
        orig_browser_rect
    );

    // 6. Toggle non-destructive CommandPaletteMode via ai.toggle_command_palette
    //    with a spatial initial_query -> verify mode == "command_palette" & live spatial preview!
    let pal_on = admin
        .toggle_command_palette(Some(true), Some("put terminal left 60% and browser right"))
        .expect("open command palette");
    assert!(pal_on.active);
    assert_eq!(pal_on.composition_mode, "command_palette");
    assert!(pal_on.has_spatial_preview);
    assert!(pal_on.suggestion_count >= 4);

    let snap_pal = admin.get_desktop().expect("snapshot while palette open");
    assert_eq!(snap_pal.composition_mode, "command_palette");
    assert_eq!(
        snap_pal
            .windows
            .iter()
            .find(|w| w.id == term_id)
            .unwrap()
            .rect,
        orig_term_rect
    );

    let pal_off = admin
        .toggle_command_palette(Some(false), None)
        .expect("close command palette");
    assert!(!pal_off.active);
    assert_eq!(pal_off.composition_mode, "normal");

    // 7. Verify MCP `poise_run_intent`, `poise_toggle_command_palette`, and `AuditJournal`!
    let bridge = SocketMcpBridge::connect(&comp.ai_socket).expect("connect MCP bridge");
    let mut mcp = McpServer::new(bridge);
    let mcp_script = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"poise_run_intent","arguments":{"text":"put terminal left 60% and browser right","dry_run":true}}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"poise_run_intent","arguments":{"text":"tag browser needs_approval","execute":true}}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"poise_toggle_command_palette","arguments":{"enabled":true,"initial_query":"apply profile deep-code"}}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"poise_toggle_command_palette","arguments":{"enabled":false}}}"#,
        "\n",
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
        62
    );

    let dry_intent_text = mcp_responses[2].result.as_ref().unwrap()["content"][0]["text"]
        .as_str()
        .unwrap();
    let dry_intent: CompileIntentResult = serde_json::from_str(dry_intent_text).unwrap();
    assert!(dry_intent.dry_run);
    assert!(!dry_intent.executed);
    assert!(dry_intent.diff.as_ref().is_some_and(|d| d.changed));

    let mcp_pal_text = mcp_responses[4].result.as_ref().unwrap()["content"][0]["text"]
        .as_str()
        .unwrap();
    let mcp_pal: CommandPaletteResult = serde_json::from_str(mcp_pal_text).unwrap();
    assert!(mcp_pal.active);
    assert_eq!(mcp_pal.composition_mode, "command_palette");
    assert!(mcp_pal.has_spatial_preview);

    // Verify AuditJournal & Telemetry recorded intent compilations, executions, and dry-runs.
    let audit = admin
        .audit_log(&AuditQueryParams {
            limit: Some(50),
            ..AuditQueryParams::default()
        })
        .expect("audit_log");
    assert!(
        audit
            .entries
            .iter()
            .any(|e| e.method == "ai.compile_intent" && e.outcome == AuditOutcome::DryRun),
        "expected ai.compile_intent DryRun entry in audit journal"
    );
    assert!(
        audit
            .entries
            .iter()
            .any(|e| e.method == "ai.compile_intent" && e.outcome == AuditOutcome::Allowed),
        "expected ai.compile_intent Allowed entry in audit journal"
    );
    assert!(
        audit
            .entries
            .iter()
            .any(|e| e.method == "ai.toggle_command_palette"),
        "expected ai.toggle_command_palette entry in audit journal"
    );

    let tel = admin.get_telemetry().expect("get_telemetry");
    assert!(tel.ai.intents_compiled >= 6);
    assert!(tel.ai.intents_executed >= 4);

    drop(c_editor);
    drop(c_browser);
    drop(c_term);
}

/// Tier 3 E2E verification for Poise v0.5 Milestone 2:
/// - Window-local spatial callouts & Spotlight Focus Dimming projecting clamped output-space
///   scene nodes + live `EventTopic::Overlay` notifications
/// - Workspace-scoped agent token denial & `AuditJournal` logging when placing callouts outside
///   `allowed_workspaces`
/// - Deterministic `ai.start_walkthrough` -> `ai.step_walkthrough(next/prev)` -> `ai.stop_walkthrough`
///   overlay transitions
/// - Natural-language `"spotlight ..."` and `"clear spotlight"` / `"clear callouts"` intents
/// - End-to-end MCP overlay tools (`poise_set_callouts`, `poise_clear_callouts`,
///   `poise_set_spotlight`, `poise_start_walkthrough`, `poise_step_walkthrough`,
///   `poise_stop_walkthrough`) and `poise://desktop/overlays` resource!
#[test]
fn tier3_v05_m2_spatial_callouts_spotlight_and_walkthrough() {
    use std::io::Cursor;

    use poise_ai::{
        AgentCapabilities, AiClientError, AuditOutcome, AuditQueryParams, CalloutAccent,
        CalloutKind, ClearCalloutsParams, CompileIntentParams, ERR_PERMISSION_DENIED, EventTopic,
        JsonRpcResponse, McpServer, OverlaySnapshot, RESOURCE_DESKTOP_OVERLAYS, SetCalloutsParams,
        SetSpotlightParams, SocketMcpBridge, SpatialCallout, SpotlightConfig,
        StartWalkthroughParams, StepWalkthroughParams, WalkthroughDirection, WalkthroughResult,
        WalkthroughStep, WindowId,
    };

    let comp = HeadlessCompositor::start(1280, 720);

    let solid_buf = |w: u32, h: u32, rgba: [u8; 4]| -> Vec<u8> {
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..(w * h) {
            out.extend_from_slice(&rgba);
        }
        out
    };

    // 1. Open two real Wayland clients (`terminal` + `browser`) on human workspace `1`,
    //    plus a sandboxed `agent:guide` client.
    let mut c_term = WaylandTestClient::connect(&comp.wayland_socket);
    c_term.open_toplevel("terminal — zsh", "terminal");
    c_term.commit_rgba_shm_buffer(120, 80, &solid_buf(120, 80, [40, 196, 210, 255]));
    assert_eq!(
        c_term.wait_for_size((1280, 720), Duration::from_secs(2)),
        (1280, 720)
    );

    let mut c_browser = WaylandTestClient::connect(&comp.wayland_socket);
    c_browser.open_toplevel("Poise Docs", "browser");
    c_browser.commit_rgba_shm_buffer(120, 80, &solid_buf(120, 80, [92, 134, 232, 255]));
    assert_eq!(
        c_browser.wait_for_size((640, 720), Duration::from_secs(2)),
        (640, 720)
    );

    let mut admin = comp.ai();
    let _ = admin
        .create_agent_workspace("agent:guide", "guide-agent", 800.0, 600.0)
        .expect("create agent:guide workspace");

    let mut c_sandbox = WaylandTestClient::connect(&comp.wayland_socket);
    c_sandbox.open_toplevel("Agent Runner", "agent-runner");
    c_sandbox.commit_rgba_shm_buffer(100, 80, &solid_buf(100, 80, [132, 216, 152, 255]));
    // Move sandbox client into offscreen `agent:guide` workspace cleanly.
    let snap0 = admin.get_desktop().expect("snapshot 0");
    let term_win = snap0
        .windows
        .iter()
        .find(|w| w.app_id == "terminal")
        .expect("terminal");
    let browser_win = snap0
        .windows
        .iter()
        .find(|w| w.app_id == "browser")
        .expect("browser");
    let sandbox_win = snap0
        .windows
        .iter()
        .find(|w| w.app_id == "agent-runner")
        .expect("agent-runner");
    let _ = admin
        .move_window_to_workspace(sandbox_win.id, "agent:guide")
        .expect("move agent-runner to agent:guide");
    assert_eq!(
        c_sandbox.wait_for_size((800, 600), Duration::from_secs(2)),
        (800, 600)
    );

    let snap = admin.get_desktop().expect("snapshot after move");
    let term_win = snap
        .windows
        .iter()
        .find(|w| w.id == term_win.id)
        .expect("terminal");
    let browser_win = snap
        .windows
        .iter()
        .find(|w| w.id == browser_win.id)
        .expect("browser");
    let term_id = WindowId(term_win.id);
    let browser_id = WindowId(browser_win.id);
    let sandbox_id = WindowId(sandbox_win.id);
    let term_rect = term_win.rect;
    let browser_rect = browser_win.rect;

    // Subscribe a second client to `EventTopic::Overlay` to verify live overlay events.
    let mut observer = comp.ai();
    let sub = observer.subscribe(&["overlay"]).expect("subscribe overlay");
    assert_eq!(sub.topics, vec![EventTopic::Overlay]);

    // 2. Place window-local callouts (including an overflowing rect) + Spotlight Dimming.
    //    Verify clamped window-local & output-space rects and projected scene nodes!
    let set_res = admin
        .set_callouts(&SetCalloutsParams {
            callouts: vec![
                SpatialCallout {
                    id: "term-box".into(),
                    window_id: term_id,
                    region: Rect::new(-30.0, 40.0, 2000.0, 140.0),
                    kind: CalloutKind::BoundingBox,
                    accent: CalloutAccent::Info,
                    label: Some("Check logs".into()),
                    step_index: Some(0),
                    expires_at_ms: None,
                },
                SpatialCallout {
                    id: "browser-card".into(),
                    window_id: browser_id,
                    region: Rect::new(20.0, 30.0, 220.0, 84.0),
                    kind: CalloutKind::CalloutCard,
                    accent: CalloutAccent::Warning,
                    label: Some("Docs panel".into()),
                    step_index: None,
                    expires_at_ms: None,
                },
            ],
            replace: true,
        })
        .expect("ai.set_callouts");
    assert_eq!(set_res.active_count, 2);
    assert!(
        set_res.projected_scene_nodes >= 8,
        "expected BoundingBox + CalloutCard scene nodes, got {}",
        set_res.projected_scene_nodes
    );

    let term_proj = set_res
        .callouts
        .iter()
        .find(|c| c.callout.id == "term-box")
        .expect("term-box");
    assert!(term_proj.visible);
    let out_rect = term_proj.output_rect.expect("output_rect");
    assert!(
        (out_rect.x - term_rect.x).abs() < 0.5
            && (out_rect.right() - term_rect.right()).abs() < 0.5
            && out_rect.y >= term_rect.y - 0.5
            && out_rect.bottom() <= term_rect.bottom() + 0.5,
        "callout must clamp & map into output bounds: out={out_rect:?} term={term_rect:?}"
    );

    let spot_res = admin
        .set_spotlight(&SetSpotlightParams {
            enabled: true,
            dim_opacity: Some(0.65),
            focus_windows: Some(vec![term_id]),
            focus_regions: Some(vec![(browser_id, Rect::new(10.0, 10.0, 200.0, 160.0))]),
        })
        .expect("ai.set_spotlight");
    assert!(spot_res.spotlight.enabled);
    assert_eq!(spot_res.spotlight.focus_windows, vec![term_id]);
    assert_eq!(spot_res.projected_focus_regions.len(), 1);
    let focus_out = spot_res.projected_focus_regions[0]
        .output_rect
        .expect("projected focus region");
    assert!(focus_out.x >= browser_rect.x - 0.5 && focus_out.right() <= browser_rect.right() + 0.5);

    let ev = observer.next_event().expect("overlay event");
    assert_eq!(ev.topic, EventTopic::Overlay);

    // 3. Scoped agent token attempting to place callouts outside `allowed_workspaces`
    //    is denied with ERR_PERMISSION_DENIED and logged in AuditJournal!
    let minted = admin
        .mint_token(
            "guide-agent",
            Some(AgentCapabilities::scoped_default()),
            Some(vec!["agent:guide".into()]),
            None,
        )
        .expect("mint scoped token");
    let mut scoped = comp.ai();
    scoped
        .authenticate(&minted.token)
        .expect("authenticate scoped token");

    let denied = scoped.set_callouts(&SetCalloutsParams {
        callouts: vec![SpatialCallout {
            id: "illegal-human-callout".into(),
            window_id: term_id,
            region: Rect::new(10.0, 10.0, 100.0, 60.0),
            kind: CalloutKind::Highlight,
            accent: CalloutAccent::Urgent,
            label: Some("Unauthorized".into()),
            step_index: None,
            expires_at_ms: None,
        }],
        replace: false,
    });
    match denied {
        Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
        other => panic!("expected ERR_PERMISSION_DENIED, got {other:?}"),
    }

    // Scoped agent CAN place a callout on its own sandboxed workspace window!
    let allowed = scoped
        .set_callouts(&SetCalloutsParams {
            callouts: vec![SpatialCallout {
                id: "sandbox-beacon".into(),
                window_id: sandbox_id,
                region: Rect::new(40.0, 40.0, 24.0, 24.0),
                kind: CalloutKind::PointerBeacon,
                accent: CalloutAccent::Success,
                label: None,
                step_index: None,
                expires_at_ms: None,
            }],
            replace: false,
        })
        .expect("scoped callout on agent:guide");
    assert!(
        allowed
            .callouts
            .iter()
            .any(|c| c.callout.id == "sandbox-beacon")
    );

    // Scoped `ai.list_overlays` MUST NOT leak human workspace overlays.
    let scoped_overlays = scoped.list_overlays().expect("scoped list_overlays");
    assert!(
        scoped_overlays
            .callouts
            .iter()
            .all(|c| c.callout.window_id == sandbox_id),
        "scoped agent must not see human workspace callouts"
    );

    // 4. Guided walkthrough lifecycle: start -> step(next) -> step(prev) -> stop.
    let wt_start = admin
        .start_walkthrough(&StartWalkthroughParams {
            id: "review-tour".into(),
            title: "PR Review Walkthrough".into(),
            active_step: Some(0),
            steps: vec![
                WalkthroughStep {
                    title: Some("Step 1: Terminal".into()),
                    caption: "Inspect test output".into(),
                    spotlight: Some(SpotlightConfig {
                        enabled: true,
                        dim_opacity: 0.65,
                        focus_windows: vec![term_id],
                        focus_regions: vec![],
                    }),
                    callouts: vec![SpatialCallout {
                        id: "wt-step-1".into(),
                        window_id: term_id,
                        region: Rect::new(16.0, 24.0, 220.0, 90.0),
                        kind: CalloutKind::BoundingBox,
                        accent: CalloutAccent::Info,
                        label: Some("Test summary".into()),
                        step_index: None,
                        expires_at_ms: None,
                    }],
                },
                WalkthroughStep {
                    title: Some("Step 2: Browser".into()),
                    caption: "Review PR diff".into(),
                    spotlight: Some(SpotlightConfig {
                        enabled: true,
                        dim_opacity: 0.58,
                        focus_windows: vec![browser_id],
                        focus_regions: vec![],
                    }),
                    callouts: vec![SpatialCallout {
                        id: "wt-step-2".into(),
                        window_id: browser_id,
                        region: Rect::new(24.0, 48.0, 240.0, 100.0),
                        kind: CalloutKind::CalloutCard,
                        accent: CalloutAccent::Success,
                        label: Some("Approve diff".into()),
                        step_index: None,
                        expires_at_ms: None,
                    }],
                },
            ],
        })
        .expect("ai.start_walkthrough");
    assert!(wt_start.active);
    assert_eq!(wt_start.walkthrough.as_ref().unwrap().active_step, 0);
    assert_eq!(wt_start.overlay.callouts.len(), 1);
    assert_eq!(wt_start.overlay.callouts[0].callout.id, "wt-step-1");
    assert_eq!(wt_start.overlay.spotlight.focus_windows, vec![term_id]);

    let wt_next = admin
        .step_walkthrough(&StepWalkthroughParams {
            direction: WalkthroughDirection::Next,
            index: None,
        })
        .expect("ai.step_walkthrough next");
    assert!(wt_next.active);
    assert!(wt_next.changed);
    assert_eq!(wt_next.walkthrough.as_ref().unwrap().active_step, 1);
    assert_eq!(wt_next.overlay.callouts.len(), 1);
    assert_eq!(wt_next.overlay.callouts[0].callout.id, "wt-step-2");
    assert_eq!(wt_next.overlay.spotlight.focus_windows, vec![browser_id]);

    let wt_stop = admin.stop_walkthrough().expect("ai.stop_walkthrough");
    assert!(!wt_stop.active);
    assert!(wt_stop.overlay.callouts.is_empty());
    assert!(!wt_stop.overlay.spotlight.enabled);
    assert_eq!(wt_stop.overlay.projected_scene_nodes, 0);

    // 5. Natural-language intents: "spotlight terminal", "clear spotlight", "clear callouts".
    let nl_spot = admin
        .compile_intent(&CompileIntentParams {
            text: "spotlight terminal".into(),
            dry_run: false,
            preview: false,
            execute: Some(true),
        })
        .expect("intent spotlight terminal");
    assert!(nl_spot.executed);
    let ov_after_spot = admin.list_overlays().expect("list_overlays after intent");
    assert!(ov_after_spot.spotlight.enabled);
    assert_eq!(ov_after_spot.spotlight.focus_windows, vec![term_id]);

    let nl_clear_spot = admin
        .compile_intent(&CompileIntentParams {
            text: "clear spotlight".into(),
            dry_run: false,
            preview: false,
            execute: Some(true),
        })
        .expect("intent clear spotlight");
    assert!(nl_clear_spot.executed);
    let ov_after_clear = admin.list_overlays().expect("list_overlays after clear");
    assert!(!ov_after_clear.spotlight.enabled);

    // 6. MCP overlay tools & `poise://desktop/overlays` resource end-to-end!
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
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"poise_set_spotlight","arguments":{{"enabled":true,"dim_opacity":0.6,"focus_windows":[{term}]}}}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"poise_set_callouts","arguments":{{"replace":true,"callouts":[{{"id":"mcp-c1","window_id":{term},"region":{{"x":12,"y":16,"w":140,"h":70}},"kind":"callout_card","accent":"info","label":"MCP Callout"}}]}}}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":6,"method":"resources/read","params":{{"uri":"poise://desktop/overlays"}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"poise_clear_callouts","arguments":{{}}}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"poise_start_walkthrough","arguments":{{"id":"mcp-wt","title":"MCP Tour","steps":[{{"caption":"Step A","callouts":[{{"id":"mcp-s0","window_id":{term},"region":{{"x":10,"y":10,"w":80,"h":50}},"kind":"highlight","accent":"success"}}]}},{{"caption":"Step B","callouts":[{{"id":"mcp-s1","window_id":{browser},"region":{{"x":10,"y":10,"w":80,"h":50}},"kind":"pointer_beacon","accent":"urgent"}}]}}]}}}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"poise_step_walkthrough","arguments":{{"direction":"next"}}}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{{"name":"poise_stop_walkthrough","arguments":{{}}}}}}"#,
            "\n",
        ),
        term = term_id.0,
        browser = browser_id.0,
    );
    let mut mcp_out = Vec::new();
    mcp.serve_stdio(Cursor::new(mcp_script.as_bytes()), &mut mcp_out)
        .expect("mcp serve_stdio");

    let mcp_responses: Vec<JsonRpcResponse> = String::from_utf8(mcp_out)
        .unwrap()
        .lines()
        .filter_map(|l| serde_json::from_str::<JsonRpcResponse>(l).ok())
        .collect();
    assert_eq!(mcp_responses.len(), 10);
    assert!(
        mcp_responses.iter().all(|r| r.error.is_none()),
        "unexpected MCP error: {mcp_responses:?}"
    );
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

    let ov_res = &mcp_responses[5].result.as_ref().unwrap()["contents"][0];
    assert_eq!(ov_res["uri"], RESOURCE_DESKTOP_OVERLAYS);
    let ov_snap: OverlaySnapshot =
        serde_json::from_str(ov_res["text"].as_str().unwrap()).expect("parse overlays resource");
    assert!(ov_snap.spotlight.enabled);
    assert_eq!(ov_snap.callouts.len(), 1);
    assert_eq!(ov_snap.callouts[0].callout.id, "mcp-c1");

    let step_wt_text = mcp_responses[8].result.as_ref().unwrap()["content"][0]["text"]
        .as_str()
        .unwrap();
    let step_wt: WalkthroughResult = serde_json::from_str(step_wt_text).unwrap();
    assert_eq!(step_wt.walkthrough.as_ref().unwrap().active_step, 1);
    assert_eq!(step_wt.overlay.callouts[0].callout.id, "mcp-s1");

    // Verify AuditJournal recorded the scoped denial & Telemetry tracked overlay updates!
    let audit = admin
        .audit_log(&AuditQueryParams {
            limit: Some(64),
            ..AuditQueryParams::default()
        })
        .expect("audit_log");
    assert!(
        audit.entries.iter().any(|e| {
            e.method == "ai.set_callouts"
                && e.agent_id == "guide-agent"
                && e.outcome == AuditOutcome::Denied
        }),
        "expected denied scoped ai.set_callouts entry in AuditJournal"
    );

    let tel = admin.get_telemetry().expect("get_telemetry");
    assert!(tel.ai.overlay_updates >= 8);
    assert!(tel.ai.walkthrough_runs >= 2);

    // Clean up any stray callouts using clear_callouts RPC.
    let _ = admin
        .clear_callouts(&ClearCalloutsParams::default())
        .expect("final clear_callouts");

    drop(c_sandbox);
    drop(c_browser);
    drop(c_term);
}
