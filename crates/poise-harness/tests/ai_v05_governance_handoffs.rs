//! Tier 3 E2E tests for v0.5 M3-M4: human-in-the-loop approval queue, Human-Priority
//! Focus Guard, least-privilege agent role presets, multi-agent handoffs, and self-discovery.

use std::time::Duration;

use poise_harness::{HeadlessCompositor, RecordedPointerEvent, WaylandTestClient};

#[test]
fn tier3_v05_m3_approval_queue_and_focus_guard() {
    use std::io::Cursor;

    use poise_ai::{
        AgentCapabilities, AiClientError, ApprovalListResult, ApprovalQueuedResult, ApprovalStatus,
        AuditOutcome, AuditQueryParams, BTN_LEFT, Capability, CompileIntentParams,
        ERR_PERMISSION_DENIED, EventTopic, FocusGuardStatus, JsonRpcResponse, McpServer,
        PaneConstraint, PaneRole, RESOURCE_DESKTOP_APPROVALS, SocketMcpBridge, SolveLayoutParams,
        WindowId,
    };
    use serde_json::json;

    let comp = HeadlessCompositor::start(1280, 720);

    // 1. Boot two real Human Wayland clients on Workspace 1 and one Agent Wayland client on
    //    offscreen `WorkspaceKind::Agent` ("agent:runner").
    let mut human_editor = WaylandTestClient::connect(&comp.wayland_socket);
    human_editor.open_toplevel("main.rs - Helix", "human.helix");
    assert_eq!(
        human_editor.wait_for_size((1280, 720), Duration::from_secs(2)),
        (1280, 720)
    );

    let mut human_term = WaylandTestClient::connect(&comp.wayland_socket);
    human_term.open_toplevel("shell", "human.foot");
    human_editor.pump(Duration::from_millis(60));
    human_term.pump(Duration::from_millis(60));

    let mut admin = comp.ai();
    let snap0 = admin.get_desktop().expect("initial desktop snapshot");
    assert!(!snap0.focus_guard.enabled);
    assert_eq!(snap0.pending_approvals, 0);

    let human_editor_win = snap0
        .windows
        .iter()
        .find(|w| w.app_id == "human.helix")
        .expect("human editor window")
        .id;
    let human_term_win = snap0
        .windows
        .iter()
        .find(|w| w.app_id == "human.foot")
        .expect("human terminal window")
        .id;

    admin
        .create_agent_workspace("agent:runner", "runner", 1024.0, 768.0)
        .expect("create agent:runner");

    let mut agent_client = WaylandTestClient::connect(&comp.wayland_socket);
    assert!(
        agent_client.state.pointer.is_some(),
        "agent wl_pointer bound"
    );
    agent_client.open_toplevel("agent-browser", "agent.browser");

    let snap1 = admin.get_desktop().expect("snapshot with agent client");
    let agent_win = snap1
        .windows
        .iter()
        .find(|w| w.app_id == "agent.browser")
        .expect("agent window")
        .id;

    admin
        .move_window_to_workspace(agent_win, "agent:runner")
        .expect("move agent_win to agent:runner");
    admin
        .focus_window(human_editor_win)
        .expect("focus human editor");

    human_editor.pump(Duration::from_millis(50));
    human_term.pump(Duration::from_millis(50));
    agent_client.pump(Duration::from_millis(50));
    human_editor.clear_input_events();
    human_term.clear_input_events();
    agent_client.clear_input_events();

    // Subscribe a watcher connection to `approval` events.
    let mut watcher = comp.ai();
    let sub = watcher
        .subscribe(&["approval"])
        .expect("subscribe approval topic");
    assert_eq!(sub.topics, vec![EventTopic::Approval]);

    // 2. Mint scoped token with `inject_input: true` + `require_approval_for: ["inject_input"]`
    //    restricted to `agent:runner`.
    let tok = admin
        .mint_token(
            "runner",
            Some(
                AgentCapabilities::scoped_default()
                    .with_inject_input(true)
                    .with_require_approval_for(vec![Capability::InjectInput]),
            ),
            Some(vec!["agent:runner".to_string()]),
            Some(60_000),
        )
        .expect("mint approval-gated token");
    assert_eq!(
        tok.capabilities.require_approval_for,
        vec![Capability::InjectInput]
    );

    let mut runner_ai = comp.ai();
    runner_ai
        .authenticate(&tok.token)
        .expect("authenticate runner");

    // 3. Runner calls `ai.click_window` -> queued as `Pending`, lights up `NeedsApproval`,
    //    emits `approval.requested`, and delivers ZERO pointer events while pending!
    let click_val = runner_ai
        .call_raw(
            "ai.click_window",
            json!({
                "window_id": agent_win,
                "x": 144.0,
                "y": 96.0,
                "button": "left",
                "action": "click",
            }),
        )
        .expect("gated click_window returns queued");
    let queued: ApprovalQueuedResult =
        serde_json::from_value(click_val).expect("parse ApprovalQueuedResult");
    assert!(queued.queued);
    assert_eq!(queued.status, "pending");

    let pending_snap = admin.get_desktop().expect("snapshot while pending");
    assert_eq!(pending_snap.pending_approvals, 1);
    let agent_sem = pending_snap
        .windows
        .iter()
        .find(|w| w.id == agent_win)
        .expect("agent semantic window");
    assert_eq!(
        agent_sem.annotations.status.as_deref(),
        Some("needs_approval"),
        "pending approval must activate warm amber NeedsApproval halo"
    );

    let req_ev = watcher.next_event().expect("approval.requested event");
    assert_eq!(req_ev.topic, EventTopic::Approval);
    assert_eq!(req_ev.kind, "approval.requested");
    assert_eq!(req_ev.payload["approval_id"], queued.approval_id);

    // ZERO pointer events delivered to the Wayland client while pending!
    agent_client.pump(Duration::from_millis(60));
    assert!(
        agent_client.state.pointer_events.is_empty(),
        "expected ZERO pointer events while pending, got {:?}",
        agent_client.state.pointer_events
    );

    // Non-admin agent MUST NOT be able to self-approve!
    match runner_ai.approve_request(&queued.approval_id) {
        Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
        other => panic!("expected ERR_PERMISSION_DENIED for self-approval, got {other:?}"),
    }

    // 4. Admin approves via `ai.approve_request` -> delivers EXACT pointer click to Wayland
    //    client, clears `NeedsApproval` tag, emits `approval.resolved`, and never touches human!
    let approved = admin
        .approve_request(&queued.approval_id)
        .expect("approve queued click");
    assert_eq!(approved.status, ApprovalStatus::Approved);
    assert!(approved.execution_result.is_some());

    agent_client.pump(Duration::from_millis(60));
    human_editor.pump(Duration::from_millis(60));
    assert!(
        agent_client
            .state
            .pointer_events
            .contains(&RecordedPointerEvent::Enter { x: 144.0, y: 96.0 }),
        "expected approved pointer enter at (144, 96), got {:?}",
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
        "expected approved BTN_LEFT press"
    );
    assert!(
        agent_client
            .state
            .pointer_events
            .contains(&RecordedPointerEvent::Button {
                button: BTN_LEFT,
                pressed: false,
            }),
        "expected approved BTN_LEFT release"
    );
    assert!(
        human_editor.state.pointer_events.is_empty(),
        "human client must receive zero synthetic pointer events"
    );

    let after_app_snap = admin.get_desktop().expect("snapshot after approval");
    assert_eq!(after_app_snap.pending_approvals, 0);
    assert_eq!(
        after_app_snap
            .windows
            .iter()
            .find(|w| w.id == agent_win)
            .unwrap()
            .annotations
            .status,
        None,
        "temporary NeedsApproval tag must clear after approval"
    );

    let res_ev = watcher.next_event().expect("approval.resolved event");
    assert_eq!(res_ev.topic, EventTopic::Approval);
    assert_eq!(res_ev.kind, "approval.resolved");
    assert_eq!(res_ev.payload["status"], "approved");

    // 5. Queue a second click and reject it via `ai.reject_request` -> ZERO side effects,
    //    tag cleared, `Denied` logged in `AuditJournal`!
    agent_client.clear_input_events();
    let click2_val = runner_ai
        .call_raw(
            "ai.click_window",
            json!({
                "window_id": agent_win,
                "x": 200.0,
                "y": 150.0,
            }),
        )
        .expect("second gated click");
    let queued2: ApprovalQueuedResult = serde_json::from_value(click2_val).unwrap();
    let _ = watcher.next_event().expect("second approval.requested");

    let rejected = admin
        .reject_request(&queued2.approval_id, Some("human declined click"))
        .expect("reject queued click");
    assert_eq!(rejected.status, ApprovalStatus::Rejected);
    assert!(rejected.execution_result.is_none());

    agent_client.pump(Duration::from_millis(60));
    assert!(
        agent_client.state.pointer_events.is_empty(),
        "rejected click must deliver ZERO pointer events"
    );
    let rej_ev = watcher.next_event().expect("rejected approval.resolved");
    assert_eq!(rej_ev.kind, "approval.resolved");
    assert_eq!(rej_ev.payload["status"], "rejected");

    let denied_audit = admin
        .audit_log(&AuditQueryParams {
            outcome: Some(AuditOutcome::Denied),
            ..AuditQueryParams::default()
        })
        .expect("query denied audit log");
    assert!(
        denied_audit
            .entries
            .iter()
            .any(|e| e.agent_id == "runner" && e.method == "ai.click_window"),
        "rejected approval must record Denied in AuditJournal: {:?}",
        denied_audit.entries
    );

    // 6. Human-Priority Focus Guard via natural-language intent `"enable focus guard"`,
    //    real human click cooldown protection, and offscreen agent freedom!
    let enable_fg = admin
        .compile_intent(&CompileIntentParams {
            text: "enable focus guard 5000ms".into(),
            dry_run: false,
            preview: false,
            execute: Some(true),
        })
        .expect("intent enable focus guard");
    assert!(enable_fg.executed);

    let fg_snap = admin.get_desktop().expect("snapshot with focus guard");
    assert!(fg_snap.focus_guard.enabled);
    assert_eq!(fg_snap.focus_guard.cooldown_ms, 5_000);
    let orig_editor_rect = fg_snap
        .windows
        .iter()
        .find(|w| w.id == human_editor_win)
        .unwrap()
        .rect;

    // Trigger real human pointer activity on Workspace 1 (records human input timestamp).
    let _ = comp.run_command("poise_click 100 100");
    let fg_status: FocusGuardStatus = admin.get_focus_guard().expect("get_focus_guard");
    assert!(fg_status.enabled);
    assert!(
        fg_status.in_cooldown,
        "human click should activate Focus Guard cooldown: {fg_status:?}"
    );

    // Attempting to rearrange the human's focused window during cooldown MUST BE BLOCKED!
    let blocked = admin.solve_layout(&SolveLayoutParams {
        workspace: Some("1".into()),
        constraints: vec![
            PaneConstraint {
                weight: 3.0,
                ..PaneConstraint::new(WindowId(human_editor_win), PaneRole::Primary)
            },
            PaneConstraint {
                weight: 1.0,
                ..PaneConstraint::new(WindowId(human_term_win), PaneRole::Secondary)
            },
        ],
        ..SolveLayoutParams::default()
    });
    match blocked {
        Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
        other => panic!("expected Focus Guard to block human rearrangement, got {other:?}"),
    }
    let post_block_snap = admin.get_desktop().expect("snapshot after blocked solve");
    assert_eq!(
        post_block_snap
            .windows
            .iter()
            .find(|w| w.id == human_editor_win)
            .unwrap()
            .rect,
        orig_editor_rect,
        "Focus Guard must keep human editor geometry 100% untouched"
    );

    // Offscreen agent workspace rearrangement is STILL ALLOWED while human types!
    let agent_solve = runner_ai
        .solve_layout(&SolveLayoutParams {
            workspace: Some("agent:runner".into()),
            constraints: vec![PaneConstraint::new(WindowId(agent_win), PaneRole::Primary)],
            ..SolveLayoutParams::default()
        })
        .expect("offscreen agent solve allowed during human cooldown");
    assert_eq!(agent_solve.workspace, "agent:runner");

    // 7. Queue a third click, inspect via MCP `poise://desktop/approvals` + tools, and
    //    resolve via natural-language intent `"approve pending"`!
    agent_client.clear_input_events();
    let click3_val = runner_ai
        .call_raw(
            "ai.click_window",
            json!({
                "window_id": agent_win,
                "x": 75.0,
                "y": 50.0,
            }),
        )
        .expect("third gated click");
    let queued3: ApprovalQueuedResult = serde_json::from_value(click3_val).unwrap();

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
            r#"{{"jsonrpc":"2.0","id":4,"method":"resources/read","params":{{"uri":"{approvals_uri}"}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"poise_list_approvals","arguments":{{"status":"pending"}}}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"poise_set_focus_guard","arguments":{{"enabled":true,"cooldown_ms":3000}}}}}}"#,
            "\n",
        ),
        approvals_uri = RESOURCE_DESKTOP_APPROVALS,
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

    let res_contents = &mcp_responses[3].result.as_ref().unwrap()["contents"][0];
    assert_eq!(res_contents["uri"], RESOURCE_DESKTOP_APPROVALS);
    let res_list: ApprovalListResult = serde_json::from_str(res_contents["text"].as_str().unwrap())
        .expect("parse approvals resource");
    assert_eq!(res_list.pending_count, 1);
    assert!(
        res_list
            .approvals
            .iter()
            .any(|r| r.id == queued3.approval_id)
    );

    // Resolve the pending click via natural-language intent `"approve pending"`!
    let nl_approve = admin
        .compile_intent(&CompileIntentParams {
            text: "approve pending".into(),
            dry_run: false,
            preview: false,
            execute: Some(true),
        })
        .expect("intent approve pending");
    assert!(nl_approve.executed);

    agent_client.pump(Duration::from_millis(60));
    assert!(
        agent_client
            .state
            .pointer_events
            .contains(&RecordedPointerEvent::Enter { x: 75.0, y: 50.0 }),
        "intent 'approve pending' must deliver queued click at (75, 50): {:?}",
        agent_client.state.pointer_events
    );

    // Verify Telemetry exposes focus_guard & approval counters accurately!
    let tel = admin.get_telemetry().expect("get_telemetry");
    assert!(tel.ai.focus_guard.enabled);
    assert_eq!(tel.ai.focus_guard.cooldown_ms, 3_000);
    assert!(tel.ai.focus_guard_blocks >= 1);
    assert_eq!(tel.ai.approvals_approved, 2);
    assert_eq!(tel.ai.approvals_rejected, 1);
    assert_eq!(tel.ai.pending_approvals, 0);

    drop(agent_client);
    drop(human_term);
    drop(human_editor);
}

#[test]
fn tier3_v05_m4_agent_presets_handoff_and_self_discovery() {
    use std::io::Cursor;

    use poise_ai::{
        AI_PROTOCOL_VERSION, AgentRolePreset, AiClientError, ApprovalQueuedResult, ApprovalStatus,
        AuditQueryParams, BTN_LEFT, Capability, CompleteHandoffParams, CreateHandoffParams,
        DescribeCapabilitiesResult, ERR_INVALID_PARAMS, ERR_PERMISSION_DENIED, EventTopic,
        HandoffItem, HandoffListResult, HandoffPacket, HandoffState, JsonRpcResponse,
        ListHandoffsParams, McpServer, RESOURCE_DESKTOP_HANDOFFS, SocketMcpBridge, WindowId,
    };
    use serde_json::json;

    let comp = HeadlessCompositor::start(1280, 720);

    // 1. Boot real Human Wayland client on Workspace 1 + two offscreen Agent Wayland clients
    //    on `agent:shared` and `agent:isolated`.
    let mut human_client = WaylandTestClient::connect(&comp.wayland_socket);
    human_client.open_toplevel("notes.md - Helix", "human.helix");
    assert_eq!(
        human_client.wait_for_size((1280, 720), Duration::from_secs(2)),
        (1280, 720)
    );

    let mut admin = comp.ai();
    admin
        .create_agent_workspace("agent:shared", "agent-alpha", 1024.0, 768.0)
        .expect("create agent:shared");
    admin
        .create_agent_workspace("agent:isolated", "agent-gamma", 1024.0, 768.0)
        .expect("create agent:isolated");

    let mut shared_client = WaylandTestClient::connect(&comp.wayland_socket);
    shared_client.open_toplevel("ci-runner", "agent.terminal");
    let mut isolated_client = WaylandTestClient::connect(&comp.wayland_socket);
    isolated_client.open_toplevel("secret-vault", "agent.vault");

    human_client.pump(Duration::from_millis(60));
    shared_client.pump(Duration::from_millis(60));
    isolated_client.pump(Duration::from_millis(60));

    let snap0 = admin.get_desktop().expect("initial snapshot");
    let human_win = snap0
        .windows
        .iter()
        .find(|w| w.app_id == "human.helix")
        .expect("human window")
        .id;
    let shared_win = snap0
        .windows
        .iter()
        .find(|w| w.app_id == "agent.terminal")
        .expect("shared agent window")
        .id;
    let isolated_win = snap0
        .windows
        .iter()
        .find(|w| w.app_id == "agent.vault")
        .expect("isolated agent window")
        .id;

    admin
        .move_window_to_workspace(shared_win, "agent:shared")
        .expect("move shared_win");
    admin
        .move_window_to_workspace(isolated_win, "agent:isolated")
        .expect("move isolated_win");
    admin.focus_window(human_win).expect("focus human_win");

    human_client.pump(Duration::from_millis(40));
    shared_client.pump(Duration::from_millis(40));
    isolated_client.pump(Duration::from_millis(40));
    human_client.clear_input_events();
    shared_client.clear_input_events();
    isolated_client.clear_input_events();

    // 2. Mint audited role preset tokens & verify exact capability, workspace-sandbox, and
    //    approval-queue boundaries!

    // 2a. Observer: read + capture only; cannot arrange, inject input, or create handoffs.
    let obs_tok = admin
        .mint_token_with_preset("observer-1", AgentRolePreset::Observer, None, None, None)
        .expect("mint observer preset");
    assert_eq!(obs_tok.preset, Some(AgentRolePreset::Observer));
    assert!(obs_tok.capabilities.read_tree && obs_tok.capabilities.capture_window);
    assert!(!obs_tok.capabilities.arrange_windows);
    assert!(!obs_tok.capabilities.annotate);
    assert!(!obs_tok.capabilities.inject_input);

    let mut observer = comp.ai();
    observer
        .authenticate(&obs_tok.token)
        .expect("auth observer");
    assert!(observer.get_desktop().is_ok());
    assert!(
        observer
            .list_handoffs(&ListHandoffsParams::default())
            .is_ok()
    );
    match observer.run_commands("split v", None, false) {
        Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
        other => panic!("observer must not arrange windows, got {other:?}"),
    }
    match observer.create_handoff(&CreateHandoffParams {
        to_agent: None,
        workspace: "agent:shared".into(),
        windows: vec![WindowId(shared_win)],
        summary: "unauthorized handoff".into(),
        checklist: vec![],
    }) {
        Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
        other => panic!("observer must not create handoffs, got {other:?}"),
    }

    // 2b. SandboxedRunner: MUST require explicit allowed_workspaces!
    match admin.mint_token_with_preset(
        "bad-runner",
        AgentRolePreset::SandboxedRunner,
        None,
        None,
        None,
    ) {
        Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_INVALID_PARAMS),
        other => panic!("SandboxedRunner without workspaces must fail, got {other:?}"),
    }
    let runner_tok = admin
        .mint_token_with_preset(
            "agent-alpha",
            AgentRolePreset::SandboxedRunner,
            None,
            Some(vec!["agent:shared".into()]),
            None,
        )
        .expect("mint sandboxed_runner");
    assert_eq!(runner_tok.preset, Some(AgentRolePreset::SandboxedRunner));
    assert!(runner_tok.capabilities.inject_input);
    assert_eq!(
        runner_tok.capabilities.allowed_workspaces.as_deref(),
        Some(&["agent:shared".to_string()][..])
    );

    let mut alpha = comp.ai();
    alpha.authenticate(&runner_tok.token).expect("auth alpha");

    // Alpha CAN click inside `agent:shared` (delivers real Wayland pointer events!).
    let _ = alpha
        .call_raw(
            "ai.click_window",
            json!({
                "window_id": shared_win,
                "x": 64.0,
                "y": 48.0,
                "button": "left",
                "action": "click",
            }),
        )
        .expect("sandboxed runner click inside allowed workspace");
    shared_client.pump(Duration::from_millis(60));
    assert!(
        shared_client
            .state
            .pointer_events
            .contains(&RecordedPointerEvent::Button {
                button: BTN_LEFT,
                pressed: true,
            }),
        "expected BTN_LEFT press on shared_client"
    );
    assert!(human_client.state.pointer_events.is_empty());

    // Alpha CANNOT click or handoff on human workspace `1` or `agent:isolated`.
    match alpha.call_raw(
        "ai.click_window",
        json!({ "window_id": human_win, "x": 10.0, "y": 10.0 }),
    ) {
        Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
        other => panic!("sandboxed runner must not click human window, got {other:?}"),
    }
    match alpha.create_handoff(&CreateHandoffParams {
        to_agent: None,
        workspace: "agent:isolated".into(),
        windows: vec![WindowId(isolated_win)],
        summary: "escape attempt".into(),
        checklist: vec![],
    }) {
        Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
        other => panic!("sandboxed runner must not handoff isolated ws, got {other:?}"),
    }

    // 2c. SupervisedOperator: `inject_input` and `arrange_windows` pause in ApprovalQueue!
    let sup_tok = admin
        .mint_token_with_preset(
            "supervisor-bot",
            AgentRolePreset::SupervisedOperator,
            None,
            None,
            None,
        )
        .expect("mint supervised_operator");
    assert_eq!(sup_tok.preset, Some(AgentRolePreset::SupervisedOperator));
    assert!(
        sup_tok
            .capabilities
            .requires_approval(Capability::InjectInput)
    );
    assert!(
        sup_tok
            .capabilities
            .requires_approval(Capability::ArrangeWindows)
    );

    let mut supervised = comp.ai();
    supervised
        .authenticate(&sup_tok.token)
        .expect("auth supervised");

    shared_client.clear_input_events();
    let queued_click_val = supervised
        .call_raw(
            "ai.click_window",
            json!({
                "window_id": shared_win,
                "x": 90.0,
                "y": 70.0,
            }),
        )
        .expect("supervised click returns queued");
    let queued_click: ApprovalQueuedResult =
        serde_json::from_value(queued_click_val).expect("parse queued click");
    assert!(queued_click.queued);
    assert_eq!(queued_click.status, "pending");

    shared_client.pump(Duration::from_millis(40));
    assert!(
        shared_client.state.pointer_events.is_empty(),
        "supervised operator click must wait for approval"
    );
    let approved = admin
        .approve_request(&queued_click.approval_id)
        .expect("admin approves supervised click");
    assert_eq!(approved.status, ApprovalStatus::Approved);
    shared_client.pump(Duration::from_millis(60));
    assert!(
        shared_client
            .state
            .pointer_events
            .contains(&RecordedPointerEvent::Enter { x: 90.0, y: 70.0 }),
        "approved supervised click must execute cleanly"
    );

    // 3. Multi-agent Handoff Protocol lifecycle + live events + AuditJournal + workspace isolation!
    let mut handoff_watcher = comp.ai();
    let sub = handoff_watcher
        .subscribe(&["handoff"])
        .expect("subscribe handoff topic");
    assert_eq!(sub.topics, vec![EventTopic::Handoff]);

    // Also seed an isolated handoff as admin so we verify alpha/beta cannot see it.
    let iso_pkt = admin
        .create_handoff(&CreateHandoffParams {
            to_agent: Some("agent-gamma".into()),
            workspace: "agent:isolated".into(),
            windows: vec![WindowId(isolated_win)],
            summary: "Isolated secret task".into(),
            checklist: vec![],
        })
        .expect("create isolated handoff");
    assert_eq!(iso_pkt.id, "hof-1");
    let iso_ev = handoff_watcher.next_event().expect("iso handoff.created");
    assert_eq!(iso_ev.kind, "handoff.created");
    assert_eq!(iso_ev.workspace.as_deref(), Some("agent:isolated"));

    // Agent Alpha creates a targeted handoff for Agent Beta on `agent:shared`.
    let created = alpha
        .create_handoff(&CreateHandoffParams {
            to_agent: Some("agent-beta".into()),
            workspace: "agent:shared".into(),
            windows: vec![WindowId(shared_win)],
            summary: "Investigate test failure in ci-runner".into(),
            checklist: vec![
                HandoffItem::new("Read test output"),
                HandoffItem::new("Apply patch"),
            ],
        })
        .expect("alpha create_handoff");
    assert_eq!(created.id, "hof-2");
    assert_eq!(created.from_agent, "agent-alpha");
    assert_eq!(created.to_agent.as_deref(), Some("agent-beta"));
    assert_eq!(created.state, HandoffState::Open);
    assert_eq!(created.windows, vec![WindowId(shared_win)]);

    let ev_created = handoff_watcher.next_event().expect("handoff.created event");
    assert_eq!(ev_created.topic, EventTopic::Handoff);
    assert_eq!(ev_created.kind, "handoff.created");
    assert_eq!(ev_created.workspace.as_deref(), Some("agent:shared"));
    assert_eq!(ev_created.payload["handoff_id"], "hof-2");

    // Mint LayoutCopilot token for Agent Beta scoped to `agent:shared`.
    let beta_tok = admin
        .mint_token_with_preset(
            "agent-beta",
            AgentRolePreset::LayoutCopilot,
            None,
            Some(vec!["agent:shared".into()]),
            None,
        )
        .expect("mint beta layout_copilot");
    assert_eq!(beta_tok.preset, Some(AgentRolePreset::LayoutCopilot));
    assert!(beta_tok.capabilities.arrange_windows && beta_tok.capabilities.annotate);
    assert!(!beta_tok.capabilities.inject_input && !beta_tok.capabilities.spawn);

    let mut beta = comp.ai();
    beta.authenticate(&beta_tok.token).expect("auth beta");

    // Beta only sees `agent:shared` handoffs (NOT `agent:isolated`!).
    let beta_list = beta
        .list_handoffs(&ListHandoffsParams::default())
        .expect("beta list_handoffs");
    assert_eq!(beta_list.total_count, 1);
    assert_eq!(beta_list.open_count, 1);
    assert_eq!(beta_list.handoffs[0].id, "hof-2");

    // Alpha cannot claim a handoff targeted specifically to `agent-beta`.
    match alpha.claim_handoff("hof-2") {
        Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
        other => panic!("wrong agent must not claim targeted handoff, got {other:?}"),
    }

    // Beta claims and completes `hof-2`, emitting live `handoff.claimed` & `handoff.completed`.
    let claimed = beta.claim_handoff("hof-2").expect("beta claim hof-2");
    assert_eq!(claimed.state, HandoffState::Claimed);
    assert_eq!(claimed.claimed_by.as_deref(), Some("agent-beta"));
    let ev_claimed = handoff_watcher.next_event().expect("handoff.claimed event");
    assert_eq!(ev_claimed.kind, "handoff.claimed");
    assert_eq!(ev_claimed.payload["claimed_by"], "agent-beta");

    let completed = beta
        .complete_handoff(&CompleteHandoffParams {
            id: "hof-2".into(),
            resolution: Some("Fixed flaky assertion and verified green".into()),
            cancel: false,
        })
        .expect("beta complete hof-2");
    assert_eq!(completed.state, HandoffState::Completed);
    assert_eq!(
        completed.resolution.as_deref(),
        Some("Fixed flaky assertion and verified green")
    );
    assert!(completed.checklist.iter().all(|item| item.done));

    let ev_completed = handoff_watcher
        .next_event()
        .expect("handoff.completed event");
    assert_eq!(ev_completed.kind, "handoff.completed");
    assert_eq!(ev_completed.payload["state"], "completed");

    // Verify AuditJournal recorded create/claim/complete with workspace & window attribution!
    let audit = admin
        .audit_log(&AuditQueryParams::default())
        .expect("query audit_log");
    for method in [
        "ai.create_handoff",
        "ai.claim_handoff",
        "ai.complete_handoff",
    ] {
        assert!(
            audit.entries.iter().any(|e| {
                e.method == method
                    && e.workspace.as_deref() == Some("agent:shared")
                    && e.windows.contains(&shared_win)
            }),
            "missing audit entry for {method} on agent:shared: {:?}",
            audit.entries
        );
    }

    // Verify Telemetry reflects handoff counts.
    let tel = admin.get_telemetry().expect("get_telemetry");
    assert_eq!(tel.ai.handoffs_created, 2);
    assert_eq!(tel.ai.handoffs_claimed, 1);
    assert_eq!(tel.ai.handoffs_completed, 1);
    assert_eq!(tel.ai.open_handoffs, 1); // hof-1 on agent:isolated
    assert_eq!(tel.ai.claimed_handoffs, 0);

    // 4. Verify `ai.describe_capabilities` returns accurate effective session capabilities & counts!
    let desc_obs = observer
        .describe_capabilities()
        .expect("observer describe_capabilities");
    assert_eq!(desc_obs.protocol_version, AI_PROTOCOL_VERSION);
    assert_eq!(desc_obs.agent_id, "observer-1");
    assert_eq!(desc_obs.preset, Some(AgentRolePreset::Observer));
    assert!(!desc_obs.is_admin);
    assert!(desc_obs.capabilities.read_tree && !desc_obs.capabilities.arrange_windows);
    assert_eq!(desc_obs.role_presets.len(), 5);
    assert!(desc_obs.profiles.iter().any(|p| p == "deep-code"));
    assert!(desc_obs.recipes.iter().any(|r| r == "focus-code"));
    assert_eq!(desc_obs.mcp_tool_count, 62);
    assert_eq!(desc_obs.mcp_resource_count, 10);

    let desc_sup = supervised
        .describe_capabilities()
        .expect("supervised describe_capabilities");
    assert_eq!(desc_sup.preset, Some(AgentRolePreset::SupervisedOperator));
    assert_eq!(
        desc_sup.require_approval_for,
        vec![Capability::InjectInput, Capability::ArrangeWindows]
    );

    let desc_alpha = alpha
        .describe_capabilities()
        .expect("alpha describe_capabilities");
    assert_eq!(
        desc_alpha.allowed_workspaces.as_deref(),
        Some(&["agent:shared".to_string()][..])
    );

    // 5. Verify MCP server with token authentication (`SocketMcpBridge::connect_with_token`)
    //    and all 5 new MCP tools + `poise://desktop/handoffs` resource!
    let beta_bridge = SocketMcpBridge::connect_with_token(&comp.ai_socket, Some(&beta_tok.token))
        .expect("connect authenticated MCP bridge");
    let mut mcp = McpServer::new(beta_bridge);
    let mcp_script = format!(
        concat!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2024-11-05"}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{{}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":3,"method":"resources/list","params":{{}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"poise_describe_capabilities","arguments":{{}}}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"poise_create_handoff","arguments":{{"workspace":"agent:shared","windows":[{shared_win}],"summary":"MCP follow-up handoff","checklist":[{{"label":"Verify via MCP"}}]}}}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":6,"method":"resources/read","params":{{"uri":"{handoffs_uri}"}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"poise_list_handoffs","arguments":{{"state":"open"}}}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"poise_claim_handoff","arguments":{{"id":"hof-3"}}}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"poise_complete_handoff","arguments":{{"id":"hof-3","resolution":"Closed via MCP"}}}}}}"#,
            "\n",
        ),
        shared_win = shared_win,
        handoffs_uri = RESOURCE_DESKTOP_HANDOFFS,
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

    let mcp_desc_text = mcp_responses[3].result.as_ref().unwrap()["content"][0]["text"]
        .as_str()
        .unwrap();
    let mcp_desc: DescribeCapabilitiesResult =
        serde_json::from_str(mcp_desc_text).expect("parse MCP describe_capabilities");
    assert_eq!(mcp_desc.agent_id, "agent-beta");
    assert_eq!(mcp_desc.preset, Some(AgentRolePreset::LayoutCopilot));

    let mcp_created_text = mcp_responses[4].result.as_ref().unwrap()["content"][0]["text"]
        .as_str()
        .unwrap();
    let mcp_created: HandoffPacket =
        serde_json::from_str(mcp_created_text).expect("parse MCP create_handoff");
    assert_eq!(mcp_created.id, "hof-3");

    let res_contents = &mcp_responses[5].result.as_ref().unwrap()["contents"][0];
    assert_eq!(res_contents["uri"], RESOURCE_DESKTOP_HANDOFFS);
    let res_handoffs: HandoffListResult =
        serde_json::from_str(res_contents["text"].as_str().unwrap())
            .expect("parse handoffs resource");
    assert_eq!(res_handoffs.open_count, 1);
    assert!(res_handoffs.handoffs.iter().any(|h| h.id == "hof-3"));

    let mcp_completed_text = mcp_responses[8].result.as_ref().unwrap()["content"][0]["text"]
        .as_str()
        .unwrap();
    let mcp_completed: HandoffPacket =
        serde_json::from_str(mcp_completed_text).expect("parse MCP complete_handoff");
    assert_eq!(mcp_completed.state, HandoffState::Completed);
    assert_eq!(mcp_completed.resolution.as_deref(), Some("Closed via MCP"));

    // Verify Observer-authenticated MCP bridge is denied on mutating handoff tool!
    let obs_bridge = SocketMcpBridge::connect_with_token(&comp.ai_socket, Some(&obs_tok.token))
        .expect("connect observer MCP bridge");
    let mut obs_mcp = McpServer::new(obs_bridge);
    let obs_resp = obs_mcp
        .handle_line(r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"poise_create_handoff","arguments":{"workspace":"agent:shared","summary":"denied"}}}"#)
        .expect("observer MCP response");
    assert_eq!(obs_resp.result.as_ref().unwrap()["isError"], true);

    drop(isolated_client);
    drop(shared_client);
    drop(human_client);
}
