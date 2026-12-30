//! The engine's half of the shell's text commands (`poise_shell::Effect::EngineCommand`): its
//! diagnostic and test commands (`poise_tick`, captures, injected input, virtual outputs, the
//! inspections of `handle_engine_command`) and its part of a debug dump
//! (`poise_shell::ENGINE_DEBUG`).
//!
//! The shell owns its sockets and their wire format. It asks inside a call; the engine answers
//! after it, with the shell in place again (a command may send input that the shell handles),
//! in order, each with `Event::EngineReply`.

use std::time::Instant;

use poise_render::gles::ClientTextureMemory;
use poise_render::{PrimaryPlanePlan, RenderGraph};
use poise_shell::Event;
use serde_json::{Value, json};

use crate::headless::flush_pending_shm_uploads;
use crate::nested::ensure_graph_dmabufs_imported;
use crate::renderer::{CaptureRenderer, Offscreen};
use crate::state::PoiseState;

impl PoiseState {
    /// Answer the shell's commands for the engine, oldest first, until none is left (a reply
    /// may lead to the next command). `offscreen` serves `poise_capture_png`, and
    /// `backend_debug` adds the backend's state to the debug dump.
    pub fn answer_engine_commands(
        &mut self,
        mut offscreen: Option<&mut Offscreen>,
        backend_debug: Option<&dyn Fn() -> Value>,
    ) {
        while let Some(command) = self.engine_commands.pop_front() {
            let reply = EngineCommands {
                state: self,
                offscreen: offscreen.as_deref_mut(),
                backend_debug,
            }
            .answer(&command);
            self.deliver(&Event::EngineReply(reply));
        }
    }

    /// Read the shell's sockets: it answers what waits there, and asks the engine for its part.
    pub fn poll_shell(&mut self) {
        self.call_shell(|shell, me, fx| {
            if !me.content_changed.is_empty() {
                let event = Event::ContentChanged(std::mem::take(&mut me.content_changed));
                let _ = shell.event(me, &event, fx);
                if let Event::ContentChanged(mut windows) = event {
                    // Kept for the next time, so that no frame allocates.
                    windows.clear();
                    me.content_changed = windows;
                }
            }
            shell.poll(me, fx);
        });
    }
}

struct EngineCommands<'a> {
    state: &'a mut PoiseState,
    offscreen: Option<&'a mut Offscreen>,
    backend_debug: Option<&'a dyn Fn() -> Value>,
}

impl EngineCommands<'_> {
    fn answer(&mut self, command: &str) -> Option<String> {
        let command = command.trim();
        if command == poise_shell::ENGINE_DEBUG {
            return Some(self.engine_debug().to_string());
        }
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

    /// The engine's part of `poisectl debug dump`.
    fn engine_debug(&self) -> Value {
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
            "suspended": state.suspension.told(),
            "resizes": state.resize_times.borrow().json(),
            "keys_to_shell": state.keys.to_shell,
            "locked_bindings_matched": state.keys.locked_bindings,
            "set_at_runtime": state.engine_settings(),
            "backend": self.backend_json(),
        })
    }

    /// The backend's part of the dump. `gpu_memory` (`poisectl debug gpu-memory`) holds what the
    /// renderer has on the GPU and the textures it made from client buffers.
    fn backend_json(&self) -> Value {
        let mut backend = self
            .backend_debug
            .map_or_else(|| json!({ "kind": "headless/nested" }), |f| f());
        if let Some(r) = &self.state.renderer {
            backend["renderer"] = json!({
                "asked_for": r.requested.as_str(),
                "active": r.active.as_str(),
                "device": r.device_name,
                "why_not": r.fallback_reason,
            });
        }
        if let Some(Offscreen::Gles(gles)) = self.offscreen.as_deref() {
            backend["gl_renderer"] = json!(gles.gl_renderer_name());
            backend["gpu_memory"] = json!({ "renderer": gles.backend().gpu_memory() });
        }
        if let Some(Offscreen::Vulkan(scene)) = self.offscreen.as_deref() {
            backend["gpu_memory"] = scene.memory_json();
        }
        backend["dmabuf_imports"] = json!(self.state.dmabuf_imports);
        backend["client_textures"] =
            json!(self.state.gles_textures.len() + self.state.vulkan_textures.len());
        backend["client_buffers"] = json!(self.state.committed_buffers.len());
        backend["closing_pictures"] = json!(self.state.leaving.len());
        backend["dmabufs_known"] = json!(self.state.imported_dmabufs.len());
        if let Some(memory) = backend.get_mut("gpu_memory").and_then(Value::as_object_mut) {
            // The Vulkan renderer keeps its own, and has told of them.
            memory
                .entry("client_textures")
                .or_insert_with(|| json!(ClientTextureMemory::of(&self.state.gles_textures)));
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
        let Some(offscreen) = self.offscreen.as_deref_mut() else {
            return json!({
                "success": false,
                "error": "offscreen GLES renderer not enabled in this headless session",
            });
        };
        match offscreen {
            Offscreen::Gles(gles) => flush_pending_shm_uploads(gles, state),
            Offscreen::Vulkan(scene) => scene.flush_uploads(state),
        }
        state.sync_scene(0.0);
        let out_rect = state.output_rect();
        let frame_start = Instant::now();
        let graph = RenderGraph::compile(&state.scene, out_rect, vec![out_rect]);
        let drawn = match offscreen {
            Offscreen::Gles(gles) => {
                // This renderer draws with textures of its own.
                ensure_graph_dmabufs_imported(&mut gles.renderer, state, &graph);
                let dmabufs: Vec<u64> = (state.committed_buffers.values())
                    .filter(|b| b.dmabuf.is_some())
                    .map(|b| b.buffer_id)
                    .collect();
                for id in &dmabufs {
                    if let Some(texture) = state.gles_textures.get(id) {
                        gles.textures.insert(*id, texture.clone());
                    }
                }
                let drawn = gles.render_graph(&graph);
                gles.textures.retain(|id, _| !dmabufs.contains(id));
                drawn.map(|(frame, stats)| (stats, frame))
            }
            Offscreen::Vulkan(scene) => {
                scene.import_dmabufs(state, &graph);
                scene.picture(&graph)
            }
        };
        match drawn {
            Ok((stats, frame)) => {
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
                        "gl_renderer": offscreen.device_name(),
                        "pass_count": stats.pass_count,
                        "draw_op_count": stats.draw_op_count,
                        "liquid_glass_passes": stats.liquid_glass_passes,
                        "mipmap_passes": stats.mipmap_passes,
                        "direct_scanout": stats.direct_scanout,
                        "scanout_refused": match graph.kms_plan.primary {
                            PrimaryPlanePlan::GpuComposite { reason } => Some(reason.as_str()),
                            PrimaryPlanePlan::DirectScanout { .. } => None,
                        },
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
