//! What the shell's Sway IPC (`poise_shell_i3::ipc`) asks of the engine: the engine's own
//! diagnostic and test commands, its part of `poise_debug_dump`, and the parts of the shell that
//! are still here (the modes, presence, the config text).
//!
//! The engine does not speak the wire format: the shell routes every request and hands this
//! adapter only what it does not answer itself.

use std::time::Instant;

use poise_render::RenderGraph;
use poise_render::gles::{ClientTextureMemory, OffscreenGlesRenderer};
use poise_shell_i3::ipc::{self, DrawnFrames, IpcHost, ModeFacts, SessionFacts};
use poise_wm::{WmEvent, WmState};
use serde_json::{Value, json};

use crate::headless::flush_pending_shm_uploads;
use crate::state::PoiseState;

/// The Sway IPC socket, on the engine's loop.
pub type IpcServer = ipc::IpcServer<PoiseState>;

/// Answer every waiting Sway IPC request. `offscreen_gles` serves `poise_capture_png`, and
/// `backend_debug` adds the backend's state to `poise_debug_dump`.
pub(crate) fn poll_ipc(
    server: &mut IpcServer,
    state: &mut PoiseState,
    offscreen_gles: Option<&mut OffscreenGlesRenderer>,
    backend_debug: Option<&dyn Fn() -> Value>,
) {
    let mut host = EngineIpc {
        state,
        offscreen_gles,
        backend_debug,
    };
    ipc::poll(server, &mut host);
}

struct EngineIpc<'a> {
    state: &'a mut PoiseState,
    offscreen_gles: Option<&'a mut OffscreenGlesRenderer>,
    backend_debug: Option<&'a dyn Fn() -> Value>,
}

impl IpcHost for EngineIpc<'_> {
    fn wm(&mut self) -> &mut WmState {
        &mut self.state.wm
    }

    fn session_facts(&mut self) -> SessionFacts {
        let (xkb_layouts, xkb_active_layout) = self.state.xkb_layout_names();
        SessionFacts {
            mode_name: self.state.shell.mode_stack.active_mode_name().to_string(),
            config_text: self.state.shell.config_raw.clone(),
            xkb_layouts,
            xkb_active_layout,
        }
    }

    fn drawn(&mut self, events: &[WmEvent]) -> DrawnFrames {
        self.state.drawn_frames(events)
    }

    fn engine_command(&mut self, command: &str) -> Option<String> {
        if let Some(rest) = command.strip_prefix("poise_tick ")
            && let Ok(ms) = rest.trim().parse::<f32>()
        {
            let dt_secs = (ms / 1000.0).max(0.0);
            if let Some(clock) = &mut self.state.manual_clock_ms {
                *clock += (dt_secs * 1000.0).round() as u64;
            }
            self.state.sync_scene(dt_secs);
            self.state.rebase_pointer();
            return Some(json!({ "success": true, "tick_ms": ms }).to_string());
        }
        if let Some(path) = command.strip_prefix("poise_capture_png ") {
            return Some(self.capture_png(path.trim()).to_string());
        }
        self.state.handle_engine_command(command)
    }

    fn engine_debug(&mut self) -> Value {
        let state = &*self.state;
        let (keyboard_focus, keyboard_grab) = state.keyboard_debug_json();
        json!({
            "xdg_ping": state.xdg_ping_json(),
            "wayland_display": state.wayland_display_name,
            "session_locked": state.is_session_locked(),
            "lock_fade": state.lock_fade.phase_name(),
            "keyboard_leds": state.keyboard_leds_json(),
            "keyboard_focus": keyboard_focus,
            "keyboard_grab": keyboard_grab,
            "idle_inhibit": state.idle_inhibit_json(),
            "backend": self.backend_json(),
        })
    }

    fn inspect_visuals(&mut self) -> Value {
        let state = &mut *self.state;
        state.sync_scene(0.0);
        let modes = ModeFacts {
            name: state.shell.mode_stack.active_mode_name().to_string(),
            preview_active: state.shell.mode_stack.is_layout_preview_active(),
            preview_label: state
                .shell
                .mode_stack
                .active_layout_preview()
                .map(|p| p.label.clone()),
        };
        let now = state.now_ms();
        state
            .shell
            .inspect_visuals(&state.wm, &state.scene, &state.shell.presence, &modes, now)
    }

    fn process_wm_events(&mut self, events: Vec<WmEvent>) {
        self.state.process_wm_events(events);
    }
}

impl EngineIpc<'_> {
    /// The backend's part of the dump. `gpu_memory` (`poisectl debug gpu-memory`) holds what the
    /// renderer has on the GPU and the textures it made from client buffers.
    fn backend_json(&self) -> Value {
        let mut backend = self
            .backend_debug
            .map_or_else(|| json!({ "kind": "headless/nested" }), |f| f());
        if let Some(gles) = self.offscreen_gles.as_deref() {
            backend["gl_renderer"] = json!(gles.gl_renderer_name());
            backend["gpu_memory"] = json!({ "renderer": gles.backend().gpu_memory() });
        }
        backend["dmabuf_imports"] = json!(self.state.dmabuf_imports);
        backend["dmabufs_known"] = json!(self.state.imported_dmabufs.len());
        if let Some(memory) = backend.get_mut("gpu_memory").and_then(Value::as_object_mut) {
            let clients = ClientTextureMemory::of(&self.state.gles_textures);
            memory.insert("client_textures".to_string(), json!(clients));
        }
        backend
    }

    /// `poise_capture_png PATH`: draw the scene offscreen and save it. A path that ends in `.rgba`
    /// gets the bare pixels, top row first: a test that looks at every frame of an animation would
    /// spend most of its time packing and unpacking PNGs.
    fn capture_png(&mut self, path: &str) -> Value {
        let state = &mut *self.state;
        if state.is_session_locked() {
            let err = state.refuse_while_locked("screenshot").err();
            return json!({ "success": false, "error": err.map(|e| e.to_string()) });
        }
        let Some(gles) = self.offscreen_gles.as_deref_mut() else {
            return json!({
                "success": false,
                "error": "offscreen GLES renderer not enabled in this headless session",
            });
        };
        flush_pending_shm_uploads(gles, state);
        state.sync_scene(0.0);
        let out_rect = state.output_rect();
        let frame_start = Instant::now();
        let graph = RenderGraph::compile(&state.scene, out_rect, vec![out_rect]);
        match gles.render_graph(&graph) {
            Ok((frame, stats)) => {
                let frame_us = frame_start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
                state.record_frame(frame_us, stats.direct_scanout);
                let saved = if path.ends_with(".rgba") {
                    std::fs::write(path, &frame.data).map_err(Into::into)
                } else {
                    frame.save_png(path)
                };
                match saved {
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
                    }),
                    Err(err) => json!({
                        "success": false,
                        "error": format!("saving the capture failed: {err}"),
                    }),
                }
            }
            Err(err) => json!({
                "success": false,
                "error": format!("render_graph failed: {err}"),
            }),
        }
    }
}

impl PoiseState {
    /// What the look draws for each window now, for the shell's IPC, with what was drawn last
    /// for the windows that `events` closes.
    pub(crate) fn drawn_frames(&mut self, events: &[WmEvent]) -> DrawnFrames {
        let now = self.now_ms();
        self.refresh_look_scales();
        let styles = self
            .shell
            .presence
            .styles(&self.wm, &self.shell.overlays().spotlight, now);
        let metrics = self.shell.look.output_metrics(&self.look_scales);
        let desktop = self.desktop_cache.desktop(&self.wm, metrics, &styles);
        let drawn = ipc::drawn_frames(self.shell.look.as_ref(), desktop);
        self.shell.ipc.remember_drawn(drawn, events)
    }

    /// Send the WM events queued since the last call to IPC subscribers.
    pub(crate) fn flush_ipc_events(&mut self, server: &mut IpcServer) {
        if self.shell.ipc.events.is_empty() {
            return;
        }
        let events = std::mem::take(&mut self.shell.ipc.events);
        let drawn = server
            .needs_drawn(&events)
            .then(|| self.drawn_frames(&events));
        server.broadcast(&events, &self.wm, drawn.as_ref());
    }
}
