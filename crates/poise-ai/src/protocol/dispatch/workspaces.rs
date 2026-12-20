//! Sandboxed Agent Workspace, Agent Peek, Ghost Layout Preview, and spatial solver RPCs.

use std::collections::BTreeSet;

use poise_math::Size;
use poise_wm::{WindowId, WmCommand, parse_sway_commands};
use serde_json::{Value, json};

use super::super::backend::AiControlBackend;
use super::super::dto::{
    AgentWorkspaceResult, CommandInput, CreateAgentWorkspaceParams, DestroyAgentWorkspaceParams,
    DestroyWorkspaceResult, ERR_INVALID_PARAMS, ERR_NOT_FOUND, JsonRpcRequest, JsonRpcResponse,
    MoveWindowToWorkspaceParams, PeekWorkspaceParams, PreviewLayoutParams, SolveLayoutParams,
    SolveLayoutResult,
};
use super::{
    GateDecision, check_action_gates, check_commands_capabilities, check_commands_workspace_scope,
    parse_params, require_cap, require_window_in_scope, require_workspace_scope,
    window_workspace_name,
};
use crate::capabilities::Capability;
use crate::recipe::{
    ArrangeWorkspaceSpec, RecipeError, WorkspaceRecipe, compile_arrange_workspace, compile_recipe,
};
use crate::session::SessionIdentity;
use crate::solver::{PaneConstraint, PaneRole, dry_run_solved_layout, solve_spatial_constraints};

pub(super) fn try_dispatch<B: AiControlBackend>(
    id: &Value,
    req: &JsonRpcRequest,
    session: &mut SessionIdentity,
    backend: &mut B,
    bypass_gates: bool,
) -> Option<Result<Value, Box<JsonRpcResponse>>> {
    if !matches!(
        req.method.as_str(),
        "ai.create_agent_workspace"
            | "poise.create_agent_workspace"
            | "ai.destroy_agent_workspace"
            | "poise.destroy_agent_workspace"
            | "ai.move_window_to_workspace"
            | "poise.move_window_to_workspace"
            | "ai.peek_workspace"
            | "poise.peek_workspace"
            | "ai.preview_layout"
            | "poise.preview_layout"
            | "ai.commit_preview"
            | "poise.commit_preview"
            | "ai.cancel_preview"
            | "poise.cancel_preview"
            | "ai.solve_layout"
            | "poise.solve_layout"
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
        "ai.create_agent_workspace" | "poise.create_agent_workspace" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let params: CreateAgentWorkspaceParams = parse_params(id, &req.params)?;
            if params.name.trim().is_empty() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_INVALID_PARAMS,
                    "workspace name must not be empty",
                )));
            }
            require_workspace_scope(id, caps, &params.name)?;
            if let Some(existing_id) = backend.wm().find_workspace_by_name(&params.name)
                && !backend.wm().workspaces[&existing_id].kind.is_agent()
            {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_INVALID_PARAMS,
                    format!(
                        "workspace `{}` already exists as a user workspace",
                        params.name
                    ),
                )));
            }
            let width = params.width.max(64.0);
            let height = params.height.max(64.0);
            let _ = backend
                .apply_transaction(
                    format!("create_agent_workspace:{}", params.name),
                    vec![WmCommand::CreateAgentWorkspace {
                        name: params.name.clone(),
                        owner: params.owner.clone(),
                        width,
                        height,
                    }],
                )
                .map_err(|e| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        e.rpc_code(),
                        e.to_string(),
                    ))
                })?;
            let ws_id = backend
                .wm()
                .find_workspace_by_name(&params.name)
                .map_or(0, |w| w.0);
            Ok(json!(AgentWorkspaceResult {
                workspace_id: ws_id,
                name: params.name,
                owner: params.owner,
                logical_size: Size::new(width, height),
                kind: "agent".to_string(),
            }))
        }
        "ai.destroy_agent_workspace" | "poise.destroy_agent_workspace" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let params: DestroyAgentWorkspaceParams = parse_params(id, &req.params)?;
            require_workspace_scope(id, caps, &params.name)?;
            let Some(ws_id) = backend.wm().find_workspace_by_name(&params.name) else {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_NOT_FOUND,
                    format!("agent workspace `{}` not found", params.name),
                )));
            };
            if !backend.wm().workspaces[&ws_id].kind.is_agent() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_INVALID_PARAMS,
                    format!(
                        "workspace `{}` is a user workspace and cannot be destroyed as an agent workspace",
                        params.name
                    ),
                )));
            }
            let _ = backend
                .apply_transaction(
                    format!("destroy_agent_workspace:{}", params.name),
                    vec![WmCommand::DestroyAgentWorkspace {
                        name: params.name.clone(),
                    }],
                )
                .map_err(|e| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        e.rpc_code(),
                        e.to_string(),
                    ))
                })?;
            Ok(json!(DestroyWorkspaceResult {
                name: params.name,
                destroyed: true,
            }))
        }
        "ai.move_window_to_workspace" | "poise.move_window_to_workspace" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let params: MoveWindowToWorkspaceParams = parse_params(id, &req.params)?;
            let win = WindowId(params.window_id);
            if !backend.wm().window_to_node.contains_key(&win) {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_NOT_FOUND,
                    format!("window {} not found", params.window_id),
                )));
            }
            require_window_in_scope(id, caps, backend.wm(), win)?;
            require_workspace_scope(id, caps, &params.workspace)?;
            let src_ws = window_workspace_name(backend.wm(), win);
            if let GateDecision::Queued(queued) = check_action_gates(
                id,
                req,
                session,
                backend,
                bypass_gates,
                &[Capability::ArrangeWindows],
                src_ws.or_else(|| Some(params.workspace.clone())),
                &[win],
                vec![win],
                format!(
                    "Move window #{} to workspace `{}`",
                    params.window_id, params.workspace
                ),
            )? {
                return Ok(json!(queued));
            }
            let res = backend
                .apply_transaction(
                    format!("move_window:{}:{}", params.window_id, params.workspace),
                    vec![WmCommand::AssignWindowToWorkspace {
                        window: win,
                        workspace: params.workspace,
                    }],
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
        "ai.peek_workspace" | "poise.peek_workspace" => {
            require_cap(id, caps, Capability::ReadTree)?;
            let params: PeekWorkspaceParams = parse_params(id, &req.params)?;
            if let Some(ws) = params.workspace.as_deref() {
                require_workspace_scope(id, caps, ws)?;
            }
            let res = backend
                .peek_workspace(params.workspace, params.style)
                .map_err(|e| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        e.rpc_code(),
                        e.to_string(),
                    ))
                })?;
            Ok(json!(res))
        }
        "ai.preview_layout" | "poise.preview_layout" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let params: PreviewLayoutParams = parse_params(id, &req.params)?;
            let (label, commands) = if let Some(cmd_input) = params.commands {
                let joined = match cmd_input {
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
                let lbl = params
                    .label
                    .unwrap_or_else(|| format!("preview:commands:{}", cmds.len()));
                (lbl, cmds)
            } else if let Some(recipe_name) = params.recipe {
                if let Some(ws) = params.workspace.as_deref() {
                    require_workspace_scope(id, caps, ws)?;
                }
                if let Some(tw) = params.target_window {
                    require_window_in_scope(id, caps, backend.wm(), WindowId(tw))?;
                }
                let recipe = WorkspaceRecipe::parse(&recipe_name).map_err(|e| {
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
                let cmds: Vec<WmCommand> = if caps.annotate {
                    plan.commands
                } else {
                    plan.commands
                        .into_iter()
                        .filter(|c| !matches!(c, WmCommand::AnnotateWindow { .. }))
                        .collect()
                };
                check_commands_workspace_scope(id, caps, backend.wm(), &cmds)?;
                let lbl = params.label.unwrap_or(plan.label);
                (lbl, cmds)
            } else {
                let has_inline_arrange = params.workspace.is_some()
                    || params.layout.is_some()
                    || params.engine.is_some()
                    || !params.windows.is_empty()
                    || params.focus_window.is_some()
                    || params.inner_gap.is_some()
                    || params.outer_gap.is_some();
                let spec = if let Some(spec) = params.arrange {
                    spec
                } else if has_inline_arrange {
                    ArrangeWorkspaceSpec {
                        workspace: params.workspace,
                        layout: params.layout,
                        engine: params.engine,
                        windows: params.windows,
                        focus_window: params.focus_window,
                        inner_gap: params.inner_gap,
                        outer_gap: params.outer_gap,
                        dry_run: true,
                    }
                } else {
                    return Err(Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_INVALID_PARAMS,
                        "preview_layout requires `commands`, `recipe`, or an `arrange` / `arrange_workspace` specification",
                    )));
                };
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
                let lbl = params.label.unwrap_or(plan.label);
                (lbl, plan.commands)
            };

            let diff = backend.wm().dry_run_transaction(&commands);
            let res = backend.preview_layout(label, commands, diff).map_err(|e| {
                Box::new(JsonRpcResponse::err(
                    id.clone(),
                    e.rpc_code(),
                    e.to_string(),
                ))
            })?;
            Ok(json!(res))
        }
        "ai.commit_preview" | "poise.commit_preview" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let res = backend.commit_preview().map_err(|e| {
                Box::new(JsonRpcResponse::err(
                    id.clone(),
                    e.rpc_code(),
                    e.to_string(),
                ))
            })?;
            Ok(json!(res))
        }
        "ai.cancel_preview" | "poise.cancel_preview" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            Ok(json!(backend.cancel_preview()))
        }
        "ai.solve_layout" | "poise.solve_layout" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let params: SolveLayoutParams = parse_params(id, &req.params)?;

            // Resolve target workspace name: explicit > first constraint window's workspace >
            // single allowed workspace > active workspace.
            let ws_name = if let Some(explicit) = params.workspace.clone() {
                explicit
            } else if let Some(first) = params.constraints.first()
                && let Some(ws) = window_workspace_name(backend.wm(), first.window_id)
            {
                ws
            } else if let Some(allowed) = caps.allowed_workspaces.as_ref()
                && allowed.len() == 1
            {
                allowed[0].clone()
            } else if let Some(active_id) = backend.wm().active_workspace_id()
                && let Some(ws) = backend.wm().workspaces.get(&active_id)
            {
                ws.name.clone()
            } else {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_NOT_FOUND,
                    "no active workspace found for solve_layout",
                )));
            };

            require_workspace_scope(id, caps, &ws_name)?;
            let Some(ws_id) = backend.wm().find_workspace_by_name(&ws_name) else {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_NOT_FOUND,
                    format!("workspace `{ws_name}` not found"),
                )));
            };

            // Verify every explicit constraint window exists and lies within workspace scope.
            for c in &params.constraints {
                if !backend.wm().window_to_node.contains_key(&c.window_id) {
                    return Err(Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_NOT_FOUND,
                        format!("window {} not found", c.window_id.raw()),
                    )));
                }
                require_window_in_scope(id, caps, backend.wm(), c.window_id)?;
            }

            // Collect existing tiled windows on `ws_id` so auto-constraints and subset solves
            // cover every tiled window cleanly without leaving orphans.
            let mut ws_tiled_windows: Vec<WindowId> = backend
                .wm()
                .window_to_node
                .iter()
                .filter_map(|(&win, &nid)| {
                    let c = backend.wm().containers.get(&nid)?;
                    if c.workspace != ws_id || backend.wm().is_scratchpad_hidden(nid) {
                        return None;
                    }
                    if backend.wm().is_floating(nid) {
                        return None;
                    }
                    Some(win)
                })
                .collect();
            ws_tiled_windows.sort_by_key(|w| w.raw());

            let mut effective_constraints = params.constraints.clone();
            if effective_constraints.is_empty() {
                for (idx, win) in ws_tiled_windows.into_iter().enumerate() {
                    let role = if idx == 0 {
                        PaneRole::Primary
                    } else {
                        PaneRole::Secondary
                    };
                    effective_constraints.push(PaneConstraint::new(win, role));
                }
            } else {
                let explicit_ids: BTreeSet<WindowId> =
                    effective_constraints.iter().map(|c| c.window_id).collect();
                for win in ws_tiled_windows {
                    if !explicit_ids.contains(&win) {
                        effective_constraints.push(PaneConstraint::new(win, PaneRole::Utility));
                    }
                }
            }

            if effective_constraints.is_empty() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_INVALID_PARAMS,
                    format!("workspace `{ws_name}` has no windows to solve"),
                )));
            }

            let bounds = backend.wm().workspace_area(ws_id);
            let gap = params.gap.unwrap_or(backend.wm().inner_gap);
            let solved = solve_spatial_constraints(bounds, gap, &effective_constraints);
            let label = params
                .label
                .unwrap_or_else(|| format!("solve_layout:{ws_name}"));
            let cmd = solved.to_wm_command(ws_name.clone());

            if params.preview {
                let diff = dry_run_solved_layout(backend.wm(), &ws_name, &solved);
                let prev = backend
                    .preview_layout(label.clone(), vec![cmd], diff.clone())
                    .map_err(|e| {
                        Box::new(JsonRpcResponse::err(
                            id.clone(),
                            e.rpc_code(),
                            e.to_string(),
                        ))
                    })?;
                Ok(json!(SolveLayoutResult {
                    workspace: ws_name,
                    label,
                    dry_run: false,
                    preview: true,
                    solved,
                    checkpoint_id: None,
                    diff,
                    composition_mode: Some(prev.composition_mode),
                }))
            } else if params.dry_run {
                let diff = dry_run_solved_layout(backend.wm(), &ws_name, &solved);
                Ok(json!(SolveLayoutResult {
                    workspace: ws_name,
                    label,
                    dry_run: true,
                    preview: false,
                    solved,
                    checkpoint_id: None,
                    diff,
                    composition_mode: None,
                }))
            } else {
                let target_wins: Vec<WindowId> =
                    effective_constraints.iter().map(|c| c.window_id).collect();
                if let GateDecision::Queued(queued) = check_action_gates(
                    id,
                    req,
                    session,
                    backend,
                    bypass_gates,
                    &[Capability::ArrangeWindows],
                    Some(ws_name.clone()),
                    &target_wins,
                    target_wins.clone(),
                    format!(
                        "Solve spatial layout on workspace `{ws_name}` ({} panes)",
                        target_wins.len()
                    ),
                )? {
                    return Ok(json!(queued));
                }
                let tx = backend
                    .apply_transaction(label.clone(), vec![cmd])
                    .map_err(|e| {
                        Box::new(JsonRpcResponse::err(
                            id.clone(),
                            e.rpc_code(),
                            e.to_string(),
                        ))
                    })?;
                Ok(json!(SolveLayoutResult {
                    workspace: ws_name,
                    label,
                    dry_run: false,
                    preview: false,
                    solved,
                    checkpoint_id: tx.checkpoint_id,
                    diff: tx.diff,
                    composition_mode: None,
                }))
            }
        }
        _ => unreachable!("guarded by try_dispatch"),
    }
}
