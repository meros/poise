//! Bare-metal Linux DRM/KMS + `udev` + `libinput` + `libseat` compositor backend.
//!
//! Features:
//! - Multi-output hotplug (`UdevBackend` + DRM connector/CRTC dynamic allocation)
//! - Mode selection & `wp-fractional-scale-v1` HiDPI fractional scaling
//! - Session lifecycle & VT switching (`LibSeatSession` pause/activate + `Ctrl+Alt+F1..F12`)
//! - Zero-copy atomic KMS Direct Scanout + dedicated Hardware Cursor planes via `poise-render`
//! - `zwp-linux-dmabuf-v1` (with `TrancheFlags::Scanout` feedback), `linux-drm-syncobj-v1`,
//!   and `ext-session-lock-v1`.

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
use poise_math::Point;
use poise_render::gles::GlesRenderBackend;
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
use smithay::reexports::drm::control::{Device as ControlDevice, connector, crtc};
use smithay::reexports::input::{self as libinput_rs, Libinput};
use smithay::reexports::rustix::fs::OFlags;
use smithay::reexports::wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_feedback_v1::TrancheFlags;
use smithay::reexports::wayland_server::{Display, ListeningSocket};
use smithay::utils::DeviceFd;
use smithay::wayland::dmabuf::DmabufFeedbackBuilder;
use serde_json::json;
use tracing::{debug, error, info, warn};

use crate::ai_ipc::{AiIpcServer, default_ai_socket_for_ipc, poll_ai_ipc};
use crate::drm::health::EmergencyChord;
use crate::drm::output::{
    ModeCandidate, compute_output_positions, connector_name, mode_refresh_mhz,
    resolve_output_scale, select_mode_index,
};
use crate::drm::scanout::KmsOutputPresenter;
use crate::headless::poll_ipc_full;
use crate::ipc::IpcServer;
use crate::nested::flush_pending_buffer_uploads;
use crate::protocols::screencopy::{CaptureTextures, service_captures};
use crate::safety;
use crate::state::{PoiseClientState, PoiseState};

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
    notifier_token: RegistrationToken,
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
        for presenter in gpu.outputs.into_values() {
            self.poise.remove_managed_output(presenter.output_id);
        }
        if self.primary_gpu_id == Some(dev_id) {
            self.primary_gpu_id = self.gpus.keys().next().copied();
        }
        self.relayout_all_outputs();
        info!(?dev_id, "removed DRM GPU device");
    }

    /// Scan all connectors on `dev_id` for hotplug additions and removals.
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
        let mut to_add = Vec::new();

        for &conn_handle in res_handles.connectors() {
            let Ok(info) = gpu.drm.get_connector(conn_handle, true) else {
                continue;
            };
            if info.state() == connector::State::Connected {
                connected_now.insert(conn_handle);
                if !gpu.connector_to_crtc.contains_key(&conn_handle) {
                    to_add.push((conn_handle, info));
                }
            }
        }

        // 1. Remove disconnected connectors cleanly.
        let disconnected: Vec<connector::Handle> = gpu
            .connector_to_crtc
            .keys()
            .copied()
            .filter(|c| !connected_now.contains(c))
            .collect();
        let mut removed_output_ids = Vec::new();
        for conn in disconnected {
            if let Some(crtc_handle) = gpu.connector_to_crtc.remove(&conn)
                && let Some(presenter) = gpu.outputs.remove(&crtc_handle)
            {
                let _ = presenter.surface.clear();
                info!(output = %presenter.name, "hot-unplugged DRM connector");
                removed_output_ids.push(presenter.output_id);
            }
        }

        // 2. Attach newly connected connectors to available CRTCs.
        let cursor_size = (gpu.drm.cursor_size().w, gpu.drm.cursor_size().h);
        let import_node = gpu.render_node.or(Some(gpu.node));
        let mut added_outputs = Vec::new();
        // CRTCs claimed earlier in this same scan, see below.
        let mut claimed_crtcs: HashSet<crtc::Handle> = HashSet::new();

        for (conn_handle, info) in to_add {
            let name = connector_name(&info);
            let out_cfg = self.poise.config.output_config(&name).cloned();
            if out_cfg.as_ref().is_some_and(|c| !c.enabled) {
                info!(output = %name, "skipping connector disabled in config");
                continue;
            }

            let modes = info.modes();
            let candidates: Vec<ModeCandidate> =
                modes.iter().map(ModeCandidate::from_drm_mode).collect();
            let Some(mode_idx) = select_mode_index(&candidates, out_cfg.as_ref()) else {
                warn!(output = %name, "connected output reported no usable DRM modes");
                continue;
            };
            let chosen_mode = modes[mode_idx];
            let (phys_w, phys_h) = chosen_mode.size();
            let refresh_mhz = mode_refresh_mhz(&chosen_mode) as i32;
            let phys_mm = info.size().unwrap_or((0, 0));
            let scale = resolve_output_scale(
                (u32::from(phys_w), u32::from(phys_h)),
                phys_mm,
                out_cfg.as_ref(),
            );

            // Find an unused CRTC compatible with one of this connector's encoders.
            // Include CRTCs claimed earlier in this same scan: connectors hotplugged together
            // (eDP + external at startup) must not both take the first free CRTC.
            let used_crtcs: HashSet<crtc::Handle> = gpu
                .outputs
                .keys()
                .copied()
                .chain(claimed_crtcs.iter().copied())
                .collect();
            let chosen_crtc = info.encoders().iter().find_map(|&enc_handle| {
                let enc = gpu.drm.get_encoder(enc_handle).ok()?;
                res_handles
                    .filter_crtcs(enc.possible_crtcs())
                    .into_iter()
                    .find(|c| !used_crtcs.contains(c))
            });
            let Some(crtc_handle) = chosen_crtc else {
                warn!(output = %name, "no free compatible CRTC available for connector");
                continue;
            };
            claimed_crtcs.insert(crtc_handle);

            let drm_surface = match gpu
                .drm
                .create_surface(crtc_handle, chosen_mode, &[conn_handle])
            {
                Ok(s) => s,
                Err(err) => {
                    warn!(output = %name, "failed to create DrmSurface: {err}");
                    continue;
                }
            };

            let direct_scanout = out_cfg.as_ref().is_none_or(|c| c.direct_scanout);
            let hw_cursor = out_cfg.as_ref().is_none_or(|c| c.hardware_cursor);

            added_outputs.push((
                conn_handle,
                crtc_handle,
                drm_surface,
                chosen_mode,
                name,
                u32::from(phys_w),
                u32::from(phys_h),
                refresh_mhz,
                (phys_mm.0 as i32, phys_mm.1 as i32),
                scale,
                direct_scanout,
                hw_cursor,
                gpu.gbm.clone(),
                gpu.renderer_formats.clone(),
            ));
        }

        // Release mutable borrow on `gpu` before updating `self.poise`.
        for oid in removed_output_ids {
            self.poise.remove_managed_output(oid);
        }

        for (
            conn_handle,
            crtc_handle,
            drm_surface,
            chosen_mode,
            name,
            phys_w,
            phys_h,
            refresh_mhz,
            phys_mm,
            scale,
            direct_scanout,
            hw_cursor,
            gbm,
            renderer_formats,
        ) in added_outputs
        {
            let output_id = self.poise.add_managed_output(
                &name,
                phys_w,
                phys_h,
                refresh_mhz,
                phys_mm,
                "Poise",
                &name,
                (0, 0),
                scale,
            );
            info!(
                output = %name,
                phys_w,
                phys_h,
                refresh_mhz,
                scale,
                direct_scanout,
                hw_cursor,
                "hotplugged DRM output"
            );
            let presenter = KmsOutputPresenter::new(
                drm_surface,
                crtc_handle,
                conn_handle,
                chosen_mode,
                output_id,
                name,
                scale,
                direct_scanout,
                hw_cursor,
                gbm,
                import_node,
                &renderer_formats,
                cursor_size,
            );
            if let Some(gpu) = self.gpus.get_mut(&dev_id) {
                gpu.connector_to_crtc.insert(conn_handle, crtc_handle);
                gpu.outputs.insert(crtc_handle, presenter);
            }
        }

        self.relayout_all_outputs();
    }

    /// Recompute global logical `(x, y)` output positions after hotplug/unplug or scale changes.
    fn relayout_all_outputs(&mut self) {
        let mut ordered: Vec<(poise_wm::OutputId, String, u32, u32, i32, f32)> = self
            .poise
            .outputs
            .values()
            .map(|o| {
                (
                    o.id,
                    o.name.clone(),
                    o.physical_size.0,
                    o.physical_size.1,
                    o.refresh_mhz,
                    o.scale,
                )
            })
            .collect();
        ordered.sort_by_key(|entry| entry.0.0);

        let descriptors: Vec<(String, u32, u32, f32)> = ordered
            .iter()
            .map(|(_, name, w, h, _, scale)| (name.clone(), *w, *h, *scale))
            .collect();
        let positions = compute_output_positions(&descriptors, &self.poise.config.outputs);

        for ((oid, _, pw, ph, refresh, scale), pos) in ordered.into_iter().zip(positions) {
            self.poise
                .update_managed_output(oid, pw, ph, refresh, pos, scale);
        }
        self.poise.scene.damage.mark_full();
    }

    fn on_pause_session(&mut self) {
        info!("libseat paused session (VT switched away or suspending); dropping DRM master");
        self.session_active = false;
        self.session_pauses += 1;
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
