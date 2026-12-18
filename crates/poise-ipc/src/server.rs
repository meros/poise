use poise_wm::{WmCommand, WmEvent, WmState, parse_sway_commands};
use serde_json::json;

use crate::protocol::{EventType, IpcError, IpcMessage, MessageType};
use crate::types::{
    CommandReply, IpcVersion, SubscribeReply, default_inputs, default_seats, serialize_outputs,
    serialize_tree, serialize_workspaces,
};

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
        active_mode_name: &str,
        config_text: &str,
    ) -> Result<IpcCommandOutcome, IpcError> {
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
                    Ok(cmds) => cmds
                        .into_iter()
                        .map(|cmd| {
                            wm_events.extend(wm.apply(cmd));
                            CommandReply {
                                success: true,
                                error: None,
                            }
                        })
                        .collect::<Vec<_>>(),
                    Err(err) => vec![CommandReply {
                        success: false,
                        error: Some(err.to_string()),
                    }],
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
                let modes = vec!["default", active_mode_name, &wm.active_binding_mode];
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
                let data = serde_json::to_vec(&default_inputs("Swedish"))?;
                Ok(IpcCommandOutcome {
                    reply: IpcMessage::new(MessageType::GetInputs, data),
                    wm_events: Vec::new(),
                    subscribed_events: Vec::new(),
                })
            }
            MessageType::GetSeats => {
                let data = serde_json::to_vec(&default_seats(wm, "Swedish"))?;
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
            "normal",
            "",
        )
        .expect("get_tree");
        let tree: IpcTreeNode = serde_json::from_slice(&tree_out.reply.payload).expect("json");
        assert_eq!(tree.node_type, "root");
        assert_eq!(tree.nodes.len(), 1);
        assert_eq!(tree.nodes[0].nodes[0].nodes.len(), 1);

        let cmd_out = IpcRouter::handle_message(
            &IpcMessage::new(MessageType::RunCommand, b"workspace 2".to_vec()),
            &mut wm,
            "normal",
            "",
        )
        .expect("run_command");
        let replies: Vec<CommandReply> =
            serde_json::from_slice(&cmd_out.reply.payload).expect("replies");
        assert!(replies[0].success);
        assert_eq!(wm.workspaces.len(), 2);
    }
}
