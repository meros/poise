//! Sway IPC, the i3 shell's own control socket (step 6b of `docs/ENGINE_AND_SHELL.md`).
//!
//! The shell owns the socket, the framing, the subscriptions and the routing of every request:
//! the Sway messages go to [`poise_ipc::IpcRouter`] and the WM, the shell's own `poise_*`
//! commands are answered here, and what is left goes to the engine through
//! [`IpcHost::engine_command`] (its diagnostics: layers, glass, colour, outputs, captures). The
//! engine knows nothing of the wire format.
//!
//! Trees and events report what the look draws ([`drawn_frames`]), as Sway does: the border a
//! status or a rule widened, and a `window_rect` inside of the frame.

mod server;
mod visuals;

use std::path::PathBuf;

use poise_desktop::{Desktop, Look};
use poise_ipc::{DrawnFrame, IpcMessage, IpcRect, IpcRouter, IpcSessionInfo, MessageType};
use poise_wm::{WmEvent, WmState};
use serde_json::{Value, json};
use tracing::{debug, warn};

pub use poise_ipc::DrawnFrames;
pub use server::{IpcClient, IpcServer};
pub use visuals::ModeFacts;

/// The shell's IPC state that is not the socket. The socket ([`IpcServer`]) is registered on the
/// engine's event loop, so the engine's runtime holds it.
#[derive(Debug, Default)]
pub struct ShellIpc {
    /// `SWAYSOCK`, also given to spawned programs.
    pub socket_path: PathBuf,
    /// WM events not yet sent to subscribers.
    pub events: Vec<WmEvent>,
    /// What was drawn when IPC last asked, for windows that closed since.
    last_drawn: DrawnFrames,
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
            let border = metrics.border_width(p.frame.kind, &p.frame.style).round() as i32;
            let (_, _, width, height) = p.content.to_i32_rounded();
            let window_rect = IpcRect {
                x: (p.content.x - p.outer.x).round() as i32,
                y: (p.content.y - p.outer.y).round() as i32,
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
    /// The config text, for `GET_CONFIG`.
    pub config_text: String,
    pub xkb_layouts: Vec<String>,
    pub xkb_active_layout: usize,
}

/// What the shell's IPC needs from the engine and from the parts of the shell that are still in
/// the backend.
pub trait IpcHost {
    fn wm(&mut self) -> &mut WmState;
    fn session_facts(&mut self) -> SessionFacts;
    /// What the look draws now, for windows that `events` closes too
    /// ([`ShellIpc::remember_drawn`] over [`drawn_frames`]).
    fn drawn(&mut self, events: &[WmEvent]) -> DrawnFrames;
    /// An engine diagnostic or test command (`poise_tick`, `poise_capture_png`,
    /// `poise_inspect_layers`, ...): its reply, or `None` when the engine does not know it.
    fn engine_command(&mut self, command: &str) -> Option<String>;
    /// The engine's part of `poise_debug_dump`: an object whose keys go into the dump.
    fn engine_debug(&mut self) -> Value;
    /// `poise_inspect_visuals` ([`crate::ShellI3::inspect_visuals`]).
    fn inspect_visuals(&mut self) -> Value;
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
    let session = IpcSessionInfo {
        mode_name: &facts.mode_name,
        config_text: &facts.config_text,
        xkb_layouts: &facts.xkb_layouts,
        xkb_active_layout: facts.xkb_active_layout,
        drawn: drawn.as_ref(),
    };
    IpcRouter::handle_message(msg, host.wm(), &session)
}

/// The reply to `poise_debug_dump`: the tree, outputs and workspaces as `GET_TREE`,
/// `GET_OUTPUTS` and `GET_WORKSPACES` give them, with the layout engine of each workspace, and the
/// engine's state.
pub fn debug_dump(host: &mut impl IpcHost) -> Value {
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
        let engine = workspace["name"]
            .as_str()
            .and_then(|name| wm.find_workspace_by_name(name))
            .and_then(|id| wm.workspaces.get(&id))
            .map(|ws| ws.layout_engine);
        workspace["layout_engine"] = json!(engine);
    }
    let mut dump = json!({
        "version": env!("CARGO_PKG_VERSION"),
        "pid": std::process::id(),
        "binding_mode": host.session_facts().mode_name,
        "tree": tree,
        "outputs": outputs,
        "workspaces": workspaces,
    });
    if let (Some(dump), Value::Object(engine)) = (dump.as_object_mut(), host.engine_debug()) {
        dump.extend(engine);
    }
    dump
}

/// The reply to a `RUN_COMMAND` that the shell or the engine answers itself, or `None` for one
/// that goes to the WM.
fn own_command(host: &mut impl IpcHost, text: &str) -> Option<String> {
    match text.trim() {
        "poise_debug_dump" => Some(debug_dump(host).to_string()),
        "poise_inspect_visuals" => Some(host.inspect_visuals().to_string()),
        trimmed => host.engine_command(trimmed),
    }
}

/// Answer every request that is waiting on `server`.
pub fn poll<D: 'static>(server: &mut IpcServer<D>, host: &mut impl IpcHost) {
    for (mut client, msgs) in server.drain_requests() {
        let mut keep_alive = true;
        for msg in msgs {
            if msg.msg_type == MessageType::RunCommand as u32
                && let Ok(text) = msg.payload_str()
                && let Some(reply) = own_command(host, text)
            {
                let reply = IpcMessage::new(MessageType::RunCommand, reply.into_bytes());
                if let Err(err) = client.write_reply(&reply) {
                    debug!("ipc reply write failed: {err}");
                    keep_alive = false;
                    break;
                }
                continue;
            }
            match route(host, &msg) {
                Ok(outcome) => {
                    if let Err(err) = client.write_reply(&outcome.reply) {
                        debug!("ipc reply write failed: {err}");
                        keep_alive = false;
                        break;
                    }
                    if !outcome.wm_events.is_empty() {
                        host.process_wm_events(outcome.wm_events);
                    }
                    client.subscribe(&outcome.subscribed_events);
                }
                Err(err) => {
                    warn!("ipc routing error: {err}");
                    keep_alive = false;
                    break;
                }
            }
        }
        if keep_alive {
            server.return_client(client);
        } else {
            server.drop_client(client);
        }
    }
}
