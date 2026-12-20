//! JSON-RPC 2.0 session dispatcher, capability/scope checks, approval gates, and domain routing.

mod core;
mod input_workflow;
mod intent;
mod overlays_governance;
mod rules_timeline;
mod workspaces;

use poise_math::Rect;
use poise_wm::{WindowId, WmCommand, WmState};
use serde::Deserialize;
use serde_json::{Value, json};

use super::backend::AiControlBackend;
use super::dto::{
    ERR_INVALID_PARAMS, ERR_INVALID_REQUEST, ERR_METHOD_NOT_FOUND, ERR_NOT_FOUND, ERR_PARSE,
    ERR_PERMISSION_DENIED, JSONRPC_VERSION, JsonRpcRequest, JsonRpcResponse, SessionRpcOutcome,
    VisualChangeWaitResult, WaitForVisualChangeParams,
};
use crate::approval::{ApprovalQueuedResult, ApprovalStatus};
use crate::audit::AuditOutcome;
use crate::capabilities::{AgentCapabilities, Capability};
use crate::events::{
    EventTopic, SubscribeParams, SubscribeResult, WaitForEventParams, WaitForWindowParams,
    WaitResult,
};
use crate::focus_guard::FocusGuardVerdict;
use crate::session::SessionIdentity;
use crate::vision::{
    DEFAULT_DIFF_TILE_SIZE, VisualDiff, dhash_hamming_distance, format_dhash64, parse_dhash64,
};

pub(super) fn require_cap(
    id: &Value,
    caps: &AgentCapabilities,
    cap: Capability,
) -> Result<(), Box<JsonRpcResponse>> {
    caps.require(cap)
        .map_err(|msg| Box::new(JsonRpcResponse::err(id.clone(), ERR_PERMISSION_DENIED, msg)))
}

pub(super) fn require_workspace_scope(
    id: &Value,
    caps: &AgentCapabilities,
    workspace: &str,
) -> Result<(), Box<JsonRpcResponse>> {
    caps.require_workspace(workspace)
        .map_err(|msg| Box::new(JsonRpcResponse::err(id.clone(), ERR_PERMISSION_DENIED, msg)))
}

pub(in crate::protocol) fn window_workspace_name(wm: &WmState, win: WindowId) -> Option<String> {
    let ws_id = wm.window_workspace(win)?;
    wm.workspaces.get(&ws_id).map(|w| w.name.clone())
}

pub(super) fn require_window_in_scope(
    id: &Value,
    caps: &AgentCapabilities,
    wm: &WmState,
    win: WindowId,
) -> Result<(), Box<JsonRpcResponse>> {
    if caps.allowed_workspaces.is_none() {
        return Ok(());
    }
    if let Some(ws_name) = window_workspace_name(wm, win) {
        require_workspace_scope(id, caps, &ws_name)?;
    }
    Ok(())
}

pub(in crate::protocol) fn check_commands_workspace_scope(
    id: &Value,
    caps: &AgentCapabilities,
    wm: &WmState,
    commands: &[WmCommand],
) -> Result<(), Box<JsonRpcResponse>> {
    if caps.allowed_workspaces.is_none() {
        return Ok(());
    }
    for mut cmd in commands {
        let mut selected = false;
        while let WmCommand::WithCriteria { inner, .. } = cmd {
            (cmd, selected) = (inner.as_ref(), true);
        }
        match cmd {
            WmCommand::FocusWorkspace(ws)
            | WmCommand::FocusWorkspaceNumber(ws)
            | WmCommand::MoveToWorkspace(ws)
            | WmCommand::MoveToWorkspaceNumber(ws)
            | WmCommand::CreateAgentWorkspace { name: ws, .. }
            | WmCommand::DestroyAgentWorkspace { name: ws } => {
                require_workspace_scope(id, caps, ws)?;
            }
            WmCommand::AssignWindowToWorkspace { window, workspace } => {
                require_window_in_scope(id, caps, wm, *window)?;
                require_workspace_scope(id, caps, workspace)?;
            }
            WmCommand::ApplyLayoutTree { workspace, root } => {
                require_workspace_scope(id, caps, workspace)?;
                if let Some(tree) = root {
                    for win in tree.window_ids() {
                        require_window_in_scope(id, caps, wm, win)?;
                    }
                }
            }
            WmCommand::FocusWindow(win)
            | WmCommand::CloseWindow(win)
            | WmCommand::AnnotateWindow { window: win, .. } => {
                require_window_in_scope(id, caps, wm, *win)?;
            }
            WmCommand::RenameWorkspace {
                old,
                old_is_number,
                new,
            } => {
                let numbered = old
                    .as_deref()
                    .filter(|_| *old_is_number)
                    .and_then(poise_wm::parse_workspace_num)
                    .and_then(|n| wm.workspaces.values().find(|w| w.num == Some(n)))
                    .map(|w| &w.name);
                if let Some(old_name) = numbered.or(old.as_ref()) {
                    require_workspace_scope(id, caps, old_name)?;
                } else if let Some(active) = wm
                    .active_workspace_id()
                    .and_then(|wid| wm.workspaces.get(&wid))
                {
                    require_workspace_scope(id, caps, &active.name)?;
                }
                require_workspace_scope(id, caps, new)?;
            }
            WmCommand::WithCriteria { .. } | WmCommand::Nop(_) | WmCommand::Exec(_) => {}
            // Ends the whole session, so it is never inside a workspace scope.
            WmCommand::Exit => {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_PERMISSION_DENIED,
                    "`exit` ends the session and is not allowed for a workspace-scoped agent",
                )));
            }
            // Criteria say what this acts on; the preview below shows which workspaces that is.
            _ if selected => {}
            _ => {
                // Commands operating on the currently focused window/workspace must stay in scope.
                if let Some(focused) = wm.focused_window() {
                    require_window_in_scope(id, caps, wm, focused)?;
                } else if let Some(active) = wm
                    .active_workspace_id()
                    .and_then(|wid| wm.workspaces.get(&wid))
                {
                    require_workspace_scope(id, caps, &active.name)?;
                }
            }
        }
    }

    // What the commands really do decides: any container can be selected with criteria, marks,
    // directions or swaps, whatever is focused.
    for workspace in &wm.preview_commands(commands).touched_workspaces {
        require_workspace_scope(id, caps, workspace)?;
    }
    Ok(())
}

pub(super) fn parse_params<T: for<'de> Deserialize<'de>>(
    id: &Value,
    params: &Value,
) -> Result<T, Box<JsonRpcResponse>> {
    let value = if params.is_null() {
        json!({})
    } else {
        params.clone()
    };
    serde_json::from_value(value).map_err(|err| {
        Box::new(JsonRpcResponse::err(
            id.clone(),
            ERR_INVALID_PARAMS,
            format!("invalid params: {err}"),
        ))
    })
}

pub(super) fn check_commands_capabilities(
    id: &Value,
    caps: &AgentCapabilities,
    commands: &[WmCommand],
) -> Result<(), Box<JsonRpcResponse>> {
    require_cap(id, caps, Capability::ArrangeWindows)?;
    for cmd in commands {
        match cmd {
            WmCommand::Exec(_) => require_cap(id, caps, Capability::Spawn)?,
            WmCommand::AnnotateWindow { .. } => require_cap(id, caps, Capability::Annotate)?,
            WmCommand::WithCriteria { inner, .. } => {
                check_commands_capabilities(id, caps, std::slice::from_ref(inner.as_ref()))?;
            }
            _ => {}
        }
    }
    Ok(())
}

fn extract_audit_context(
    method: &str,
    params: &Value,
    wm: &WmState,
) -> (Option<String>, Vec<u64>, bool) {
    let mut windows = Vec::new();
    if let Some(wid) = params.get("window_id").and_then(Value::as_u64) {
        windows.push(wid);
    }
    if let Some(tw) = params.get("target_window").and_then(Value::as_u64) {
        windows.push(tw);
    }
    if let Some(fw) = params.get("focus_window").and_then(Value::as_u64) {
        windows.push(fw);
    }
    if let Some(arr) = params.get("windows").and_then(Value::as_array) {
        for item in arr {
            if let Some(w) = item.as_u64() {
                windows.push(w);
            }
        }
    }
    if let Some(arr) = params.get("constraints").and_then(Value::as_array) {
        for item in arr {
            if let Some(w) = item.get("window_id").and_then(Value::as_u64) {
                windows.push(w);
            }
        }
    }
    if let Some(steps) = params.get("steps").and_then(Value::as_array) {
        for step in steps {
            if let Some(w) = step.get("window_id").and_then(Value::as_u64) {
                windows.push(w);
            }
            if let Some(tw) = step.get("target_window").and_then(Value::as_u64) {
                windows.push(tw);
            }
            if let Some(callouts) = step.get("callouts").and_then(Value::as_array) {
                for c in callouts {
                    if let Some(w) = c.get("window_id").and_then(Value::as_u64) {
                        windows.push(w);
                    }
                }
            }
            if let Some(spot) = step.get("spotlight") {
                if let Some(fws) = spot.get("focus_windows").and_then(Value::as_array) {
                    for w in fws {
                        if let Some(id) = w.as_u64() {
                            windows.push(id);
                        }
                    }
                }
                if let Some(frs) = spot.get("focus_regions").and_then(Value::as_array) {
                    for pair in frs {
                        if let Some(id) = pair.get(0).and_then(Value::as_u64) {
                            windows.push(id);
                        }
                    }
                }
            }
        }
    }
    if let Some(callouts) = params.get("callouts").and_then(Value::as_array) {
        for c in callouts {
            if let Some(w) = c.get("window_id").and_then(Value::as_u64) {
                windows.push(w);
            }
        }
    }
    if let Some(fws) = params.get("focus_windows").and_then(Value::as_array) {
        for w in fws {
            if let Some(id) = w.as_u64() {
                windows.push(id);
            }
        }
    }
    if let Some(frs) = params.get("focus_regions").and_then(Value::as_array) {
        for pair in frs {
            if let Some(id) = pair.get(0).and_then(Value::as_u64) {
                windows.push(id);
            }
        }
    }

    let workspace = params
        .get("workspace")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .or_else(|| {
            if matches!(
                method,
                "ai.create_agent_workspace"
                    | "poise.create_agent_workspace"
                    | "ai.destroy_agent_workspace"
                    | "poise.destroy_agent_workspace"
            ) {
                params
                    .get("name")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
            } else {
                None
            }
        })
        .or_else(|| {
            params
                .get("filter")
                .and_then(|f| f.get("workspace"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        })
        .or_else(|| {
            params
                .get("action")
                .and_then(|a| a.get("assign_workspace"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        })
        .or_else(|| {
            params
                .get("assign_workspace")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        })
        .or_else(|| {
            windows
                .first()
                .and_then(|&w| window_workspace_name(wm, WindowId(w)))
        });

    let dry_run = params
        .get("dry_run")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || (matches!(method, "ai.compile_intent" | "poise.compile_intent")
            && params.get("execute").and_then(Value::as_bool) == Some(false)
            && !params
                .get("preview")
                .and_then(Value::as_bool)
                .unwrap_or(false));

    (workspace, windows, dry_run)
}

/// Dispatch one JSON-RPC 2.0 request line with full [`SessionIdentity`] enforcement, live token
/// revocation checks, and structured [`AuditJournal`] recording.
#[must_use]
pub fn dispatch_session_rpc_with_identity_line<B: AiControlBackend>(
    line: &str,
    session: &mut SessionIdentity,
    backend: &mut B,
) -> SessionRpcOutcome {
    let req: JsonRpcRequest = match serde_json::from_str(line) {
        Ok(r) => r,
        Err(err) => {
            let msg = format!("JSON parse error: {err}");
            let now = backend.now_ms();
            backend.audit_journal_mut().record(
                now,
                session.agent_id.clone(),
                session.token_id.clone(),
                "<parse_error>",
                None,
                Vec::new(),
                AuditOutcome::Failed,
                Some(msg.clone()),
            );
            backend
                .telemetry_mut()
                .record_rpc("<parse_error>", AuditOutcome::Failed);
            return SessionRpcOutcome::Reply(JsonRpcResponse::err(Value::Null, ERR_PARSE, msg));
        }
    };
    dispatch_session_rpc_with_identity(&req, session, backend)
}

/// Dispatch one parsed [`JsonRpcRequest`] with full [`SessionIdentity`] enforcement, live token
/// revocation checks, and structured [`AuditJournal`] recording.
#[must_use]
pub fn dispatch_session_rpc_with_identity<B: AiControlBackend>(
    req: &JsonRpcRequest,
    session: &mut SessionIdentity,
    backend: &mut B,
) -> SessionRpcOutcome {
    let Some(id) = req.id.clone() else {
        return SessionRpcOutcome::NoReply;
    };
    if req.jsonrpc != JSONRPC_VERSION {
        return SessionRpcOutcome::Reply(JsonRpcResponse::err(
            id,
            ERR_INVALID_REQUEST,
            "jsonrpc must be \"2.0\"",
        ));
    }

    let now_ms = backend.now_ms();
    let (mut workspace, mut windows, is_dry_run) =
        extract_audit_context(&req.method, &req.params, backend.wm());

    // Live token revocation / expiry check on every RPC for authenticated sessions.
    let is_auth_call = matches!(
        req.method.as_str(),
        "ai.authenticate" | "poise.authenticate"
    );
    if !is_auth_call
        && let Some(token_id) = session.token_id.as_deref()
        && let Err(msg) = backend
            .session_registry()
            .check_token_active(token_id, now_ms)
    {
        backend.audit_journal_mut().record(
            now_ms,
            session.agent_id.clone(),
            session.token_id.clone(),
            req.method.clone(),
            workspace,
            windows,
            AuditOutcome::Denied,
            Some(msg.clone()),
        );
        backend
            .telemetry_mut()
            .record_rpc(&req.method, AuditOutcome::Denied);
        return SessionRpcOutcome::Reply(JsonRpcResponse::err(id, ERR_PERMISSION_DENIED, msg));
    }

    backend.set_active_actor(Some(session.agent_id.clone()));

    let outcome = match req.method.as_str() {
        "ai.subscribe" | "poise.subscribe" => {
            if let Err(err) = require_cap(&id, &session.capabilities, Capability::ReadTree) {
                SessionRpcOutcome::Reply(*err)
            } else {
                match parse_params::<SubscribeParams>(&id, &req.params) {
                    Err(err) => SessionRpcOutcome::Reply(*err),
                    Ok(params) => match EventTopic::parse_list(&params.topics) {
                        Err(msg) => SessionRpcOutcome::Reply(JsonRpcResponse::err(
                            id,
                            ERR_INVALID_PARAMS,
                            msg,
                        )),
                        Ok(topics) => {
                            let list: Vec<EventTopic> = topics.iter().copied().collect();
                            let reply =
                                JsonRpcResponse::ok(id, json!(SubscribeResult { topics: list }));
                            SessionRpcOutcome::Subscribed { topics, reply }
                        }
                    },
                }
            }
        }
        "ai.unsubscribe" | "poise.unsubscribe" => {
            if let Err(err) = require_cap(&id, &session.capabilities, Capability::ReadTree) {
                SessionRpcOutcome::Reply(*err)
            } else {
                match parse_params::<SubscribeParams>(&id, &req.params) {
                    Err(err) => SessionRpcOutcome::Reply(*err),
                    Ok(params) if params.topics.is_empty() => {
                        let reply =
                            JsonRpcResponse::ok(id, json!(SubscribeResult { topics: Vec::new() }));
                        SessionRpcOutcome::Unsubscribed {
                            topics: None,
                            reply,
                        }
                    }
                    Ok(params) => match EventTopic::parse_list(&params.topics) {
                        Err(msg) => SessionRpcOutcome::Reply(JsonRpcResponse::err(
                            id,
                            ERR_INVALID_PARAMS,
                            msg,
                        )),
                        Ok(topics) => {
                            let list: Vec<EventTopic> = topics.iter().copied().collect();
                            let reply =
                                JsonRpcResponse::ok(id, json!(SubscribeResult { topics: list }));
                            SessionRpcOutcome::Unsubscribed {
                                topics: Some(topics),
                                reply,
                            }
                        }
                    },
                }
            }
        }
        "ai.wait_for_event" | "poise.wait_for_event" => {
            if let Err(err) = require_cap(&id, &session.capabilities, Capability::ReadTree) {
                SessionRpcOutcome::Reply(*err)
            } else {
                match parse_params::<WaitForEventParams>(&id, &req.params) {
                    Err(err) => SessionRpcOutcome::Reply(*err),
                    Ok(params) => {
                        if let Some(ws) = params.filter.workspace.as_deref()
                            && let Err(err) =
                                require_workspace_scope(&id, &session.capabilities, ws)
                        {
                            SessionRpcOutcome::Reply(*err)
                        } else if params.include_existing {
                            let snap = backend.snapshot();
                            if let Some(win) = snap
                                .windows
                                .into_iter()
                                .filter(|w| session.capabilities.allows_workspace(&w.workspace))
                                .find(|w| params.filter.matches_window(w))
                            {
                                SessionRpcOutcome::Reply(JsonRpcResponse::ok(
                                    id,
                                    json!(WaitResult {
                                        matched: true,
                                        timed_out: false,
                                        from_existing: true,
                                        event: None,
                                        window: Some(win),
                                    }),
                                ))
                            } else {
                                let timeout_ms =
                                    params.timeout_ms.unwrap_or(5_000).clamp(1, 300_000);
                                SessionRpcOutcome::ArmWait {
                                    id,
                                    is_window_wait: false,
                                    filter: params.filter,
                                    timeout_ms,
                                }
                            }
                        } else {
                            let timeout_ms = params.timeout_ms.unwrap_or(5_000).clamp(1, 300_000);
                            SessionRpcOutcome::ArmWait {
                                id,
                                is_window_wait: false,
                                filter: params.filter,
                                timeout_ms,
                            }
                        }
                    }
                }
            }
        }
        "ai.wait_for_window" | "poise.wait_for_window" => {
            if let Err(err) = require_cap(&id, &session.capabilities, Capability::ReadTree) {
                SessionRpcOutcome::Reply(*err)
            } else {
                match parse_params::<WaitForWindowParams>(&id, &req.params) {
                    Err(err) => SessionRpcOutcome::Reply(*err),
                    Ok(params) => {
                        if let Some(ws) = params.workspace.as_deref()
                            && let Err(err) =
                                require_workspace_scope(&id, &session.capabilities, ws)
                        {
                            SessionRpcOutcome::Reply(*err)
                        } else {
                            let filter = params.to_filter();
                            if params.include_existing {
                                let snap = backend.snapshot();
                                if let Some(win) = snap
                                    .windows
                                    .into_iter()
                                    .filter(|w| session.capabilities.allows_workspace(&w.workspace))
                                    .find(|w| filter.matches_window(w))
                                {
                                    SessionRpcOutcome::Reply(JsonRpcResponse::ok(
                                        id,
                                        json!(WaitResult {
                                            matched: true,
                                            timed_out: false,
                                            from_existing: true,
                                            event: None,
                                            window: Some(win),
                                        }),
                                    ))
                                } else {
                                    let timeout_ms =
                                        params.timeout_ms.unwrap_or(5_000).clamp(1, 300_000);
                                    SessionRpcOutcome::ArmWait {
                                        id,
                                        is_window_wait: true,
                                        filter,
                                        timeout_ms,
                                    }
                                }
                            } else {
                                let timeout_ms =
                                    params.timeout_ms.unwrap_or(5_000).clamp(1, 300_000);
                                SessionRpcOutcome::ArmWait {
                                    id,
                                    is_window_wait: true,
                                    filter,
                                    timeout_ms,
                                }
                            }
                        }
                    }
                }
            }
        }
        "ai.wait_for_visual_change" | "poise.wait_for_visual_change" => {
            if let Err(err) = require_cap(&id, &session.capabilities, Capability::CaptureWindow) {
                SessionRpcOutcome::Reply(*err)
            } else {
                match parse_params::<WaitForVisualChangeParams>(&id, &req.params) {
                    Err(err) => SessionRpcOutcome::Reply(*err),
                    Ok(params) => {
                        let win = WindowId(params.window_id);
                        if !backend.wm().window_to_node.contains_key(&win) {
                            SessionRpcOutcome::Reply(JsonRpcResponse::err(
                                id,
                                ERR_NOT_FOUND,
                                format!("window {} not found", params.window_id),
                            ))
                        } else if let Err(err) =
                            require_window_in_scope(&id, &session.capabilities, backend.wm(), win)
                        {
                            SessionRpcOutcome::Reply(*err)
                        } else {
                            let parsed_hash = match params.since_hash.as_deref() {
                                None => Ok(None),
                                Some(raw) => parse_dhash64(raw).map(Some),
                            };
                            match parsed_hash {
                                Err(msg) => SessionRpcOutcome::Reply(JsonRpcResponse::err(
                                    id,
                                    ERR_INVALID_PARAMS,
                                    msg,
                                )),
                                Ok(since_hash) => {
                                    let min_change_ratio =
                                        params.min_change_ratio.map(|r| r.clamp(0.0, 1.0));
                                    let tile_size =
                                        params.tile_size.unwrap_or(DEFAULT_DIFF_TILE_SIZE).max(1);
                                    let timeout_ms =
                                        params.timeout_ms.unwrap_or(5_000).clamp(1, 300_000);

                                    // Short-circuit immediately if `since_hash` already differs
                                    // from the window's live buffer!
                                    if let Some(expected_hash) = since_hash
                                        && let Some((live_hash, w, h)) =
                                            backend.current_window_dhash64(win)
                                        && live_hash != expected_hash
                                    {
                                        let diff = match backend.capture_window_diff(
                                            session.session_id,
                                            win,
                                            None,
                                            false,
                                            tile_size,
                                        ) {
                                            Ok(cap_diff) if cap_diff.has_previous => cap_diff.diff,
                                            _ => VisualDiff {
                                                prev_hash: format_dhash64(expected_hash),
                                                next_hash: format_dhash64(live_hash),
                                                hamming_distance: dhash_hamming_distance(
                                                    expected_hash,
                                                    live_hash,
                                                ),
                                                changed_pixel_ratio: 1.0,
                                                dirty_regions: vec![Rect::new(
                                                    0.0, 0.0, w as f32, h as f32,
                                                )],
                                                prev_width: w,
                                                prev_height: h,
                                                next_width: w,
                                                next_height: h,
                                            },
                                        };
                                        backend.telemetry_mut().record_visual_diff_wakeup();
                                        SessionRpcOutcome::Reply(JsonRpcResponse::ok(
                                            id,
                                            json!(VisualChangeWaitResult {
                                                window_id: params.window_id,
                                                changed: true,
                                                timed_out: false,
                                                dhash64: Some(format_dhash64(live_hash)),
                                                diff: Some(diff),
                                            }),
                                        ))
                                    } else {
                                        SessionRpcOutcome::ArmVisualWait {
                                            id,
                                            window_id: win,
                                            since_hash,
                                            min_change_ratio,
                                            tile_size,
                                            timeout_ms,
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        _ => match dispatch_rpc_inner(&id, req, session, backend, false) {
            Ok(val) => SessionRpcOutcome::Reply(JsonRpcResponse::ok(id, val)),
            Err(err_resp) => SessionRpcOutcome::Reply(*err_resp),
        },
    };

    backend.set_active_actor(None);

    // Record structured audit journal entry for every dispatched RPC.
    let (audit_outcome, detail) = match &outcome {
        SessionRpcOutcome::Reply(resp) => match &resp.error {
            Some(err) if err.code == ERR_PERMISSION_DENIED => {
                (AuditOutcome::Denied, Some(err.message.clone()))
            }
            Some(err) => (AuditOutcome::Failed, Some(err.message.clone())),
            None if is_dry_run => (AuditOutcome::DryRun, None),
            None if resp
                .result
                .as_ref()
                .and_then(|v| v.get("queued"))
                .and_then(Value::as_bool)
                == Some(true) =>
            {
                let summary = resp
                    .result
                    .as_ref()
                    .and_then(|v| v.get("summary"))
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                (AuditOutcome::PendingApproval, summary)
            }
            None => {
                if matches!(
                    req.method.as_str(),
                    "ai.run_workflow" | "poise.run_workflow"
                ) && resp
                    .result
                    .as_ref()
                    .and_then(|v| v.get("succeeded"))
                    .and_then(Value::as_bool)
                    == Some(false)
                {
                    (
                        AuditOutcome::Failed,
                        Some("workflow failed during execution".to_string()),
                    )
                } else {
                    (AuditOutcome::Allowed, None)
                }
            }
        },
        SessionRpcOutcome::Subscribed { .. }
        | SessionRpcOutcome::Unsubscribed { .. }
        | SessionRpcOutcome::ArmWait { .. }
        | SessionRpcOutcome::ArmVisualWait { .. } => (AuditOutcome::Allowed, None),
        SessionRpcOutcome::NoReply => return outcome,
    };

    // Enrich audit window list with windows resolved by `ai.compile_intent` or handoff RPCs.
    if let SessionRpcOutcome::Reply(resp) = &outcome
        && let Some(result) = resp.result.as_ref()
    {
        if windows.is_empty()
            && let Some(arr) = result
                .get("compiled")
                .and_then(|c| c.get("matched_windows"))
                .and_then(Value::as_array)
        {
            for item in arr {
                if let Some(w) = item.as_u64() {
                    windows.push(w);
                }
            }
        }
        if matches!(
            req.method.as_str(),
            "ai.claim_handoff"
                | "poise.claim_handoff"
                | "ai.complete_handoff"
                | "poise.complete_handoff"
        ) {
            if workspace.is_none() {
                workspace = result
                    .get("workspace")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
            }
            if windows.is_empty()
                && let Some(arr) = result.get("windows").and_then(Value::as_array)
            {
                for item in arr {
                    if let Some(w) = item.as_u64() {
                        windows.push(w);
                    }
                }
            }
        }
    }

    backend.audit_journal_mut().record(
        now_ms,
        session.agent_id.clone(),
        session.token_id.clone(),
        req.method.clone(),
        workspace,
        windows,
        audit_outcome,
        detail,
    );
    backend
        .telemetry_mut()
        .record_rpc(&req.method, audit_outcome);

    outcome
}

/// Dispatch one JSON-RPC 2.0 request line with session-level support for `ai.subscribe`,
/// `ai.unsubscribe`, `ai.wait_for_event`, and `ai.wait_for_window`.
#[must_use]
pub fn dispatch_session_rpc_line<B: AiControlBackend>(
    line: &str,
    caps: &mut AgentCapabilities,
    backend: &mut B,
) -> SessionRpcOutcome {
    let mut session = SessionIdentity::local_admin(0, backend.now_ms());
    session.capabilities = caps.clone();
    let outcome = dispatch_session_rpc_with_identity_line(line, &mut session, backend);
    *caps = session.capabilities;
    outcome
}

/// Dispatch one parsed [`JsonRpcRequest`] with session-level support for subscriptions and waits.
#[must_use]
pub fn dispatch_session_rpc<B: AiControlBackend>(
    req: &JsonRpcRequest,
    caps: &mut AgentCapabilities,
    backend: &mut B,
) -> SessionRpcOutcome {
    let mut session = SessionIdentity::local_admin(0, backend.now_ms());
    session.capabilities = caps.clone();
    let outcome = dispatch_session_rpc_with_identity(req, &mut session, backend);
    *caps = session.capabilities;
    outcome
}

/// Dispatch one JSON-RPC 2.0 request line against `backend` with per-session `caps` enforcement.
///
/// Returns `None` for JSON-RPC notifications (requests with `id: None`).
#[must_use]
pub fn dispatch_rpc_line<B: AiControlBackend>(
    line: &str,
    caps: &mut AgentCapabilities,
    backend: &mut B,
) -> Option<JsonRpcResponse> {
    match dispatch_session_rpc_line(line, caps, backend) {
        SessionRpcOutcome::Reply(resp)
        | SessionRpcOutcome::Subscribed { reply: resp, .. }
        | SessionRpcOutcome::Unsubscribed { reply: resp, .. } => Some(resp),
        SessionRpcOutcome::NoReply
        | SessionRpcOutcome::ArmWait { .. }
        | SessionRpcOutcome::ArmVisualWait { .. } => None,
    }
}

/// Dispatch one parsed [`JsonRpcRequest`] against `backend` enforcing `caps`.
#[must_use]
pub fn dispatch_rpc<B: AiControlBackend>(
    req: &JsonRpcRequest,
    caps: &mut AgentCapabilities,
    backend: &mut B,
) -> Option<JsonRpcResponse> {
    match dispatch_session_rpc(req, caps, backend) {
        SessionRpcOutcome::Reply(resp)
        | SessionRpcOutcome::Subscribed { reply: resp, .. }
        | SessionRpcOutcome::Unsubscribed { reply: resp, .. } => Some(resp),
        SessionRpcOutcome::NoReply
        | SessionRpcOutcome::ArmWait { .. }
        | SessionRpcOutcome::ArmVisualWait { .. } => None,
    }
}

pub(super) enum GateDecision {
    Proceed,
    Queued(ApprovalQueuedResult),
}

pub(super) fn expire_stale_approvals<B: AiControlBackend>(backend: &mut B) {
    let now_ms = backend.now_ms();
    let expired = backend.approval_queue_mut().expire_stale(now_ms);
    for req in expired {
        backend.restore_approval_annotations(&req.previous_annotations, &req.id);
        backend.emit_approval_event("approval.resolved", &req);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn enqueue_approval_request<B: AiControlBackend>(
    req: &JsonRpcRequest,
    session: &SessionIdentity,
    backend: &mut B,
    summary: String,
    target_workspace: Option<String>,
    annotate_windows: Vec<WindowId>,
    reason: Option<String>,
) -> ApprovalQueuedResult {
    let now_ms = backend.now_ms();
    let previous_annotations =
        backend.apply_approval_annotations(&annotate_windows, &session.agent_id);
    let target_windows: Vec<u64> = annotate_windows.iter().map(|w| w.raw()).collect();
    let params_json = serde_json::to_string(&req.params).unwrap_or_else(|_| "{}".to_string());
    let queued_req = backend.approval_queue_mut().enqueue(
        session.agent_id.clone(),
        session.token_id.clone(),
        req.method.clone(),
        params_json,
        summary.clone(),
        target_workspace,
        target_windows,
        now_ms,
        None,
        reason.clone(),
        previous_annotations,
        Some(session.capabilities.clone()),
    );
    backend.emit_approval_event("approval.requested", &queued_req);
    ApprovalQueuedResult {
        queued: true,
        approval_id: queued_req.id,
        status: ApprovalStatus::Pending.as_str().to_string(),
        summary,
        reason,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn check_action_gates<B: AiControlBackend>(
    id: &Value,
    req: &JsonRpcRequest,
    session: &SessionIdentity,
    backend: &mut B,
    bypass_gates: bool,
    required_caps: &[Capability],
    target_workspace: Option<String>,
    guard_windows: &[WindowId],
    annotate_windows: Vec<WindowId>,
    summary: String,
) -> Result<GateDecision, Box<JsonRpcResponse>> {
    if bypass_gates {
        return Ok(GateDecision::Proceed);
    }

    // 1. Human-Priority Focus Guard check.
    let now_ms = backend.now_ms();
    let focused_window = backend.wm().focused_window();
    match backend.focus_guard().check_agent_action(
        now_ms,
        focused_window,
        target_workspace.as_deref(),
        guard_windows,
    ) {
        FocusGuardVerdict::Block(reason) => {
            backend.telemetry_mut().record_focus_guard_block();
            return Err(Box::new(JsonRpcResponse::err(
                id.clone(),
                ERR_PERMISSION_DENIED,
                reason,
            )));
        }
        FocusGuardVerdict::DeferToApproval(reason) => {
            backend.telemetry_mut().record_focus_guard_deferral();
            let queued = enqueue_approval_request(
                req,
                session,
                backend,
                summary,
                target_workspace,
                annotate_windows,
                Some(reason),
            );
            return Ok(GateDecision::Queued(queued));
        }
        FocusGuardVerdict::Allow => {}
    }

    // 2. Per-capability human-in-the-loop approval gate (`require_approval_for`).
    if let Some(gated_cap) = required_caps
        .iter()
        .copied()
        .find(|cap| session.capabilities.requires_approval(*cap))
    {
        let reason = format!(
            "capability `{}` requires human-in-the-loop approval",
            gated_cap.as_str()
        );
        let queued = enqueue_approval_request(
            req,
            session,
            backend,
            summary,
            target_workspace,
            annotate_windows,
            Some(reason),
        );
        return Ok(GateDecision::Queued(queued));
    }

    Ok(GateDecision::Proceed)
}

pub(super) fn collect_diff_target_windows(
    wm: &WmState,
    commands: &[WmCommand],
) -> (Option<String>, Vec<WindowId>) {
    let diff = wm.dry_run_transaction(commands);
    let mut windows = Vec::new();
    for wc in &diff.window_changes {
        if !windows.contains(&wc.window) {
            windows.push(wc.window);
        }
    }
    if diff.focus_before != diff.focus_after {
        if let Some(fw) = diff.focus_before
            && !windows.contains(&fw)
        {
            windows.push(fw);
        }
        if let Some(fw) = diff.focus_after
            && !windows.contains(&fw)
        {
            windows.push(fw);
        }
    }
    if windows.is_empty()
        && let Some(fw) = wm.focused_window()
    {
        windows.push(fw);
    }
    let workspace = diff
        .workspace_changes
        .first()
        .and_then(|wsc| wsc.after.clone().or_else(|| wsc.before.clone()))
        .or_else(|| windows.first().and_then(|&w| window_workspace_name(wm, w)))
        .or_else(|| {
            wm.active_workspace_id()
                .and_then(|wid| wm.workspaces.get(&wid))
                .map(|w| w.name.clone())
        });
    (workspace, windows)
}

pub(super) fn collect_command_capabilities(commands: &[WmCommand]) -> Vec<Capability> {
    let mut caps = vec![Capability::ArrangeWindows];
    for cmd in commands {
        match cmd {
            WmCommand::Exec(_) => {
                if !caps.contains(&Capability::Spawn) {
                    caps.push(Capability::Spawn);
                }
            }
            WmCommand::AnnotateWindow { .. } => {
                if !caps.contains(&Capability::Annotate) {
                    caps.push(Capability::Annotate);
                }
            }
            WmCommand::WithCriteria { inner, .. } => {
                for sub in collect_command_capabilities(std::slice::from_ref(inner.as_ref())) {
                    if !caps.contains(&sub) {
                        caps.push(sub);
                    }
                }
            }
            _ => {}
        }
    }
    caps
}

pub(super) fn dispatch_rpc_inner<B: AiControlBackend>(
    id: &Value,
    req: &JsonRpcRequest,
    session: &mut SessionIdentity,
    backend: &mut B,
    bypass_gates: bool,
) -> Result<Value, Box<JsonRpcResponse>> {
    if let Some(res) = core::try_dispatch(id, req, session, backend, bypass_gates) {
        return res;
    }
    if let Some(res) = workspaces::try_dispatch(id, req, session, backend, bypass_gates) {
        return res;
    }
    if let Some(res) = input_workflow::try_dispatch(id, req, session, backend, bypass_gates) {
        return res;
    }
    if let Some(res) = rules_timeline::try_dispatch(id, req, session, backend, bypass_gates) {
        return res;
    }
    if let Some(res) = overlays_governance::try_dispatch(id, req, session, backend, bypass_gates) {
        return res;
    }
    if matches!(
        req.method.as_str(),
        "ai.compile_intent" | "poise.compile_intent"
    ) {
        return intent::dispatch_compile_intent(id, req, session, backend);
    }
    Err(Box::new(JsonRpcResponse::err(
        id.clone(),
        ERR_METHOD_NOT_FOUND,
        format!("unknown method `{}`", req.method),
    )))
}
