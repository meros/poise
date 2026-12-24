use poise_wm::{WindowId, WmCommand};
use serde_json::{Value, json};

use super::super::*;
use super::MockBackend;
use crate::approval::{ApprovalQueuedResult, ApprovalResolveResult, ApprovalStatus};
use crate::audit::{AuditOutcome, AuditQueryParams};
use crate::capabilities::{AgentCapabilities, Capability};
use crate::focus_guard::FocusGuardStatus;
use crate::session::{MintedTokenResult, SessionIdentity};

fn call(
    session: &mut SessionIdentity,
    backend: &mut MockBackend,
    method: &str,
    params: Value,
) -> Value {
    let line = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    match dispatch_session_rpc_with_identity_line(&line.to_string(), session, backend) {
        SessionRpcOutcome::Reply(reply) => serde_json::to_value(reply).unwrap(),
        other => panic!("{method}: {other:?}"),
    }
}

/// An agent that has authenticated with a token of `preset`.
fn agent(preset: &str) -> (SessionIdentity, MockBackend) {
    let mut backend = MockBackend::new();
    let mut admin = SessionIdentity::local_admin(1, 0);
    let mint = json!({ "agent_id": "a", "preset": preset });
    let minted = call(&mut admin, &mut backend, "ai.mint_token", mint);
    let mut agent = SessionIdentity::local_admin(2, 0);
    let token = json!({ "token": minted["result"]["token"] });
    let auth = call(&mut agent, &mut backend, "ai.authenticate", token);
    assert_eq!(auth["result"]["authenticated"], true, "{auth}");
    (agent, backend)
}

/// The reply to an agent whose token has `preset`, and the backend after it.
fn run_as(preset: &str, method: &str, params: Value) -> (Value, MockBackend) {
    let (mut agent, mut backend) = agent(preset);
    (call(&mut agent, &mut backend, method, params), backend)
}

/// What arranges no windows, in the forms it can be sent.
const NOT_ARRANGING: [&str; 30] = [
    "exec foo",
    "exec_always foo",
    "for_window [app_id=x] exec foo",
    "for_window [app_id=x] floating enable",
    "assign [app_id=x] 1",
    "bindsym Mod4+x exec foo",
    "bindcode 40 exec foo",
    "mode resize",
    "include /tmp/x",
    "reload",
    "exit",
    "output * power off",
    "output * scale 2",
    "output * bg /tmp/x.png fill",
    "input * xkb_layout se",
    "seat - cursor set 1 1",
    "set $x 1",
    "bar mode hide",
    "gaps inner all set 40",
    "layer_effects panel blur enable",
    "poise_look edge",
    "client.focused #112233 #112233 #ffffff",
    "poise_undo",
    "poise_overview",
    "fullscreen enable global",
    "nop swaypplet toggle",
    "splitv; exit",
    "splitv, exec foo",
    "[title=.*] exit",
    "[title=.*] splitv, exec foo",
];

#[test]
fn a_token_that_arranges_windows_runs_nothing_else() {
    for commands in NOT_ARRANGING {
        for method in ["ai.run_commands", "poise.run_commands"] {
            for dry_run in [true, false] {
                let params = json!({ "commands": commands, "dry_run": dry_run });
                let (reply, backend) = run_as("layout_copilot", method, params);
                assert!(!reply["error"].is_null(), "{commands}: {reply}");
                assert!(backend.wm().window_rules.is_empty(), "{commands}");
            }
        }
        // A role that may do more, but not all, waits for no approval of these either.
        if !commands.contains("foo") || commands.starts_with("for_window") {
            let params = json!({ "commands": commands });
            let (reply, backend) = run_as("supervised_operator", "ai.run_commands", params);
            assert!(!reply["error"].is_null(), "{commands}: {reply}");
            assert_eq!(backend.approval_queue().pending().count(), 0);
        }
    }
    for commands in [
        "splitv",
        "[title=.*] mark a, splitv; layout tabbed",
        "workspace 5",
    ] {
        let params = json!({ "commands": commands });
        let (reply, _) = run_as("layout_copilot", "ai.run_commands", params);
        assert!(reply["error"].is_null(), "{commands}: {reply}");
    }
}

#[test]
fn an_mcp_agent_that_arranges_windows_runs_nothing_else() {
    struct Bridge(MockBackend, SessionIdentity);
    impl crate::mcp::McpBridge for Bridge {
        fn call_poise(&mut self, method: &str, params: Value) -> Result<Value, String> {
            let reply = call(&mut self.1, &mut self.0, method, params);
            match reply["error"]["message"].as_str() {
                Some(message) => Err(message.to_owned()),
                None => Ok(reply["result"].clone()),
            }
        }
    }
    let (session, backend) = agent("layout_copilot");
    let mut mcp = crate::McpServer::new(Bridge(backend, session));
    let mut run = |commands: &str| {
        let line = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "poise_run_commands", "arguments": { "commands": commands } },
        });
        let reply = mcp.handle_line(&line.to_string()).expect("reply");
        let text = format!("{reply:?}");
        let ok = reply.error.is_none() && reply.result.is_some_and(|r| r["isError"] != true);
        (ok, text)
    };
    let (ok, reply) = run("splitv");
    assert!(ok, "{reply}");
    for commands in NOT_ARRANGING {
        let (ok, reply) = run(commands);
        assert!(!ok, "{commands}: {reply}");
    }
}

#[test]
fn a_rule_needs_every_right_and_the_owner_has_them() {
    let mut backend = MockBackend::new();
    let rule = r#"{"jsonrpc":"2.0","id":1,"method":"ai.run_commands","params":{"commands":"for_window [app_id=x] exec foo"}}"#;
    // Without a token, but it gave up the right to start programs.
    let mut narrowed = AgentCapabilities::full();
    narrowed.spawn = false;
    let reply = dispatch_rpc_line(rule, &mut narrowed, &mut backend).unwrap();
    assert!(reply.error.is_some());
    let reply = dispatch_rpc_line(rule, &mut AgentCapabilities::full(), &mut backend).unwrap();
    assert!(reply.error.is_none(), "{reply:?}");
    assert_eq!(backend.wm().window_rules.len(), 1);
}

#[test]
fn no_command_reaches_a_window_outside_the_agents_workspaces() {
    let mut backend = MockBackend::new();
    let wm = &mut backend.wm;
    wm.apply(WmCommand::FocusWorkspace("mine".into()));
    wm.open_window("inside", "inside");
    // Visible on a second screen, so that its windows have sizes to change.
    wm.add_output(
        "DP-2",
        poise_math::Rect::new(1280.0, 0.0, 1280.0, 720.0),
        1.0,
    );
    wm.apply(WmCommand::FocusOutputName("DP-2".into()));
    wm.apply(WmCommand::FocusWorkspace("other".into()));
    let (outside, _) = wm.open_window("outside", "outside");
    let _ = wm.apply_transaction(
        "mark",
        poise_wm::parse_sway_commands("mark theirs").unwrap(),
    );
    // One more next to it, so that a resize and a swap can do something.
    wm.open_window("beside", "beside");
    let _ = wm.apply_transaction(
        "mark",
        poise_wm::parse_sway_commands("mark beside").unwrap(),
    );
    let _ = wm.apply_transaction(
        "focus",
        poise_wm::parse_sway_commands("[title=outside] focus").unwrap(),
    );
    let node = wm.window_to_node[&outside].raw();
    wm.apply(WmCommand::FocusWorkspace("mine".into()));
    let before = backend.wm().session();
    let mut caps = AgentCapabilities::full().with_allowed_workspaces(vec!["mine".to_string()]);
    let mut run = |commands: &str, dry_run: bool| {
        let line = json!({
            "jsonrpc": "2.0", "id": 1, "method": "ai.run_commands",
            "params": { "commands": commands, "dry_run": dry_run },
        });
        dispatch_rpc_line(&line.to_string(), &mut caps, &mut backend).unwrap()
    };
    for inside in [
        "splitv",
        "mark own",
        "[title=inside] title_format x",
        "workspace mine",
    ] {
        let reply = run(inside, true);
        assert!(reply.error.is_none(), "{inside}: {reply:?}");
    }
    let mut refused: Vec<String> = [
        "focus",
        "kill",
        "floating enable",
        "sticky enable",
        "urgent enable",
        "border none",
        "title_format x",
        "blur enable",
        "shadows disable",
        "poise_window_scale 0.5",
        "mark a",
        "mark --add a",
        "unmark",
        "splitv",
        "fullscreen enable",
        "move container to workspace mine",
        "move scratchpad",
        "resize set width 30 ppt",
        "swap container with mark beside",
    ]
    .iter()
    .flat_map(|command| {
        [
            format!("[con_id={node}] {command}"),
            format!("[title=outside] {command}"),
            format!("splitv; [con_mark=theirs] {command}"),
            format!("[con_id={node}] {command}, splitv"),
        ]
    })
    .collect();
    refused.extend(
        [
            "unmark",
            "unmark theirs",
            "mark theirs",
            "swap container with mark theirs",
            "move container to mark theirs",
            "[con_mark=theirs] focus",
            "workspace other",
            "workspace --no-auto-back-and-forth other",
            "workspace back_and_forth",
            "move container to workspace other",
            "rename workspace other to mine2",
            "rename workspace to other2",
            "[title=.*] kill",
            "exit",
            "[title=inside] exit",
            "output * power off",
            "for_window [title=inside] splitv",
        ]
        .map(str::to_owned),
    );
    refused.push(format!("swap container with con_id {node}"));
    let mut through = Vec::new();
    for commands in &refused {
        if run(commands, false).error.is_none() {
            through.push(commands.clone());
        }
    }
    assert!(through.is_empty(), "{through:#?}");
    let after = backend.wm().session();
    assert_eq!(
        serde_json::to_value(before).unwrap(),
        serde_json::to_value(after).unwrap()
    );
}

#[test]
fn undo_waits_for_the_owner_when_layout_changes_do() {
    for method in ["ai.undo", "ai.redo"] {
        let (reply, backend) = run_as("supervised_operator", method, json!({}));
        assert_eq!(reply["result"]["queued"], true, "{method}: {reply}");
        assert_eq!(backend.approval_queue().pending().count(), 1);
        let (reply, _) = run_as("layout_copilot", method, json!({}));
        assert!(reply["result"]["queued"].is_null(), "{method}: {reply}");
        // It could change a protected workspace.
        let (mut agent, mut backend) = agent("layout_copilot");
        backend.focus_guard.enabled = true;
        backend
            .focus_guard
            .set_protected_workspaces(vec!["9".to_string()]);
        let reply = call(&mut agent, &mut backend, method, json!({}));
        assert_eq!(reply["result"]["queued"], true, "{method}: {reply}");
    }
}

#[test]
fn conditional_capture_and_visual_wait() {
    let mut backend = MockBackend::new();
    let mut admin_caps = AgentCapabilities::full();

    // 1. Conditional capture short-circuits when `if_changed_since_hash` matches.
    let cap1_r = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":4,"method":"ai.capture_window","params":{"window_id":1}}"#,
        &mut admin_caps,
        &mut backend,
    )
    .unwrap();
    let cap1: WindowCaptureResult = serde_json::from_value(cap1_r.result.unwrap()).unwrap();
    assert!(!cap1.unchanged);
    assert!(!cap1.png_base64.is_empty());
    assert_eq!(cap1.dhash64.len(), 16);

    let cap2_r = dispatch_rpc_line(
        &format!(
            r#"{{"jsonrpc":"2.0","id":5,"method":"ai.capture_window","params":{{"window_id":1,"if_changed_since_hash":"{}"}}}}"#,
            cap1.dhash64
        ),
        &mut admin_caps,
        &mut backend,
    )
    .unwrap();
    let cap2: WindowCaptureResult = serde_json::from_value(cap2_r.result.unwrap()).unwrap();
    assert!(cap2.unchanged);
    assert!(cap2.png_base64.is_empty());

    // 2. `ai.wait_for_visual_change` arms `SessionRpcOutcome::ArmVisualWait`.
    let wait_out = dispatch_session_rpc_line(
        &format!(
            r#"{{"jsonrpc":"2.0","id":6,"method":"ai.wait_for_visual_change","params":{{"window_id":1,"since_hash":"{}","min_change_ratio":0.05,"timeout_ms":1500}}}}"#,
            cap1.dhash64
        ),
        &mut admin_caps,
        &mut backend,
    );
    assert!(matches!(
        wait_out,
        SessionRpcOutcome::ArmVisualWait {
            window_id: WindowId(1),
            timeout_ms: 1500,
            ..
        }
    ));
}

#[test]
fn approval_queue_gates_executes_rejects_and_enforces_focus_guard() {
    let mut backend = MockBackend::new();
    let mut admin = SessionIdentity::local_admin(1, 1_000);

    // 1. Mint scoped token with inject_input=true + require_approval_for=[InjectInput].
    let mint_req = JsonRpcRequest {
        jsonrpc: JSONRPC_VERSION.into(),
        id: Some(json!(1)),
        method: "ai.mint_token".into(),
        params: json!({
            "agent_id": "clicker",
            "inject_input": true,
            "require_approval_for": ["inject_input"],
        }),
    };
    let SessionRpcOutcome::Reply(mint_resp) =
        dispatch_session_rpc_with_identity(&mint_req, &mut admin, &mut backend)
    else {
        panic!("expected reply");
    };
    let minted: MintedTokenResult = serde_json::from_value(mint_resp.result.unwrap()).unwrap();
    assert!(minted.capabilities.inject_input);
    assert_eq!(
        minted.capabilities.require_approval_for,
        vec![Capability::InjectInput]
    );

    let mut agent = SessionIdentity::local_admin(2, 1_000);
    let auth_req = JsonRpcRequest {
        jsonrpc: JSONRPC_VERSION.into(),
        id: Some(json!(2)),
        method: "ai.authenticate".into(),
        params: json!({ "token": minted.token }),
    };
    let SessionRpcOutcome::Reply(auth_resp) =
        dispatch_session_rpc_with_identity(&auth_req, &mut agent, &mut backend)
    else {
        panic!("expected reply");
    };
    assert!(auth_resp.error.is_none());

    // 2. Agent calls ai.click_window -> queued as Pending, NeedsApproval tag set, ZERO input injected!
    let click_req = JsonRpcRequest {
        jsonrpc: JSONRPC_VERSION.into(),
        id: Some(json!(3)),
        method: "ai.click_window".into(),
        params: json!({ "window_id": 1, "x": 42.0, "y": 24.0 }),
    };
    let SessionRpcOutcome::Reply(click_resp) =
        dispatch_session_rpc_with_identity(&click_req, &mut agent, &mut backend)
    else {
        panic!("expected reply");
    };
    let queued: ApprovalQueuedResult = serde_json::from_value(click_resp.result.unwrap()).unwrap();
    assert!(queued.queued);
    assert_eq!(queued.status, "pending");
    assert!(backend.injected_inputs.is_empty());
    assert_eq!(
        backend
            .wm
            .window_annotation(WindowId(1))
            .and_then(|a| a.status.as_deref()),
        Some("needs_approval")
    );
    assert_eq!(backend.approval_events.len(), 1);
    assert_eq!(backend.approval_events[0].0, "approval.requested");

    // Non-admin agent cannot self-approve!
    let self_approve = JsonRpcRequest {
        jsonrpc: JSONRPC_VERSION.into(),
        id: Some(json!(4)),
        method: "ai.approve_request".into(),
        params: json!({ "id": queued.approval_id }),
    };
    let SessionRpcOutcome::Reply(self_resp) =
        dispatch_session_rpc_with_identity(&self_approve, &mut agent, &mut backend)
    else {
        panic!("expected reply");
    };
    assert_eq!(self_resp.error.unwrap().code, ERR_PERMISSION_DENIED);

    // 3. Admin approves -> executes exact click atomically & restores tag!
    let SessionRpcOutcome::Reply(app_resp) =
        dispatch_session_rpc_with_identity(&self_approve, &mut admin, &mut backend)
    else {
        panic!("expected reply");
    };
    let resolved: ApprovalResolveResult = serde_json::from_value(app_resp.result.unwrap()).unwrap();
    assert_eq!(resolved.status, ApprovalStatus::Approved);
    assert!(resolved.execution_result.is_some());
    assert_eq!(backend.injected_inputs.len(), 1);
    assert_eq!(backend.injected_inputs[0].0, WindowId(1));
    assert_eq!(
        backend
            .wm
            .window_annotation(WindowId(1))
            .and_then(|a| a.status.as_deref()),
        None
    );

    // 4. Reject flow logs Denied in AuditJournal with zero side effects.
    let SessionRpcOutcome::Reply(click_resp2) =
        dispatch_session_rpc_with_identity(&click_req, &mut agent, &mut backend)
    else {
        panic!("expected reply");
    };
    let queued2: ApprovalQueuedResult =
        serde_json::from_value(click_resp2.result.unwrap()).unwrap();
    let rej_req = JsonRpcRequest {
        jsonrpc: JSONRPC_VERSION.into(),
        id: Some(json!(5)),
        method: "ai.reject_request".into(),
        params: json!({ "id": queued2.approval_id, "reason": "not now" }),
    };
    let SessionRpcOutcome::Reply(rej_resp) =
        dispatch_session_rpc_with_identity(&rej_req, &mut admin, &mut backend)
    else {
        panic!("expected reply");
    };
    let rej: ApprovalResolveResult = serde_json::from_value(rej_resp.result.unwrap()).unwrap();
    assert_eq!(rej.status, ApprovalStatus::Rejected);
    assert_eq!(backend.injected_inputs.len(), 1);
    let denied_entries = backend.audit.query(
        &AuditQueryParams {
            outcome: Some(AuditOutcome::Denied),
            ..AuditQueryParams::default()
        },
        None,
    );
    assert!(
        denied_entries
            .entries
            .iter()
            .any(|e| e.method == "ai.click_window" && e.agent_id == "clicker")
    );

    // 5. Focus Guard blocks a command on the focused window during human cooldown.
    let fg_req = JsonRpcRequest {
        jsonrpc: JSONRPC_VERSION.into(),
        id: Some(json!(6)),
        method: "ai.set_focus_guard".into(),
        params: json!({
            "enabled": true,
            "cooldown_ms": 2000,
            "protect_focused_window": true,
        }),
    };
    let SessionRpcOutcome::Reply(fg_resp) =
        dispatch_session_rpc_with_identity(&fg_req, &mut admin, &mut backend)
    else {
        panic!("expected reply");
    };
    let fg_status: FocusGuardStatus = serde_json::from_value(fg_resp.result.unwrap()).unwrap();
    assert!(fg_status.enabled);

    backend.focus_guard.record_human_input(1_000);
    backend.clock_ms = 1_500;
    let run_req = JsonRpcRequest {
        jsonrpc: JSONRPC_VERSION.into(),
        id: Some(json!(7)),
        method: "poise.run_commands".into(),
        params: json!({ "commands": "move left" }),
    };
    let SessionRpcOutcome::Reply(run_resp) =
        dispatch_session_rpc_with_identity(&run_req, &mut admin, &mut backend)
    else {
        panic!("expected reply");
    };
    assert_eq!(run_resp.error.unwrap().code, ERR_PERMISSION_DENIED);
}

/// An agent whose pictures wait for a yes, and the owner.
fn photographer() -> (SessionIdentity, SessionIdentity, MockBackend) {
    let mut backend = MockBackend::new();
    let mut owner = SessionIdentity::local_admin(1, 0);
    let mint = json!({
        "agent_id": "a", "preset": "observer", "require_approval_for": ["capture_window"],
    });
    let minted = call(&mut owner, &mut backend, "ai.mint_token", mint);
    let mut agent = SessionIdentity::local_admin(2, 0);
    let token = json!({ "token": minted["result"]["token"] });
    call(&mut agent, &mut backend, "ai.authenticate", token);
    (agent, owner, backend)
}

#[test]
fn a_picture_waits_for_a_yes_and_goes_to_the_agent_that_asked_once() {
    let (mut agent, mut owner, mut backend) = photographer();
    for method in ["ai.capture_window", "poise.capture_window"] {
        let asked = call(&mut agent, &mut backend, method, json!({ "window_id": 1 }));
        assert_eq!(asked["result"]["queued"], true, "{asked}");
        assert!(asked["result"]["png_base64"].is_null());
        let approval = asked["result"]["approval_id"].as_str().unwrap().to_owned();
        let fetch = json!({ "window_id": 1, "approval_id": approval });
        let early = call(&mut agent, &mut backend, method, fetch.clone());
        assert_eq!(early["result"]["status"], "pending", "{early}");

        let yes = json!({ "id": approval });
        let yes = call(&mut owner, &mut backend, "ai.approve_request", yes);
        assert_eq!(yes["result"]["status"], "approved", "{yes}");
        assert!(
            yes["result"]["execution_result"].is_null(),
            "not the owner's: {yes}"
        );

        // Another agent, another window: nothing.
        let mut other = SessionIdentity::local_admin(3, 0);
        let stolen = call(&mut other, &mut backend, method, fetch.clone());
        assert_eq!(stolen["error"]["code"], ERR_NOT_FOUND, "{stolen}");
        let wrong = json!({ "window_id": 2, "approval_id": approval });
        let wrong = call(&mut agent, &mut backend, method, wrong);
        assert_eq!(wrong["error"]["code"], ERR_NOT_FOUND, "{wrong}");

        let picture = call(&mut agent, &mut backend, method, fetch.clone());
        assert!(picture["result"]["png_base64"].is_string(), "{picture}");
        let again = call(&mut agent, &mut backend, method, fetch);
        assert_eq!(again["error"]["code"], ERR_NOT_FOUND, "{again}");
    }
}

#[test]
fn a_picture_that_was_refused_or_is_old_is_not_given() {
    let (mut agent, mut owner, mut backend) = photographer();
    let ask = |agent: &mut SessionIdentity, backend: &mut MockBackend| {
        let asked = call(
            agent,
            backend,
            "ai.capture_window",
            json!({ "window_id": 1 }),
        );
        asked["result"]["approval_id"].clone()
    };
    let refused = ask(&mut agent, &mut backend);
    call(
        &mut owner,
        &mut backend,
        "ai.reject_request",
        json!({ "id": refused }),
    );
    let fetch = json!({ "window_id": 1, "approval_id": refused });
    let reply = call(&mut agent, &mut backend, "ai.capture_window", fetch);
    assert_eq!(reply["error"]["code"], ERR_PERMISSION_DENIED, "{reply}");

    let old = ask(&mut agent, &mut backend);
    call(
        &mut owner,
        &mut backend,
        "ai.approve_request",
        json!({ "id": old }),
    );
    backend.clock_ms += 120_000;
    let fetch = json!({ "window_id": 1, "approval_id": old });
    let reply = call(&mut agent, &mut backend, "ai.capture_window", fetch);
    assert_eq!(reply["error"]["code"], ERR_NOT_FOUND, "{reply}");

    // The other ways to see a window do not go around it.
    for method in [
        "ai.capture_window_diff",
        "poise.capture_window_diff",
        "ai.wait_for_visual_change",
        "poise.wait_for_visual_change",
    ] {
        let reply = call(&mut agent, &mut backend, method, json!({ "window_id": 1 }));
        assert_eq!(
            reply["error"]["code"], ERR_PERMISSION_DENIED,
            "{method}: {reply}"
        );
    }
}

#[test]
fn a_right_that_cannot_wait_for_a_yes_is_refused_when_asked_to() {
    for right in ["read_tree", "annotate"] {
        let mut backend = MockBackend::new();
        let mut owner = SessionIdentity::local_admin(1, 0);
        let caps = json!({ "read_tree": true, "require_approval_for": [right] });
        for (method, params) in [
            (
                "ai.mint_token",
                json!({ "agent_id": "a", "require_approval_for": [right] }),
            ),
            (
                "ai.mint_token",
                json!({ "agent_id": "a", "capabilities": caps }),
            ),
            ("ai.hello", json!({ "capabilities": caps })),
        ] {
            let reply = call(&mut owner, &mut backend, method, params);
            let message = reply["error"]["message"].as_str().unwrap_or_default();
            assert!(
                message.contains(right) && message.contains("inject_input"),
                "{reply}"
            );
        }
        assert!(owner.capabilities.require_approval_for.is_empty());
    }
}
