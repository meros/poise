use poise_wm::{CommandError, WmCommand, WmEvent, WmState, WorkspaceId, parse_sway_commands};
use serde_json::json;

use crate::protocol::{EventType, IpcError, IpcMessage, MessageType};
use crate::types::{
    CommandReply, IpcVersion, SubscribeReply, default_inputs, default_seats, serialize_outputs,
    serialize_tree, serialize_workspaces, window_node, workspace_node,
};

/// Compositor session facts the router needs beyond `WmState`.
#[derive(Debug, Clone, Copy)]
pub struct IpcSessionInfo<'a> {
    /// Active composition mode (`normal`, `overview`, ...).
    pub mode_name: &'a str,
    /// Raw config text for `GET_CONFIG`.
    pub config_text: &'a str,
    /// XKB layout descriptions (e.g. `"Swedish"`, `"English (US)"`), as waybar `sway/language`
    /// expects them in `xkb_layout_names`.
    pub xkb_layouts: &'a [String],
    pub xkb_active_layout: usize,
}

impl Default for IpcSessionInfo<'_> {
    fn default() -> Self {
        Self {
            mode_name: "normal",
            config_text: "",
            xkb_layouts: &[],
            xkb_active_layout: 0,
        }
    }
}

/// Result of routing a single incoming IPC message.
#[derive(Debug)]
pub struct IpcCommandOutcome {
    pub reply: IpcMessage,
    pub wm_events: Vec<WmEvent>,
    pub subscribed_events: Vec<EventType>,
}

/// Pure, transport-agnostic IPC request router.
pub struct IpcRouter;

impl IpcRouter {
    pub fn handle_message(
        msg: &IpcMessage,
        wm: &mut WmState,
        session: &IpcSessionInfo<'_>,
    ) -> Result<IpcCommandOutcome, IpcError> {
        let active_mode_name = session.mode_name;
        let config_text = session.config_text;
        let Some(kind) = MessageType::from_raw(msg.msg_type) else {
            let reply = serde_json::to_vec(&json!({
                "success": false,
                "error": format!("unsupported IPC message type {}", msg.msg_type)
            }))?;
            return Ok(IpcCommandOutcome {
                reply: IpcMessage {
                    msg_type: msg.msg_type,
                    payload: reply,
                },
                wm_events: Vec::new(),
                subscribed_events: Vec::new(),
            });
        };

        match kind {
            MessageType::RunCommand => {
                let text = msg.payload_str()?;
                let mut wm_events = Vec::new();
                let replies = match parse_sway_commands(text) {
                    Ok(cmds) => {
                        let mut replies = Vec::with_capacity(cmds.len());
                        for cmd in cmds {
                            let (events, result) = wm.try_apply(cmd);
                            wm_events.extend(events);
                            let ends_list = result.as_ref().is_err_and(CommandError::ends_list);
                            replies.push(CommandReply::from(result));
                            if ends_list {
                                break;
                            }
                        }
                        replies
                    }
                    Err(err) => vec![CommandReply::from(Err(CommandError::invalid(
                        err.to_string(),
                    )))],
                };
                Ok(IpcCommandOutcome {
                    reply: IpcMessage::new(MessageType::RunCommand, serde_json::to_vec(&replies)?),
                    wm_events,
                    subscribed_events: Vec::new(),
                })
            }
            MessageType::GetWorkspaces => {
                let data = serde_json::to_vec(&serialize_workspaces(wm))?;
                Ok(IpcCommandOutcome {
                    reply: IpcMessage::new(MessageType::GetWorkspaces, data),
                    wm_events: Vec::new(),
                    subscribed_events: Vec::new(),
                })
            }
            MessageType::GetOutputs => {
                let data = serde_json::to_vec(&serialize_outputs(wm))?;
                Ok(IpcCommandOutcome {
                    reply: IpcMessage::new(MessageType::GetOutputs, data),
                    wm_events: Vec::new(),
                    subscribed_events: Vec::new(),
                })
            }
            MessageType::GetTree => {
                let data = serde_json::to_vec(&serialize_tree(wm))?;
                Ok(IpcCommandOutcome {
                    reply: IpcMessage::new(MessageType::GetTree, data),
                    wm_events: Vec::new(),
                    subscribed_events: Vec::new(),
                })
            }
            MessageType::GetMarks => {
                let marks: Vec<&String> = wm
                    .containers
                    .values()
                    .flat_map(|c| c.marks.iter())
                    .collect();
                Ok(IpcCommandOutcome {
                    reply: IpcMessage::new(MessageType::GetMarks, serde_json::to_vec(&marks)?),
                    wm_events: Vec::new(),
                    subscribed_events: Vec::new(),
                })
            }
            MessageType::GetVersion => {
                let data = serde_json::to_vec(&IpcVersion::default())?;
                Ok(IpcCommandOutcome {
                    reply: IpcMessage::new(MessageType::GetVersion, data),
                    wm_events: Vec::new(),
                    subscribed_events: Vec::new(),
                })
            }
            MessageType::GetBindingModes => {
                let mut modes: Vec<&str> = Vec::new();
                for m in ["default", active_mode_name, wm.active_binding_mode.as_str()] {
                    if !m.is_empty() && !modes.contains(&m) {
                        modes.push(m);
                    }
                }
                Ok(IpcCommandOutcome {
                    reply: IpcMessage::new(
                        MessageType::GetBindingModes,
                        serde_json::to_vec(&modes)?,
                    ),
                    wm_events: Vec::new(),
                    subscribed_events: Vec::new(),
                })
            }
            MessageType::GetBindingState => {
                let data = serde_json::to_vec(&json!({ "name": wm.active_binding_mode }))?;
                Ok(IpcCommandOutcome {
                    reply: IpcMessage::new(MessageType::GetBindingState, data),
                    wm_events: Vec::new(),
                    subscribed_events: Vec::new(),
                })
            }
            MessageType::GetInputs => {
                let data = serde_json::to_vec(&default_inputs(
                    session.xkb_layouts,
                    session.xkb_active_layout,
                ))?;
                Ok(IpcCommandOutcome {
                    reply: IpcMessage::new(MessageType::GetInputs, data),
                    wm_events: Vec::new(),
                    subscribed_events: Vec::new(),
                })
            }
            MessageType::GetSeats => {
                let data = serde_json::to_vec(&default_seats(
                    wm,
                    session.xkb_layouts,
                    session.xkb_active_layout,
                ))?;
                Ok(IpcCommandOutcome {
                    reply: IpcMessage::new(MessageType::GetSeats, data),
                    wm_events: Vec::new(),
                    subscribed_events: Vec::new(),
                })
            }
            MessageType::GetConfig => {
                let data = serde_json::to_vec(&json!({ "config": config_text }))?;
                Ok(IpcCommandOutcome {
                    reply: IpcMessage::new(MessageType::GetConfig, data),
                    wm_events: Vec::new(),
                    subscribed_events: Vec::new(),
                })
            }
            MessageType::Subscribe => {
                let names: Vec<String> = serde_json::from_slice(&msg.payload)?;
                let mut subscribed = Vec::new();
                let mut all_valid = true;
                for name in names {
                    if let Some(ev) = EventType::from_name(&name) {
                        subscribed.push(ev);
                    } else {
                        all_valid = false;
                    }
                }
                let data = serde_json::to_vec(&SubscribeReply { success: all_valid })?;
                Ok(IpcCommandOutcome {
                    reply: IpcMessage::new(MessageType::Subscribe, data),
                    wm_events: Vec::new(),
                    subscribed_events: subscribed,
                })
            }
            MessageType::SendTick => {
                let data = serde_json::to_vec(&json!({ "success": true }))?;
                Ok(IpcCommandOutcome {
                    reply: IpcMessage::new(MessageType::SendTick, data),
                    wm_events: Vec::new(),
                    subscribed_events: Vec::new(),
                })
            }
            MessageType::GetBarConfig => {
                let data = serde_json::to_vec(&json!([]))?;
                Ok(IpcCommandOutcome {
                    reply: IpcMessage::new(MessageType::GetBarConfig, data),
                    wm_events: Vec::new(),
                    subscribed_events: Vec::new(),
                })
            }
            MessageType::Sync => {
                let _ = WmCommand::Nop(None);
                let data = serde_json::to_vec(&json!({ "success": true }))?;
                Ok(IpcCommandOutcome {
                    reply: IpcMessage::new(MessageType::Sync, data),
                    wm_events: Vec::new(),
                    subscribed_events: Vec::new(),
                })
            }
        }
    }

    /// Encode a `WmEvent` like Sway does, with full `container`/`current` nodes taken from `wm`
    /// (i3ipc libraries, swayr and waybar read them). Falls back to the minimal encoding when the
    /// node no longer exists (closed windows).
    #[must_use]
    pub fn encode_wm_event_with_state(
        event: &WmEvent,
        wm: &WmState,
    ) -> Option<(EventType, IpcMessage)> {
        let window_event = |change: &str, window: poise_wm::WindowId| {
            let container = window_node(wm, window).map_or_else(
                || json!({ "window_id": window.raw(), "type": "con" }),
                |node| serde_json::to_value(node).unwrap_or_default(),
            );
            let payload = json!({ "change": change, "container": container })
                .to_string()
                .into_bytes();
            Some((
                EventType::Window,
                IpcMessage::event(EventType::Window, payload),
            ))
        };
        let workspace_event = |change: &str, workspace: WorkspaceId, name: &str| {
            let current = workspace_node(wm, workspace).map_or_else(
                || json!({ "name": name, "type": "workspace" }),
                |node| serde_json::to_value(node).unwrap_or_default(),
            );
            let payload = json!({ "change": change, "current": current, "old": null })
                .to_string()
                .into_bytes();
            Some((
                EventType::Workspace,
                IpcMessage::event(EventType::Workspace, payload),
            ))
        };
        match event {
            WmEvent::WorkspaceChanged { workspace, name } => {
                workspace_event("focus", *workspace, name)
            }
            WmEvent::WorkspaceDestroyed { workspace, name } => {
                workspace_event("empty", *workspace, name)
            }
            WmEvent::WorkspaceRenamed { workspace, name } => {
                workspace_event("rename", *workspace, name)
            }
            WmEvent::WorkspaceMoved { workspace, name } => {
                workspace_event("move", *workspace, name)
            }
            WmEvent::WindowOpened { window, .. } => window_event("new", *window),
            WmEvent::WindowClosed { window } => window_event("close", *window),
            WmEvent::WindowTitleChanged { window } => window_event("title", *window),
            WmEvent::FocusChanged {
                window: Some(window),
            } => window_event("focus", *window),
            _ => Self::encode_wm_event(event),
        }
    }

    /// Sway `shutdown` event sent to subscribers when the compositor exits.
    #[must_use]
    pub fn shutdown_event() -> IpcMessage {
        IpcMessage::event(
            EventType::Shutdown,
            json!({ "change": "exit" }).to_string().into_bytes(),
        )
    }

    /// Encode a `WmEvent` into zero or more Sway-compatible IPC event frames.
    #[must_use]
    pub fn encode_wm_event(event: &WmEvent) -> Option<(EventType, IpcMessage)> {
        match event {
            WmEvent::WorkspaceChanged { name, .. } => {
                let payload = json!({
                    "change": "focus",
                    "current": { "name": name }
                })
                .to_string()
                .into_bytes();
                Some((
                    EventType::Workspace,
                    IpcMessage::event(EventType::Workspace, payload),
                ))
            }
            WmEvent::WindowOpened { window, .. } => {
                let payload = json!({
                    "change": "new",
                    "container": { "window_id": window.raw() }
                })
                .to_string()
                .into_bytes();
                Some((
                    EventType::Window,
                    IpcMessage::event(EventType::Window, payload),
                ))
            }
            WmEvent::WindowTitleChanged { window } => {
                let payload = json!({
                    "change": "title",
                    "container": { "window_id": window.raw() }
                })
                .to_string()
                .into_bytes();
                Some((
                    EventType::Window,
                    IpcMessage::event(EventType::Window, payload),
                ))
            }
            WmEvent::WindowClosed { window } => {
                let payload = json!({
                    "change": "close",
                    "container": { "window_id": window.raw() }
                })
                .to_string()
                .into_bytes();
                Some((
                    EventType::Window,
                    IpcMessage::event(EventType::Window, payload),
                ))
            }
            WmEvent::FocusChanged { window } => {
                let payload = json!({
                    "change": "focus",
                    "container": { "window_id": window.map(poise_wm::WindowId::raw) }
                })
                .to_string()
                .into_bytes();
                Some((
                    EventType::Window,
                    IpcMessage::event(EventType::Window, payload),
                ))
            }
            WmEvent::OverviewToggled => {
                let payload = json!({ "change": "overview" }).to_string().into_bytes();
                Some((EventType::Mode, IpcMessage::event(EventType::Mode, payload)))
            }
            WmEvent::BindingModeChanged { mode } => {
                let payload = json!({ "change": mode, "pango_markup": false })
                    .to_string()
                    .into_bytes();
                Some((EventType::Mode, IpcMessage::event(EventType::Mode, payload)))
            }
            WmEvent::NopTriggered { payload: cmd } => {
                let payload = json!({
                    "change": "run",
                    "binding": {
                        "command": format!("nop {cmd}"),
                        "event_state_mask": ["Mod4"],
                        "input_code": 0,
                        "symbol": "space",
                        "input_type": "keyboard"
                    }
                })
                .to_string()
                .into_bytes();
                Some((
                    EventType::Binding,
                    IpcMessage::event(EventType::Binding, payload),
                ))
            }
            WmEvent::OutputAdded(_) | WmEvent::OutputRemoved(_) => {
                let payload = json!({ "change": "unspecified" }).to_string().into_bytes();
                Some((
                    EventType::Output,
                    IpcMessage::event(EventType::Output, payload),
                ))
            }
            WmEvent::ReloadRequested => {
                let payload = json!({ "first": false, "payload": "reload" })
                    .to_string()
                    .into_bytes();
                Some((EventType::Tick, IpcMessage::event(EventType::Tick, payload)))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use poise_math::Rect;

    use super::*;
    use crate::types::IpcTreeNode;

    #[test]
    fn router_handles_tree_workspaces_and_commands() {
        let mut wm = WmState::new();
        wm.add_output("HEADLESS-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
        let _ = wm.open_window("shell", "foot");

        let tree_out = IpcRouter::handle_message(
            &IpcMessage::new(MessageType::GetTree, Vec::new()),
            &mut wm,
            &IpcSessionInfo::default(),
        )
        .expect("get_tree");
        let tree: IpcTreeNode = serde_json::from_slice(&tree_out.reply.payload).expect("json");
        assert_eq!(tree.node_type, "root");
        assert_eq!(tree.nodes.len(), 1);
        assert_eq!(tree.nodes[0].nodes[0].nodes.len(), 1);

        let cmd_out = IpcRouter::handle_message(
            &IpcMessage::new(MessageType::RunCommand, b"workspace 2".to_vec()),
            &mut wm,
            &IpcSessionInfo::default(),
        )
        .expect("run_command");
        let replies: Vec<CommandReply> =
            serde_json::from_slice(&cmd_out.reply.payload).expect("replies");
        assert!(replies[0].success);
        assert_eq!(wm.workspaces.len(), 2);
    }
}
