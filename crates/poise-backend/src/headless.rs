//! Poise without a screen (`--headless`), for the tests.

use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use poise_render::gles::OffscreenGlesRenderer;
use poise_render::{
    KeptGraph, KmsCapabilities, RecordingBackend, RenderBackend, RendererPreference,
    VulkanDevicePreference,
};
use tracing::{info, warn};

use crate::host::Pretend;
use crate::nested::{collect_graph_buffers, ensure_graph_dmabufs_imported};
use crate::protocols::screencopy::{CaptureTextures, fail_all_captures, service_captures};
use crate::renderer::{GlesScene, Offscreen};
use crate::runtime::{BackendLoopHooks, SharedRuntime, WaylandSocketSpec};
use crate::spring_clock::spring_step;
use crate::state::{PendingShmUpload, PoiseState, decode_shm_buffer_rgba, default_dmabuf_formats};
use poise_buffer::{CardFile, Format, Fourcc, GbmDevice, Modifier};
use smithay::backend::egl::EGLDisplay;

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
    /// Makes the shell (`poise --shell`); none by default.
    pub shell: poise_shell::ShellFactory,
    pub exec_on_start: Option<String>,
    /// Optional external stop flag for clean in-process harness shutdown.
    pub stop_flag: Option<Arc<AtomicBool>>,
    /// Enable headless Mesa `llvmpipe` offscreen GLES3 renderer (`poise_capture_png <path>`).
    pub enable_offscreen_gles: bool,
    /// When true, springs and the look's clock (`PoiseState::now_ms`) only advance via explicit
    /// `poise_tick <ms>` IPC calls for deterministic mid-flight golden-frame capture.
    pub manual_clock: bool,
    /// DRM render node to offer `linux-drm-syncobj-v1` on (plus linear DMA-BUFs), for tests.
    pub syncobj_device: Option<CardFile>,
    /// Offer linear DMA-BUFs as on a card with this device number that can show them directly, for
    /// tests.
    pub scanout_device: Option<libc::dev_t>,
    /// Draw every frame with the GLES renderer on `llvmpipe`, uploading client buffers the way
    /// DRM does, and draw at most once per refresh (60 Hz) as DRM does, instead of recording the
    /// render graph whenever there is damage. For the baseline benchmark's renderer numbers.
    /// Implies `enable_offscreen_gles`.
    pub render_gles: bool,
    /// With `render_gles`: draw on the GPU's render node when there is one (the driver path DRM
    /// uses), not on llvmpipe, which does the GPU's work on the CPU.
    pub gles_hardware: bool,
    /// With `enable_offscreen_gles` or `render_gles`: `Vulkan` draws with that renderer, on Lavapipe
    /// without `gles_hardware`. If it cannot start, GLES draws.
    pub renderer: RendererPreference,
    /// How long a fading lock may take to its first frame, when a test must not depend on the
    /// speed of the machine. `None`: as in a real session.
    pub lock_first_frame_limit: Option<Duration>,
    /// Take the commands that act as a touchscreen or a pen (`poise_test_touch` and the like). Only
    /// for the test harness; no option of the installed Poise sets it.
    pub test_screen_input: bool,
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
            shell: poise_shell::ShellFactory::default(),
            exec_on_start: None,
            stop_flag: None,
            enable_offscreen_gles: false,
            manual_clock: false,
            syncobj_device: None,
            scanout_device: None,
            render_gles: false,
            gles_hardware: false,
            renderer: RendererPreference::Auto,
            lock_first_frame_limit: None,
            test_screen_input: false,
        }
    }
}

/// Run Poise headlessly with an isolated Wayland socket, `SWAYSOCK` IPC, and `RecordingBackend`
/// (plus optional offscreen `llvmpipe` GLES3 frame capture).
pub fn run_headless(cfg: HeadlessConfig) -> Result<(), Box<dyn std::error::Error>> {
    run_headless_with_ready(cfg, |_, _| {})
}

struct HeadlessHooks {
    offscreen: Option<Offscreen>,
    renderer: RecordingBackend,
    last_tick: Instant,
    /// Whether a spring ran at the end of the last tick ([`crate::spring_clock`]).
    springs_ran: bool,
    manual_clock: bool,
    stop_flag: Option<Arc<AtomicBool>>,
    force_tick: bool,
    /// [`HeadlessConfig::render_gles`]: `offscreen` draws every frame.
    render_gles: bool,
    /// The output's render graph, patched where a drag step moved a window.
    graph: KeptGraph,
}

impl HeadlessHooks {
    fn has_pending_work(&self, state: &PoiseState) -> bool {
        self.force_tick
            || state.scene.damage.is_dirty()
            || state.held_motion_waits()
            || (!self.manual_clock && state.motion_runs())
            || state.screencopy.pending_count() > 0
            || state.has_pending_frame_callbacks()
            || state.is_session_locked()
    }
}

impl BackendLoopHooks for HeadlessHooks {
    fn on_quiet(&mut self) {
        if let Some(offscreen) = &mut self.offscreen {
            offscreen.release_uploads();
        }
    }

    fn answer_engine_commands(&mut self, state: &mut PoiseState) {
        state.answer_engine_commands(self.offscreen.as_mut(), None);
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
        // Recording draws as soon as there is damage; GLES draws at most once per refresh, as
        // DRM does, so that frames per step match the screen.
        let damage_now = state.scene.damage.is_dirty() && !self.render_gles;
        if !self.force_tick && elapsed < HEADLESS_FRAME_INTERVAL && !damage_now {
            return;
        }
        let only_callbacks = !self.force_tick
            && !state.scene.damage.is_dirty()
            && !state.held_motion_waits()
            && !state.motion_runs()
            && state.screencopy.pending_count() == 0
            && !state.is_session_locked();
        self.force_tick = false;
        self.last_tick = Instant::now();
        if only_callbacks {
            // Nothing to draw: answer the frame callbacks at the frame rate, without a pass over
            // the scene.
            self.springs_ran = false;
            state.send_frame_callbacks();
            state.send_presentation_feedback();
            return;
        }
        let tick_dt = if self.manual_clock {
            0.0
        } else {
            spring_step(elapsed, self.springs_ran, HEADLESS_FRAME_INTERVAL)
        };
        state.sync_scene(tick_dt);
        self.springs_ran = state.motion_runs();
        state.rebase_pointer();
        match self.offscreen.as_mut() {
            // Its own textures, which only a capture shows.
            Some(Offscreen::Gles(gles)) if !self.render_gles => {
                flush_pending_shm_uploads(gles, state);
                gles.backend.ensure_wallpaper(
                    &mut gles.renderer,
                    state.wallpaper.as_ref(),
                    state.wallpaper_output_sizes(),
                );
                let mut scene = GlesScene {
                    renderer: &mut gles.renderer,
                    backend: &mut gles.backend,
                    textures: CaptureTextures::External(&gles.textures),
                };
                service_captures(state, &mut scene);
            }
            Some(offscreen) => {
                offscreen.flush_uploads(state);
                offscreen.ensure_wallpaper(state);
                offscreen.service_captures(state);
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
            let graph = self.graph.compile(
                &state.scene,
                out_rect,
                dmg,
                KmsCapabilities::default(),
                None,
            );
            let graph = &*graph;
            let result = match self.offscreen.as_mut().filter(|_| self.render_gles) {
                Some(Offscreen::Gles(gles)) => {
                    ensure_graph_dmabufs_imported(&mut gles.renderer, state, graph);
                    let sampled = collect_graph_buffers(graph, state);
                    let result = gles.render_frame(graph, &state.gles_textures);
                    if let Err(err) = &result {
                        warn!("headless GLES frame failed: {err}");
                    }
                    drop(sampled);
                    result
                }
                Some(Offscreen::Vulkan(scene)) => {
                    let result = scene.draw_unread(state, graph);
                    if let Err(err) = &result {
                        warn!("headless Vulkan frame failed: {err}");
                    }
                    result
                }
                None => self.renderer.execute(graph),
            };
            let shown = result.is_ok();
            let direct_scanout = match result {
                Ok(stats) => {
                    // The next frame makes them.
                    state.scene.damage.add_rects(stats.copies_wait_at);
                    stats.direct_scanout
                }
                Err(_) => graph.direct_scanout,
            };
            let frame_us = frame_start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
            state.note_shown_frame(frame_start);
            state.record_frame(frame_us, direct_scanout);
            let whole = self.last_tick.elapsed().as_micros() as u64;
            crate::counters::LONGEST_FRAME_US.fetch_max(whole, Ordering::Relaxed);
            crate::counters::GRAPH_PATCHES.store(self.graph.patches(), Ordering::Relaxed);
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
    let gles = || {
        if cfg.render_gles && cfg.gles_hardware {
            match render_node_gles(cfg.width, cfg.height) {
                Ok(gles) => return Ok(gles),
                Err(err) => warn!("no GLES on a GPU render node ({err}); drawing on llvmpipe"),
            }
        }
        if cfg.render_gles {
            OffscreenGlesRenderer::new_software_sized(cfg.width, cfg.height)
        } else {
            OffscreenGlesRenderer::new_software()
        }
    };
    let device = if cfg.gles_hardware {
        VulkanDevicePreference::Auto
    } else {
        VulkanDevicePreference::Software
    };
    let (offscreen, report) = if cfg.render_gles || cfg.enable_offscreen_gles {
        let (offscreen, report) = Offscreen::start(cfg.renderer, device, gles)?;
        (Some(offscreen), Some(report))
    } else {
        (None, None)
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

    let shell = cfg.shell.make(&crate::runtime::shell_args(
        &cfg.ipc_socket,
        cfg.ai_socket.as_deref(),
    ));
    let wayland_spec = WaylandSocketSpec::host_or(
        cfg.host.as_ref(),
        shell.engine_config(),
        &cfg.pretend,
        wayland_spec,
    )?;
    let mut runtime = SharedRuntime::new(wayland_spec, &cfg.ipc_socket)?;

    let mut state = PoiseState::new(
        runtime.display.handle(),
        runtime.loop_handle.clone(),
        shell,
        runtime.wayland_label.clone(),
        &cfg.output_name,
        cfg.width,
        cfg.height,
    );
    state.renderer = report;
    if let Some(Offscreen::Vulkan(scene)) = offscreen.as_ref().filter(|_| cfg.render_gles) {
        state.init_dmabuf_from_vulkan(scene, None);
    } else if offscreen.is_some() {
        // Both renderers read a video.
        let video = [Fourcc::Nv12, Fourcc::P010].map(|code| Format {
            code,
            modifier: Modifier::Linear,
        });
        state.init_dmabuf_v3(default_dmabuf_formats().into_iter().chain(video).collect());
    }
    state.lock_fade.first_frame_limit = cfg.lock_first_frame_limit;
    state.screen_input.test_commands = cfg.test_screen_input;
    if let Some(device) = cfg.scanout_device {
        let linear = |code| Format {
            code,
            modifier: Modifier::Linear,
        };
        let formats = [Fourcc::Argb8888, Fourcc::Xrgb8888].map(linear);
        state.init_dmabuf_for_card(
            device,
            &formats.into_iter().collect(),
            vec![linear(Fourcc::Xrgb8888)],
        )?;
    }
    if let Some(device) = &cfg.syncobj_device {
        let format = Format {
            code: Fourcc::Argb8888,
            modifier: Modifier::Linear,
        };
        state.init_dmabuf_v3([format].into_iter().collect());
        state.init_drm_syncobj(device.clone());
    }
    let mut x = cfg.width as i32;
    for (name, w, h) in &cfg.more_outputs {
        let id = state.add_managed_output(
            name,
            *w,
            *h,
            60_000,
            (0, 0),
            ["Poise", "Headless", ""],
            (x, 0),
            1.0,
            poise_types::OutputTransform::Normal,
        );
        state.register_virtual_head(id, PoiseState::virtual_head_caps());
        x += *w as i32;
    }
    if runtime.restore_outputs(&mut state) {
        state.process_virtual_output_requests();
    }
    runtime.start_session(&mut state);

    info!(
        wayland = %runtime.wayland_label,
        swaysock = %cfg.ipc_socket.display(),
        width = cfg.width,
        height = cfg.height,
        offscreen = offscreen.as_ref().map_or("none", Offscreen::device_name),
        "poise headless compositor ready"
    );
    on_ready(&runtime.wayland_label, &cfg.ipc_socket);
    state.start_keep_ready();

    if let Some(cmd) = cfg
        .exec_on_start
        .as_ref()
        .filter(|_| state.is_first_start())
    {
        state.spawn_command(cmd);
    }

    let mut hooks = HeadlessHooks {
        offscreen,
        // Nothing reads the recorded frames here: keep none, so a long session stays flat.
        renderer: RecordingBackend::with_history_limit(0),
        last_tick: Instant::now() - HEADLESS_FRAME_INTERVAL,
        springs_ran: false,
        manual_clock: cfg.manual_clock,
        stop_flag: cfg.stop_flag,
        force_tick: true,
        render_gles: cfg.render_gles,
        graph: KeptGraph::new(),
    };
    runtime.run(&mut state, &mut hooks)
}

pub(crate) fn flush_pending_shm_uploads(gles: &mut OffscreenGlesRenderer, state: &mut PoiseState) {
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

/// A GLES renderer on the first GPU render node, made the way the DRM backend makes its own:
/// GBM on the node, EGL on GBM.
fn render_node_gles(width: u32, height: u32) -> Result<OffscreenGlesRenderer, String> {
    let mut nodes: Vec<PathBuf> = std::fs::read_dir("/dev/dri")
        .map_err(|e| format!("/dev/dri: {e}"))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("renderD"))
        })
        .collect();
    nodes.sort();
    let node = nodes.first().ok_or("no render node")?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(node)
        .map_err(|e| format!("{}: {e}", node.display()))?;
    let fd = CardFile::new(OwnedFd::from(file));
    let gbm = GbmDevice::new(fd).map_err(|e| format!("GBM: {e}"))?;
    // SAFETY: `gbm` is a valid GBM device; the display keeps its own clone of it.
    let display = unsafe { EGLDisplay::new(gbm) }.map_err(|e| format!("EGL on GBM: {e}"))?;
    OffscreenGlesRenderer::from_egl_display_sized(display, width, height).map_err(|e| e.to_string())
}
