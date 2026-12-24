use poise_wm::{WindowId, WmCommand, WmState};
use serde_json::{Value, json};

use super::super::dispatch::check_commands_workspace_scope;
use super::super::*;
use super::MockBackend;
use crate::approval::{ApprovalQueuedResult, ApprovalResolveResult, ApprovalStatus};
use crate::audit::{AuditOutcome, AuditQueryParams};
use crate::capabilities::{AgentCapabilities, Capability};
use crate::focus_guard::FocusGuardStatus;
use crate::session::{MintedTokenResult, SessionIdentity};

#[test]
fn workspace_scoped_agent_cannot_end_the_session() {
    let scoped = AgentCapabilities::full().with_allowed_workspaces(vec!["agent:alpha".to_string()]);
    let exit = [WmCommand::WithCriteria {
        criteria: Box::default(),
        same_match: false,
        inner: Box::new(WmCommand::Exit),
    }];
    let id = Value::from(1);
    let wm = WmState::new();
    assert!(check_commands_workspace_scope(&id, &scoped, &wm, &exit).is_err());
    assert!(check_commands_workspace_scope(&id, &AgentCapabilities::full(), &wm, &exit).is_ok());
}

/// The reply to `commands` from an agent whose token has `preset`, and the backend after it.
fn run_as(preset: &str, workspaces: Value, method: &str, params: Value) -> (Value, MockBackend) {
    let mut backend = MockBackend::new();
    let mut admin = SessionIdentity::local_admin(1, 0);
    let mut call = |session: &mut SessionIdentity, method: &str, params: Value| {
        let line = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        match dispatch_session_rpc_with_identity_line(&line.to_string(), session, &mut backend) {
            SessionRpcOutcome::Reply(reply) => serde_json::to_value(reply).unwrap(),
            other => panic!("{method}: {other:?}"),
        }
    };
    let mint = json!({ "agent_id": "a", "preset": preset, "allowed_workspaces": workspaces });
    let minted = call(&mut admin, "ai.mint_token", mint);
    let token = &minted["result"]["token"];
    let mut agent = SessionIdentity::local_admin(2, 0);
    let auth = call(&mut agent, "ai.authenticate", json!({ "token": token }));
    assert_eq!(auth["result"]["authenticated"], true, "{auth}");
    let reply = call(&mut agent, method, params);
    (reply, backend)
}

fn is_denied(reply: &Value) -> bool {
    reply["error"]["code"] == ERR_PERMISSION_DENIED
}

#[test]
fn no_token_ends_the_session_or_leaves_a_rule_behind() {
    for preset in ["layout_copilot", "supervised_operator", "admin"] {
        for commands in [
            "exit",
            "[title=.*] exit",
            "nop; exit",
            "for_window [app_id=x] exec foo",
            "for_window [app_id=x] floating enable",
            "nop; for_window [app_id=x] exit",
        ] {
            let (reply, backend) = run_as(
                preset,
                Value::Null,
                "ai.run_commands",
                json!({ "commands": commands }),
            );
            assert!(is_denied(&reply), "{preset}, {commands}: {reply}");
            assert!(backend.wm().window_rules.is_empty());
        }
    }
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
fn an_agent_limited_to_a_workspace_cannot_act_on_the_whole_session() {
    let mut backend = MockBackend::new();
    let mut caps = AgentCapabilities::full().with_allowed_workspaces(vec!["1".to_string()]);
    let mut run = |commands: &str| {
        let line = json!({
            "jsonrpc": "2.0", "id": 1, "method": "ai.run_commands",
            "params": { "commands": commands, "dry_run": true },
        });
        dispatch_rpc_line(&line.to_string(), &mut caps, &mut backend).unwrap()
    };
    let reply = run("splitv");
    assert!(reply.error.is_none(), "its own workspace: {reply:?}");
    for commands in [
        "output * power off",
        "output * scale 2",
        "seat - cursor set 1 1",
        "mode resize",
        "reload",
        "poise_undo",
        "poise_redo",
        "gaps inner all set 40",
        "poise_overview",
        "for_window [app_id=x] nop",
        "[title=.*] exit",
    ] {
        let reply = run(commands);
        let code = reply.error.as_ref().map(|e| e.code);
        assert_eq!(code, Some(ERR_PERMISSION_DENIED), "{commands}: {reply:?}");
    }
}

#[test]
fn moving_the_pointer_needs_the_right_to_give_input() {
    let params = json!({ "commands": "seat - cursor set 1 1" });
    let (reply, _) = run_as("layout_copilot", Value::Null, "ai.run_commands", params);
    assert!(is_denied(&reply), "{reply}");
}

#[test]
fn undo_waits_for_the_owner_when_layout_changes_do() {
    for method in ["ai.undo", "ai.redo"] {
        let (reply, backend) = run_as("supervised_operator", Value::Null, method, json!({}));
        assert_eq!(reply["result"]["queued"], true, "{method}: {reply}");
        assert_eq!(backend.approval_queue().pending().count(), 1);
        let (reply, _) = run_as("layout_copilot", Value::Null, method, json!({}));
        assert!(reply["result"]["queued"].is_null(), "{method}: {reply}");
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
