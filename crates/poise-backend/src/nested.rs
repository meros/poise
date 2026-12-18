use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use calloop::EventLoop;
use calloop::generic::Generic;
use calloop::{Interest, Mode, PostAction};
use poise_config::PoiseConfig;
use poise_math::Point;
use poise_render::RenderGraph;
use poise_render::gles::GlesRenderBackend;
use smithay::backend::allocator::Fourcc;
use smithay::backend::input::{
    AbsolutePositionEvent, ButtonState, Event, InputEvent as SmithayInputEvent, KeyboardKeyEvent,
    PointerButtonEvent,
};
use smithay::backend::renderer::ImportMem;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::winit::{self, WinitEvent};
use smithay::reexports::wayland_server::{Display, ListeningSocket};
use smithay::utils::{Physical, Rectangle, Size};
use tracing::{error, info, warn};

use crate::headless::poll_ipc_with_state;
use crate::ipc::IpcServer;
use crate::state::{PoiseClientState, PoiseState};

/// Configuration for running Poise inside a nested Wayland/X11 window via Smithay winit + GLES3.
#[derive(Debug, Clone)]
pub struct NestedConfig {
    pub width: u32,
    pub height: u32,
    pub wayland_socket: Option<String>,
    pub ipc_socket: PathBuf,
    pub config: PoiseConfig,
    pub exec_on_start: Option<String>,
}

impl Default for NestedConfig {
    fn default() -> Self {
        let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_string());
        Self {
            width: 1280,
            height: 720,
            wayland_socket: None,
            ipc_socket: PathBuf::from(runtime)
                .join(format!("poise-ipc-{}.sock", std::process::id())),
            config: PoiseConfig::default(),
            exec_on_start: None,
        }
    }
}

pub fn run_nested(cfg: NestedConfig) -> Result<(), Box<dyn std::error::Error>> {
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
    info!(
        wayland_display = %wayland_name,
        swaysock = %cfg.ipc_socket.display(),
        width,
        height,
        "poise nested compositor ready"
    );
    println!(
        "POISE_READY WAYLAND_DISPLAY={wayland_name} SWAYSOCK={}",
        cfg.ipc_socket.display()
    );

    let mut state = PoiseState::new(
        dh.clone(),
        cfg.config.clone(),
        "winit-0",
        width,
        height,
        cfg.config.appearance.animate_layout,
    );

    if let Some(cmd) = &cfg.exec_on_start {
        let mut child_cmd = std::process::Command::new("sh");
        child_cmd
            .arg("-c")
            .arg(cmd)
            .env("WAYLAND_DISPLAY", &wayland_name)
            .env("SWAYSOCK", &cfg.ipc_socket);
        let _ = child_cmd.spawn();
    }

    let mut event_loop: EventLoop<PoiseState> = EventLoop::try_new()?;
    let handle = event_loop.handle();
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

    while state.running {
        winit_evt_loop.dispatch_new_events(|event| match event {
            WinitEvent::Resized { size, .. } => {
                state.resize_primary_output(size.w.max(1) as u32, size.h.max(1) as u32);
            }
            WinitEvent::Input(input) => match input {
                SmithayInputEvent::Keyboard { event } => {
                    state.forward_key(event.key_code(), event.state(), event.time_msec());
                }
                SmithayInputEvent::PointerMotionAbsolute { event } => {
                    let out = state.output_rect();
                    let x = event.x_transformed(out.w.round().max(1.0) as i32) as f32;
                    let y = event.y_transformed(out.h.round().max(1.0) as i32) as f32;
                    state.forward_pointer_motion(Point::new(x, y), event.time_msec());
                }
                SmithayInputEvent::PointerButton { event } => {
                    state.forward_pointer_button(
                        event.button_code(),
                        event.state() == ButtonState::Pressed,
                        event.time_msec(),
                    );
                }
                _ => {}
            },
            WinitEvent::CloseRequested => {
                state.running = false;
            }
            _ => {}
        });

        event_loop.dispatch(Some(Duration::from_millis(4)), &mut state)?;
        let _ = display.dispatch_clients(&mut state);
        poll_ipc_with_state(&mut ipc_server, &mut state);

        if !state.queued_ipc_events.is_empty() {
            let queued = std::mem::take(&mut state.queued_ipc_events);
            ipc_server.broadcast(&queued);
        }

        // Upload any newly committed SHM buffers to GLES textures.
        if !state.pending_shm_uploads.is_empty() {
            let uploads = std::mem::take(&mut state.pending_shm_uploads);
            let renderer = backend.renderer();
            for up in uploads {
                match renderer.import_memory(
                    &up.rgba_bytes,
                    Fourcc::Abgr8888,
                    Size::from((up.width as i32, up.height as i32)),
                    false,
                ) {
                    Ok(tex) => {
                        state.gles_textures.insert(up.buffer_id, tex);
                    }
                    Err(err) => warn!("shm texture upload failed: {err}"),
                }
            }
        }

        let dt = last_frame.elapsed().as_secs_f32();
        if dt >= 1.0 / 65.0 {
            last_frame = Instant::now();
            state.sync_scene(dt);

            let out_rect = state.output_rect();
            let damage = state.scene.damage.take_clipped(out_rect);
            let graph = RenderGraph::compile(&state.scene, out_rect, damage);

            let bound_ok = if let Ok((renderer, mut framebuffer)) = backend.bind() {
                if let Err(err) = GlesRenderBackend::render_into_frame(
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
            }
        }

        let _ = display.flush_clients();
    }

    Ok(())
}
