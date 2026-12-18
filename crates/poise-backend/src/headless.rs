use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use calloop::EventLoop;
use calloop::generic::Generic;
use calloop::{Interest, Mode, PostAction};
use poise_config::PoiseConfig;
use poise_ipc::{IpcMessage, IpcRouter, MessageType};
use poise_render::{RecordingBackend, RenderBackend, RenderGraph};
use smithay::reexports::wayland_server::{Display, ListeningSocket};
use tracing::{debug, info, warn};

use crate::ipc::IpcServer;
use crate::state::{PoiseClientState, PoiseState};

/// Configuration for running Poise in headless mode (CI, Tier 3 harness, remote automation).
#[derive(Debug, Clone)]
pub struct HeadlessConfig {
    pub width: u32,
    pub height: u32,
    pub output_name: String,
    pub wayland_socket: Option<String>,
    /// Optional explicit filesystem path for the Wayland Unix socket (used by isolated harnesses).
    pub wayland_socket_path: Option<PathBuf>,
    pub ipc_socket: PathBuf,
    pub config: PoiseConfig,
    pub exec_on_start: Option<String>,
    /// Optional external stop flag for clean in-process harness shutdown.
    pub stop_flag: Option<Arc<AtomicBool>>,
}

impl Default for HeadlessConfig {
    fn default() -> Self {
        let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_string());
        Self {
            width: 1280,
            height: 720,
            output_name: "HEADLESS-1".to_string(),
            wayland_socket: None,
            wayland_socket_path: None,
            ipc_socket: PathBuf::from(runtime)
                .join(format!("poise-ipc-{}.sock", std::process::id())),
            config: PoiseConfig::default(),
            exec_on_start: None,
            stop_flag: None,
        }
    }
}

/// Run Poise headlessly with an isolated Wayland socket, `SWAYSOCK` IPC, and `RecordingBackend`.
pub fn run_headless(cfg: HeadlessConfig) -> Result<(), Box<dyn std::error::Error>> {
    run_headless_with_ready(cfg, |_, _| {})
}

/// Same as `run_headless`, invoking `on_ready(wayland_socket_label, ipc_socket_path)` once bound.
pub fn run_headless_with_ready<F>(
    cfg: HeadlessConfig,
    on_ready: F,
) -> Result<(), Box<dyn std::error::Error>>
where
    F: FnOnce(&str, &std::path::Path),
{
    let mut display: Display<PoiseState> = Display::new()?;
    let dh = display.handle();

    let mut ipc_server = IpcServer::bind(&cfg.ipc_socket)?;
    let mut state = PoiseState::new(
        dh.clone(),
        cfg.config.clone(),
        &cfg.output_name,
        cfg.width,
        cfg.height,
        false,
    );

    let mut event_loop: EventLoop<PoiseState> = EventLoop::try_new()?;
    let handle = event_loop.handle();

    let wayland_label = if let Some(explicit_path) = &cfg.wayland_socket_path {
        if explicit_path.exists() {
            let _ = std::fs::remove_file(explicit_path);
        }
        if let Some(parent) = explicit_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let listener = UnixListener::bind(explicit_path)?;
        listener.set_nonblocking(true)?;
        handle.insert_source(
            Generic::new(listener, Interest::READ, Mode::Level),
            |_, listener, state| {
                while let Ok((stream, _)) = listener.accept() {
                    let _ = state
                        .display_handle
                        .insert_client(stream, Arc::new(PoiseClientState::default()));
                }
                Ok(PostAction::Continue)
            },
        )?;
        explicit_path.display().to_string()
    } else {
        let listening_socket = match &cfg.wayland_socket {
            Some(name) => ListeningSocket::bind(name)?,
            None => ListeningSocket::bind_auto("wayland-poise", 0..32)?,
        };
        let label = listening_socket
            .socket_name()
            .and_then(|s| s.to_str().map(ToOwned::to_owned))
            .unwrap_or_else(|| "wayland-poise-0".to_string());
        handle.insert_source(
            Generic::new(listening_socket, Interest::READ, Mode::Level),
            |_, socket, state| {
                while let Ok(Some(stream)) = socket.accept() {
                    let _ = state
                        .display_handle
                        .insert_client(stream, Arc::new(PoiseClientState::default()));
                }
                Ok(PostAction::Continue)
            },
        )?;
        label
    };

    info!(
        wayland_display = %wayland_label,
        swaysock = %cfg.ipc_socket.display(),
        width = cfg.width,
        height = cfg.height,
        "poise headless compositor ready"
    );
    println!(
        "POISE_READY WAYLAND_DISPLAY={wayland_label} SWAYSOCK={}",
        cfg.ipc_socket.display()
    );
    on_ready(&wayland_label, &cfg.ipc_socket);

    if let Some(cmd) = &cfg.exec_on_start {
        let mut child_cmd = std::process::Command::new("sh");
        child_cmd
            .arg("-c")
            .arg(cmd)
            .env("WAYLAND_DISPLAY", &wayland_label)
            .env("SWAYSOCK", &cfg.ipc_socket);
        let _ = child_cmd.spawn();
    }

    let mut last_frame = Instant::now();
    let mut renderer = RecordingBackend::new();

    while state.running {
        if let Some(flag) = &cfg.stop_flag
            && flag.load(Ordering::Relaxed)
        {
            break;
        }

        event_loop.dispatch(Some(Duration::from_millis(2)), &mut state)?;
        let _ = display.dispatch_clients(&mut state);

        let dt = last_frame.elapsed().as_secs_f32();
        if dt >= 0.016 {
            last_frame = Instant::now();
            state.sync_scene(dt);
            let out_rect = state.output_rect();
            let dmg = state.scene.damage.take_clipped(out_rect);
            if !dmg.is_empty() {
                let graph = RenderGraph::compile(&state.scene, out_rect, dmg);
                let _ = renderer.execute(&graph);
            }
        }

        poll_ipc_with_state(&mut ipc_server, &mut state);

        if !state.queued_ipc_events.is_empty() {
            let queued = std::mem::take(&mut state.queued_ipc_events);
            ipc_server.broadcast(&queued);
        }
        let _ = display.flush_clients();
    }

    if let Some(explicit_path) = &cfg.wayland_socket_path {
        let _ = std::fs::remove_file(explicit_path);
    }

    Ok(())
}

/// Drain and handle all pending IPC requests against `PoiseState` (standard Sway IPC + Poise extensions).
pub(crate) fn poll_ipc_with_state(ipc_server: &mut IpcServer, state: &mut PoiseState) {
    for (mut stream, msg) in ipc_server.drain_requests() {
        if msg.msg_type == MessageType::RunCommand as u32
            && let Ok(text) = msg.payload_str()
            && let Some((reply_json, events)) = state.handle_custom_ipc_command(text)
        {
            let reply = IpcMessage::new(MessageType::RunCommand, reply_json.into_bytes());
            if let Err(err) = reply.write_to(&mut stream) {
                debug!("ipc custom reply write failed: {err}");
            }
            if !events.is_empty() {
                state.process_wm_events(events);
            }
            continue;
        }

        let mode_name = state.mode_stack.active_mode_name().to_string();
        let cfg_raw = state.config_raw.clone();
        match IpcRouter::handle_message(&msg, &mut state.wm, &mode_name, &cfg_raw) {
            Ok(outcome) => {
                if let Err(err) = outcome.reply.write_to(&mut stream) {
                    debug!("ipc reply write failed: {err}");
                }
                if !outcome.wm_events.is_empty() {
                    state.process_wm_events(outcome.wm_events);
                }
                if !outcome.subscribed_events.is_empty() {
                    ipc_server.register_subscriber(stream, outcome.subscribed_events);
                }
            }
            Err(err) => warn!("ipc router error: {err}"),
        }
    }
}
