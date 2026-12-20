use poise_math::Size;
use poise_wm::WindowId;
use serde_json::json;

use super::super::*;
use super::MockBackend;
use crate::audit::{AuditLogResult, AuditOutcome, AuditQueryParams};
use crate::capabilities::AgentCapabilities;
use crate::events::{EventTopic, WaitResult};
use crate::session::{MintedTokenResult, RevokeTokenResult, SessionIdentity};
use crate::snapshot::SemanticDesktopSnapshot;
use crate::solver::{PaneConstraint, PaneRole};
use crate::virtual_input::{PointerAction, VirtualInputResult, VirtualPointerButton};
use crate::workflow::{WorkflowPlan, WorkflowRunReport};

#[test]
fn enforces_capabilities_per_request() {
    let mut backend = MockBackend::new();
    let mut caps = AgentCapabilities::read_only();

    // Read succeeds.
    let r = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":1,"method":"poise.get_desktop","params":{}}"#,
        &mut caps,
        &mut backend,
    )
    .unwrap();
    assert!(r.error.is_none());

    // Arrange is rejected with ERR_PERMISSION_DENIED.
    let r = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":2,"method":"poise.run_commands","params":{"commands":"split v"}}"#,
        &mut caps,
        &mut backend,
    )
    .unwrap();
    assert_eq!(r.error.unwrap().code, ERR_PERMISSION_DENIED);

    // Full session without `spawn` rejects `exec`.
    let mut no_spawn = AgentCapabilities {
        spawn: false,
        ..AgentCapabilities::full()
    };
    let r = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":3,"method":"poise.run_commands","params":{"commands":"exec foot"}}"#,
        &mut no_spawn,
        &mut backend,
    )
    .unwrap();
    assert_eq!(r.error.unwrap().code, ERR_PERMISSION_DENIED);
}

#[test]
fn dry_run_apply_undo_and_annotate_over_rpc() {
    let mut backend = MockBackend::new();
    let mut caps = AgentCapabilities::full();

    let r = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":1,"method":"poise.run_commands","params":{"commands":"move container to workspace 2; workspace 2","dry_run":true}}"#,
        &mut caps,
        &mut backend,
    )
    .unwrap();
    let tx: TransactionResult = serde_json::from_value(r.result.unwrap()).unwrap();
    assert!(tx.dry_run);
    assert!(tx.diff.changed);
    assert_eq!(backend.wm.history.undo_depth(), 0);

    let r = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":2,"method":"poise.annotate_window","params":{"window_id":1,"badge":"AI","status":"active"}}"#,
        &mut caps,
        &mut backend,
    )
    .unwrap();
    let ann: AnnotateResult = serde_json::from_value(r.result.unwrap()).unwrap();
    assert_eq!(ann.annotations.badge.as_deref(), Some("AI"));

    let r = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":3,"method":"poise.undo","params":{}}"#,
        &mut caps,
        &mut backend,
    )
    .unwrap();
    let step: HistoryStepResult = serde_json::from_value(r.result.unwrap()).unwrap();
    assert!(step.applied);
    assert!(
        backend
            .wm
            .window_annotation(WindowId(1))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn workspace_scoped_capabilities_enforce_sandbox_boundaries() {
    let mut backend = MockBackend::new();
    let mut scoped =
        AgentCapabilities::full().with_allowed_workspaces(vec!["agent-box".to_string()]);

    // Creating an agent workspace inside allowed_workspaces succeeds.
    let r = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":1,"method":"ai.create_agent_workspace","params":{"name":"agent-box","owner":"bot","width":800,"height":600}}"#,
        &mut scoped,
        &mut backend,
    )
    .unwrap();
    assert!(r.error.is_none(), "expected ok, got {:?}", r.error);

    // Open a window directly inside agent-box.
    let agent_ws = backend.wm.find_workspace_by_name("agent-box").unwrap();
    let (agent_win, _) = backend
        .wm
        .open_window_on_workspace(agent_ws, "sandbox-app", "chromium")
        .unwrap();

    // Annotating a window inside agent-box succeeds.
    let r = dispatch_rpc_line(
        &format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"poise.annotate_window","params":{{"window_id":{},"badge":"OK","status":"running"}}}}"#,
            agent_win.raw()
        ),
        &mut scoped,
        &mut backend,
    )
    .unwrap();
    assert!(r.error.is_none());

    // Attempting to annotate user window 1 (on workspace "1") is DENIED.
    let r = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":3,"method":"poise.annotate_window","params":{"window_id":1,"badge":"HACK"}}"#,
        &mut scoped,
        &mut backend,
    )
    .unwrap();
    assert_eq!(r.error.unwrap().code, ERR_PERMISSION_DENIED);

    // Attempting to focus user window 1 is DENIED.
    let r = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":4,"method":"poise.focus_window","params":{"window_id":1}}"#,
        &mut scoped,
        &mut backend,
    )
    .unwrap();
    assert_eq!(r.error.unwrap().code, ERR_PERMISSION_DENIED);

    // Attempting to move agent window out into user workspace "1" is DENIED.
    let r = dispatch_rpc_line(
        &format!(
            r#"{{"jsonrpc":"2.0","id":5,"method":"ai.move_window_to_workspace","params":{{"window_id":{},"workspace":"1"}}}}"#,
            agent_win.raw()
        ),
        &mut scoped,
        &mut backend,
    )
    .unwrap();
    assert_eq!(r.error.unwrap().code, ERR_PERMISSION_DENIED);

    // Attempting to create an unallowed workspace is DENIED.
    let r = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":6,"method":"ai.create_agent_workspace","params":{"name":"other-ws","owner":"bot"}}"#,
        &mut scoped,
        &mut backend,
    )
    .unwrap();
    assert_eq!(r.error.unwrap().code, ERR_PERMISSION_DENIED);

    // Attempting to destroy allowed agent-box succeeds.
    let r = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":7,"method":"ai.destroy_agent_workspace","params":{"name":"agent-box"}}"#,
        &mut scoped,
        &mut backend,
    )
    .unwrap();
    assert!(r.error.is_none());
}

#[test]
fn session_dispatch_handles_subscribe_and_wait_for_window() {
    let mut backend = MockBackend::new();
    let mut caps = AgentCapabilities::full();

    // Subscribe to specific topics.
    match dispatch_session_rpc_line(
        r#"{"jsonrpc":"2.0","id":1,"method":"ai.subscribe","params":{"topics":["window","focus"]}}"#,
        &mut caps,
        &mut backend,
    ) {
        SessionRpcOutcome::Subscribed { topics, reply } => {
            assert!(reply.error.is_none());
            assert_eq!(topics.len(), 2);
            assert!(topics.contains(&EventTopic::Window));
            assert!(topics.contains(&EventTopic::Focus));
        }
        other => panic!("expected Subscribed, got {other:?}"),
    }

    // wait_for_window with include_existing: true immediately resolves against existing nvim.
    match dispatch_session_rpc_line(
        r#"{"jsonrpc":"2.0","id":2,"method":"ai.wait_for_window","params":{"app_id":"nvim","include_existing":true,"timeout_ms":500}}"#,
        &mut caps,
        &mut backend,
    ) {
        SessionRpcOutcome::Reply(resp) => {
            let res: WaitResult = serde_json::from_value(resp.result.unwrap()).unwrap();
            assert!(res.matched);
            assert!(res.from_existing);
            assert!(!res.timed_out);
            assert_eq!(res.window.unwrap().app_id, "nvim");
        }
        other => panic!("expected immediate Reply, got {other:?}"),
    }

    // wait_for_window with non-matching filter arms a server-side wait trigger.
    match dispatch_session_rpc_line(
        r#"{"jsonrpc":"2.0","id":3,"method":"ai.wait_for_window","params":{"app_id":"firefox","timeout_ms":250}}"#,
        &mut caps,
        &mut backend,
    ) {
        SessionRpcOutcome::ArmWait {
            is_window_wait,
            filter,
            timeout_ms,
            ..
        } => {
            assert!(is_window_wait);
            assert_eq!(filter.app_id.as_deref(), Some("firefox"));
            assert_eq!(timeout_ms, 250);
        }
        other => panic!("expected ArmWait, got {other:?}"),
    }
}

#[test]
fn preview_layout_cancel_and_commit_over_rpc() {
    let mut backend = MockBackend::new();
    let mut caps = AgentCapabilities::full();
    let orig_r1 = backend.wm.window_rect(WindowId(1)).unwrap();

    // Preview via commands: non-destructive!
    let r = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":1,"method":"ai.preview_layout","params":{"commands":"layout splitv","label":"try-vertical"}}"#,
        &mut caps,
        &mut backend,
    )
    .unwrap();
    let prev: LayoutPreviewResult = serde_json::from_value(r.result.unwrap()).unwrap();
    assert!(prev.active);
    assert_eq!(prev.composition_mode, "layout_preview");
    assert_eq!(prev.label, "try-vertical");
    assert!(prev.diff.changed);
    assert_eq!(backend.wm.window_rect(WindowId(1)).unwrap(), orig_r1);
    assert_eq!(backend.wm.history.undo_depth(), 0);

    // Cancel preview leaves WM untouched.
    let r = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":2,"method":"ai.cancel_preview","params":{}}"#,
        &mut caps,
        &mut backend,
    )
    .unwrap();
    let cancel: PreviewCancelResult = serde_json::from_value(r.result.unwrap()).unwrap();
    assert!(cancel.cancelled);
    assert_eq!(cancel.composition_mode, "normal");
    assert_eq!(backend.wm.window_rect(WindowId(1)).unwrap(), orig_r1);

    // Preview via arrange_workspace spec and commit atomically.
    let r = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":3,"method":"ai.preview_layout","params":{"layout":"splitv","label":"commit-vertical"}}"#,
        &mut caps,
        &mut backend,
    )
    .unwrap();
    assert!(r.error.is_none());

    let r = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":4,"method":"ai.commit_preview","params":{}}"#,
        &mut caps,
        &mut backend,
    )
    .unwrap();
    let commit: PreviewCommitResult = serde_json::from_value(r.result.unwrap()).unwrap();
    assert!(commit.committed);
    assert_eq!(commit.composition_mode, "normal");
    assert!(commit.checkpoint_id.is_some());
    assert_ne!(backend.wm.window_rect(WindowId(1)).unwrap(), orig_r1);
    assert_eq!(backend.wm.history.undo_depth(), 1);
}

#[test]
fn scoped_tokens_audit_journal_revocation_and_solve_layout_over_rpc() {
    let mut backend = MockBackend::new();
    let mut admin = backend.sessions.register_session(backend.clock_ms);

    // Create an agent workspace with 2 windows while human windows 1 & 2 stay on workspace "1".
    let (alpha_ws, _) = backend
        .wm
        .create_agent_workspace("agent:alpha", "alpha", Size::new(1000.0, 600.0))
        .unwrap();
    let (a1, _) = backend
        .wm
        .open_window_on_workspace(alpha_ws, "alpha-main", "code")
        .unwrap();
    let (a2, _) = backend
        .wm
        .open_window_on_workspace(alpha_ws, "alpha-ref", "docs")
        .unwrap();

    // Admin mints scoped token for alpha locked to `agent:alpha`.
    let mint_resp = match dispatch_session_rpc_with_identity_line(
        r#"{"jsonrpc":"2.0","id":1,"method":"ai.mint_token","params":{"agent_id":"alpha","allowed_workspaces":["agent:alpha"],"ttl_ms":60000}}"#,
        &mut admin,
        &mut backend,
    ) {
        SessionRpcOutcome::Reply(r) => r,
        other => panic!("expected reply, got {other:?}"),
    };
    let minted: MintedTokenResult = serde_json::from_value(mint_resp.result.unwrap()).unwrap();
    assert_eq!(minted.agent_id, "alpha");

    // Second connection authenticates with alpha's token.
    let mut alpha = backend.sessions.register_session(backend.clock_ms);
    let auth_line = format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"ai.authenticate","params":{{"token":"{}"}}}}"#,
        minted.token
    );
    let auth_resp =
        match dispatch_session_rpc_with_identity_line(&auth_line, &mut alpha, &mut backend) {
            SessionRpcOutcome::Reply(r) => r,
            other => panic!("expected reply, got {other:?}"),
        };
    assert!(auth_resp.error.is_none());
    assert_eq!(alpha.agent_id, "alpha");
    assert!(!alpha.is_admin);

    // Alpha can capture its own window a1, and get_desktop only reveals agent:alpha.
    let cap_ok = match dispatch_session_rpc_with_identity_line(
        &format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"poise.capture_window","params":{{"window_id":{}}}}}"#,
            a1.raw()
        ),
        &mut alpha,
        &mut backend,
    ) {
        SessionRpcOutcome::Reply(r) => r,
        other => panic!("expected reply, got {other:?}"),
    };
    assert!(cap_ok.error.is_none());

    let desk_alpha = match dispatch_session_rpc_with_identity_line(
        r#"{"jsonrpc":"2.0","id":4,"method":"poise.get_desktop","params":{}}"#,
        &mut alpha,
        &mut backend,
    ) {
        SessionRpcOutcome::Reply(r) => r,
        other => panic!("expected reply, got {other:?}"),
    };
    let snap: SemanticDesktopSnapshot = serde_json::from_value(desk_alpha.result.unwrap()).unwrap();
    assert!(snap.windows.iter().all(|w| w.workspace == "agent:alpha"));
    assert!(snap.workspaces.iter().all(|w| w.name == "agent:alpha"));

    // Alpha attempting to capture human window 1 (workspace "1") is DENIED!
    let cap_denied = match dispatch_session_rpc_with_identity_line(
        r#"{"jsonrpc":"2.0","id":5,"method":"poise.capture_window","params":{"window_id":1}}"#,
        &mut alpha,
        &mut backend,
    ) {
        SessionRpcOutcome::Reply(r) => r,
        other => panic!("expected reply, got {other:?}"),
    };
    assert_eq!(cap_denied.error.unwrap().code, ERR_PERMISSION_DENIED);

    // Alpha runs ai.solve_layout (dry_run then live) inside agent:alpha!
    let solve_dry_line = format!(
        r#"{{"jsonrpc":"2.0","id":6,"method":"ai.solve_layout","params":{{"workspace":"agent:alpha","dry_run":true,"constraints":[{{"window_id":{},"role":"primary","weight":2.0}},{{"window_id":{},"role":"reference","weight":0.7,"pinned_edge":"right"}}]}}}}"#,
        a1.raw(),
        a2.raw()
    );
    let dry_resp =
        match dispatch_session_rpc_with_identity_line(&solve_dry_line, &mut alpha, &mut backend) {
            SessionRpcOutcome::Reply(r) => r,
            other => panic!("expected reply, got {other:?}"),
        };
    let dry_res: SolveLayoutResult = serde_json::from_value(dry_resp.result.unwrap()).unwrap();
    assert!(dry_res.dry_run);
    assert_eq!(dry_res.solved.placements.len(), 2);

    let solve_live_line = format!(
        r#"{{"jsonrpc":"2.0","id":7,"method":"ai.solve_layout","params":{{"workspace":"agent:alpha","constraints":[{{"window_id":{},"role":"primary","weight":2.0}},{{"window_id":{},"role":"reference","weight":0.7,"pinned_edge":"right"}}]}}}}"#,
        a1.raw(),
        a2.raw()
    );
    let live_resp =
        match dispatch_session_rpc_with_identity_line(&solve_live_line, &mut alpha, &mut backend) {
            SessionRpcOutcome::Reply(r) => r,
            other => panic!("expected reply, got {other:?}"),
        };
    let live_res: SolveLayoutResult = serde_json::from_value(live_resp.result.unwrap()).unwrap();
    assert!(!live_res.dry_run);
    assert!(live_res.checkpoint_id.is_some());

    // Admin revokes alpha's token live -> alpha's very next RPC is rejected immediately!
    let rev_line = format!(
        r#"{{"jsonrpc":"2.0","id":8,"method":"ai.revoke_token","params":{{"token_id":"{}"}}}}"#,
        minted.token_id
    );
    let rev_resp =
        match dispatch_session_rpc_with_identity_line(&rev_line, &mut admin, &mut backend) {
            SessionRpcOutcome::Reply(r) => r,
            other => panic!("expected reply, got {other:?}"),
        };
    let rev_res: RevokeTokenResult = serde_json::from_value(rev_resp.result.unwrap()).unwrap();
    assert!(rev_res.revoked);

    let after_revoke = match dispatch_session_rpc_with_identity_line(
        r#"{"jsonrpc":"2.0","id":9,"method":"poise.get_desktop","params":{}}"#,
        &mut alpha,
        &mut backend,
    ) {
        SessionRpcOutcome::Reply(r) => r,
        other => panic!("expected reply, got {other:?}"),
    };
    assert_eq!(after_revoke.error.unwrap().code, ERR_PERMISSION_DENIED);

    // Admin inspects ai.audit_log and verifies Allowed, DryRun, and Denied entries!
    let audit_resp = match dispatch_session_rpc_with_identity_line(
        r#"{"jsonrpc":"2.0","id":10,"method":"ai.audit_log","params":{"agent_id":"alpha"}}"#,
        &mut admin,
        &mut backend,
    ) {
        SessionRpcOutcome::Reply(r) => r,
        other => panic!("expected reply, got {other:?}"),
    };
    let audit: AuditLogResult = serde_json::from_value(audit_resp.result.unwrap()).unwrap();
    assert!(
        audit
            .entries
            .iter()
            .any(|e| e.method == "poise.capture_window" && e.outcome == AuditOutcome::Denied),
        "expected denied capture_window in audit log: {:?}",
        audit.entries
    );
    assert!(
        audit
            .entries
            .iter()
            .any(|e| e.method == "ai.solve_layout" && e.outcome == AuditOutcome::DryRun),
        "expected dry_run solve_layout in audit log: {:?}",
        audit.entries
    );
    assert!(
        audit
            .entries
            .iter()
            .any(|e| e.method == "poise.get_desktop" && e.outcome == AuditOutcome::Denied),
        "expected post-revoke denied get_desktop in audit log: {:?}",
        audit.entries
    );
}

#[test]
fn virtual_input_enforces_capability_workspace_scope_and_audit_log() {
    let mut backend = MockBackend::new();
    let mut admin = backend.sessions.register_session(backend.clock_ms);

    let (runner_ws, _) = backend
        .wm
        .create_agent_workspace("agent:runner", "runner", Size::new(1024.0, 768.0))
        .unwrap();
    let (agent_win, _) = backend
        .wm
        .open_window_on_workspace(runner_ws, "runner-app", "agent.app")
        .unwrap();

    // 1. Default minted token has inject_input = false!
    let default_mint = match dispatch_session_rpc_with_identity_line(
        r#"{"jsonrpc":"2.0","id":1,"method":"ai.mint_token","params":{"agent_id":"no-input","allowed_workspaces":["agent:runner"]}}"#,
        &mut admin,
        &mut backend,
    ) {
        SessionRpcOutcome::Reply(r) => r,
        other => panic!("expected reply, got {other:?}"),
    };
    let tok_no_input: MintedTokenResult =
        serde_json::from_value(default_mint.result.unwrap()).unwrap();
    assert!(!tok_no_input.capabilities.inject_input);

    // 2. Explicit opt-in token has inject_input = true scoped to agent:runner.
    let opt_in_mint = match dispatch_session_rpc_with_identity_line(
        r#"{"jsonrpc":"2.0","id":2,"method":"ai.mint_token","params":{"agent_id":"runner","allowed_workspaces":["agent:runner"],"inject_input":true}}"#,
        &mut admin,
        &mut backend,
    ) {
        SessionRpcOutcome::Reply(r) => r,
        other => panic!("expected reply, got {other:?}"),
    };
    let tok_runner: MintedTokenResult =
        serde_json::from_value(opt_in_mint.result.unwrap()).unwrap();
    assert!(tok_runner.capabilities.inject_input);

    // Authenticate both sessions.
    let mut s_no_input = backend.sessions.register_session(backend.clock_ms);
    let _ = dispatch_session_rpc_with_identity_line(
        &format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"ai.authenticate","params":{{"token":"{}"}}}}"#,
            tok_no_input.token
        ),
        &mut s_no_input,
        &mut backend,
    );
    let mut s_runner = backend.sessions.register_session(backend.clock_ms);
    let _ = dispatch_session_rpc_with_identity_line(
        &format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"ai.authenticate","params":{{"token":"{}"}}}}"#,
            tok_runner.token
        ),
        &mut s_runner,
        &mut backend,
    );

    // Token without inject_input is DENIED even on its own workspace.
    let denied_cap = match dispatch_session_rpc_with_identity_line(
        &format!(
            r#"{{"jsonrpc":"2.0","id":5,"method":"ai.click_window","params":{{"window_id":{},"x":10.0,"y":20.0}}}}"#,
            agent_win.raw()
        ),
        &mut s_no_input,
        &mut backend,
    ) {
        SessionRpcOutcome::Reply(r) => r,
        other => panic!("expected reply, got {other:?}"),
    };
    assert_eq!(denied_cap.error.unwrap().code, ERR_PERMISSION_DENIED);

    // Token with inject_input targeting human window 1 (workspace "1") is DENIED.
    let denied_scope = match dispatch_session_rpc_with_identity_line(
        r#"{"jsonrpc":"2.0","id":6,"method":"ai.click_window","params":{"window_id":1,"x":5.0,"y":5.0}}"#,
        &mut s_runner,
        &mut backend,
    ) {
        SessionRpcOutcome::Reply(r) => r,
        other => panic!("expected reply, got {other:?}"),
    };
    assert_eq!(denied_scope.error.unwrap().code, ERR_PERMISSION_DENIED);

    // Token with inject_input targeting agent_win on agent:runner SUCCEEDS for all 4 RPCs.
    for (req_id, line) in [
        (
            7,
            format!(
                r#"{{"jsonrpc":"2.0","id":7,"method":"ai.click_window","params":{{"window_id":{},"x":42.5,"y":18.0,"button":"right","action":"click"}}}}"#,
                agent_win.raw()
            ),
        ),
        (
            8,
            format!(
                r#"{{"jsonrpc":"2.0","id":8,"method":"ai.scroll_window","params":{{"window_id":{},"x":42.5,"y":18.0,"dx":0.0,"dy":-15.0}}}}"#,
                agent_win.raw()
            ),
        ),
        (
            9,
            format!(
                r#"{{"jsonrpc":"2.0","id":9,"method":"ai.send_key","params":{{"window_id":{},"key":"Return","modifiers":["ctrl"],"action":"tap"}}}}"#,
                agent_win.raw()
            ),
        ),
        (
            10,
            format!(
                r#"{{"jsonrpc":"2.0","id":10,"method":"ai.type_text","params":{{"window_id":{},"text":"Ok!"}}}}"#,
                agent_win.raw()
            ),
        ),
    ] {
        let resp = match dispatch_session_rpc_with_identity_line(&line, &mut s_runner, &mut backend)
        {
            SessionRpcOutcome::Reply(r) => r,
            other => panic!("expected reply for id {req_id}, got {other:?}"),
        };
        assert!(
            resp.error.is_none(),
            "req {req_id} failed: {:?}",
            resp.error
        );
        let res: VirtualInputResult = serde_json::from_value(resp.result.unwrap()).unwrap();
        assert_eq!(res.window_id, agent_win.raw());
        assert_eq!(res.workspace.as_deref(), Some("agent:runner"));
        assert!(!res.focus_stolen);
    }
    assert_eq!(backend.injected_inputs.len(), 4);

    // Audit journal recorded both Denied and Allowed entries with window_id + workspace + method.
    let denied = backend.audit.query(
        &AuditQueryParams {
            outcome: Some(AuditOutcome::Denied),
            ..AuditQueryParams::default()
        },
        None,
    );
    assert!(denied.entries.iter().any(|e| {
        e.agent_id == "no-input"
            && e.method == "ai.click_window"
            && e.workspace.as_deref() == Some("agent:runner")
            && e.windows == vec![agent_win.raw()]
    }));
    assert!(denied.entries.iter().any(|e| {
        e.agent_id == "runner"
            && e.method == "ai.click_window"
            && e.workspace.as_deref() == Some("1")
            && e.windows == vec![1]
    }));
}

#[test]
fn workflow_preflight_atomic_denial_and_runtime_rollback() {
    use crate::workflow::{WorkflowStep, WorkflowStepStatus};

    let mut backend = MockBackend::new();
    let (w_agent, _) = backend.wm.open_window("agent-runner", "foot");
    let ws_id = backend
        .wm
        .create_agent_workspace("agent:wf", "wf-bot", Size::new(1000.0, 700.0))
        .unwrap()
        .0;
    let _ = backend
        .wm
        .open_window_on_workspace(ws_id, "existing-agent", "foot");

    // 1. Scoped session WITHOUT inject_input attempts an atomic workflow containing click_window:
    //    MUST reject in pre-flight with ZERO partial side effects (workspace agent:new NOT created)
    //    and record AuditOutcome::Denied in AuditJournal!
    let mut s_no_input = SessionIdentity {
        session_id: 42,
        agent_id: "limited-bot".to_string(),
        token_id: None,
        preset: None,
        is_admin: false,
        capabilities: AgentCapabilities::scoped_default()
            .with_allowed_workspaces(vec!["agent:wf".into(), "agent:new".into()]),
        connected_at_ms: 1000,
    };
    let bad_plan = WorkflowPlan {
        name: Some("unauthorized-wf".into()),
        atomic: true,
        rollback_on_error: true,
        steps: vec![
            WorkflowStep::CreateAgentWorkspace {
                name: "agent:new".into(),
                owner: Some("limited-bot".into()),
                width: Some(800.0),
                height: Some(600.0),
            },
            WorkflowStep::ClickWindow {
                window_id: 4,
                x: 10.0,
                y: 10.0,
                button: VirtualPointerButton::Left,
                action: PointerAction::Click,
            },
        ],
    };
    let req_bad = JsonRpcRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(json!(1)),
        method: "ai.run_workflow".to_string(),
        params: serde_json::to_value(&bad_plan).unwrap(),
    };
    let resp_bad = match dispatch_session_rpc_with_identity(&req_bad, &mut s_no_input, &mut backend)
    {
        SessionRpcOutcome::Reply(r) => r,
        other => panic!("expected reply, got {other:?}"),
    };
    assert_eq!(resp_bad.error.unwrap().code, ERR_PERMISSION_DENIED);
    assert!(
        backend.wm.find_workspace_by_name("agent:new").is_none(),
        "atomic pre-flight rejection must leave ZERO side effects"
    );
    let denied = backend.audit.query(
        &AuditQueryParams {
            agent_id: Some("limited-bot".into()),
            outcome: Some(AuditOutcome::Denied),
            ..AuditQueryParams::default()
        },
        None,
    );
    assert_eq!(denied.entries.len(), 1);
    assert_eq!(denied.entries[0].method, "ai.run_workflow");

    // 2. Runtime failure mid-workflow with rollback_on_error=true restores prior WmState cleanly!
    let mut admin = SessionIdentity::local_admin(1, 1000);
    let failing_plan = WorkflowPlan {
        name: Some("rollback-wf".into()),
        atomic: true,
        rollback_on_error: true,
        steps: vec![
            WorkflowStep::CreateAgentWorkspace {
                name: "agent:temp-rollback".into(),
                owner: Some("admin".into()),
                width: Some(900.0),
                height: Some(600.0),
            },
            WorkflowStep::AnnotateWindow {
                window_id: w_agent.raw(),
                badge: Some("TEMP".into()),
                status: Some("working".into()),
                owner: Some("admin".into()),
                tags: None,
                clear: false,
            },
            WorkflowStep::CaptureWindow {
                window_id: 999_999,
                max_width: None,
                include_png: true,
            },
            WorkflowStep::PeekWorkspace {
                workspace: Some("agent:temp-rollback".into()),
                style: Some("pip".into()),
            },
        ],
    };
    let req_fail = JsonRpcRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(json!(2)),
        method: "ai.run_workflow".to_string(),
        params: serde_json::to_value(&failing_plan).unwrap(),
    };
    let resp_fail = match dispatch_session_rpc_with_identity(&req_fail, &mut admin, &mut backend) {
        SessionRpcOutcome::Reply(r) => r,
        other => panic!("expected reply, got {other:?}"),
    };
    assert!(resp_fail.error.is_none());
    let report: WorkflowRunReport = serde_json::from_value(resp_fail.result.unwrap()).unwrap();
    assert!(!report.succeeded);
    assert!(report.rolled_back);
    assert_eq!(report.steps[0].status, WorkflowStepStatus::Ok);
    assert_eq!(report.steps[1].status, WorkflowStepStatus::Ok);
    assert_eq!(report.steps[2].status, WorkflowStepStatus::Failed);
    assert_eq!(report.steps[3].status, WorkflowStepStatus::Skipped);
    // Verify rollback completely removed agent:temp-rollback and restored annotation!
    assert!(
        backend
            .wm
            .find_workspace_by_name("agent:temp-rollback")
            .is_none()
    );
    assert!(backend.wm.window_annotation(w_agent).unwrap().is_empty());

    // 3. Full happy-path workflow executes atomically and returns captures!
    let ok_plan = WorkflowPlan {
        name: Some("e2e-happy".into()),
        atomic: true,
        rollback_on_error: true,
        steps: vec![
            WorkflowStep::CreateAgentWorkspace {
                name: "agent:run".into(),
                owner: Some("claude".into()),
                width: Some(1200.0),
                height: Some(720.0),
            },
            WorkflowStep::AssignWindow {
                window_id: w_agent.raw(),
                workspace: "agent:run".into(),
            },
            WorkflowStep::SolveLayout {
                workspace: Some("agent:run".into()),
                constraints: vec![PaneConstraint::new(w_agent, PaneRole::Primary)],
                gap: Some(6.0),
                label: None,
            },
            WorkflowStep::AnnotateWindow {
                window_id: w_agent.raw(),
                badge: Some("BOT".into()),
                status: Some("working".into()),
                owner: Some("claude".into()),
                tags: None,
                clear: false,
            },
            WorkflowStep::ClickWindow {
                window_id: w_agent.raw(),
                x: 24.0,
                y: 36.0,
                button: VirtualPointerButton::Left,
                action: PointerAction::Click,
            },
            WorkflowStep::TypeText {
                window_id: w_agent.raw(),
                text: "hi".into(),
            },
            WorkflowStep::CaptureWindow {
                window_id: w_agent.raw(),
                max_width: None,
                include_png: true,
            },
        ],
    };
    let req_ok = JsonRpcRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(json!(3)),
        method: "ai.run_workflow".to_string(),
        params: serde_json::to_value(&ok_plan).unwrap(),
    };
    let resp_ok = match dispatch_session_rpc_with_identity(&req_ok, &mut admin, &mut backend) {
        SessionRpcOutcome::Reply(r) => r,
        other => panic!("expected reply, got {other:?}"),
    };
    assert!(resp_ok.error.is_none());
    let ok_report: WorkflowRunReport = serde_json::from_value(resp_ok.result.unwrap()).unwrap();
    assert!(ok_report.succeeded);
    assert!(!ok_report.rolled_back);
    assert_eq!(ok_report.completed_steps, 7);
    assert_eq!(ok_report.captures.len(), 1);
    assert!(ok_report.captures[0].png_base64.is_some());
}
