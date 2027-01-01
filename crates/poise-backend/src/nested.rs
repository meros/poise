//! Poise in a window of another desktop (`--nested`), and drawing for nobody to see (`--offscreen`).

use std::collections::HashSet;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use poise_math::Point;
use poise_render::gles::{GlTarget, GlesRenderer, InWindow};
use poise_render::{
    CursorPlanePlan, DrawOp, PassKind, RenderGraph, RendererPreference, RgbaFrame,
    VulkanDevicePreference,
};
use poise_types::input::{DeviceType, Input, InputEvent, Scroll, ScrollBy, ScrollSource};
use smithay::backend::input::{
    AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event as _, InputEvent as WindowInput,
    KeyState, KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent,
};
use smithay::backend::renderer::utils::Buffer as RendererBuffer;
use smithay::backend::winit::{self, WinitEvent, WinitGraphicsBackend, WinitInput};
use smithay::reexports::winit::dpi::LogicalSize;
use smithay::reexports::winit::window::Window as WinitWindow;
use smithay::utils::Rectangle;
use tracing::{info, warn};

use crate::capture::service_captures;
use crate::host::Pretend;
use crate::renderer::{AnyScene, GlesScene, start_offscreen};
use crate::runtime::{BackendLoopHooks, SharedRuntime, WaylandSocketSpec};
use crate::spring_clock::spring_step;
use crate::state::PoiseState;
use crate::vulkan_window::VulkanWindow;

/// The window of Smithay, with what draws in it.
pub(crate) type GlesWindow = WinitGraphicsBackend<InWindow<GlesScene>>;

const FRAME_INTERVAL_60HZ: Duration = Duration::from_micros(16_667);

/// Configuration for running Poise inside a nested Wayland/X11 window (or offscreen EGL target)
/// via Smithay + GLES3.
#[derive(Debug, Clone)]
pub struct NestedConfig {
    pub width: u32,
    pub height: u32,
    pub wayland_socket: Option<String>,
    /// Control socket of `poise-host`, when that started Poise.
    pub host: Option<Arc<OwnedFd>>,
    pub ipc_socket: PathBuf,
    pub ai_socket: Option<PathBuf>,
    /// Makes the shell (`poise --shell`); none by default.
    pub shell: poise_shell::ShellFactory,
    pub exec_on_start: Option<String>,
    pub run_config_exec: bool,
    pub renderer: RendererPreference,
}

impl Default for NestedConfig {
    fn default() -> Self {
        let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_string());
        // SAFETY: `getuid` is always safe and side-effect free.
        let uid = unsafe { libc::getuid() };
        Self {
            width: 1280,
            height: 720,
            wayland_socket: None,
            host: None,
            ipc_socket: PathBuf::from(runtime)
                .join(format!("sway-ipc.{uid}.{}.sock", std::process::id())),
            ai_socket: None,
            shell: poise_shell::ShellFactory::default(),
            exec_on_start: None,
            run_config_exec: false,
            renderer: RendererPreference::Auto,
        }
    }
}

/// Collect cloned `RendererBuffer` handles for every client buffer sampled by `graph` so GLES3
/// composited frames retain them until GPU sampling completes (preventing premature
/// `linux-drm-syncobj-v1` release signals and `wl_buffer.release`).
pub(crate) fn collect_graph_buffers(
    graph: &RenderGraph,
    state: &PoiseState,
) -> Vec<RendererBuffer> {
    let mut ids = Vec::new();
    collect_graph_buffer_ids(graph, &mut ids);
    let mut seen = HashSet::with_capacity(ids.len());
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        if seen.insert(id)
            && let Some(rec) = state.committed_buffers.get(&id)
        {
            out.push(rec.renderer_buffer.clone());
        }
    }
    out
}

pub(crate) fn collect_graph_buffer_ids(graph: &RenderGraph, out: &mut Vec<u64>) {
    for pass in &graph.passes {
        match &pass.kind {
            PassKind::MipmapDownscale { buffer, .. } | PassKind::DirectScanout { buffer, .. } => {
                out.push(buffer.id);
            }
            PassKind::MainComposite { ops } | PassKind::OffscreenGroup { ops, .. } => {
                for op in ops {
                    match op {
                        DrawOp::Surface { buffer, .. } => out.push(buffer.id),
                        DrawOp::CrossfadeSurface {
                            old_buffer,
                            new_buffer,
                            ..
                        } => {
                            out.push(old_buffer.id);
                            out.push(new_buffer.id);
                        }
                        DrawOp::LiquidGlassOverlay {
                            surface_buffer: Some(b),
                            ..
                        } => out.push(b.id),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    if let CursorPlanePlan::SoftwareComposite {
        buffer: Some(b), ..
    } = graph.kms_plan.cursor
    {
        out.push(b.id);
    }
}

fn wayland_spec_from_opt(opt: &Option<String>) -> WaylandSocketSpec {
    match opt {
        Some(name) => WaylandSocketSpec::Named(name.clone()),
        None => WaylandSocketSpec::Auto {
            prefix: "wayland-poise",
            range: 0..32,
        },
    }
}

fn save_screenshot(picture: &RgbaFrame, path: &Path) {
    match picture.save_png(path) {
        Ok(()) => info!(path = %path.display(), "saved a screenshot"),
        Err(err) => warn!("failed to write screenshot {}: {err}", path.display()),
    }
}

struct NestedHooks {
    /// The window, and the GLES renderer that draws it.
    window: GlesWindow,
    /// Draws the frames when Vulkan was asked for and works; the window then only shows them.
    vulkan: Option<VulkanWindow>,
    last_frame: Instant,
    /// Whether a spring ran at the end of the last frame ([`crate::spring_clock`]).
    springs_ran: bool,
    force_render: bool,
}

impl NestedHooks {
    /// What draws the frames.
    fn scene(&mut self) -> &mut AnyScene {
        match &mut self.vulkan {
            Some(vulkan) => &mut vulkan.scene,
            None => &mut self.window.renderer().0,
        }
    }

    /// Draws `graph` into the window, which the caller then submits.
    fn draw(&mut self, state: &mut PoiseState, graph: &RenderGraph) -> Result<(), String> {
        if let Some(vulkan) = &mut self.vulkan {
            return vulkan.draw(&mut self.window, state, graph);
        }
        self.window.renderer().0.import_dmabufs(state, graph);
        let sampled = collect_graph_buffers(graph, state);
        let (InWindow(scene), framebuffer) = self.window.bind().map_err(|e| e.to_string())?;
        let drawn = (scene.renderer).draw_in_window(&mut GlTarget::from(framebuffer), graph);
        drop(sampled);
        let stats = drawn.map_err(|e| e.to_string())?;
        state.scene.damage.add_rects(stats.copies_wait_at);
        Ok(())
    }

    fn has_pending_work(&self, state: &PoiseState) -> bool {
        self.force_render
            || state.scene.damage.is_dirty()
            || state.held_motion_waits()
            || state.motion_runs()
            || state.pending_screenshot_path.is_some()
            || state.captures.waiting_count() > 0
            || state.has_pending_frame_callbacks()
            || state.is_session_locked()
    }
}

impl BackendLoopHooks for NestedHooks {
    fn on_quiet(&mut self) {
        self.scene().release_uploads();
        self.window.renderer().0.release_uploads();
    }

    fn on_start(&mut self, state: &mut PoiseState) {
        self.force_render = true;
        self.post_dispatch(state);
    }

    fn post_dispatch(&mut self, state: &mut PoiseState) {
        state.process_virtual_output_requests();
        self.scene().flush_uploads(state);

        if !self.has_pending_work(state) {
            return;
        }
        let elapsed = self.last_frame.elapsed();
        if !self.force_render && elapsed < FRAME_INTERVAL_60HZ {
            return;
        }
        self.force_render = false;
        let dt = spring_step(elapsed, self.springs_ran, FRAME_INTERVAL_60HZ);
        self.last_frame = Instant::now();

        state.sync_scene(dt);
        self.springs_ran = state.motion_runs();
        state.rebase_pointer();
        let scene = self.scene();
        scene.ensure_wallpaper(state, true);
        service_captures(state, scene);

        let frame_start = Instant::now();
        let out_rect = state.output_rect();
        let damage = state.scene.damage.take_clipped(out_rect);
        let graph = RenderGraph::compile(&state.scene, out_rect, damage);
        let drawn = self.draw(state, &graph);
        if let Err(err) = &drawn {
            warn!("frame render failed: {err}");
        }
        if let Some(path) = state.pending_screenshot_path.take() {
            match self.scene().picture(&graph) {
                Ok((_, picture)) => save_screenshot(&picture, &path),
                Err(err) => warn!("screenshot failed: {err}"),
            }
        }
        let full = Rectangle::from_size(self.window.window_size());
        // A failed frame is not shown: the window keeps the last one.
        let shown = drawn.is_ok() && self.window.submit(Some(&[full])).is_ok();
        let frame_us = frame_start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
        state.note_shown_frame(frame_start);
        state.record_frame(frame_us, false);
        state.confirm_session_lock(shown);
        state.send_frame_callbacks();
        state.send_presentation_feedback();
    }

    fn next_wakeup(&self, state: &PoiseState) -> Option<Duration> {
        if self.has_pending_work(state) {
            Some(FRAME_INTERVAL_60HZ.saturating_sub(self.last_frame.elapsed()))
        } else {
            None
        }
    }
}

pub fn run_nested(cfg: NestedConfig) -> Result<(), Box<dyn std::error::Error>> {
    let (mut window, winit_evt_loop): (GlesWindow, _) = winit::init_from_attributes(
        WinitWindow::default_attributes()
            .with_inner_size(LogicalSize::new(1280.0, 800.0))
            .with_title("Poise"),
    )?;
    let (vulkan, report) = VulkanWindow::start(cfg.renderer, &window.renderer().0.renderer.device);
    let initial_size = window.window_size();
    let width = initial_size.w.max(1) as u32;
    let height = initial_size.h.max(1) as u32;

    let shell = cfg.shell.make(&crate::runtime::shell_args(
        &cfg.ipc_socket,
        cfg.ai_socket.as_deref(),
    ));
    let mut runtime = SharedRuntime::new(
        WaylandSocketSpec::host_or(
            cfg.host.as_ref(),
            shell.engine_config(),
            &Pretend::default(),
            || wayland_spec_from_opt(&cfg.wayland_socket),
        )?,
        &cfg.ipc_socket,
    )?;

    let mut state = PoiseState::new(
        runtime.display.handle(),
        runtime.loop_handle.clone(),
        shell,
        runtime.wayland_label.clone(),
        "winit-0",
        width,
        height,
    );
    match &vulkan {
        Some(vulkan) => {
            let presenter = &window.renderer().0.renderer.device;
            state.init_dmabuf_from(&vulkan.scene, Some(presenter));
        }
        None => state.init_dmabuf_from(&window.renderer().0, None),
    }
    state.renderer = Some(report);
    if let Some(id) = state.primary_output_id {
        let caps = crate::outputs::HeadCaps {
            custom_modes: false,
            mode_changes: false,
            transforms: crate::outputs::HeadCaps::NORMAL_ONLY,
            adaptive_sync: false,
            gamma_size: 0,
            kms_hdr: false,
        };
        state.register_virtual_head(id, caps);
    }
    if runtime.restore_outputs(&mut state) {
        state.process_virtual_output_requests();
    }
    runtime.start_session(&mut state);

    // Register winit directly on the single main `calloop::EventLoop` (zero polling!).
    runtime
        .loop_handle
        .insert_source(winit_evt_loop, |event, _, state| match event {
            WinitEvent::Resized { size, .. } => {
                state.resize_primary_output(size.w.max(1) as u32, size.h.max(1) as u32);
            }
            WinitEvent::CloseRequested => {
                state.running = false;
            }
            WinitEvent::Redraw => {
                state.scene.damage.mark_full();
            }
            WinitEvent::Input(event) => {
                let Some((ty, time, input)) = translate(event) else {
                    return;
                };
                let Some(device) = state.virtual_input_device(ty) else {
                    return;
                };
                // The window is one output, also when Poise has more.
                if let Input::MotionAbsolute { at } = input {
                    let out = state.output_rect();
                    let at = Point::new(out.w * at.0 as f32, out.h * at.1 as f32);
                    state.forward_pointer_motion(at, time.as_millis() as u32);
                    return;
                }
                state.take_input(&InputEvent {
                    device,
                    time,
                    input,
                });
            }
            _ => {}
        })?;

    info!(
        wayland_display = %runtime.wayland_label,
        swaysock = %cfg.ipc_socket.display(),
        width,
        height,
        "poise nested compositor ready"
    );
    println!(
        "POISE_READY WAYLAND_DISPLAY={} SWAYSOCK={}",
        runtime.wayland_label,
        cfg.ipc_socket.display()
    );

    if cfg.run_config_exec {
        state.run_startup_commands();
    }
    if let Some(cmd) = cfg
        .exec_on_start
        .as_ref()
        .filter(|_| state.is_first_start())
    {
        state.spawn_command(cmd);
    }

    let mut hooks = NestedHooks {
        window,
        vulkan,
        last_frame: Instant::now() - FRAME_INTERVAL_60HZ,
        springs_ran: false,
        force_render: true,
    };
    runtime.run(&mut state, &mut hooks)
}

/// What the window's events are, and what they come from. `None` for touch, which the window does not
/// have yet.
fn translate(event: WindowInput<WinitInput>) -> Option<(DeviceType, Duration, Input)> {
    let (ty, us, input) = match event {
        WindowInput::Keyboard { event } => {
            let key = Input::Key {
                code: event.key_code().raw().saturating_sub(8),
                pressed: event.state() == KeyState::Pressed,
            };
            (DeviceType::Keyboard, event.time(), key)
        }
        WindowInput::PointerMotionAbsolute { event } => {
            let at = (event.x_transformed(1), event.y_transformed(1));
            let motion = Input::MotionAbsolute { at };
            (DeviceType::Pointer, event.time(), motion)
        }
        WindowInput::PointerButton { event } => {
            let button = Input::Button {
                code: event.button_code(),
                pressed: event.state() == ButtonState::Pressed,
            };
            (DeviceType::Pointer, event.time(), button)
        }
        WindowInput::PointerAxis { event } => {
            let along = |axis| {
                let v120 = event.amount_v120(axis);
                let distance = event.amount(axis).or(v120.map(|v| v / 120.0 * 15.0))?;
                Some(ScrollBy { distance, v120 })
            };
            let scroll = Input::Scroll(Scroll {
                source: if event.source() == AxisSource::Wheel {
                    ScrollSource::Wheel
                } else {
                    ScrollSource::Continuous
                },
                horizontal: along(Axis::Horizontal),
                vertical: along(Axis::Vertical),
            });
            (DeviceType::Pointer, event.time(), scroll)
        }
        _ => return None,
    };
    Some((ty, Duration::from_micros(us), input))
}

struct OffscreenHooks {
    offscreen: Box<AnyScene>,
    last_frame: Instant,
    /// Whether a spring ran at the end of the last frame ([`crate::spring_clock`]).
    springs_ran: bool,
    force_render: bool,
}

impl OffscreenHooks {
    fn has_pending_work(&self, state: &PoiseState) -> bool {
        self.force_render
            || state.scene.damage.is_dirty()
            || state.held_motion_waits()
            || state.motion_runs()
            || state.pending_screenshot_path.is_some()
            || state.captures.waiting_count() > 0
            || state.has_pending_frame_callbacks()
            || state.is_session_locked()
    }
}

impl BackendLoopHooks for OffscreenHooks {
    fn on_quiet(&mut self) {
        self.offscreen.release_uploads();
    }

    fn answer_engine_commands(&mut self, state: &mut PoiseState) {
        state.answer_engine_commands(Some(&mut self.offscreen), None);
    }

    fn on_start(&mut self, state: &mut PoiseState) {
        self.force_render = true;
        self.post_dispatch(state);
    }

    fn post_dispatch(&mut self, state: &mut PoiseState) {
        state.process_virtual_output_requests();
        self.offscreen.flush_uploads(state);

        if !self.has_pending_work(state) {
            return;
        }
        let elapsed = self.last_frame.elapsed();
        if !self.force_render && elapsed < FRAME_INTERVAL_60HZ {
            // Between two frames too, as DRM does: a question that came just after a frame would
            // wait for a whole one.
            if state.captures.waiting_count() > 0 {
                service_captures(state, &mut *self.offscreen);
            }
            return;
        }
        self.force_render = false;
        let dt = spring_step(elapsed, self.springs_ran, FRAME_INTERVAL_60HZ);
        self.last_frame = Instant::now();

        state.sync_scene(dt);
        self.springs_ran = state.motion_runs();
        state.rebase_pointer();
        self.offscreen.ensure_wallpaper(state, true);
        service_captures(state, &mut *self.offscreen);

        let out_rect = state.output_rect();
        let damage = state.scene.damage.take_clipped(out_rect);
        let screenshot_path = state.pending_screenshot_path.take();
        if !damage.is_empty() || screenshot_path.is_some() || state.is_session_locked() {
            let frame_start = Instant::now();
            let graph = RenderGraph::compile(&state.scene, out_rect, damage);
            match self.offscreen.draw(state, &graph) {
                Ok((stats, img)) => {
                    let frame_us =
                        frame_start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
                    state.note_shown_frame(frame_start);
                    state.record_frame(frame_us, stats.direct_scanout);
                    state.scene.damage.add_rects(stats.copies_wait_at);
                    state.confirm_session_lock(true);
                    if let Some(path) = screenshot_path {
                        save_screenshot(&img, &path);
                    }
                }
                Err(err) => {
                    warn!("offscreen render failed: {err}");
                    state.confirm_session_lock(false);
                }
            }
        }
        state.send_frame_callbacks();
        state.send_presentation_feedback();
    }

    fn next_wakeup(&self, state: &PoiseState) -> Option<Duration> {
        if self.has_pending_work(state) {
            Some(FRAME_INTERVAL_60HZ.saturating_sub(self.last_frame.elapsed()))
        } else {
            None
        }
    }
}

/// Run Poise with a real offscreen EGL/GLES3 shader pipeline (no host window needed) so real
/// Wayland apps (`posture`, `alacritty`, `ghostty`) render through our full `F16` Liquid Glass
/// shaders and can be captured cleanly via `poise_screenshot <path.png>` or `poise_capture_png <path.png>`.
pub fn run_offscreen_gles(cfg: NestedConfig) -> Result<(), Box<dyn std::error::Error>> {
    let (offscreen, report) = start_offscreen(cfg.renderer, VulkanDevicePreference::Auto, || {
        GlesRenderer::new_auto_sized(cfg.width, cfg.height)
    })?;
    let shell = cfg.shell.make(&crate::runtime::shell_args(
        &cfg.ipc_socket,
        cfg.ai_socket.as_deref(),
    ));
    let mut runtime = SharedRuntime::new(
        WaylandSocketSpec::host_or(
            cfg.host.as_ref(),
            shell.engine_config(),
            &Pretend::default(),
            || wayland_spec_from_opt(&cfg.wayland_socket),
        )?,
        &cfg.ipc_socket,
    )?;

    let mut state = PoiseState::new(
        runtime.display.handle(),
        runtime.loop_handle.clone(),
        shell,
        runtime.wayland_label.clone(),
        "OFFSCREEN-1",
        cfg.width,
        cfg.height,
    );
    state.init_dmabuf_from(&*offscreen, None);
    state.renderer = Some(report);
    if runtime.restore_outputs(&mut state) {
        state.process_virtual_output_requests();
    }
    runtime.start_session(&mut state);

    info!(
        wayland_display = %runtime.wayland_label,
        swaysock = %cfg.ipc_socket.display(),
        width = cfg.width,
        height = cfg.height,
        "poise offscreen GLES3 compositor ready"
    );
    println!(
        "POISE_READY WAYLAND_DISPLAY={} SWAYSOCK={}",
        runtime.wayland_label,
        cfg.ipc_socket.display()
    );

    if cfg.run_config_exec {
        state.run_startup_commands();
    }
    if let Some(cmd) = cfg
        .exec_on_start
        .as_ref()
        .filter(|_| state.is_first_start())
    {
        state.spawn_command(cmd);
    }

    let mut hooks = OffscreenHooks {
        offscreen,
        last_frame: Instant::now() - FRAME_INTERVAL_60HZ,
        springs_ran: false,
        force_render: true,
    };
    runtime.run(&mut state, &mut hooks)
}
