//! The approval queue, the focus guard and what a session may do.

use serde_json::{Value, json};

use super::super::backend::AiControlBackend;
use super::super::dto::{
    AI_PROTOCOL_VERSION, DescribeCapabilitiesResult, ERR_INTERNAL, ERR_INVALID_PARAMS,
    ERR_NOT_FOUND, ERR_PERMISSION_DENIED, JSONRPC_VERSION, JsonRpcRequest, JsonRpcResponse,
};
use super::{dispatch_rpc_inner, expire_stale_approvals, parse_params, require_cap};
use crate::approval::{
    ApprovalQueuedResult, ApprovalResolveResult, ApprovalStatus, ApproveRequestParams,
    ListApprovalsParams, RejectRequestParams, SetFocusGuardParams,
};
use crate::audit::AuditOutcome;
use crate::capabilities::{AgentCapabilities, Capability};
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
        "ai.list_approvals"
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
    ) {
        return None;
    }
    Some(dispatch(id, req, session, backend, bypass_gates))
}

fn is_capture(method: &str) -> bool {
    matches!(method, "ai.capture_window" | "poise.capture_window")
}

/// The answer to an agent that comes back for the picture of its request `approval_id`: the
/// picture as it was when the owner said yes, once, or that it still waits.
pub(super) fn fetch_approved_picture<B: AiControlBackend>(
    id: &Value,
    session: &SessionIdentity,
    backend: &mut B,
    approval_id: &str,
    window_id: u64,
) -> Result<Value, Box<JsonRpcResponse>> {
    expire_stale_approvals(backend);
    let fail = |code, message| Err(Box::new(JsonRpcResponse::err(id.clone(), code, message)));
    let now_ms = backend.now_ms();
    let request = backend.approval_queue().get(approval_id).filter(|r| {
        is_capture(&r.method)
            && r.agent_id == session.agent_id
            && r.token_id == session.token_id
            && r.target_windows == [window_id]
    });
    let Some(request) = request.cloned() else {
        return fail(
            ERR_NOT_FOUND,
            format!("you have no request `{approval_id}` for a picture of window {window_id}"),
        );
    };
    match request.status {
        ApprovalStatus::Pending => Ok(json!(ApprovalQueuedResult {
            queued: true,
            approval_id: request.id,
            status: request.status.as_str().to_string(),
            summary: request.summary,
            reason: request.reason,
        })),
        ApprovalStatus::Approved => {
            let picture = (backend.approval_queue_mut()).take_picture(approval_id, now_ms);
            picture.map_or_else(
                || {
                    fail(
                        ERR_NOT_FOUND,
                        format!("the picture of `{approval_id}` was fetched, or is too old"),
                    )
                },
                Ok,
            )
        }
        ApprovalStatus::Rejected | ApprovalStatus::Expired => fail(
            ERR_PERMISSION_DENIED,
            format!("request `{approval_id}` is {}", request.status.as_str()),
        ),
    }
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

            let exec_result =
                dispatch_rpc_inner(id, &replay_req, &mut replay_session, backend, true);

            let mut execution_result = Some(exec_result?);

            let now_ms = backend.now_ms();
            // A picture is for the agent that asked, not for who says yes.
            if is_capture(&pending_req.method)
                && let Some(picture) = execution_result.take()
            {
                backend
                    .approval_queue_mut()
                    .keep_picture(&pending_req.id, picture, now_ms);
            }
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
            backend.emit_approval_event("approval.resolved", &resolved);

            Ok(json!(ApprovalResolveResult {
                id: resolved.id,
                status: resolved.status,
                method: resolved.method,
                agent_id: resolved.agent_id,
                summary: resolved.summary,
                reason: resolved.reason,
                execution_result,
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
                role_presets,
                mcp_tool_count,
                mcp_resource_count,
            }))
        }
        _ => unreachable!("guarded by try_dispatch"),
    }
}
