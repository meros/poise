//! Tier 3 E2E tests for v0.4 M1-M2: scoped virtual input without stealing human focus,
//! declarative AI workflows, desktop context profiles, and Liquid Glass Agent HUD.

use std::time::Duration;

use poise_harness::{
    HeadlessCompositor, RecordedKeyboardEvent, RecordedPointerEvent, WaylandTestClient,
};
use poise_render::RgbaFrame;

#[test]
fn tier3_v04_m1_scoped_virtual_input_without_stealing_human_focus() {
    use std::io::Cursor;

    use poise_ai::{
        AgentCapabilities, AiClientError, AuditOutcome, AuditQueryParams, BTN_LEFT,
        ERR_PERMISSION_DENIED, EventTopic, JsonRpcResponse, KeyAction, McpServer, PointerAction,
        SocketMcpBridge, VirtualPointerButton, XKB_MOD_CTRL, XKB_MOD_SHIFT,
        encode_text_to_keystrokes,
    };

    let comp = HeadlessCompositor::start(1280, 720);

    // 1. Boot Human client focused on Workspace 1, and Agent client routed to offscreen
    //    sandboxed WorkspaceKind::Agent ("agent:runner").
    let mut human_client = WaylandTestClient::connect(&comp.wayland_socket);
    assert!(
        human_client.state.pointer.is_some(),
        "human wl_pointer bound"
    );
    assert!(
        human_client.state.keyboard.is_some(),
        "human wl_keyboard bound"
    );
    human_client.open_toplevel("human-editor", "human.nvim");
    assert_eq!(human_client.wait_for_size((1280, 720)), (1280, 720));

    let mut admin = comp.ai();
    let snap0 = admin.get_desktop().expect("initial snapshot");
    let human_win = snap0
        .windows
        .iter()
        .find(|w| w.app_id == "human.nvim")
        .expect("human window")
        .id;

    let ws_runner = admin
        .create_agent_workspace("agent:runner", "runner", 1024.0, 768.0)
        .expect("create agent:runner");
    assert_eq!(ws_runner.kind, "agent");

    let mut agent_client = WaylandTestClient::connect(&comp.wayland_socket);
    assert!(
        agent_client.state.pointer.is_some(),
        "agent wl_pointer bound"
    );
    assert!(
        agent_client.state.keyboard.is_some(),
        "agent wl_keyboard bound"
    );
    agent_client.open_toplevel("agent-browser", "agent.browser");

    let snap1 = admin.get_desktop().expect("snapshot with both clients");
    let agent_win = snap1
        .windows
        .iter()
        .find(|w| w.app_id == "agent.browser")
        .expect("agent window")
        .id;

    admin
        .move_window_to_workspace(agent_win, "agent:runner")
        .expect("move agent window to offscreen agent:runner");
    admin
        .focus_window(human_win)
        .expect("restore human focus on workspace 1");

    // Flush initial Wayland focus/configure events and clear both clients' input logs.
    human_client.pump(Duration::from_millis(40));
    agent_client.pump(Duration::from_millis(40));
    human_client.clear_input_events();
    agent_client.clear_input_events();

    let pre_snap = admin.get_desktop().expect("pre-injection snapshot");
    assert_eq!(pre_snap.active_workspace.as_deref(), Some("1"));
    assert_eq!(pre_snap.focused_window, Some(human_win));

    // Subscribe a watcher connection to `input` events to verify `input.injected` broadcasts.
    let mut watcher = comp.ai();
    let sub = watcher
        .subscribe(&["input"])
        .expect("subscribe input topic");
    assert_eq!(sub.topics, vec![EventTopic::Input]);

    // 2. Mint scoped token with `inject_input: true` restricted to `agent:runner`,
    //    and a second default scoped token with `inject_input: false`.
    let tok_runner = admin
        .mint_token(
            "runner",
            Some(AgentCapabilities::scoped_default().with_inject_input(true)),
            Some(vec!["agent:runner".to_string()]),
            Some(60_000),
        )
        .expect("mint runner token with inject_input");
    assert!(tok_runner.capabilities.inject_input);

    let tok_no_input = admin
        .mint_token(
            "observer",
            None,
            Some(vec!["agent:runner".to_string()]),
            Some(60_000),
        )
        .expect("mint observer token with default inject_input=false");
    assert!(!tok_no_input.capabilities.inject_input);

    let mut runner_ai = comp.ai();
    let auth_runner = runner_ai
        .authenticate(&tok_runner.token)
        .expect("authenticate runner");
    assert!(auth_runner.capabilities.inject_input);

    let mut observer_ai = comp.ai();
    let auth_observer = observer_ai
        .authenticate(&tok_no_input.token)
        .expect("authenticate observer");
    assert!(!auth_observer.capabilities.inject_input);

    // 3. Inject click, scroll, send_key, and type_text into offscreen Agent client!
    let click_res = runner_ai
        .click_window(
            agent_win,
            123.5,
            88.25,
            VirtualPointerButton::Left,
            PointerAction::Click,
        )
        .expect("click offscreen agent window");
    assert_eq!(click_res.window_id, agent_win);
    assert_eq!(click_res.workspace.as_deref(), Some("agent:runner"));
    assert!(!click_res.focus_stolen);
    assert_eq!(click_res.target_resources, 1);

    let scroll_res = runner_ai
        .scroll_window(agent_win, 123.5, 88.25, 0.0, -24.0)
        .expect("scroll offscreen agent window");
    assert_eq!(scroll_res.window_id, agent_win);
    assert!(!scroll_res.focus_stolen);

    let key_res = runner_ai
        .send_key(agent_win, "Return", &["ctrl"], KeyAction::Tap)
        .expect("send Ctrl+Return to offscreen agent window");
    assert_eq!(key_res.window_id, agent_win);
    assert!(!key_res.focus_stolen);

    let type_res = runner_ai
        .type_text(agent_win, "Poise!")
        .expect("type text into offscreen agent window");
    assert_eq!(type_res.window_id, agent_win);
    assert!(!type_res.focus_stolen);

    // Pump both real Wayland clients and inspect exact delivered wire events.
    agent_client.pump(Duration::from_millis(60));
    human_client.pump(Duration::from_millis(60));

    // Verify Agent client received exact surface-local coordinates, button press/release,
    // scroll axis, and frame/leave framing.
    assert!(
        agent_client
            .state
            .pointer_events
            .contains(&RecordedPointerEvent::Enter { x: 123.5, y: 88.25 }),
        "missing pointer enter at (123.5, 88.25): {:?}",
        agent_client.state.pointer_events
    );
    assert!(
        agent_client
            .state
            .pointer_events
            .contains(&RecordedPointerEvent::Motion { x: 123.5, y: 88.25 }),
        "missing pointer motion: {:?}",
        agent_client.state.pointer_events
    );
    assert!(
        agent_client
            .state
            .pointer_events
            .contains(&RecordedPointerEvent::Button {
                button: BTN_LEFT,
                pressed: true,
            }),
        "missing BTN_LEFT press: {:?}",
        agent_client.state.pointer_events
    );
    assert!(
        agent_client
            .state
            .pointer_events
            .contains(&RecordedPointerEvent::Button {
                button: BTN_LEFT,
                pressed: false,
            }),
        "missing BTN_LEFT release: {:?}",
        agent_client.state.pointer_events
    );
    assert!(
        agent_client
            .state
            .pointer_events
            .contains(&RecordedPointerEvent::Axis {
                horizontal: false,
                value: -24.0,
            }),
        "missing vertical scroll axis -24.0: {:?}",
        agent_client.state.pointer_events
    );
    assert!(
        agent_client
            .state
            .pointer_events
            .contains(&RecordedPointerEvent::Frame),
        "missing wl_pointer.frame"
    );
    assert!(
        agent_client
            .state
            .pointer_events
            .contains(&RecordedPointerEvent::Leave),
        "missing wl_pointer.leave"
    );

    // Verify Agent client received exact keyboard keycodes & modifiers for Ctrl+Return and "Poise!".
    assert!(
        agent_client
            .state
            .keyboard_events
            .iter()
            .any(|e| matches!(e, RecordedKeyboardEvent::Modifiers { depressed, .. } if *depressed == XKB_MOD_CTRL)),
        "missing Ctrl modifier event: {:?}",
        agent_client.state.keyboard_events
    );
    assert!(
        agent_client
            .state
            .keyboard_events
            .iter()
            .any(|e| matches!(e, RecordedKeyboardEvent::Modifiers { depressed, .. } if *depressed == XKB_MOD_SHIFT)),
        "missing Shift modifier event for uppercase/bang: {:?}",
        agent_client.state.keyboard_events
    );
    let received_pressed_keys: Vec<u32> = agent_client
        .state
        .keyboard_events
        .iter()
        .filter_map(|e| match e {
            RecordedKeyboardEvent::Key { key, pressed: true } => Some(*key),
            _ => None,
        })
        .collect();
    let mut expected_pressed_keys = vec![28u32]; // Return
    expected_pressed_keys.extend(
        encode_text_to_keystrokes("Poise!")
            .unwrap()
            .into_iter()
            .map(|s| s.evdev_code),
    );
    assert_eq!(received_pressed_keys, expected_pressed_keys);

    let received_released_keys: Vec<u32> = agent_client
        .state
        .keyboard_events
        .iter()
        .filter_map(|e| match e {
            RecordedKeyboardEvent::Key {
                key,
                pressed: false,
            } => Some(*key),
            _ => None,
        })
        .collect();
    assert_eq!(received_released_keys, expected_pressed_keys);

    // Verify watcher received 4 structured `input.injected` AiEvents!
    let mut injected_events = Vec::new();
    for _ in 0..4 {
        let ev = watcher.next_event().expect("input.injected notification");
        assert_eq!(ev.topic, EventTopic::Input);
        assert_eq!(ev.kind, "input.injected");
        assert_eq!(ev.window_id, Some(agent_win));
        assert_eq!(ev.workspace.as_deref(), Some("agent:runner"));
        injected_events.push(ev);
    }
    assert_eq!(injected_events.len(), 4);

    // 4. Assert Human client on Workspace 1 received ZERO synthetic pointer/keyboard events
    //    and Workspace 1 + Human focus remain 100% unchanged!
    assert!(
        human_client.state.pointer_events.is_empty(),
        "human client must receive ZERO synthetic pointer events, got: {:?}",
        human_client.state.pointer_events
    );
    assert!(
        human_client.state.keyboard_events.is_empty(),
        "human client must receive ZERO synthetic keyboard events, got: {:?}",
        human_client.state.keyboard_events
    );
    let post_snap = admin.get_desktop().expect("post-injection snapshot");
    assert_eq!(post_snap.active_workspace.as_deref(), Some("1"));
    assert_eq!(post_snap.focused_window, Some(human_win));

    // 5. Assert both (a) calling ai.click_window with inject_input: false and
    //    (b) calling ai.click_window targeting the Human window on Workspace 1 are DENIED
    //    and recorded as `Denied` in `ai.audit_log`!
    match observer_ai.click_window(
        agent_win,
        10.0,
        10.0,
        VirtualPointerButton::Left,
        PointerAction::Click,
    ) {
        Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
        other => panic!("expected inject_input=false click to be denied, got {other:?}"),
    }
    match runner_ai.click_window(
        human_win,
        10.0,
        10.0,
        VirtualPointerButton::Left,
        PointerAction::Click,
    ) {
        Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
        other => {
            panic!("expected cross-workspace click on human window to be denied, got {other:?}")
        }
    }

    let denied_audit = admin
        .audit_log(&AuditQueryParams {
            outcome: Some(AuditOutcome::Denied),
            ..AuditQueryParams::default()
        })
        .expect("query denied audit log");
    assert!(
        denied_audit.entries.iter().any(|e| {
            e.agent_id == "observer"
                && e.method == "ai.click_window"
                && e.workspace.as_deref() == Some("agent:runner")
                && e.windows == vec![agent_win]
        }),
        "missing observer inject_input=false denial in audit log: {:?}",
        denied_audit.entries
    );
    assert!(
        denied_audit.entries.iter().any(|e| {
            e.agent_id == "runner"
                && e.method == "ai.click_window"
                && e.workspace.as_deref() == Some("1")
                && e.windows == vec![human_win]
        }),
        "missing runner cross-workspace denial in audit log: {:?}",
        denied_audit.entries
    );

    let allowed_audit = admin
        .audit_log(&AuditQueryParams {
            agent_id: Some("runner".to_string()),
            outcome: Some(AuditOutcome::Allowed),
            ..AuditQueryParams::default()
        })
        .expect("query runner allowed audit log");
    for method in [
        "ai.click_window",
        "ai.scroll_window",
        "ai.send_key",
        "ai.type_text",
    ] {
        assert!(
            allowed_audit.entries.iter().any(|e| {
                e.method == method
                    && e.workspace.as_deref() == Some("agent:runner")
                    && e.windows == vec![agent_win]
            }),
            "missing allowed audit entry for {method}: {:?}",
            allowed_audit.entries
        );
    }

    // 6. Verify `poise_click_window` and `poise_type_text` through `poise_ai::mcp` end-to-end!
    agent_client.clear_input_events();
    human_client.clear_input_events();

    let bridge = SocketMcpBridge::connect(&comp.ai_socket).expect("connect MCP bridge");
    let mut mcp = McpServer::new(bridge);
    let mcp_script = format!(
        concat!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2024-11-05"}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{{}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"poise_click_window","arguments":{{"window_id":{agent_win},"x":55.0,"y":77.0,"button":"right","action":"click"}}}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"poise_type_text","arguments":{{"window_id":{agent_win},"text":"ok"}}}}}}"#,
            "\n",
        ),
        agent_win = agent_win,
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
    assert_eq!(
        mcp_responses[1].result.as_ref().unwrap()["tools"]
            .as_array()
            .unwrap()
            .len(),
        poise_ai::mcp_tool_definitions().len()
    );
    assert_eq!(mcp_responses[2].result.as_ref().unwrap()["isError"], false);
    assert_eq!(mcp_responses[3].result.as_ref().unwrap()["isError"], false);

    agent_client.pump(Duration::from_millis(60));
    human_client.pump(Duration::from_millis(60));

    assert!(
        agent_client
            .state
            .pointer_events
            .contains(&RecordedPointerEvent::Motion { x: 55.0, y: 77.0 }),
        "missing MCP poise_click_window motion: {:?}",
        agent_client.state.pointer_events
    );
    let mcp_pressed_keys: Vec<u32> = agent_client
        .state
        .keyboard_events
        .iter()
        .filter_map(|e| match e {
            RecordedKeyboardEvent::Key { key, pressed: true } => Some(*key),
            _ => None,
        })
        .collect();
    assert_eq!(mcp_pressed_keys, vec![24, 37]); // 'o' = 24, 'k' = 37
    assert!(human_client.state.pointer_events.is_empty());
    assert!(human_client.state.keyboard_events.is_empty());

    let final_snap = admin.get_desktop().expect("final snapshot");
    assert_eq!(final_snap.active_workspace.as_deref(), Some("1"));
    assert_eq!(final_snap.focused_window, Some(human_win));
}

#[test]
fn tier3_v04_m2_workflows_profiles_and_agent_hud() {
    use std::io::Cursor;

    use poise_ai::{
        AgentCapabilities, AgentHudResult, AiClientError, AuditOutcome, AuditQueryParams,
        ERR_PERMISSION_DENIED, JsonRpcResponse, McpServer, PaneConstraint, PaneRole, PointerAction,
        ProfileApplyResult, ProfileListResult, RESOURCE_DESKTOP_PROFILES, SocketMcpBridge,
        VirtualPointerButton, WindowId, WorkflowPlan, WorkflowRunReport, WorkflowStep,
        WorkflowStepStatus, base64,
    };

    let comp = HeadlessCompositor::start(1280, 720);

    let solid_buf = |w: u32, h: u32, rgba: [u8; 4]| -> Vec<u8> {
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..(w * h) {
            out.extend_from_slice(&rgba);
        }
        out
    };

    // 1. Boot real Wayland clients: human editor + human terminal + agent browser with SHM buffers.
    let human_color = [40u8, 88, 192, 255];
    let agent_color = [32u8, 206, 174, 255];

    let mut human_ed = WaylandTestClient::connect(&comp.wayland_socket);
    human_ed.open_toplevel("lib.rs - Helix", "helix");
    human_ed.commit_rgba_shm_buffer(120, 80, &solid_buf(120, 80, human_color));

    let mut human_term = WaylandTestClient::connect(&comp.wayland_socket);
    human_term.open_toplevel("shell", "foot");
    human_term.commit_rgba_shm_buffer(120, 80, &solid_buf(120, 80, human_color));

    let mut agent_client = WaylandTestClient::connect(&comp.wayland_socket);
    agent_client.open_toplevel("agent-e2e-app", "agent.app");
    agent_client.commit_rgba_shm_buffer(100, 60, &solid_buf(100, 60, agent_color));
    // Each window answers the configure the next one's arrival sent it: the layout applies then
    // (the settle rule, step 7c).
    for c in [&mut human_ed, &mut human_term, &mut agent_client] {
        c.pump(Duration::from_millis(20));
    }

    let mut admin = comp.ai();
    let snap0 = admin.get_desktop().expect("initial snapshot");
    let find_win = |app: &str| -> u64 {
        snap0
            .windows
            .iter()
            .find(|w| w.app_id == app)
            .unwrap_or_else(|| panic!("missing window {app}"))
            .id
    };
    let human_ed_id = find_win("helix");
    let human_term_id = find_win("foot");
    let agent_win_id = find_win("agent.app");

    admin.focus_window(human_ed_id).expect("focus human editor");
    human_ed.pump(Duration::from_millis(40));
    agent_client.pump(Duration::from_millis(40));
    human_ed.clear_input_events();
    agent_client.clear_input_events();

    // 2. Multi-step `ai.run_workflow`:
    //    create agent workspace -> assign window -> solve layout -> annotate -> click & type -> capture PNG!
    let happy_plan = WorkflowPlan {
        name: Some("v04-m2-e2e-workflow".to_string()),
        atomic: true,
        rollback_on_error: true,
        steps: vec![
            WorkflowStep::CreateAgentWorkspace {
                name: "agent:workflow".to_string(),
                owner: Some("claude".to_string()),
                width: Some(1024.0),
                height: Some(720.0),
            },
            WorkflowStep::AssignWindow {
                window_id: agent_win_id,
                workspace: "agent:workflow".to_string(),
            },
            WorkflowStep::SolveLayout {
                workspace: Some("agent:workflow".to_string()),
                constraints: vec![PaneConstraint::new(
                    WindowId(agent_win_id),
                    PaneRole::Primary,
                )],
                gap: Some(6.0),
                label: Some("wf-solve".to_string()),
            },
            WorkflowStep::AnnotateWindow {
                window_id: agent_win_id,
                badge: Some("WF".to_string()),
                status: Some("working".to_string()),
                owner: Some("claude".to_string()),
                tags: None,
                clear: false,
            },
            WorkflowStep::ClickWindow {
                window_id: agent_win_id,
                x: 42.0,
                y: 28.0,
                button: VirtualPointerButton::Left,
                action: PointerAction::Click,
            },
            WorkflowStep::TypeText {
                window_id: agent_win_id,
                text: "go!".to_string(),
            },
            WorkflowStep::CaptureWindow {
                window_id: agent_win_id,
                max_width: None,
                include_png: true,
            },
        ],
    };

    let report = admin
        .run_workflow(&happy_plan)
        .expect("atomic multi-step workflow");
    assert!(report.succeeded, "workflow failed: {report:?}");
    assert!(!report.rolled_back);
    assert!(report.preflight_passed);
    assert_eq!(report.total_steps, 7);
    assert_eq!(report.completed_steps, 7);
    assert!(
        report
            .steps
            .iter()
            .all(|s| s.status == WorkflowStepStatus::Ok)
    );
    assert_eq!(report.captures.len(), 1);
    let cap_b64 = report.captures[0]
        .png_base64
        .as_deref()
        .expect("capture png_base64");
    let frame = RgbaFrame::decode_png(&base64::decode(cap_b64).unwrap()).expect("decode png");
    assert_eq!(frame.pixel(50, 30), agent_color);

    // Verify real Wayland input reached offscreen agent client without stealing human focus!
    agent_client.pump(Duration::from_millis(60));
    human_ed.pump(Duration::from_millis(60));
    assert!(
        agent_client
            .state
            .pointer_events
            .contains(&RecordedPointerEvent::Motion { x: 42.0, y: 28.0 })
    );
    assert!(!agent_client.state.keyboard_events.is_empty());
    assert!(human_ed.state.pointer_events.is_empty());
    assert!(human_ed.state.keyboard_events.is_empty());
    let post_wf = admin.get_desktop().expect("snapshot after workflow");
    assert_eq!(post_wf.active_workspace.as_deref(), Some("1"));
    assert_eq!(post_wf.focused_window, Some(human_ed_id));

    // 3. Unauthorized workflow (scoped token WITHOUT inject_input) MUST fail up-front in
    //    pre-flight with ZERO side effects and log AuditOutcome::Denied in AuditJournal!
    let tok_limited = admin
        .mint_token(
            "restricted-wf",
            Some(AgentCapabilities::scoped_default()),
            Some(vec![
                "agent:workflow".into(),
                "agent:should-not-exist".into(),
            ]),
            Some(60_000),
        )
        .expect("mint limited token");
    let mut limited_ai = comp.ai();
    limited_ai
        .authenticate(&tok_limited.token)
        .expect("auth limited");

    let denied_plan = WorkflowPlan {
        name: Some("denied-preflight".to_string()),
        atomic: true,
        rollback_on_error: true,
        steps: vec![
            WorkflowStep::CreateAgentWorkspace {
                name: "agent:should-not-exist".to_string(),
                owner: Some("restricted-wf".to_string()),
                width: Some(800.0),
                height: Some(600.0),
            },
            WorkflowStep::ClickWindow {
                window_id: agent_win_id,
                x: 10.0,
                y: 10.0,
                button: VirtualPointerButton::Left,
                action: PointerAction::Click,
            },
        ],
    };
    match limited_ai.run_workflow(&denied_plan) {
        Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
        other => panic!("expected ERR_PERMISSION_DENIED from preflight, got {other:?}"),
    }
    let after_denied = admin.get_desktop().expect("snapshot after denied workflow");
    assert!(
        !after_denied
            .workspaces
            .iter()
            .any(|w| w.name == "agent:should-not-exist"),
        "atomic preflight rejection must create ZERO workspaces"
    );
    let denied_log = admin
        .audit_log(&AuditQueryParams {
            agent_id: Some("restricted-wf".to_string()),
            outcome: Some(AuditOutcome::Denied),
            ..AuditQueryParams::default()
        })
        .expect("audit log denied");
    assert!(
        denied_log
            .entries
            .iter()
            .any(|e| e.method == "ai.run_workflow"),
        "missing denied ai.run_workflow in audit log: {:?}",
        denied_log.entries
    );

    // 4. Named Desktop Context Profiles: list built-ins, save custom, preview, apply, undo, delete!
    let profiles0 = admin.list_profiles().expect("list built-in profiles");
    assert_eq!(profiles0.count, 3);
    for builtin in ["deep-code", "pr-review", "ai-swarm-watch"] {
        assert!(profiles0.profiles.iter().any(|p| p.name == builtin));
    }

    let _ = admin
        .run_commands(
            "gaps inner all set 14; gaps outer all set 16",
            Some("set-gaps"),
            false,
        )
        .expect("set custom gaps");
    let saved = admin
        .save_profile("my-dev-ctx", Some("Saved E2E profile"), Some("1"))
        .expect("save profile");
    assert_eq!(saved.profile.name, "my-dev-ctx");
    assert_eq!(saved.profile.inner_gap, Some(14.0));

    // Perturb gaps, then preview built-in `deep-code` (non-destructive Ghost Layout Preview Mode).
    let _ = admin
        .run_commands(
            "gaps inner all set 2; gaps outer all set 2",
            Some("perturb-gaps"),
            false,
        )
        .expect("perturb gaps");
    let preview = admin
        .apply_profile("deep-code", Some("1"), false, true)
        .expect("preview deep-code profile");
    assert!(preview.preview);
    assert_eq!(preview.composition_mode.as_deref(), Some("layout_preview"));
    let snap_preview = admin.get_desktop().expect("snap during profile preview");
    assert_eq!(snap_preview.composition_mode, "layout_preview");
    assert!((snap_preview.inner_gap - 2.0).abs() < 0.01);

    let cancel = admin.cancel_preview().expect("cancel profile preview");
    assert!(cancel.cancelled);

    // Apply saved custom profile atomically -> restores inner_gap=14, then undo reverts to 2!
    let applied = admin
        .apply_profile("my-dev-ctx", Some("1"), false, false)
        .expect("apply saved profile");
    assert!(applied.checkpoint_id.is_some());
    assert!(applied.matched_windows.contains(&human_ed_id));
    assert!(applied.matched_windows.contains(&human_term_id));
    let snap_applied = admin.get_desktop().expect("snap after profile apply");
    assert!((snap_applied.inner_gap - 14.0).abs() < 0.01);

    let undone = admin.undo().expect("undo profile apply");
    assert!(undone.applied);
    let snap_undone = admin.get_desktop().expect("snap after undo");
    assert!((snap_undone.inner_gap - 2.0).abs() < 0.01);

    // 5. Native Liquid Glass Agent Command Deck HUD (`ai.toggle_agent_hud`):
    //    non-destructive activation reporting live agent workspace cards!
    let hud_on = admin
        .toggle_agent_hud(Some(true))
        .expect("enable agent hud");
    assert!(hud_on.active);
    assert_eq!(hud_on.composition_mode, "agent_hud");
    assert!(
        hud_on.cards.iter().any(|c| c.workspace == "agent:workflow"
            && c.kind == "agent_workspace"
            && c.status == "working"
            && c.window_ids.contains(&agent_win_id)),
        "expected agent:workflow card in HUD: {:?}",
        hud_on.cards
    );
    let snap_hud = admin.get_desktop().expect("snap with agent hud");
    assert_eq!(snap_hud.composition_mode, "agent_hud");
    assert_eq!(snap_hud.active_workspace.as_deref(), Some("1"));
    assert_eq!(snap_hud.focused_window, Some(human_ed_id));

    let hud_off = admin
        .toggle_agent_hud(Some(false))
        .expect("disable agent hud");
    assert!(!hud_off.active);
    assert_eq!(hud_off.composition_mode, "normal");

    // 6. End-to-end MCP verification of new v0.4 M2 tools & `poise://desktop/profiles` resource!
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
            r#"{{"jsonrpc":"2.0","id":4,"method":"resources/read","params":{{"uri":"{profiles_uri}"}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"poise_list_profiles","arguments":{{}}}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"poise_apply_profile","arguments":{{"name":"ai-swarm-watch","workspace":"1"}}}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"poise_toggle_agent_hud","arguments":{{"enabled":true}}}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"poise_run_workflow","arguments":{{"name":"mcp-wf","steps":[{{"type":"annotate_window","window_id":{agent_win},"status":"done","badge":"DONE"}}]}} }}}}"#,
            "\n",
        ),
        profiles_uri = RESOURCE_DESKTOP_PROFILES,
        agent_win = agent_win_id,
    );
    let mut mcp_out = Vec::new();
    mcp.serve_stdio(Cursor::new(mcp_script.as_bytes()), &mut mcp_out)
        .expect("mcp serve_stdio");

    let mcp_responses: Vec<JsonRpcResponse> = String::from_utf8(mcp_out)
        .unwrap()
        .lines()
        .filter_map(|l| serde_json::from_str::<JsonRpcResponse>(l).ok())
        .collect();
    assert_eq!(mcp_responses.len(), 8);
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
        10
    );

    let prof_res = &mcp_responses[3].result.as_ref().unwrap()["contents"][0];
    assert_eq!(prof_res["uri"], RESOURCE_DESKTOP_PROFILES);
    let prof_list: ProfileListResult =
        serde_json::from_str(prof_res["text"].as_str().unwrap()).unwrap();
    assert!(prof_list.count >= 4);

    let apply_text = mcp_responses[5].result.as_ref().unwrap()["content"][0]["text"]
        .as_str()
        .unwrap();
    let apply_res: ProfileApplyResult = serde_json::from_str(apply_text).unwrap();
    assert_eq!(apply_res.profile, "ai-swarm-watch");
    assert_eq!(apply_res.peek_workspace.as_deref(), Some("agent:workflow"));

    let hud_text = mcp_responses[6].result.as_ref().unwrap()["content"][0]["text"]
        .as_str()
        .unwrap();
    let hud_res: AgentHudResult = serde_json::from_str(hud_text).unwrap();
    assert!(hud_res.active);
    assert_eq!(hud_res.composition_mode, "agent_hud");

    let wf_text = mcp_responses[7].result.as_ref().unwrap()["content"][0]["text"]
        .as_str()
        .unwrap();
    let wf_res: WorkflowRunReport = serde_json::from_str(wf_text).unwrap();
    assert!(wf_res.succeeded);
    assert_eq!(wf_res.completed_steps, 1);

    // Clean up custom profile via delete_profile.
    let del = admin
        .delete_profile("my-dev-ctx")
        .expect("delete custom profile");
    assert!(del.deleted);
}
