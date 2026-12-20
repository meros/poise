//! Semantic auto-routing rules, config bundle export/import, timeline time-travel, telemetry, and command palette RPCs.

use serde_json::{Value, json};

use super::super::backend::AiControlBackend;
use super::super::dto::{
    AddRuleParams, ConfigExportResult, ERR_INTERNAL, ERR_INVALID_PARAMS, ERR_NOT_FOUND,
    ERR_PERMISSION_DENIED, ExportConfigParams, ImportConfigParams, JsonRpcRequest, JsonRpcResponse,
    RemoveRuleParams, RuleAddResult, RuleListResult, RuleRemoveResult, ToggleCommandPaletteParams,
};
use super::{expire_stale_approvals, parse_params, require_cap, require_workspace_scope};
use crate::capabilities::Capability;
use crate::config_bundle::{AiStateBundle, ConfigFormat};
use crate::session::SessionIdentity;
use crate::timeline::{
    TimelineDiffParams, TimelineError, TimelineListParams, TimelineMarkParams, TimelineMarkResult,
    TimelineRestoreParams, TimelineScrubParams,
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
        "ai.add_rule"
            | "poise.add_rule"
            | "ai.remove_rule"
            | "poise.remove_rule"
            | "ai.list_rules"
            | "poise.list_rules"
            | "ai.export_config"
            | "poise.export_config"
            | "ai.import_config"
            | "poise.import_config"
            | "ai.timeline_list"
            | "poise.timeline_list"
            | "ai.timeline_diff"
            | "poise.timeline_diff"
            | "ai.timeline_mark"
            | "poise.timeline_mark"
            | "ai.timeline_restore"
            | "poise.timeline_restore"
            | "ai.scrub_timeline"
            | "poise.scrub_timeline"
            | "ai.get_telemetry"
            | "poise.get_telemetry"
            | "ai.toggle_command_palette"
            | "poise.toggle_command_palette"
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
        "ai.add_rule" | "poise.add_rule" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let params: AddRuleParams = parse_params(id, &req.params)?;
            let rule = params.into_rule(|| backend.next_rule_id());
            if rule.action.annotation.is_some() {
                require_cap(id, caps, Capability::Annotate)?;
            }
            if let Some(ws) = rule.action.assign_workspace.as_deref() {
                require_workspace_scope(id, caps, ws)?;
            } else if caps.allowed_workspaces.is_some() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_PERMISSION_DENIED,
                    "workspace-scoped sessions must specify `assign_workspace` inside their allowed workspace scope when adding rules",
                )));
            }
            let added = backend.add_rule(rule).map_err(|e| {
                Box::new(JsonRpcResponse::err(
                    id.clone(),
                    e.rpc_code(),
                    e.to_string(),
                ))
            })?;
            Ok(json!(RuleAddResult { rule: added }))
        }
        "ai.remove_rule" | "poise.remove_rule" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let params: RemoveRuleParams = parse_params(id, &req.params)?;
            if caps.allowed_workspaces.is_some() {
                let Some(existing) = backend.semantic_rules().get(&params.id) else {
                    return Err(Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_NOT_FOUND,
                        format!("semantic rule `{}` not found", params.id),
                    )));
                };
                match existing.action.assign_workspace.as_deref() {
                    Some(ws) => require_workspace_scope(id, caps, ws)?,
                    None => {
                        return Err(Box::new(JsonRpcResponse::err(
                            id.clone(),
                            ERR_PERMISSION_DENIED,
                            "workspace-scoped sessions cannot remove global rules",
                        )));
                    }
                }
            }
            let removed = backend.remove_rule(params.id).map_err(|e| {
                Box::new(JsonRpcResponse::err(
                    id.clone(),
                    e.rpc_code(),
                    e.to_string(),
                ))
            })?;
            Ok(json!(RuleRemoveResult {
                id: removed.id,
                removed: true,
            }))
        }
        "ai.list_rules" | "poise.list_rules" => {
            require_cap(id, caps, Capability::ReadTree)?;
            let mut rules = backend.semantic_rules().list_rules();
            if caps.allowed_workspaces.is_some() {
                rules.retain(|r| {
                    r.action
                        .assign_workspace
                        .as_deref()
                        .is_some_and(|ws| caps.allows_workspace(ws))
                });
            }
            Ok(json!(RuleListResult {
                count: rules.len(),
                rules,
            }))
        }
        "ai.export_config" | "poise.export_config" => {
            require_cap(id, caps, Capability::ReadTree)?;
            let params: ExportConfigParams = parse_params(id, &req.params)?;
            let format = match params.format.as_deref() {
                None => ConfigFormat::Json,
                Some(raw) => ConfigFormat::parse(raw).ok_or_else(|| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_INVALID_PARAMS,
                        format!("invalid config format `{raw}` (expected `json` or `toml`)"),
                    ))
                })?,
            };
            let mut profiles = if params.include_builtin_profiles {
                backend.profiles().list()
            } else {
                backend.profiles().list_custom()
            };
            let mut rules = backend.semantic_rules().list_rules();
            if caps.allowed_workspaces.is_some() {
                profiles.retain(|p| {
                    p.workspace
                        .as_deref()
                        .is_some_and(|ws| caps.allows_workspace(ws))
                });
                rules.retain(|r| {
                    r.action
                        .assign_workspace
                        .as_deref()
                        .is_some_and(|ws| caps.allows_workspace(ws))
                });
            }
            let bundle = AiStateBundle::new(profiles, rules);
            let encoded = bundle
                .encode(format)
                .map_err(|msg| Box::new(JsonRpcResponse::err(id.clone(), ERR_INTERNAL, msg)))?;
            Ok(json!(ConfigExportResult {
                format,
                profile_count: bundle.profiles.len(),
                rule_count: bundle.rules.len(),
                bundle,
                encoded,
            }))
        }
        "ai.import_config" | "poise.import_config" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            let params: ImportConfigParams = parse_params(id, &req.params)?;
            let format = match params.format.as_deref() {
                None => None,
                Some(raw) => Some(ConfigFormat::parse(raw).ok_or_else(|| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_INVALID_PARAMS,
                        format!("invalid config format `{raw}` (expected `json` or `toml`)"),
                    ))
                })?),
            };
            let bundle = match (params.bundle, params.content) {
                (Some(b), _) => b,
                (None, Some(raw)) => AiStateBundle::decode(&raw, format).map_err(|msg| {
                    Box::new(JsonRpcResponse::err(id.clone(), ERR_INVALID_PARAMS, msg))
                })?,
                (None, None) => {
                    return Err(Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_INVALID_PARAMS,
                        "ai.import_config requires either `bundle` or `content`",
                    )));
                }
            };
            if bundle.rules.iter().any(|r| r.action.annotation.is_some()) {
                require_cap(id, caps, Capability::Annotate)?;
            }
            if caps.allowed_workspaces.is_some() {
                if params.replace {
                    return Err(Box::new(JsonRpcResponse::err(
                        id.clone(),
                        ERR_PERMISSION_DENIED,
                        "workspace-scoped sessions cannot run `ai.import_config` with `replace: true`",
                    )));
                }
                for rule in &bundle.rules {
                    match rule.action.assign_workspace.as_deref() {
                        Some(ws) => require_workspace_scope(id, caps, ws)?,
                        None => {
                            return Err(Box::new(JsonRpcResponse::err(
                                id.clone(),
                                ERR_PERMISSION_DENIED,
                                format!(
                                    "workspace-scoped session cannot import global rule `{}`",
                                    rule.id
                                ),
                            )));
                        }
                    }
                }
                for prof in &bundle.profiles {
                    if let Some(ws) = prof.workspace.as_deref() {
                        require_workspace_scope(id, caps, ws)?;
                    } else if !prof.builtin {
                        return Err(Box::new(JsonRpcResponse::err(
                            id.clone(),
                            ERR_PERMISSION_DENIED,
                            format!(
                                "workspace-scoped session cannot import unscoped profile `{}`",
                                prof.name
                            ),
                        )));
                    }
                }
            }
            let res = backend.import_config(bundle, params.replace).map_err(|e| {
                Box::new(JsonRpcResponse::err(
                    id.clone(),
                    e.rpc_code(),
                    e.to_string(),
                ))
            })?;
            Ok(json!(res))
        }
        "ai.timeline_list" | "poise.timeline_list" => {
            require_cap(id, caps, Capability::ReadTree)?;
            let params: TimelineListParams = parse_params(id, &req.params)?;
            Ok(json!(backend.timeline().list(&params)))
        }
        "ai.timeline_diff" | "poise.timeline_diff" => {
            require_cap(id, caps, Capability::ReadTree)?;
            let params: TimelineDiffParams = parse_params(id, &req.params)?;
            let res = backend
                .timeline()
                .diff_seqs(params.from_seq, params.to_seq)
                .map_err(|e| {
                    let code = match e {
                        TimelineError::NotFound(_) => ERR_NOT_FOUND,
                        TimelineError::EmptyLabel => ERR_INVALID_PARAMS,
                    };
                    Box::new(JsonRpcResponse::err(id.clone(), code, e.to_string()))
                })?;
            Ok(json!(res))
        }
        "ai.timeline_mark" | "poise.timeline_mark" => {
            require_cap(id, caps, Capability::Annotate)?;
            let params: TimelineMarkParams = parse_params(id, &req.params)?;
            let trimmed = params.label.trim();
            if trimmed.is_empty() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_INVALID_PARAMS,
                    TimelineError::EmptyLabel.to_string(),
                )));
            }
            let now = backend.now_ms();
            let snap = poise_wm::WmSnapshot::capture(backend.wm());
            let label = if trimmed.starts_with("mark:") {
                trimmed.to_string()
            } else {
                format!("mark:{trimmed}")
            };
            let keyframe = backend
                .timeline_mut()
                .record_snapshot(now, label, session.agent_id.clone(), snap)
                .clone();
            Ok(json!(TimelineMarkResult { keyframe }))
        }
        "ai.timeline_restore" | "poise.timeline_restore" => {
            require_cap(id, caps, Capability::ArrangeWindows)?;
            if caps.allowed_workspaces.is_some() {
                return Err(Box::new(JsonRpcResponse::err(
                    id.clone(),
                    ERR_PERMISSION_DENIED,
                    "workspace-scoped sessions cannot execute global `ai.timeline_restore`",
                )));
            }
            let params: TimelineRestoreParams = parse_params(id, &req.params)?;
            let res = backend
                .restore_timeline_keyframe(
                    params.seq,
                    &session.agent_id,
                    params.dry_run,
                    params.preview,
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
        "ai.scrub_timeline" | "poise.scrub_timeline" => {
            require_cap(id, caps, Capability::ReadTree)?;
            let params: TimelineScrubParams = parse_params(id, &req.params)?;
            let res = backend
                .scrub_timeline(params.enabled, params.seq)
                .map_err(|e| {
                    Box::new(JsonRpcResponse::err(
                        id.clone(),
                        e.rpc_code(),
                        e.to_string(),
                    ))
                })?;
            Ok(json!(res))
        }
        "ai.get_telemetry" | "poise.get_telemetry" => {
            require_cap(id, caps, Capability::ReadTree)?;
            expire_stale_approvals(backend);
            let now = backend.now_ms();
            let active_scoped = backend.session_registry().active_scoped_session_count(now);
            let pending_approvals = backend.approval_queue().pending_count();
            let open_handoffs = backend.handoff_store().open_count();
            let claimed_handoffs = backend.handoff_store().claimed_count();
            let focus_guard = backend.focus_guard().status(now);
            let snap = backend.telemetry().snapshot_full(
                now,
                backend.wm(),
                active_scoped,
                pending_approvals,
                open_handoffs,
                claimed_handoffs,
                focus_guard,
            );
            Ok(json!(snap))
        }
        "ai.toggle_command_palette" | "poise.toggle_command_palette" => {
            require_cap(id, caps, Capability::ReadTree)?;
            let params: ToggleCommandPaletteParams = parse_params(id, &req.params)?;
            Ok(json!(backend.toggle_command_palette(
                params.enabled,
                params.initial_query
            )))
        }
        _ => unreachable!("guarded by try_dispatch"),
    }
}
