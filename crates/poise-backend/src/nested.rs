//! Poise in a window of another desktop (`--nested`), and drawing for nobody to see (`--offscreen`).

use std::collections::HashSet;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use poise_buffer::Fourcc;
use poise_math::Point;
use poise_render::gles::{
    GlDevice, GlTarget, GlesRenderBackend, ImportedTexture, OffscreenGlesRenderer, PixelRect,
};
use poise_render::{
    CursorPlanePlan, DrawOp, PassKind, RenderGraph, RendererPreference, RgbaFrame,
    VulkanDevicePreference,
};
use smithay::backend::input::{
    AbsolutePositionEvent, Axis, AxisSource, Event as InputBackendEvent,
    InputEvent as SmithayInput, KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent,
};
use smithay::backend::renderer::utils::Buffer as RendererBuffer;
use smithay::backend::winit::{self, WinitEvent, WinitGraphicsBackend};
use smithay::reexports::wayland_server::protocol::wl_shm;
use smithay::reexports::winit::dpi::LogicalSize;
use smithay::reexports::winit::window::Window as WinitWindow;
use smithay::utils::{Physical, Rectangle};
use smithay::wayland::shm::with_buffer_contents;
use tracing::{debug, info, warn};

use crate::host::Pretend;
use crate::protocols::screencopy::{CaptureTextures, service_captures};
use crate::renderer::{GlesScene, Offscreen};
use crate::runtime::{BackendLoopHooks, SharedRuntime, WaylandSocketSpec};
use crate::spring_clock::spring_step;
use crate::state::{PendingShmUpload, PoiseState, decode_shm_buffer_rgba};
use crate::vulkan_window::VulkanWindow;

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

/// Upload newly committed `wp_single_pixel_buffer_v1` and `wl_shm` buffers into textures.
///
/// Honors `wl_surface.damage_buffer` when reusing an existing
/// surface texture, and uploads straight from the SHM pool without a 33 MB commit-time copy.
pub(crate) fn flush_pending_shm_uploads_gles(device: &mut GlDevice, state: &mut PoiseState) {
    if state.pending_shm_uploads.is_empty() {
        return;
    }
    let uploads = std::mem::take(&mut state.pending_shm_uploads);
    for up in uploads {
        match up {
            PendingShmUpload::SinglePixel {
                buffer_id,
                opaque,
                rgba,
                ..
            } => match device.upload(&rgba, Fourcc::Abgr8888, (1, 1)) {
                Ok(tex) => {
                    state
                        .gles_textures
                        .insert(buffer_id, ImportedTexture::from_2d(tex, opaque));
                }
                Err(err) => warn!("single-pixel texture upload failed: {err}"),
            },
            PendingShmUpload::Shm {
                buffer_id,
                reuse_existing,
                width,
                height,
                opaque,
                buffer,
                damage_rects,
                ..
            } => {
                upload_shm_buffer_to_gles(
                    device,
                    state,
                    buffer_id,
                    reuse_existing,
                    width,
                    height,
                    opaque,
                    &buffer,
                    &damage_rects,
                );
            }
        }
    }
    device.trim_uploads();
    state.prune_unused_textures();
}

#[allow(clippy::too_many_arguments)]
fn upload_shm_buffer_to_gles(
    device: &mut GlDevice,
    state: &mut PoiseState,
    buffer_id: u64,
    reuse_existing: bool,
    width: u32,
    height: u32,
    opaque: bool,
    buffer: &RendererBuffer,
    damage_rects: &[Rectangle<i32, smithay::utils::Buffer>],
) {
    let mut uploaded = false;
    let _ = with_buffer_contents(buffer, |ptr, len, spec| {
        if spec.width <= 0 || spec.height <= 0 || spec.stride <= 0 {
            return;
        }
        let w = spec.width as u32;
        let h = spec.height as u32;
        let stride = spec.stride as usize;
        let offset = spec.offset.max(0) as usize;
        let tight_row = (w as usize).saturating_mul(4);
        let needed = offset.saturating_add(stride.saturating_mul(h as usize));
        if len < needed || stride < tight_row || w != width || h != height {
            return;
        }
        let fourcc = match spec.format {
            wl_shm::Format::Argb8888 => Fourcc::Argb8888,
            wl_shm::Format::Xrgb8888 => Fourcc::Xrgb8888,
            wl_shm::Format::Abgr8888 => Fourcc::Abgr8888,
            wl_shm::Format::Xbgr8888 => Fourcc::Xbgr8888,
            _ => return,
        };
        // SAFETY: `with_buffer_contents` guarantees `ptr` is valid for `len` bytes.
        let slice = unsafe { std::slice::from_raw_parts(ptr.add(offset), stride * (h as usize)) };

        // Fast path: tightly packed rows allow direct zero-copy GLES upload / partial update.
        if stride == tight_row {
            if reuse_existing
                && !damage_rects.is_empty()
                && let Some(existing) = state.gles_textures.get(&buffer_id)
            {
                match device.update(&existing.texture, slice, &pixel_rects(damage_rects)) {
                    Ok(()) => {
                        uploaded = true;
                        return;
                    }
                    Err(err) => debug!("a new texture, as the old one takes no pixels: {err}"),
                }
            }
            if let Ok(tex) = device.upload_for_app(slice, fourcc, (w, h)) {
                state
                    .gles_textures
                    .insert(buffer_id, ImportedTexture::from_2d(tex, opaque));
                uploaded = true;
            }
        }
    });

    // Fallback for padded strides or drivers lacking `GL_BGRA_EXT`: pack to RGBA8 once.
    if !uploaded && let Some(frame) = decode_shm_buffer_rgba(buffer) {
        let size = (frame.width, frame.height);
        match device.upload_for_app(&frame.data, Fourcc::Abgr8888, size) {
            Ok(tex) => {
                state
                    .gles_textures
                    .insert(buffer_id, ImportedTexture::from_2d(tex, opaque));
            }
            Err(err) => warn!("shm fallback texture upload failed: {err}"),
        }
    }
}

/// Damage in the terms of a renderer. What lies outside of the picture is cut off there, so a corner
/// below zero needs only its own size to follow.
fn pixel_rects(damage: &[Rectangle<i32, smithay::utils::Buffer>]) -> Vec<PixelRect> {
    let from_zero = |at: i32, len: i32| (at.max(0) as u32, (len + at.min(0)).max(0) as u32);
    (damage.iter())
        .map(|r| {
            let ((x, w), (y, h)) = (from_zero(r.loc.x, r.size.w), from_zero(r.loc.y, r.size.h));
            (x, y, w, h)
        })
        .collect()
}

/// Lazily import ONLY the client DMA-BUFs referenced by `graph`.
///
/// Fullscreen surfaces that qualify for zero-copy KMS Direct Scanout never reach this function,
/// avoiding redundant EGLImage imports on every frame.
pub(crate) fn ensure_graph_dmabufs_imported(
    device: &mut GlDevice,
    state: &mut PoiseState,
    graph: &RenderGraph,
) {
    let mut needed = Vec::new();
    collect_graph_buffer_ids(graph, &mut needed);
    if needed.is_empty() {
        return;
    }
    let mut imported_any = false;
    let drawn = needed.clone();
    for buffer_id in needed {
        if state.gles_textures.contains_key(&buffer_id) {
            continue;
        }
        let Some((dmabuf, coding, opaque)) = state
            .committed_buffers
            .get(&buffer_id)
            .and_then(|rec| rec.dmabuf.clone().map(|d| (d, rec.coding, rec.opaque)))
        else {
            continue;
        };
        match device.import(&dmabuf, coding, opaque) {
            Ok(texture) => {
                state.gles_textures.insert(buffer_id, texture);
                imported_any = true;
                if state.imported_dmabufs.insert(dmabuf.weak()) {
                    state.dmabuf_imports += 1;
                    state.imported_dmabufs.retain(|d| !d.is_gone());
                }
            }
            Err(err) => {
                warn!(buffer_id, "lazy zero-copy dmabuf import failed: {err}");
            }
        }
    }
    if imported_any {
        state.pending_dmabuf_imports.clear();
    }
    for buffer_id in state.only_fading(&drawn) {
        let of = state.gles_textures.get(&buffer_id);
        let dmabuf = (state.committed_buffers.get(&buffer_id)).and_then(|r| r.dmabuf.as_ref());
        let (Some(of), Some(dmabuf)) = (of, dmabuf) else {
            continue;
        };
        match device.copy_of(of, dmabuf.format().code) {
            Ok(Some(copy)) => {
                state.gles_textures.insert(buffer_id, copy);
                state.copied_buffers.push(buffer_id);
            }
            // The client gets it back when the fade is over.
            Ok(None) => {}
            Err(err) => warn!(buffer_id, "{err}"),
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
    backend: WinitGraphicsBackend<GlDevice>,
    gles_backend: GlesRenderBackend,
    /// Draws the frames when Vulkan was asked for and works; `gles_backend` then has nothing to do.
    vulkan: Option<VulkanWindow>,
    last_frame: Instant,
    /// Whether a spring ran at the end of the last frame ([`crate::spring_clock`]).
    springs_ran: bool,
    force_render: bool,
}

impl NestedHooks {
    fn has_pending_work(&self, state: &PoiseState) -> bool {
        self.force_render
            || state.scene.damage.is_dirty()
            || state.held_motion_waits()
            || state.motion_runs()
            || state.pending_screenshot_path.is_some()
            || state.screencopy.pending_count() > 0
            || state.has_pending_frame_callbacks()
            || state.is_session_locked()
    }
}

impl BackendLoopHooks for NestedHooks {
    fn on_quiet(&mut self) {
        if let Some(vulkan) = &mut self.vulkan {
            vulkan.scene.release_uploads();
        }
        self.backend.renderer().release_uploads();
    }

    fn on_start(&mut self, state: &mut PoiseState) {
        self.force_render = true;
        self.post_dispatch(state);
    }

    fn post_dispatch(&mut self, state: &mut PoiseState) {
        state.process_virtual_output_requests();
        match &mut self.vulkan {
            Some(vulkan) => vulkan.scene.flush_uploads(state),
            None => flush_pending_shm_uploads_gles(self.backend.renderer(), state),
        }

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
        if let Some(vulkan) = &mut self.vulkan {
            vulkan.scene.ensure_wallpaper(state, true);
            service_captures(state, &mut vulkan.scene);
        } else {
            self.gles_backend.ensure_wallpaper(
                self.backend.renderer(),
                state.wallpaper.as_ref(),
                state.wallpaper_output_sizes(),
            );
            let mut scene = GlesScene {
                device: self.backend.renderer(),
                backend: &mut self.gles_backend,
                textures: CaptureTextures::State,
            };
            service_captures(state, &mut scene);
        }

        let frame_start = Instant::now();
        let out_rect = state.output_rect();
        let damage = state.scene.damage.take_clipped(out_rect);
        let graph = RenderGraph::compile(&state.scene, out_rect, damage);
        if let Some(vulkan) = &mut self.vulkan {
            let drawn = vulkan.draw(&mut self.backend, state, &graph);
            if let Err(err) = &drawn {
                warn!("frame render failed: {err}");
            }
            if let Some(path) = state.pending_screenshot_path.take() {
                match vulkan.scene.picture(&graph) {
                    Ok((_, picture)) => save_screenshot(&picture, &path),
                    Err(err) => warn!("screenshot failed: {err}"),
                }
            }
            let full = Rectangle::from_size(self.backend.window_size());
            // A failed frame is not shown: the window keeps the last one.
            let shown = drawn.is_ok() && self.backend.submit(Some(&[full])).is_ok();
            let frame_us = frame_start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
            state.note_shown_frame(frame_start);
            state.record_frame(frame_us, false);
            state.confirm_session_lock(shown);
            state.send_frame_callbacks();
            state.send_presentation_feedback();
            return;
        }
        ensure_graph_dmabufs_imported(self.backend.renderer(), state, &graph);
        let sampled_buffers = collect_graph_buffers(&graph, state);
        let screenshot_path = state.pending_screenshot_path.take();
        let wallpaper = state.wallpaper.clone();

        let mut rendered = true;
        let bound_ok = if let Ok((device, framebuffer)) = self.backend.bind() {
            let mut framebuffer = GlTarget::from(framebuffer);
            self.gles_backend.ensure_wallpaper(
                device,
                wallpaper.as_ref(),
                state.wallpaper_output_sizes(),
            );
            if let Some(path) = screenshot_path {
                match self.gles_backend.render_into_frame_with_readback(
                    device,
                    &mut framebuffer,
                    &graph,
                    &state.gles_textures,
                ) {
                    Ok((_, pixels)) => {
                        let w = out_rect.w.round().max(1.0) as u32;
                        let h = out_rect.h.round().max(1.0) as u32;
                        match poise_render::RgbaFrame::from_rgba(w, h, pixels)
                            .and_then(|f| f.save_png(&path))
                        {
                            Ok(()) => {
                                info!(path = %path.display(), "saved nested GLES3 screenshot");
                            }
                            Err(err) => {
                                warn!("failed to write screenshot {}: {err}", path.display());
                            }
                        }
                    }
                    Err(err) => {
                        rendered = false;
                        warn!("frame render+readback failed: {err}");
                    }
                }
            } else {
                match self.gles_backend.render_into_frame(
                    device,
                    &mut framebuffer,
                    &graph,
                    &state.gles_textures,
                ) {
                    Ok(stats) => state.scene.damage.add_rects(stats.copies_wait_at),
                    Err(err) => {
                        rendered = false;
                        warn!("frame render failed: {err}");
                    }
                }
            }
            true
        } else {
            false
        };

        if bound_ok {
            let full: Rectangle<i32, Physical> = Rectangle::from_size(
                (
                    out_rect.w.round().max(1.0) as i32,
                    out_rect.h.round().max(1.0) as i32,
                )
                    .into(),
            );
            let submitted = self.backend.submit(Some(&[full])).is_ok();
            let frame_us = frame_start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
            state.note_shown_frame(frame_start);
            state.record_frame(frame_us, false);
            state.confirm_session_lock(rendered && submitted);
            state.send_frame_callbacks();
            state.send_presentation_feedback();
        } else {
            state.confirm_session_lock(false);
        }
        drop(sampled_buffers);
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
    let (mut backend, winit_evt_loop) = winit::init_from_attributes::<GlDevice>(
        WinitWindow::default_attributes()
            .with_inner_size(LogicalSize::new(1280.0, 800.0))
            .with_title("Poise"),
    )?;
    let (vulkan, report) = VulkanWindow::start(cfg.renderer, backend.renderer());
    let initial_size = backend.window_size();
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
        Some(vulkan) => state.init_dmabuf_from_vulkan(&vulkan.scene, Some(backend.renderer())),
        None => state.init_dmabuf_from_gles(backend.renderer()),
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
            WinitEvent::Input(input) => match input {
                SmithayInput::Keyboard { event } => {
                    state.forward_key(event.key_code(), event.state(), event.time_msec());
                }
                SmithayInput::PointerMotionAbsolute { event } => {
                    let out = state.output_rect();
                    let x = event.x_transformed(out.w as i32) as f32;
                    let y = event.y_transformed(out.h as i32) as f32;
                    state.forward_pointer_motion(Point::new(x, y), event.time_msec());
                }
                SmithayInput::PointerButton { event } => {
                    state.physical_button(
                        event.button_code(),
                        event.state() == smithay::backend::input::ButtonState::Pressed,
                        event.time_msec(),
                    );
                }
                SmithayInput::PointerAxis { event } => {
                    let source = event.source();
                    let h = event
                        .amount(Axis::Horizontal)
                        .or_else(|| {
                            event
                                .amount_v120(Axis::Horizontal)
                                .map(|v| v / 120.0 * 15.0)
                        })
                        .unwrap_or(0.0);
                    let v = event
                        .amount(Axis::Vertical)
                        .or_else(|| event.amount_v120(Axis::Vertical).map(|v| v / 120.0 * 15.0))
                        .unwrap_or(0.0);
                    let device = if source == AxisSource::Finger {
                        "touchpad"
                    } else {
                        "pointer"
                    };
                    let scale = state.virtual_scroll_factor(device);
                    state.forward_pointer_axis_simple(
                        h * scale,
                        v * scale,
                        source,
                        event.time_msec(),
                    );
                }
                _ => {}
            },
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
        backend,
        gles_backend: GlesRenderBackend::new(),
        vulkan,
        last_frame: Instant::now() - FRAME_INTERVAL_60HZ,
        springs_ran: false,
        force_render: true,
    };
    runtime.run(&mut state, &mut hooks)
}

struct OffscreenHooks {
    offscreen: Offscreen,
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
            || state.screencopy.pending_count() > 0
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
            if state.screencopy.pending_count() > 0 {
                self.offscreen.service_captures(state);
            }
            return;
        }
        self.force_render = false;
        let dt = spring_step(elapsed, self.springs_ran, FRAME_INTERVAL_60HZ);
        self.last_frame = Instant::now();

        state.sync_scene(dt);
        self.springs_ran = state.motion_runs();
        state.rebase_pointer();
        self.offscreen.ensure_wallpaper(state);
        self.offscreen.service_captures(state);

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
    let (offscreen, report) = Offscreen::start(cfg.renderer, VulkanDevicePreference::Auto, || {
        OffscreenGlesRenderer::new_auto_sized(cfg.width, cfg.height)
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
    match &offscreen {
        Offscreen::Gles(gles) => state.init_dmabuf_from_gles(&gles.device),
        Offscreen::Vulkan(scene) => state.init_dmabuf_from_vulkan(scene, None),
    }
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
