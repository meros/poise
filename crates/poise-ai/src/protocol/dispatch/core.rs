//! Core session, auth, snapshot, capture, window/command and history RPCs.

use poise_wm::{AgentAnnotation, WindowId, WmCommand, parse_sway_commands};
use serde_json::{Value, json};

use super::super::backend::AiControlBackend;
use super::super::dto::{
    AI_PROTOCOL_VERSION, AnnotateResult, AnnotateWindowParams, AuthenticateParams,
    CaptureWindowDiffParams, CaptureWindowParams, CommandInput, ERR_INVALID_PARAMS, ERR_NOT_FOUND,
    ERR_PERMISSION_DENIED, FocusWindowParams, HelloParams, HelloResult, JsonRpcRequest,
    JsonRpcResponse, ListWindowsParams, MintTokenParams, RevokeTokenParams, RunCommandsParams,
    TransactionResult,
};
use super::{
    GateDecision, check_action_gates, check_commands_capabilities, check_commands_workspace_scope,
    collect_command_capabilities, collect_diff_target_windows, enqueue_approval_request,
    governance::fetch_approved_picture, parse_params, refuse_unapproved_watching, require_cap,
    require_window_in_scope, require_workspace_scope, window_workspace_name,
};
use crate::audit::AuditQueryParams;
use crate::capabilities::{AgentCapabilities, Capability};
use crate::session::{AgentRolePreset, AuthenticateResult, SessionIdentity};
use crate::snapshot::{HistorySummary, SemanticWindow, build_history_summary};
use crate::vision::{DEFAULT_DIFF_TILE_SIZE, parse_dhash64};

pub(super) fn try_dispatch<B: AiControlBackend>(
    id: &Value,
    req: &JsonRpcRequest,
    session: &mut SessionIdentity,
    backend: &mut B,
    bypass_gates: bool,
) -> Option<Result<Value, Box<JsonRpcResponse>>> {
    if !matches!(
        req.method.as_str(),
        "poise.hello"
            | "ai.hello"
            | "ai.mint_token"
            | "poise.mint_token"
            | "ai.authenticate"
            | "poise.authenticate"
            | "ai.revoke_token"
            | "poise.revoke_token"
            | "ai.list_sessions"
            | "poise.list_sessions"
            | "ai.audit_log"
            | "poise.audit_log"
            | "poise.get_desktop"
            | "poise.list_windows"
            | "poise.get_history"
            | "poise.capture_window"
            | "ai.capture_window"
            | "ai.capture_window_diff"
            | "poise.capture_window_diff"
            | "poise.focus_window"
            | "ai.focus_window"
            | "poise.run_commands"
            | "ai.run_commands"
            | "poise.undo"
            | "ai.undo"
            | "poise.redo"
            | "ai.redo"
            | "poise.annotate_window"
            | "ai.annotate_window"
    ) {
        return None;
    }
    Some(dispatch(id, req, session, backend, bypass_gates))
}

/// A right that cannot wait for a yes must not look as if it did.
fn check_can_wait(id: &Value, caps: &AgentCapabilities) -> Result<(), Box<JsonRpcResponse>> {
    let cannot = (caps.require_approval_for.iter()).find(|cap| !cap.can_wait_for_approval());
    cannot.map_or(Ok(()), |cap| {
        Err(Box::new(JsonRpcResponse::err(
            id.clone(),
            ERR_INVALID_PARAMS,
            format!(
                "`{}` cannot wait for approval; only arrange_windows, spawn, inject_input and \
                 capture_window can. Leave the right out instead",
                cap.as_str()
            ),
        )))
    })
}

#[allow(clippy::too_many_lines)]
fn dispatch<B: AiControlBackend>(
    id: &Value,
    req: &JsonRpcRequest,
    session: &mut SessionIdentity,
    backend: &mut B,
    bypass_gates: bool,
) -> Result<Value, Box<JsonRpcResponse>> {
    let caps = &session.capabilities;
    match req.method.as_str() {
        "poise.hello" | "ai.hello" => {
            let params: HelloParams = parse_params(id, &req.params)?;
            if let Some(requested) = params.capabilities {
                check_can_wait(id, &requested)?;
                session.capabilities = session.capabilities.attenuate(requested);
            }
            let updated_caps = session.capabilities.clone();
            backend.session_registry_mut().update_session(session);
            Ok(json!(HelloResult {
                protocol_version: AI_PROTOCOL_VERSION.to_string(),
                capabilities: updated_caps,
            }))
        }
        "ai.mint_token" | "poise.mint_token" => {
            if !session.can_administer_tokens() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_PERMISSION_DENIED,
                    "only unrestricted local admin sessions may mint agent tokens",
                )));
            }
            let params: MintTokenParams = parse_params(id, &req.params)?;
            let now_ms = backend.now_ms();
            let parsed_preset = match params.preset.as_deref() {
                None => None,
                Some(raw) => Some(AgentRolePreset::parse(raw).ok_or_else(|| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_INVALID_PARAMS,
                        format!(
                            "unknown role preset `{raw}` (expected one of: observer, layout_copilot, sandboxed_runner, supervised_operator, admin)"
                        ),
                    ))
                })?),
            };
            let mut base_caps = match (parsed_preset, params.capabilities) {
                (Some(preset), Some(explicit)) => preset.capabilities().attenuate(explicit),
                (Some(preset), None) => preset.capabilities(),
                (None, Some(explicit)) => explicit,
                (None, None) => AgentCapabilities::scoped_default(),
            };
            if let Some(inject_input) = params.inject_input {
                if parsed_preset.is_some() {
                    if !inject_input {
                        base_caps.inject_input = false;
                    }
                } else {
                    base_caps.inject_input = inject_input;
                }
            }
            if let Some(require_approval_for) = params.require_approval_for {
                base_caps = base_caps.with_require_approval_for(require_approval_for);
            }
            check_can_wait(id, &base_caps)?;
            let minted = backend
                .session_registry_mut()
                .mint_token_with_preset(
                    params.agent_id,
                    parsed_preset,
                    base_caps,
                    params.allowed_workspaces,
                    params.ttl_ms,
                    now_ms,
                )
                .map_err(|msg| {
                    Box::new(JsonRpcResponse::err(id.clone(), ERR_INVALID_PARAMS, msg))
                })?;
            Ok(json!(minted))
        }
        "ai.authenticate" | "poise.authenticate" => {
            let params: AuthenticateParams = parse_params(id, &req.params)?;
            let now_ms = backend.now_ms();
            let (agent_id, token_id, preset, tok_caps, expires_at_ms) = {
                let tok = backend
                    .session_registry()
                    .authenticate(&params.token, now_ms)
                    .map_err(|msg| {
                        Box::new(JsonRpcResponse::err(id.clone(), ERR_PERMISSION_DENIED, msg))
                    })?;
                (
                    tok.agent_id.clone(),
                    tok.token_id.clone(),
                    tok.preset,
                    tok.capabilities.clone(),
                    tok.expires_at_ms,
                )
            };
            session.agent_id = agent_id.clone();
            session.token_id = Some(token_id.clone());
            session.preset = preset;
            session.is_admin =
                preset == Some(AgentRolePreset::Admin) && tok_caps.allowed_workspaces.is_none();
            session.capabilities = tok_caps.clone();
            backend.session_registry_mut().update_session(session);
            Ok(json!(AuthenticateResult {
                authenticated: true,
                agent_id,
                token_id,
                preset,
                capabilities: tok_caps,
                expires_at_ms,
            }))
        }
        "ai.revoke_token" | "poise.revoke_token" => {
            if !session.can_administer_tokens() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_PERMISSION_DENIED,
                    "only unrestricted local admin sessions may revoke agent tokens",
                )));
            }
            let params: RevokeTokenParams = parse_params(id, &req.params)?;
            let now_ms = backend.now_ms();
            let res = backend
                .session_registry_mut()
                .revoke_token(&params.token_id, now_ms);
            Ok(json!(res))
        }
        "ai.list_sessions" | "poise.list_sessions" => {
            require_cap(id, &session.capabilities, Capability::ReadTree)?;
            let now_ms = backend.now_ms();
            let res = backend.session_registry().list_sessions(session, now_ms);
            Ok(json!(res))
        }
        "ai.audit_log" | "poise.audit_log" => {
            require_cap(id, &session.capabilities, Capability::ReadTree)?;
            let params: AuditQueryParams = parse_params(id, &req.params)?;
            let restrict = if session.can_administer_tokens() {
                None
            } else {
                Some(session.agent_id.as_str())
            };
            let res = backend.audit_journal().query(&params, restrict);
            Ok(json!(res))
        }
        "poise.get_desktop" => {
            require_cap(id, caps, Capability::ReadTree)?;
            let mut snap = backend.snapshot();
            if caps.allowed_workspaces.is_some() {
                snap.workspaces.retain(|w| caps.allows_workspace(&w.name));
                snap.windows.retain(|w| caps.allows_workspace(&w.workspace));
                if let Some(active) = &snap.active_workspace
                    && !caps.allows_workspace(active)
                {
                    snap.active_workspace = None;
                }
                if let Some(fw) = snap.focused_window
                    && !snap.windows.iter().any(|w| w.id == fw)
                {
                    snap.focused_window = None;
                }
            }
            Ok(json!(snap))
        }
        "poise.list_windows" => {
            require_cap(id, caps, Capability::ReadTree)?;
            let params: ListWindowsParams = parse_params(id, &req.params)?;
            if let Some(ws) = params.workspace.as_deref() {
                require_workspace_scope(id, caps, ws)?;
            }
            let snap = backend.snapshot();
            let filtered: Vec<SemanticWindow> = snap
                .windows
                .into_iter()
                .filter(|w| caps.allows_workspace(&w.workspace))
                .filter(|w| {
                    params
                        .workspace
                        .as_deref()
                        .is_none_or(|ws| w.workspace == ws)
                })
                .filter(|w| {
                    params
                        .app_id
                        .as_deref()
                        .is_none_or(|a| w.app_id == a || w.app_id.contains(a))
                })
                .collect();
            Ok(json!(filtered))
        }
        "poise.get_history" => {
            require_cap(id, caps, Capability::ReadTree)?;
            let summary: HistorySummary = build_history_summary(backend.wm());
            Ok(json!(summary))
        }
        "poise.capture_window" | "ai.capture_window" => {
            require_cap(id, caps, Capability::CaptureWindow)?;
            let params: CaptureWindowParams = parse_params(id, &req.params)?;
            require_window_in_scope(id, caps, backend.wm(), WindowId(params.window_id))?;
            if let Some(approval_id) = &params.approval_id {
                return fetch_approved_picture(id, session, backend, approval_id, params.window_id);
            }
            let if_changed_hash = match params.if_changed_since_hash.as_deref() {
                None => None,
                Some(raw) => Some(parse_dhash64(raw).map_err(|msg| {
                    Box::new(JsonRpcResponse::err(id.clone(), ERR_INVALID_PARAMS, msg))
                })?),
            };
            // Not past the focus guard: a picture changes nothing for the owner.
            if !bypass_gates && caps.requires_approval(Capability::CaptureWindow) {
                let win = WindowId(params.window_id);
                if !backend.wm().window_to_node.contains_key(&win) {
                    return Err(Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_NOT_FOUND,
                        format!("window {} not found", params.window_id),
                    )));
                }
                let workspace = window_workspace_name(backend.wm(), win);
                let queued = enqueue_approval_request(
                    req,
                    session,
                    backend,
                    format!("Take a picture of window #{}", params.window_id),
                    workspace,
                    vec![win],
                    Some(
                        "taken when the owner says yes; call again with this approval_id to get it"
                            .to_string(),
                    ),
                );
                return Ok(json!(queued));
            }
            let cap = backend
                .capture_window_with_options(
                    session.session_id,
                    WindowId(params.window_id),
                    params.max_width,
                    if_changed_hash,
                )
                .map_err(|e| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        e.rpc_code(),
                        e.to_string(),
                    ))
                })?;
            Ok(json!(cap))
        }
        "ai.capture_window_diff" | "poise.capture_window_diff" => {
            require_cap(id, caps, Capability::CaptureWindow)?;
            refuse_unapproved_watching(id, caps)?;
            let params: CaptureWindowDiffParams = parse_params(id, &req.params)?;
            require_window_in_scope(id, caps, backend.wm(), WindowId(params.window_id))?;
            let include_png = params.include_png.unwrap_or(true);
            let tile_size = params.tile_size.unwrap_or(DEFAULT_DIFF_TILE_SIZE).max(1);
            let res = backend
                .capture_window_diff(
                    session.session_id,
                    WindowId(params.window_id),
                    params.max_width,
                    include_png,
                    tile_size,
                )
                .map_err(|e| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        e.rpc_code(),
                        e.to_string(),
                    ))
                })?;
            Ok(json!(res))
        }
        "poise.focus_window" | "ai.focus_window" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let params: FocusWindowParams = parse_params(id, &req.params)?;
            let win = WindowId(params.window_id);
            if !backend.wm().window_to_node.contains_key(&win) {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_NOT_FOUND,
                    format!("window {} not found", params.window_id),
                )));
            }
            require_window_in_scope(id, caps, backend.wm(), win)?;
            let ws_name = window_workspace_name(backend.wm(), win);
            let mut guard_windows = vec![win];
            if let Some(fw) = backend.wm().focused_window()
                && fw != win
            {
                guard_windows.push(fw);
            }
            if let GateDecision::Queued(queued) = check_action_gates(
                id,
                req,
                session,
                backend,
                bypass_gates,
                &[Capability::ArrangeWindows],
                ws_name,
                &guard_windows,
                vec![win],
                format!("Focus window #{}", params.window_id),
            )? {
                return Ok(json!(queued));
            }
            let res = backend
                .apply_transaction(
                    format!("focus_window:{}", params.window_id),
                    vec![WmCommand::FocusWindow(win)],
                )
                .map_err(|e| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        e.rpc_code(),
                        e.to_string(),
                    ))
                })?;
            Ok(json!(res))
        }
        "poise.run_commands" | "ai.run_commands" => {
            let params: RunCommandsParams = parse_params(id, &req.params)?;
            let joined = match params.commands {
                CommandInput::Single(s) => s,
                CommandInput::List(list) => list.join("; "),
            };
            let cmds = parse_sway_commands(&joined).map_err(|e| {
                Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_INVALID_PARAMS,
                    format!("command parse error: {e}"),
                ))
            })?;
            check_commands_capabilities(id, session, &cmds, bypass_gates)?;
            check_commands_workspace_scope(id, caps, backend.wm(), &cmds)?;
            let label = params
                .label
                .unwrap_or_else(|| format!("run_commands:{}", cmds.len()));
            if params.dry_run {
                let preview = backend.wm().preview_commands(&cmds);
                Ok(json!(TransactionResult {
                    label,
                    dry_run: true,
                    applied_commands: cmds.len() - preview.failures.len(),
                    checkpoint_id: None,
                    diff: preview.diff,
                    failures: preview.failures.into_iter().map(Into::into).collect(),
                }))
            } else {
                let (target_ws, target_wins) = collect_diff_target_windows(backend.wm(), &cmds);
                let req_caps = collect_command_capabilities(&cmds);
                if let GateDecision::Queued(queued) = check_action_gates(
                    id,
                    req,
                    session,
                    backend,
                    bypass_gates,
                    &req_caps,
                    target_ws,
                    &target_wins,
                    target_wins.clone(),
                    format!("Run commands: {joined}"),
                )? {
                    return Ok(json!(queued));
                }
                let res = backend.apply_transaction(label, cmds).map_err(|e| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        e.rpc_code(),
                        e.to_string(),
                    ))
                })?;
                Ok(json!(res))
            }
        }
        "poise.undo" | "ai.undo" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            if caps.allowed_workspaces.is_some() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_PERMISSION_DENIED,
                    "global undo is disabled for workspace-scoped sessions",
                )));
            }
            // What it changes is not known before, so it counts as on a protected workspace.
            let protected = backend.focus_guard().protected_workspaces.first().cloned();
            if let GateDecision::Queued(queued) = check_action_gates(
                id,
                req,
                session,
                backend,
                bypass_gates,
                &[Capability::ArrangeWindows],
                protected,
                &[],
                Vec::new(),
                "Take back the last layout change".to_string(),
            )? {
                return Ok(json!(queued));
            }
            Ok(json!(backend.undo()))
        }
        "poise.redo" | "ai.redo" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            if caps.allowed_workspaces.is_some() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_PERMISSION_DENIED,
                    "global redo is disabled for workspace-scoped sessions",
                )));
            }
            // What it changes is not known before, so it counts as on a protected workspace.
            let protected = backend.focus_guard().protected_workspaces.first().cloned();
            if let GateDecision::Queued(queued) = check_action_gates(
                id,
                req,
                session,
                backend,
                bypass_gates,
                &[Capability::ArrangeWindows],
                protected,
                &[],
                Vec::new(),
                "Do the layout change again that was taken back".to_string(),
            )? {
                return Ok(json!(queued));
            }
            Ok(json!(backend.redo()))
        }
        "poise.annotate_window" | "ai.annotate_window" => {
            require_cap(id, caps, Capability::Annotate)?;
            let params: AnnotateWindowParams = parse_params(id, &req.params)?;
            let win = WindowId(params.window_id);
            let Some(existing) = backend.wm().window_annotation(win).cloned() else {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_NOT_FOUND,
                    format!("window {} not found", params.window_id),
                )));
            };
            require_window_in_scope(id, caps, backend.wm(), win)?;
            let next = if params.clear {
                AgentAnnotation::default()
            } else {
                let mut merged = existing;
                if params.badge.is_some() {
                    merged.badge = params.badge;
                }
                if params.status.is_some() {
                    merged.status = params.status;
                }
                if params.owner.is_some() {
                    merged.owner = params.owner;
                }
                if let Some(tags) = params.tags {
                    for (k, v) in tags {
                        merged.tags.insert(k, v);
                    }
                }
                merged
            };
            let _ = backend
                .apply_transaction(
                    format!("annotate_window:{}", params.window_id),
                    vec![WmCommand::AnnotateWindow {
                        window: win,
                        annotation: next.clone(),
                    }],
                )
                .map_err(|e| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        e.rpc_code(),
                        e.to_string(),
                    ))
                })?;
            Ok(json!(AnnotateResult {
                window_id: params.window_id,
                annotations: next,
            }))
        }
        _ => unreachable!("guarded by try_dispatch"),
    }
}
