//! The answers to sway's IPC messages, and the events for subscribers. It knows no socket.

use poise_types::ConfigReport;
use poise_wm::{News, NodeId, PinEvent, PinInfo, WindowId, WmEvent, WmState, WorkspaceId};
use serde_json::{Value, json};

use crate::protocol::{EventType, IpcError, IpcMessage, MessageType};
use crate::types::{
    CommandReply, DrawnFrames, IpcTreeNode, IpcVersion, SubscribeReply, apply_drawn,
    closed_window_node, closed_workspace_node, container_node, serialize_input, serialize_outputs,
    serialize_seats, serialize_tree, serialize_workspaces, window_node, workspace_node,
};

/// Compositor session facts the router needs beyond `WmState`.
#[derive(Debug, Clone, Copy)]
pub struct IpcSessionInfo<'a> {
    /// Active composition mode (`normal`, `overview`, ...).
    pub mode_name: &'a str,
    /// The binding modes of the config, for `GET_BINDING_MODES`.
    pub binding_modes: &'a [&'a str],
    /// Raw config text for `GET_CONFIG`.
    pub config_text: &'a str,
    /// The path of the config file for `GET_VERSION`; empty without one.
    pub config_path: &'a str,
    /// What the look draws for each window. `None` reports the WM's own border and a
    /// `window_rect` that is the whole container.
    pub drawn: Option<&'a DrawnFrames>,
}

impl Default for IpcSessionInfo<'_> {
    fn default() -> Self {
        Self {
            mode_name: "normal",
            binding_modes: &[],
            config_text: "",
            config_path: "",
            drawn: None,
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
                let (wm_events, results) = wm.run_commands_told(text);
                let replies: Vec<CommandReply> =
                    results.into_iter().map(CommandReply::from).collect();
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
                let mut tree = serialize_tree(wm);
                if let Some(drawn) = session.drawn {
                    apply_drawn(&mut tree, drawn);
                }
                let data = serde_json::to_vec(&tree)?;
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
                let data = serde_json::to_vec(&IpcVersion {
                    loaded_config_file_name: session.config_path.to_string(),
                    ..IpcVersion::default()
                })?;
                Ok(IpcCommandOutcome {
                    reply: IpcMessage::new(MessageType::GetVersion, data),
                    wm_events: Vec::new(),
                    subscribed_events: Vec::new(),
                })
            }
            MessageType::GetBindingModes => {
                let mut modes = vec!["default"];
                let active = [active_mode_name, wm.active_binding_mode.as_str()];
                for &m in session.binding_modes.iter().chain(&active) {
                    // `normal` is Poise's word for no mode of its own, such as the overview.
                    if !m.is_empty() && m != "normal" && !modes.contains(&m) {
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
                let inputs: Vec<_> = wm.input_devices.iter().map(serialize_input).collect();
                let data = serde_json::to_vec(&inputs)?;
                Ok(IpcCommandOutcome {
                    reply: IpcMessage::new(MessageType::GetInputs, data),
                    wm_events: Vec::new(),
                    subscribed_events: Vec::new(),
                })
            }
            MessageType::GetSeats => {
                let data = serde_json::to_vec(&serialize_seats(wm))?;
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
                let names = serde_json::from_slice::<Vec<String>>(&msg.payload);
                let mut subscribed = Vec::new();
                let mut all_valid = names.is_ok();
                for name in names.unwrap_or_default() {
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
                let payload = msg.payload_str()?.to_string();
                let data = serde_json::to_vec(&json!({ "success": true }))?;
                Ok(IpcCommandOutcome {
                    reply: IpcMessage::new(MessageType::SendTick, data),
                    wm_events: vec![WmEvent::NopTriggered {
                        payload,
                        binding: None,
                        is_tick: true,
                    }],
                    subscribed_events: Vec::new(),
                })
            }
            MessageType::GetBarConfig => {
                // There are no bars: `bar` in the config is not supported.
                let data = serde_json::to_vec(&if msg.payload.is_empty() {
                    json!([])
                } else {
                    json!({ "success": false, "error": "No bar with that ID" })
                })?;
                Ok(IpcCommandOutcome {
                    reply: IpcMessage::new(MessageType::GetBarConfig, data),
                    wm_events: Vec::new(),
                    subscribed_events: Vec::new(),
                })
            }
            MessageType::PoiseInspect => {
                // What the shell and the engine know, they have answered before this.
                let data = serde_json::to_vec(&json!({
                    "success": false,
                    "error": format!("nothing inside Poise is called '{}'", msg.payload_str()?)
                }))?;
                Ok(IpcCommandOutcome {
                    reply: IpcMessage::new(MessageType::PoiseInspect, data),
                    wm_events: Vec::new(),
                    subscribed_events: Vec::new(),
                })
            }
            MessageType::Sync => {
                // Sway answers so too: `sync` is for X11.
                let data = serde_json::to_vec(&json!({ "success": false }))?;
                Ok(IpcCommandOutcome {
                    reply: IpcMessage::new(MessageType::Sync, data),
                    wm_events: Vec::new(),
                    subscribed_events: Vec::new(),
                })
            }
        }
    }

    /// Encode the events of one batch as Sway does. `window` and `workspace` events carry the full
    /// node: clients such as swayipc drop the connection when a field like `id` is missing.
    ///
    /// `wm` is the state after the whole batch, so a node can be gone by now. It is then taken
    /// from the event in the batch that removed it; without one, the event is left out.
    ///
    /// `drawn` is what the look draws, as in [`IpcSessionInfo::drawn`]; a closed window reports
    /// what was drawn for it last, when `drawn` still has it.
    #[must_use]
    pub fn encode_wm_events(
        events: &[WmEvent],
        wm: &WmState,
        drawn: Option<&DrawnFrames>,
    ) -> Vec<(EventType, IpcMessage)> {
        events
            .iter()
            .filter_map(|event| encode_event(event, events, wm, drawn))
            .collect()
    }

    /// Whether an event of `events` carries a window or workspace node, which reports what is
    /// drawn ([`IpcSessionInfo::drawn`]).
    #[must_use]
    pub fn events_carry_nodes(events: &[WmEvent]) -> bool {
        events.iter().any(|event| {
            matches!(
                event,
                WmEvent::WindowOpened { .. }
                    | WmEvent::WindowClosed { .. }
                    | WmEvent::WindowTitleChanged { .. }
                    | WmEvent::FocusChanged { .. }
                    | WmEvent::ContainerChanged { .. }
                    | WmEvent::WorkspaceChanged { .. }
                    | WmEvent::WorkspaceCreated { .. }
                    | WmEvent::WorkspaceDestroyed { .. }
                    | WmEvent::WorkspaceRenamed { .. }
                    | WmEvent::WorkspaceMoved { .. }
                    | WmEvent::WorkspaceUrgent { .. }
            )
        })
    }

    /// What became of the config when it was last read, for a client that subscribes to
    /// `poise_config`: the errors from the start are there before any client is.
    #[must_use]
    pub fn first_config_event(report: &ConfigReport) -> IpcMessage {
        let payload = config_payload(report, true).to_string().into_bytes();
        IpcMessage::event(EventType::PoiseConfig, payload)
    }

    /// The pins there are, for a client that subscribes to `poise_pins`.
    #[must_use]
    pub fn first_pins_event(wm: &WmState) -> IpcMessage {
        let payload = pins_payload(wm, PinEvent::Update, None, true);
        IpcMessage::event(EventType::PoisePins, payload.to_string().into_bytes())
    }

    /// Sway's first `tick` event, which a client gets when it subscribes to them: what it does
    /// from then on is seen by the client.
    #[must_use]
    pub fn first_tick_event() -> IpcMessage {
        IpcMessage::event(
            EventType::Tick,
            json!({ "first": true, "payload": "" })
                .to_string()
                .into_bytes(),
        )
    }

    /// Sway `shutdown` event sent to subscribers when the compositor exits.
    #[must_use]
    pub fn shutdown_event() -> IpcMessage {
        IpcMessage::event(
            EventType::Shutdown,
            json!({ "change": "exit" }).to_string().into_bytes(),
        )
    }
}

/// Node of `window` now, or as it was when an event in `batch` closed it.
fn window_or_closed(batch: &[WmEvent], wm: &WmState, window: WindowId) -> Option<IpcTreeNode> {
    window_node(wm, window).or_else(|| {
        batch.iter().find_map(|event| match event {
            WmEvent::WindowClosed { window: w, last } if *w == window => {
                Some(closed_window_node(last))
            }
            _ => None,
        })
    })
}

/// Node of `node` now, or as it was when an event in `batch` closed its window.
fn container_or_closed(batch: &[WmEvent], wm: &WmState, node: NodeId) -> Option<IpcTreeNode> {
    container_node(wm, node).or_else(|| {
        batch.iter().find_map(|event| match event {
            WmEvent::WindowClosed { last, .. } if last.container.id == node => {
                Some(closed_window_node(last))
            }
            _ => None,
        })
    })
}

/// Node of `workspace` now, or as it was when an event in `batch` removed it.
fn workspace_or_closed(
    batch: &[WmEvent],
    wm: &WmState,
    workspace: WorkspaceId,
) -> Option<IpcTreeNode> {
    workspace_node(wm, workspace).or_else(|| {
        batch.iter().find_map(|event| match event {
            WmEvent::WorkspaceDestroyed {
                workspace: w, last, ..
            } if *w == workspace => Some(closed_workspace_node(last)),
            _ => None,
        })
    })
}

fn encode_event(
    event: &WmEvent,
    batch: &[WmEvent],
    wm: &WmState,
    drawn: Option<&DrawnFrames>,
) -> Option<(EventType, IpcMessage)> {
    let as_drawn = |mut node: IpcTreeNode| {
        if let Some(drawn) = drawn {
            apply_drawn(&mut node, drawn);
        }
        node
    };
    let window = |change: &str, container: IpcTreeNode| {
        let payload = json!({ "change": change, "container": as_drawn(container) });
        (EventType::Window, payload)
    };
    let workspace = |change: &str, current: IpcTreeNode, old: Option<IpcTreeNode>| {
        let payload = json!({
            "change": change,
            "current": as_drawn(current),
            "old": old.map(as_drawn),
        });
        (EventType::Workspace, payload)
    };
    let (event_type, payload) = match event {
        WmEvent::WindowOpened { window: id, .. } => {
            window("new", window_or_closed(batch, wm, *id)?)
        }
        WmEvent::WindowClosed { last, .. } => window("close", closed_window_node(last)),
        WmEvent::WindowTitleChanged { window: id } => {
            window("title", window_or_closed(batch, wm, *id)?)
        }
        // As in sway, there is no `window` event when nothing gets the focus.
        WmEvent::FocusChanged { window: id } => {
            window("focus", window_or_closed(batch, wm, (*id)?)?)
        }
        WmEvent::ContainerChanged { node, change } => {
            window(change.sway_name(), container_or_closed(batch, wm, *node)?)
        }
        WmEvent::WorkspaceChanged { workspace: id, .. } => {
            let old = wm
                .previous_workspace_id
                .filter(|old_id| old_id != id)
                .and_then(|old_id| workspace_or_closed(batch, wm, old_id));
            workspace("focus", workspace_or_closed(batch, wm, *id)?, old)
        }
        WmEvent::WorkspaceCreated { workspace: id, .. } => {
            workspace("init", workspace_or_closed(batch, wm, *id)?, None)
        }
        WmEvent::WorkspaceDestroyed { last, .. } => {
            workspace("empty", closed_workspace_node(last), None)
        }
        WmEvent::WorkspaceRenamed { workspace: id, .. } => {
            workspace("rename", workspace_or_closed(batch, wm, *id)?, None)
        }
        WmEvent::WorkspaceMoved { workspace: id, .. } => {
            workspace("move", workspace_or_closed(batch, wm, *id)?, None)
        }
        WmEvent::WorkspaceUrgent { workspace: id } => {
            workspace("urgent", workspace_or_closed(batch, wm, *id)?, None)
        }
        WmEvent::OverviewShown(open) => (
            EventType::PoiseOverview,
            json!({ "change": if *open { "open" } else { "close" } }),
        ),
        WmEvent::PinsChanged { change, pin } => (
            EventType::PoisePins,
            pins_payload(wm, *change, pin.as_deref(), false),
        ),
        WmEvent::News {
            workspace: id,
            news,
            by_binding,
        } => (
            EventType::PoiseNews,
            news_payload(wm, *id, *news, *by_binding)?,
        ),
        WmEvent::ConfigRead(report) => (EventType::PoiseConfig, config_payload(report, false)),
        WmEvent::InputChanged { change, device } => (
            EventType::Input,
            json!({ "change": change.as_str(), "input": serialize_input(device) }),
        ),
        WmEvent::BindingModeChanged { mode } => (
            EventType::Mode,
            json!({ "change": mode, "pango_markup": false }),
        ),
        WmEvent::NopTriggered {
            payload,
            is_tick: true,
            ..
        } => (
            EventType::Tick,
            json!({ "first": false, "payload": payload }),
        ),
        WmEvent::NopTriggered {
            payload,
            binding,
            is_tick: false,
        } => {
            let (mask, input_code, symbol, input_type) = match binding {
                Some(info) => (
                    info.event_state_mask.clone(),
                    info.input_code,
                    info.symbol.clone(),
                    info.input_type.as_str(),
                ),
                None => (Vec::new(), 0, None, "keyboard"),
            };
            (
                EventType::Binding,
                json!({
                    "change": "run",
                    "binding": {
                        "command": format!("nop {payload}"),
                        "event_state_mask": mask,
                        "input_code": input_code,
                        "symbol": symbol,
                        "input_type": input_type
                    }
                }),
            )
        }
        WmEvent::OutputAdded(_)
        | WmEvent::OutputRemoved(_)
        | WmEvent::OutputPowerChanged { .. } => {
            (EventType::Output, json!({ "change": "unspecified" }))
        }
        WmEvent::ReloadRequested => (
            // As sway: a client that set something at run time sets it again.
            EventType::Workspace,
            json!({ "change": "reload", "old": null, "current": null }),
        ),
        _ => return None,
    };
    let payload = payload.to_string().into_bytes();
    Some((event_type, IpcMessage::event(event_type, payload)))
}

/// The `poise_pins` event: what happened, and all pins as they are now.
fn pins_payload(wm: &WmState, change: PinEvent, pin: Option<&PinInfo>, first: bool) -> Value {
    json!({
        "change": change.as_str(),
        "first": first,
        "pin": pin,
        "pins": wm.pin_infos(),
        "tucked": wm.pins.tucked(),
    })
}

/// The `poise_news` event. `None` when the workspace is gone or on no output: nobody sees it then.
fn news_payload(wm: &WmState, id: WorkspaceId, news: News, by_binding: bool) -> Option<Value> {
    let workspace = wm.workspaces.get(&id)?;
    let output = wm.outputs.get(&workspace.output?)?;
    let now = wm.layout_shown(id);
    let (old, new, container) = match news {
        News::Layout { old, new } => (old, new, None),
        News::Container { old, new } => (now, now, Some((old, new))),
        News::NotShown(_) => (now, now, None),
    };
    let asked = match news {
        News::NotShown(why) => Some(why.asked.name()),
        News::Layout { .. } | News::Container { .. } => None,
    };
    Some(json!({
        "topic": news.topic(),
        "text": news.text(),
        "done": news.done(),
        "by": if by_binding { "binding" } else { "command" },
        "workspace": workspace.name,
        "output": output.name,
        "visible": output.active_workspace == id,
        "layout": new.name(),
        "old": old.name(),
        "container": container.map(|(_, new)| new.sway_name()),
        "old_container": container.map(|(old, _)| old.sway_name()),
        "asked": asked,
    }))
}

/// The `poise_config` event. `first`: nothing was read just now, the client only subscribed.
fn config_payload(report: &ConfigReport, first: bool) -> Value {
    json!({
        "change": if report.failed() { "failed" } else { "loaded" },
        "first": first,
        "path": report.path,
        "in_force": report.in_force,
        "errors": report.errors,
        "warnings": report.warnings,
    })
}

#[cfg(test)]
mod tests {
    use poise_math::Rect;

    use super::*;

    #[test]
    fn output_power_change_is_an_output_event_as_in_sway() {
        let (wm, id) = {
            let mut wm = WmState::new();
            let (id, _) = wm.add_output("DP-1", Rect::new(0.0, 0.0, 800.0, 600.0), 1.0);
            (wm, id)
        };
        let event = WmEvent::OutputPowerChanged {
            output: id,
            power: false,
        };
        let (kind, _) =
            encode_event(&event, std::slice::from_ref(&event), &wm, None).expect("an event");
        assert_eq!(kind, EventType::Output);
    }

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
        // The scratchpad comes first, as in sway.
        assert_eq!(tree.nodes.len(), 2);
        assert_eq!(tree.nodes[1].nodes[0].nodes.len(), 1);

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
