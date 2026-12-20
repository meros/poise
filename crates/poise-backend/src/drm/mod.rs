//! Bare-metal Linux DRM/KMS + `udev` + `libinput` + `libseat` compositor backend.
//!
//! Features:
//! - Multi-output hotplug (`UdevBackend` + DRM connector/CRTC dynamic allocation)
//! - Mode selection & `wp-fractional-scale-v1` HiDPI fractional scaling
//! - Session lifecycle & VT switching (`LibSeatSession` pause/activate + `Ctrl+Alt+F1..F12`)
//! - Zero-copy atomic KMS Direct Scanout + dedicated Hardware Cursor planes via `poise-render`
//! - `zwp-linux-dmabuf-v1` (with `TrancheFlags::Scanout` feedback), `linux-drm-syncobj-v1`,
//!   and `ext-session-lock-v1`.

pub mod edid;
pub mod hdr;
pub mod health;
pub mod output;
pub mod scanout;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use calloop::generic::Generic;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{EventLoop, Interest, LoopHandle, Mode as CalloopMode, PostAction, RegistrationToken};
use poise_config::{AccelProfile, PoiseConfig};
use poise_math::{ColorDescription, Point};
use poise_render::gles::GlesRenderBackend;
use poise_render::{RendererPreference, VulkanDevicePreference, VulkanRenderBackend};
use smithay::backend::allocator::Format as DrmFormat;
use smithay::backend::allocator::gbm::GbmDevice;
use smithay::backend::drm::{DrmDevice, DrmDeviceFd, DrmEvent, DrmNode, NodeType};
use smithay::backend::egl::{EGLContext, EGLDisplay};
use smithay::backend::input::{
    AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event as InputEventTrait,
    GestureBeginEvent, GestureEndEvent, GesturePinchUpdateEvent, GestureSwipeUpdateEvent,
    InputEvent as SmithayInputEvent, KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent,
    PointerMotionEvent, Switch, SwitchState, SwitchToggleEvent,
};
use smithay::backend::libinput::{LibinputInputBackend, LibinputSessionInterface};
use smithay::backend::renderer::ImportDma;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::session::libseat::LibSeatSession;
use smithay::backend::session::{Event as SessionEvent, Session};
use smithay::backend::udev::{self, UdevBackend, UdevEvent};
use smithay::input::pointer::AxisFrame;
use smithay::reexports::drm::control::{Device as ControlDevice, Mode, ResourceHandles, connector, crtc};
use smithay::reexports::input::{self as libinput_rs, Libinput};
use smithay::reexports::rustix::fs::OFlags;
use smithay::reexports::wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_feedback_v1::TrancheFlags;
use smithay::reexports::wayland_server::{Display, ListeningSocket};
use smithay::utils::DeviceFd;
use smithay::wayland::dmabuf::DmabufFeedbackBuilder;
use serde_json::json;
use tracing::{debug, error, info, warn};

use crate::ai_ipc::{AiIpcServer, default_ai_socket_for_ipc, poll_ai_ipc};
use crate::drm::hdr::ConnectorHdrState;
use crate::drm::health::EmergencyChord;
use crate::drm::output::{
    ModeCandidate, connector_name, mode_refresh_mhz, resolve_output_scale, select_mode_index,
};
use crate::drm::scanout::KmsOutputPresenter;
use crate::headless::poll_ipc_full;
use crate::ipc::IpcServer;
use crate::nested::flush_pending_buffer_uploads;
use crate::outputs::{HeadCaps, HeadInfo, HeadPlan};
use crate::protocols::screencopy::{CaptureTextures, service_captures};
use crate::safety;
use crate::state::{PoiseClientState, PoiseState};
use poise_wm::{OutputModeInfo, OutputTransform};

/// Configuration for running Poise on bare-metal Linux DRM/KMS + libinput + libseat.
#[derive(Debug, Clone)]
pub struct DrmConfig {
    pub wayland_socket: Option<String>,
    pub ipc_socket: PathBuf,
    pub ai_socket: Option<PathBuf>,
    pub config: PoiseConfig,
    pub config_path: Option<PathBuf>,
    pub exec_on_start: Option<String>,
    /// Run the config's `exec`/`exec_always` lines. Off for a test run on a spare VT next to
    /// another session: a sway config's startup lines typically re-point the systemd user
    /// environment and start `sway-session.target`, which would hijack the running session.
    pub run_startup: bool,
    /// udev seat whose DRM devices Poise drives, instead of the libseat session's seat. A test
    /// card on its own seat (`seat-vkms`, see `dev/vkms-setup.sh`) is invisible to seat0.
    pub seat: Option<String>,
    /// Only these DRM nodes (`/dev/dri/cardN`, symlinks resolved) are opened. Empty: every card
    /// on the seat. A test run names its virtual card so the real GPU is never touched.
    pub devices: Vec<PathBuf>,
    /// Read input devices with libinput. Off for a test run beside a real session: libinput on
    /// seat0 would read the owner's keyboard and pointer (input arrives via IPC/virtual input).
    pub libinput: bool,
    /// Plane 4 GPU renderer preference (`auto`, `gles`, `vulkan`).
    pub renderer: RendererPreference,
}

impl Default for DrmConfig {
    fn default() -> Self {
        let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_string());
        // SAFETY: `getuid` is always safe and side-effect free.
        let uid = unsafe { libc::getuid() };
        Self {
            wayland_socket: None,
            ipc_socket: PathBuf::from(runtime)
                .join(format!("sway-ipc.{uid}.{}.sock", std::process::id())),
            ai_socket: None,
            config: PoiseConfig::default(),
            config_path: None,
            exec_on_start: None,
            run_startup: true,
            seat: None,
            devices: Vec::new(),
            libinput: true,
            renderer: RendererPreference::Auto,
        }
    }
}

struct GpuDevice {
    node: DrmNode,
    render_node: Option<DrmNode>,
    drm: DrmDevice,
    gbm: GbmDevice<DrmDeviceFd>,
    renderer: GlesRenderer,
    gles_backend: GlesRenderBackend,
    renderer_formats: Vec<DrmFormat>,
    outputs: HashMap<crtc::Handle, KmsOutputPresenter>,
    connector_to_crtc: HashMap<connector::Handle, crtc::Handle>,
    /// Every connected connector (lit or not).
    connectors: HashMap<connector::Handle, ConnectorMeta>,
    notifier_token: RegistrationToken,
}

struct ConnectorMeta {
    name: String,
    modes: Vec<Mode>,
}

struct DrmBackendState {
    poise: PoiseState,
    session: LibSeatSession,
    libinput: Libinput,
    ipc_server: IpcServer,
    ai_server: AiIpcServer,
    gpus: HashMap<libc::dev_t, GpuDevice>,
    primary_gpu_id: Option<libc::dev_t>,
    loop_handle: LoopHandle<'static, DrmBackendState>,
    session_active: bool,
    last_tick: Instant,
    /// Raw modifier tracker for the hard-wired Ctrl+Alt+Shift+Escape emergency exit.
    emergency: EmergencyChord,
    /// When the session was paused (VT switched away / suspend), for resume diagnostics.
    paused_at: Option<Instant>,
    session_pauses: u64,
    /// `DrmEvent::Error` count across all GPUs.
    drm_errors: u64,
    /// GPUs whose connectors are ignored because they are not the primary (render) GPU.
    ignored_secondary_gpus: HashSet<libc::dev_t>,
    last_health_log: Instant,
    /// Live libinput devices, re-configured when the input config generation changes.
    input_devices: Vec<libinput_rs::Device>,
    applied_input_generation: u64,
    /// `DrmConfig::devices`, canonicalized. Empty: every card on the seat.
    device_allowlist: Vec<PathBuf>,
    /// Last gamma ramp per output, re-applied after VT switches.
    gamma_tables: HashMap<poise_wm::OutputId, Vec<u16>>,
}

/// Launch Poise on bare-metal hardware using Smithay DRM/KMS + `udev` + `libinput` + `libseat`.
pub fn run_drm(cfg: DrmConfig) -> Result<(), Box<dyn std::error::Error>> {
    let (session, session_notifier) = LibSeatSession::new()
        .map_err(|e| format!("failed to open libseat session (is seatd/logind running?): {e}"))?;
    let session_seat = session.seat();
    let seat_name = cfg.seat.clone().unwrap_or_else(|| session_seat.clone());
    info!(seat = %session_seat, udev_seat = %seat_name, "opened libseat session");
    let device_allowlist = canonical_device_list(&cfg.devices)?;

    let udev_backend = UdevBackend::new(&seat_name)
        .map_err(|e| format!("failed to initialize udev DRM monitor: {e}"))?;

    let interface: LibinputSessionInterface<LibSeatSession> = session.clone().into();
    let libinput = if cfg.libinput {
        let mut libinput = Libinput::new_with_udev(interface);
        libinput
            .udev_assign_seat(&seat_name)
            .map_err(|()| format!("failed to assign libinput seat '{seat_name}'"))?;
        libinput
    } else {
        // A path context with no devices: the event source exists but never fires.
        info!("libinput disabled (--no-libinput): no input devices are opened");
        Libinput::new_from_path(interface)
    };
    let libinput_backend = LibinputInputBackend::new(libinput.clone());

    let mut display: Display<PoiseState> = Display::new()?;
    let dh = display.handle();

    if cfg.renderer != RendererPreference::Gles {
        match VulkanRenderBackend::probe_capabilities(VulkanDevicePreference::Auto) {
            Some(caps) => info!(
                requested = cfg.renderer.as_str(),
                vk_device = %caps.device_name,
                vk_api = %caps.api_version_string(),
                hdr10 = caps.supports_hdr10_format,
                dmabuf = caps.supports_dmabuf_import,
                "Vulkan 1.3 HDR device probed (KMS scanout active with GLES3/GBM bridge)"
            ),
            None => warn!(
                requested = cfg.renderer.as_str(),
                "Vulkan 1.3 unavailable on this host; falling back to Stage 1 GLES3 backend"
            ),
        }
    }

    let listening_socket = match &cfg.wayland_socket {
        Some(name) => ListeningSocket::bind(name)?,
        None => ListeningSocket::bind_auto("wayland", 1..32)?,
    };
    let wayland_name = listening_socket
        .socket_name()
        .and_then(|s| s.to_str().map(ToOwned::to_owned))
        .unwrap_or_else(|| "wayland-1".to_string());

    let ipc_server = IpcServer::bind(&cfg.ipc_socket)?;
    let ai_socket_path = cfg
        .ai_socket
        .clone()
        .unwrap_or_else(|| default_ai_socket_for_ipc(&cfg.ipc_socket));
    let ai_server = AiIpcServer::bind(&ai_socket_path)?;
    let mut idle_loop: EventLoop<'static, PoiseState> = EventLoop::try_new()?;
    let mut poise = PoiseState::new_bare_metal(
        dh.clone(),
        idle_loop.handle(),
        cfg.config.clone(),
        cfg.config_path.clone(),
        wayland_name.clone(),
        cfg.ipc_socket.clone(),
        cfg.config.appearance.animate_layout,
    );
    poise.ai_socket_path = ai_socket_path.clone();
    // `seat - cursor move|set` goes through the same redraw path as libinput motion.
    poise.defer_pointer_warps = true;

    let mut event_loop: EventLoop<'static, DrmBackendState> = EventLoop::try_new()?;
    let loop_handle = event_loop.handle();

    let initial_devices: Vec<(libc::dev_t, PathBuf)> = udev_backend
        .device_list()
        .map(|(id, p)| (id, p.to_path_buf()))
        .collect();
    let preferred_primary = udev::primary_gpu(&seat_name).ok().flatten();

    let mut backend = DrmBackendState {
        poise,
        session,
        libinput,
        ipc_server,
        ai_server,
        gpus: HashMap::new(),
        primary_gpu_id: None,
        loop_handle: loop_handle.clone(),
        session_active: true,
        last_tick: Instant::now(),
        emergency: EmergencyChord::default(),
        paused_at: None,
        session_pauses: 0,
        drm_errors: 0,
        ignored_secondary_gpus: HashSet::new(),
        last_health_log: Instant::now(),
        input_devices: Vec::new(),
        applied_input_generation: 0,
        device_allowlist,
        gamma_tables: HashMap::new(),
    };

    // 1. Register Wayland client listener.
    loop_handle.insert_source(
        Generic::new(listening_socket, Interest::READ, CalloopMode::Level),
        |_, socket, data| {
            while let Ok(Some(stream)) = socket.accept() {
                if let Err(err) = data
                    .poise
                    .display_handle
                    .insert_client(stream, Arc::new(PoiseClientState::default()))
                {
                    error!("failed to insert Wayland client: {err}");
                }
            }
            Ok(PostAction::Continue)
        },
    )?;

    // 2. Register libseat session pause/activate notifier (VT switching).
    loop_handle.insert_source(session_notifier, |event, _, data| match event {
        SessionEvent::PauseSession => data.on_pause_session(),
        SessionEvent::ActivateSession => data.on_activate_session(),
    })?;

    // 3. Register libinput bare-metal input source.
    loop_handle.insert_source(libinput_backend, |event, _, data| {
        data.handle_libinput_event(event);
    })?;

    // 4. Register udev hotplug monitor for GPUs & connectors.
    loop_handle.insert_source(udev_backend, |event, _, data| match event {
        UdevEvent::Added { device_id, path } => {
            data.add_gpu_device(device_id, &path, false);
        }
        UdevEvent::Changed { device_id } => {
            data.scan_gpu_connectors(device_id);
        }
        UdevEvent::Removed { device_id } => {
            data.remove_gpu_device(device_id);
        }
    })?;

    // 5. Register 120 Hz pacing timer for spring animations, IPC polling, and dirty repaints.
    loop_handle.insert_source(
        Timer::from_duration(Duration::from_millis(8)),
        |_, _, data| {
            data.tick_frame();
            TimeoutAction::ToDuration(Duration::from_millis(8))
        },
    )?;

    // Discover & initialize initial GPUs (preferring primary boot GPU first).
    for (dev_id, path) in &initial_devices {
        let is_primary = preferred_primary.as_ref().is_some_and(|p| p == path);
        if is_primary {
            backend.add_gpu_device(*dev_id, path, true);
        }
    }
    for (dev_id, path) in &initial_devices {
        if !backend.gpus.contains_key(dev_id) {
            let make_primary = backend.primary_gpu_id.is_none();
            backend.add_gpu_device(*dev_id, path, make_primary);
        }
    }

    if backend.gpus.is_empty() {
        if !backend.device_allowlist.is_empty() {
            return Err(format!(
                "none of the DRM devices {:?} could be opened on udev seat '{seat_name}'",
                backend.device_allowlist
            )
            .into());
        }
        warn!("no DRM/KMS GPU devices opened on seat '{seat_name}'; waiting for udev hotplug");
    }

    info!(
        wayland_display = %wayland_name,
        swaysock = %cfg.ipc_socket.display(),
        poise_ai_sock = %ai_socket_path.display(),
        gpu_count = backend.gpus.len(),
        output_count = backend.poise.outputs.len(),
        "poise bare-metal DRM/KMS compositor ready"
    );
    println!(
        "POISE_READY WAYLAND_DISPLAY={wayland_name} SWAYSOCK={} POISE_AI_SOCK={}",
        cfg.ipc_socket.display(),
        ai_socket_path.display()
    );

    backend.poise.start_xwayland(&idle_loop.handle());
    backend.poise.start_systemd_session();
    if cfg.run_startup {
        backend.poise.run_startup_commands();
    } else {
        info!("skipping config exec/exec_always (--no-startup)");
    }
    if let Some(cmd) = &cfg.exec_on_start {
        backend.poise.spawn_command(cmd);
    }

    while backend.poise.running && !safety::shutdown_requested() {
        event_loop.dispatch(Some(Duration::from_millis(4)), &mut backend)?;
        let _ = idle_loop.dispatch(Some(Duration::ZERO), &mut backend.poise);
        let _ = display.dispatch_clients(&mut backend.poise);
        backend.poise.color_management_state.flush_pending_infos();
        backend.poise.tick_key_repeat();
        {
            let gpus = &backend.gpus;
            let primary = backend.primary_gpu_id;
            let extra = json!({
                "session_active": backend.session_active,
                "session_pauses": backend.session_pauses,
                "drm_errors": backend.drm_errors,
                "ignored_secondary_gpus": backend.ignored_secondary_gpus.len(),
                "vt_fd": safety::vt_fd(),
            });
            let snapshot = move || drm_debug_snapshot(gpus, primary, &extra);
            poll_ipc_full(
                &mut backend.ipc_server,
                &mut backend.poise,
                None,
                Some(&snapshot),
            );
        }
        poll_ai_ipc(&mut backend.ai_server, &mut backend.poise);

        if !backend.poise.queued_ipc_events.is_empty() {
            let queued = std::mem::take(&mut backend.poise.queued_ipc_events);
            backend.ipc_server.broadcast(&queued, &backend.poise.wm);
        }
        let _ = display.flush_clients();
    }

    if safety::shutdown_requested() {
        info!(
            signal = safety::shutdown_signal(),
            "shutdown requested; releasing DRM master and libseat session"
        );
    } else {
        info!("compositor exiting; releasing DRM master and libseat session");
    }
    backend.poise.stop_systemd_session();
    // Explicit teardown order: KMS surfaces/GPUs first (while we still hold the session), then
    // the libseat session, which hands the VT back to logind/seatd.
    backend.gpus.clear();
    drop(backend);
    Ok(())
}

/// Resolve `--drm-device` paths (by-path symlinks included) to their device nodes.
fn canonical_device_list(devices: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    devices
        .iter()
        .map(|p| {
            p.canonicalize()
                .map_err(|e| format!("--drm-device {}: {e}", p.display()))
        })
        .collect()
}

/// Whether `path` may be opened: always with an empty allowlist, else only a listed node.
fn device_allowed(allowlist: &[PathBuf], path: &Path) -> bool {
    if allowlist.is_empty() {
        return true;
    }
    let resolved = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    allowlist.contains(&resolved)
}

/// JSON snapshot of every GPU, output presenter and KMS plane for `poisectl debug dump`.
fn drm_debug_snapshot(
    gpus: &HashMap<libc::dev_t, GpuDevice>,
    primary: Option<libc::dev_t>,
    extra: &serde_json::Value,
) -> serde_json::Value {
    let gpus_json: Vec<serde_json::Value> = gpus
        .iter()
        .map(|(dev_id, gpu)| {
            let mut planes = Vec::new();
            for &crtc_handle in gpu.drm.crtcs() {
                let Ok(set) = gpu.drm.planes(&crtc_handle) else {
                    continue;
                };
                let kinds = set
                    .primary
                    .iter()
                    .map(|p| ("primary", p.handle))
                    .chain(set.cursor.iter().map(|p| ("cursor", p.handle)))
                    .chain(set.overlay.iter().map(|p| ("overlay", p.handle)));
                for (kind, handle) in kinds {
                    let info = gpu.drm.get_plane(handle).ok();
                    planes.push(json!({
                        "plane": u32::from(handle),
                        "type": kind,
                        "possible_for_crtc": u32::from(crtc_handle),
                        "bound_crtc": info.as_ref().and_then(|i| i.crtc()).map(u32::from),
                        "fb": info.as_ref().and_then(|i| i.framebuffer()).map(u32::from),
                    }));
                }
            }
            let outputs: Vec<serde_json::Value> =
                gpu.outputs.values().map(|p| p.debug_json()).collect();
            json!({
                "dev_id": dev_id,
                "node": gpu.node.dev_path().map(|p| p.display().to_string()),
                "render_node": gpu
                    .render_node
                    .and_then(|n| n.dev_path())
                    .map(|p| p.display().to_string()),
                "primary": primary == Some(*dev_id),
                "atomic": gpu.drm.is_atomic(),
                "cursor_size": [gpu.drm.cursor_size().w, gpu.drm.cursor_size().h],
                "renderer_dmabuf_formats": gpu.renderer_formats.len(),
                "outputs": outputs,
                "planes": planes,
            })
        })
        .collect();
    json!({ "kind": "drm", "state": extra, "gpus": gpus_json })
}

impl DrmBackendState {
    fn add_gpu_device(&mut self, dev_id: libc::dev_t, path: &Path, is_primary: bool) {
        if !device_allowed(&self.device_allowlist, path) {
            info!(path = %path.display(), "skipping DRM device not in --drm-device list");
            return;
        }
        let node = match DrmNode::from_path(path) {
            Ok(n) => n,
            Err(err) => {
                warn!(path = %path.display(), "ignoring non-DRM udev node: {err}");
                return;
            }
        };

        let fd = match self.session.open(
            path,
            OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK,
        ) {
            Ok(fd) => fd,
            Err(err) => {
                warn!(path = %path.display(), "libseat failed to open DRM device: {err}");
                return;
            }
        };
        let drm_fd = DrmDeviceFd::new(DeviceFd::from(fd));

        let (drm, notifier) = match DrmDevice::new(drm_fd.clone(), true) {
            Ok(pair) => pair,
            Err(err) => {
                warn!(path = %path.display(), "failed to initialize DrmDevice: {err}");
                return;
            }
        };

        let gbm = match GbmDevice::new(drm_fd.clone()) {
            Ok(g) => g,
            Err(err) => {
                warn!(path = %path.display(), "failed to initialize GbmDevice: {err}");
                return;
            }
        };

        // SAFETY: `gbm` is a valid open GBM device fd kept alive for the lifetime of `GpuDevice`.
        let egl_display = match unsafe { EGLDisplay::new(gbm.clone()) } {
            Ok(d) => d,
            Err(err) => {
                warn!(path = %path.display(), "failed to create EGLDisplay on GBM: {err}");
                return;
            }
        };
        let egl_context = match EGLContext::new(&egl_display) {
            Ok(c) => c,
            Err(err) => {
                warn!(path = %path.display(), "failed to create EGLContext: {err}");
                return;
            }
        };
        // SAFETY: `egl_context` is freshly created and exclusively owned by `GlesRenderer`.
        let renderer = match unsafe { GlesRenderer::new(egl_context) } {
            Ok(r) => r,
            Err(err) => {
                warn!(path = %path.display(), "failed to initialize GlesRenderer: {err}");
                return;
            }
        };

        let renderer_formats: Vec<DrmFormat> = renderer.dmabuf_formats().into_iter().collect();
        let render_node = node.node_with_type(NodeType::Render).and_then(Result::ok);

        let notifier_token =
            match self
                .loop_handle
                .insert_source(notifier, move |event, _, data| {
                    data.handle_drm_event(dev_id, event);
                }) {
                Ok(tok) => tok,
                Err(err) => {
                    error!(path = %path.display(), "failed to register DrmDeviceNotifier: {err}");
                    return;
                }
            };

        info!(
            path = %path.display(),
            atomic = drm.is_atomic(),
            cursor_w = drm.cursor_size().w,
            cursor_h = drm.cursor_size().h,
            formats = renderer_formats.len(),
            "initialized DRM/KMS + GBM + GLES3 GPU device"
        );

        let gpu = GpuDevice {
            node,
            render_node,
            drm,
            gbm,
            renderer,
            gles_backend: GlesRenderBackend::new(),
            renderer_formats,
            outputs: HashMap::new(),
            connector_to_crtc: HashMap::new(),
            connectors: HashMap::new(),
            notifier_token,
        };
        self.gpus.insert(dev_id, gpu);

        if is_primary || self.primary_gpu_id.is_none() {
            self.primary_gpu_id = Some(dev_id);
            self.configure_primary_gpu_protocols(dev_id, drm_fd);
        }

        self.scan_gpu_connectors(dev_id);
    }

    fn configure_primary_gpu_protocols(&mut self, dev_id: libc::dev_t, drm_fd: DrmDeviceFd) {
        let Some(gpu) = self.gpus.get(&dev_id) else {
            return;
        };
        let main_node = gpu.render_node.unwrap_or(gpu.node);

        // Collect primary-plane scanout formats across CRTCs for `TrancheFlags::Scanout`.
        let mut scanout_formats = Vec::new();
        for &crtc_handle in gpu.drm.crtcs() {
            if let Ok(planes) = gpu.drm.planes(&crtc_handle) {
                for p in &planes.primary {
                    for fmt in p.formats.iter() {
                        if gpu.renderer_formats.contains(fmt) && !scanout_formats.contains(fmt) {
                            scanout_formats.push(*fmt);
                        }
                    }
                }
            }
        }

        let mut builder =
            DmabufFeedbackBuilder::new(main_node.dev_id(), gpu.renderer_formats.clone());
        if !scanout_formats.is_empty() {
            builder = builder.add_preference_tranche(
                gpu.node.dev_id(),
                Some(TrancheFlags::Scanout),
                scanout_formats,
            );
        }
        match builder.build() {
            Ok(feedback) => {
                self.poise.init_dmabuf_with_feedback(&feedback);
                self.poise
                    .screencopy
                    .set_dmabuf_device(main_node.dev_id(), &gpu.renderer);
            }
            Err(err) => {
                warn!("failed to build dmabuf feedback ({err}); falling back to v3 dmabuf global");
                self.poise.init_dmabuf_v3(gpu.renderer_formats.clone());
            }
        }

        // Enable `linux-drm-syncobj-v1` explicit sync on the primary GPU DRM fd.
        let _ = self.poise.init_drm_syncobj(drm_fd);
    }

    fn remove_gpu_device(&mut self, dev_id: libc::dev_t) {
        let Some(gpu) = self.gpus.remove(&dev_id) else {
            return;
        };
        self.loop_handle.remove(gpu.notifier_token);
        drop(gpu.outputs);
        for meta in gpu.connectors.into_values() {
            self.poise.unregister_head(&meta.name);
        }
        if self.primary_gpu_id == Some(dev_id) {
            self.primary_gpu_id = self.gpus.keys().next().copied();
        }
        self.poise.request_output_reconcile();
        self.process_output_requests();
        info!(?dev_id, "removed DRM GPU device");
    }

    /// Scan all connectors on `dev_id` for hotplug additions and removals, register them as
    /// heads, and reconcile which ones are lit (config, runtime overrides, lid state).
    fn scan_gpu_connectors(&mut self, dev_id: libc::dev_t) {
        // Textures are uploaded into the primary GPU's renderer only, so a secondary GPU cannot
        // composite client content yet. Driving its connectors would render with foreign GL
        // textures; skip them loudly instead (hybrid laptops: plug displays into the iGPU).
        if self.primary_gpu_id.is_some_and(|p| p != dev_id) {
            if self.ignored_secondary_gpus.insert(dev_id) {
                warn!(
                    ?dev_id,
                    "ignoring connectors on secondary GPU: multi-GPU output is not supported yet"
                );
            }
            return;
        }
        let Some(gpu) = self.gpus.get_mut(&dev_id) else {
            return;
        };
        let Ok(res_handles) = gpu.drm.resource_handles() else {
            warn!(
                ?dev_id,
                "failed to read DRM resource handles during hotplug scan"
            );
            return;
        };

        let mut connected_now = HashSet::new();
        let mut new_heads = Vec::new();
        for &conn_handle in res_handles.connectors() {
            let Ok(info) = gpu.drm.get_connector(conn_handle, true) else {
                continue;
            };
            if info.state() != connector::State::Connected {
                continue;
            }
            connected_now.insert(conn_handle);
            if gpu.connectors.contains_key(&conn_handle) {
                continue;
            }
            let name = connector_name(&info);
            let modes = info.modes().to_vec();
            if modes.is_empty() {
                warn!(output = %name, "connected output reported no usable DRM modes");
                continue;
            }
            let head = describe_connector(&gpu.drm, &res_handles, conn_handle, &info, &name);
            info!(
                output = %name,
                make = %head.make,
                model = %head.model,
                serial = %head.serial,
                modes = head.modes.len(),
                "DRM connector connected"
            );
            gpu.connectors
                .insert(conn_handle, ConnectorMeta { name, modes });
            new_heads.push(head);
        }

        let disconnected: Vec<connector::Handle> = gpu
            .connectors
            .keys()
            .copied()
            .filter(|c| !connected_now.contains(c))
            .collect();
        let mut gone = Vec::new();
        for conn in disconnected {
            let Some(meta) = gpu.connectors.remove(&conn) else {
                continue;
            };
            if let Some(crtc_handle) = gpu.connector_to_crtc.remove(&conn)
                && let Some(presenter) = gpu.outputs.remove(&crtc_handle)
            {
                let _ = presenter.surface.clear();
                self.gamma_tables.remove(&presenter.output_id);
            }
            info!(output = %meta.name, "hot-unplugged DRM connector");
            gone.push(meta.name);
        }

        for name in gone {
            self.poise.unregister_head(&name);
        }
        for head in new_heads {
            self.poise.register_head(head);
        }
        self.poise.request_output_reconcile();
        self.process_output_requests();
    }

    /// Drain queued output requests (config, IPC, `wlr-output-management`) and gamma ramps.
    fn process_output_requests(&mut self) {
        while let Some(job) = self.poise.next_output_job() {
            let result = match &job.plan {
                Ok(plan) => {
                    let plan = plan.clone();
                    self.apply_output_plan(&plan, job.test_only())
                }
                Err(_) => Ok(()),
            };
            self.poise.finish_output_job(job, result);
        }
        self.apply_pending_gamma();
    }

    fn locate_connector(&self, name: &str) -> Option<(libc::dev_t, connector::Handle)> {
        self.gpus.iter().find_map(|(&dev, gpu)| {
            gpu.connectors
                .iter()
                .find(|(_, m)| m.name == name)
                .map(|(&c, _)| (dev, c))
        })
    }

    fn find_drm_mode(
        &self,
        dev: libc::dev_t,
        conn: connector::Handle,
        want: &HeadPlan,
    ) -> Option<Mode> {
        let meta = self.gpus.get(&dev)?.connectors.get(&conn)?;
        meta.modes
            .iter()
            .filter(|m| {
                let (w, h) = m.size();
                u32::from(w) == want.mode.width && u32::from(h) == want.mode.height
            })
            .min_by_key(|m| mode_refresh_mhz(m).abs_diff(want.mode.refresh_mhz))
            .copied()
    }

    /// Validate and (unless `test_only`) apply a resolved output plan to the hardware.
    fn apply_output_plan(&mut self, plan: &[HeadPlan], test_only: bool) -> Result<(), String> {
        // 1. Validate: every enabled head has a connector, a matching mode, and a CRTC.
        let mut needs_crtc: HashMap<libc::dev_t, usize> = HashMap::new();
        let mut modes = HashMap::new();
        for p in plan.iter().filter(|p| p.enabled) {
            let (dev, conn) = self
                .locate_connector(&p.name)
                .ok_or_else(|| format!("{}: not connected", p.name))?;
            let mode = self
                .find_drm_mode(dev, conn, p)
                .ok_or_else(|| format!("{}: mode not available", p.name))?;
            modes.insert(p.name.clone(), (dev, conn, mode));
            let gpu = &self.gpus[&dev];
            match gpu.connector_to_crtc.get(&conn) {
                Some(crtc) => {
                    if test_only
                        && let Some(presenter) = self.gpus[&dev].outputs.get(crtc)
                        && p.transform != presenter.transform
                    {
                        // Validated below with a real atomic test commit.
                    }
                }
                None => *needs_crtc.entry(dev).or_default() += 1,
            }
        }
        for (dev, count) in &needs_crtc {
            let gpu = &self.gpus[dev];
            let freed = plan
                .iter()
                .filter(|p| !p.enabled)
                .filter_map(|p| self.locate_connector(&p.name))
                .filter(|(d, c)| d == dev && gpu.connector_to_crtc.contains_key(c))
                .count();
            let free = gpu.drm.crtcs().len() - gpu.outputs.len() + freed;
            if *count > free {
                return Err(format!("not enough CRTCs ({count} needed, {free} free)"));
            }
        }
        // Transforms on already-lit outputs: ask KMS before committing to anything.
        for p in plan.iter().filter(|p| p.enabled) {
            let (dev, conn, _) = modes[&p.name];
            if let Some(gpu) = self.gpus.get_mut(&dev)
                && let Some(crtc) = gpu.connector_to_crtc.get(&conn).copied()
                && let Some(presenter) = gpu.outputs.get_mut(&crtc)
                && presenter.transform != p.transform
            {
                presenter
                    .test_transform(p.transform)
                    .map_err(|e| format!("{}: {e}", p.name))?;
            }
        }
        if test_only {
            return Ok(());
        }

        // 2. Hardware-disable outputs going dark (frees CRTCs); WM state follows in step 5.
        let mut to_disable = Vec::new();
        for p in plan.iter().filter(|p| !p.enabled) {
            if let Some((dev, conn)) = self.locate_connector(&p.name)
                && let Some(gpu) = self.gpus.get_mut(&dev)
                && let Some(crtc) = gpu.connector_to_crtc.remove(&conn)
                && let Some(presenter) = gpu.outputs.remove(&crtc)
            {
                let _ = presenter.surface.clear();
                self.gamma_tables.remove(&presenter.output_id);
                to_disable.push(p.name.clone());
            }
        }

        // 3. Reconfigure lit outputs; 4. light up new ones.
        let mut errors = Vec::new();
        for p in plan.iter().filter(|p| p.enabled) {
            let (dev, conn, mode) = modes[&p.name];
            let lit = self
                .gpus
                .get(&dev)
                .and_then(|g| g.connector_to_crtc.get(&conn).copied());
            match lit {
                Some(crtc) => {
                    if let Err(e) = self.reconfigure_drm_output(dev, crtc, mode, p) {
                        errors.push(format!("{}: {e}", p.name));
                    }
                }
                None => {
                    if let Err(e) = self.enable_drm_output(dev, conn, mode, p) {
                        errors.push(format!("{}: {e}", p.name));
                    }
                }
            }
        }

        // 5. Now that the remaining outputs are up, migrate workspaces off the disabled ones.
        for name in to_disable {
            self.poise.disable_head(&name);
        }
        self.poise.scene.damage.mark_full();
        self.mark_all_outputs_dirty();
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }

    fn reconfigure_drm_output(
        &mut self,
        dev: libc::dev_t,
        crtc: crtc::Handle,
        mode: Mode,
        p: &HeadPlan,
    ) -> Result<(), String> {
        let gpu = self.gpus.get_mut(&dev).ok_or("gpu gone")?;
        let presenter = gpu.outputs.get_mut(&crtc).ok_or("presenter gone")?;
        if presenter.mode != mode {
            presenter.update_mode(mode, p.scale as f32)?;
        }
        presenter.scale = p.scale as f32;
        presenter.set_transform(p.transform);
        if presenter.surface.vrr_enabled() != p.adaptive_sync {
            presenter
                .surface
                .use_vrr(p.adaptive_sync)
                .map_err(|e| format!("adaptive sync: {e}"))?;
        }
        presenter.needs_redraw = true;
        self.poise.reconfigure_head(p);
        Ok(())
    }

    fn enable_drm_output(
        &mut self,
        dev: libc::dev_t,
        conn: connector::Handle,
        mode: Mode,
        p: &HeadPlan,
    ) -> Result<(), String> {
        let gpu = self.gpus.get_mut(&dev).ok_or("gpu gone")?;
        let res_handles = gpu
            .drm
            .resource_handles()
            .map_err(|e| format!("resource handles: {e}"))?;
        let info = gpu
            .drm
            .get_connector(conn, false)
            .map_err(|e| format!("connector: {e}"))?;
        // Connectors that come up together (eDP + external at startup) must not both take the first
        // free CRTC: each output enters `gpu.outputs` below before the next one is enabled.
        let used: HashSet<crtc::Handle> = gpu.outputs.keys().copied().collect();
        let crtc_handle = info
            .encoders()
            .iter()
            .find_map(|&enc_handle| {
                let enc = gpu.drm.get_encoder(enc_handle).ok()?;
                res_handles
                    .filter_crtcs(enc.possible_crtcs())
                    .into_iter()
                    .find(|c| !used.contains(c))
            })
            .ok_or("no free compatible CRTC")?;
        let surface = gpu
            .drm
            .create_surface(crtc_handle, mode, &[conn])
            .map_err(|e| format!("create surface: {e}"))?;
        if p.adaptive_sync {
            surface
                .use_vrr(true)
                .map_err(|e| format!("adaptive sync: {e}"))?;
        }
        let gamma_size = gpu
            .drm
            .get_crtc(crtc_handle)
            .map_or(0, |c| c.gamma_length());
        let cursor_size = (gpu.drm.cursor_size().w, gpu.drm.cursor_size().h);
        let import_node = gpu.render_node.or(Some(gpu.node));
        let gbm = gpu.gbm.clone();
        let renderer_formats = gpu.renderer_formats.clone();
        let cfg = self.poise.output_mgmt.heads.get(&p.name).and_then(|h| {
            self.poise
                .config
                .output_config_for(&h.name, &h.identifier())
        });
        let direct_scanout = cfg.as_ref().is_none_or(|c| c.direct_scanout);
        let hw_cursor = cfg.as_ref().is_none_or(|c| c.hardware_cursor);
        let hdr_requested = cfg.as_ref().and_then(|c| c.hdr).unwrap_or(false);
        let sdr_brightness = cfg.as_ref().and_then(|c| c.sdr_brightness).unwrap_or(203.0);
        let mut hdr_state = ConnectorHdrState::probe(&gpu.drm, conn);
        let prefer_10bit = hdr_requested && hdr_state.caps.supports_hdr10();

        // Placeholder id until the head is enabled below (the presenter needs one up front).
        let mut presenter = KmsOutputPresenter::new(
            surface,
            crtc_handle,
            conn,
            mode,
            poise_wm::OutputId(0),
            p.name.clone(),
            p.scale as f32,
            direct_scanout,
            hw_cursor,
            gbm,
            import_node,
            &renderer_formats,
            cursor_size,
            prefer_10bit,
        );
        if p.transform != OutputTransform::Normal {
            presenter.test_transform(p.transform)?;
            presenter.set_transform(p.transform);
        }
        let target_color = if prefer_10bit {
            ColorDescription::hdr10_bt2020_pq(1000.0, sdr_brightness)
        } else {
            ColorDescription::srgb()
        };
        let hdr_active = hdr_state.apply(&gpu.drm, conn, &p.name, &target_color);
        presenter.hdr = hdr_state;
        if let Some(h) = self.poise.output_mgmt.heads.get_mut(&p.name) {
            h.caps.gamma_size = gamma_size;
        }
        let output_id = self
            .poise
            .enable_head(p)
            .ok_or("head vanished while enabling")?;
        presenter.output_id = output_id;
        if hdr_active {
            self.poise
                .set_output_color_description(output_id, target_color);
        }
        info!(
            output = %p.name,
            w = p.mode.width,
            h = p.mode.height,
            refresh_mhz = p.mode.refresh_mhz,
            scale = p.scale,
            transform = p.transform.sway_name(),
            x = p.position.0,
            y = p.position.1,
            "enabled DRM output"
        );
        if let Some(gpu) = self.gpus.get_mut(&dev) {
            gpu.connector_to_crtc.insert(conn, crtc_handle);
            gpu.outputs.insert(crtc_handle, presenter);
        }
        Ok(())
    }

    /// Write queued `wlr-gamma-control` ramps to the CRTCs (KMS `GAMMA_LUT` via the gamma ioctl).
    fn apply_pending_gamma(&mut self) {
        for change in std::mem::take(&mut self.poise.output_mgmt.pending_gamma) {
            match change.table {
                Some(t) => {
                    self.gamma_tables.insert(change.output, t);
                }
                None => {
                    self.gamma_tables.remove(&change.output);
                }
            }
            if let Err(err) = self.write_gamma(change.output) {
                warn!(output = change.output.0, "gamma update failed: {err}");
                if let Some(control) = self.poise.output_mgmt.gamma_controls.remove(&change.output)
                {
                    control.failed();
                }
            }
        }
    }

    fn write_gamma(&self, output: poise_wm::OutputId) -> Result<(), String> {
        let (gpu, crtc) = self
            .gpus
            .values()
            .find_map(|g| {
                g.outputs
                    .iter()
                    .find(|(_, p)| p.output_id == output)
                    .map(|(c, _)| (g, *c))
            })
            .ok_or("output not lit")?;
        let size = gpu
            .drm
            .get_crtc(crtc)
            .map_err(|e| e.to_string())?
            .gamma_length() as usize;
        if size == 0 {
            return Err("CRTC has no gamma LUT".to_string());
        }
        let table = match self.gamma_tables.get(&output) {
            Some(t) if t.len() == size * 3 => t.clone(),
            Some(t) => {
                return Err(format!(
                    "ramp has {} entries, CRTC wants {}",
                    t.len(),
                    size * 3
                ));
            }
            None => identity_gamma(size),
        };
        let (r, rest) = table.split_at(size);
        let (g, b) = rest.split_at(size);
        gpu.drm.set_gamma(crtc, r, g, b).map_err(|e| e.to_string())
    }

    fn on_pause_session(&mut self) {
        info!("libseat paused session (VT switched away or suspending); dropping DRM master");
        self.session_active = false;
        self.session_pauses += 1;
        self.poise.release_held_keys();
        self.paused_at = Some(Instant::now());
        self.emergency.reset();
        self.libinput.suspend();
        for gpu in self.gpus.values_mut() {
            gpu.drm.pause();
        }
    }

    fn on_activate_session(&mut self) {
        let paused_for_ms = self
            .paused_at
            .take()
            .map(|t| t.elapsed().as_millis() as u64);
        info!(
            ?paused_for_ms,
            "libseat activated session (VT switched back / resumed); regaining DRM master"
        );
        self.session_active = true;
        self.emergency.reset();
        self.last_tick = Instant::now();
        if let Err(err) = self.libinput.resume() {
            warn!("failed to resume libinput on VT activation: {err:?}");
        }
        let dev_ids: Vec<libc::dev_t> = self.gpus.keys().copied().collect();
        for dev_id in &dev_ids {
            if let Some(gpu) = self.gpus.get_mut(dev_id) {
                if let Err(err) = gpu.drm.activate(true) {
                    warn!(?dev_id, "failed to reactivate DRM device: {err}");
                }
                for presenter in gpu.outputs.values_mut() {
                    presenter.reset_after_vt_switch();
                }
            }
            self.scan_gpu_connectors(*dev_id);
        }
        let with_gamma: Vec<poise_wm::OutputId> = self.gamma_tables.keys().copied().collect();
        for oid in with_gamma {
            if let Err(err) = self.write_gamma(oid) {
                warn!(
                    output = oid.0,
                    "re-applying gamma after VT switch failed: {err}"
                );
            }
        }
        self.poise.scene.damage.mark_full();
        self.render_all_outputs();
    }

    fn handle_drm_event(&mut self, dev_id: libc::dev_t, event: DrmEvent) {
        match event {
            DrmEvent::VBlank(crtc_handle) => {
                let mut should_render = false;
                if let Some(gpu) = self.gpus.get_mut(&dev_id)
                    && let Some(presenter) = gpu.outputs.get_mut(&crtc_handle)
                {
                    presenter.on_vblank();
                    should_render = presenter.needs_redraw;
                }
                if self.poise.is_session_locked() {
                    self.poise.confirm_session_lock_presented();
                }
                self.poise.send_frame_callbacks();
                self.poise.send_presentation_feedback();
                if should_render && self.session_active {
                    self.render_single_output(dev_id, crtc_handle);
                }
            }
            DrmEvent::Error(err) => {
                // Usually a GPU reset or a device that went away under us. Never block on it:
                // log, and let the flip watchdog in `tick_frame` recover outputs whose flip
                // completion was lost.
                self.drm_errors += 1;
                error!(
                    ?dev_id,
                    total_errors = self.drm_errors,
                    "DRM device event error (GPU reset or device lost?): {err}"
                );
                if let Some(gpu) = self.gpus.get_mut(&dev_id) {
                    for presenter in gpu.outputs.values_mut() {
                        presenter.needs_redraw = true;
                    }
                }
            }
        }
    }

    fn handle_libinput_event(&mut self, event: SmithayInputEvent<LibinputInputBackend>) {
        if !self.session_active {
            return;
        }
        match event {
            SmithayInputEvent::Keyboard { event } => {
                let evdev = event.key_code().raw().saturating_sub(8);
                let pressed = event.state() == smithay::backend::input::KeyState::Pressed;
                if self.emergency.feed(evdev, pressed) {
                    if self.poise.is_session_locked() {
                        warn!(
                            "emergency exit chord ignored while the session is locked \
                             (switch VT and kill poise instead)"
                        );
                    } else {
                        error!("emergency exit chord (Ctrl+Alt+Shift+Escape) pressed; exiting");
                        safety::request_shutdown();
                        self.poise.running = false;
                        return;
                    }
                }
                self.poise
                    .forward_key(event.key_code(), event.state(), event.time_msec());
                if let Some(vt) = self.poise.pending_vt_switch.take()
                    && let Err(err) = self.session.change_vt(vt)
                {
                    warn!(vt, "libseat change_vt failed: {err}");
                }
            }
            SmithayInputEvent::PointerMotion { event } => {
                let before = self.poise.pointer_pos;
                self.poise.forward_relative_pointer_motion(
                    event.delta_x(),
                    event.delta_y(),
                    event.delta_x_unaccel(),
                    event.delta_y_unaccel(),
                    event.time(),
                );
                // A locked pointer does not move: leave the cursor plane alone so games polling
                // at 1 kHz do not force a redraw per mouse event.
                if self.poise.pointer_pos != before {
                    self.mark_all_outputs_dirty();
                }
            }
            SmithayInputEvent::GestureSwipeBegin { event } => {
                self.poise
                    .gesture_swipe_begin(event.fingers(), event.time_msec());
            }
            SmithayInputEvent::GestureSwipeUpdate { event } => {
                self.poise.gesture_swipe_update(
                    event.delta_x(),
                    event.delta_y(),
                    event.time_msec(),
                );
            }
            SmithayInputEvent::GestureSwipeEnd { event } => {
                self.poise
                    .gesture_swipe_end(event.cancelled(), event.time_msec());
            }
            SmithayInputEvent::GesturePinchBegin { event } => {
                self.poise
                    .gesture_pinch_begin(event.fingers(), event.time_msec());
            }
            SmithayInputEvent::GesturePinchUpdate { event } => {
                self.poise.gesture_pinch_update(
                    event.delta_x(),
                    event.delta_y(),
                    event.scale(),
                    event.rotation(),
                    event.time_msec(),
                );
            }
            SmithayInputEvent::GesturePinchEnd { event } => {
                self.poise
                    .gesture_pinch_end(event.cancelled(), event.time_msec());
            }
            SmithayInputEvent::GestureHoldBegin { event } => {
                self.poise
                    .gesture_hold_begin(event.fingers(), event.time_msec());
            }
            SmithayInputEvent::GestureHoldEnd { event } => {
                self.poise
                    .gesture_hold_end(event.cancelled(), event.time_msec());
            }
            SmithayInputEvent::PointerMotionAbsolute { event } => {
                let bounds = self
                    .poise
                    .wm
                    .total_output_bounds()
                    .unwrap_or_else(|| self.poise.output_rect());
                let x = bounds.x + event.x_transformed(bounds.w.round().max(1.0) as i32) as f32;
                let y = bounds.y + event.y_transformed(bounds.h.round().max(1.0) as i32) as f32;
                self.poise
                    .forward_pointer_motion(Point::new(x, y), event.time_msec());
                self.mark_all_outputs_dirty();
            }
            SmithayInputEvent::PointerButton { event } => {
                self.poise.forward_pointer_button(
                    event.button_code(),
                    event.state() == ButtonState::Pressed,
                    event.time_msec(),
                );
            }
            SmithayInputEvent::PointerAxis { event } => {
                let source = event.source();
                let factor = if source == AxisSource::Finger {
                    self.poise.config.input.touchpad.scroll_factor
                } else {
                    1.0
                };
                let mut frame = AxisFrame::new(event.time_msec()).source(source);
                for axis in [Axis::Horizontal, Axis::Vertical] {
                    if let Some(amount) = event.amount(axis) {
                        frame = frame.value(axis, amount * factor);
                    }
                    if let Some(v120) = event.amount_v120(axis) {
                        frame = frame.v120(axis, v120 as i32);
                    }
                    if source == AxisSource::Finger && event.amount(axis) == Some(0.0) {
                        frame = frame.stop(axis);
                    }
                }
                self.poise.forward_pointer_axis(frame);
            }
            SmithayInputEvent::SwitchToggle { event } => {
                if let Some(Switch::Lid) = SwitchToggleEvent::switch(&event) {
                    let trigger = match SwitchToggleEvent::state(&event) {
                        SwitchState::On => "lid:on",
                        SwitchState::Off => "lid:off",
                    };
                    info!(trigger, "lid switch toggled");
                    self.poise.handle_switch_trigger(trigger);
                }
            }
            SmithayInputEvent::DeviceAdded { mut device } => {
                debug!(device = %device.name(), "libinput device added");
                configure_libinput_device(&mut device, &self.poise.config.input);
                self.input_devices.push(device);
            }
            SmithayInputEvent::DeviceRemoved { device } => {
                debug!(device = %device.name(), "libinput device removed");
                self.input_devices.retain(|d| *d != device);
            }
            _ => {}
        }
    }

    fn mark_all_outputs_dirty(&mut self) {
        for gpu in self.gpus.values_mut() {
            for presenter in gpu.outputs.values_mut() {
                presenter.needs_redraw = true;
            }
        }
    }

    fn upload_pending_textures(&mut self) {
        let Some(primary_id) = self.primary_gpu_id else {
            return;
        };
        let Some(gpu) = self.gpus.get_mut(&primary_id) else {
            return;
        };
        flush_pending_buffer_uploads(&mut gpu.renderer, &mut self.poise);
    }

    fn tick_frame(&mut self) {
        if !self.session_active {
            return;
        }
        self.recover_lost_flips();
        self.log_health_periodically();
        // Apply pending DPMS output power toggles from `output * power off|on`.
        if !self.poise.pending_output_power.is_empty() {
            let changes = std::mem::take(&mut self.poise.pending_output_power);
            for (oid, power) in changes {
                for gpu in self.gpus.values_mut() {
                    for presenter in gpu.outputs.values_mut() {
                        if presenter.output_id == oid {
                            presenter.powered = power;
                            if power {
                                presenter.needs_redraw = true;
                            }
                        }
                    }
                }
            }
        }

        // Re-apply libinput settings (tap, natural scroll, accel...) after a config reload.
        let generation = self.poise.input_protocols.input_config_generation;
        if generation != self.applied_input_generation {
            self.applied_input_generation = generation;
            for device in &mut self.input_devices {
                configure_libinput_device(device, &self.poise.config.input);
            }
            info!(
                devices = self.input_devices.len(),
                "libinput devices re-configured"
            );
        }
        if !self.poise.output_mgmt.pending.is_empty()
            || !self.poise.output_mgmt.pending_gamma.is_empty()
        {
            self.process_output_requests();
        }

        // Scripted pointer motion (`seat - cursor move|set`), handled exactly like libinput motion:
        // outputs are marked dirty directly, without scene damage or `cursor_dirty`.
        for target in std::mem::take(&mut self.poise.pending_pointer_warps) {
            let before = self.poise.pointer_pos;
            let now = self.poise.now_ms() as u32;
            self.poise.forward_pointer_motion_unconstrained(target, now);
            if self.poise.pointer_pos != before {
                self.mark_all_outputs_dirty();
            }
        }

        let dt = self.last_tick.elapsed().as_secs_f32().min(0.05);
        self.last_tick = Instant::now();
        self.poise.sync_scene(dt);
        self.upload_pending_textures();
        if let Some(gpu) = self.primary_gpu_id.and_then(|id| self.gpus.get_mut(&id)) {
            service_captures(
                &mut self.poise,
                &mut gpu.renderer,
                &mut gpu.gles_backend,
                CaptureTextures::State,
            );
        }

        if self.poise.scene.damage.is_dirty()
            || self.poise.cursor_dirty
            || self.poise.is_session_locked()
        {
            self.poise.cursor_dirty = false;
            self.mark_all_outputs_dirty();
        }
        // Input (pointer motion, button state) marks outputs dirty without scene damage. Nothing
        // else renders an idle output: VBlank only arrives after a flip, so without this the
        // screen froze after the first frame. `render_and_present` defers while a flip is pending.
        if self.any_output_needs_redraw() {
            self.render_all_outputs();
        }
    }

    fn any_output_needs_redraw(&self) -> bool {
        self.gpus.values().any(|gpu| {
            gpu.outputs
                .values()
                .any(|presenter| presenter.needs_redraw && presenter.powered)
        })
    }

    fn render_all_outputs(&mut self) {
        let targets: Vec<(libc::dev_t, crtc::Handle)> = self
            .gpus
            .iter()
            .flat_map(|(&dev_id, gpu)| gpu.outputs.keys().map(move |&crtc| (dev_id, crtc)))
            .collect();
        for (dev_id, crtc) in targets {
            self.render_single_output(dev_id, crtc);
        }
        self.poise.scene.damage.clear();
    }

    fn render_single_output(&mut self, dev_id: libc::dev_t, crtc: crtc::Handle) {
        // A commit drops the surface's previous texture and queues the new buffer. VBlank renders
        // between two ticks, so without this it drew the window as an empty placeholder.
        self.upload_pending_textures();
        let Some(gpu) = self.gpus.get_mut(&dev_id) else {
            return;
        };
        let Some(presenter) = gpu.outputs.get_mut(&crtc) else {
            return;
        };
        if !presenter.needs_redraw || !presenter.powered {
            return;
        }
        let started = Instant::now();
        let result =
            presenter.render_and_present(&mut self.poise, &mut gpu.renderer, &mut gpu.gles_backend);
        let elapsed = started.elapsed();
        presenter.stats.record_frame_time(elapsed);
        let frame_us = elapsed.as_micros().min(u128::from(u64::MAX)) as u64;
        match result {
            Ok(scanout::PresentOutcome::DirectScanout { .. }) => {
                self.poise.telemetry.record_frame(frame_us, true);
            }
            Ok(scanout::PresentOutcome::Composited { .. }) => {
                self.poise.telemetry.record_frame(frame_us, false);
            }
            Ok(scanout::PresentOutcome::WaitingVBlank) => {}
            Err(err) => {
                if presenter.stats.record_present_error() {
                    warn!(
                        output = %presenter.name,
                        total_errors = presenter.stats.present_errors,
                        "KMS frame present failed: {err}"
                    );
                }
            }
        }
    }

    /// Flip watchdog: a page flip whose VBlank never arrived (GPU hang/reset, lost event after
    /// resume) would otherwise freeze that output forever. Reset it and log.
    fn recover_lost_flips(&mut self) {
        let now = Instant::now();
        for gpu in self.gpus.values_mut() {
            for presenter in gpu.outputs.values_mut() {
                if presenter.recover_if_flip_lost(now) {
                    error!(
                        output = %presenter.name,
                        flip_timeouts = presenter.stats.flip_timeouts,
                        "page flip never completed (missed vblank / GPU hang?); reset KMS state"
                    );
                }
            }
        }
    }

    /// Every 30 s, log a one-line health summary per output (info when anything went wrong).
    fn log_health_periodically(&mut self) {
        if self.last_health_log.elapsed() < Duration::from_secs(30) {
            return;
        }
        self.last_health_log = Instant::now();
        for gpu in self.gpus.values() {
            for p in gpu.outputs.values() {
                let s = &p.stats;
                let line = format!(
                    "frames={} direct={} vblanks={} missed={} timeouts={} errors={} \
                     avg_ms={:.2} max_ms={:.2}",
                    s.frames_presented,
                    s.direct_scanout_frames,
                    s.vblanks,
                    s.missed_vblanks,
                    s.flip_timeouts,
                    s.present_errors,
                    s.avg_frame_ms,
                    s.max_frame_ms
                );
                if s.flip_timeouts > 0 || s.present_errors > 0 {
                    info!(output = %p.name, "output health: {line}");
                } else {
                    debug!(output = %p.name, "output health: {line}");
                }
            }
        }
    }
}

fn configure_libinput_device(device: &mut libinput_rs::Device, cfg: &poise_config::InputConfig) {
    let is_touchpad = device.config_tap_finger_count() > 0;
    if is_touchpad {
        let _ = device.config_tap_set_enabled(cfg.touchpad.tap);
        let _ = device.config_dwt_set_enabled(cfg.touchpad.dwt);
        let _ = device.config_scroll_set_natural_scroll_enabled(cfg.touchpad.natural_scroll);
        let _ = device.config_middle_emulation_set_enabled(cfg.touchpad.middle_emulation);
        let _ = device.config_accel_set_speed(cfg.touchpad.pointer_accel);
        let prof = match cfg.touchpad.accel_profile {
            AccelProfile::Flat => libinput_rs::AccelProfile::Flat,
            AccelProfile::Adaptive => libinput_rs::AccelProfile::Adaptive,
        };
        let _ = device.config_accel_set_profile(prof);
        if cfg.touchpad.click_method == "clickfinger" {
            let _ = device.config_click_set_method(libinput_rs::ClickMethod::Clickfinger);
        }
        let _ = device.config_scroll_set_method(libinput_rs::ScrollMethod::TwoFinger);
    } else if device.has_capability(libinput_rs::DeviceCapability::Pointer) {
        let _ = device.config_scroll_set_natural_scroll_enabled(cfg.pointer.natural_scroll);
        let _ = device.config_accel_set_speed(cfg.pointer.pointer_accel);
        let prof = match cfg.pointer.accel_profile {
            AccelProfile::Flat => libinput_rs::AccelProfile::Flat,
            AccelProfile::Adaptive => libinput_rs::AccelProfile::Adaptive,
        };
        let _ = device.config_accel_set_profile(prof);
    }
}

fn identity_gamma(size: usize) -> Vec<u16> {
    let ramp: Vec<u16> = (0..size)
        .map(|i| ((i * 0xffff) / (size.max(2) - 1)) as u16)
        .collect();
    let mut t = Vec::with_capacity(size * 3);
    for _ in 0..3 {
        t.extend_from_slice(&ramp);
    }
    t
}

/// Read a connector property's raw value by name.
fn connector_property(drm: &DrmDevice, conn: connector::Handle, name: &str) -> Option<u64> {
    let props = drm.get_properties(conn).ok()?;
    let (handles, values) = props.as_props_and_values();
    handles.iter().zip(values).find_map(|(h, v)| {
        let info = drm.get_property(*h).ok()?;
        (info.name().to_str().ok()? == name).then_some(*v)
    })
}

/// Build the head description of a newly connected connector (modes, EDID identity, caps).
fn describe_connector(
    drm: &DrmDevice,
    res: &ResourceHandles,
    conn: connector::Handle,
    info: &connector::Info,
    name: &str,
) -> HeadInfo {
    let mut modes: Vec<OutputModeInfo> = Vec::new();
    for m in info.modes() {
        let c = ModeCandidate::from_drm_mode(m);
        let mi = OutputModeInfo {
            width: c.width,
            height: c.height,
            refresh_mhz: c.refresh_mhz,
            preferred: c.preferred,
        };
        if !modes.iter().any(|x| {
            x.width == mi.width && x.height == mi.height && x.refresh_mhz == mi.refresh_mhz
        }) {
            modes.push(mi);
        }
    }
    let candidates: Vec<ModeCandidate> = info
        .modes()
        .iter()
        .map(ModeCandidate::from_drm_mode)
        .collect();
    let preferred = select_mode_index(&candidates, None).map(|i| candidates[i]);
    let phys_mm = info.size().unwrap_or((0, 0));
    let auto_scale = preferred.map_or(1.0, |p| {
        f64::from(resolve_output_scale((p.width, p.height), phys_mm, None))
    });

    let edid = connector_property(drm, conn, "EDID")
        .filter(|&blob| blob != 0)
        .and_then(|blob| drm.get_property_blob(blob).ok())
        .and_then(|bytes| edid::parse_edid(&bytes))
        .unwrap_or_default();

    let crtcs: Vec<crtc::Handle> = info
        .encoders()
        .iter()
        .filter_map(|&e| drm.get_encoder(e).ok())
        .flat_map(|enc| res.filter_crtcs(enc.possible_crtcs()))
        .collect();
    let rotation = crtcs.iter().any(|c| {
        drm.planes(c).is_ok_and(|planes| {
            planes.primary.iter().any(|p| {
                drm.get_properties(p.handle).is_ok_and(|props| {
                    props.as_props_and_values().0.iter().any(|h| {
                        drm.get_property(*h)
                            .is_ok_and(|i| i.name().to_str() == Ok("rotation"))
                    })
                })
            })
        })
    });
    let gamma_size = crtcs
        .first()
        .and_then(|c| drm.get_crtc(*c).ok())
        .map_or(0, |c| c.gamma_length());
    let vrr_capable = connector_property(drm, conn, "vrr_capable") == Some(1);

    HeadInfo {
        name: name.to_string(),
        make: if edid.make.is_empty() {
            "Unknown".to_string()
        } else {
            edid.make
        },
        model: if edid.model.is_empty() {
            name.to_string()
        } else {
            edid.model
        },
        serial: edid.serial,
        physical_mm: (phys_mm.0 as i32, phys_mm.1 as i32),
        modes,
        current_mode: None,
        enabled: false,
        position: (0, 0),
        transform: OutputTransform::Normal,
        scale: auto_scale,
        adaptive_sync: false,
        auto_scale,
        output_id: None,
        caps: HeadCaps {
            custom_modes: false,
            mode_changes: true,
            transforms: if rotation {
                HeadCaps::ALL_TRANSFORMS
            } else {
                HeadCaps::NORMAL_ONLY
            },
            adaptive_sync: vrr_capable,
            gamma_size,
        },
        order: 0,
    }
}
