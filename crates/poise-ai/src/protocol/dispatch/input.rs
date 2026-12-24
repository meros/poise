//! Injected keyboard and pointer input for one window.

use poise_wm::WindowId;
use serde_json::{Value, json};

use super::super::backend::AiControlBackend;
use super::super::dto::{ERR_INVALID_PARAMS, ERR_NOT_FOUND, JsonRpcRequest, JsonRpcResponse};
use super::{
    GateDecision, check_action_gates, parse_params, require_cap, require_window_in_scope,
    window_workspace_name,
};
use crate::capabilities::Capability;
use crate::session::SessionIdentity;
use crate::virtual_input::{
    ClickWindowParams, KeyStroke, ScrollWindowParams, SendKeyParams, TypeTextParams,
    VirtualInputCommand, VirtualModifiers, encode_text_to_keystrokes, parse_key_name,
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
        _ => unreachable!("guarded by try_dispatch"),
    }
}
