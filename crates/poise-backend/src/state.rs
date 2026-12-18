use std::collections::HashMap;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use poise_config::PoiseConfig;
use poise_input::{
    CompositionModeStack, InputAction, InputEvent, Keymap, ModeOutcome, PointerButton,
};
use poise_math::{Point, Rect};
use poise_scene::{
    BufferHandle, ReconcilerConfig, SceneGraph, SceneNodeId, SceneNodeKind, SceneReconciler,
    SurfaceId,
};
use poise_wm::{OutputId, WindowId, WmCommand, WmEvent, WmState};
use serde_json::json;
use smithay::backend::renderer::gles::GlesTexture;
use smithay::backend::renderer::utils::on_commit_buffer_handler;
use smithay::input::keyboard::FilterResult;
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::output::{Mode as OutputMode, Output as SmithayOutput, PhysicalProperties, Subpixel};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::backend::{ClientData, ClientId, DisconnectReason};
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_seat::WlSeat;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{DisplayHandle, Resource};
use smithay::utils::{Logical, Point as SmithayPoint, SERIAL_COUNTER, Size as SmithaySize};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    CompositorClientState, CompositorHandler, CompositorState, SurfaceAttributes, with_states,
};
use smithay::wayland::output::{OutputHandler, OutputManagerState};
use smithay::wayland::selection::SelectionHandler;
use smithay::wayland::selection::data_device::{
    ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
    set_data_device_focus,
};
use smithay::wayland::shell::wlr_layer::{
    Layer as WlrLayer, LayerSurface, LayerSurfaceData, WlrLayerShellHandler, WlrLayerShellState,
};
use smithay::wayland::shell::xdg::{
    PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
    XdgToplevelSurfaceData,
};
use smithay::wayland::shm::{ShmHandler, ShmState, with_buffer_contents};
use smithay::{
    delegate_compositor, delegate_data_device, delegate_layer_shell, delegate_output,
    delegate_seat, delegate_shm, delegate_xdg_shell,
};
use tracing::{debug, info, warn};

use crate::protocols::alpha_modifier::{AlphaModifierGlobalState, commit_surface_alpha};
use crate::protocols::effect_shape::{EffectShapeGlobalState, commit_surface_effect_shape};
use crate::{delegate_alpha_modifier, delegate_effect_shape};

/// Per-client Wayland state attached to each connected Wayland client.
#[derive(Default)]
pub struct PoiseClientState {
    pub compositor_state: CompositorClientState,
}

impl ClientData for PoiseClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

/// CPU-staged SHM pixels waiting for GLES texture upload on the next nested frame.
#[derive(Debug, Clone)]
pub struct PendingShmUpload {
    pub buffer_id: u64,
    pub width: u32,
    pub height: u32,
    pub rgba_bytes: Vec<u8>,
}

/// Layer-shell surface tracking for swaypplet glass overlays, bars, and OSDs.
pub struct TrackedLayerSurface {
    pub layer_surface: LayerSurface,
    pub surface_id: SurfaceId,
    pub scene_node: SceneNodeId,
    pub namespace: String,
    pub layer: WlrLayer,
    pub rect: Rect,
}

/// Main compositor state wiring Smithay protocol globals to Poise's 4 decoupled planes.
pub struct PoiseState {
    pub start_time: Instant,
    pub running: bool,
    pub display_handle: DisplayHandle,

    // Smithay protocol states
    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    pub layer_shell_state: WlrLayerShellState,
    pub shm_state: ShmState,
    pub seat_state: SeatState<Self>,
    pub data_device_state: DataDeviceState,
    pub output_manager_state: OutputManagerState,
    pub effect_shape_state: EffectShapeGlobalState,
    pub alpha_modifier_state: AlphaModifierGlobalState,
    pub seat: Seat<Self>,
    pub smithay_output: SmithayOutput,

    // Poise 4-plane state
    pub config: PoiseConfig,
    pub config_raw: String,
    pub wm: WmState,
    pub scene: SceneGraph,
    pub reconciler: SceneReconciler,
    pub mode_stack: CompositionModeStack,
    pub keymap: Keymap,

    // Wayland <-> Plane 1/2 bridges
    pub primary_output_id: OutputId,
    pub pointer_pos: Point,
    pub window_toplevels: HashMap<WindowId, ToplevelSurface>,
    pub surface_to_window: HashMap<wayland_server::backend::ObjectId, WindowId>,
    pub surface_to_id: HashMap<wayland_server::backend::ObjectId, SurfaceId>,
    pub layer_surfaces: HashMap<wayland_server::backend::ObjectId, TrackedLayerSurface>,
    next_buffer_id: u64,
    pub pending_shm_uploads: Vec<PendingShmUpload>,
    pub gles_textures: HashMap<u64, GlesTexture>,
    pub queued_ipc_events: Vec<WmEvent>,
}

impl PoiseState {
    pub fn new(
        display_handle: DisplayHandle,
        config: PoiseConfig,
        output_name: &str,
        width: u32,
        height: u32,
        animate_layout: bool,
    ) -> Self {
        let compositor_state = CompositorState::new::<Self>(&display_handle);
        let xdg_shell_state = XdgShellState::new::<Self>(&display_handle);
        let layer_shell_state = WlrLayerShellState::new::<Self>(&display_handle);
        let shm_state = ShmState::new::<Self>(&display_handle, vec![]);
        let mut seat_state = SeatState::new();
        let data_device_state = DataDeviceState::new::<Self>(&display_handle);
        let output_manager_state = OutputManagerState::new_with_xdg_output::<Self>(&display_handle);
        let effect_shape_state = EffectShapeGlobalState::new::<Self>(&display_handle);
        let alpha_modifier_state = AlphaModifierGlobalState::new::<Self>(&display_handle);

        let mut seat = seat_state.new_wl_seat(&display_handle, "seat-0");
        let _ = seat.add_keyboard(Default::default(), 200, 25);
        seat.add_pointer();

        let smithay_output = SmithayOutput::new(
            output_name.to_string(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "Poise".into(),
                model: "Virtual".into(),
            },
        );
        let mode = OutputMode {
            size: (width as i32, height as i32).into(),
            refresh: 60_000,
        };
        smithay_output.change_current_state(Some(mode), None, None, Some((0, 0).into()));
        smithay_output.set_preferred(mode);
        let _output_global = smithay_output.create_global::<Self>(&display_handle);

        let mut wm = WmState::new();
        wm.default_layout = config.layout.default_layout;
        wm.inner_gap = config.layout.inner_gap;
        wm.outer_gap = config.layout.outer_gap;
        let output_rect = Rect::new(0.0, 0.0, width as f32, height as f32);
        let (primary_output_id, _) = wm.add_output(output_name, output_rect, 1.0);

        let mut scene = SceneGraph::new();
        let mut reconciler = SceneReconciler::new(ReconcilerConfig {
            spring: config.appearance.spring_config(),
            border_width: config.appearance.border_width,
            corner_radius: config.appearance.corner_radius,
            focused_border: config.appearance.focused_border,
            unfocused_border: config.appearance.unfocused_border,
            animate_layout,
            ..ReconcilerConfig::default()
        });
        reconciler.reconcile(&wm, &mut scene, 0);

        let keymap = config.build_keymap();
        let config_raw = config.to_toml_string();

        Self {
            start_time: Instant::now(),
            running: true,
            display_handle,
            compositor_state,
            xdg_shell_state,
            layer_shell_state,
            shm_state,
            seat_state,
            data_device_state,
            output_manager_state,
            effect_shape_state,
            alpha_modifier_state,
            seat,
            smithay_output,
            config,
            config_raw,
            wm,
            scene,
            reconciler,
            mode_stack: CompositionModeStack::new(),
            keymap,
            primary_output_id,
            pointer_pos: Point::new(width as f32 * 0.5, height as f32 * 0.5),
            window_toplevels: HashMap::new(),
            surface_to_window: HashMap::new(),
            surface_to_id: HashMap::new(),
            layer_surfaces: HashMap::new(),
            next_buffer_id: 1,
            pending_shm_uploads: Vec::new(),
            gles_textures: HashMap::new(),
            queued_ipc_events: Vec::new(),
        }
    }

    #[must_use]
    pub fn now_ms(&self) -> u64 {
        self.start_time.elapsed().as_millis() as u64
    }

    #[must_use]
    pub fn output_rect(&self) -> Rect {
        self.wm
            .outputs
            .get(&self.primary_output_id)
            .map_or(Rect::new(0.0, 0.0, 1280.0, 720.0), |o| o.rect)
    }

    pub fn resize_primary_output(&mut self, width: u32, height: u32) {
        let mode = OutputMode {
            size: (width as i32, height as i32).into(),
            refresh: 60_000,
        };
        self.smithay_output
            .change_current_state(Some(mode), None, None, Some((0, 0).into()));
        let rect = Rect::new(0.0, 0.0, width as f32, height as f32);
        let events = self.wm.resize_output(self.primary_output_id, rect);
        self.process_wm_events(events);
    }

    /// Reconcile `poise-wm` -> `poise-scene`, apply Composition Mode Stack overrides, and tick springs.
    pub fn sync_scene(&mut self, dt_secs: f32) {
        let now = self.now_ms();
        self.wm.set_clock_ms(now);
        let expired = self.wm.configures.expire_timeouts(now);
        for win in expired {
            if let Some(sid) = self.reconciler.surface_for_window(win) {
                self.scene.surfaces.sync_snapshot_to_live(sid);
            }
        }
        self.reconciler.reconcile(&self.wm, &mut self.scene, now);
        let overrides =
            self.mode_stack
                .scene_overrides(&self.wm, &self.reconciler, self.output_rect());
        self.scene.set_overrides(overrides);
        if dt_secs > 0.0 {
            let _ = self.scene.tick(dt_secs);
        }
    }

    /// Process events emitted by `WmState` (send Wayland configures, focus updates, spawns, close).
    pub fn process_wm_events(&mut self, events: Vec<WmEvent>) {
        for ev in &events {
            match ev {
                WmEvent::ConfigureRequested { window, rect, .. } => {
                    if let Some(sid) = self.reconciler.surface_for_window(*window) {
                        self.scene.surfaces.freeze_current_frame(sid);
                    }
                    self.send_toplevel_configure(*window, *rect);
                }
                WmEvent::FocusChanged { window } => {
                    self.update_keyboard_focus(*window);
                }
                WmEvent::WindowCloseRequested { window } => {
                    if let Some(toplevel) = self.window_toplevels.get(window) {
                        toplevel.send_close();
                    } else {
                        // Synthetic window without Wayland client.
                        let closed = self.wm.close_window(*window);
                        self.queued_ipc_events.extend(closed);
                    }
                }
                WmEvent::SpawnRequested(cmd_str) => {
                    spawn_command(cmd_str);
                }
                WmEvent::OverviewToggled => {
                    self.mode_stack.toggle_overview();
                }
                WmEvent::ReloadRequested => {
                    info!("reload config requested");
                }
                WmEvent::LayerEffectsUpdated { namespace } => {
                    debug!(%namespace, "layer_effects updated");
                }
                _ => {}
            }
        }
        self.queued_ipc_events.extend(events);
        self.sync_scene(0.0);
    }

    fn send_toplevel_configure(&self, window: WindowId, rect: Rect) {
        let Some(toplevel) = self.window_toplevels.get(&window) else {
            return;
        };
        let is_focused = self.wm.focused_window() == Some(window);
        let (_, _, w, h) = rect.to_i32_rounded();
        toplevel.with_pending_state(|state| {
            state.size = Some(SmithaySize::from((w.max(1), h.max(1))));
            state.states.set(xdg_toplevel::State::TiledLeft);
            state.states.set(xdg_toplevel::State::TiledRight);
            state.states.set(xdg_toplevel::State::TiledTop);
            state.states.set(xdg_toplevel::State::TiledBottom);
            if is_focused {
                state.states.set(xdg_toplevel::State::Activated);
            } else {
                state.states.unset(xdg_toplevel::State::Activated);
            }
        });
        toplevel.send_configure();
    }

    fn update_keyboard_focus(&mut self, focused_window: Option<WindowId>) {
        // Refresh activated state on all known toplevels.
        for (&win, toplevel) in &self.window_toplevels {
            let active = focused_window == Some(win);
            toplevel.with_pending_state(|state| {
                if active {
                    state.states.set(xdg_toplevel::State::Activated);
                } else {
                    state.states.unset(xdg_toplevel::State::Activated);
                }
            });
            toplevel.send_pending_configure();
        }

        let target_surface = focused_window
            .and_then(|w| self.window_toplevels.get(&w))
            .map(|t| t.wl_surface().clone());

        let serial = SERIAL_COUNTER.next_serial();
        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.set_focus(self, target_surface.clone(), serial);
        }
        if let Some(surface) = target_surface {
            let client = self.display_handle.get_client(surface.id()).ok();
            set_data_device_focus(&self.display_handle, &self.seat, client);
        }
    }

    /// Route a high-level `InputEvent` through Plane 3 (`CompositionModeStack` + inverse-transform hit-test).
    pub fn dispatch_input_event(&mut self, event: InputEvent) -> ModeOutcome {
        self.sync_scene(0.0);
        let outcome = self
            .mode_stack
            .handle_event(&event, &self.wm, &self.scene, &self.keymap);
        match &outcome {
            ModeOutcome::Action(action) => self.execute_input_action(action.clone()),
            ModeOutcome::Consumed => {
                self.sync_scene(0.0);
            }
            ModeOutcome::ForwardToClient { .. } | ModeOutcome::Pop { .. } => {}
        }
        outcome
    }

    pub fn execute_input_action(&mut self, action: InputAction) {
        match action {
            InputAction::Wm(cmd) => {
                let events = self.wm.apply(cmd);
                self.process_wm_events(events);
            }
            InputAction::Spawn(cmd) => spawn_command(&cmd),
            InputAction::ToggleOverview => {
                self.mode_stack.toggle_overview();
                self.sync_scene(0.0);
            }
            InputAction::ToggleClonePreview => {
                let focused = self.wm.focused_window();
                self.mode_stack.toggle_clone_preview(focused);
                self.sync_scene(0.0);
            }
            InputAction::ReloadConfig => {
                info!("config reload triggered");
            }
            InputAction::Quit => {
                info!("quit keybind pressed");
                self.running = false;
            }
        }
    }

    /// Handle Poise-specific diagnostic/harness IPC commands (`poise_click x y`, `poise_inspect_glass`).
    pub fn handle_custom_ipc_command(&mut self, cmd_str: &str) -> Option<(String, Vec<WmEvent>)> {
        let trimmed = cmd_str.trim();
        if let Some(rest) = trimmed.strip_prefix("poise_click ") {
            let nums: Vec<f32> = rest
                .split_whitespace()
                .filter_map(|t| t.parse::<f32>().ok())
                .collect();
            if nums.len() == 2 {
                let pos = Point::new(nums[0], nums[1]);
                self.pointer_pos = pos;
                let _ = self.dispatch_input_event(InputEvent::PointerMotion { pos });
                let _ = self.dispatch_input_event(InputEvent::PointerButton {
                    pos,
                    button: PointerButton::Left,
                    pressed: true,
                });
                let _ = self.dispatch_input_event(InputEvent::PointerButton {
                    pos,
                    button: PointerButton::Left,
                    pressed: false,
                });
                let reply = json!([{
                    "success": true,
                    "focused_window": self.wm.focused_window().map(WindowId::raw),
                    "mode": self.mode_stack.active_mode_name(),
                }])
                .to_string();
                return Some((reply, Vec::new()));
            }
        } else if trimmed == "poise_inspect_glass" {
            self.sync_scene(0.0);
            let paint = self.scene.collect_paint_order();
            let surfaces: Vec<_> = self
                .surface_to_id
                .values()
                .filter_map(|sid| self.scene.surfaces.get(*sid))
                .map(|src| {
                    json!({
                        "surface_id": src.id.0,
                        "alpha_multiplier": src.alpha_multiplier,
                        "layer_namespace": src.layer_namespace,
                        "effect_shape": src.effect_shape,
                    })
                })
                .collect();
            let resolved_glass: Vec<_> = paint
                .iter()
                .filter_map(|n| {
                    n.glass.as_ref().map(|g| {
                        json!({
                            "node_id": n.id.0,
                            "shape_count": g.shapes.len(),
                            "effective_alpha": g.effective_alpha,
                            "frost_radius": g.material.frost_radius,
                            "refraction": g.material.refraction,
                            "surface_kind": g.material.surface.as_str(),
                            "shapes": g.shapes,
                        })
                    })
                })
                .collect();
            let reply = json!({
                "mode": self.mode_stack.active_mode_name(),
                "layer_effects": self.wm.layer_effects,
                "surfaces": surfaces,
                "resolved_glass": resolved_glass,
            })
            .to_string();
            return Some((reply, Vec::new()));
        }
        None
    }

    /// Ensure `wl_surface` has an assigned `SurfaceId` in `SceneGraph::surfaces`.
    fn ensure_surface_id(&mut self, surface: &WlSurface) -> SurfaceId {
        let key = surface.id();
        if let Some(&sid) = self.surface_to_id.get(&key) {
            return sid;
        }
        let sid = self.scene.surfaces.create_surface();
        self.surface_to_id.insert(key, sid);
        sid
    }

    fn record_committed_buffer(&mut self, surface: &WlSurface, surface_id: SurfaceId) {
        let buffer_opt = with_states(surface, |states| {
            let mut cached = states.cached_state.get::<SurfaceAttributes>();
            let attrs = cached.current();
            attrs
                .buffer
                .as_ref()
                .and_then(|assignment| match assignment {
                    smithay::wayland::compositor::BufferAssignment::NewBuffer(buf) => {
                        Some(buf.clone())
                    }
                    smithay::wayland::compositor::BufferAssignment::Removed => None,
                })
        });

        let Some(wl_buffer) = buffer_opt else {
            return;
        };

        let mut uploaded: Option<(u32, u32, bool, Vec<u8>)> = None;
        let _ = with_buffer_contents(&wl_buffer, |ptr, len, spec| {
            if spec.width > 0 && spec.height > 0 && spec.stride > 0 {
                let w = spec.width as u32;
                let h = spec.height as u32;
                let stride = spec.stride as usize;
                let needed = stride.saturating_mul(h as usize);
                if len >= needed {
                    // SAFETY: `with_buffer_contents` guarantees `ptr` is valid for `len` bytes
                    // for the duration of this closure.
                    let slice = unsafe { std::slice::from_raw_parts(ptr, needed) };
                    let mut rgba = vec![0u8; (w * h * 4) as usize];
                    let opaque = matches!(
                        spec.format,
                        wayland_server::protocol::wl_shm::Format::Xrgb8888
                    );
                    for row in 0..(h as usize) {
                        let src_row = &slice[row * stride..row * stride + (w as usize) * 4];
                        let dst_row =
                            &mut rgba[row * (w as usize) * 4..(row + 1) * (w as usize) * 4];
                        for px in 0..(w as usize) {
                            let i = px * 4;
                            // WL_SHM ARGB8888/XRGB8888 in little-endian memory is [B, G, R, A].
                            dst_row[i] = src_row[i + 2];
                            dst_row[i + 1] = src_row[i + 1];
                            dst_row[i + 2] = src_row[i];
                            dst_row[i + 3] = if opaque { 255 } else { src_row[i + 3] };
                        }
                    }
                    uploaded = Some((w, h, opaque, rgba));
                }
            }
        });

        if let Some((width, height, opaque, rgba_bytes)) = uploaded {
            let buffer_id = self.next_buffer_id;
            self.next_buffer_id += 1;
            let handle = BufferHandle {
                id: buffer_id,
                width,
                height,
                opaque,
                generation: buffer_id,
            };
            self.scene.surfaces.commit_buffer(
                surface_id,
                Some(handle),
                vec![Rect::new(0.0, 0.0, width as f32, height as f32)],
            );
            self.pending_shm_uploads.push(PendingShmUpload {
                buffer_id,
                width,
                height,
                rgba_bytes,
            });
            wl_buffer.release();
        }
    }

    pub fn forward_pointer_motion(&mut self, pos: Point, time_msec: u32) {
        self.pointer_pos = pos;
        let outcome = self.dispatch_input_event(InputEvent::PointerMotion { pos });
        if let ModeOutcome::ForwardToClient { hit } = outcome
            && let Some(pointer) = self.seat.get_pointer()
        {
            let focus = hit.and_then(|h| {
                let win = h.window_id?;
                let toplevel = self.window_toplevels.get(&win)?;
                let rect = self.wm.window_rect(win).unwrap_or(Rect::ZERO);
                Some((
                    toplevel.wl_surface().clone(),
                    SmithayPoint::<f64, Logical>::from((f64::from(rect.x), f64::from(rect.y))),
                ))
            });
            let serial = SERIAL_COUNTER.next_serial();
            pointer.motion(
                self,
                focus,
                &smithay::input::pointer::MotionEvent {
                    location: (f64::from(pos.x), f64::from(pos.y)).into(),
                    serial,
                    time: time_msec,
                },
            );
            pointer.frame(self);
        }
    }

    pub fn forward_pointer_button(&mut self, button_code: u32, pressed: bool, time_msec: u32) {
        let button = match button_code {
            0x110 => PointerButton::Left,
            0x111 => PointerButton::Right,
            0x112 => PointerButton::Middle,
            other => PointerButton::Other(other),
        };
        let outcome = self.dispatch_input_event(InputEvent::PointerButton {
            pos: self.pointer_pos,
            button,
            pressed,
        });
        if matches!(
            outcome,
            ModeOutcome::ForwardToClient { .. }
                | ModeOutcome::Action(InputAction::Wm(WmCommand::FocusWindow(_)))
        ) && let Some(pointer) = self.seat.get_pointer()
        {
            let serial = SERIAL_COUNTER.next_serial();
            pointer.button(
                self,
                &smithay::input::pointer::ButtonEvent {
                    button: button_code,
                    state: if pressed {
                        smithay::backend::input::ButtonState::Pressed
                    } else {
                        smithay::backend::input::ButtonState::Released
                    },
                    serial,
                    time: time_msec,
                },
            );
            pointer.frame(self);
        }
    }

    pub fn forward_key(
        &mut self,
        keycode: smithay::backend::input::Keycode,
        state: smithay::backend::input::KeyState,
        time_msec: u32,
    ) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let serial = SERIAL_COUNTER.next_serial();
        let pressed = state == smithay::backend::input::KeyState::Pressed;
        let mut pending_action: Option<InputAction> = None;

        keyboard.input::<(), _>(
            self,
            keycode,
            state,
            serial,
            time_msec,
            |poise, mods, handle| {
                let keysym = handle.modified_sym();
                let raw_name = smithay::input::keyboard::xkb::keysym_get_name(keysym);
                let normalized = normalize_keysym_name(&raw_name);
                let poise_mods = poise_input::Modifiers {
                    super_key: mods.logo,
                    alt: mods.alt,
                    ctrl: mods.ctrl,
                    shift: mods.shift,
                };
                let ev = InputEvent::Key {
                    modifiers: poise_mods,
                    key: normalized,
                    pressed,
                };
                let outcome =
                    poise
                        .mode_stack
                        .handle_event(&ev, &poise.wm, &poise.scene, &poise.keymap);
                match outcome {
                    ModeOutcome::Action(act) => {
                        pending_action = Some(act);
                        FilterResult::Intercept(())
                    }
                    ModeOutcome::Consumed => FilterResult::Intercept(()),
                    ModeOutcome::Pop { commit } => {
                        if let Some(cmd) = commit {
                            pending_action = Some(InputAction::Wm(cmd));
                        }
                        FilterResult::Intercept(())
                    }
                    ModeOutcome::ForwardToClient { .. } => FilterResult::Forward,
                }
            },
        );

        if let Some(action) = pending_action {
            self.execute_input_action(action);
        } else {
            self.sync_scene(0.0);
        }
    }
}

fn normalize_keysym_name(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    match lower.as_str() {
        "iso_left_tab" => "tab".to_string(),
        "exclam" => "1".to_string(),
        "at" => "2".to_string(),
        "numbersign" => "3".to_string(),
        "dollar" => "4".to_string(),
        "percent" => "5".to_string(),
        "asciicircum" => "6".to_string(),
        "ampersand" => "7".to_string(),
        "asterisk" => "8".to_string(),
        "parenleft" => "9".to_string(),
        other => other.to_string(),
    }
}

fn spawn_command(cmd_str: &str) {
    info!(command = %cmd_str, "spawning command");
    if let Err(err) = Command::new("sh").arg("-c").arg(cmd_str).spawn() {
        warn!(command = %cmd_str, "failed to spawn: {err}");
    }
}

// ── Smithay Protocol Handlers ────────────────────────────────────────────

impl CompositorHandler for PoiseState {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(
        &self,
        client: &'a wayland_server::Client,
    ) -> &'a CompositorClientState {
        &client
            .get_data::<PoiseClientState>()
            .expect("PoiseClientState attached")
            .compositor_state
    }

    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
        let sid = self.ensure_surface_id(surface);

        // Apply double-buffered swaypplet glass surface extensions atomically on commit.
        if let Some(alpha) = commit_surface_alpha(surface) {
            self.scene.surfaces.set_alpha_multiplier(sid, alpha);
        }
        if let Some(effect_shape) = commit_surface_effect_shape(surface) {
            self.scene.surfaces.set_effect_shape(sid, effect_shape);
        }

        // Capture SHM buffer into SurfaceStore (+ staging queue for GLES upload).
        self.record_committed_buffer(surface, sid);

        // If this surface is a managed xdg_toplevel, handle initial configure & title/app_id updates.
        if let Some(&window_id) = self.surface_to_window.get(&surface.id()) {
            let (title, app_id, initial_sent) = with_states(surface, |states| {
                let guard = states
                    .data_map
                    .get::<XdgToplevelSurfaceData>()
                    .and_then(|d| d.lock().ok());
                guard.map_or((None, None, true), |g| {
                    (g.title.clone(), g.app_id.clone(), g.initial_configure_sent)
                })
            });
            self.wm.update_window_metadata(window_id, title, app_id);
            if !initial_sent && let Some(rect) = self.wm.window_rect(window_id) {
                self.send_toplevel_configure(window_id, rect);
            }
            // Acknowledge any pending snapshot transition once client commits a buffer.
            if self
                .scene
                .surfaces
                .get(sid)
                .and_then(|s| s.live_buffer)
                .is_some()
            {
                if let Some(pending) = self.wm.configures.pending_for(window_id) {
                    self.wm.configures.ack_commit(window_id, pending.serial);
                }
                self.scene.surfaces.sync_snapshot_to_live(sid);
            }
        }

        // If this surface is a wlr-layer-shell surface, ensure initial configure was sent.
        if let Some(layer_entry) = self.layer_surfaces.get(&surface.id()) {
            let initial_sent = with_states(surface, |states| {
                states
                    .data_map
                    .get::<LayerSurfaceData>()
                    .and_then(|d| d.lock().ok())
                    .is_some_and(|g| g.initial_configure_sent)
            });
            if !initial_sent {
                let (_, _, w, h) = layer_entry.rect.to_i32_rounded();
                layer_entry.layer_surface.with_pending_state(|state| {
                    state.size = Some((w.max(1), h.max(1)).into());
                });
                layer_entry.layer_surface.send_configure();
            }
        }

        self.sync_scene(0.0);
    }
}

impl BufferHandler for PoiseState {
    fn buffer_destroyed(&mut self, _buffer: &WlBuffer) {}
}

impl ShmHandler for PoiseState {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl XdgShellHandler for PoiseState {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let wl_surface = surface.wl_surface().clone();
        let sid = self.ensure_surface_id(&wl_surface);
        let (window_id, events) = self.wm.open_window("Untitled", "unknown");
        self.reconciler.bind_surface(window_id, sid);
        self.surface_to_window.insert(wl_surface.id(), window_id);
        self.window_toplevels.insert(window_id, surface);
        self.process_wm_events(events);
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        let key = surface.wl_surface().id();
        if let Some(window_id) = self.surface_to_window.remove(&key) {
            self.window_toplevels.remove(&window_id);
            let events = self.wm.close_window(window_id);
            self.process_wm_events(events);
        }
        if let Some(sid) = self.surface_to_id.remove(&key) {
            self.scene.surfaces.remove(sid);
        }
    }

    fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
        let _ = surface.send_configure();
    }

    fn grab(&mut self, _surface: PopupSurface, _seat: WlSeat, _serial: smithay::utils::Serial) {}

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        _positioner: PositionerState,
        token: u32,
    ) {
        surface.send_repositioned(token);
    }
}

impl WlrLayerShellHandler for PoiseState {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell_state
    }

    fn new_layer_surface(
        &mut self,
        surface: LayerSurface,
        _output: Option<WlOutput>,
        layer: WlrLayer,
        namespace: String,
    ) {
        let wl_surface = surface.wl_surface().clone();
        let sid = self.ensure_surface_id(&wl_surface);
        self.scene
            .surfaces
            .set_layer_namespace(sid, Some(namespace.clone()));

        let out_rect = self.output_rect();
        let z_index = match layer {
            WlrLayer::Background => -500,
            WlrLayer::Bottom => -100,
            WlrLayer::Top => 600,
            WlrLayer::Overlay => 800,
        };
        let scene_node = self.scene.add_node(
            self.scene.root,
            SceneNodeKind::LayerSurface {
                surface: sid,
                namespace: namespace.clone(),
            },
            out_rect,
        );
        if let Some(n) = self.scene.get_mut(scene_node) {
            n.z_index = z_index;
        }

        let (_, _, w, h) = out_rect.to_i32_rounded();
        surface.with_pending_state(|state| {
            state.size = Some((w.max(1), h.max(1)).into());
        });
        surface.send_configure();

        self.layer_surfaces.insert(
            wl_surface.id(),
            TrackedLayerSurface {
                layer_surface: surface,
                surface_id: sid,
                scene_node,
                namespace,
                layer,
                rect: out_rect,
            },
        );
        self.sync_scene(0.0);
    }

    fn layer_destroyed(&mut self, surface: LayerSurface) {
        let key = surface.wl_surface().id();
        if let Some(entry) = self.layer_surfaces.remove(&key) {
            self.scene.remove_node(entry.scene_node);
            self.scene.surfaces.remove(entry.surface_id);
        }
        self.surface_to_id.remove(&key);
        self.sync_scene(0.0);
    }
}

impl SeatHandler for PoiseState {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }

    fn focus_changed(&mut self, _seat: &Seat<Self>, _focused: Option<&WlSurface>) {}
    fn cursor_image(
        &mut self,
        _seat: &Seat<Self>,
        _image: smithay::input::pointer::CursorImageStatus,
    ) {
    }
}

impl SelectionHandler for PoiseState {
    type SelectionUserData = ();
}

impl DataDeviceHandler for PoiseState {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device_state
    }
}

impl ClientDndGrabHandler for PoiseState {}
impl ServerDndGrabHandler for PoiseState {}

impl OutputHandler for PoiseState {}

delegate_compositor!(PoiseState);
delegate_shm!(PoiseState);
delegate_xdg_shell!(PoiseState);
delegate_layer_shell!(PoiseState);
delegate_seat!(PoiseState);
delegate_data_device!(PoiseState);
delegate_output!(PoiseState);
delegate_effect_shape!(PoiseState);
delegate_alpha_modifier!(PoiseState);

// Keep Arc/Mutex referenced cleanly if needed by future extensions.
const _: Option<Arc<Mutex<()>>> = None;
