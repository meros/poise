use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use calloop::EventLoop;
use calloop::generic::Generic;
use calloop::{Interest, Mode, PostAction};
use poise_config::PoiseConfig;
use poise_math::Point;
use poise_render::gles::{GlesRenderBackend, ImportedTexture, OffscreenGlesRenderer};
use poise_render::{
    Plane4Renderer, RenderGraph, RendererPreference, VulkanDevicePreference, VulkanRenderBackend,
};
use smithay::backend::allocator::{Buffer as AllocatorBuffer, Fourcc};
use smithay::backend::input::{
    AbsolutePositionEvent, Axis, AxisSource, Event as InputBackendEvent,
    InputEvent as SmithayInput, KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent,
};
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::{ImportDma, ImportMem};
use smithay::backend::winit::{self, WinitEvent};
use smithay::reexports::wayland_server::{Display, ListeningSocket};
use smithay::utils::{Physical, Rectangle, Size};
use tracing::{error, info, warn};

use crate::ai_ipc::{AiIpcServer, default_ai_socket_for_ipc, poll_ai_ipc};
use crate::headless::{poll_ipc_with_state, poll_ipc_with_state_and_gles};
use crate::ipc::IpcServer;
use crate::protocols::screencopy::{CaptureTextures, service_captures};
use crate::state::{PoiseClientState, PoiseState};

/// Configuration for running Poise inside a nested Wayland/X11 window (or offscreen EGL target)
/// via Smithay + GLES3.
#[derive(Debug, Clone)]
pub struct NestedConfig {
    pub width: u32,
    pub height: u32,
    pub wayland_socket: Option<String>,
    pub ipc_socket: PathBuf,
    pub ai_socket: Option<PathBuf>,
    pub config: PoiseConfig,
    pub config_path: Option<PathBuf>,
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
            ipc_socket: PathBuf::from(runtime)
                .join(format!("sway-ipc.{uid}.{}.sock", std::process::id())),
            ai_socket: None,
            config: PoiseConfig::default(),
            config_path: None,
            exec_on_start: None,
            run_config_exec: false,
            renderer: RendererPreference::Auto,
        }
    }
}

/// Upload newly committed SHM, single-pixel, and zero-copy DMA-BUF buffers into `GlesRenderer`.
pub(crate) fn flush_pending_buffer_uploads(renderer: &mut GlesRenderer, state: &mut PoiseState) {
    if !state.pending_shm_uploads.is_empty() {
        let uploads = std::mem::take(&mut state.pending_shm_uploads);
        for up in uploads {
            match renderer.import_memory(
                &up.rgba_bytes,
                Fourcc::Abgr8888,
                Size::from((up.width as i32, up.height as i32)),
                false,
            ) {
                Ok(tex) => {
                    state
                        .gles_textures
                        .insert(up.buffer_id, ImportedTexture::from_2d(tex, up.opaque));
                }
                Err(err) => warn!("shm texture upload failed: {err}"),
            }
        }
        state.prune_unused_textures();
    }

    if !state.pending_dmabuf_imports.is_empty() {
        let imports = std::mem::take(&mut state.pending_dmabuf_imports);
        for imp in imports {
            let is_external = !renderer
                .egl_context()
                .dmabuf_render_formats()
                .contains(&imp.dmabuf.format());
            let opaque = state
                .committed_buffers
                .get(&imp.buffer_id)
                .is_some_and(|r| r.opaque);
            match renderer.import_dmabuf(&imp.dmabuf, None) {
                Ok(tex) => {
                    state.gles_textures.insert(
                        imp.buffer_id,
                        ImportedTexture::from_dmabuf(tex, is_external, opaque),
                    );
                }
                Err(err) => {
                    warn!("zero-copy dmabuf import failed: {err}");
                }
            }
        }
        state.prune_unused_textures();
    }
}

pub fn run_nested(cfg: NestedConfig) -> Result<(), Box<dyn std::error::Error>> {
    if cfg.renderer != RendererPreference::Gles {
        match VulkanRenderBackend::probe_capabilities(VulkanDevicePreference::Auto) {
            Some(caps) => info!(
                requested = cfg.renderer.as_str(),
                vk_device = %caps.device_name,
                vk_api = %caps.api_version_string(),
                "Vulkan 1.3 available; nested winit host presenting via GLES3 window surface"
            ),
            None => warn!(
                requested = cfg.renderer.as_str(),
                "Vulkan 1.3 unavailable; using GLES3 renderer"
            ),
        }
    }
    let (mut backend, mut winit_evt_loop) = winit::init::<GlesRenderer>()?;
    let initial_size = backend.window_size();
    let width = initial_size.w.max(1) as u32;
    let height = initial_size.h.max(1) as u32;

    let mut display: Display<PoiseState> = Display::new()?;
    let dh = display.handle();

    let listening_socket = match &cfg.wayland_socket {
        Some(name) => ListeningSocket::bind(name)?,
        None => ListeningSocket::bind_auto("wayland-poise", 0..32)?,
    };
    let wayland_name = listening_socket
        .socket_name()
        .and_then(|s| s.to_str().map(ToOwned::to_owned))
        .unwrap_or_else(|| "wayland-poise-0".to_string());

    let mut ipc_server = IpcServer::bind(&cfg.ipc_socket)?;
    let ai_socket_path = cfg
        .ai_socket
        .clone()
        .unwrap_or_else(|| default_ai_socket_for_ipc(&cfg.ipc_socket));
    let mut ai_server = AiIpcServer::bind(&ai_socket_path)?;
    let mut event_loop: EventLoop<PoiseState> = EventLoop::try_new()?;
    let handle = event_loop.handle();

    let mut state = PoiseState::new(
        dh.clone(),
        handle.clone(),
        cfg.config.clone(),
        cfg.config_path.clone(),
        wayland_name.clone(),
        cfg.ipc_socket.clone(),
        "winit-0",
        width,
        height,
        cfg.config.appearance.animate_layout,
    );
    state.ai_socket_path = ai_socket_path.clone();
    state.init_dmabuf_from_renderer(backend.renderer());
    // The host window decides the mode; only position/scale can change.
    if let Some(id) = state.primary_output_id {
        let caps = crate::outputs::HeadCaps {
            custom_modes: false,
            mode_changes: false,
            transforms: crate::outputs::HeadCaps::NORMAL_ONLY,
            adaptive_sync: false,
            gamma_size: 0,
        };
        state.register_virtual_head(id, caps);
    }
    state.start_xwayland(&handle);

    info!(
        wayland_display = %wayland_name,
        swaysock = %cfg.ipc_socket.display(),
        poise_ai_sock = %ai_socket_path.display(),
        width,
        height,
        "poise nested compositor ready"
    );
    println!(
        "POISE_READY WAYLAND_DISPLAY={wayland_name} SWAYSOCK={} POISE_AI_SOCK={}",
        cfg.ipc_socket.display(),
        ai_socket_path.display()
    );

    if cfg.run_config_exec {
        state.run_startup_commands();
    }
    if let Some(cmd) = &cfg.exec_on_start {
        state.spawn_command(cmd);
    }

    handle.insert_source(
        Generic::new(listening_socket, Interest::READ, Mode::Level),
        |_, socket, state| {
            while let Ok(Some(stream)) = socket.accept() {
                if let Err(err) = state
                    .display_handle
                    .insert_client(stream, Arc::new(PoiseClientState::default()))
                {
                    error!("failed to insert Wayland client: {err}");
                }
            }
            Ok(PostAction::Continue)
        },
    )?;

    let mut gles_backend = GlesRenderBackend::new();
    let mut last_frame = Instant::now();

    while state.running && !crate::safety::shutdown_requested() {
        let _ = winit_evt_loop.dispatch_new_events(|event| match event {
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
                    state.forward_pointer_button(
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
                    let scale = if source == AxisSource::Finger {
                        state.config.input.touchpad.scroll_factor
                    } else {
                        1.0
                    };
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
        });

        event_loop.dispatch(Some(Duration::from_millis(4)), &mut state)?;
        let _ = display.dispatch_clients(&mut state);
        state.color_management_state.flush_pending_infos();
        state.tick_key_repeat();
        poll_ipc_with_state(&mut ipc_server, &mut state);
        poll_ai_ipc(&mut ai_server, &mut state);
        state.process_virtual_output_requests();

        if !state.queued_ipc_events.is_empty() {
            let queued = std::mem::take(&mut state.queued_ipc_events);
            ipc_server.broadcast(&queued, &state.wm);
        }

        flush_pending_buffer_uploads(backend.renderer(), &mut state);

        let dt = last_frame.elapsed().as_secs_f32();
        if dt >= 1.0 / 60.0 {
            last_frame = Instant::now();
            state.sync_scene(dt);
            let wallpaper = state.wallpaper.clone();
            gles_backend.ensure_wallpaper(backend.renderer(), wallpaper.as_ref());
            service_captures(
                &mut state,
                backend.renderer(),
                &mut gles_backend,
                CaptureTextures::State,
            );

            let frame_start = Instant::now();
            let out_rect = state.output_rect();
            let damage = state.scene.damage.take_clipped(out_rect);
            let graph = RenderGraph::compile(&state.scene, out_rect, damage);
            let screenshot_path = state.pending_screenshot_path.take();
            let wallpaper = state.wallpaper.clone();

            let bound_ok = if let Ok((renderer, mut framebuffer)) = backend.bind() {
                gles_backend.ensure_wallpaper(renderer, wallpaper.as_ref());
                if let Some(path) = screenshot_path {
                    match gles_backend.render_into_frame_with_readback(
                        renderer,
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
                        Err(err) => warn!("frame render+readback failed: {err}"),
                    }
                } else if let Err(err) = gles_backend.render_into_frame(
                    renderer,
                    &mut framebuffer,
                    &graph,
                    &state.gles_textures,
                ) {
                    warn!("frame render failed: {err}");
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
                let _ = backend.submit(Some(&[full]));
                let frame_us = frame_start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
                state.telemetry.record_frame(frame_us, false);
                state.confirm_session_lock_presented();
                state.send_frame_callbacks();
                state.send_presentation_feedback();
            }
        }

        let _ = display.flush_clients();
    }

    Ok(())
}

/// Run Poise with a real offscreen EGL/GLES3 shader pipeline (no host window needed) so real
/// Wayland apps (`swaypplet`, `alacritty`, `ghostty`) render through our full `F16` Liquid Glass
/// shaders and can be captured cleanly via `poise_screenshot <path.png>` or `poise_capture_png <path.png>`.
pub fn run_offscreen_gles(cfg: NestedConfig) -> Result<(), Box<dyn std::error::Error>> {
    if cfg.renderer == RendererPreference::Vulkan {
        let (_probe, report) = Plane4Renderer::new(RendererPreference::Vulkan, false)?;
        info!(
            requested = report.requested.as_str(),
            active = ?report.active,
            device = %report.device_name,
            hdr10 = report.supports_hdr10,
            fallback = ?report.fallback_reason,
            "probed Plane 4 offscreen renderer"
        );
    }
    let mut offscreen = OffscreenGlesRenderer::new_auto_sized(cfg.width, cfg.height)?;

    let mut display: Display<PoiseState> = Display::new()?;
    let dh = display.handle();

    let listening_socket = match &cfg.wayland_socket {
        Some(name) => ListeningSocket::bind(name)?,
        None => ListeningSocket::bind_auto("wayland-poise", 0..32)?,
    };
    let wayland_name = listening_socket
        .socket_name()
        .and_then(|s| s.to_str().map(ToOwned::to_owned))
        .unwrap_or_else(|| "wayland-poise-0".to_string());

    let mut ipc_server = IpcServer::bind(&cfg.ipc_socket)?;
    let ai_socket_path = cfg
        .ai_socket
        .clone()
        .unwrap_or_else(|| default_ai_socket_for_ipc(&cfg.ipc_socket));
    let mut ai_server = AiIpcServer::bind(&ai_socket_path)?;
    let mut event_loop: EventLoop<PoiseState> = EventLoop::try_new()?;
    let handle = event_loop.handle();

    let mut state = PoiseState::new(
        dh.clone(),
        handle.clone(),
        cfg.config.clone(),
        cfg.config_path.clone(),
        wayland_name.clone(),
        cfg.ipc_socket.clone(),
        "OFFSCREEN-1",
        cfg.width,
        cfg.height,
        cfg.config.appearance.animate_layout,
    );
    state.ai_socket_path = ai_socket_path.clone();
    state.init_dmabuf_from_renderer(&offscreen.renderer);
    state.start_xwayland(&handle);

    info!(
        wayland_display = %wayland_name,
        swaysock = %cfg.ipc_socket.display(),
        poise_ai_sock = %ai_socket_path.display(),
        width = cfg.width,
        height = cfg.height,
        "poise offscreen GLES3 compositor ready"
    );
    println!(
        "POISE_READY WAYLAND_DISPLAY={wayland_name} SWAYSOCK={} POISE_AI_SOCK={}",
        cfg.ipc_socket.display(),
        ai_socket_path.display()
    );

    if cfg.run_config_exec {
        state.run_startup_commands();
    }
    if let Some(cmd) = &cfg.exec_on_start {
        state.spawn_command(cmd);
    }

    handle.insert_source(
        Generic::new(listening_socket, Interest::READ, Mode::Level),
        |_, socket, state| {
            while let Ok(Some(stream)) = socket.accept() {
                if let Err(err) = state
                    .display_handle
                    .insert_client(stream, Arc::new(PoiseClientState::default()))
                {
                    error!("failed to insert Wayland client: {err}");
                }
            }
            Ok(PostAction::Continue)
        },
    )?;

    let mut last_frame = Instant::now();

    while state.running && !crate::safety::shutdown_requested() {
        event_loop.dispatch(Some(Duration::from_millis(4)), &mut state)?;
        let _ = display.dispatch_clients(&mut state);
        state.color_management_state.flush_pending_infos();
        state.tick_key_repeat();
        poll_ipc_with_state_and_gles(&mut ipc_server, &mut state, Some(&mut offscreen));
        poll_ai_ipc(&mut ai_server, &mut state);
        state.process_virtual_output_requests();

        if !state.queued_ipc_events.is_empty() {
            let queued = std::mem::take(&mut state.queued_ipc_events);
            ipc_server.broadcast(&queued, &state.wm);
        }

        flush_pending_buffer_uploads(&mut offscreen.renderer, &mut state);

        let dt = last_frame.elapsed().as_secs_f32();
        if dt >= 1.0 / 60.0 {
            last_frame = Instant::now();
            state.sync_scene(dt);
            let wallpaper = state.wallpaper.clone();
            offscreen
                .backend
                .ensure_wallpaper(&mut offscreen.renderer, wallpaper.as_ref());
            service_captures(
                &mut state,
                &mut offscreen.renderer,
                &mut offscreen.backend,
                CaptureTextures::State,
            );

            let out_rect = state.output_rect();
            let damage = state.scene.damage.take_clipped(out_rect);
            let screenshot_path = state.pending_screenshot_path.take();
            if !damage.is_empty() || screenshot_path.is_some() || state.is_session_locked() {
                let frame_start = Instant::now();
                let wallpaper = state.wallpaper.clone();
                offscreen
                    .backend
                    .ensure_wallpaper(&mut offscreen.renderer, wallpaper.as_ref());
                let graph = RenderGraph::compile(&state.scene, out_rect, damage);
                match offscreen.render_rgba(&graph, &state.gles_textures) {
                    Ok((stats, img)) => {
                        let frame_us =
                            frame_start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
                        state.telemetry.record_frame(frame_us, stats.direct_scanout);
                        state.confirm_session_lock_presented();
                        if let Some(path) = screenshot_path {
                            if let Err(err) = img.save_png(&path) {
                                warn!("failed to save screenshot to {}: {err}", path.display());
                            } else {
                                info!(path = %path.display(), "saved offscreen GLES3 screenshot");
                            }
                        }
                    }
                    Err(err) => warn!("offscreen GLES3 render failed: {err}"),
                }
            }
            state.send_frame_callbacks();
            state.send_presentation_feedback();
        }

        let _ = display.flush_clients();
    }

    Ok(())
}
