//! Scoped virtual input injection, declarative workflow runner, desktop profiles, and Agent HUD RPCs.

use poise_wm::{WindowId, WmCommand};
use serde_json::{Value, json};

use super::super::backend::AiControlBackend;
use super::super::dto::{
    ApplyProfileParams, DeleteProfileParams, ERR_INVALID_PARAMS, ERR_NOT_FOUND,
    ERR_PERMISSION_DENIED, JsonRpcRequest, JsonRpcResponse, ProfileApplyResult,
    ProfileDeleteResult, ProfileListResult, ProfileSaveResult, SaveProfileParams,
    ToggleAgentHudParams,
};
use super::{
    GateDecision, check_action_gates, check_commands_workspace_scope, collect_diff_target_windows,
    parse_params, require_cap, require_window_in_scope, require_workspace_scope,
    window_workspace_name,
};
use crate::capabilities::Capability;
use crate::profile::ProfileError;
use crate::session::SessionIdentity;
use crate::virtual_input::{
    ClickWindowParams, KeyStroke, ScrollWindowParams, SendKeyParams, TypeTextParams,
    VirtualInputCommand, VirtualModifiers, encode_text_to_keystrokes, parse_key_name,
};
use crate::workflow::{
    WorkflowPlan, WorkflowPreflightError, execute_workflow, validate_workflow_preflight,
};

pub(super) fn try_dispatch<B: AiControlBackend>(
    id: &Value,
    req: &JsonRpcRequest,
    session: &mut SessionIdentity,
    backend: &mut B,
    bypass_gates: bool,
) -> Option<Result<Value, Box<JsonRpcResponse>>> {
    if !matches!(
        req.method.as_str(),
        "ai.send_key"
            | "poise.send_key"
            | "ai.type_text"
            | "poise.type_text"
            | "ai.click_window"
            | "poise.click_window"
            | "ai.scroll_window"
            | "poise.scroll_window"
            | "ai.run_workflow"
            | "poise.run_workflow"
            | "ai.list_profiles"
            | "poise.list_profiles"
            | "ai.save_profile"
            | "poise.save_profile"
            | "ai.delete_profile"
            | "poise.delete_profile"
            | "ai.apply_profile"
            | "poise.apply_profile"
            | "ai.toggle_agent_hud"
            | "poise.toggle_agent_hud"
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
    bypass_gates: bool,
) -> Result<Value, Box<JsonRpcResponse>> {
    let caps = &session.capabilities;
    match req.method.as_str() {
        "ai.send_key" | "poise.send_key" => {
            require_cap(id, caps, Capability::InjectInput)?;
            let params: SendKeyParams = parse_params(id, &req.params)?;
            let evdev_code = parse_key_name(&params.key).map_err(|msg| {
                Box::new(JsonRpcResponse::err(id.clone(), ERR_INVALID_PARAMS, msg))
            })?;
            let modifiers = VirtualModifiers::from_names(&params.modifiers).map_err(|msg| {
                Box::new(JsonRpcResponse::err(id.clone(), ERR_INVALID_PARAMS, msg))
            })?;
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
            if let GateDecision::Queued(queued) = check_action_gates(
                id,
                req,
                session,
                backend,
                bypass_gates,
                &[Capability::InjectInput],
                ws_name,
                &[win],
                vec![win],
                format!("Send key `{}` to window #{}", params.key, params.window_id),
            )? {
                return Ok(json!(queued));
            }
            let res = backend
                .inject_virtual_input(
                    win,
                    VirtualInputCommand::SendKey {
                        key: params.key,
                        stroke: KeyStroke {
                            evdev_code,
                            modifiers,
                            action: params.action,
                        },
                    },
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
        "ai.type_text" | "poise.type_text" => {
            require_cap(id, caps, Capability::InjectInput)?;
            let params: TypeTextParams = parse_params(id, &req.params)?;
            let strokes = encode_text_to_keystrokes(&params.text).map_err(|msg| {
                Box::new(JsonRpcResponse::err(id.clone(), ERR_INVALID_PARAMS, msg))
            })?;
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
            if let GateDecision::Queued(queued) = check_action_gates(
                id,
                req,
                session,
                backend,
                bypass_gates,
                &[Capability::InjectInput],
                ws_name,
                &[win],
                vec![win],
                format!(
                    "Type {} chars into window #{}",
                    params.text.chars().count(),
                    params.window_id
                ),
            )? {
                return Ok(json!(queued));
            }
            let res = backend
                .inject_virtual_input(
                    win,
                    VirtualInputCommand::TypeText {
                        text: params.text,
                        strokes,
                    },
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
        "ai.click_window" | "poise.click_window" => {
            require_cap(id, caps, Capability::InjectInput)?;
            let params: ClickWindowParams = parse_params(id, &req.params)?;
            if !params.x.is_finite() || !params.y.is_finite() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_INVALID_PARAMS,
                    "click coordinates x and y must be finite numbers",
                )));
            }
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
            if let GateDecision::Queued(queued) = check_action_gates(
                id,
                req,
                session,
                backend,
                bypass_gates,
                &[Capability::InjectInput],
                ws_name,
                &[win],
                vec![win],
                format!(
                    "Click window #{} at ({:.0}, {:.0})",
                    params.window_id, params.x, params.y
                ),
            )? {
                return Ok(json!(queued));
            }
            let res = backend
                .inject_virtual_input(
                    win,
                    VirtualInputCommand::ClickWindow {
                        x: params.x,
                        y: params.y,
                        button: params.button,
                        action: params.action,
                    },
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
        "ai.scroll_window" | "poise.scroll_window" => {
            require_cap(id, caps, Capability::InjectInput)?;
            let params: ScrollWindowParams = parse_params(id, &req.params)?;
            if !params.x.is_finite()
                || !params.y.is_finite()
                || !params.dx.is_finite()
                || !params.dy.is_finite()
            {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_INVALID_PARAMS,
                    "scroll coordinates and deltas must be finite numbers",
                )));
            }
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
            if let GateDecision::Queued(queued) = check_action_gates(
                id,
                req,
                session,
                backend,
                bypass_gates,
                &[Capability::InjectInput],
                ws_name,
                &[win],
                vec![win],
                format!(
                    "Scroll window #{} by ({:.1}, {:.1})",
                    params.window_id, params.dx, params.dy
                ),
            )? {
                return Ok(json!(queued));
            }
            let res = backend
                .inject_virtual_input(
                    win,
                    VirtualInputCommand::ScrollWindow {
                        x: params.x,
                        y: params.y,
                        dx: params.dx,
                        dy: params.dy,
                    },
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
        "ai.run_workflow" | "poise.run_workflow" => {
            let plan: WorkflowPlan = parse_params(id, &req.params)?;
            validate_workflow_preflight(&plan, caps, backend.wm()).map_err(|err| {
                let code = match err {
                    WorkflowPreflightError::PermissionDenied { .. } => ERR_PERMISSION_DENIED,
                    WorkflowPreflightError::InvalidParams { .. } => ERR_INVALID_PARAMS,
                };
                Box::new(JsonRpcResponse::err(id.clone(), code, err.to_string()))
            })?;
            let mut wf_caps = Vec::new();
            let mut wf_windows = Vec::new();
            let mut wf_workspace = None;
            for step in &plan.steps {
                let cap = step.required_capability();
                if !wf_caps.contains(&cap) {
                    wf_caps.push(cap);
                }
                if let Some(wid) = step.primary_window_id() {
                    let w = WindowId(wid);
                    if !wf_windows.contains(&w) {
                        wf_windows.push(w);
                    }
                    if wf_workspace.is_none() {
                        wf_workspace = window_workspace_name(backend.wm(), w);
                    }
                }
                if wf_workspace.is_none()
                    && let Some(ws) = step.primary_workspace()
                {
                    wf_workspace = Some(ws.to_string());
                }
            }
            if let GateDecision::Queued(queued) = check_action_gates(
                id,
                req,
                session,
                backend,
                bypass_gates,
                &wf_caps,
                wf_workspace,
                &wf_windows,
                wf_windows.clone(),
                format!(
                    "Run workflow `{}` ({} steps)",
                    plan.name.as_deref().unwrap_or("unnamed"),
                    plan.steps.len()
                ),
            )? {
                return Ok(json!(queued));
            }
            let report = execute_workflow(&plan, caps, backend).map_err(|err| {
                let code = match err {
                    WorkflowPreflightError::PermissionDenied { .. } => ERR_PERMISSION_DENIED,
                    WorkflowPreflightError::InvalidParams { .. } => ERR_INVALID_PARAMS,
                };
                Box::new(JsonRpcResponse::err(id.clone(), code, err.to_string()))
            })?;
            backend
                .telemetry_mut()
                .record_workflow_run(report.rolled_back);
            if report.succeeded {
                let now = backend.now_ms();
                let snap = poise_wm::WmSnapshot::capture(backend.wm());
                backend.timeline_mut().record_snapshot(
                    now,
                    format!("workflow:{}", report.name),
                    session.agent_id.clone(),
                    snap,
                );
            }
            Ok(json!(report))
        }
        "ai.list_profiles" | "poise.list_profiles" => {
            require_cap(id, caps, Capability::ReadTree)?;
            let profiles = backend.profiles().list();
            Ok(json!(ProfileListResult {
                count: profiles.len(),
                profiles,
            }))
        }
        "ai.save_profile" | "poise.save_profile" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let params: SaveProfileParams = parse_params(id, &req.params)?;
            if let Some(ws) = params.workspace.as_deref() {
                require_workspace_scope(id, caps, ws)?;
            } else if caps.allowed_workspaces.is_some()
                && let Some(active) = backend
                    .wm()
                    .active_workspace_id()
                    .and_then(|wid| backend.wm().workspaces.get(&wid))
            {
                require_workspace_scope(id, caps, &active.name)?;
            }
            let profile = backend
                .save_profile(params.name, params.description, params.workspace)
                .map_err(|e| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        e.rpc_code(),
                        e.to_string(),
                    ))
                })?;
            Ok(json!(ProfileSaveResult { profile }))
        }
        "ai.delete_profile" | "poise.delete_profile" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let params: DeleteProfileParams = parse_params(id, &req.params)?;
            let deleted = backend.delete_profile(params.name).map_err(|e| {
                Box::new(JsonRpcResponse::err(
                    id.clone(),
                    e.rpc_code(),
                    e.to_string(),
                ))
            })?;
            Ok(json!(ProfileDeleteResult {
                name: deleted.name,
                deleted: true,
            }))
        }
        "ai.apply_profile" | "poise.apply_profile" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let params: ApplyProfileParams = parse_params(id, &req.params)?;
            if let Some(ws) = params.workspace.as_deref() {
                require_workspace_scope(id, caps, ws)?;
            }
            let plan = backend
                .profiles()
                .compile_apply(backend.wm(), &params.name, params.workspace.as_deref())
                .map_err(|e| {
                    let code = match e {
                        ProfileError::NotFound(_) | ProfileError::NoCandidateWindows(_) => {
                            ERR_NOT_FOUND
                        }
                        ProfileError::InvalidName(_) | ProfileError::CannotDeleteBuiltin(_) => {
                            ERR_INVALID_PARAMS
                        }
                    };
                    Box::new(JsonRpcResponse::err(id.clone(), code, e.to_string()))
                })?;
            let commands: Vec<WmCommand> = if caps.annotate {
                plan.commands
            } else {
                plan.commands
                    .into_iter()
                    .filter(|c| !matches!(c, WmCommand::AnnotateWindow { .. }))
                    .collect()
            };
            check_commands_workspace_scope(id, caps, backend.wm(), &commands)?;
            let matched_windows: Vec<u64> = plan.matched_windows.iter().map(|w| w.raw()).collect();

            if params.preview {
                let diff = backend.wm().dry_run_transaction(&commands);
                let prev = backend
                    .preview_layout(plan.label, commands, diff.clone())
                    .map_err(|e| {
                        Box::new(JsonRpcResponse::err(
                            id.clone(),
                            e.rpc_code(),
                            e.to_string(),
                        ))
                    })?;
                Ok(json!(ProfileApplyResult {
                    profile: plan.profile_name,
                    workspace: plan.workspace,
                    summary: plan.summary,
                    dry_run: false,
                    preview: true,
                    applied_commands: prev.command_count,
                    matched_windows,
                    checkpoint_id: None,
                    peek_workspace: plan.peek_workspace,
                    composition_mode: Some(prev.composition_mode),
                    diff,
                }))
            } else if params.dry_run {
                let diff = backend.wm().dry_run_transaction(&commands);
                Ok(json!(ProfileApplyResult {
                    profile: plan.profile_name,
                    workspace: plan.workspace,
                    summary: plan.summary,
                    dry_run: true,
                    preview: false,
                    applied_commands: commands.len(),
                    matched_windows,
                    checkpoint_id: None,
                    peek_workspace: plan.peek_workspace,
                    composition_mode: None,
                    diff,
                }))
            } else {
                let (target_ws, target_wins) = collect_diff_target_windows(backend.wm(), &commands);
                let target_ws = Some(plan.workspace.clone()).or(target_ws);
                if let GateDecision::Queued(queued) = check_action_gates(
                    id,
                    req,
                    session,
                    backend,
                    bypass_gates,
                    &[Capability::ArrangeWindows],
                    target_ws,
                    &target_wins,
                    target_wins.clone(),
                    format!(
                        "Apply profile `{}` on `{}`",
                        plan.profile_name, plan.workspace
                    ),
                )? {
                    return Ok(json!(queued));
                }
                let tx = backend
                    .apply_transaction(plan.label, commands)
                    .map_err(|e| {
                        Box::new(JsonRpcResponse::err(
                            id.clone(),
                            e.rpc_code(),
                            e.to_string(),
                        ))
                    })?;
                if let Some(ref peek_ws) = plan.peek_workspace {
                    let _ = backend.peek_workspace(Some(peek_ws.clone()), Some("pip".to_string()));
                }
                Ok(json!(ProfileApplyResult {
                    profile: plan.profile_name,
                    workspace: plan.workspace,
                    summary: plan.summary,
                    dry_run: false,
                    preview: false,
                    applied_commands: tx.applied_commands,
                    matched_windows,
                    checkpoint_id: tx.checkpoint_id,
                    peek_workspace: plan.peek_workspace,
                    composition_mode: None,
                    diff: tx.diff,
                }))
            }
        }
        "ai.toggle_agent_hud" | "poise.toggle_agent_hud" => {
            require_cap(id, caps, Capability::ReadTree)?;
            let params: ToggleAgentHudParams = parse_params(id, &req.params)?;
            Ok(json!(backend.toggle_agent_hud(params.enabled)))
        }
        _ => unreachable!("guarded by try_dispatch"),
    }
}
