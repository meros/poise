//! Deterministic natural-language spatial intent RPC dispatch (`ai.compile_intent`).

use poise_wm::{LayoutDiff, WindowId, WmState};
use serde_json::{Value, json};

use super::super::backend::AiControlBackend;
use super::super::dto::{
    ERR_INVALID_PARAMS, ERR_NOT_FOUND, ERR_PERMISSION_DENIED, JSONRPC_VERSION, JsonRpcRequest,
    JsonRpcResponse,
};
use super::{
    dispatch_rpc_inner, expire_stale_approvals, parse_params, require_cap, require_window_in_scope,
    require_workspace_scope,
};
use crate::capabilities::{AgentCapabilities, Capability};
use crate::intent::{
    CompileIntentParams, CompileIntentResult, IntentAction, IntentCompileError,
    compile_intent_with_profiles,
};
use crate::overlay::SpatialCallout;
use crate::session::SessionIdentity;

pub(super) fn dispatch_compile_intent<B: AiControlBackend>(
    id: &Value,
    req: &JsonRpcRequest,
    session: &mut SessionIdentity,
    backend: &mut B,
) -> Result<Value, Box<JsonRpcResponse>> {
    require_cap(id, &session.capabilities, Capability::ReadTree)?;
    let params: CompileIntentParams = parse_params(id, &req.params)?;

    // Build a workspace-scoped snapshot so scoped agents can only compile intents against
    // windows and workspaces inside their authorized sandbox.
    let mut snap = backend.snapshot();
    if session.capabilities.allowed_workspaces.is_some() {
        snap.workspaces
            .retain(|ws| session.capabilities.allows_workspace(&ws.name));
        snap.windows
            .retain(|w| session.capabilities.allows_workspace(&w.workspace));
        if let Some(fw) = snap.focused_window
            && !snap.windows.iter().any(|w| w.id == fw)
        {
            snap.focused_window = snap.windows.first().map(|w| w.id);
        }
        if let Some(active) = snap.active_workspace.as_deref()
            && !session.capabilities.allows_workspace(active)
        {
            snap.active_workspace = snap.workspaces.first().map(|ws| ws.name.clone());
        }
    }

    let known_profiles: Vec<String> = backend
        .profiles()
        .list()
        .into_iter()
        .map(|p| p.name.clone())
        .collect();

    let compiled =
        compile_intent_with_profiles(&params.text, &snap, &known_profiles).map_err(|err| {
            let code = match err {
                IntentCompileError::WindowNotFound(_) => ERR_NOT_FOUND,
                IntentCompileError::EmptyInput
                | IntentCompileError::UnrecognizedIntent(_)
                | IntentCompileError::MissingArgument(_)
                | IntentCompileError::InvalidParameter(_) => ERR_INVALID_PARAMS,
            };
            Box::new(JsonRpcResponse::err(id.clone(), code, err.to_string()))
        })?;

    // Determine effective mode: dry_run > preview > execute (default true when neither dry_run nor preview).
    let effective_dry_run = params.dry_run || (!params.preview && params.execute == Some(false));
    let effective_preview = !effective_dry_run && params.preview;
    let effective_execute =
        !effective_dry_run && !effective_preview && params.execute.unwrap_or(true);

    // Enforce exact capability & workspace scope for the compiled action even during dry_run/preview.
    enforce_intent_action_policy(id, &session.capabilities, backend.wm(), &compiled.plan)?;

    let invoke_inner =
        |method: &str, inner_params: Value, session: &mut SessionIdentity, backend: &mut B| {
            let inner_req = JsonRpcRequest {
                jsonrpc: JSONRPC_VERSION.to_string(),
                id: Some(id.clone()),
                method: method.to_string(),
                params: inner_params,
            };
            dispatch_rpc_inner(id, &inner_req, session, backend, false)
        };

    let (diff, composition_mode, checkpoint_id, inner_result) = match &compiled.plan {
        IntentAction::SolveLayout(spec) => {
            let val = invoke_inner(
                "ai.solve_layout",
                json!({
                    "workspace": spec.workspace,
                    "constraints": spec.constraints,
                    "label": spec.label.clone().unwrap_or_else(|| format!("intent:{}", compiled.summary)),
                    "dry_run": effective_dry_run,
                    "preview": effective_preview,
                }),
                session,
                backend,
            )?;
            let diff = val
                .get("diff")
                .cloned()
                .and_then(|v| serde_json::from_value::<LayoutDiff>(v).ok());
            let mode = val
                .get("composition_mode")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let cp = val.get("checkpoint_id").and_then(Value::as_u64);
            (diff, mode, cp, Some(val))
        }
        IntentAction::ApplyProfile { name, workspace } => {
            let val = invoke_inner(
                "ai.apply_profile",
                json!({
                    "name": name,
                    "workspace": workspace,
                    "dry_run": effective_dry_run,
                    "preview": effective_preview,
                }),
                session,
                backend,
            )?;
            let diff = val
                .get("diff")
                .cloned()
                .and_then(|v| serde_json::from_value::<LayoutDiff>(v).ok());
            let mode = val
                .get("composition_mode")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let cp = val.get("checkpoint_id").and_then(Value::as_u64);
            (diff, mode, cp, Some(val))
        }
        IntentAction::ApplyRecipe {
            recipe,
            workspace,
            target_window,
        } => {
            if effective_preview {
                let val = invoke_inner(
                    "ai.preview_layout",
                    json!({
                        "recipe": recipe,
                        "workspace": workspace,
                        "target_window": target_window,
                        "label": format!("intent:recipe:{recipe}"),
                    }),
                    session,
                    backend,
                )?;
                let diff = val
                    .get("diff")
                    .cloned()
                    .and_then(|v| serde_json::from_value::<LayoutDiff>(v).ok());
                let mode = val
                    .get("composition_mode")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                (diff, mode, None, Some(val))
            } else {
                let val = invoke_inner(
                    "ai.apply_recipe",
                    json!({
                        "recipe": recipe,
                        "workspace": workspace,
                        "target_window": target_window,
                        "dry_run": effective_dry_run,
                    }),
                    session,
                    backend,
                )?;
                let diff = val
                    .get("diff")
                    .cloned()
                    .and_then(|v| serde_json::from_value::<LayoutDiff>(v).ok());
                let cp = val.get("checkpoint_id").and_then(Value::as_u64);
                (diff, None, cp, Some(val))
            }
        }
        _ if !effective_execute => (None, None, None, None),
        IntentAction::PeekWorkspace { workspace, style } => {
            let val = invoke_inner(
                "ai.peek_workspace",
                json!({
                    "workspace": workspace,
                    "style": style,
                }),
                session,
                backend,
            )?;
            let mode = val
                .get("composition_mode")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            (None, mode, None, Some(val))
        }
        IntentAction::AddRule { rule } => {
            let val = invoke_inner(
                "ai.add_rule",
                json!({
                    "id": rule.id,
                    "description": rule.description,
                    "matcher": rule.matcher,
                    "action": rule.action,
                    "priority": rule.priority,
                }),
                session,
                backend,
            )?;
            (None, None, None, Some(val))
        }
        IntentAction::Undo { steps } => {
            let mut last_val = None;
            let mut applied_steps = 0u32;
            for _ in 0..(*steps).max(1) {
                let val = invoke_inner("poise.undo", json!({}), session, backend)?;
                let applied = val.get("applied").and_then(Value::as_bool).unwrap_or(false);
                last_val = Some(val);
                if applied {
                    applied_steps += 1;
                } else {
                    break;
                }
            }
            let summary_val = json!({
                "requested_steps": steps,
                "applied_steps": applied_steps,
                "last": last_val,
            });
            (None, None, None, Some(summary_val))
        }
        IntentAction::Redo { steps } => {
            let mut last_val = None;
            let mut applied_steps = 0u32;
            for _ in 0..(*steps).max(1) {
                let val = invoke_inner("poise.redo", json!({}), session, backend)?;
                let applied = val.get("applied").and_then(Value::as_bool).unwrap_or(false);
                last_val = Some(val);
                if applied {
                    applied_steps += 1;
                } else {
                    break;
                }
            }
            let summary_val = json!({
                "requested_steps": steps,
                "applied_steps": applied_steps,
                "last": last_val,
            });
            (None, None, None, Some(summary_val))
        }
        IntentAction::ScrubTimeline { enabled, seq } => {
            let val = invoke_inner(
                "ai.scrub_timeline",
                json!({
                    "enabled": enabled,
                    "seq": seq,
                }),
                session,
                backend,
            )?;
            let mode = val
                .get("composition_mode")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            (None, mode, None, Some(val))
        }
        IntentAction::TimelineMark { label } => {
            let val = invoke_inner(
                "ai.timeline_mark",
                json!({ "label": label }),
                session,
                backend,
            )?;
            (None, None, None, Some(val))
        }
        IntentAction::AnnotateWindow {
            window_id,
            badge,
            status,
            owner,
            clear,
        } => {
            let val = invoke_inner(
                "poise.annotate_window",
                json!({
                    "window_id": window_id,
                    "badge": badge,
                    "status": status,
                    "owner": owner,
                    "clear": clear,
                }),
                session,
                backend,
            )?;
            (None, None, None, Some(val))
        }
        IntentAction::ToggleOverview { enabled } => {
            let val = invoke_inner(
                "poise.toggle_overview",
                json!({ "enabled": enabled }),
                session,
                backend,
            )?;
            let mode = val
                .get("composition_mode")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            (None, mode, None, Some(val))
        }
        IntentAction::ToggleAgentHud { enabled } => {
            let val = invoke_inner(
                "ai.toggle_agent_hud",
                json!({ "enabled": enabled }),
                session,
                backend,
            )?;
            let mode = val
                .get("composition_mode")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            (None, mode, None, Some(val))
        }
        IntentAction::CaptureWindow {
            window_id,
            max_width,
        } => {
            let val = invoke_inner(
                "poise.capture_window",
                json!({
                    "window_id": window_id,
                    "max_width": max_width,
                }),
                session,
                backend,
            )?;
            (None, None, None, Some(val))
        }
        IntentAction::FocusWindow { window_id } => {
            let val = invoke_inner(
                "poise.focus_window",
                json!({ "window_id": window_id }),
                session,
                backend,
            )?;
            (None, None, None, Some(val))
        }
        IntentAction::SetSpotlight {
            enabled,
            dim_opacity,
            focus_windows,
        } => {
            let val = invoke_inner(
                "ai.set_spotlight",
                json!({
                    "enabled": enabled,
                    "dim_opacity": dim_opacity,
                    "focus_windows": focus_windows,
                }),
                session,
                backend,
            )?;
            (None, None, None, Some(val))
        }
        IntentAction::ClearCallouts { window_id } => {
            let val = invoke_inner(
                "ai.clear_callouts",
                json!({ "window_id": window_id }),
                session,
                backend,
            )?;
            (None, None, None, Some(val))
        }
        IntentAction::AddCallout {
            window_id,
            callout_kind,
            accent,
            label,
        } => {
            let win_rect = backend
                .wm()
                .window_rect(WindowId(*window_id))
                .unwrap_or_else(|| poise_math::Rect::new(0.0, 0.0, 400.0, 300.0));
            let region = poise_math::Rect::new(
                (win_rect.w * 0.06).min(24.0),
                (win_rect.h * 0.08).min(24.0),
                (win_rect.w * 0.88).max(40.0).min(win_rect.w),
                (win_rect.h * 0.84).max(32.0).min(win_rect.h),
            );
            let callout = SpatialCallout {
                id: format!("intent-callout-{window_id}"),
                window_id: WindowId(*window_id),
                region,
                kind: *callout_kind,
                accent: *accent,
                label: label.clone(),
                step_index: None,
                expires_at_ms: None,
            };
            let val = invoke_inner(
                "ai.set_callouts",
                json!({
                    "callouts": [callout],
                    "replace": false,
                }),
                session,
                backend,
            )?;
            (None, None, None, Some(val))
        }
        IntentAction::StopWalkthrough => {
            let val = invoke_inner("ai.stop_walkthrough", json!({}), session, backend)?;
            (None, None, None, Some(val))
        }
        IntentAction::SetFocusGuard {
            enabled,
            cooldown_ms,
        } => {
            let val = invoke_inner(
                "ai.set_focus_guard",
                json!({
                    "enabled": enabled,
                    "cooldown_ms": cooldown_ms,
                }),
                session,
                backend,
            )?;
            (None, None, None, Some(val))
        }
        IntentAction::ListApprovals { status } => {
            let val = invoke_inner(
                "ai.list_approvals",
                json!({ "status": status }),
                session,
                backend,
            )?;
            (None, None, None, Some(val))
        }
        IntentAction::ApproveRequest { id: req_id } => {
            expire_stale_approvals(backend);
            let target_id = match req_id {
                Some(explicit) => explicit.clone(),
                None => backend
                    .approval_queue()
                    .latest_pending()
                    .map(|r| r.id.clone())
                    .ok_or_else(|| {
                        Box::new(JsonRpcResponse::err(
                            id.clone(),
                            ERR_NOT_FOUND,
                            "no pending approval requests found",
                        ))
                    })?,
            };
            let val = invoke_inner(
                "ai.approve_request",
                json!({ "id": target_id }),
                session,
                backend,
            )?;
            (None, None, None, Some(val))
        }
        IntentAction::RejectRequest { id: req_id, reason } => {
            expire_stale_approvals(backend);
            let target_id = match req_id {
                Some(explicit) => explicit.clone(),
                None => backend
                    .approval_queue()
                    .latest_pending()
                    .map(|r| r.id.clone())
                    .ok_or_else(|| {
                        Box::new(JsonRpcResponse::err(
                            id.clone(),
                            ERR_NOT_FOUND,
                            "no pending approval requests found",
                        ))
                    })?,
            };
            let val = invoke_inner(
                "ai.reject_request",
                json!({ "id": target_id, "reason": reason }),
                session,
                backend,
            )?;
            (None, None, None, Some(val))
        }
    };

    let executed = effective_execute && inner_result.is_some();
    backend.telemetry_mut().record_intent(executed);

    Ok(json!(CompileIntentResult {
        text: params.text,
        compiled,
        dry_run: effective_dry_run,
        preview: effective_preview,
        executed,
        diff,
        composition_mode,
        checkpoint_id,
        result: inner_result,
    }))
}

fn enforce_intent_action_policy(
    id: &Value,
    caps: &AgentCapabilities,
    wm: &WmState,
    action: &IntentAction,
) -> Result<(), Box<JsonRpcResponse>> {
    match action {
        IntentAction::SolveLayout(spec) => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            if let Some(ws) = spec.workspace.as_deref() {
                require_workspace_scope(id, caps, ws)?;
            }
            for c in &spec.constraints {
                require_window_in_scope(id, caps, wm, c.window_id)?;
            }
        }
        IntentAction::ApplyProfile { workspace, .. } => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            if let Some(ws) = workspace.as_deref() {
                require_workspace_scope(id, caps, ws)?;
            }
        }
        IntentAction::ApplyRecipe {
            workspace,
            target_window,
            ..
        } => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            if let Some(ws) = workspace.as_deref() {
                require_workspace_scope(id, caps, ws)?;
            }
            if let Some(tw) = target_window {
                require_window_in_scope(id, caps, wm, WindowId(*tw))?;
            }
        }
        IntentAction::PeekWorkspace { workspace, .. } => {
            require_cap(id, caps, Capability::ReadTree)?;
            if let Some(ws) = workspace.as_deref() {
                require_workspace_scope(id, caps, ws)?;
            }
        }
        IntentAction::AddRule { rule } => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            if let Some(ws) = rule.action.assign_workspace.as_deref() {
                require_workspace_scope(id, caps, ws)?;
            }
        }
        IntentAction::Undo { .. } | IntentAction::Redo { .. } => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            if caps.allowed_workspaces.is_some() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_PERMISSION_DENIED,
                    "workspace-scoped sessions cannot execute global undo/redo intents",
                )));
            }
        }
        IntentAction::ScrubTimeline { .. } => {
            require_cap(id, caps, Capability::ReadTree)?;
        }
        IntentAction::TimelineMark { .. } => {
            require_cap(id, caps, Capability::Annotate)?;
        }
        IntentAction::AnnotateWindow { window_id, .. } => {
            require_cap(id, caps, Capability::Annotate)?;
            require_window_in_scope(id, caps, wm, WindowId(*window_id))?;
        }
        IntentAction::ToggleOverview { .. } | IntentAction::ToggleAgentHud { .. } => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
        }
        IntentAction::CaptureWindow { window_id, .. } => {
            require_cap(id, caps, Capability::CaptureWindow)?;
            require_window_in_scope(id, caps, wm, WindowId(*window_id))?;
        }
        IntentAction::FocusWindow { window_id } => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            require_window_in_scope(id, caps, wm, WindowId(*window_id))?;
        }
        IntentAction::SetSpotlight { focus_windows, .. } => {
            require_cap(id, caps, Capability::Annotate)?;
            for &wid in focus_windows {
                require_window_in_scope(id, caps, wm, WindowId(wid))?;
            }
        }
        IntentAction::ClearCallouts { window_id } => {
            require_cap(id, caps, Capability::Annotate)?;
            if let Some(wid) = window_id {
                require_window_in_scope(id, caps, wm, WindowId(*wid))?;
            }
        }
        IntentAction::AddCallout { window_id, .. } => {
            require_cap(id, caps, Capability::Annotate)?;
            require_window_in_scope(id, caps, wm, WindowId(*window_id))?;
        }
        IntentAction::StopWalkthrough => {
            require_cap(id, caps, Capability::Annotate)?;
        }
        IntentAction::SetFocusGuard { .. }
        | IntentAction::ApproveRequest { .. }
        | IntentAction::RejectRequest { .. } => {
            if caps.allowed_workspaces.is_some() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_PERMISSION_DENIED,
                    "workspace-scoped sessions cannot execute admin approval or Focus Guard intents",
                )));
            }
        }
        IntentAction::ListApprovals { .. } => {
            require_cap(id, caps, Capability::ReadTree)?;
        }
    }
    Ok(())
}
