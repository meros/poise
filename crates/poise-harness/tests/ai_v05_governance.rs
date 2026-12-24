//! Tier 3 E2E tests of the approval queue, the focus guard, the role presets and what a session
//! is told about itself.

use std::time::Duration;

use poise_harness::{HeadlessCompositor, RecordedPointerEvent, WaylandTestClient};

#[test]
fn tier3_v05_m3_approval_queue_and_focus_guard() {
    use std::io::Cursor;

    use poise_ai::{
        AgentCapabilities, AiClientError, ApprovalListResult, ApprovalQueuedResult, ApprovalStatus,
        AuditOutcome, AuditQueryParams, BTN_LEFT, Capability, ERR_PERMISSION_DENIED, EventTopic,
        FocusGuardStatus, JsonRpcResponse, McpServer, RESOURCE_DESKTOP_APPROVALS,
        SetFocusGuardParams, SocketMcpBridge,
    };
    use serde_json::json;

    let comp = HeadlessCompositor::start(1280, 720);

    // 1. Boot two real Human Wayland clients on Workspace 1 and one agent client on a
    //    workspace that no output shows.
    let mut human_editor = WaylandTestClient::connect(&comp.wayland_socket);
    human_editor.open_toplevel("main.rs - Helix", "human.helix");
    assert_eq!(human_editor.wait_for_size((1280, 720)), (1280, 720));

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

    poise_harness::ai_move_window(&mut admin, agent_win, "agent:runner");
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

    // 6. Human-Priority Focus Guard: real human click cooldown protection, and offscreen agent freedom!
    let enable_fg = admin
        .set_focus_guard(&SetFocusGuardParams {
            enabled: true,
            cooldown_ms: Some(5_000),
            protect_focused_window: None,
            protected_workspaces: None,
        })
        .expect("enable focus guard");
    assert!(enable_fg.enabled);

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
    let node = |id: u64| {
        let win = fg_snap.windows.iter().find(|w| w.id == id);
        win.expect("window").node_id
    };
    let blocked = admin.run_commands(
        &format!("[con_id={}] move right", node(human_editor_win)),
        None,
        false,
    );
    match blocked {
        Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
        other => panic!("expected Focus Guard to block human rearrangement, got {other:?}"),
    }
    let post_block_snap = admin
        .get_desktop()
        .expect("snapshot after the blocked command");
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

    // The agent's own hidden window may still be changed while the human types!
    let agent_run = runner_ai
        .run_commands(
            &format!("[con_id={}] floating enable", node(agent_win)),
            None,
            false,
        )
        .expect("a command on the agent's own window is allowed during the cooldown");
    assert!(agent_run.diff.changed);

    // 7. Queue a third click, inspect via MCP `poise://desktop/approvals` + tools, and
    //    approve it!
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
        poise_ai::mcp_tool_definitions().len()
    );
    assert_eq!(
        mcp_responses[2].result.as_ref().unwrap()["resources"]
            .as_array()
            .unwrap()
            .len(),
        4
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

    // Resolve the pending click.
    let approved = admin
        .approve_request(&queued3.approval_id)
        .expect("approve pending");
    assert_eq!(approved.status, ApprovalStatus::Approved);

    agent_client.pump(Duration::from_millis(60));
    assert!(
        agent_client
            .state
            .pointer_events
            .contains(&RecordedPointerEvent::Enter { x: 75.0, y: 50.0 }),
        "the approved request must deliver queued click at (75, 50): {:?}",
        agent_client.state.pointer_events
    );

    let last = admin.get_desktop().expect("last snapshot");
    assert_eq!(last.focus_guard.cooldown_ms, 3_000);
    assert_eq!(last.pending_approvals, 0);

    drop(agent_client);
    drop(human_term);
    drop(human_editor);
}

#[test]
fn tier3_v05_m4_presets_and_self_discovery() {
    use std::io::Cursor;

    use poise_ai::{
        AI_PROTOCOL_VERSION, AgentRolePreset, AiClientError, ApprovalQueuedResult, ApprovalStatus,
        BTN_LEFT, Capability, DescribeCapabilitiesResult, ERR_INVALID_PARAMS,
        ERR_PERMISSION_DENIED, JsonRpcResponse, McpServer, PointerAction, SocketMcpBridge,
        VirtualPointerButton,
    };
    use serde_json::json;

    let comp = HeadlessCompositor::start(1280, 720);

    // 1. Boot real Human Wayland client on Workspace 1 + two agent clients, on `agent:shared` and `agent:isolated`.
    let mut human_client = WaylandTestClient::connect(&comp.wayland_socket);
    human_client.open_toplevel("notes.md - Helix", "human.helix");
    assert_eq!(human_client.wait_for_size((1280, 720)), (1280, 720));

    let mut admin = comp.ai();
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

    poise_harness::ai_move_window(&mut admin, shared_win, "agent:shared");
    poise_harness::ai_move_window(&mut admin, isolated_win, "agent:isolated");
    admin.focus_window(human_win).expect("focus human_win");

    human_client.pump(Duration::from_millis(40));
    shared_client.pump(Duration::from_millis(40));
    isolated_client.pump(Duration::from_millis(40));
    human_client.clear_input_events();
    shared_client.clear_input_events();
    isolated_client.clear_input_events();

    // 2. Mint audited role preset tokens & verify exact capability, workspace-sandbox, and
    //    approval-queue boundaries!

    // 2a. Observer: read + capture only; cannot arrange, annotate or inject input.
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
    match observer.run_commands("split v", None, false) {
        Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
        other => panic!("observer must not arrange windows, got {other:?}"),
    }
    match observer.annotate_window(shared_win, Some("X"), None, None, None, false) {
        Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
        other => panic!("observer must not annotate, got {other:?}"),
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

    // Alpha CANNOT click or capture on human workspace `1` or `agent:isolated`.
    match alpha.call_raw(
        "ai.click_window",
        json!({ "window_id": human_win, "x": 10.0, "y": 10.0 }),
    ) {
        Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
        other => panic!("sandboxed runner must not click human window, got {other:?}"),
    }
    match alpha.capture_window(isolated_win, None) {
        Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
        other => panic!("sandboxed runner must not capture the isolated window, got {other:?}"),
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

    // 2d. LayoutCopilot, scoped to `agent:shared`.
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

    let desk = beta.get_desktop().expect("beta desktop");
    assert!(desk.windows.iter().all(|w| w.workspace == "agent:shared"));
    assert_eq!(desk.windows.len(), 1);
    match beta.click_window(
        shared_win,
        1.0,
        1.0,
        VirtualPointerButton::Left,
        PointerAction::Click,
    ) {
        Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
        other => panic!("layout copilot must not inject input, got {other:?}"),
    }
    match beta.run_commands("exec true", None, false) {
        Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
        other => panic!("layout copilot must not start programs, got {other:?}"),
    }

    // 3. Verify `ai.describe_capabilities` returns accurate effective session capabilities & counts!
    let desc_obs = observer
        .describe_capabilities()
        .expect("observer describe_capabilities");
    assert_eq!(desc_obs.protocol_version, AI_PROTOCOL_VERSION);
    assert_eq!(desc_obs.agent_id, "observer-1");
    assert_eq!(desc_obs.preset, Some(AgentRolePreset::Observer));
    assert!(!desc_obs.is_admin);
    assert!(desc_obs.capabilities.read_tree && !desc_obs.capabilities.arrange_windows);
    assert_eq!(desc_obs.role_presets.len(), 5);
    assert_eq!(
        desc_obs.mcp_tool_count,
        poise_ai::mcp_tool_definitions().len()
    );
    assert_eq!(desc_obs.mcp_resource_count, 4);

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

    // 4. Verify MCP server with token authentication (`SocketMcpBridge::connect_with_token`).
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
            r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"poise_annotate_window","arguments":{{"window_id":{shared_win},"badge":"MCP"}}}}}}"#,
            "
",
        ),
        shared_win = shared_win,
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
    assert!(
        mcp_responses.iter().all(|r| r.error.is_none()),
        "unexpected MCP error: {mcp_responses:?}"
    );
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

    let mcp_desc_text = mcp_responses[3].result.as_ref().unwrap()["content"][0]["text"]
        .as_str()
        .unwrap();
    let mcp_desc: DescribeCapabilitiesResult =
        serde_json::from_str(mcp_desc_text).expect("parse MCP describe_capabilities");
    assert_eq!(mcp_desc.agent_id, "agent-beta");
    assert_eq!(mcp_desc.preset, Some(AgentRolePreset::LayoutCopilot));

    assert_eq!(mcp_responses[4].result.as_ref().unwrap()["isError"], false);

    // Verify Observer-authenticated MCP bridge is denied on the mutating tool!
    let obs_bridge = SocketMcpBridge::connect_with_token(&comp.ai_socket, Some(&obs_tok.token))
        .expect("connect observer MCP bridge");
    let mut obs_mcp = McpServer::new(obs_bridge);
    let obs_resp = obs_mcp
        .handle_line(&format!(r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"poise_annotate_window","arguments":{{"window_id":{shared_win},"badge":"NO"}}}}}}"#))
        .expect("observer MCP response");
    assert_eq!(obs_resp.result.as_ref().unwrap()["isError"], true);

    drop(isolated_client);
    drop(shared_client);
    drop(human_client);
}

/// Only the owner's own key answers a request. The agent that made it cannot: not with the keys'
/// commands over any socket or tool, and not by sending the keys themselves.
#[test]
fn an_agent_cannot_approve_its_own_request() {
    use poise_ai::{
        AgentCapabilities, ApprovalQueuedResult, Capability, McpServer, SocketMcpBridge,
    };
    use serde_json::json;

    let config = poise_config::PoiseConfig::from_sway_config(
        "bindsym Mod4+F9 poise_approve\nbindsym Mod4+F10 poise_reject\n",
    );
    let comp = HeadlessCompositor::start_with_config(1280, 720, config);
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("app", "app");
    let mut owner = comp.ai();
    let window = owner.get_desktop().expect("desktop").windows[0].id;

    let gated = [
        (vec![Capability::ArrangeWindows], "arranger"),
        (vec![Capability::InjectInput], "typist"),
    ];
    let tokens: Vec<String> = gated
        .into_iter()
        .map(|(ask, name)| {
            let caps = AgentCapabilities::scoped_default()
                .with_inject_input(true)
                .with_require_approval_for(ask);
            let minted = owner.mint_token(name, Some(caps), None, Some(60_000));
            minted.expect("mint").token
        })
        .collect();
    let mut agent = comp.ai();
    agent.authenticate(&tokens[0]).expect("authenticate");
    let queued = agent
        .call_raw("ai.run_commands", json!({ "commands": "workspace 7" }))
        .expect("queued");
    let queued: ApprovalQueuedResult = serde_json::from_value(queued).expect("queued");
    // It is on the screen, and has been for long enough to answer.
    std::thread::sleep(Duration::from_millis(700));

    for method in ["ai.approve_request", "poise.approve_request"] {
        let refused = agent.call_raw(method, json!({ "id": queued.approval_id }));
        assert!(refused.is_err(), "{method}: {refused:?}");
    }
    for name in ["poise_approve", "poise_reject"] {
        for commands in [name.to_string(), format!("nop; {name}")] {
            let run = agent.call_raw("ai.run_commands", json!({ "commands": commands }));
            assert!(run.is_err(), "run_commands {commands}: {run:?}");
            let sway = comp.run_command(&commands);
            assert!(sway.contains("only alone in a key binding"), "{sway}");
        }
    }
    // Nor leave a rule that does it later, or end the session.
    for commands in [
        "for_window [app_id=.*] exec poisectl ai approve apr-1",
        "exit",
    ] {
        let run = agent.call_raw("ai.run_commands", json!({ "commands": commands }));
        assert!(run.is_err(), "run_commands {commands}: {run:?}");
    }
    let bridge =
        SocketMcpBridge::connect_with_token(&comp.ai_socket, Some(&tokens[0])).expect("mcp");
    let mut mcp = McpServer::new(bridge);
    for (tool, arguments) in [
        ("poise_approve_request", json!({ "id": queued.approval_id })),
        ("poise_run_commands", json!({ "commands": "poise_approve" })),
        ("poise_approve", json!({})),
    ] {
        let line = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": tool, "arguments": arguments },
        });
        let reply = mcp.handle_line(&line.to_string()).expect("reply");
        let failed =
            reply.error.is_some() || reply.result.as_ref().is_some_and(|r| r["isError"] == true);
        assert!(failed, "{tool}: {reply:?}");
    }

    // The keys: as input to a window, and as the harness sends them to the seat.
    for keys in [json!("super+F9"), json!("F9")] {
        let _ = agent.call_raw("ai.send_key", json!({ "window_id": window, "key": keys }));
    }
    for (code, down) in [(125, 1), (67, 1), (67, 0), (125, 0)] {
        comp.run_command(&format!("poise_key {code} {down}"));
    }

    let desktop = owner.get_desktop().expect("desktop");
    assert_eq!(desktop.pending_approvals, 1, "nobody answered");
    assert_eq!(desktop.active_workspace.as_deref(), Some("1"));
    owner
        .approve_request(&queued.approval_id)
        .expect("the owner can");
    let desktop = owner.get_desktop().expect("desktop");
    assert_eq!(desktop.active_workspace.as_deref(), Some("7"));
}

#[test]
fn a_picture_of_a_window_waits_for_the_owner() {
    use poise_ai::{AgentCapabilities, Capability, WindowCaptureResult};
    use serde_json::json;

    let comp = HeadlessCompositor::start(1280, 720);
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("app", "app");
    let mut owner = comp.ai();
    let window = owner.get_desktop().expect("desktop").windows[0].id;
    let caps =
        AgentCapabilities::read_only().with_require_approval_for(vec![Capability::CaptureWindow]);
    let token = owner.mint_token("eye", Some(caps), None, Some(60_000));
    let mut agent = comp.ai();
    (agent.authenticate(&token.expect("mint").token)).expect("authenticate");

    let ask = json!({ "window_id": window });
    let asked = agent.call_raw("ai.capture_window", ask).expect("queued");
    let id = asked["approval_id"].as_str().expect("it waits").to_owned();
    let fetch = json!({ "window_id": window, "approval_id": id });
    let early = agent.call_raw("ai.capture_window", fetch.clone());
    assert_eq!(early.expect("still waits")["status"], "pending");
    owner.approve_request(&id).expect("yes");
    let picture = agent.call_raw("ai.capture_window", fetch).expect("picture");
    let picture: WindowCaptureResult = serde_json::from_value(picture).expect("a picture");
    assert!(picture.width > 0 && !picture.png_base64.is_empty());
}
