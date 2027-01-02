//! JSON-RPC 2.0 session dispatcher, capability/scope checks, approval gates, and domain routing.

mod core;
mod governance;
mod input;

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

/// Watching a window for changes takes many pictures. Where each one needs a yes, there is only
/// `capture_window`.
pub(super) fn refuse_unapproved_watching(
    id: &Value,
    caps: &AgentCapabilities,
) -> Result<(), Box<JsonRpcResponse>> {
    if caps.requires_approval(Capability::CaptureWindow) {
        return Err(Box::new(JsonRpcResponse::err(
            id.clone(),
            ERR_PERMISSION_DENIED,
            "each picture needs the owner's yes, so a window cannot be watched for changes; use \
             capture_window",
        )));
    }
    Ok(())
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
            | WmCommand::FocusWorkspaceNoBackAndForth { name: ws, .. }
            | WmCommand::MoveToWorkspace(ws)
            | WmCommand::MoveToWorkspaceNumber(ws) => {
                require_workspace_scope(id, caps, ws)?;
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
            WmCommand::WithCriteria { .. } | WmCommand::Exec(_) => {}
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

/// How far a command goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reach {
    /// It arranges windows and workspaces; [`check_commands_workspace_scope`] sees which.
    Windows,
    /// The whole session: rules, settings, screens, keys, the pointer. Only for who has full
    /// control ([`SessionIdentity::can_administer_tokens`]).
    Session,
}

struct Needs {
    capabilities: &'static [Capability],
    reach: Reach,
}

/// What a session must have to run `command`. The list of what an agent with a token may run is
/// the last one here; there is no catch-all, so that a new command has to be decided.
fn command_needs(command: &WmCommand) -> Needs {
    use Capability::{Annotate, ArrangeWindows, InjectInput, Spawn};
    let (capabilities, reach): (&'static [Capability], Reach) = match command {
        WmCommand::WithCriteria { inner, .. } => return command_needs(inner),
        WmCommand::Exec(_) => (&[ArrangeWindows, Spawn], Reach::Windows),
        WmCommand::AnnotateWindow { .. } => (&[ArrangeWindows, Annotate], Reach::Windows),
        // It can turn the owner's keyboard off.
        WmCommand::SeatCursor(_) | WmCommand::Input { .. } => {
            (&[ArrangeWindows, InjectInput], Reach::Session)
        }
        // A rule runs any command, `exec` too, on any workspace, also after a token is revoked.
        // And no agent with less may show a window that the owner keeps private.
        WmCommand::ForWindow(_)
        | WmCommand::SetPrivate(_)
        | WmCommand::SetPrivateLayer { .. } => (
            &[ArrangeWindows, Spawn, Annotate, InjectInput],
            Reach::Session,
        ),
        WmCommand::Exit
        // Bars take it as an order.
        | WmCommand::Nop(_)
        | WmCommand::NoEffect(_)
        | WmCommand::CloseConfigError
        | WmCommand::ForgetShortcuts(_)
        | WmCommand::SetFullscreen { global: true, .. }
        | WmCommand::HideCursor(_)
        | WmCommand::ToggleFloatingSnap
        | WmCommand::ToggleHideLoneTab
        | WmCommand::SetLook(_)
        | WmCommand::WindowMenu
        | WmCommand::SetTitleColors { .. }
        | WmCommand::StylePart { .. }
        | WmCommand::ResetPartStyles
        | WmCommand::ResetReducedMotion
        | WmCommand::Set(_)
        | WmCommand::ChangeGaps { .. }
        | WmCommand::NameGaps { .. }
        | WmCommand::OutputPower { .. }
        | WmCommand::OutputBackground { .. }
        | WmCommand::OutputConfig { .. }
        | WmCommand::SetBindingMode(_)
        | WmCommand::ToggleOverview
        | WmCommand::ShowOverview(_)
        | WmCommand::StepSwitcher { .. }
        | WmCommand::StepWindowSwitcher { .. }
        | WmCommand::SetWorkspaceTitle { .. }
        | WmCommand::Pin(_)
        | WmCommand::PutAwayMarks { .. }
        // The session would not lock by itself.
        | WmCommand::SetInhibitIdle(_)
        | WmCommand::ReloadConfig
        | WmCommand::LayerEffects { .. }
        | WmCommand::Undo
        | WmCommand::Redo => (&[ArrangeWindows], Reach::Session),
        WmCommand::Focus
        | WmCommand::FocusDirection(_)
        | WmCommand::FocusSibling { .. }
        | WmCommand::FocusLayer(_)
        | WmCommand::FocusParent
        | WmCommand::FocusChild
        | WmCommand::FocusWindow(_)
        | WmCommand::PointerToFocus
        | WmCommand::ActivateTab { .. }
        | WmCommand::CycleTab { .. }
        | WmCommand::CloseWindow(_)
        | WmCommand::Split(_)
        | WmCommand::SplitToggle
        | WmCommand::SplitNone
        | WmCommand::SetLayout(_)
        | WmCommand::LayoutDefault
        | WmCommand::LayoutToggle(_)
        | WmCommand::SetWorkspaceEngine(_)
        | WmCommand::FloatWorkspace
        | WmCommand::Layout(_)
        | WmCommand::MoveDirection(_)
        | WmCommand::MoveDirectionBy { .. }
        | WmCommand::MovePosition { .. }
        | WmCommand::ToggleFloating
        | WmCommand::SetFloating(_)
        | WmCommand::SetFullscreen { global: false, .. }
        | WmCommand::ToggleSticky
        | WmCommand::SetSticky(_)
        | WmCommand::SetBorder { .. }
        | WmCommand::ToggleBorder
        | WmCommand::SetMaximised(_)
        | WmCommand::SetOpacity(_)
        | WmCommand::SetWindowDim(_)
        | WmCommand::SetUrgent(_)
        | WmCommand::SetTitleFormat(_)
        | WmCommand::SetWindowBlur(_)
        | WmCommand::SetWindowShadows(_)
        | WmCommand::SetWindowScale(_)
        | WmCommand::SetWindowZoom(_)
        | WmCommand::FocusWorkspace(_)
        | WmCommand::FocusWorkspaceNumber(_)
        | WmCommand::FocusWorkspaceNoBackAndForth { .. }
        | WmCommand::MoveToWorkspace(_)
        | WmCommand::MoveToWorkspaceNumber(_)
        | WmCommand::MoveToOutput(_)
        | WmCommand::MoveToMark(_)
        | WmCommand::MoveWorkspaceToOutput(_)
        | WmCommand::RenameWorkspace { .. }
        | WmCommand::MoveToScratchpad
        | WmCommand::ToggleScratchpad
        | WmCommand::KillFocused
        | WmCommand::Mark { .. }
        | WmCommand::Unmark(_)
        | WmCommand::FocusMark(_)
        | WmCommand::SwapContainer(_)
        | WmCommand::DropWindow { .. }
        | WmCommand::Resize { .. }
        | WmCommand::ResizeSet { .. }
        | WmCommand::FocusOutput(_)
        | WmCommand::FocusOutputName(_) => (&[ArrangeWindows], Reach::Windows),
    };
    Needs {
        capabilities,
        reach,
    }
}

pub(super) fn check_commands_capabilities(
    id: &Value,
    session: &SessionIdentity,
    commands: &[WmCommand],
    approved: bool,
) -> Result<(), Box<JsonRpcResponse>> {
    require_cap(id, &session.capabilities, Capability::ArrangeWindows)?;
    for needs in commands.iter().map(command_needs) {
        // Checked before a request could wait for approval, with the session that made it.
        if needs.reach == Reach::Session && !approved && !session.can_administer_tokens() {
            return Err(Box::new(JsonRpcResponse::err(
                id.clone(),
                ERR_PERMISSION_DENIED,
                "an agent with a token can run only commands that arrange windows and \
                 workspaces, and `exec` with the right `spawn`",
            )));
        }
        for cap in needs.capabilities {
            require_cap(id, &session.capabilities, *cap)?;
        }
    }
    Ok(())
}

fn extract_audit_context(params: &Value, wm: &WmState) -> (Option<String>, Vec<u64>, bool) {
    let mut windows = Vec::new();
    if let Some(wid) = params.get("window_id").and_then(Value::as_u64) {
        windows.push(wid);
    }
    let workspace = params
        .get("workspace")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .or_else(|| {
            params
                .get("filter")
                .and_then(|f| f.get("workspace"))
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
        .unwrap_or(false);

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
    let (workspace, windows, is_dry_run) = extract_audit_context(&req.params, backend.wm());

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
        return SessionRpcOutcome::Reply(JsonRpcResponse::err(id, ERR_PERMISSION_DENIED, msg));
    }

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
            if let Err(err) = require_cap(&id, &session.capabilities, Capability::CaptureWindow)
                .and_then(|()| refuse_unapproved_watching(&id, &session.capabilities))
            {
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
            None => (AuditOutcome::Allowed, None),
        },
        SessionRpcOutcome::Subscribed { .. }
        | SessionRpcOutcome::Unsubscribed { .. }
        | SessionRpcOutcome::ArmWait { .. }
        | SessionRpcOutcome::ArmVisualWait { .. } => (AuditOutcome::Allowed, None),
        SessionRpcOutcome::NoReply => return outcome,
    };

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
            return Err(Box::new(JsonRpcResponse::err(
                id.clone(),
                ERR_PERMISSION_DENIED,
                reason,
            )));
        }
        FocusGuardVerdict::DeferToApproval(reason) => {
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
    for cap in commands.iter().flat_map(|c| command_needs(c).capabilities) {
        if !caps.contains(cap) {
            caps.push(*cap);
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
    if let Some(res) = input::try_dispatch(id, req, session, backend, bypass_gates) {
        return res;
    }
    if let Some(res) = governance::try_dispatch(id, req, session, backend, bypass_gates) {
        return res;
    }
    Err(Box::new(JsonRpcResponse::err(
        id.clone(),
        ERR_METHOD_NOT_FOUND,
        crate::removed::removed_message(&req.method)
            .unwrap_or_else(|| format!("unknown method `{}`", req.method)),
    )))
}
