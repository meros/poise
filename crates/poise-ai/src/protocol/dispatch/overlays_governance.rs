//! Spatial callouts, spotlight, walkthroughs, approval queue, Focus Guard, capabilities discovery, and multi-agent handoffs.

use serde_json::{Value, json};

use super::super::backend::AiControlBackend;
use super::super::dto::{
    AI_PROTOCOL_VERSION, DescribeCapabilitiesResult, ERR_INTERNAL, ERR_INVALID_PARAMS,
    ERR_NOT_FOUND, ERR_PERMISSION_DENIED, JSONRPC_VERSION, JsonRpcRequest, JsonRpcResponse,
};
use super::{
    dispatch_rpc_inner, expire_stale_approvals, parse_params, require_cap, require_window_in_scope,
    require_workspace_scope, window_workspace_name,
};
use crate::approval::{
    ApprovalResolveResult, ApprovalStatus, ApproveRequestParams, ListApprovalsParams,
    RejectRequestParams, SetFocusGuardParams,
};
use crate::audit::AuditOutcome;
use crate::capabilities::{AgentCapabilities, Capability};
use crate::handoff::{
    ClaimHandoffParams, CompleteHandoffParams, CreateHandoffParams, HandoffError, HandoffState,
    ListHandoffsParams,
};
use crate::overlay::{
    ClearCalloutsParams, SetCalloutsParams, SetSpotlightParams, StartWalkthroughParams,
    StepWalkthroughParams, WalkthroughGuide,
};
use crate::recipe::WorkspaceRecipe;
use crate::session::{AgentRolePreset, RolePresetSummary, SessionIdentity};

pub(super) fn try_dispatch<B: AiControlBackend>(
    id: &Value,
    req: &JsonRpcRequest,
    session: &mut SessionIdentity,
    backend: &mut B,
    bypass_gates: bool,
) -> Option<Result<Value, Box<JsonRpcResponse>>> {
    if !matches!(
        req.method.as_str(),
        "ai.set_callouts"
            | "poise.set_callouts"
            | "ai.clear_callouts"
            | "poise.clear_callouts"
            | "ai.list_overlays"
            | "poise.list_overlays"
            | "ai.set_spotlight"
            | "poise.set_spotlight"
            | "ai.start_walkthrough"
            | "poise.start_walkthrough"
            | "ai.step_walkthrough"
            | "poise.step_walkthrough"
            | "ai.stop_walkthrough"
            | "poise.stop_walkthrough"
            | "ai.list_approvals"
            | "poise.list_approvals"
            | "ai.approve_request"
            | "poise.approve_request"
            | "ai.reject_request"
            | "poise.reject_request"
            | "ai.set_focus_guard"
            | "poise.set_focus_guard"
            | "ai.get_focus_guard"
            | "poise.get_focus_guard"
            | "ai.describe_capabilities"
            | "poise.describe_capabilities"
            | "ai.create_handoff"
            | "poise.create_handoff"
            | "ai.list_handoffs"
            | "poise.list_handoffs"
            | "ai.claim_handoff"
            | "poise.claim_handoff"
            | "ai.complete_handoff"
            | "poise.complete_handoff"
    ) {
        return None;
    }
    Some(dispatch(id, req, session, backend, bypass_gates))
}

#[allow(clippy::too_many_lines)]
fn dispatch<B: AiControlBackend>(
    id: &Value,
    req: &JsonRpcRequest,
    session: &mut SessionIdentity,
    backend: &mut B,
    _bypass_gates: bool,
) -> Result<Value, Box<JsonRpcResponse>> {
    let caps = &session.capabilities;
    match req.method.as_str() {
        "ai.set_callouts" | "poise.set_callouts" => {
            require_cap(id, caps, Capability::Annotate)?;
            let params: SetCalloutsParams = parse_params(id, &req.params)?;
            for c in &params.callouts {
                if c.id.trim().is_empty() {
                    return Err(Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_INVALID_PARAMS,
                        "callout `id` must not be empty",
                    )));
                }
                if !backend.wm().window_to_node.contains_key(&c.window_id) {
                    return Err(Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_NOT_FOUND,
                        format!("window {} not found", c.window_id.0),
                    )));
                }
                require_window_in_scope(id, caps, backend.wm(), c.window_id)?;
            }
            if params.replace && caps.allowed_workspaces.is_some() {
                for existing in &backend.overlay_state().callouts {
                    if backend
                        .wm()
                        .window_to_node
                        .contains_key(&existing.window_id)
                    {
                        require_window_in_scope(id, caps, backend.wm(), existing.window_id)?;
                    }
                }
            }
            match backend.set_callouts(params.callouts, params.replace) {
                Ok(res) => {
                    backend.telemetry_mut().record_overlay_update();
                    Ok(json!(res))
                }
                Err(err) => Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    err.rpc_code(),
                    err.to_string(),
                ))),
            }
        }
        "ai.clear_callouts" | "poise.clear_callouts" => {
            require_cap(id, caps, Capability::Annotate)?;
            let params: ClearCalloutsParams = parse_params(id, &req.params)?;
            if let Some(wid) = params.window_id {
                require_window_in_scope(id, caps, backend.wm(), wid)?;
            }
            if caps.allowed_workspaces.is_some() {
                for existing in &backend.overlay_state().callouts {
                    let match_win = params.window_id.is_none_or(|w| existing.window_id == w);
                    let match_id = params
                        .ids
                        .as_ref()
                        .is_none_or(|list| list.iter().any(|cid| cid == &existing.id));
                    if match_win
                        && match_id
                        && backend
                            .wm()
                            .window_to_node
                            .contains_key(&existing.window_id)
                    {
                        require_window_in_scope(id, caps, backend.wm(), existing.window_id)?;
                    }
                }
            }
            match backend.clear_callouts(params.window_id, params.ids) {
                Ok(res) => {
                    backend.telemetry_mut().record_overlay_update();
                    Ok(json!(res))
                }
                Err(err) => Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    err.rpc_code(),
                    err.to_string(),
                ))),
            }
        }
        "ai.list_overlays" | "poise.list_overlays" => {
            require_cap(id, caps, Capability::ReadTree)?;
            let mut snap = backend.list_overlays();
            if caps.allowed_workspaces.is_some() {
                let wm = backend.wm();
                snap.callouts.retain(|c| {
                    window_workspace_name(wm, c.callout.window_id)
                        .is_some_and(|ws| caps.allows_workspace(&ws))
                });
                snap.spotlight.focus_windows.retain(|&w| {
                    window_workspace_name(wm, w).is_some_and(|ws| caps.allows_workspace(&ws))
                });
                snap.spotlight.focus_regions.retain(|&(w, _)| {
                    window_workspace_name(wm, w).is_some_and(|ws| caps.allows_workspace(&ws))
                });
                snap.projected_focus_regions.retain(|r| {
                    window_workspace_name(wm, r.window_id)
                        .is_some_and(|ws| caps.allows_workspace(&ws))
                });
            }
            Ok(json!(snap))
        }
        "ai.set_spotlight" | "poise.set_spotlight" => {
            require_cap(id, caps, Capability::Annotate)?;
            let params: SetSpotlightParams = parse_params(id, &req.params)?;
            let cfg = params.into_config();
            for &wid in &cfg.focus_windows {
                if !backend.wm().window_to_node.contains_key(&wid) {
                    return Err(Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_NOT_FOUND,
                        format!("window {} not found", wid.0),
                    )));
                }
                require_window_in_scope(id, caps, backend.wm(), wid)?;
            }
            for &(wid, _) in &cfg.focus_regions {
                if !backend.wm().window_to_node.contains_key(&wid) {
                    return Err(Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_NOT_FOUND,
                        format!("window {} not found", wid.0),
                    )));
                }
                require_window_in_scope(id, caps, backend.wm(), wid)?;
            }
            if caps.allowed_workspaces.is_some()
                && cfg.focus_windows.is_empty()
                && cfg.focus_regions.is_empty()
            {
                if cfg.enabled {
                    let active_ws = backend
                        .wm()
                        .active_workspace_id()
                        .and_then(|wid| backend.wm().workspaces.get(&wid))
                        .map(|w| w.name.as_str())
                        .unwrap_or("1");
                    require_workspace_scope(id, caps, active_ws)?;
                } else {
                    // Clearing spotlight when active targets lie outside allowed workspaces is denied.
                    for wid in backend.overlay_state().spotlight.referenced_windows() {
                        if backend.wm().window_to_node.contains_key(&wid) {
                            require_window_in_scope(id, caps, backend.wm(), wid)?;
                        }
                    }
                }
            }
            match backend.set_spotlight(cfg) {
                Ok(res) => {
                    backend.telemetry_mut().record_overlay_update();
                    Ok(json!(res))
                }
                Err(err) => Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    err.rpc_code(),
                    err.to_string(),
                ))),
            }
        }
        "ai.start_walkthrough" | "poise.start_walkthrough" => {
            require_cap(id, caps, Capability::Annotate)?;
            let params: StartWalkthroughParams = parse_params(id, &req.params)?;
            let guide = WalkthroughGuide {
                id: params.id,
                title: params.title,
                steps: params.steps,
                active_step: params.active_step.unwrap_or(0),
            };
            if guide.id.trim().is_empty() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_INVALID_PARAMS,
                    "walkthrough `id` must not be empty",
                )));
            }
            if guide.steps.is_empty() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_INVALID_PARAMS,
                    "walkthrough `steps` must contain at least one step",
                )));
            }
            for step in &guide.steps {
                for c in &step.callouts {
                    if c.id.trim().is_empty() {
                        return Err(Box::new(JsonRpcResponse::err(
                            id.clone(),
                            ERR_INVALID_PARAMS,
                            "walkthrough step callout `id` must not be empty",
                        )));
                    }
                }
            }
            for wid in guide.referenced_windows() {
                if !backend.wm().window_to_node.contains_key(&wid) {
                    return Err(Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_NOT_FOUND,
                        format!("window {} not found", wid.0),
                    )));
                }
                require_window_in_scope(id, caps, backend.wm(), wid)?;
            }
            match backend.start_walkthrough(guide) {
                Ok(res) => {
                    backend.telemetry_mut().record_overlay_update();
                    backend.telemetry_mut().record_walkthrough_run();
                    Ok(json!(res))
                }
                Err(err) => Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    err.rpc_code(),
                    err.to_string(),
                ))),
            }
        }
        "ai.step_walkthrough" | "poise.step_walkthrough" => {
            require_cap(id, caps, Capability::Annotate)?;
            let params: StepWalkthroughParams = parse_params(id, &req.params)?;
            if caps.allowed_workspaces.is_some()
                && let Some(guide) = &backend.overlay_state().walkthrough
            {
                for wid in guide.referenced_windows() {
                    if backend.wm().window_to_node.contains_key(&wid) {
                        require_window_in_scope(id, caps, backend.wm(), wid)?;
                    }
                }
            }
            match backend.step_walkthrough(params.direction, params.index) {
                Ok(res) => {
                    backend.telemetry_mut().record_overlay_update();
                    Ok(json!(res))
                }
                Err(err) => Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    err.rpc_code(),
                    err.to_string(),
                ))),
            }
        }
        "ai.stop_walkthrough" | "poise.stop_walkthrough" => {
            require_cap(id, caps, Capability::Annotate)?;
            if caps.allowed_workspaces.is_some()
                && let Some(guide) = &backend.overlay_state().walkthrough
            {
                for wid in guide.referenced_windows() {
                    if backend.wm().window_to_node.contains_key(&wid) {
                        require_window_in_scope(id, caps, backend.wm(), wid)?;
                    }
                }
            }
            let res = backend.stop_walkthrough();
            backend.telemetry_mut().record_overlay_update();
            Ok(json!(res))
        }
        "ai.list_approvals" | "poise.list_approvals" => {
            require_cap(id, caps, Capability::ReadTree)?;
            expire_stale_approvals(backend);
            let params: ListApprovalsParams = parse_params(id, &req.params)?;
            let status_filter = match params.status.as_deref() {
                None => None,
                Some(raw) => Some(ApprovalStatus::parse(raw).ok_or_else(|| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_INVALID_PARAMS,
                        format!(
                            "invalid approval status `{raw}` (expected pending, approved, rejected, or expired)"
                        ),
                    ))
                })?),
            };
            let restrict = if session.can_administer_tokens() {
                None
            } else {
                Some(session.agent_id.as_str())
            };
            let res =
                backend
                    .approval_queue()
                    .list(status_filter, params.agent_id.as_deref(), restrict);
            Ok(json!(res))
        }
        "ai.approve_request" | "poise.approve_request" => {
            if !session.can_administer_tokens() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_PERMISSION_DENIED,
                    "only unrestricted local admin sessions may approve pending requests",
                )));
            }
            expire_stale_approvals(backend);
            let params: ApproveRequestParams = parse_params(id, &req.params)?;
            let pending_req = backend
                .approval_queue()
                .get(&params.id)
                .cloned()
                .ok_or_else(|| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_NOT_FOUND,
                        format!("approval request `{}` not found", params.id),
                    ))
                })?;
            if !pending_req.is_pending() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_INVALID_PARAMS,
                    format!(
                        "approval request `{}` is already {}",
                        pending_req.id,
                        pending_req.status.as_str()
                    ),
                )));
            }

            // Restore temporary NeedsApproval tags before replaying the queued action.
            backend
                .restore_approval_annotations(&pending_req.previous_annotations, &pending_req.id);

            // Replay the exact queued RPC atomically with bypass_gates=true.
            let replay_params: Value =
                serde_json::from_str(&pending_req.params_json).map_err(|err| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_INTERNAL,
                        format!("failed to parse queued approval params: {err}"),
                    ))
                })?;
            let replay_req = JsonRpcRequest {
                jsonrpc: JSONRPC_VERSION.to_string(),
                id: Some(id.clone()),
                method: pending_req.method.clone(),
                params: replay_params,
            };
            let mut replay_caps = pending_req
                .requester_capabilities
                .clone()
                .unwrap_or_else(AgentCapabilities::full);
            replay_caps.require_approval_for.clear();
            let mut replay_session = SessionIdentity {
                session_id: session.session_id,
                agent_id: pending_req.agent_id.clone(),
                token_id: pending_req.token_id.clone(),
                preset: None,
                is_admin: pending_req.token_id.is_none(),
                capabilities: replay_caps,
                connected_at_ms: session.connected_at_ms,
            };

            backend.set_active_actor(Some(pending_req.agent_id.clone()));
            let exec_result =
                dispatch_rpc_inner(id, &replay_req, &mut replay_session, backend, true);
            backend.set_active_actor(Some(session.agent_id.clone()));

            let exec_value = exec_result?;

            let now_ms = backend.now_ms();
            let resolved = backend
                .approval_queue_mut()
                .mark_approved(&pending_req.id, session.agent_id.clone(), now_ms)
                .map_err(|msg| Box::new(JsonRpcResponse::err(id.clone(), ERR_INTERNAL, msg)))?;
            backend.audit_journal_mut().record(
                now_ms,
                resolved.agent_id.clone(),
                resolved.token_id.clone(),
                resolved.method.clone(),
                resolved.target_workspace.clone(),
                resolved.target_windows.clone(),
                AuditOutcome::Allowed,
                Some(format!(
                    "approved via {} by {}",
                    resolved.id, session.agent_id
                )),
            );
            backend.telemetry_mut().record_approval_resolved(true);
            backend.emit_approval_event("approval.resolved", &resolved);

            Ok(json!(ApprovalResolveResult {
                id: resolved.id,
                status: resolved.status,
                method: resolved.method,
                agent_id: resolved.agent_id,
                summary: resolved.summary,
                reason: resolved.reason,
                execution_result: Some(exec_value),
            }))
        }
        "ai.reject_request" | "poise.reject_request" => {
            if !session.can_administer_tokens() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_PERMISSION_DENIED,
                    "only unrestricted local admin sessions may reject pending requests",
                )));
            }
            expire_stale_approvals(backend);
            let params: RejectRequestParams = parse_params(id, &req.params)?;
            let now_ms = backend.now_ms();
            let existing = backend.approval_queue().get(&params.id).cloned();
            let Some(existing) = existing else {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_NOT_FOUND,
                    format!("approval request `{}` not found", params.id),
                )));
            };
            if !existing.is_pending() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_INVALID_PARAMS,
                    format!(
                        "approval request `{}` is already {}",
                        existing.id,
                        existing.status.as_str()
                    ),
                )));
            }
            let resolved = backend
                .approval_queue_mut()
                .mark_rejected(
                    &params.id,
                    params.reason.clone(),
                    session.agent_id.clone(),
                    now_ms,
                )
                .map_err(|msg| Box::new(JsonRpcResponse::err(id.clone(), ERR_INTERNAL, msg)))?;
            backend.restore_approval_annotations(&resolved.previous_annotations, &resolved.id);
            let detail = match resolved.reason.as_deref() {
                Some(r) if !r.trim().is_empty() => {
                    format!(
                        "approval `{}` rejected by {}: {r}",
                        resolved.id, session.agent_id
                    )
                }
                _ => format!(
                    "approval `{}` rejected by {}",
                    resolved.id, session.agent_id
                ),
            };
            backend.audit_journal_mut().record(
                now_ms,
                resolved.agent_id.clone(),
                resolved.token_id.clone(),
                resolved.method.clone(),
                resolved.target_workspace.clone(),
                resolved.target_windows.clone(),
                AuditOutcome::Denied,
                Some(detail),
            );
            backend.telemetry_mut().record_approval_resolved(false);
            backend.emit_approval_event("approval.resolved", &resolved);

            Ok(json!(ApprovalResolveResult {
                id: resolved.id,
                status: resolved.status,
                method: resolved.method,
                agent_id: resolved.agent_id,
                summary: resolved.summary,
                reason: resolved.reason,
                execution_result: None,
            }))
        }
        "ai.set_focus_guard" | "poise.set_focus_guard" => {
            if !session.can_administer_tokens() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_PERMISSION_DENIED,
                    "only unrestricted local admin sessions may configure Focus Guard",
                )));
            }
            let params: SetFocusGuardParams = parse_params(id, &req.params)?;
            let status = backend.set_focus_guard(params);
            Ok(json!(status))
        }
        "ai.get_focus_guard" | "poise.get_focus_guard" => {
            require_cap(id, caps, Capability::ReadTree)?;
            let status = backend.focus_guard().status(backend.now_ms());
            Ok(json!(status))
        }
        "ai.describe_capabilities" | "poise.describe_capabilities" => {
            expire_stale_approvals(backend);
            let now_ms = backend.now_ms();
            let focus_guard = backend.focus_guard().status(now_ms);
            let pending_approvals = backend.approval_queue().pending_count();
            let open_handoffs = backend
                .handoff_store()
                .list(None, None, None, caps.allowed_workspaces.as_deref())
                .open_count;
            let claimed_handoffs = backend
                .handoff_store()
                .list(None, None, None, caps.allowed_workspaces.as_deref())
                .claimed_count;
            let profiles: Vec<String> = backend
                .profiles()
                .list()
                .into_iter()
                .map(|p| p.name)
                .collect();
            let recipes: Vec<String> = WorkspaceRecipe::all()
                .iter()
                .map(|r| r.name().to_string())
                .collect();
            let role_presets: Vec<RolePresetSummary> = AgentRolePreset::ALL
                .into_iter()
                .map(AgentRolePreset::summary)
                .collect();
            let mcp_tool_count = crate::mcp::mcp_tool_definitions().len();
            let mcp_resource_count = crate::mcp::mcp_resource_definitions().len();
            Ok(json!(DescribeCapabilitiesResult {
                protocol_version: AI_PROTOCOL_VERSION.to_string(),
                mcp_protocol_version: crate::mcp::MCP_PROTOCOL_VERSION.to_string(),
                server_version: env!("CARGO_PKG_VERSION").to_string(),
                agent_id: session.agent_id.clone(),
                token_id: session.token_id.clone(),
                preset: session.preset,
                is_admin: session.is_admin,
                capabilities: session.capabilities.clone(),
                allowed_workspaces: session.capabilities.allowed_workspaces.clone(),
                require_approval_for: session.capabilities.require_approval_for.clone(),
                focus_guard,
                pending_approvals,
                open_handoffs,
                claimed_handoffs,
                role_presets,
                profiles,
                recipes,
                mcp_tool_count,
                mcp_resource_count,
            }))
        }
        "ai.create_handoff" | "poise.create_handoff" => {
            require_cap(id, caps, Capability::Annotate)?;
            let params: CreateHandoffParams = parse_params(id, &req.params)?;
            require_workspace_scope(id, caps, &params.workspace)?;
            for &win in &params.windows {
                require_window_in_scope(id, caps, backend.wm(), win)?;
            }
            let now_ms = backend.now_ms();
            let packet = backend
                .handoff_store_mut()
                .create(
                    session.agent_id.clone(),
                    params.to_agent,
                    params.workspace,
                    params.windows,
                    params.summary,
                    params.checklist,
                    now_ms,
                )
                .map_err(|err| handoff_err_to_rpc(id, err))?;
            backend.telemetry_mut().record_handoff_created();
            backend.emit_handoff_event("handoff.created", &packet);
            Ok(json!(packet))
        }
        "ai.list_handoffs" | "poise.list_handoffs" => {
            require_cap(id, caps, Capability::ReadTree)?;
            let params: ListHandoffsParams = parse_params(id, &req.params)?;
            if let Some(ws) = params.workspace.as_deref() {
                require_workspace_scope(id, caps, ws)?;
            }
            let state_filter = match params.state.as_deref() {
                None => None,
                Some(raw) => Some(HandoffState::parse(raw).ok_or_else(|| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_INVALID_PARAMS,
                        format!(
                            "invalid handoff state `{raw}` (expected open, claimed, completed, or cancelled)"
                        ),
                    ))
                })?),
            };
            let res = backend.handoff_store().list(
                params.to_agent.as_deref(),
                params.workspace.as_deref(),
                state_filter,
                caps.allowed_workspaces.as_deref(),
            );
            Ok(json!(res))
        }
        "ai.claim_handoff" | "poise.claim_handoff" => {
            require_cap(id, caps, Capability::Annotate)?;
            let params: ClaimHandoffParams = parse_params(id, &req.params)?;
            let workspace = backend
                .handoff_store()
                .get(&params.id)
                .map(|p| p.workspace.clone())
                .ok_or_else(|| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_NOT_FOUND,
                        format!("handoff packet `{}` not found", params.id),
                    ))
                })?;
            require_workspace_scope(id, caps, &workspace)?;
            let now_ms = backend.now_ms();
            let packet = backend
                .handoff_store_mut()
                .claim(&params.id, &session.agent_id, session.is_admin, now_ms)
                .map_err(|err| handoff_err_to_rpc(id, err))?;
            backend.telemetry_mut().record_handoff_claimed();
            backend.emit_handoff_event("handoff.claimed", &packet);
            Ok(json!(packet))
        }
        "ai.complete_handoff" | "poise.complete_handoff" => {
            require_cap(id, caps, Capability::Annotate)?;
            let params: CompleteHandoffParams = parse_params(id, &req.params)?;
            let workspace = backend
                .handoff_store()
                .get(&params.id)
                .map(|p| p.workspace.clone())
                .ok_or_else(|| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_NOT_FOUND,
                        format!("handoff packet `{}` not found", params.id),
                    ))
                })?;
            require_workspace_scope(id, caps, &workspace)?;
            let now_ms = backend.now_ms();
            let packet = backend
                .handoff_store_mut()
                .complete(
                    &params.id,
                    &session.agent_id,
                    session.is_admin,
                    params.resolution,
                    params.cancel,
                    now_ms,
                )
                .map_err(|err| handoff_err_to_rpc(id, err))?;
            backend.telemetry_mut().record_handoff_completed();
            let kind = if packet.state == HandoffState::Cancelled {
                "handoff.cancelled"
            } else {
                "handoff.completed"
            };
            backend.emit_handoff_event(kind, &packet);
            Ok(json!(packet))
        }
        _ => unreachable!("guarded by try_dispatch"),
    }
}

fn handoff_err_to_rpc(id: &Value, err: HandoffError) -> Box<JsonRpcResponse> {
    let code = match err {
        HandoffError::InvalidParams(_) => ERR_INVALID_PARAMS,
        HandoffError::NotFound(_) => ERR_NOT_FOUND,
        HandoffError::PermissionDenied(_) => ERR_PERMISSION_DENIED,
    };
    Box::new(JsonRpcResponse::err(id.clone(), code, err.to_string()))
}
