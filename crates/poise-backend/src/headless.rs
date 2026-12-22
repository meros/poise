use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use poise_config::PoiseConfig;
use poise_ipc::{IpcMessage, IpcRouter, IpcSessionInfo, MessageType};
use poise_render::gles::OffscreenGlesRenderer;
use poise_render::{RecordingBackend, RenderBackend, RenderGraph};
use serde_json::json;
use tracing::{debug, info, warn};

use crate::host::Pretend;
use crate::ipc::IpcServer;
use crate::protocols::screencopy::{CaptureTextures, fail_all_captures, service_captures};
use crate::runtime::{BackendLoopHooks, SharedRuntime, WaylandSocketSpec};
use crate::state::{PendingShmUpload, PoiseState, decode_shm_buffer_rgba};
use smithay::backend::allocator::{Format, Fourcc, Modifier};
use smithay::backend::drm::DrmDeviceFd;

const HEADLESS_FRAME_INTERVAL: Duration = Duration::from_micros(16_667);
const STOP_FLAG_CHECK_INTERVAL: Duration = Duration::from_millis(20);

/// Configuration for running Poise in headless mode (CI, Tier 3 harness, remote automation).
#[derive(Debug, Clone)]
pub struct HeadlessConfig {
    pub width: u32,
    pub height: u32,
    pub output_name: String,
    pub wayland_socket: Option<String>,
    /// Optional explicit filesystem path for the Wayland Unix socket (used by isolated harnesses).
    pub wayland_socket_path: Option<PathBuf>,
    /// Control socket of `poise-host`, when that started Poise.
    pub host: Option<Arc<OwnedFd>>,
    /// What this Poise tells the host about itself, for tests.
    pub pretend: Pretend,
    /// Outputs beside the first one: name, width and height.
    pub more_outputs: Vec<(String, u32, u32)>,
    pub ipc_socket: PathBuf,
    /// Optional explicit path for `POISE_AI_SOCK` (defaults to sibling of `ipc_socket`).
    pub ai_socket: Option<PathBuf>,
    pub config: PoiseConfig,
    pub config_path: Option<PathBuf>,
    pub exec_on_start: Option<String>,
    /// Optional external stop flag for clean in-process harness shutdown.
    pub stop_flag: Option<Arc<AtomicBool>>,
    /// Enable headless Mesa `llvmpipe` offscreen GLES3 renderer (`poise_capture_png <path>`).
    pub enable_offscreen_gles: bool,
    /// When true, springs and the look's clock (`PoiseState::now_ms`) only advance via explicit
    /// `poise_tick <ms>` IPC calls for deterministic mid-flight golden-frame capture.
    pub manual_clock: bool,
    /// DRM render node to offer `linux-drm-syncobj-v1` on (plus linear DMA-BUFs), for tests.
    pub syncobj_device: Option<DrmDeviceFd>,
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
            host: None,
            pretend: Pretend::default(),
            more_outputs: Vec::new(),
            ipc_socket: PathBuf::from(runtime)
                .join(format!("poise-ipc-{}.sock", std::process::id())),
            ai_socket: None,
            config: PoiseConfig::default(),
            config_path: None,
            exec_on_start: None,
            stop_flag: None,
            enable_offscreen_gles: false,
            manual_clock: false,
            syncobj_device: None,
        }
    }
}

/// Run Poise headlessly with an isolated Wayland socket, `SWAYSOCK` IPC, and `RecordingBackend`
/// (plus optional offscreen `llvmpipe` GLES3 frame capture).
pub fn run_headless(cfg: HeadlessConfig) -> Result<(), Box<dyn std::error::Error>> {
    run_headless_with_ready(cfg, |_, _| {})
}

struct HeadlessHooks {
    offscreen_gles: Option<OffscreenGlesRenderer>,
    renderer: RecordingBackend,
    last_tick: Instant,
    manual_clock: bool,
    stop_flag: Option<Arc<AtomicBool>>,
    force_tick: bool,
}

impl HeadlessHooks {
    fn has_pending_work(&self, state: &PoiseState) -> bool {
        self.force_tick
            || state.scene.damage.is_dirty()
            || (!self.manual_clock
                && (state.scene.has_active_animations()
                    || state.look_animating()
                    || state.look_settling()))
            || state.screencopy.pending_count() > 0
            || state.has_pending_frame_callbacks()
            || state.is_session_locked()
    }
}

impl BackendLoopHooks for HeadlessHooks {
    fn poll_ipc(&mut self, ipc_server: &mut IpcServer, state: &mut PoiseState) {
        poll_ipc_with_state_and_gles(ipc_server, state, self.offscreen_gles.as_mut());
    }

    fn on_start(&mut self, state: &mut PoiseState) {
        if self.manual_clock {
            state.manual_clock_ms = Some(state.now_ms());
        }
        self.force_tick = true;
        self.post_dispatch(state);
    }

    fn post_dispatch(&mut self, state: &mut PoiseState) {
        state.process_virtual_output_requests();

        if !self.has_pending_work(state) {
            return;
        }
        let elapsed = self.last_tick.elapsed();
        if !self.force_tick && elapsed < HEADLESS_FRAME_INTERVAL && !state.scene.damage.is_dirty() {
            return;
        }
        let only_callbacks = !self.force_tick
            && !state.scene.damage.is_dirty()
            && !state.scene.has_active_animations()
            && !state.look_animating()
            && !state.look_settling()
            && state.screencopy.pending_count() == 0
            && !state.is_session_locked();
        self.force_tick = false;
        let dt = elapsed.as_secs_f32();
        self.last_tick = Instant::now();
        if only_callbacks {
            // Nothing to draw: answer the frame callbacks at the frame rate, without a pass over
            // the scene (step 7a).
            state.send_frame_callbacks();
            state.send_presentation_feedback();
            return;
        }
        let tick_dt = if self.manual_clock { 0.0 } else { dt.min(0.05) };
        state.sync_scene(tick_dt);
        state.rebase_pointer();
        match self.offscreen_gles.as_mut() {
            Some(gles) => {
                flush_pending_shm_uploads(gles, state);
                let wallpaper = state.wallpaper.clone();
                gles.backend
                    .ensure_wallpaper(&mut gles.renderer, wallpaper.as_ref());
                service_captures(
                    state,
                    &mut gles.renderer,
                    &mut gles.backend,
                    CaptureTextures::External(&gles.textures),
                );
            }
            None => {
                state.pending_shm_uploads.clear();
                fail_all_captures(state);
            }
        }
        let out_rect = state.output_rect();
        let dmg = state.scene.damage.take_clipped(out_rect);
        if !dmg.is_empty() || state.is_session_locked() {
            let frame_start = Instant::now();
            let graph = RenderGraph::compile(&state.scene, out_rect, dmg);
            let result = self.renderer.execute(&graph);
            let shown = result.is_ok();
            let direct_scanout = result.map_or(graph.direct_scanout, |stats| stats.direct_scanout);
            let frame_us = frame_start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
            state.telemetry.record_frame(frame_us, direct_scanout);
            state.confirm_session_lock(shown);
        }
        state.send_frame_callbacks();
        state.send_presentation_feedback();
    }

    fn next_wakeup(&self, state: &PoiseState) -> Option<Duration> {
        let work_wakeup = if self.has_pending_work(state) {
            Some(HEADLESS_FRAME_INTERVAL.saturating_sub(self.last_tick.elapsed()))
        } else {
            None
        };
        match (work_wakeup, &self.stop_flag) {
            (Some(w), Some(_)) => Some(w.min(STOP_FLAG_CHECK_INTERVAL)),
            (Some(w), None) => Some(w),
            (None, Some(_)) => Some(STOP_FLAG_CHECK_INTERVAL),
            (None, None) => None,
        }
    }

    fn should_stop(&self) -> bool {
        self.stop_flag
            .as_ref()
            .is_some_and(|f| f.load(Ordering::Relaxed))
    }
}

/// Same as `run_headless`, invoking `on_ready(wayland_socket_label, ipc_socket_path)` once bound.
pub fn run_headless_with_ready<F>(
    cfg: HeadlessConfig,
    on_ready: F,
) -> Result<(), Box<dyn std::error::Error>>
where
    F: FnOnce(&str, &std::path::Path),
{
    let offscreen_gles = if cfg.enable_offscreen_gles {
        Some(OffscreenGlesRenderer::new_software()?)
    } else {
        None
    };

    let wayland_spec = || {
        if let Some(explicit_path) = &cfg.wayland_socket_path {
            WaylandSocketSpec::ExplicitPath(explicit_path.clone())
        } else if let Some(name) = &cfg.wayland_socket {
            WaylandSocketSpec::Named(name.clone())
        } else {
            WaylandSocketSpec::Auto {
                prefix: "wayland-poise",
                range: 0..32,
            }
        }
    };

    let wayland_spec =
        WaylandSocketSpec::host_or(cfg.host.as_ref(), &cfg.config, &cfg.pretend, wayland_spec)?;
    let mut runtime = SharedRuntime::new(wayland_spec, &cfg.ipc_socket, cfg.ai_socket.as_deref())?;

    let mut state = PoiseState::new(
        runtime.display.handle(),
        runtime.loop_handle.clone(),
        cfg.config.clone(),
        cfg.config_path.clone(),
        runtime.wayland_label.clone(),
        cfg.ipc_socket.clone(),
        &cfg.output_name,
        cfg.width,
        cfg.height,
        cfg.config.appearance.animate_layout,
    );
    state.ai_socket_path = runtime.ai_socket_path.clone();
    if let Some(device) = &cfg.syncobj_device {
        state.init_dmabuf_v3(vec![Format {
            code: Fourcc::Argb8888,
            modifier: Modifier::Linear,
        }]);
        state.init_drm_syncobj(device.clone());
    }
    let mut x = cfg.width as i32;
    for (name, w, h) in &cfg.more_outputs {
        state.add_managed_output(
            name,
            *w,
            *h,
            60_000,
            (0, 0),
            "Poise",
            "Headless",
            (x, 0),
            1.0,
        );
        x += *w as i32;
    }
    runtime.start_session(&mut state);

    info!(
        wayland = %runtime.wayland_label,
        swaysock = %cfg.ipc_socket.display(),
        poise_ai_sock = %runtime.ai_socket_path.display(),
        width = cfg.width,
        height = cfg.height,
        offscreen_gles = offscreen_gles.is_some(),
        "poise headless compositor ready"
    );
    on_ready(&runtime.wayland_label, &cfg.ipc_socket);

    if let Some(cmd) = cfg
        .exec_on_start
        .as_ref()
        .filter(|_| state.is_first_start())
    {
        state.spawn_command(cmd);
    }

    let mut hooks = HeadlessHooks {
        offscreen_gles,
        // Nothing reads the recorded frames here: keep none, so a long session stays flat.
        renderer: RecordingBackend::with_history_limit(0),
        last_tick: Instant::now() - HEADLESS_FRAME_INTERVAL,
        manual_clock: cfg.manual_clock,
        stop_flag: cfg.stop_flag,
        force_tick: true,
    };
    runtime.run(&mut state, &mut hooks)
}

fn flush_pending_shm_uploads(gles: &mut OffscreenGlesRenderer, state: &mut PoiseState) {
    if state.pending_shm_uploads.is_empty() {
        return;
    }
    let uploads = std::mem::take(&mut state.pending_shm_uploads);
    for up in uploads {
        match up {
            PendingShmUpload::SinglePixel {
                buffer_id, rgba, ..
            } => {
                if let Err(err) = gles.import_rgba(buffer_id, 1, 1, &rgba) {
                    warn!("offscreen single-pixel upload failed: {err}");
                }
            }
            PendingShmUpload::Shm {
                buffer_id, buffer, ..
            } => {
                if let Some(frame) = decode_shm_buffer_rgba(&buffer)
                    && let Err(err) =
                        gles.import_rgba(buffer_id, frame.width, frame.height, &frame.data)
                {
                    warn!("offscreen shm upload failed: {err}");
                }
            }
        }
    }
}

/// Drain and handle all pending IPC requests against `PoiseState` (standard Sway IPC + Poise extensions).
pub(crate) fn poll_ipc_with_state_and_gles(
    ipc_server: &mut IpcServer,
    state: &mut PoiseState,
    offscreen_gles: Option<&mut OffscreenGlesRenderer>,
) {
    poll_ipc_full(ipc_server, state, offscreen_gles, None);
}

/// Build the `poise_debug_dump` reply: the Sway tree and outputs as `GET_TREE`/`GET_OUTPUTS`
/// would return them, plus backend-specific state (DRM planes, frame stats) when available.
pub(crate) fn debug_dump_json(
    state: &mut PoiseState,
    backend_debug: Option<&dyn Fn() -> serde_json::Value>,
) -> serde_json::Value {
    let mode_name = state.mode_stack.active_mode_name().to_string();
    let config_raw = state.config_raw.clone();
    let (xkb_layouts, xkb_active_layout) = state.xkb_layout_names();
    let session = IpcSessionInfo {
        mode_name: &mode_name,
        config_text: &config_raw,
        xkb_layouts: &xkb_layouts,
        xkb_active_layout,
    };
    let mut query = |ty: MessageType| -> serde_json::Value {
        let msg = IpcMessage::new(ty, Vec::new());
        IpcRouter::handle_message(&msg, &mut state.wm, &session)
            .ok()
            .and_then(|o| serde_json::from_slice(&o.reply.payload).ok())
            .unwrap_or(serde_json::Value::Null)
    };
    let tree = query(MessageType::GetTree);
    let outputs = query(MessageType::GetOutputs);
    let workspaces = query(MessageType::GetWorkspaces);
    let (keyboard_focus, keyboard_grab) = state.keyboard_debug_json();
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "pid": std::process::id(),
        "xdg_ping": state.xdg_ping_json(),
        "wayland_display": state.wayland_display_name,
        "session_locked": state.is_session_locked(),
        "binding_mode": mode_name,
        "keyboard_leds": state.keyboard_leds_json(),
        "keyboard_focus": keyboard_focus,
        "keyboard_grab": keyboard_grab,
        "tree": tree,
        "outputs": outputs,
        "workspaces": workspaces,
        "idle_inhibit": state.idle_inhibit_json(),
        "backend": backend_debug.map_or_else(|| json!({ "kind": "headless/nested" }), |f| f()),
    })
}

pub(crate) fn poll_ipc_full(
    ipc_server: &mut IpcServer,
    state: &mut PoiseState,
    mut offscreen_gles: Option<&mut OffscreenGlesRenderer>,
    backend_debug: Option<&dyn Fn() -> serde_json::Value>,
) {
    for (mut client, msgs) in ipc_server.drain_requests() {
        let mut keep_alive = true;

        for msg in msgs {
            if msg.msg_type == MessageType::RunCommand as u32
                && let Ok(text) = msg.payload_str()
            {
                let trimmed = text.trim();
                if let Some(rest) = trimmed.strip_prefix("poise_tick ")
                    && let Ok(ms) = rest.trim().parse::<f32>()
                {
                    let dt_secs = (ms / 1000.0).max(0.0);
                    if let Some(clock) = &mut state.manual_clock_ms {
                        *clock += (dt_secs * 1000.0).round() as u64;
                    }
                    state.sync_scene(dt_secs);
                    state.rebase_pointer();
                    let reply_json = json!({
                        "success": true,
                        "tick_ms": ms,
                    })
                    .to_string();
                    let reply = IpcMessage::new(MessageType::RunCommand, reply_json.into_bytes());
                    if let Err(err) = client.write_reply(&reply) {
                        debug!("ipc poise_tick reply write failed: {err}");
                        keep_alive = false;
                        break;
                    }
                    continue;
                }

                if trimmed == "poise_debug_dump" {
                    let reply_json = debug_dump_json(state, backend_debug).to_string();
                    let reply = IpcMessage::new(MessageType::RunCommand, reply_json.into_bytes());
                    if let Err(err) = client.write_reply(&reply) {
                        debug!("ipc poise_debug_dump reply write failed: {err}");
                        keep_alive = false;
                        break;
                    }
                    continue;
                }

                if let Some(path_str) = trimmed.strip_prefix("poise_capture_png ") {
                    let path = path_str.trim();
                    let reply_json = match offscreen_gles.as_deref_mut() {
                        _ if state.is_session_locked() => {
                            let err = state.refuse_while_locked("screenshot").err();
                            json!({ "success": false, "error": err.map(|e| e.to_string()) })
                                .to_string()
                        }
                        Some(gles) => {
                            flush_pending_shm_uploads(gles, state);
                            state.sync_scene(0.0);
                            let out_rect = state.output_rect();
                            let frame_start = Instant::now();
                            let graph =
                                RenderGraph::compile(&state.scene, out_rect, vec![out_rect]);
                            match gles.render_graph(&graph) {
                                Ok((frame, stats)) => {
                                    let frame_us =
                                        frame_start.elapsed().as_micros().min(u128::from(u64::MAX))
                                            as u64;
                                    state.telemetry.record_frame(frame_us, stats.direct_scanout);
                                    match frame.save_png(path) {
                                        Ok(()) => json!({
                                            "success": true,
                                            "path": path,
                                            "width": frame.width,
                                            "height": frame.height,
                                            "gl_renderer": gles.gl_renderer_name(),
                                            "pass_count": stats.pass_count,
                                            "draw_op_count": stats.draw_op_count,
                                            "liquid_glass_passes": stats.liquid_glass_passes,
                                            "mipmap_passes": stats.mipmap_passes,
                                            "direct_scanout": stats.direct_scanout,
                                        })
                                        .to_string(),
                                        Err(err) => json!({
                                            "success": false,
                                            "error": format!("save_png failed: {err}"),
                                        })
                                        .to_string(),
                                    }
                                }
                                Err(err) => json!({
                                    "success": false,
                                    "error": format!("render_graph failed: {err}"),
                                })
                                .to_string(),
                            }
                        }
                        None => json!({
                            "success": false,
                            "error": "offscreen GLES renderer not enabled in this headless session",
                        })
                        .to_string(),
                    };
                    let reply = IpcMessage::new(MessageType::RunCommand, reply_json.into_bytes());
                    if let Err(err) = client.write_reply(&reply) {
                        debug!("ipc poise_capture_png reply write failed: {err}");
                        keep_alive = false;
                        break;
                    }
                    continue;
                }

                if let Some((reply_json, events)) = state.handle_custom_ipc_command(text) {
                    let reply = IpcMessage::new(MessageType::RunCommand, reply_json.into_bytes());
                    if let Err(err) = client.write_reply(&reply) {
                        debug!("ipc custom reply write failed: {err}");
                        keep_alive = false;
                        break;
                    }
                    if !events.is_empty() {
                        state.process_wm_events(events);
                    }
                    continue;
                }
            }

            let mode_name = state.mode_stack.active_mode_name().to_string();
            let config_raw = state.config_raw.clone();
            let (xkb_layouts, xkb_active_layout) = state.xkb_layout_names();
            let session = IpcSessionInfo {
                mode_name: &mode_name,
                config_text: &config_raw,
                xkb_layouts: &xkb_layouts,
                xkb_active_layout,
            };
            match IpcRouter::handle_message(&msg, &mut state.wm, &session) {
                Ok(outcome) => {
                    if let Err(err) = client.write_reply(&outcome.reply) {
                        debug!("ipc reply write failed: {err}");
                        keep_alive = false;
                        break;
                    }
                    if !outcome.wm_events.is_empty() {
                        state.process_wm_events(outcome.wm_events);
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
            ipc_server.return_client(client);
        } else {
            ipc_server.drop_client(client);
        }
    }
}
