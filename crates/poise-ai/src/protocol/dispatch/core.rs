//! Core session, auth, snapshot, capture, window/command, recipe, history, and mode RPCs.

use poise_wm::{AgentAnnotation, WindowId, WmCommand, parse_sway_commands};
use serde_json::{Value, json};

use super::super::backend::AiControlBackend;
use super::super::dto::{
    AI_PROTOCOL_VERSION, AnnotateResult, AnnotateWindowParams, AuthenticateParams,
    CaptureWindowDiffParams, CaptureWindowParams, CommandInput, ERR_INVALID_PARAMS, ERR_NOT_FOUND,
    ERR_PERMISSION_DENIED, FocusWindowParams, HelloParams, HelloResult, JsonRpcRequest,
    JsonRpcResponse, ListWindowsParams, MintTokenParams, RecipeApplyResult, RevokeTokenParams,
    RunCommandsParams, ToggleOverviewParams, TogglePipParams, TransactionResult,
};
use super::{
    GateDecision, check_action_gates, check_commands_capabilities, check_commands_workspace_scope,
    collect_command_capabilities, collect_diff_target_windows, parse_params, require_cap,
    require_window_in_scope, require_workspace_scope, window_workspace_name,
};
use crate::audit::AuditQueryParams;
use crate::capabilities::{AgentCapabilities, Capability};
use crate::recipe::{
    ArrangeWorkspaceSpec, RecipeError, RecipeParams, WorkspaceRecipe, compile_arrange_workspace,
    compile_recipe,
};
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
            | "poise.arrange_workspace"
            | "ai.arrange_workspace"
            | "poise.apply_recipe"
            | "ai.apply_recipe"
            | "poise.undo"
            | "ai.undo"
            | "poise.redo"
            | "ai.redo"
            | "poise.annotate_window"
            | "ai.annotate_window"
            | "poise.toggle_overview"
            | "poise.toggle_pip"
            | "ai.toggle_pip"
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
        "poise.hello" | "ai.hello" => {
            let params: HelloParams = parse_params(id, &req.params)?;
            if let Some(requested) = params.capabilities {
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
            let if_changed_hash = match params.if_changed_since_hash.as_deref() {
                None => None,
                Some(raw) => Some(parse_dhash64(raw).map_err(|msg| {
                    Box::new(JsonRpcResponse::err(id.clone(), ERR_INVALID_PARAMS, msg))
                })?),
            };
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
            backend.telemetry_mut().record_capture_window(cap.unchanged);
            Ok(json!(cap))
        }
        "ai.capture_window_diff" | "poise.capture_window_diff" => {
            require_cap(id, caps, Capability::CaptureWindow)?;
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
            check_commands_capabilities(id, caps, &cmds)?;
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
        "poise.arrange_workspace" | "ai.arrange_workspace" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let spec: ArrangeWorkspaceSpec = parse_params(id, &req.params)?;
            if let Some(ws) = spec.workspace.as_deref() {
                require_workspace_scope(id, caps, ws)?;
            }
            for &wid in &spec.windows {
                require_window_in_scope(id, caps, backend.wm(), WindowId(wid))?;
            }
            if let Some(fw) = spec.focus_window {
                require_window_in_scope(id, caps, backend.wm(), WindowId(fw))?;
            }
            let plan = compile_arrange_workspace(backend.wm(), &spec).map_err(|e| {
                let code = match e {
                    RecipeError::WindowNotFound(_) => ERR_NOT_FOUND,
                    _ => ERR_INVALID_PARAMS,
                };
                Box::new(JsonRpcResponse::err(id.clone(), code, e.to_string()))
            })?;
            check_commands_workspace_scope(id, caps, backend.wm(), &plan.commands)?;
            if spec.dry_run {
                let diff = backend.wm().dry_run_transaction(&plan.commands);
                Ok(json!(TransactionResult {
                    label: plan.label,
                    dry_run: true,
                    applied_commands: plan.commands.len(),
                    checkpoint_id: None,
                    diff,
                    failures: Vec::new(),
                }))
            } else {
                let (target_ws, target_wins) =
                    collect_diff_target_windows(backend.wm(), &plan.commands);
                let target_ws = spec.workspace.clone().or(target_ws);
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
                    format!("Arrange workspace ({})", plan.label),
                )? {
                    return Ok(json!(queued));
                }
                let res = backend
                    .apply_transaction(plan.label, plan.commands)
                    .map_err(|e| {
                        Box::new(JsonRpcResponse::err(
                            id.clone(),
                            e.rpc_code(),
                            e.to_string(),
                        ))
                    })?;
                Ok(json!(res))
            }
        }
        "poise.apply_recipe" | "ai.apply_recipe" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let params: RecipeParams = parse_params(id, &req.params)?;
            if let Some(ws) = params.workspace.as_deref() {
                require_workspace_scope(id, caps, ws)?;
            }
            if let Some(tw) = params.target_window {
                require_window_in_scope(id, caps, backend.wm(), WindowId(tw))?;
            }
            let recipe = WorkspaceRecipe::parse(&params.recipe).map_err(|e| {
                Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_INVALID_PARAMS,
                    e.to_string(),
                ))
            })?;
            let plan = compile_recipe(
                backend.wm(),
                recipe,
                params.workspace.as_deref(),
                params.target_window.map(WindowId),
            )
            .map_err(|e| {
                let code = match e {
                    RecipeError::WindowNotFound(_) | RecipeError::NoCandidateWindows(_) => {
                        ERR_NOT_FOUND
                    }
                    _ => ERR_INVALID_PARAMS,
                };
                Box::new(JsonRpcResponse::err(id.clone(), code, e.to_string()))
            })?;

            // Strip annotation commands if session lacks `annotate` capability rather than failing
            // a layout recipe needlessly, or enforce? Keep layout recipes smooth while respecting
            // `annotate` strictly: only include AnnotateWindow when `caps.annotate` is granted.
            let commands: Vec<WmCommand> = if caps.annotate {
                plan.commands
            } else {
                plan.commands
                    .into_iter()
                    .filter(|c| !matches!(c, WmCommand::AnnotateWindow { .. }))
                    .collect()
            };
            check_commands_workspace_scope(id, caps, backend.wm(), &commands)?;

            if params.dry_run {
                let diff = backend.wm().dry_run_transaction(&commands);
                Ok(json!(RecipeApplyResult {
                    recipe: recipe.name().to_string(),
                    summary: plan.summary,
                    dry_run: true,
                    applied_commands: commands.len(),
                    checkpoint_id: None,
                    pip_window: plan.pip_window.map(WindowId::raw),
                    diff,
                }))
            } else {
                let (target_ws, target_wins) = collect_diff_target_windows(backend.wm(), &commands);
                let target_ws = params.workspace.clone().or(target_ws);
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
                    format!("Apply recipe `{}`: {}", recipe.name(), plan.summary),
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
                if let Some(pip_win) = plan.pip_window {
                    let _ = backend.toggle_pip(Some(pip_win));
                }
                Ok(json!(RecipeApplyResult {
                    recipe: recipe.name().to_string(),
                    summary: plan.summary,
                    dry_run: false,
                    applied_commands: tx.applied_commands,
                    checkpoint_id: tx.checkpoint_id,
                    pip_window: plan.pip_window.map(WindowId::raw),
                    diff: tx.diff,
                }))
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
        "poise.toggle_overview" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            if caps.allowed_workspaces.is_some() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_PERMISSION_DENIED,
                    "global overview is disabled for workspace-scoped sessions",
                )));
            }
            let params: ToggleOverviewParams = parse_params(id, &req.params)?;
            Ok(json!(backend.toggle_overview(params.enabled)))
        }
        "poise.toggle_pip" | "ai.toggle_pip" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let params: TogglePipParams = parse_params(id, &req.params)?;
            if caps.allowed_workspaces.is_some() {
                match params.window_id {
                    Some(wid) => require_window_in_scope(id, caps, backend.wm(), WindowId(wid))?,
                    None => {
                        return Err(Box::new(JsonRpcResponse::err(
                            id.clone(),
                            ERR_PERMISSION_DENIED,
                            "global PiP toggle requires an in-scope window_id for workspace-scoped sessions",
                        )));
                    }
                }
            }
            let res = backend
                .toggle_pip(params.window_id.map(WindowId))
                .map_err(|e| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        e.rpc_code(),
                        e.to_string(),
                    ))
                })?;
            Ok(json!(res))
        }
        _ => unreachable!("guarded by try_dispatch"),
    }
}
