//! Sway IPC, the i3 shell's own control socket (`docs/internals/ENGINE_AND_SHELL.md`).
//!
//! The shell owns the socket, the framing, the subscriptions and the routing of every request:
//! the Sway messages go to [`poise_ipc::IpcRouter`] and the WM, and the engine's `poise_*`
//! commands go to the engine (`poise_shell::Effect::EngineCommand`: its captures and test input).
//! The client waits until the engine replies ([`engine_reply`]); a command the engine does not
//! know goes to the WM then. The engine knows nothing of the wire format.
//!
//! Looking inside Poise is a message of its own, `PoiseInspect` ([`inspect`]), and no command: what
//! is only Poise's does not belong in sway's protocol (`docs/SWAY_PARITY.md`, Two rules).
//!
//! Trees and events report what the look draws ([`drawn_frames`]), as Sway does: the border a
//! status or a rule widened, and a `window_rect` inside of the frame.

mod server;
mod visuals;

use std::collections::VecDeque;
use std::path::PathBuf;

use poise_desktop::{Desktop, Look};
use poise_ipc::{
    DrawnFrame, EventType, IpcMessage, IpcRect, IpcRouter, IpcSessionInfo, MessageType,
};
use poise_math::Rect;
use poise_wm::{WmEvent, WmState};
use serde_json::{Value, json};
use tracing::{debug, warn};

pub use poise_ipc::DrawnFrames;
pub use server::{IpcClient, IpcServer};

/// The shell's IPC: the socket, once bound, and what goes out on it.
#[derive(Default)]
pub struct ShellIpc {
    /// `SWAYSOCK`, also given to spawned programs.
    pub socket_path: PathBuf,
    /// The socket ([`ShellI3::bind_sockets`](crate::ShellI3::bind_sockets)).
    pub server: Option<IpcServer>,
    /// WM events not yet sent to subscribers.
    pub events: Vec<WmEvent>,
    /// What was drawn when IPC last asked, for windows that closed since.
    last_drawn: DrawnFrames,
}

impl std::fmt::Debug for ShellIpc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShellIpc")
            .field("socket_path", &self.socket_path)
            .field("bound", &self.server.is_some())
            .field("events", &self.events.len())
            .finish_non_exhaustive()
    }
}

impl ShellIpc {
    #[must_use]
    pub fn new(socket_path: PathBuf) -> Self {
        Self {
            socket_path,
            ..Self::default()
        }
    }

    /// `drawn` now, plus what was drawn last for windows that `events` closes, which are no longer
    /// on the desktop. Remembers `drawn` for the next time.
    pub fn remember_drawn(&mut self, mut drawn: DrawnFrames, events: &[WmEvent]) -> DrawnFrames {
        for event in events {
            if let WmEvent::WindowClosed { window, .. } = event
                && let Some(last) = self.last_drawn.get(&window.raw())
            {
                drawn.entry(window.raw()).or_insert(*last);
            }
        }
        self.last_drawn.clone_from(&drawn);
        drawn
    }
}

/// What the look draws for each window of `desktop`: the border it draws, and where the client
/// draws relative to the window's outer rect (the size the client is configured to).
#[must_use]
pub fn drawn_frames(look: &dyn Look, desktop: &Desktop) -> DrawnFrames {
    desktop
        .placements()
        .map(|p| {
            let metrics = look.metrics_of(p.plan.output);
            // Of the place in the layout, also for a window that is shown zoomed in it.
            let border = metrics.border_width(p.frame.kind, &p.frame.style, 1.0);
            let border = border.round() as i32;
            let content = Rect::new(
                (p.content.x - p.outer.x) * p.zoom,
                (p.content.y - p.outer.y) * p.zoom,
                p.content.w * p.zoom,
                p.content.h * p.zoom,
            );
            let (x, y, width, height) = content.to_i32_rounded();
            let window_rect = IpcRect {
                x,
                y,
                width: width.max(0),
                height: height.max(0),
            };
            let frame = DrawnFrame {
                border_width: border.max(0),
                window_rect,
            };
            (p.window.raw(), frame)
        })
        .collect()
}

/// Facts of the session that Sway messages report beside the WM.
#[derive(Debug, Clone, Default)]
pub struct SessionFacts {
    /// The active composition mode (`normal`, `overview`, ...).
    pub mode_name: String,
    /// The binding modes of the config, in its order.
    pub binding_modes: Vec<String>,
    /// The config text, for `GET_CONFIG`.
    pub config_text: String,
    /// The config file, for `GET_VERSION`; empty without one.
    pub config_path: String,
}

/// What the shell's IPC needs from the engine and from the parts of the shell that are still in
/// the backend.
pub trait IpcHost {
    fn wm(&mut self) -> &mut WmState;
    /// Also brings `WmState::input_devices` and `WmState::idle_facts` up to date.
    fn session_facts(&mut self) -> SessionFacts;
    /// What became of the config when it was last read.
    fn config_report(&self) -> &poise_types::ConfigReport;
    /// What commands changed in the shell since the config was read.
    fn set_at_runtime(&mut self) -> Value;
    /// What the look draws now, for windows that `events` closes too
    /// ([`ShellIpc::remember_drawn`] over [`drawn_frames`]).
    fn drawn(&mut self, events: &[WmEvent]) -> DrawnFrames;
    /// Hand `command` to the engine (`poise_shell::Effect::EngineCommand`): its reply comes
    /// later, to [`engine_reply`].
    fn ask_engine(&mut self, command: &str);
    /// `PoiseInspect` of `visuals` ([`crate::ShellI3::inspect_visuals`]).
    fn inspect_visuals(&mut self) -> Value;
    /// `PoiseInspect` of `overview`: the overview, the drawn windows and the swipe.
    fn inspect_overview(&mut self) -> Value;
    /// `PoiseInspect` of `shortcuts`: what apps may hear without focus.
    fn inspect_shortcuts(&mut self) -> Value;
    /// Act on WM events that a request caused (the engine's `process_wm_events`), which queues
    /// them for subscribers too.
    fn process_wm_events(&mut self, events: Vec<WmEvent>);
}

/// Answer `msg` with what the router says, with what is drawn when it carries nodes.
fn route(
    host: &mut impl IpcHost,
    msg: &IpcMessage,
) -> Result<poise_ipc::IpcCommandOutcome, poise_ipc::IpcError> {
    let facts = host.session_facts();
    let drawn = (msg.msg_type == MessageType::GetTree as u32).then(|| host.drawn(&[]));
    let binding_modes: Vec<&str> = facts.binding_modes.iter().map(String::as_str).collect();
    let session = IpcSessionInfo {
        mode_name: &facts.mode_name,
        binding_modes: &binding_modes,
        config_text: &facts.config_text,
        config_path: &facts.config_path,
        drawn: drawn.as_ref(),
    };
    IpcRouter::handle_message(msg, host.wm(), &session)
}

/// The reply to `PoiseInspect` of `dump`: the tree, outputs and workspaces as `GET_TREE`,
/// `GET_OUTPUTS` and `GET_WORKSPACES` give them, with the layout engine of each workspace, and
/// the engine's state (`engine`, the reply to `poise_shell::ENGINE_DEBUG`).
pub fn debug_dump(host: &mut impl IpcHost, engine: Option<&str>) -> Value {
    let mut query = |ty: MessageType| -> Value {
        route(host, &IpcMessage::new(ty, Vec::new()))
            .ok()
            .and_then(|o| serde_json::from_slice(&o.reply.payload).ok())
            .unwrap_or(Value::Null)
    };
    let tree = query(MessageType::GetTree);
    let outputs = query(MessageType::GetOutputs);
    let mut workspaces = query(MessageType::GetWorkspaces);
    for workspace in workspaces.as_array_mut().into_iter().flatten() {
        let wm: &WmState = host.wm();
        let layout = workspace["name"]
            .as_str()
            .and_then(|name| wm.find_workspace_by_name(name))
            .and_then(|id| wm.workspaces.get(&id))
            .map(|ws| (ws.layout_engine, ws.floats));
        workspace["layout_engine"] = json!(layout.map(|(engine, _)| engine));
        workspace["floats"] = json!(layout.is_some_and(|(_, floats)| floats));
    }
    let mut dump = json!({
        "version": env!("CARGO_PKG_VERSION"),
        "pid": std::process::id(),
        "binding_mode": host.session_facts().mode_name,
        "tree": tree,
        "outputs": outputs,
        "workspaces": workspaces,
    });
    let engine = engine.and_then(|e| serde_json::from_str::<Value>(e).ok());
    if let (Some(dump), Some(Value::Object(engine))) = (dump.as_object_mut(), engine) {
        dump.extend(engine);
    }
    // The engine's settings are there by now, under the same key.
    if let Value::Object(set) = host.set_at_runtime() {
        for (name, value) in set {
            dump["set_at_runtime"][name] = value;
        }
    }
    dump
}

/// Who answers a request.
enum Own {
    /// The shell answers it now.
    Reply(String),
    /// The engine answers it (or says it is not its own, and the WM gets it).
    Engine,
    /// The router: Sway's messages, and the commands of the WM.
    Router,
}

/// Who answers `msg`; asks the engine when it is the one.
fn who_answers(host: &mut impl IpcHost, msg: &IpcMessage) -> Own {
    let Ok(text) = msg.payload_str() else {
        return Own::Router;
    };
    match MessageType::from_raw(msg.msg_type) {
        Some(MessageType::RunCommand) => own_command(host, text.trim()),
        Some(MessageType::PoiseInspect) => inspect(host, text.trim()),
        _ => Own::Router,
    }
}

/// Commands that may be the engine's.
fn own_command(host: &mut impl IpcHost, command: &str) -> Own {
    // These have a message of their own ([`inspect`]).
    let looks_inside =
        command.starts_with(ENGINE_INSPECT) || command.starts_with(poise_shell::ENGINE_DEBUG);
    // `lock_fade` (swayfx's) is the engine's: it fades the next session lock in.
    let engines = command.starts_with("poise_") || command.starts_with("lock_fade");
    if engines && !looks_inside {
        host.ask_engine(command);
        Own::Engine
    } else {
        Own::Router
    }
}

/// What the engine's commands for looking inside it start with.
const ENGINE_INSPECT: &str = "poise_inspect_";

/// Look inside Poise: `what` of the shell, or else of the engine.
fn inspect(host: &mut impl IpcHost, what: &str) -> Own {
    match what {
        "visuals" => Own::Reply(host.inspect_visuals().to_string()),
        "shortcuts" => Own::Reply(host.inspect_shortcuts().to_string()),
        "overview" => Own::Reply(host.inspect_overview().to_string()),
        "dump" => {
            host.ask_engine(poise_shell::ENGINE_DEBUG);
            Own::Engine
        }
        _ => {
            host.ask_engine(&format!("{ENGINE_INSPECT}{what}"));
            Own::Engine
        }
    }
}

/// The engine's `reply` to `msg`, with the shell's facts where it reports them beside its own
/// (the mode, the layer effects).
fn with_shell_facts(host: &mut impl IpcHost, msg: &IpcMessage, reply: String) -> String {
    let text = msg.payload_str().unwrap_or_default().trim();
    let inspects = msg.msg_type == MessageType::PoiseInspect as u32;
    let click = !inspects && text.starts_with("poise_click ");
    let glass = inspects && text == "glass";
    if !click && !glass {
        return reply;
    }
    let Ok(mut value) = serde_json::from_str::<Value>(&reply) else {
        return reply;
    };
    let mode = host.session_facts().mode_name;
    let object = if click {
        value.get_mut(0).and_then(Value::as_object_mut)
    } else {
        value.as_object_mut()
    };
    let Some(object) = object else {
        return reply;
    };
    object.insert("mode".to_string(), json!(mode));
    if glass {
        let effects = json!(host.wm().layer_effects);
        object.insert("layer_effects".to_string(), effects);
    }
    value.to_string()
}

/// Answer every request that is waiting on `server`.
pub fn poll(server: &mut IpcServer, host: &mut impl IpcHost) {
    for (client, msgs) in server.drain_requests() {
        serve(server, host, client, msgs.into());
    }
}

/// The engine's reply to the command of the client that waits longest: answer it, and go on
/// with what that client sent after it.
pub fn engine_reply(server: &mut IpcServer, host: &mut impl IpcHost, reply: Option<String>) {
    let Some((mut client, msg, rest)) = server.unpark() else {
        return;
    };
    let dump = msg.msg_type == MessageType::PoiseInspect as u32
        && msg.payload_str().is_ok_and(|what| what.trim() == "dump");
    let reply = if dump {
        Some(debug_dump(host, reply.as_deref()).to_string())
    } else {
        reply.map(|r| with_shell_facts(host, &msg, r))
    };
    let answered = match reply {
        Some(reply) => write(&mut client, reply_to(&msg, reply)),
        None => answer(host, &mut client, &msg),
    };
    if answered {
        serve(server, host, client, rest);
    } else {
        server.drop_client(client);
    }
}

/// Answer `msgs` of `client` in order, until one waits for the engine.
fn serve(
    server: &mut IpcServer,
    host: &mut impl IpcHost,
    mut client: IpcClient,
    mut msgs: VecDeque<IpcMessage>,
) {
    while let Some(msg) = msgs.pop_front() {
        let answered = match who_answers(host, &msg) {
            Own::Reply(reply) => write(&mut client, reply_to(&msg, reply)),
            Own::Engine => {
                server.park(client, msg, msgs);
                return;
            }
            Own::Router => {
                if msg.msg_type == MessageType::RunCommand as u32
                    && let Ok(commands) = msg.payload_str()
                {
                    server.note_without_effect(commands);
                }
                answer(host, &mut client, &msg)
            }
        };
        if !answered {
            server.drop_client(client);
            return;
        }
    }
    server.return_client(client);
}

/// `text` as the reply to `msg`: a reply has the type of its request.
fn reply_to(msg: &IpcMessage, text: String) -> IpcMessage {
    IpcMessage {
        msg_type: msg.msg_type,
        payload: text.into_bytes(),
    }
}

/// Write `reply`; `false` when the client is gone.
fn write(client: &mut IpcClient, reply: IpcMessage) -> bool {
    match client.write_reply(&reply) {
        Ok(()) => true,
        Err(err) => {
            debug!("ipc reply write failed: {err}");
            false
        }
    }
}

/// Answer `msg` with the router (Sway messages and the WM's commands); `false` when the client
/// is to be dropped.
fn answer(host: &mut impl IpcHost, client: &mut IpcClient, msg: &IpcMessage) -> bool {
    match route(host, msg) {
        Ok(outcome) => {
            if !write(client, outcome.reply) {
                return false;
            }
            if !outcome.wm_events.is_empty() {
                host.process_wm_events(outcome.wm_events);
            }
            client.subscribe(&outcome.subscribed_events);
            let asks_for = |event| outcome.subscribed_events.contains(&event);
            (!asks_for(EventType::Tick) || write(client, IpcRouter::first_tick_event()))
                && (!asks_for(EventType::PoiseConfig)
                    || write(client, IpcRouter::first_config_event(host.config_report())))
                && (!asks_for(EventType::PoisePins)
                    || write(client, IpcRouter::first_pins_event(host.wm())))
        }
        Err(err) => {
            warn!("ipc routing error: {err}");
            false
        }
    }
}
