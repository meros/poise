use poise_wm::{WindowId, WmCommand, WmState};
use serde_json::{Value, json};

use super::super::dispatch::check_commands_workspace_scope;
use super::super::*;
use super::MockBackend;
use crate::approval::{ApprovalQueuedResult, ApprovalResolveResult, ApprovalStatus};
use crate::audit::{AuditOutcome, AuditQueryParams};
use crate::capabilities::{AgentCapabilities, Capability};
use crate::config_bundle::ConfigFormat;
use crate::focus_guard::FocusGuardStatus;
use crate::intent::{CommandPaletteResult, CompileIntentResult};
use crate::session::{MintedTokenResult, SessionIdentity};
use crate::telemetry::DesktopTelemetrySnapshot;
use crate::timeline::{
    TimelineDiffResult, TimelineListResult, TimelineMarkResult, TimelineRestoreResult,
    TimelineScrubResult,
};

#[test]
fn desktop_profiles_and_agent_hud_over_rpc() {
    let mut backend = MockBackend::new();
    let mut caps = AgentCapabilities::full();

    let list_r = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":1,"method":"ai.list_profiles","params":{}}"#,
        &mut caps,
        &mut backend,
    )
    .unwrap();
    let list: ProfileListResult = serde_json::from_value(list_r.result.unwrap()).unwrap();
    assert_eq!(list.count, 3);

    let save_r = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":2,"method":"ai.save_profile","params":{"name":"custom-focus"}}"#,
        &mut caps,
        &mut backend,
    )
    .unwrap();
    let saved: ProfileSaveResult = serde_json::from_value(save_r.result.unwrap()).unwrap();
    assert_eq!(saved.profile.name, "custom-focus");

    let preview_r = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":3,"method":"ai.apply_profile","params":{"name":"deep-code","preview":true}}"#,
        &mut caps,
        &mut backend,
    )
    .unwrap();
    let prev: ProfileApplyResult = serde_json::from_value(preview_r.result.unwrap()).unwrap();
    assert!(prev.preview);
    assert_eq!(prev.composition_mode.as_deref(), Some("layout_preview"));

    let del_builtin = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":4,"method":"ai.delete_profile","params":{"name":"deep-code"}}"#,
        &mut caps,
        &mut backend,
    )
    .unwrap();
    assert!(del_builtin.error.is_some());

    let del_custom = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":5,"method":"ai.delete_profile","params":{"name":"custom-focus"}}"#,
        &mut caps,
        &mut backend,
    )
    .unwrap();
    let del: ProfileDeleteResult = serde_json::from_value(del_custom.result.unwrap()).unwrap();
    assert!(del.deleted);

    let hud_r = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":6,"method":"ai.toggle_agent_hud","params":{"enabled":true}}"#,
        &mut caps,
        &mut backend,
    )
    .unwrap();
    let hud: AgentHudResult = serde_json::from_value(hud_r.result.unwrap()).unwrap();
    assert!(hud.active);
    assert_eq!(hud.composition_mode, "agent_hud");
}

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

#[test]
fn semantic_rules_conditional_capture_visual_wait_and_config_roundtrip() {
    let mut backend = MockBackend::new();
    let mut admin_caps = AgentCapabilities::full();

    // 1. Add semantic rule via RPC and verify it is listed & audited.
    let add_r = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":1,"method":"ai.add_rule","params":{"id":"agent-web","matcher":{"app_id_glob":"agent-*","initial_only":true},"action":{"assign_workspace":"agent:web","auto_create_agent_workspace":true,"focus_policy":"no_focus","annotation":{"status":"working"}}}}"#,
        &mut admin_caps,
        &mut backend,
    )
    .unwrap();
    assert!(add_r.error.is_none(), "add_rule error: {:?}", add_r.error);
    let added: RuleAddResult = serde_json::from_value(add_r.result.unwrap()).unwrap();
    assert_eq!(added.rule.id, "agent-web");

    // Workspace-scoped agent cannot add rules targeting another workspace or global rules.
    let mut scoped_caps =
        AgentCapabilities::scoped_default().with_allowed_workspaces(vec!["agent:alpha".into()]);
    let denied_ws = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":2,"method":"ai.add_rule","params":{"id":"escape","matcher":{"app_id_glob":"*"},"action":{"assign_workspace":"1"}}}"#,
        &mut scoped_caps,
        &mut backend,
    )
    .unwrap();
    assert_eq!(denied_ws.error.unwrap().code, ERR_PERMISSION_DENIED);

    let denied_rm = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":3,"method":"ai.remove_rule","params":{"id":"agent-web"}}"#,
        &mut scoped_caps,
        &mut backend,
    )
    .unwrap();
    assert_eq!(denied_rm.error.unwrap().code, ERR_PERMISSION_DENIED);

    // 2. Conditional capture short-circuits when `if_changed_since_hash` matches.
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

    // 3. `ai.wait_for_visual_change` arms `SessionRpcOutcome::ArmVisualWait`.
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

    // 4. Save custom profile + export TOML -> clear -> import -> verify restored.
    let _ = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":7,"method":"ai.save_profile","params":{"name":"my-saved"}}"#,
        &mut admin_caps,
        &mut backend,
    )
    .unwrap();

    let exp_r = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":8,"method":"ai.export_config","params":{"format":"toml"}}"#,
        &mut admin_caps,
        &mut backend,
    )
    .unwrap();
    let exported: ConfigExportResult = serde_json::from_value(exp_r.result.unwrap()).unwrap();
    assert_eq!(exported.format, ConfigFormat::Toml);
    assert_eq!(exported.rule_count, 1);
    assert_eq!(exported.profile_count, 1);

    let _ = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":9,"method":"ai.remove_rule","params":{"id":"agent-web"}}"#,
        &mut admin_caps,
        &mut backend,
    )
    .unwrap();
    let _ = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":10,"method":"ai.delete_profile","params":{"name":"my-saved"}}"#,
        &mut admin_caps,
        &mut backend,
    )
    .unwrap();
    assert_eq!(backend.semantic_rules.len(), 0);

    let imp_r = dispatch_rpc_line(
        &serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "ai.import_config",
            "params": {
                "content": exported.encoded,
                "format": "toml",
                "replace": true,
            }
        }))
        .unwrap(),
        &mut admin_caps,
        &mut backend,
    )
    .unwrap();
    let imported: ConfigImportResult = serde_json::from_value(imp_r.result.unwrap()).unwrap();
    assert!(imported.replaced);
    assert_eq!(imported.imported_rules, 1);
    assert_eq!(imported.imported_profiles, 1);
    assert_eq!(backend.semantic_rules.len(), 1);
    assert!(backend.profiles.get("my-saved").is_some());
}

#[test]
fn v04_m4_timeline_rpcs_scrub_and_telemetry_work_end_to_end() {
    let mut backend = MockBackend::new();
    let mut admin_caps = AgentCapabilities::full();
    let r1_init = backend.wm.window_rect(WindowId(1)).unwrap();

    // 1. Mark initial keyframe, mutate layout, mark second keyframe.
    let m1_resp = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":1,"method":"ai.timeline_mark","params":{"label":"before-splitv"}}"#,
        &mut admin_caps,
        &mut backend,
    )
    .unwrap();
    let m1: TimelineMarkResult = serde_json::from_value(m1_resp.result.unwrap()).unwrap();
    assert_eq!(m1.keyframe.label, "mark:before-splitv");

    let _ = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":2,"method":"poise.run_commands","params":{"commands":"layout splitv; [con_id=1] focus"}}"#,
        &mut admin_caps,
        &mut backend,
    )
    .unwrap();
    let r1_splitv = backend.wm.window_rect(WindowId(1)).unwrap();
    assert_ne!(r1_init, r1_splitv);

    let m2_resp = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":3,"method":"ai.timeline_mark","params":{"label":"after-splitv"}}"#,
        &mut admin_caps,
        &mut backend,
    )
    .unwrap();
    let m2: TimelineMarkResult = serde_json::from_value(m2_resp.result.unwrap()).unwrap();

    // 2. List & diff keyframes without mutating live state.
    let list_resp = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":4,"method":"ai.timeline_list","params":{}}"#,
        &mut admin_caps,
        &mut backend,
    )
    .unwrap();
    let listed: TimelineListResult = serde_json::from_value(list_resp.result.unwrap()).unwrap();
    assert!(listed.keyframes.len() >= 3);

    let diff_resp = dispatch_rpc_line(
        &serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "ai.timeline_diff",
            "params": { "from_seq": m1.keyframe.seq, "to_seq": m2.keyframe.seq }
        }))
        .unwrap(),
        &mut admin_caps,
        &mut backend,
    )
    .unwrap();
    let diff_res: TimelineDiffResult = serde_json::from_value(diff_resp.result.unwrap()).unwrap();
    assert!(diff_res.diff.changed);
    assert_eq!(diff_res.diff.window_changes.len(), 2);

    // 3. Dry-run & preview restore leave WM untouched; live restore + undo reverses cleanly.
    let dry_resp = dispatch_rpc_line(
        &serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "ai.timeline_restore",
            "params": { "seq": m1.keyframe.seq, "dry_run": true }
        }))
        .unwrap(),
        &mut admin_caps,
        &mut backend,
    )
    .unwrap();
    let dry_res: TimelineRestoreResult = serde_json::from_value(dry_resp.result.unwrap()).unwrap();
    assert!(dry_res.dry_run);
    assert!(!dry_res.restored);
    assert_eq!(backend.wm.window_rect(WindowId(1)).unwrap(), r1_splitv);

    let prev_resp = dispatch_rpc_line(
        &serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "ai.timeline_restore",
            "params": { "seq": m1.keyframe.seq, "preview": true }
        }))
        .unwrap(),
        &mut admin_caps,
        &mut backend,
    )
    .unwrap();
    let prev_res: TimelineRestoreResult =
        serde_json::from_value(prev_resp.result.unwrap()).unwrap();
    assert!(prev_res.preview);
    assert_eq!(prev_res.composition_mode.as_deref(), Some("layout_preview"));
    assert_eq!(backend.wm.window_rect(WindowId(1)).unwrap(), r1_splitv);

    let live_resp = dispatch_rpc_line(
        &serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "ai.timeline_restore",
            "params": { "seq": m1.keyframe.seq }
        }))
        .unwrap(),
        &mut admin_caps,
        &mut backend,
    )
    .unwrap();
    let live_res: TimelineRestoreResult =
        serde_json::from_value(live_resp.result.unwrap()).unwrap();
    assert!(live_res.restored);
    assert!(live_res.checkpoint_id.is_some());
    assert_eq!(backend.wm.window_rect(WindowId(1)).unwrap(), r1_init);

    // 4. Scrub timeline toggle & telemetry check (including capture_window dhash64 cache hit).
    let scrub_resp = dispatch_rpc_line(
        &serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "ai.scrub_timeline",
            "params": { "enabled": true, "seq": m1.keyframe.seq }
        }))
        .unwrap(),
        &mut admin_caps,
        &mut backend,
    )
    .unwrap();
    let scrub: TimelineScrubResult = serde_json::from_value(scrub_resp.result.unwrap()).unwrap();
    assert!(scrub.active);
    assert_eq!(scrub.composition_mode, "timeline_scrub");
    assert_eq!(
        scrub.selected_keyframe.as_ref().map(|k| k.seq),
        Some(m1.keyframe.seq)
    );

    let cap1_resp = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":10,"method":"ai.capture_window","params":{"window_id":1}}"#,
        &mut admin_caps,
        &mut backend,
    )
    .unwrap();
    let cap1: WindowCaptureResult = serde_json::from_value(cap1_resp.result.unwrap()).unwrap();
    assert!(!cap1.unchanged);

    let cap2_resp = dispatch_rpc_line(
        &serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "ai.capture_window",
            "params": { "window_id": 1, "if_changed_since_hash": cap1.dhash64 }
        }))
        .unwrap(),
        &mut admin_caps,
        &mut backend,
    )
    .unwrap();
    let cap2: WindowCaptureResult = serde_json::from_value(cap2_resp.result.unwrap()).unwrap();
    assert!(cap2.unchanged);

    let tel_resp = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":12,"method":"ai.get_telemetry","params":{}}"#,
        &mut admin_caps,
        &mut backend,
    )
    .unwrap();
    let tel: DesktopTelemetrySnapshot = serde_json::from_value(tel_resp.result.unwrap()).unwrap();
    assert_eq!(tel.compositor.active_outputs, 1);
    assert_eq!(tel.compositor.active_windows, 2);
    assert_eq!(tel.ai.capture_window_total, 2);
    assert_eq!(tel.ai.capture_window_cache_hits, 1);
    assert!(tel.ai.total_rpc_calls >= 11);
    assert_eq!(tel.ai.dry_run_calls, 1);
}

#[test]
fn compile_intent_enforces_capabilities_preview_execute_audit_and_telemetry() {
    let mut backend = MockBackend::new();
    let mut admin_caps = AgentCapabilities::full();

    let orig_editor = backend.wm.window_rect(WindowId(1)).unwrap();
    let orig_term = backend.wm.window_rect(WindowId(2)).unwrap();

    // 1. Dry-run spatial intent -> compiles + returns LayoutDiff, zero mutation, logged as DryRun.
    let dry_resp = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":1,"method":"ai.compile_intent","params":{"text":"put terminal left 60% and editor right","dry_run":true}}"#,
        &mut admin_caps,
        &mut backend,
    )
    .unwrap();
    let dry: CompileIntentResult = serde_json::from_value(dry_resp.result.unwrap()).unwrap();
    assert!(dry.dry_run);
    assert!(!dry.executed);
    assert!(dry.diff.is_some());
    assert_eq!(dry.compiled.matched_windows, vec![2, 1]);
    assert_eq!(backend.wm.window_rect(WindowId(1)).unwrap(), orig_editor);
    assert_eq!(backend.wm.window_rect(WindowId(2)).unwrap(), orig_term);

    // 2. Preview spatial intent -> activates LayoutPreviewMode with zero mutation.
    let prev_resp = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":2,"method":"ai.compile_intent","params":{"text":"put terminal left 60% and editor right","preview":true}}"#,
        &mut admin_caps,
        &mut backend,
    )
    .unwrap();
    let prev: CompileIntentResult = serde_json::from_value(prev_resp.result.unwrap()).unwrap();
    assert!(prev.preview);
    assert!(!prev.executed);
    assert_eq!(prev.composition_mode.as_deref(), Some("layout_preview"));
    assert!(backend.preview.is_some());
    assert_eq!(backend.wm.window_rect(WindowId(2)).unwrap(), orig_term);

    // 3. Execute live -> mutates geometry to 60%/40% with undo checkpoint!
    let exec_resp = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":3,"method":"ai.compile_intent","params":{"text":"put terminal left 60% and editor right","execute":true}}"#,
        &mut admin_caps,
        &mut backend,
    )
    .unwrap();
    let exec: CompileIntentResult = serde_json::from_value(exec_resp.result.unwrap()).unwrap();
    assert!(exec.executed);
    assert!(exec.checkpoint_id.is_some());
    let new_term = backend.wm.window_rect(WindowId(2)).unwrap();
    let new_editor = backend.wm.window_rect(WindowId(1)).unwrap();
    assert!(new_term.x < new_editor.x);
    assert!(
        new_term.w > new_editor.w * 1.35,
        "expected ~60/40 split, got term={new_term:?}, editor={new_editor:?}"
    );

    // 4. Undo intent restores original geometry!
    let undo_resp = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":4,"method":"ai.compile_intent","params":{"text":"undo"}}"#,
        &mut admin_caps,
        &mut backend,
    )
    .unwrap();
    let undo: CompileIntentResult = serde_json::from_value(undo_resp.result.unwrap()).unwrap();
    assert!(undo.executed);
    assert_eq!(backend.wm.window_rect(WindowId(1)).unwrap(), orig_editor);
    assert_eq!(backend.wm.window_rect(WindowId(2)).unwrap(), orig_term);

    // 5. Read-only capability session MUST be denied mutating intents!
    let mut ro_caps = AgentCapabilities::read_only();
    let denied = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":5,"method":"ai.compile_intent","params":{"text":"tag terminal working"}}"#,
        &mut ro_caps,
        &mut backend,
    )
    .unwrap();
    assert_eq!(denied.error.unwrap().code, ERR_PERMISSION_DENIED);

    // 6. Toggle command palette RPC works cleanly.
    let pal_resp = dispatch_rpc_line(
        r#"{"jsonrpc":"2.0","id":6,"method":"ai.toggle_command_palette","params":{"enabled":true,"initial_query":"apply profile deep-code"}}"#,
        &mut admin_caps,
        &mut backend,
    )
    .unwrap();
    let pal: CommandPaletteResult = serde_json::from_value(pal_resp.result.unwrap()).unwrap();
    assert!(pal.active);
    assert_eq!(pal.composition_mode, "command_palette");
    assert_eq!(pal.query, "apply profile deep-code");

    // 7. Verify AuditJournal & Telemetry counters recorded all calls accurately.
    let tel = backend.telemetry.snapshot(2_000, &backend.wm, 0);
    assert_eq!(tel.ai.intents_compiled, 4);
    assert_eq!(tel.ai.intents_executed, 2);
    let audit_all = backend.audit.query(&AuditQueryParams::default(), None);
    assert!(
        audit_all
            .entries
            .iter()
            .any(|e| e.method == "ai.compile_intent" && e.outcome == AuditOutcome::DryRun)
    );
    assert!(
        audit_all
            .entries
            .iter()
            .any(|e| e.method == "ai.compile_intent" && e.outcome == AuditOutcome::Denied)
    );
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

    // 5. Focus Guard blocks focused-window rearrangement during human cooldown.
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
    let solve_req = JsonRpcRequest {
        jsonrpc: JSONRPC_VERSION.into(),
        id: Some(json!(7)),
        method: "ai.solve_layout".into(),
        params: json!({ "workspace": "1" }),
    };
    let SessionRpcOutcome::Reply(solve_resp) =
        dispatch_session_rpc_with_identity(&solve_req, &mut admin, &mut backend)
    else {
        panic!("expected reply");
    };
    assert_eq!(solve_resp.error.unwrap().code, ERR_PERMISSION_DENIED);
}
