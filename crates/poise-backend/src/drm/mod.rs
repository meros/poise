//! Bare-metal Linux DRM/KMS + `udev` + `libinput` + `libseat` compositor backend.
//!
//! Features:
//! - Single zero-poll `calloop` event loop shared via [`crate::runtime::SharedRuntime`]
//! - Multi-output hotplug (`UdevBackend` + DRM connector/CRTC dynamic allocation)
//! - Mode selection & `wp-fractional-scale-v1` HiDPI fractional scaling
//! - Session lifecycle & VT switching (`LibSeatSession` pause/activate + `Ctrl+Alt+F1..F12`)
//! - Zero-copy atomic KMS Direct Scanout + cursor-plane-only fast path via `poise-render`
//! - Real kernel VBlank timestamps, per-output frame callbacks & per-output damage queues
//! - `zwp-linux-dmabuf-v1` (with `TrancheFlags::Scanout` feedback), `linux-drm-syncobj-v1`,
//!   and `ext-session-lock-v1`.

pub mod backlight;
mod card_retry;
pub mod edid;
mod evenness;
pub mod fence_time;
pub mod gpu_restore;
pub mod hdr;
pub mod health;
mod hidden_release;
pub mod host_session;
mod late_draw;
mod libinput_config;
pub mod output;
pub mod power;
mod priority;
pub mod scanout;
mod stall;
mod stall_watch;
pub mod vrr;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use calloop::{LoopHandle, RegistrationToken};
use poise_math::{Point, Rect};
use poise_render::gles::{GlesRenderBackend, WallpaperWaker};
use poise_render::{RendererPreference, RendererSelectionReport, VulkanDevicePreference};
use serde_json::json;
use smithay::backend::allocator::dmabuf::AsDmabuf;
use smithay::backend::allocator::gbm::{GbmAllocator, GbmBufferFlags, GbmDevice};
use smithay::backend::allocator::{Allocator, Format as DrmFormat, Modifier};
use smithay::backend::drm::{
    DrmDevice, DrmDeviceFd, DrmEvent, DrmEventMetadata, DrmEventTime, DrmNode, NodeType,
};
use smithay::backend::egl::{EGLContext, EGLDisplay};
use smithay::backend::input::{
    AbsolutePositionEvent, Axis, ButtonState, Event as InputEventTrait, GestureBeginEvent,
    GestureEndEvent, GesturePinchUpdateEvent, GestureSwipeUpdateEvent,
    InputEvent as SmithayInputEvent, KeyState, KeyboardKeyEvent, PointerAxisEvent,
    PointerButtonEvent, PointerMotionEvent, ProximityState, Switch, SwitchState, SwitchToggleEvent,
    TabletToolButtonEvent, TabletToolEvent, TabletToolProximityEvent, TabletToolTipEvent,
    TabletToolTipState, TouchEvent,
};
use smithay::backend::libinput::{LibinputInputBackend, LibinputSessionInterface};
use smithay::backend::renderer::gles::{GlesRenderer, ffi};
use smithay::backend::renderer::{ImportDma, Renderer};
use smithay::backend::session::libseat::LibSeatSession;

use crate::drm::card_retry::Tried;
use crate::drm::host_session::{HostSession, SeatSession};
use crate::host::SeatSignal;
use crate::input_devices::{NewDevice, Scroll};
use smithay::backend::session::{Event as SessionEvent, Session};
use smithay::backend::udev::{self, UdevBackend, UdevEvent};
use smithay::reexports::drm::control::{Device as ControlDevice, Mode, ResourceHandles, connector, crtc};
use smithay::reexports::input::{self as libinput_rs, DeviceCapability, Libinput};
use smithay::reexports::rustix::fs::OFlags;
use smithay::reexports::wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_feedback_v1::TrancheFlags;
use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback;
use smithay::utils::DeviceFd;
use smithay::wayland::dmabuf::DmabufFeedbackBuilder;
use tracing::{debug, error, info, warn};

use crate::auto_renderer::Guard;
use crate::drm::backlight::NitsBacklight;
use crate::drm::gpu_restore::{GpuMemory, GpuRestore, Outcome, RESTORE_LIMIT, VulkanWaker};
use crate::drm::hdr::{ConnectorHdrState, DEFAULT_SDR_WHITE_NITS, DisplayHdr, PretendHdr};
use crate::drm::health::{EmergencyChord, FLIP_TIMEOUT};
use crate::drm::output::{
    ModeCandidate, connector_name, mode_refresh_mhz, mode_vblank, resolve_output_scale,
    select_mode_index,
};
use crate::drm::scanout::{KmsOutputPresenter, choose_swapchain_format};
use crate::host::Pretend;
use crate::keys::PhysicalKey;
use crate::nested::flush_pending_shm_uploads_gles;
use crate::outputs::{HeadCaps, HeadInfo, HeadPlan, Reread, TestMonitor, TestRefusal};
use crate::protocols::screencopy::{CaptureTextures, record_damage, service_captures};
use crate::renderer::{GlesScene, ScreenRenderer, VulkanScene, report_gles, start_vulkan};
use crate::runtime::{BackendLoopHooks, SharedRuntime, WaylandSocketSpec};
use crate::safety;
use crate::session_lock::LOCK_CONFIRM_TIMEOUT;
use crate::spring_clock::{SpringClock, refresh_before};
use crate::state::{PenAxes, PenEvent, PoiseState, ScreenDevice, ScreenInputKind};
use poise_types::{AdaptiveSync, OutputModeInfo, OutputTransform};

/// Animation tick pacing interval when springs are actively moving and no VBlank is pending.
const ANIMATION_TICK_INTERVAL: Duration = Duration::from_millis(8);
/// Conservative cursor bounding-box margin in logical pixels for multi-output cursor hit-testing.
const CURSOR_HIT_MARGIN: f32 = 128.0;
/// A dark output has no vblank. Who may draw there all the same, the lock and a window whose
/// picture is awaited, gets a frame callback this often.
const DARK_FRAME_INTERVAL: Duration = Duration::from_secs(1);
/// A frame this slow is logged with where its time went.
const SLOW_FRAME: Duration = Duration::from_millis(250);
/// A Vulkan renderer that fails is made again, but not when the last one failed this recently: then
/// GLES draws until Poise ends.
const VULKAN_RETRY_AFTER: Duration = Duration::from_secs(60);
/// At most one slow frame log per output in this time.
const SLOW_FRAME_LOG_INTERVAL: Duration = Duration::from_secs(10);

/// Configuration for running Poise on bare-metal Linux DRM/KMS + libinput + libseat.
#[derive(Debug, Clone)]
pub struct DrmConfig {
    pub wayland_socket: Option<String>,
    /// Control socket of `poise-host`, when that started Poise.
    pub host: Option<Arc<OwnedFd>>,
    pub ipc_socket: PathBuf,
    pub ai_socket: Option<PathBuf>,
    /// Makes the shell (`poise --shell`); none by default.
    pub shell: poise_shell::ShellFactory,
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
    /// GPU renderer preference (`auto`, `gles`, `vulkan`).
    pub renderer: RendererPreference,
}

impl Default for DrmConfig {
    fn default() -> Self {
        let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_string());
        // SAFETY: `getuid` is always safe and side-effect free.
        let uid = unsafe { libc::getuid() };
        Self {
            wayland_socket: None,
            host: None,
            ipc_socket: PathBuf::from(runtime)
                .join(format!("sway-ipc.{uid}.{}.sock", std::process::id())),
            ai_socket: None,
            shell: poise_shell::ShellFactory::default(),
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
    /// Allocates and renders: on the KMS file, or under `poise-host` on Poise's own render file.
    gbm: GbmDevice<DrmDeviceFd>,
    /// Under `poise-host`: `gbm` is on Poise's own file, and nothing but framebuffers goes on the
    /// shared KMS file (no GBM device there: its driver screen would outlive a killed Poise).
    split: bool,
    renderer: GlesRenderer,
    gles_backend: GlesRenderBackend,
    /// Draws the screens and captures when `auto` or `--renderer vulkan` leads to it. GLES
    /// stays ready to take over.
    vulkan: Option<Box<VulkanScene>>,
    /// Called when a wallpaper is ready to be drawn.
    wallpaper_waker: Option<WallpaperWaker>,
    renderer_formats: Vec<DrmFormat>,
    outputs: HashMap<crtc::Handle, KmsOutputPresenter>,
    connector_to_crtc: HashMap<connector::Handle, crtc::Handle>,
    /// Every connected connector (lit or not).
    connectors: HashMap<connector::Handle, ConnectorMeta>,
    notifier_token: RegistrationToken,
}

impl GpuDevice {
    /// What GL calls the GPU.
    fn gl_name(&mut self) -> String {
        gl_name(&mut self.renderer)
    }

    /// Starts Vulkan on this GPU when it is asked for, and has it draw into buffers made as the
    /// screens' are. Without it GLES draws, and the answer says why.
    fn start_vulkan(&mut self, requested: RendererPreference) -> RendererSelectionReport {
        self.vulkan = None;
        let gl_name = self.gl_name();
        let gl_is_software = is_software_gl(&gl_name);
        // Any other GPU could not read these buffers, or only by way of the CPU.
        let device = match self.render_node {
            // A virtual machine's card has a render node but no GPU behind it: nothing to look for.
            Some(_) if requested == RendererPreference::Auto && gl_is_software => {
                VulkanDevicePreference::Software
            }
            Some(node) => VulkanDevicePreference::RenderNode(node.dev_id()),
            None if gl_is_software => VulkanDevicePreference::Software,
            None => {
                let why = (requested != RendererPreference::Gles)
                    .then(|| "the GPU has no render node".to_string());
                if let Some(why) = &why {
                    warn!("Vulkan cannot draw here, using GLES: {why}");
                }
                return report_gles(requested, &gl_name, why);
            }
        };
        let (scene, mut report) = start_vulkan(requested, device);
        let Some(mut scene) = scene else {
            report.device_name = gl_name;
            return report;
        };
        if let Err(why) = self.prove_vulkan(&mut scene) {
            warn!("Vulkan cannot draw the screens, using GLES: {why}");
            return report_gles(requested, &gl_name, Some(why));
        }
        if let Some(waker) = &self.wallpaper_waker {
            scene.set_wallpaper_waker(waker.clone());
        }
        self.vulkan = Some(Box::new(scene));
        report
    }

    /// Draws into one buffer of every kind that a screen of this GPU may get.
    fn prove_vulkan(&self, scene: &mut VulkanScene) -> Result<(), String> {
        let formats = shared_formats(&self.renderer_formats, &scene.formats().1);
        let mut kinds = Vec::new();
        for crtc in self.drm.crtcs() {
            for plane in self.drm.planes(crtc).iter().flat_map(|p| &p.primary) {
                let plane: Vec<DrmFormat> = plane.formats.iter().copied().collect();
                for hdr in [false, true] {
                    let kind = choose_swapchain_format(&plane, &formats, hdr);
                    if !kinds.contains(&kind) {
                        kinds.push(kind);
                    }
                }
            }
        }
        let flags = GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT;
        let mut allocator = GbmAllocator::new(self.gbm.clone(), flags);
        for (fourcc, modifiers) in kinds {
            if modifiers.contains(&Modifier::Invalid) {
                return Err(format!(
                    "no layout of {fourcc} that Vulkan and the screen share"
                ));
            }
            let buffer = allocator
                .create_buffer(256, 256, fourcc, &modifiers)
                .map_err(|e| format!("no {fourcc} test buffer: {e}"))?;
            let dmabuf = buffer
                .export()
                .map_err(|e| format!("no dmabuf of a {fourcc} test buffer: {e}"))?;
            scene.prove(&dmabuf)?;
        }
        Ok(())
    }

    /// What a screen's buffers may be: GLES can draw into all of them, so that it can take over.
    fn screen_formats(&self) -> Vec<DrmFormat> {
        match &self.vulkan {
            Some(scene) => shared_formats(&self.renderer_formats, &scene.formats().1),
            None => self.renderer_formats.clone(),
        }
    }

    /// What clients may send, by the same rule.
    fn client_formats(&self) -> Vec<DrmFormat> {
        match &self.vulkan {
            Some(scene) => shared_formats(&self.renderer_formats, &scene.formats().0),
            None => self.renderer_formats.clone(),
        }
    }
}

fn shared_formats(a: &[DrmFormat], b: &[DrmFormat]) -> Vec<DrmFormat> {
    a.iter().filter(|f| b.contains(f)).copied().collect()
}

struct ConnectorMeta {
    name: String,
    modes: Vec<Mode>,
    /// The EDID says that the screen takes HDR10.
    hdr: Option<DisplayHdr>,
    backlight: Option<NitsBacklight>,
}

struct DrmRuntime {
    session: SeatSession,
    libinput: Libinput,
    gpus: HashMap<libc::dev_t, GpuDevice>,
    /// Every card that was opened, also one that could not be used.
    opened_cards: HashMap<libc::dev_t, PathBuf>,
    /// Cards that could not be opened when they were announced, and the timers of the next try.
    cards_to_retry: HashMap<libc::dev_t, RegistrationToken>,
    primary_gpu_id: Option<libc::dev_t>,
    loop_handle: LoopHandle<'static, PoiseState>,
    session_active: bool,
    /// Steps the scene's springs from refresh to refresh.
    springs: SpringClock,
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
    /// Each with its number in the state ([`PoiseState::input_device_added`]).
    input_devices: Vec<(libinput_rs::Device, u32)>,
    /// Those of them that are touchscreens or take pens, with the number the state knows them by.
    screen_devices: Vec<(libinput_rs::Device, ScreenInputKind, u32)>,
    applied_input_generation: u64,
    /// `state.keyboard_leds` generation last set on the libinput keyboards.
    applied_led_generation: u64,
    /// `DrmConfig::devices`, canonicalized. Empty: every card on the seat.
    device_allowlist: Vec<PathBuf>,
    /// Last gamma ramp per output, re-applied after VT switches.
    gamma_tables: HashMap<poise_types::OutputId, Vec<u16>>,
    /// `POISE_TEST_HDR`, only on a seat of its own.
    pretend_hdr: Option<PretendHdr>,
    /// Brings the primary GPU's memory back after a return, off the main loop. `None` without a
    /// second GL context: then a return draws directly, and may block.
    gpu_restore: Option<(GpuRestore, RegistrationToken)>,
    /// Frees the desktop's GPU memory while a lock at rest or dark screens hide it.
    hidden_release: hidden_release::HiddenRelease,
    /// The same for what only a lit screen needs: the screens' own buffers.
    dark_release: hidden_release::HiddenRelease,
    /// Notes what a slow frame waits for. Made with the first frame; `None` inside when it cannot.
    stall_watch: Option<Option<stall_watch::StallWatch>>,
    /// `POISE_TEST_LIGHT_FAILURES`: so many frames fail that would light a screen after its buffers
    /// were freed, as if there were no memory for new ones.
    test_light_failures: u32,
    /// What `--renderer` asks for.
    renderer: RendererPreference,
    /// The Vulkan device that `gpu_restore` brings back too.
    vulkan_waker: VulkanWaker,
    /// When Vulkan last failed while it drew, and how often it did.
    vulkan_failed_at: Option<Instant>,
    vulkan_failures: u64,
    /// Notes how Vulkan runs when `auto` chose it, for the next start.
    vulkan_guard: Option<Guard>,
    seat_name: String,
    /// `LIBSEAT_BACKEND=noop`: nobody else can take the seat, so the IPC test command
    /// `poise_test_session` may pause and resume the session.
    test_session_switches: bool,
    /// By port: monitors that only seem to be there (`poise_test_monitor`).
    test_monitors: HashMap<String, TestMonitor>,
    /// Not the first Poise under `poise-host`: the screens show the last one's frames, and are
    /// taken over as they are (no outputs turned off, no modeset when the mode is the same).
    takeover: Option<Takeover>,
}

/// What a Poise after the first under `poise-host` keeps from the last one.
#[derive(Debug, Default)]
struct Takeover {
    /// Outputs that were powered off, by connector name: they stay off.
    outputs_off: HashSet<String>,
}

struct DrmHooks {
    rt: Rc<RefCell<DrmRuntime>>,
    /// Run the config's `exec`/`exec_always` lines once the first frame is out.
    run_startup: bool,
    /// `--exec`, run with the startup lines.
    exec_on_start: Option<String>,
}

impl BackendLoopHooks for DrmHooks {
    fn answer_engine_commands(&mut self, state: &mut PoiseState) {
        if state.engine_commands.is_empty() {
            return;
        }
        let rt_ref = self.rt.borrow();
        let state_input_held = state.input_held;
        let state_dmabuf_imports = state.dmabuf_imports;
        let snapshot = || {
            // The primary GPU draws every output. Client textures are added by the IPC host,
            // which has the state. Computed only when a dump is asked for.
            let gpu_memory = rt_ref
                .primary_gpu_id
                .and_then(|id| rt_ref.gpus.get(&id))
                .map(|gpu| match &gpu.vulkan {
                    Some(scene) => {
                        let mut memory = scene.memory_json();
                        memory["gles_beside"] = json!(gpu.gles_backend.gpu_memory());
                        memory
                    }
                    None => json!({ "renderer": gpu.gles_backend.gpu_memory() }),
                });
            let extra = json!({
                "gpu_memory": gpu_memory,
                "dmabuf_imports": state_dmabuf_imports,
                "session_active": rt_ref.session_active,
                "session_pauses": rt_ref.session_pauses,
                "gpu_restoring": rt_ref.gpu_restoring(),
                "vulkan_failures": rt_ref.vulkan_failures,
                "input_held": state_input_held,
                "drm_errors": rt_ref.drm_errors,
                "ignored_secondary_gpus": rt_ref.ignored_secondary_gpus.len(),
                "vt_fd": safety::vt_fd(),
            });
            drm_debug_snapshot(&rt_ref.gpus, rt_ref.primary_gpu_id, &extra)
        };
        state.answer_engine_commands(None, Some(&snapshot));
    }

    /// The first frame is drawn before anything is started. It can take seconds (software
    /// rendering, a slow modeset), and nothing answers IPC meanwhile: a client started earlier,
    /// such as the `swaymsg -mt subscribe '[]'` in Home Manager's startup line, gives up on its
    /// reply after 3 s and its session ends with it. Sway, too, lights its outputs before it
    /// runs `exec`.
    fn on_start(&mut self, state: &mut PoiseState) {
        let start = Instant::now();
        self.rt.borrow_mut().post_dispatch(state);
        let ms = start.elapsed().as_millis();
        if self.rt.borrow().presenters().any(|p| p.power.lit()) {
            info!(ms, "first frame drawn; starting the session");
        } else {
            warn!(ms, "no screen shows a picture yet; starting the session");
        }
        state.start_systemd_session();
        if self.run_startup {
            state.run_startup_commands();
        } else {
            info!("skipping config exec/exec_always (--no-startup)");
        }
        // A Poise that the host started again finds its apps already running.
        if let Some(cmd) = self
            .exec_on_start
            .as_ref()
            .filter(|_| state.is_first_start())
        {
            state.spawn_command(cmd);
        }
    }

    fn post_dispatch(&mut self, state: &mut PoiseState) {
        self.rt.borrow_mut().post_dispatch(state);
    }

    fn on_quiet(&mut self) {
        let rt = &mut *self.rt.borrow_mut();
        // Work on the GPU now would wait for the helper.
        if rt.gpu_restore.as_ref().is_some_and(|(r, _)| r.is_busy()) {
            return;
        }
        for scene in rt.gpus.values_mut().filter_map(|g| g.vulkan.as_mut()) {
            scene.release_uploads();
        }
    }

    fn next_wakeup(&self, state: &PoiseState) -> Option<Duration> {
        self.rt.borrow().next_wakeup(state)
    }
}

/// Launch Poise on bare-metal hardware using Smithay DRM/KMS + `udev` + `libinput` + `libseat`.
pub fn run_drm(cfg: DrmConfig) -> Result<(), Box<dyn std::error::Error>> {
    let own_socket = || match &cfg.wayland_socket {
        Some(name) => WaylandSocketSpec::Named(name.clone()),
        None => WaylandSocketSpec::Auto {
            prefix: "wayland",
            range: 1..32,
        },
    };
    let shell = cfg.shell.make(&crate::runtime::shell_args(
        &cfg.ipc_socket,
        cfg.ai_socket.as_deref(),
    ));
    let wayland_spec = WaylandSocketSpec::host_or(
        cfg.host.as_ref(),
        shell.engine_config(),
        &Pretend::default(),
        own_socket,
    )?;
    // Under `poise-host --seat` the host holds the seat and its devices, so they outlive this
    // process; a Poise after the first takes over the screens as they are.
    let (session, session_notifier, takeover) = match &wayland_spec {
        WaylandSocketSpec::Host(host) => {
            let Some(seat) = &host.welcome.seat else {
                return Err("poise --drm under poise-host needs `poise-host --seat`".into());
            };
            if !seat.active {
                // The host starts the next Poise when the session is back.
                return Err("the session is not active; poise-host starts Poise on return".into());
            }
            let session = SeatSession::Host(HostSession::new(host.channel(), seat));
            let takeover = (host.welcome.generation > 1).then(|| Takeover {
                outputs_off: crate::host::outputs_off(&host.welcome)
                    .into_iter()
                    .collect(),
            });
            (session, None, takeover)
        }
        _ => {
            let (session, notifier) = LibSeatSession::new().map_err(|e| {
                format!("failed to open libseat session (is seatd/logind running?): {e}")
            })?;
            (SeatSession::Libseat(session), Some(notifier), None)
        }
    };
    let session_seat = session.seat();
    let seat_name = cfg.seat.clone().unwrap_or_else(|| session_seat.clone());
    info!(
        seat = %session_seat,
        udev_seat = %seat_name,
        hosted = session.host().is_some(),
        takeover = takeover.is_some(),
        "opened the seat session"
    );
    let device_allowlist = canonical_device_list(&cfg.devices)?;

    let udev_backend = UdevBackend::new(&seat_name)
        .map_err(|e| format!("failed to initialize udev DRM monitor: {e}"))?;

    let interface: LibinputSessionInterface<SeatSession> = session.clone().into();
    let libinput = if cfg.libinput {
        let mut libinput = Libinput::new_with_udev(interface);
        libinput
            .udev_assign_seat(&seat_name)
            .map_err(|()| format!("failed to assign libinput seat '{seat_name}'"))?;
        libinput
    } else {
        info!("libinput disabled (--no-libinput): no input devices are opened");
        Libinput::new_from_path(interface)
    };
    let libinput_backend = LibinputInputBackend::new(libinput.clone());

    let mut runtime = SharedRuntime::new(wayland_spec, &cfg.ipc_socket)?;
    let loop_handle = runtime.loop_handle.clone();

    let mut poise = PoiseState::new_bare_metal(
        runtime.display.handle(),
        loop_handle.clone(),
        shell,
        runtime.wayland_label.clone(),
    );
    // `seat - cursor move|set` goes through the same cursor fast-path as libinput motion.
    poise.defer_pointer_warps = true;
    // Before the screens light up below, so that a takeover needs no modeset.
    runtime.restore_outputs(&mut poise);

    let initial_devices: Vec<(libc::dev_t, PathBuf)> = udev_backend
        .device_list()
        .map(|(id, p)| (id, p.to_path_buf()))
        .collect();
    let preferred_primary = udev::primary_gpu(&seat_name).ok().flatten();

    let hosted = session.host().is_some();
    let drm_rt = Rc::new(RefCell::new(DrmRuntime {
        session,
        libinput,
        gpus: HashMap::new(),
        opened_cards: HashMap::new(),
        cards_to_retry: HashMap::new(),
        primary_gpu_id: None,
        loop_handle: loop_handle.clone(),
        session_active: true,
        springs: SpringClock::default(),
        emergency: EmergencyChord::default(),
        paused_at: None,
        session_pauses: 0,
        drm_errors: 0,
        ignored_secondary_gpus: HashSet::new(),
        last_health_log: Instant::now(),
        input_devices: Vec::new(),
        screen_devices: Vec::new(),
        applied_input_generation: 0,
        applied_led_generation: 0,
        device_allowlist,
        gamma_tables: HashMap::new(),
        pretend_hdr: std::env::var("LIBSEAT_BACKEND")
            .is_ok_and(|b| b == "noop")
            .then(|| std::env::var("POISE_TEST_HDR").ok())
            .flatten()
            .and_then(|v| PretendHdr::parse(&v)),
        gpu_restore: None,
        hidden_release: hidden_release::HiddenRelease::default(),
        dark_release: hidden_release::HiddenRelease::default(),
        stall_watch: None,
        test_light_failures: std::env::var("LIBSEAT_BACKEND")
            .is_ok_and(|b| b == "noop")
            .then(|| {
                std::env::var("POISE_TEST_LIGHT_FAILURES")
                    .ok()?
                    .parse()
                    .ok()
            })
            .flatten()
            .unwrap_or(0),
        renderer: cfg.renderer,
        vulkan_waker: VulkanWaker::default(),
        vulkan_failed_at: None,
        vulkan_failures: 0,
        vulkan_guard: None,
        seat_name: seat_name.clone(),
        // The host refuses itself when its seat is a real one.
        test_session_switches: hosted
            || std::env::var("LIBSEAT_BACKEND").is_ok_and(|b| b == "noop"),
        test_monitors: HashMap::new(),
        takeover,
    }));

    // 1. Register libseat session pause/activate notifier (VT switching) on the single main loop.
    // Under the host, `Pause` and `Activate` come over the control socket (`post_dispatch`).
    let session_weak = Rc::downgrade(&drm_rt);
    let session_token = session_notifier
        .map(|notifier| {
            loop_handle
                .insert_source(notifier, move |event, _, state| {
                    if let Some(rt) = session_weak.upgrade() {
                        match event {
                            SessionEvent::PauseSession => rt.borrow_mut().on_pause_session(state),
                            SessionEvent::ActivateSession => {
                                rt.borrow_mut().on_activate_session(state);
                            }
                        }
                    }
                })
                .map_err(|e| e.error)
        })
        .transpose()?;

    // 2. Register libinput bare-metal input source on the single main loop.
    let input_weak = Rc::downgrade(&drm_rt);
    let input_token = loop_handle.insert_source(libinput_backend, move |event, _, state| {
        if let Some(rt) = input_weak.upgrade() {
            rt.borrow_mut().handle_libinput_event(state, event);
        }
    })?;

    // 3. Register udev hotplug monitor for GPUs & connectors on the single main loop.
    let udev_weak = Rc::downgrade(&drm_rt);
    let udev_token = loop_handle.insert_source(udev_backend, move |event, _, state| {
        if let Some(rt) = udev_weak.upgrade() {
            match event {
                UdevEvent::Added { device_id, path } => {
                    DrmRuntime::card_announced(&rt, state, device_id, &path);
                }
                UdevEvent::Changed { device_id } => {
                    rt.borrow_mut().scan_gpu_connectors(state, device_id);
                }
                UdevEvent::Removed { device_id } => {
                    rt.borrow_mut().remove_gpu_device(state, device_id);
                }
            }
        }
    })?;

    // Discover & initialize initial GPUs (preferring primary boot GPU first).
    for (dev_id, path) in &initial_devices {
        let is_primary = preferred_primary.as_ref().is_some_and(|p| p == path);
        if is_primary {
            if let Err(err) = DrmRuntime::add_gpu_device(&drm_rt, &mut poise, *dev_id, path, true) {
                warn!(path = %path.display(), "cannot open the card: {err}");
            }
        }
    }
    for (dev_id, path) in &initial_devices {
        let already_open = drm_rt.borrow().gpus.contains_key(dev_id);
        if !already_open {
            let make_primary = drm_rt.borrow().primary_gpu_id.is_none();
            if let Err(err) =
                DrmRuntime::add_gpu_device(&drm_rt, &mut poise, *dev_id, path, make_primary)
            {
                warn!(path = %path.display(), "cannot open the card: {err}");
            }
        }
    }

    {
        let rt_ref = drm_rt.borrow();
        if rt_ref.gpus.is_empty() {
            if !rt_ref.device_allowlist.is_empty() {
                return Err(format!(
                    "none of the DRM devices {:?} could be opened on udev seat '{seat_name}'",
                    rt_ref.device_allowlist
                )
                .into());
            }
            warn!("no DRM/KMS GPU devices opened on seat '{seat_name}'; waiting for udev hotplug");
        }
        info!(
            wayland_display = %runtime.wayland_label,
            swaysock = %cfg.ipc_socket.display(),
            gpu_count = rt_ref.gpus.len(),
            output_count = poise.outputs.len(),
            "poise bare-metal DRM/KMS compositor ready"
        );
    }
    println!(
        "POISE_READY WAYLAND_DISPLAY={} SWAYSOCK={}",
        runtime.wayland_label,
        cfg.ipc_socket.display()
    );

    // XWayland, or the apps the host hands over. The systemd session, `exec` lines and `--exec`
    // start in `on_start`, after the first frame.
    runtime.start_session(&mut poise);

    let mut hooks = DrmHooks {
        rt: Rc::clone(&drm_rt),
        run_startup: cfg.run_startup,
        exec_on_start: cfg.exec_on_start.clone(),
    };
    priority::go_first();
    let run_result = runtime.run(&mut poise, &mut hooks);
    if run_result.is_ok() {
        drm_rt.borrow_mut().vulkan_ended();
    }

    if safety::shutdown_requested() {
        info!(
            signal = safety::shutdown_signal(),
            "shutdown requested; releasing DRM master and libseat session"
        );
    } else {
        info!("compositor exiting; releasing DRM master and libseat session");
    }
    poise.stop_systemd_session();
    // Explicit teardown order: remove loop sources and clear KMS surfaces/GPUs first (while we
    // still hold the libseat session), then drop the session to hand the VT back to logind/seatd.
    if let Some(token) = session_token {
        loop_handle.remove(token);
    }
    loop_handle.remove(input_token);
    loop_handle.remove(udev_token);
    {
        let mut rt = drm_rt.borrow_mut();
        let tokens: Vec<RegistrationToken> = rt.gpus.values().map(|g| g.notifier_token).collect();
        for tok in tokens {
            loop_handle.remove(tok);
        }
        if let Some((restore, token)) = rt.gpu_restore.take() {
            loop_handle.remove(token);
            if restore.is_busy() {
                // Freeing GPU objects would wait for the helper, maybe for seconds. The kernel
                // frees them when the process ends.
                warn!("GPU restore still running at exit; leaving the GPU objects to the kernel");
                std::mem::forget(std::mem::take(&mut rt.gpus));
            }
        }
        if rt.session.host().is_some() {
            // The host keeps the cards open for the next Poise. Dropping the DRM objects would
            // turn the CRTCs off, restore the state from before this Poise and drop DRM master
            // on the shared file: a dark screen and a broken next Poise. Leave the screen as it
            // is, as a crash would; the kernel frees what was this process's own.
            std::mem::forget(std::mem::take(&mut rt.gpus));
        }
        rt.gpus.clear();
    }
    drop(hooks);
    drop(drm_rt);
    run_result
}

/// The program that drew `buffer`, for the log.
fn client_name(state: &PoiseState, buffer: u64) -> String {
    let program = state
        .committed_buffers
        .get(&buffer)
        .and_then(|record| {
            state.pid_of(&wayland_server::Resource::client(&*record.renderer_buffer)?)
        })
        .map(|pid| {
            let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
            format!("{}[{pid}]", name.trim())
        });
    program.unwrap_or_else(|| "unknown".into())
}

/// Read and drop every DRM event waiting on `fd` now.
fn drain_kms_events(fd: &DrmDeviceFd) -> usize {
    use std::os::fd::{AsFd, AsRawFd};
    let mut count = 0;
    loop {
        let mut poll = [libc::pollfd {
            fd: fd.as_fd().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        }];
        // SAFETY: one valid pollfd, no wait.
        if unsafe { libc::poll(poll.as_mut_ptr(), 1, 0) } <= 0 {
            return count;
        }
        match fd.receive_events() {
            Ok(events) => count += events.count(),
            Err(_) => return count,
        }
    }
}

/// `DRM_IOCTL_MODE_CLOSEFB` (Linux 6.8): take a framebuffer off this file without taking it off
/// the screen; the kernel frees it once no plane shows it.
const DRM_IOCTL_MODE_CLOSEFB: u64 = 0xC008_64D0;

/// Take the last Poise's framebuffers off the shared KMS file. A shown one stays on the screen
/// until this Poise's first flip replaces it (`CLOSEFB`); a kernel without `CLOSEFB` removes them,
/// which takes them off the screen at once.
fn release_foreign_framebuffers(fd: &DrmDeviceFd, path: &Path) {
    use std::os::fd::{AsFd, AsRawFd};
    #[repr(C)]
    struct CloseFb {
        fb_id: u32,
        pad: u32,
    }
    let fbs = match fd.resource_handles() {
        Ok(r) => r.framebuffers().to_vec(),
        Err(err) => {
            warn!(path = %path.display(), "cannot list the last Poise's framebuffers: {err}");
            return;
        }
    };
    if fbs.is_empty() {
        return;
    }
    let (mut closed, mut removed) = (0, 0);
    for fb in &fbs {
        let mut arg = CloseFb {
            fb_id: u32::from(*fb),
            pad: 0,
        };
        // SAFETY: a valid DRM fd and a `struct drm_mode_closefb` that outlives the call.
        let ret = unsafe {
            libc::ioctl(
                fd.as_fd().as_raw_fd(),
                DRM_IOCTL_MODE_CLOSEFB as _,
                &mut arg as *mut CloseFb,
            )
        };
        if ret == 0 {
            closed += 1;
            continue;
        }
        let err = std::io::Error::last_os_error();
        match fd.destroy_framebuffer(*fb) {
            Ok(()) => removed += 1,
            Err(rm) => debug!(
                fb = arg.fb_id,
                "framebuffer neither closed ({err}) nor removed: {rm}"
            ),
        }
    }
    if removed > 0 {
        warn!(
            path = %path.display(),
            closed,
            removed,
            "the kernel has no CLOSEFB: the last Poise's frame left the screen before this Poise's first"
        );
    } else {
        info!(path = %path.display(), closed, "took the last Poise's framebuffers off the shared file");
    }
}

/// A file of this process on the GPU of `node`, for GBM and EGL: the render node, or where there is
/// none (vkms), a private open of the card, authenticated through the KMS file `kms`.
///
/// Returns whether the file is the render node, which `render_node` allows.
fn open_render_file(
    node: &DrmNode,
    kms: &DrmDeviceFd,
    render_node: bool,
) -> Result<(DrmDeviceFd, bool), String> {
    use smithay::reexports::drm::Device as _;
    use std::os::unix::fs::OpenOptionsExt;
    let open = |path: &Path| {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_CLOEXEC)
            .open(path)
            .map(|f| DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(f))))
            .map_err(|e| format!("{}: {e}", path.display()))
    };
    if render_node
        && let Some(path) = node.dev_path_with_type(NodeType::Render)
        && let Ok(fd) = open(&path)
    {
        info!(path = %path.display(), "rendering on the render node");
        return Ok((fd, true));
    }
    let path = node.dev_path().ok_or("the card has no device path")?;
    let fd = open(&path)?;
    // Deprecated in favour of render nodes, which is the path above; a card without one has no
    // other way to share its buffers with a second file.
    #[allow(deprecated)]
    let token = fd
        .generate_auth_token()
        .map_err(|e| format!("auth token: {e}"))?;
    #[allow(deprecated)]
    kms.authenticate_auth_token(token)
        .map_err(|e| format!("authenticating a second open of {}: {e}", path.display()))?;
    info!(path = %path.display(), "rendering on a private open of the card");
    Ok((fd, false))
}

/// GBM and a GLES renderer on `file`.
fn open_gles(file: &DrmDeviceFd) -> Result<(GbmDevice<DrmDeviceFd>, GlesRenderer), String> {
    let gbm = GbmDevice::new(file.clone()).map_err(|e| format!("GBM: {e}"))?;
    // SAFETY: `gbm` is a valid open GBM device; the display keeps its own clone of it.
    let display = unsafe { EGLDisplay::new(gbm.clone()) }.map_err(|e| format!("EGL: {e}"))?;
    let context = EGLContext::new(&display).map_err(|e| format!("EGL context: {e}"))?;
    // SAFETY: `context` is new and only this renderer has it.
    let renderer = unsafe { GlesRenderer::new(context) }.map_err(|e| format!("GLES: {e}"))?;
    Ok((gbm, renderer))
}

/// What GL calls the thing it draws with.
fn gl_name(renderer: &mut GlesRenderer) -> String {
    let read = |gl: &ffi::Gles2| {
        // SAFETY: the context is current; GL returns null or a string that lives as long.
        unsafe {
            let name = gl.GetString(ffi::RENDERER);
            (!name.is_null()).then(|| {
                std::ffi::CStr::from_ptr(name.cast())
                    .to_string_lossy()
                    .into_owned()
            })
        }
    };
    renderer
        .with_context(read)
        .ok()
        .flatten()
        .unwrap_or_default()
}

fn is_software_gl(name: &str) -> bool {
    ["llvmpipe", "softpipe"].iter().any(|s| name.contains(s))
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
            // Read from the kernel, so a dump shows a screen that is lit against our own state.
            let crtcs: Vec<serde_json::Value> = gpu
                .drm
                .crtcs()
                .iter()
                .map(|&c| {
                    json!({
                        "crtc": u32::from(c),
                        "active": object_property(&gpu.drm, c, "ACTIVE").map(|v| v == 1),
                    })
                })
                .collect();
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
                "crtcs": crtcs,
                "planes": planes,
            })
        })
        .collect();
    json!({ "kind": "drm", "state": extra, "gpus": gpus_json })
}

impl DrmRuntime {
    /// A card was plugged in. It may be too early to open it ([`card_retry`]).
    fn card_announced(
        self_rc: &Rc<RefCell<Self>>,
        state: &mut PoiseState,
        dev_id: libc::dev_t,
        path: &Path,
    ) {
        self_rc.borrow_mut().forget_card_retry(dev_id);
        let Err(err) = Self::add_gpu_device(self_rc, state, dev_id, path, false) else {
            return;
        };
        debug!(path = %path.display(), "cannot open the new card yet: {err}");
        let handle = self_rc.borrow().loop_handle.clone();
        let (weak, path) = (Rc::downgrade(self_rc), path.to_path_buf());
        let timer = card_retry::retry(&handle, move |state: &mut PoiseState, last| {
            let Some(rt) = weak.upgrade() else {
                return Tried::Done;
            };
            match Self::add_gpu_device(&rt, state, dev_id, &path, false) {
                Err(err) if last => {
                    warn!(path = %path.display(), "gave up on a new card that does not open: {err}");
                }
                Err(_) => return Tried::Again,
                Ok(()) => {}
            }
            rt.borrow_mut().cards_to_retry.remove(&dev_id);
            Tried::Done
        });
        if let Some(timer) = timer {
            self_rc.borrow_mut().cards_to_retry.insert(dev_id, timer);
        }
    }

    fn forget_card_retry(&mut self, dev_id: libc::dev_t) {
        if let Some(timer) = self.cards_to_retry.remove(&dev_id) {
            self.loop_handle.remove(timer);
        }
    }

    /// Open the card at `path` and take it in use. `Err` when it cannot be opened, which may work
    /// later; what else is wrong with it is logged here.
    fn add_gpu_device(
        self_rc: &Rc<RefCell<Self>>,
        state: &mut PoiseState,
        dev_id: libc::dev_t,
        path: &Path,
        is_primary: bool,
    ) -> Result<(), String> {
        let mut rt = self_rc.borrow_mut();
        if !device_allowed(&rt.device_allowlist, path) {
            info!(path = %path.display(), "skipping DRM device not in --drm-device list");
            return Ok(());
        }
        let node = DrmNode::from_path(path).map_err(|err| format!("no DRM node: {err}"))?;
        let flags = OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK;
        let opened = rt.session.open(path, flags);
        let fd = opened.map_err(|err| format!("the seat does not open it: {err}"))?;
        rt.opened_cards.insert(dev_id, path.to_path_buf());
        let drm_fd = DrmDeviceFd::new(DeviceFd::from(fd));
        let hosted = rt.session.host().is_some();
        if rt.takeover.is_some() {
            // Events of the last Poise's flips wait on the shared file; they are not ours.
            let stale = drain_kms_events(&drm_fd);
            debug!(path = %path.display(), stale, "dropped the last Poise's DRM events");
        }
        if hosted {
            // The host makes no framebuffers, so any on the shared file are the last Poise's.
            // Smithay cannot start beside them (it reads properties of every framebuffer of the
            // file, and framebuffers have none), and each holds the dead Poise's memory.
            release_foreign_framebuffers(&drm_fd, path);
        }

        // A takeover keeps the CRTCs lit with the last Poise's frame; Smithay then reads the
        // kernel's mode as current, so the same mode needs no modeset.
        let (drm, notifier) = match DrmDevice::new(drm_fd.clone(), rt.takeover.is_none()) {
            Ok(pair) => pair,
            Err(err) => {
                warn!(path = %path.display(), "failed to initialize DrmDevice: {err}");
                return Ok(());
            }
        };

        // Under the host, everything that renders lives on a file of this process, so the kernel
        // frees it when Poise dies; the shared KMS file only gets framebuffers.
        let opened = if hosted {
            open_render_file(&node, &drm_fd, true).and_then(|(own_file, on_render_node)| {
                let (gbm, mut renderer) = open_gles(&own_file)?;
                if !on_render_node || !is_software_gl(&gl_name(&mut renderer)) {
                    return Ok((own_file, gbm, renderer));
                }
                // Mesa then draws into the card's dumb buffers, which a render node does not give
                // out: a virtual machine without 3D.
                drop((renderer, gbm));
                let (own_file, _) = open_render_file(&node, &drm_fd, false)?;
                open_gles(&own_file).map(|(gbm, renderer)| (own_file, gbm, renderer))
            })
        } else {
            open_gles(&drm_fd).map(|(gbm, renderer)| (drm_fd.clone(), gbm, renderer))
        };
        let (own_file, gbm, renderer) = match opened {
            Ok(opened) => opened,
            Err(err) => {
                warn!(path = %path.display(), "cannot draw on this card: {err}");
                return Ok(());
            }
        };

        let renderer_formats: Vec<DrmFormat> = renderer.dmabuf_formats().into_iter().collect();
        let render_node = node.node_with_type(NodeType::Render).and_then(Result::ok);

        let rt_weak = Rc::downgrade(self_rc);
        let notifier_token =
            match rt
                .loop_handle
                .insert_source(notifier, move |event, metadata, state| {
                    if let Some(rt) = rt_weak.upgrade() {
                        rt.borrow_mut()
                            .handle_drm_event(state, dev_id, event, *metadata);
                    }
                }) {
                Ok(tok) => tok,
                Err(err) => {
                    error!(path = %path.display(), "failed to register DrmDeviceNotifier: {err}");
                    return Ok(());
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

        // A wallpaper picture is decoded off the loop; when it is ready, draw again.
        let mut gles_backend = GlesRenderBackend::new();
        let mut wallpaper_waker: Option<WallpaperWaker> = None;
        match calloop::ping::make_ping() {
            Ok((ping, ready)) => {
                let _ = rt
                    .loop_handle
                    .insert_source(ready, |(), &mut (), state| state.scene.damage.mark_full())
                    .map_err(|err| warn!("no wake-up for a loaded wallpaper: {err}"));
                let waker: WallpaperWaker = Arc::new(move || ping.ping());
                gles_backend.set_wallpaper_waker(waker.clone());
                wallpaper_waker = Some(waker);
            }
            Err(err) => warn!("no wake-up for a loaded wallpaper: {err}"),
        }

        let gpu = GpuDevice {
            node,
            render_node,
            drm,
            gbm,
            split: hosted,
            renderer,
            gles_backend,
            vulkan: None,
            wallpaper_waker,
            renderer_formats,
            outputs: HashMap::new(),
            connector_to_crtc: HashMap::new(),
            connectors: HashMap::new(),
            notifier_token,
        };
        rt.gpus.insert(dev_id, gpu);

        if is_primary || rt.primary_gpu_id.is_none() {
            rt.primary_gpu_id = Some(dev_id);
            // Before anyone is told which buffers can be drawn.
            rt.start_renderer(state, dev_id);
            rt.configure_primary_gpu_protocols(state, dev_id, own_file);
            if let Some((old, token)) = rt.gpu_restore.take() {
                rt.loop_handle.remove(token);
                if old.is_waiting() {
                    state.resume_input();
                }
            }
            rt.gpu_restore = Self::spawn_gpu_restore(
                self_rc,
                &rt.loop_handle,
                &rt.gpus[&dev_id],
                rt.vulkan_waker.clone(),
            );
        }

        rt.scan_gpu_connectors(state, dev_id);
        if rt.takeover.is_some() {
            rt.release_unused_crtcs(dev_id);
        }
        Ok(())
    }

    /// Starts what draws the screens of a GPU, and reports what that is.
    fn start_renderer(&mut self, state: &mut PoiseState, dev_id: libc::dev_t) {
        // Before the driver is loaded: what it does to this process, the next one must know.
        let mut refused = None;
        if self.renderer == RendererPreference::Auto
            && self.vulkan_guard.is_none()
            && crate::auto_renderer::forbidden_by_file().is_none()
        {
            let cold = self.takeover.is_none();
            match Guard::start(&safety::state_dir(), &self.seat_name, cold) {
                Ok(guard) => self.vulkan_guard = Some(guard),
                Err(why) => refused = Some(why),
            }
        }
        let Some(gpu) = self.gpus.get_mut(&dev_id) else {
            return;
        };
        state.renderer = Some(match refused {
            Some(why) => {
                warn!("drawing with GLES: {why}");
                gpu.vulkan = None;
                report_gles(self.renderer, &gpu.gl_name(), Some(why))
            }
            None => gpu.start_vulkan(self.renderer),
        });
        if gpu.vulkan.is_none() {
            self.vulkan_guard = self.vulkan_guard.take().and_then(Guard::not_used);
        }
        let Some(gpu) = self.gpus.get(&dev_id) else {
            return;
        };
        self.vulkan_waker
            .set(gpu.vulkan.as_ref().map(|scene| scene.vk.waker()));
    }

    /// GLES draws, or Poise ends as it should.
    fn vulkan_ended(&mut self) {
        if let Some(guard) = self.vulkan_guard.take() {
            guard.ended();
        }
    }

    /// Vulkan could not draw a frame: the device is lost, or out of memory. A new one takes over
    /// with the buffers that the clients show now, and when that fails soon too, GLES does.
    fn replace_vulkan(&mut self, state: &mut PoiseState, dev_id: libc::dev_t) {
        let Some(gpu) = self.gpus.get_mut(&dev_id) else {
            return;
        };
        let started = Instant::now();
        let why = gpu
            .vulkan
            .take()
            .and_then(|scene| scene.failed)
            .unwrap_or_default();
        self.vulkan_waker.set(None);
        self.vulkan_failures += 1;
        let last = self.vulkan_failed_at.replace(started);
        if last.is_some_and(|t| started.saturating_duration_since(t) < VULKAN_RETRY_AFTER) {
            error!("Vulkan failed again, GLES draws from now on: {why}");
            let name = gpu.gl_name();
            state.renderer = Some(report_gles(self.renderer, &name, Some(why)));
            self.vulkan_ended();
        } else {
            error!("Vulkan failed, starting it again: {why}");
            self.start_renderer(state, dev_id);
        }
        state.upload_client_buffers_again();
        for presenter in self.presenters_mut() {
            presenter.renderer_changed();
        }
        warn!(
            took_ms = started.elapsed().as_millis() as u64,
            vulkan = self
                .gpus
                .get(&dev_id)
                .is_some_and(|gpu| gpu.vulkan.is_some()),
            "a new renderer draws the screens"
        );
    }

    /// After a takeover: switch off every CRTC still lit with the last Poise's frame that this
    /// Poise does not drive (a screen it leaves off, one it could not enable, a new config). Its
    /// frame would stay there with no end, also under a lock.
    fn release_unused_crtcs(&self, dev_id: libc::dev_t) {
        use smithay::reexports::drm::control::atomic::AtomicModeReq;
        use smithay::reexports::drm::control::{AtomicCommitFlags, property};
        let Some(gpu) = self.gpus.get(&dev_id) else {
            return;
        };
        let drm = &gpu.drm;
        fn prop<T: smithay::reexports::drm::control::ResourceHandle>(
            drm: &DrmDevice,
            handle: T,
            name: &str,
        ) -> Option<property::Handle> {
            let props = drm.get_properties(handle).ok()?;
            let (ids, _) = props.as_props_and_values();
            ids.iter().copied().find(|id| {
                drm.get_property(*id)
                    .is_ok_and(|info| info.name().to_bytes() == name.as_bytes())
            })
        }
        let Ok(res) = drm.resource_handles() else {
            return;
        };
        let unused: Vec<crtc::Handle> = res
            .crtcs()
            .iter()
            .copied()
            .filter(|c| !gpu.outputs.contains_key(c))
            .filter(|c| drm.get_crtc(*c).is_ok_and(|i| i.mode().is_some()))
            .collect();
        if unused.is_empty() {
            return;
        }
        let mut req = AtomicModeReq::new();
        for c in &unused {
            if let (Some(active), Some(mode)) = (prop(drm, *c, "ACTIVE"), prop(drm, *c, "MODE_ID"))
            {
                req.add_property(*c, active, property::Value::Boolean(false));
                req.add_property(*c, mode, property::Value::Unknown(0));
            }
        }
        for p in drm.plane_handles().unwrap_or_default() {
            let on_unused = drm
                .get_plane(p)
                .ok()
                .and_then(|i| i.crtc())
                .is_some_and(|c| unused.contains(&c));
            if let (true, Some(fb), Some(crtc)) =
                (on_unused, prop(drm, p, "FB_ID"), prop(drm, p, "CRTC_ID"))
            {
                req.add_property(p, fb, property::Value::Framebuffer(None));
                req.add_property(p, crtc, property::Value::CRTC(None));
            }
        }
        for conn in res.connectors() {
            let on_unused = drm
                .get_connector(*conn, false)
                .ok()
                .and_then(|i| i.current_encoder())
                .and_then(|e| drm.get_encoder(e).ok())
                .and_then(|e| e.crtc())
                .is_some_and(|c| unused.contains(&c));
            if let (true, Some(crtc)) = (on_unused, prop(drm, *conn, "CRTC_ID")) {
                req.add_property(*conn, crtc, property::Value::CRTC(None));
            }
        }
        match drm.atomic_commit(AtomicCommitFlags::ALLOW_MODESET, req) {
            Ok(()) => info!(
                crtcs = unused.len(),
                "switched off screens the last Poise lit and this one does not drive"
            ),
            Err(err) => warn!("cannot switch off the screens this Poise does not drive: {err}"),
        }
    }

    /// Start the helper that brings GPU memory back, with its own GL context on the GPU's display.
    fn spawn_gpu_restore(
        self_rc: &Rc<RefCell<Self>>,
        loop_handle: &LoopHandle<'static, PoiseState>,
        gpu: &GpuDevice,
        vulkan: VulkanWaker,
    ) -> Option<(GpuRestore, RegistrationToken)> {
        let context = match EGLContext::new(gpu.renderer.egl_context().display()) {
            Ok(c) => c,
            Err(err) => {
                warn!(
                    "no GL context for the GPU restore helper ({err}); coming back to Poise \
                     may block while the kernel brings GPU memory back"
                );
                return None;
            }
        };
        let (done, finished) = calloop::channel::channel();
        let rt_weak = Rc::downgrade(self_rc);
        let token = loop_handle
            .insert_source(finished, move |event, (), state| {
                if let (calloop::channel::Event::Msg(f), Some(rt)) = (event, rt_weak.upgrade()) {
                    rt.borrow_mut().on_gpu_restored(state, f);
                }
            })
            .map_err(|err| warn!("GPU restore helper not registered: {err}"))
            .ok()?;
        match GpuRestore::spawn(move || gpu_restore::gl_job(context, vulkan), done) {
            Ok(restore) => Some((restore, token)),
            Err(err) => {
                warn!("GPU restore helper did not start: {err}");
                loop_handle.remove(token);
                None
            }
        }
    }

    fn configure_primary_gpu_protocols(
        &mut self,
        state: &mut PoiseState,
        dev_id: libc::dev_t,
        drm_fd: DrmDeviceFd,
    ) {
        let Some(gpu) = self.gpus.get(&dev_id) else {
            return;
        };
        let main_node = gpu.render_node.unwrap_or(gpu.node);
        let client_formats = gpu.client_formats();

        // Collect primary-plane scanout formats across CRTCs for `TrancheFlags::Scanout`.
        let mut scanout_formats = Vec::new();
        for &crtc_handle in gpu.drm.crtcs() {
            if let Ok(planes) = gpu.drm.planes(&crtc_handle) {
                for p in &planes.primary {
                    for fmt in p.formats.iter() {
                        if client_formats.contains(fmt) && !scanout_formats.contains(fmt) {
                            scanout_formats.push(*fmt);
                        }
                    }
                }
            }
        }

        let mut builder = DmabufFeedbackBuilder::new(main_node.dev_id(), client_formats.clone());
        if !scanout_formats.is_empty() {
            builder = builder.add_preference_tranche(
                gpu.node.dev_id(),
                Some(TrancheFlags::Scanout),
                scanout_formats,
            );
        }
        match builder.build() {
            Ok(feedback) => {
                state.init_dmabuf_with_feedback(&feedback);
                let formats = gpu.renderer.egl_context().dmabuf_render_formats();
                let shared;
                let formats = match &gpu.vulkan {
                    Some(scene) => {
                        let targets = scene.formats().1;
                        shared = targets
                            .into_iter()
                            .filter(|f| formats.contains(f))
                            .collect();
                        &shared
                    }
                    None => formats,
                };
                state
                    .screencopy
                    .set_dmabuf_device(main_node.dev_id(), formats);
            }
            Err(err) => {
                warn!("failed to build dmabuf feedback ({err}); falling back to v3 dmabuf global");
                state.init_dmabuf_v3(client_formats);
            }
        }

        // Enable `linux-drm-syncobj-v1` explicit sync on the primary GPU. Client timelines are
        // imported into Poise's own file, so a killed Poise leaves none on the shared one.
        let _ = state.init_drm_syncobj(drm_fd);
    }

    fn remove_gpu_device(&mut self, state: &mut PoiseState, dev_id: libc::dev_t) {
        self.forget_card_retry(dev_id);
        if let Some(path) = self.opened_cards.remove(&dev_id)
            && let Some(host) = self.session.host()
        {
            host.card_gone(&path);
        }
        let Some(gpu) = self.gpus.remove(&dev_id) else {
            return;
        };
        self.loop_handle.remove(gpu.notifier_token);
        if self.primary_gpu_id == Some(dev_id)
            && let Some((restore, token)) = self.gpu_restore.take()
        {
            self.loop_handle.remove(token);
            if restore.is_waiting() {
                state.resume_input();
            }
        }
        if gpu.vulkan.is_some() {
            self.vulkan_waker.set(None);
        }
        drop(gpu.outputs);
        for meta in gpu.connectors.into_values() {
            state.unregister_head(&meta.name);
        }
        if self.primary_gpu_id == Some(dev_id) {
            self.primary_gpu_id = self.gpus.keys().next().copied();
        }
        state.request_output_reconcile();
        self.process_output_requests(state);
        info!(?dev_id, "removed DRM GPU device");
    }

    /// Scan all connectors on `dev_id` for hotplug additions and removals, register them as
    /// heads, and reconcile which ones are lit (config, runtime overrides, lid state).
    fn scan_gpu_connectors(&mut self, state: &mut PoiseState, dev_id: libc::dev_t) {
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

        // What refused a mode may be gone now: another screen that took the bandwidth, a dock that
        // was not ready.
        state.try_refused_modes_again();
        let mut connected_now = HashSet::new();
        let mut new_heads = Vec::new();
        let mut found = Vec::new();
        for &conn_handle in res_handles.connectors() {
            let Ok(info) = gpu.drm.get_connector(conn_handle, true) else {
                continue;
            };
            if info.state() != connector::State::Connected {
                continue;
            }
            connected_now.insert(conn_handle);
            let name = connector_name(&info);
            let pretend = self.test_monitors.get(&name);
            let modes: Vec<Mode> = info
                .modes()
                .iter()
                .filter(|m| pretend.is_none_or(|p| p.has_size(m.size())))
                .copied()
                .collect();
            if modes.is_empty() {
                // One that was read before keeps what it had: a dock may still be waking up.
                warn!(output = %name, "connected output reported no usable DRM modes");
                continue;
            }
            let edid = connector_edid(&gpu.drm, conn_handle);
            let mut head = describe_connector(
                &gpu.drm,
                &res_handles,
                conn_handle,
                &info,
                &name,
                &modes,
                edid.as_deref(),
            );
            if let Some(pretend) = pretend {
                head.make = "Poise".to_string();
                head.model = "Pretend".to_string();
                head.serial.clone_from(&pretend.serial);
            }
            // A connector can stay connected and still have another monitor: one that was swapped
            // while the computer slept, or behind a dock.
            if let Some(meta) = gpu.connectors.get_mut(&conn_handle)
                && let Some(old) = state.output_mgmt.heads.get(&name)
            {
                let reread = match old.reread(&head) {
                    Reread::Same if meta.modes != modes => Reread::NewModes,
                    other => other,
                };
                match reread {
                    Reread::Same => continue,
                    Reread::NewModes => {
                        info!(output = %name, modes = head.modes.len(), "the modes of the monitor changed");
                        meta.modes = modes;
                        if !head.is_identified() {
                            head.make.clone_from(&old.make);
                            head.model.clone_from(&old.model);
                            head.serial.clone_from(&old.serial);
                        }
                        new_heads.push(head);
                        continue;
                    }
                    Reread::OtherMonitor => {
                        info!(output = %name, "another monitor on a port that stayed connected");
                        connected_now.remove(&conn_handle);
                    }
                }
            }
            found.push((conn_handle, name, modes, edid, head));
        }

        // First what went away, also where another monitor took its place.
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
                // It comes back as it was asked to be, not as dark as a failed power-on left it.
                state.report_output_power(presenter.output_id, presenter.power.wanted());
                let _ = presenter.surface.clear();
                self.gamma_tables.remove(&presenter.output_id);
            }
            info!(output = %meta.name, "hot-unplugged DRM connector");
            gone.push(meta.name);
        }

        for (conn_handle, name, modes, edid, head) in found {
            info!(
                output = %name,
                make = %head.make,
                model = %head.model,
                serial = %head.serial,
                modes = head.modes.len(),
                "DRM connector connected"
            );
            let hdr = edid.and_then(|e| edid::parse_hdr(&e));
            let backlight = hdr
                .and_then(|h| h.kernel_max_nits)
                .zip(backlight::connector_dir(conn_handle, &name))
                .and_then(|(max, dir)| NitsBacklight::find(&dir, max));
            if let Some(bl) = &backlight {
                watch_backlight(&self.loop_handle, &name, &bl.watch_file());
            }
            gpu.connectors.insert(
                conn_handle,
                ConnectorMeta {
                    name,
                    modes,
                    hdr: hdr.as_ref().and_then(DisplayHdr::from_edid),
                    backlight,
                },
            );
            new_heads.push(head);
        }

        for name in gone {
            state.unregister_head(&name);
        }
        for head in new_heads {
            state.register_head(head);
        }
        state.request_output_reconcile();
        self.process_output_requests(state);
    }

    /// Drain queued output requests (config, IPC, `wlr-output-management`) and gamma ramps.
    fn process_output_requests(&mut self, state: &mut PoiseState) {
        while let Some(job) = state.next_output_job() {
            let result = match &job.plan {
                Ok(plan) => {
                    let plan = plan.clone();
                    self.apply_output_plan(state, &plan, job.test_only(), job.strict())
                }
                Err(_) => Ok(()),
            };
            state.finish_output_job(job, result);
        }
        if std::mem::take(&mut state.output_mgmt.backlight_changed) {
            self.update_sdr_white(state);
        }
        self.apply_pending_gamma(state);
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
        find_kms_mode(&meta.modes, &want.mode)
    }

    /// Validate and (unless `test_only`) apply a resolved output plan to the hardware.
    fn apply_output_plan(
        &mut self,
        state: &mut PoiseState,
        plan: &[HeadPlan],
        test_only: bool,
        strict: bool,
    ) -> Result<(), String> {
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
                Some(_) => {}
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

        let mut errors = Vec::new();
        for p in plan.iter().filter(|p| p.enabled) {
            let (dev, conn, _) = modes[&p.name];
            let lit = self
                .gpus
                .get(&dev)
                .and_then(|g| g.connector_to_crtc.get(&conn).copied());
            match lit {
                Some(crtc) => {
                    if let Err(e) = self.reconfigure_drm_output(state, dev, crtc, p, strict) {
                        errors.push(format!("{}: {e}", p.name));
                    }
                }
                None => {
                    if let Err(e) = self.enable_drm_output(state, dev, conn, p) {
                        errors.push(format!("{}: {e}", p.name));
                    }
                }
            }
        }

        for name in to_disable {
            state.disable_head(&name);
        }
        state.scene.damage.mark_full();
        self.mark_all_outputs_full_redraw();
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }

    /// SDR white of every output, after the backlight setting changed.
    fn update_sdr_white(&mut self, state: &PoiseState) {
        let dimming = state.output_mgmt.hdr_dimming;
        for gpu in self.gpus.values_mut() {
            for p in gpu.outputs.values_mut() {
                let backlight = gpu
                    .connectors
                    .get(&p.connector)
                    .and_then(|m| m.backlight.as_ref());
                if p.sdr_brightness.is_none()
                    && let Some(bl) = backlight
                {
                    p.hdr.set_sdr_white(bl.sdr_white_nits(dimming));
                    p.needs_redraw |= p.hdr.is_dirty();
                }
            }
        }
    }

    fn reconfigure_drm_output(
        &mut self,
        state: &mut PoiseState,
        dev: libc::dev_t,
        crtc: crtc::Handle,
        p: &HeadPlan,
        strict: bool,
    ) -> Result<(), String> {
        let refusal = self.test_refusal(state, &p.name);
        let gpu = self.gpus.get_mut(&dev).ok_or("gpu gone")?;
        let presenter = gpu.outputs.get_mut(&crtc).ok_or("presenter gone")?;
        let backlight = gpu
            .connectors
            .get(&presenter.connector)
            .and_then(|m| m.backlight.as_ref());
        configure_hdr(presenter, state, p, backlight);
        presenter.test_refusal = refusal;
        let meta = gpu.connectors.get(&presenter.connector);
        let modes = meta.map_or(&[][..], |m| &m.modes);
        let mut p = p.clone();
        // It keeps the mode it has when none of the others is taken.
        state.settle_mode(&mut p, strict, |p| {
            let mode = find_kms_mode(modes, &p.mode).ok_or("mode not available")?;
            if presenter.mode == mode {
                Ok(())
            } else {
                presenter.update_mode(mode, p.scale as f32)
            }
        })?;
        let p = &p;
        presenter.scale = p.scale as f32;
        presenter.set_transform(p.transform);
        // The next frame turns it on or off; a refusal there falls back to the fixed rate.
        presenter.vrr.configure(p.adaptive_sync);
        presenter.pending_damage.mark_full();
        presenter.needs_redraw = true;
        state.reconfigure_head(p);
        Ok(())
    }

    fn enable_drm_output(
        &mut self,
        state: &mut PoiseState,
        dev: libc::dev_t,
        conn: connector::Handle,
        p: &HeadPlan,
    ) -> Result<(), String> {
        let refusal = self.test_refusal(state, &p.name);
        let gpu = self.gpus.get_mut(&dev).ok_or("gpu gone")?;
        let res_handles = gpu
            .drm
            .resource_handles()
            .map_err(|e| format!("resource handles: {e}"))?;
        let info = gpu
            .drm
            .get_connector(conn, false)
            .map_err(|e| format!("connector: {e}"))?;
        let used: HashSet<crtc::Handle> = gpu.outputs.keys().copied().collect();
        // The CRTC that drives the connector now, if any: after a takeover it shows the last
        // Poise's frame, and moving the connector to another CRTC would need a modeset.
        let current = info
            .current_encoder()
            .and_then(|e| gpu.drm.get_encoder(e).ok())
            .and_then(|e| e.crtc())
            .filter(|c| !used.contains(c));
        let crtc_handle = current
            .or_else(|| {
                info.encoders().iter().find_map(|&enc_handle| {
                    let enc = gpu.drm.get_encoder(enc_handle).ok()?;
                    res_handles
                        .filter_crtcs(enc.possible_crtcs())
                        .into_iter()
                        .find(|c| !used.contains(c))
                })
            })
            .ok_or("no free compatible CRTC")?;
        let modes = gpu.connectors.get(&conn).map_or(&[][..], |m| &m.modes);
        let kms_mode = |p: &HeadPlan| {
            find_kms_mode(modes, &p.mode).ok_or_else(|| "mode not available".to_string())
        };
        let surface = gpu
            .drm
            .create_surface(crtc_handle, kms_mode(p)?, &[conn])
            .map_err(|e| format!("create surface: {e}"))?;
        let mut p = p.clone();
        let settled = state.settle_mode(&mut p, false, |p| {
            scanout::test_mode(&surface, kms_mode(p)?, refusal)
        });
        if let Err(err) = settled {
            // The first frame tries the last one again, now and then.
            warn!(output = %p.name, "{err}; the screen may stay dark");
        }
        let (p, mode) = (&p, kms_mode(&p)?);
        let gamma_size = gpu
            .drm
            .get_crtc(crtc_handle)
            .map_or(0, |c| c.gamma_length());
        let cursor_size = (gpu.drm.cursor_size().w, gpu.drm.cursor_size().h);
        let import_node = gpu.render_node.or(Some(gpu.node));
        let gbm = gpu.gbm.clone();
        let split = gpu.split;
        let renderer_formats = gpu.screen_formats();
        let cfg = state.output_mgmt.heads.get(&p.name).and_then(|h| {
            state
                .engine_config
                .output_config_for(&h.name, &h.identifier())
        });
        let direct_scanout = cfg.as_ref().is_none_or(|c| c.direct_scanout);
        let hw_cursor = cfg.as_ref().is_none_or(|c| c.hardware_cursor);

        let mut presenter = KmsOutputPresenter::new(
            surface,
            crtc_handle,
            conn,
            mode,
            poise_types::OutputId(0),
            p.name.clone(),
            p.scale as f32,
            direct_scanout,
            hw_cursor,
            gbm,
            split,
            import_node,
            &renderer_formats,
            cursor_size,
        );
        presenter.test_refusal = refusal;
        presenter.vrr.configure(p.adaptive_sync);
        if p.transform != OutputTransform::Normal {
            presenter.test_transform(p.transform)?;
            presenter.set_transform(p.transform);
        }
        let pretend = self.pretend_hdr;
        let meta = gpu.connectors.get(&conn);
        presenter.hdr = ConnectorHdrState::probe(
            &gpu.drm,
            conn,
            pretend
                .map(|_| PretendHdr::display())
                .or_else(|| meta.and_then(|m| m.hdr)),
            pretend,
            presenter.has_10bit_format(),
        );
        configure_hdr(
            &mut presenter,
            state,
            p,
            meta.and_then(|m| m.backlight.as_ref()),
        );
        if p.hdr == Some(true) && !presenter.hdr.supported() {
            info!(output = %p.name, "`hdr on`, but the screen does not take HDR10; it stays SDR");
        }
        if let Some(h) = state.output_mgmt.heads.get_mut(&p.name) {
            h.caps.gamma_size = gamma_size;
        }
        let output_id = state.enable_head(p).ok_or("head vanished while enabling")?;
        presenter.output_id = output_id;
        // Once only: the same output plugged in again later starts on as usual.
        let stays_off = self
            .takeover
            .as_mut()
            .is_some_and(|t| t.outputs_off.remove(&p.name));
        if stays_off {
            // Powered off in the last Poise: stay dark until `power on` or an idle wake-up.
            info!(output = %p.name, "taken over powered off; it stays off");
            state.report_output_power(output_id, false);
        }
        if !state.output_power(output_id) {
            presenter.power.set_wanted(false);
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

    /// `poise_test_refuse_modes`, on a seat for tests only.
    fn test_refusal(&self, state: &PoiseState, name: &str) -> Option<TestRefusal> {
        let refusals = &state.output_mgmt.test_refusals;
        refusals
            .get(name)
            .filter(|_| self.test_session_switches)
            .copied()
    }

    /// `poise_test_monitor`: from now on this monitor seems to be on its port.
    fn take_test_monitors(&mut self, state: &mut PoiseState) {
        for monitor in std::mem::take(&mut state.output_mgmt.test_monitors) {
            if !self.test_session_switches {
                warn!("poise_test_monitor needs LIBSEAT_BACKEND=noop; ignored");
                continue;
            }
            self.test_monitors.insert(monitor.port.clone(), monitor);
            if let Some(dev) = self.primary_gpu_id {
                self.scan_gpu_connectors(state, dev);
            }
        }
    }

    /// Write queued `wlr-gamma-control` ramps to the CRTCs (KMS `GAMMA_LUT` via the gamma ioctl).
    fn apply_pending_gamma(&mut self, state: &mut PoiseState) {
        for change in std::mem::take(&mut state.output_mgmt.pending_gamma) {
            match change.table {
                Some(t) => {
                    self.gamma_tables.insert(change.output, t);
                }
                None => {
                    self.gamma_tables.remove(&change.output);
                }
            }
            if self.defer_gamma_while_dark(change.output) {
                continue;
            }
            if let Err(err) = self.write_gamma(change.output) {
                warn!(output = change.output.0, "gamma update failed: {err}");
                if let Some(control) = state.output_mgmt.gamma_controls.remove(&change.output) {
                    control.failed();
                }
            }
        }
    }

    /// Remember a ramp change for an output that is off; [`Self::after_power_on`] writes it.
    fn defer_gamma_while_dark(&mut self, output: poise_types::OutputId) -> bool {
        self.presenters_mut()
            .find(|p| p.output_id == output && !p.power.lit())
            .is_some_and(|p| {
                p.gamma_stale = true;
                true
            })
    }

    fn presenters_mut(&mut self) -> impl Iterator<Item = &mut KmsOutputPresenter> {
        self.gpus.values_mut().flat_map(|g| g.outputs.values_mut())
    }

    fn presenters(&self) -> impl Iterator<Item = &KmsOutputPresenter> {
        self.gpus.values().flat_map(|g| g.outputs.values())
    }

    /// Take over `output <name> power on|off` requests and disable the CRTCs that are due.
    fn apply_output_power(&mut self, state: &mut PoiseState) {
        if state.pending_output_power.iter().any(|(_, on)| *on)
            && !self.presenters().any(|p| p.power.lit())
        {
            // What the kernel pushed out meanwhile comes back in the first frame, which waits.
            let memory = self.primary_gpu_memory();
            info!(
                gpu_total_kib = memory.map(|m| m.total_kib),
                gpu_evicted_kib = memory.map(GpuMemory::evicted_kib),
                "lighting the screens"
            );
        }
        for (oid, on) in std::mem::take(&mut state.pending_output_power) {
            if !on {
                state.failed_to_light.remove(&oid);
            }
            for p in self.presenters_mut().filter(|p| p.output_id == oid) {
                p.power.set_wanted(on);
            }
        }
        let mut went_dark = false;
        for p in self.presenters_mut() {
            match p.turn_off_if_due() {
                Ok(false) => {}
                Ok(true) => {
                    info!(output = %p.name, "output powered off");
                    went_dark = true;
                }
                Err(err) => {
                    error!(output = %p.name, "power off failed, the screen stays on: {err}");
                    state.report_output_power(p.output_id, true);
                }
            }
        }
        if went_dark {
            // A pending lock may have waited for this screen only, and no vblank will follow.
            self.try_confirm_lock(state);
        }
    }

    /// An output that was dark got its first frame, or the commit failed.
    fn after_power_on(&mut self, state: &mut PoiseState, dev_id: libc::dev_t, crtc: crtc::Handle) {
        let Some(p) = self
            .gpus
            .get_mut(&dev_id)
            .and_then(|g| g.outputs.get_mut(&crtc))
        else {
            return;
        };
        let (oid, lit) = (p.output_id, p.power.lit());
        if lit {
            state.failed_to_light.remove(&oid);
        } else {
            // Nobody switched it off: the next Poise must try it, not leave it dark.
            state.failed_to_light.insert(oid);
        }
        // IPC tells the truth, so whatever wakes the screens asks again for one that stayed dark.
        state.report_output_power(oid, lit);
        if !lit {
            let wait = p.power.power_on_failed(Instant::now());
            warn!(output = %p.name, retry_in_s = wait.as_secs(), "output did not light up");
            return;
        }
        info!(output = %p.name, "output lit");
        let stale = std::mem::take(&mut p.gamma_stale);
        if (stale || self.gamma_tables.contains_key(&oid))
            && let Err(err) = self.write_gamma(oid)
        {
            warn!(output = oid.0, "gamma after power on failed: {err}");
        }
    }

    /// Frame callbacks for outputs that have no flip coming: a client that asks for a frame
    /// without new content gets one when the next vblank would have been (once a second on a dark
    /// output), instead of the output redrawing to make a vblank.
    ///
    /// Since step 7a a commit that only asks for a frame draws nothing, so this is also how such a
    /// client is paced on a lit output. `state.frame_callbacks_waiting` (set by a commit that adds
    /// a callback) keeps the walk over visible surfaces out of every dispatch: once no output owes
    /// an answer it is cleared, and a callback of a surface no output draws (a hidden workspace)
    /// waits for the frame that shows it without keeping a timer running.
    fn send_idle_frame_callbacks(&mut self, state: &mut PoiseState) {
        if !state.frame_callbacks_waiting {
            return;
        }
        let now = Instant::now();
        let time_ms = state.now_ms() as u32;
        let mut owed = false;
        for p in self.presenters_mut() {
            let Some(interval) = p.idle_frame_interval(DARK_FRAME_INTERVAL) else {
                // A flip is coming: its vblank answers them.
                continue;
            };
            if !state.has_frame_callbacks_waiting(p.output_id) {
                continue;
            }
            if now.saturating_duration_since(p.frame_done_at) >= interval {
                state.send_frame_callbacks_for_output(p.output_id, time_ms);
                p.frame_done_at = now;
            } else {
                owed = true;
            }
        }
        state.frame_callbacks_waiting = owed;
    }

    /// Set the output's ramp: on the CRTC, or in Poise's own last pass while the output is HDR.
    fn write_gamma(&mut self, output: poise_types::OutputId) -> Result<(), String> {
        let table = self.gamma_tables.get(&output);
        let mut hdr = false;
        if let Some(p) = self
            .gpus
            .values_mut()
            .flat_map(|g| g.outputs.values_mut())
            .find(|p| p.output_id == output)
        {
            hdr = p.hdr.on();
            let ramp = table.filter(|_| hdr).map(|t| Arc::from(t.as_slice()));
            p.set_hdr_ramp(ramp);
        }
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
        let table = match self.gamma_tables.get(&output).filter(|_| !hdr) {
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

    /// Before a VT switch: whoever draws next gets an SDR screen.
    fn leave_hdr(&mut self) {
        for p in self.presenters_mut() {
            p.hdr.leave(p.surface.device_fd(), p.connector);
            p.needs_redraw |= p.hdr.is_dirty();
        }
    }

    fn on_pause_session(&mut self, state: &mut PoiseState) {
        info!("libseat paused session (VT switched away or suspending); dropping DRM master");
        self.session_active = false;
        self.session_pauses += 1;
        // The first frame on return is the lock.
        state.cut_lock_fade("the session is paused");
        // Keys and buttons down now are released for clients, and new input waits for drawing.
        state.hold_input();
        self.paused_at = Some(Instant::now());
        self.emergency.reset();
        self.libinput.suspend();
        for gpu in self.gpus.values_mut() {
            gpu.drm.pause();
        }
        self.release_gpu_memory(state);
        if let Some((restore, _)) = &mut self.gpu_restore {
            restore.leave();
        }
    }

    /// Free GPU memory that the next frame can make again, so less of it goes to swap while
    /// another session has the screens, and less comes back on return.
    fn release_gpu_memory(&mut self, state: &mut PoiseState) {
        if self.gpu_restore.as_ref().is_some_and(|(r, _)| r.is_busy()) {
            // GL work now would wait for the helper.
            debug!("GPU restore still running; keeping GPU memory");
            return;
        }
        let Some(took) = self.free_rebuildable(state, true) else {
            return;
        };
        // Mesa keeps what was freed in its cache as purgeable: the kernel drops it, not swaps it.
        let memory = self.primary_gpu_memory();
        info!(
            took_ms = took.as_millis() as u64,
            gpu_total_kib = memory.map(|m| m.total_kib),
            gpu_purgeable_kib = memory.map(|m| m.purgeable_kib),
            "freed rebuildable GPU memory on pause"
        );
    }

    /// Free the render targets, pyramids and texture imports of the primary GPU, which the next
    /// frame makes again as far as it needs them, and with `swapchains` the swapchains' buffers too (only while
    /// nothing is on screen). `None` when there is no GPU to free on.
    fn free_rebuildable(&mut self, state: &mut PoiseState, swapchains: bool) -> Option<Duration> {
        let gpu = self.primary_gpu_id.and_then(|id| self.gpus.get_mut(&id))?;
        let started = Instant::now();
        // The GPU brings back every buffer it knows before it draws anything, also those of windows
        // that the next frame does not show.
        state.forget_dmabuf_textures();
        if let Err(err) = gpu.gles_backend.release_rebuildable(&mut gpu.renderer) {
            warn!("freeing render targets failed: {err}");
        }
        if let Err(err) = gpu.renderer.cleanup_texture_cache() {
            warn!("freeing texture cache failed: {err}");
        }
        if let Some(scene) = &mut gpu.vulkan {
            let wanted = &state.vulkan_textures;
            scene.vk.retain_textures(|id| wanted.contains(&id));
            scene.vk.release_rebuildable();
            if let Err(err) = scene.vk.trim(Duration::ZERO) {
                warn!("freeing Vulkan memory failed: {err}");
            }
        }
        if swapchains {
            for presenter in gpu.outputs.values_mut() {
                presenter.swapchain.reset_buffers();
            }
        }
        Some(started.elapsed())
    }

    /// Whether nothing shows the desktop: the lock covers every screen at rest (confirmed, no
    /// fade), or no screen is lit.
    fn desktop_hidden(&self, state: &PoiseState) -> bool {
        state.lock_covers_screens() || !self.presenters().any(|p| p.power.lit())
    }

    /// Free the hidden desktop's GPU memory once it has been hidden for a while
    /// (`hidden_release`), and note the frames that make it again when it shows.
    fn step_hidden_release(&mut self, state: &mut PoiseState) {
        if self.gpu_restoring() || self.gpu_restore.as_ref().is_some_and(|(r, _)| r.is_busy()) {
            return;
        }
        let hidden = self.desktop_hidden(state);
        match self.hidden_release.step(hidden, Instant::now()) {
            hidden_release::Step::Nothing => {}
            hidden_release::Step::Release => {
                let before = self.primary_gpu_memory();
                let Some(took) = self.free_rebuildable(state, false) else {
                    return;
                };
                info!(
                    took_ms = took.as_millis() as u64,
                    locked = state.is_session_locked(),
                    gpu_total_kib = before.map(|m| m.total_kib),
                    gpu_evicted_kib = before.map(GpuMemory::evicted_kib),
                    "freed the hidden desktop's GPU memory"
                );
            }
            hidden_release::Step::Trim { round } => {
                self.trim_freed_buffers(round, "the hidden desktop's");
            }
            hidden_release::Step::Shown => {
                for gpu in self.gpus.values_mut() {
                    for presenter in gpu.outputs.values_mut() {
                        presenter.log_rebuild_frame = true;
                    }
                }
            }
        }
        self.step_dark_release(state);
    }

    /// After a release, let go of what it freed (`hidden_release`: round 1 has Mesa mark its
    /// cached buffers purgeable, round 2 has it close them).
    fn trim_freed_buffers(&mut self, round: u8, whose: &str) {
        if let Some(gpu) = self.primary_gpu_id.and_then(|id| self.gpus.get_mut(&id)) {
            // SAFETY: `with_context` makes the renderer's context current.
            let _ = gpu
                .renderer
                .with_context(|gl| unsafe { poise_render::gles::trim_freed_buffers(gl) })
                .map_err(|err| warn!("trimming freed GPU buffers failed: {err}"));
            // What hidden windows had uploaded went to the GPU with the release, and the
            // freed images waited for it. No frame may come for a long time to free them.
            if let Some(scene) = &mut gpu.vulkan {
                scene.release_uploads();
            }
        }
        let after = self.primary_gpu_memory();
        info!(
            round,
            gpu_total_kib = after.map(|m| m.total_kib),
            gpu_purgeable_kib = after.map(|m| m.purgeable_kib),
            gpu_evicted_kib = after.map(GpuMemory::evicted_kib),
            "let Mesa give {whose} buffers back"
        );
        // The rest of the total is the screens' own buffers and what the drivers keep.
        if let Some(scene) = self
            .primary_gpu_id
            .and_then(|id| self.gpus.get(&id)?.vulkan.as_ref())
        {
            info!(memory = %scene.memory_json(), "what the renderer still holds, in bytes");
        }
    }

    /// Frees the screens' own buffers once all screens have been dark for a while, with what an
    /// earlier release under the lock left or the lock screen has made since. The swapchain's
    /// GBM buffers are scanout buffers, which Mesa never caches: they close at once (once idle).
    /// The rest of the release (effect targets) goes through Mesa's cache like any other, so the
    /// two trims follow here as well.
    fn step_dark_release(&mut self, state: &mut PoiseState) {
        let dark = !self.presenters().any(|p| p.power.lit());
        match self.dark_release.step(dark, Instant::now()) {
            hidden_release::Step::Release => {
                if let Some(took) = self.free_rebuildable(state, true) {
                    info!(
                        took_ms = took.as_millis() as u64,
                        "freed the dark screens' buffers"
                    );
                }
            }
            hidden_release::Step::Trim { round } => {
                self.trim_freed_buffers(round, "the dark screens'");
            }
            hidden_release::Step::Nothing | hidden_release::Step::Shown => {}
        }
    }

    fn on_activate_session(&mut self, state: &mut PoiseState) {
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
        let started = Instant::now();
        self.springs.restart(crate::desktop_compat::monotonic_now());
        if let Err(err) = self.libinput.resume() {
            warn!("failed to resume libinput on VT activation: {err:?}");
        }
        let input_done = Instant::now();
        let (mut devices, mut scan) = (Duration::ZERO, Duration::ZERO);
        let dev_ids: Vec<libc::dev_t> = self.gpus.keys().copied().collect();
        for dev_id in &dev_ids {
            let t = Instant::now();
            if let Some(gpu) = self.gpus.get_mut(dev_id) {
                // No retry here: in a login session logind takes the card back, once, and does not
                // say when that fails. The kernel refuses Poise (EACCES); only releasing and taking the
                // device anew could help.
                if let Err(err) = gpu.drm.activate(true) {
                    warn!(?dev_id, "failed to reactivate DRM device: {err}");
                }
                for presenter in gpu.outputs.values_mut() {
                    presenter.reset_after_vt_switch();
                }
            }
            let t2 = Instant::now();
            devices += t2 - t;
            self.scan_gpu_connectors(state, *dev_id);
            scan += t2.elapsed();
        }
        let t = Instant::now();
        self.apply_output_power(state);
        let power = t.elapsed();
        let with_gamma: Vec<poise_types::OutputId> = self.gamma_tables.keys().copied().collect();
        for oid in with_gamma {
            if let Err(err) = self.write_gamma(oid) {
                warn!(
                    output = oid.0,
                    "re-applying gamma after VT switch failed: {err}"
                );
            }
        }
        let memory = self.primary_gpu_memory();
        info!(
            input_ms = (input_done - started).as_millis() as u64,
            devices_ms = devices.as_millis() as u64,
            scan_ms = scan.as_millis() as u64,
            power_ms = power.as_millis() as u64,
            total_ms = started.elapsed().as_millis() as u64,
            gpu_total_kib = memory.map(|m| m.total_kib),
            gpu_purgeable_kib = memory.map(|m| m.purgeable_kib),
            gpu_evicted_kib = memory.map(GpuMemory::evicted_kib),
            "session back"
        );
        // The first GPU work brings back every buffer the kernel pushed out, which can block for
        // seconds. The helper does it; the screens stay dark and input waits until it is done.
        let now = Instant::now();
        match self.gpu_restore.as_mut().map(|(r, _)| r.begin(now)) {
            Some(true) => {
                info!(
                    limit_s = RESTORE_LIMIT.as_secs(),
                    "bringing GPU memory back before drawing; input waits"
                );
            }
            Some(false) => {
                warn!("GPU restore helper is gone; drawing directly, which may block");
                self.resume_drawing(state);
            }
            None => self.resume_drawing(state),
        }
    }

    fn primary_gpu_memory(&self) -> Option<GpuMemory> {
        use std::os::fd::{AsFd, AsRawFd};
        let gpu = self.gpus.get(&self.primary_gpu_id?)?;
        GpuMemory::of_process(gpu.drm.device_fd().as_fd().as_raw_fd())
    }

    /// Whether drawing waits for the helper.
    fn gpu_restoring(&self) -> bool {
        self.gpu_restore
            .as_ref()
            .is_some_and(|(r, _)| r.is_waiting())
    }

    fn on_gpu_restored(&mut self, state: &mut PoiseState, finished: gpu_restore::Finished) {
        let Some((restore, _)) = &mut self.gpu_restore else {
            return;
        };
        match restore.finish(finished, Instant::now()) {
            None => return,
            Some(Outcome::Restored(took)) => {
                let memory = self.primary_gpu_memory();
                info!(
                    took_ms = took.as_millis() as u64,
                    gpu_evicted_kib = memory.map(GpuMemory::evicted_kib),
                    "GPU memory restored; drawing"
                );
            }
            Some(Outcome::Failed(err)) => {
                warn!("GPU restore failed ({err}); drawing directly, which may block");
            }
        }
        self.resume_drawing(state);
    }

    /// Draw every screen from the current state, the lock included, and let input through.
    fn resume_drawing(&mut self, state: &mut PoiseState) {
        state.resume_input();
        state.scene.damage.mark_full();
        self.distribute_scene_damage(state);
        self.render_dirty_outputs(state);
    }

    /// `poise_test_session pause|resume`: what a VT switch does, without one.
    fn test_session_switch(&mut self, state: &mut PoiseState, active: bool) {
        if !self.test_session_switches {
            warn!("poise_test_session needs LIBSEAT_BACKEND=noop; ignored");
            return;
        }
        if let Some(host) = self.session.host() {
            // The host plays the seat; it answers with `Pause` or `Activate`.
            host.test_session(active);
            return;
        }
        match (self.session_active, active) {
            (true, false) => self.on_pause_session(state),
            (false, true) => self.on_activate_session(state),
            _ => {}
        }
    }

    fn handle_drm_event(
        &mut self,
        state: &mut PoiseState,
        dev_id: libc::dev_t,
        event: DrmEvent,
        metadata: Option<DrmEventMetadata>,
    ) {
        match event {
            DrmEvent::VBlank(crtc_handle) => {
                // Whatever made another output's commit busy on this device may be done now.
                if let Some(gpu) = self.gpus.get_mut(&dev_id) {
                    for presenter in gpu.outputs.values_mut() {
                        presenter.stats.vblank_on_device();
                    }
                }
                // Real kernel VBlank timestamp + accurate per-output presentation flags.
                let (timestamp, hw_seq, has_hw_clock) = match metadata {
                    Some(meta) => match meta.time {
                        DrmEventTime::Monotonic(ts) => (ts, Some(u64::from(meta.sequence)), true),
                        DrmEventTime::Realtime(_) => (
                            crate::desktop_compat::monotonic_now(),
                            Some(u64::from(meta.sequence)),
                            false,
                        ),
                    },
                    None => (crate::desktop_compat::monotonic_now(), None, false),
                };
                let kernel_flip = has_hw_clock.then_some(timestamp);
                let info = self
                    .gpus
                    .get_mut(&dev_id)
                    .and_then(|gpu| gpu.outputs.get_mut(&crtc_handle))
                    .map(|presenter| {
                        let was_direct = presenter.on_vblank(kernel_flip);
                        let frame = health::refresh_period(mode_refresh_mhz(&presenter.mode));
                        (
                            presenter.output_id,
                            was_direct,
                            presenter.needs_work(),
                            frame,
                        )
                    });
                let Some((output_id, was_direct_scanout, mut should_render, frame)) = info else {
                    return;
                };

                self.try_confirm_lock(state);

                let mut flags = wp_presentation_feedback::Kind::Vsync
                    | wp_presentation_feedback::Kind::HwCompletion;
                if has_hw_clock {
                    flags |= wp_presentation_feedback::Kind::HwClock;
                }
                if was_direct_scanout {
                    flags |= wp_presentation_feedback::Kind::ZeroCopy;
                }
                let frame_time_ms = if has_hw_clock {
                    timestamp.as_millis() as u32
                } else {
                    state.now_ms() as u32
                };

                state.send_frame_callbacks_for_output(output_id, frame_time_ms);
                state.send_presentation_feedback_for_output(output_id, timestamp, hw_seq, flags);

                // Drive active animations directly from VBlank so springs run smoothly at exact
                // monitor refresh rate with zero perpetual timer wakeups.
                // While the pointer holds a window too: motion handled since the last pass moved the
                // cursor, and the frame below must show the window at that same position.
                let animating = state.scene.has_active_animations();
                let held = state.plan.dragging
                    && self.session_active
                    && self.pointer_presenter(state) == Some((dev_id, crtc_handle));
                if held && self.draw_later(dev_id, crtc_handle, kernel_flip) {
                    // Drawn by `post_dispatch` when it is due, with where the pointer is then.
                    return;
                }
                let started = held.then(crate::desktop_compat::monotonic_now);
                // The look's own effects too: what a pass between two refreshes made of them is
                // older than this frame.
                if self.session_active
                    && (animating || state.plan.dragging || state.look_animating())
                {
                    let dt = if animating {
                        let follows = self.refresh_to_follow(dev_id, crtc_handle, timestamp);
                        self.springs.to_refresh(follows, frame)
                    } else {
                        0.0
                    };
                    state.sync_scene(dt);
                    self.springs.ran(state.scene.has_active_animations());
                    state.rebase_pointer();
                    self.distribute_scene_damage(state);
                    should_render = self
                        .gpus
                        .get(&dev_id)
                        .and_then(|g| g.outputs.get(&crtc_handle))
                        .is_some_and(KmsOutputPresenter::needs_work);
                }

                if should_render && self.session_active {
                    self.render_single_output(state, dev_id, crtc_handle);
                    if let Some(read) = started {
                        self.drew_held(dev_id, crtc_handle, read);
                    }
                }
            }
            DrmEvent::Error(err) => {
                self.drm_errors += 1;
                error!(
                    ?dev_id,
                    total_errors = self.drm_errors,
                    "DRM device event error (GPU reset or device lost?): {err}"
                );
                if let Some(gpu) = self.gpus.get_mut(&dev_id) {
                    for presenter in gpu.outputs.values_mut() {
                        presenter.pending_damage.mark_full();
                        presenter.needs_redraw = true;
                    }
                }
            }
        }
    }

    /// The lit output that the pointer is on.
    fn pointer_presenter(&self, state: &PoiseState) -> Option<(libc::dev_t, crtc::Handle)> {
        let output = state.output_at(state.pointer_pos)?;
        self.gpus.iter().find_map(|(&dev, gpu)| {
            let (&crtc, _) = gpu
                .outputs
                .iter()
                .find(|(_, p)| p.output_id == output && p.power.lit())?;
            Some((dev, crtc))
        })
    }

    /// After a refresh at `flip`, while the pointer holds something: put the next frame of this
    /// output off, so that it shows the newest place of the pointer that the next refresh can
    /// show. `false` when it has to be drawn at once.
    fn draw_later(
        &mut self,
        dev_id: libc::dev_t,
        crtc: crtc::Handle,
        flip: Option<Duration>,
    ) -> bool {
        let presenter = self
            .gpus
            .get_mut(&dev_id)
            .and_then(|gpu| gpu.outputs.get_mut(&crtc));
        let (Some(p), Some(flip)) = (presenter, flip) else {
            return false;
        };
        // With variable refresh the screen waits for the frame, not the frame for the screen.
        if p.vrr.active() || p.vblank_pending {
            return false;
        }
        p.last_refresh = Some(flip);
        let wait = p
            .late_draw
            .wait(health::refresh_period(mode_refresh_mhz(&p.mode)));
        let since = crate::desktop_compat::monotonic_now().saturating_sub(flip);
        let left = wait.saturating_sub(since);
        if left.is_zero() {
            return false;
        }
        p.draw_at = Some(Instant::now() + left);
        true
    }

    /// The outputs whose put-off frame is due now. They may draw from here on.
    fn take_due_frames(&mut self) -> Vec<(libc::dev_t, crtc::Handle)> {
        let mut due = Vec::new();
        if self.presenters().all(|p| p.draw_at.is_none()) {
            return due;
        }
        let now = Instant::now();
        for (&dev, gpu) in &mut self.gpus {
            for (&crtc, p) in &mut gpu.outputs {
                if p.draw_at.is_some_and(|at| at <= now) {
                    p.draw_at = None;
                    due.push((dev, crtc));
                }
            }
        }
        due
    }

    /// A frame of a drag was drawn, with the pointer as it was at `read`: when it went out, note
    /// what it cost and which refresh it is for.
    fn drew_held(&mut self, dev_id: libc::dev_t, crtc: crtc::Handle, read: Duration) {
        let Some(p) = self
            .gpus
            .get_mut(&dev_id)
            .and_then(|gpu| gpu.outputs.get_mut(&crtc))
            .filter(|p| p.vblank_pending)
        else {
            return;
        };
        let period = health::refresh_period(mode_refresh_mhz(&p.mode));
        let took = crate::desktop_compat::monotonic_now().saturating_sub(read);
        p.late_draw.drew(took);
        // Only right after a refresh is it known when the next one is.
        if let Some(refresh) = p.last_refresh.take() {
            let waited = read.saturating_sub(refresh);
            if waited < period {
                p.late_draw.aimed(refresh + period, read, waited);
            }
        }
    }

    /// Whether a frame for the output under the pointer comes by itself (its refresh or its
    /// timer), so that motion of what the pointer holds waits for it.
    fn held_frame_comes(&self, state: &PoiseState) -> bool {
        state.held_motion_waits()
            && self
                .pointer_presenter(state)
                .and_then(|(dev, crtc)| self.gpus.get(&dev)?.outputs.get(&crtc))
                .is_some_and(|p| p.vblank_pending || p.draw_at.is_some())
    }

    fn handle_libinput_event(
        &mut self,
        state: &mut PoiseState,
        event: SmithayInputEvent<LibinputInputBackend>,
    ) {
        // Suspending libinput removes every device.
        if !self.session_active && !matches!(event, SmithayInputEvent::DeviceRemoved { .. }) {
            return;
        }
        // While nothing is drawn, only keys (VT switch, emergency exit) and buttons (to drop
        // their releases too) are looked at; motion, scrolling and gestures would go blind.
        if state.input_held
            && !matches!(
                event,
                SmithayInputEvent::Keyboard { .. }
                    | SmithayInputEvent::PointerButton { .. }
                    | SmithayInputEvent::SwitchToggle { .. }
                    | SmithayInputEvent::DeviceAdded { .. }
                    | SmithayInputEvent::DeviceRemoved { .. }
            )
        {
            return;
        }
        match event {
            SmithayInputEvent::Keyboard { event } => {
                if event.state() == KeyState::Pressed
                    && let Some(id) = self.input_device_id(&event.device())
                {
                    state.typed_on(id);
                }
                match state.physical_key(
                    &mut self.emergency,
                    event.key_code(),
                    event.state(),
                    event.time_msec(),
                ) {
                    PhysicalKey::Done => {}
                    PhysicalKey::EmergencyExit => {
                        error!("emergency exit chord (Ctrl+Alt+Shift+Escape) pressed; exiting");
                        safety::request_shutdown();
                        state.running = false;
                    }
                    PhysicalKey::SwitchVt(vt) => {
                        self.leave_hdr();
                        if let Err(err) = self.session.change_vt(vt) {
                            warn!(vt, "libseat change_vt failed: {err}");
                        }
                    }
                }
            }
            SmithayInputEvent::PointerMotion { event } => {
                let before = state.pointer_pos;
                state.forward_relative_pointer_motion(
                    event.delta_x(),
                    event.delta_y(),
                    event.delta_x_unaccel(),
                    event.delta_y_unaccel(),
                    event.time(),
                );
                // Locked pointer does not move; when it DOES move, mark ONLY cursor_dirty on the
                // affected output(s) — never full primary-plane redraw across all monitors.
                if state.pointer_pos != before {
                    self.mark_cursor_dirty_for_motion(state, before, state.pointer_pos);
                }
            }
            SmithayInputEvent::GestureSwipeBegin { event } => {
                state.gesture_swipe_begin(event.fingers(), event.time_msec());
            }
            SmithayInputEvent::GestureSwipeUpdate { event } => {
                state.gesture_swipe_update(event.delta_x(), event.delta_y(), event.time_msec());
            }
            SmithayInputEvent::GestureSwipeEnd { event } => {
                state.gesture_swipe_end(event.cancelled(), event.time_msec());
            }
            SmithayInputEvent::GesturePinchBegin { event } => {
                state.gesture_pinch_begin(event.fingers(), event.time_msec());
            }
            SmithayInputEvent::GesturePinchUpdate { event } => {
                state.gesture_pinch_update(
                    event.delta_x(),
                    event.delta_y(),
                    event.scale(),
                    event.rotation(),
                    event.time_msec(),
                );
            }
            SmithayInputEvent::GesturePinchEnd { event } => {
                state.gesture_pinch_end(event.cancelled(), event.time_msec());
            }
            SmithayInputEvent::GestureHoldBegin { event } => {
                state.gesture_hold_begin(event.fingers(), event.time_msec());
            }
            SmithayInputEvent::GestureHoldEnd { event } => {
                state.gesture_hold_end(event.cancelled(), event.time_msec());
            }
            SmithayInputEvent::PointerMotionAbsolute { event } => {
                let before = state.pointer_pos;
                let bounds = state
                    .total_output_bounds()
                    .unwrap_or_else(|| state.output_rect());
                let x = bounds.x + event.x_transformed(bounds.w.round().max(1.0) as i32) as f32;
                let y = bounds.y + event.y_transformed(bounds.h.round().max(1.0) as i32) as f32;
                state.forward_pointer_motion(Point::new(x, y), event.time_msec());
                if state.pointer_pos != before {
                    self.mark_cursor_dirty_for_motion(state, before, state.pointer_pos);
                }
            }
            SmithayInputEvent::PointerButton { event } => {
                state.physical_button(
                    event.button_code(),
                    event.state() == ButtonState::Pressed,
                    event.time_msec(),
                );
            }
            SmithayInputEvent::PointerAxis { event } => {
                let mut scroll = Scroll::new(event.time_msec(), event.source());
                for axis in [Axis::Horizontal, Axis::Vertical] {
                    scroll.add(axis, event.amount(axis), event.amount_v120(axis));
                }
                if let Some(id) = self.input_device_id(&event.device()) {
                    state.scroll_by(id, scroll);
                }
            }
            SmithayInputEvent::SwitchToggle { event } => {
                if let Some(Switch::Lid) = SwitchToggleEvent::switch(&event) {
                    let trigger = match SwitchToggleEvent::state(&event) {
                        SwitchState::On => "lid:on",
                        SwitchState::Off => "lid:off",
                    };
                    info!(trigger, "lid switch toggled");
                    state.handle_switch_trigger(trigger);
                }
            }
            SmithayInputEvent::DeviceAdded { mut device } => {
                debug!(device = %device.name(), "libinput device added");
                let id = state.input_device_added(NewDevice {
                    name: device.name().to_owned(),
                    vendor: device.id_vendor(),
                    product: device.id_product(),
                    types: libinput_config::types_of(&device),
                    hardware: true,
                });
                let in_force = libinput_config::configure(&mut device, &state.input_settings(id));
                state.input_device_set(id, in_force);
                state.world_device_added(&device);
                crate::keyboard_leds::update_device_leds(
                    std::slice::from_mut(&mut device),
                    state.keyboard_leds.state(),
                );
                self.add_screen_device(state, &device);
                self.input_devices.push((device, id));
            }
            SmithayInputEvent::DeviceRemoved { device } => {
                debug!(device = %device.name(), "libinput device removed");
                state.world_device_removed(&device);
                if let Some(id) = self.input_device_id(&device) {
                    state.input_device_removed(id);
                }
                self.input_devices.retain(|(d, _)| *d != device);
                self.remove_screen_device(state, &device);
            }
            SmithayInputEvent::TouchDown { event } => {
                if let Some(id) = self.screen_device(&event.device(), ScreenInputKind::Touch) {
                    let (x, y) = (event.x_transformed(1), event.y_transformed(1));
                    state.touch_down(id, event.slot().into(), x, y, event.time_msec());
                }
            }
            SmithayInputEvent::TouchMotion { event } => {
                if let Some(id) = self.screen_device(&event.device(), ScreenInputKind::Touch) {
                    let (x, y) = (event.x_transformed(1), event.y_transformed(1));
                    state.touch_motion(id, event.slot().into(), x, y, event.time_msec());
                }
            }
            SmithayInputEvent::TouchUp { event } => {
                if let Some(id) = self.screen_device(&event.device(), ScreenInputKind::Touch) {
                    state.touch_up(id, event.slot().into(), event.time_msec());
                }
            }
            // Also a palm, and a finger while a pen of the same screen is near it.
            SmithayInputEvent::TouchCancel { event } => {
                if let Some(id) = self.screen_device(&event.device(), ScreenInputKind::Touch) {
                    state.touch_cancel(id, event.slot().into(), event.time_msec());
                }
            }
            SmithayInputEvent::TouchFrame { .. } => state.touch_frame(),
            SmithayInputEvent::TabletToolProximity { event } => {
                let near = event.state() == ProximityState::In;
                self.pen(state, &event, |state, pen| state.pen_near(pen, near));
            }
            SmithayInputEvent::TabletToolAxis { event } => {
                self.pen(state, &event, |state, pen| state.pen_moved(pen));
            }
            SmithayInputEvent::TabletToolTip { event } => {
                let down = TabletToolTipEvent::tip_state(&event) == TabletToolTipState::Down;
                self.pen(state, &event, |state, pen| state.pen_tip(pen, down));
            }
            SmithayInputEvent::TabletToolButton { event } => {
                let pressed = TabletToolButtonEvent::button_state(&event) == ButtonState::Pressed;
                self.pen(state, &event, |state, pen| {
                    state.pen_button(pen, event.button(), pressed);
                });
            }
            _ => {}
        }
    }

    fn input_device_id(&self, device: &libinput_rs::Device) -> Option<u32> {
        let mut all = self.input_devices.iter();
        all.find(|(d, _)| d == device).map(|(_, id)| *id)
    }

    fn add_screen_device(&mut self, state: &mut PoiseState, device: &libinput_rs::Device) {
        for (capability, kind) in [
            (DeviceCapability::Touch, ScreenInputKind::Touch),
            (DeviceCapability::TabletTool, ScreenInputKind::Pen),
        ] {
            if !device.has_capability(capability) {
                continue;
            }
            let path = std::fs::canonicalize(format!("/sys/class/input/{}", device.sysname()));
            let id = state.screen_device_added(ScreenDevice {
                kind,
                name: device.name().to_owned(),
                vendor: device.id_vendor(),
                product: device.id_product(),
                builtin: path.is_ok_and(|p| ScreenDevice::is_builtin(&p)),
                size_mm: device.size(),
            });
            self.screen_devices.push((device.clone(), kind, id));
        }
    }

    fn remove_screen_device(&mut self, state: &mut PoiseState, device: &libinput_rs::Device) {
        let (gone, left): (Vec<_>, Vec<_>) = std::mem::take(&mut self.screen_devices)
            .into_iter()
            .partition(|(d, ..)| d == device);
        self.screen_devices = left;
        for (_, _, id) in gone {
            // Two of the same model share a number.
            if !self.screen_devices.iter().any(|(.., other)| *other == id) {
                state.screen_device_removed(id);
            }
        }
    }

    fn screen_device(&self, device: &libinput_rs::Device, kind: ScreenInputKind) -> Option<u32> {
        let mut all = self.screen_devices.iter();
        all.find(|(d, k, _)| d == device && *k == kind)
            .map(|(.., id)| *id)
    }

    /// Hand a pen's event to the state, and redraw the cursor, which follows the pen.
    fn pen<E: TabletToolEvent<LibinputInputBackend>>(
        &mut self,
        state: &mut PoiseState,
        event: &E,
        handle: impl FnOnce(&mut PoiseState, &PenEvent),
    ) {
        let Some(device) = self.screen_device(&event.device(), ScreenInputKind::Pen) else {
            return;
        };
        let tilted = event.tilt_x_has_changed() || event.tilt_y_has_changed();
        let axes = PenAxes {
            pressure: event.pressure_has_changed().then(|| event.pressure()),
            distance: event.distance_has_changed().then(|| event.distance()),
            tilt: tilted.then(|| event.tilt()),
            rotation: event.rotation_has_changed().then(|| event.rotation()),
            slider: event.slider_has_changed().then(|| event.slider_position()),
            wheel: event
                .wheel_has_changed()
                .then(|| (event.wheel_delta(), event.wheel_delta_discrete())),
        };
        let pen = PenEvent {
            device,
            tool: event.tool(),
            at: (event.x_transformed(1), event.y_transformed(1)),
            delta: (event.delta_x(), event.delta_y()),
            axes,
            time: event.time_msec(),
        };
        let before = state.pointer_pos;
        handle(state, &pen);
        if state.pointer_pos != before {
            self.mark_cursor_dirty_for_motion(state, before, state.pointer_pos);
        }
    }

    fn mark_all_outputs_full_redraw(&mut self) {
        for gpu in self.gpus.values_mut() {
            for presenter in gpu.outputs.values_mut() {
                presenter.pending_damage.mark_full();
                presenter.needs_redraw = true;
            }
        }
    }

    /// Mark `cursor_dirty` ONLY on outputs whose bounds intersect the old or new cursor location
    /// (or that still display a hardware cursor that must be hidden). Does NOT mark `needs_redraw`.
    fn mark_cursor_dirty_for_motion(&mut self, state: &PoiseState, before: Point, after: Point) {
        let before_box = cursor_hit_box(before);
        let after_box = cursor_hit_box(after);
        for gpu in self.gpus.values_mut() {
            for presenter in gpu.outputs.values_mut() {
                let Some(out_rect) = state.output_rect_for(presenter.output_id) else {
                    continue;
                };
                if out_rect.intersects(before_box)
                    || out_rect.intersects(after_box)
                    || presenter.last_hardware_cursor
                {
                    presenter.cursor_dirty = true;
                }
            }
        }
    }

    /// Mark `cursor_dirty` on outputs intersecting `pos` (or currently showing a cursor) when the
    /// cursor image/shape changes.
    fn mark_cursor_dirty_at(&mut self, state: &PoiseState, pos: Point) {
        let hit = cursor_hit_box(pos);
        for gpu in self.gpus.values_mut() {
            for presenter in gpu.outputs.values_mut() {
                let Some(out_rect) = state.output_rect_for(presenter.output_id) else {
                    continue;
                };
                if out_rect.intersects(hit) || presenter.last_hardware_cursor {
                    presenter.cursor_dirty = true;
                }
            }
        }
    }

    /// Distribute accumulated global scene damage into each output's private `pending_damage`
    /// tracker, then clear the global tracker.
    ///
    /// Because each output owns its own `pending_damage`, an output returning `WaitingVBlank`
    /// never loses its pending damage when another output renders.
    fn distribute_scene_damage(&mut self, state: &mut PoiseState) {
        record_damage(state);
        if state.is_session_locked() && !state.lock_covers_screens() {
            // Every frame until the lock is confirmed is drawn whole on every output, so no buffer
            // keeps a part of the desktop; but only when something changed, not every turn. After
            // that the lock is damaged like any other content.
            if state.scene.damage.is_dirty() {
                self.mark_all_outputs_full_redraw();
                state.scene.damage.clear();
            }
            return;
        }
        if !state.scene.damage.is_dirty() {
            return;
        }
        for gpu in self.gpus.values_mut() {
            for presenter in gpu.outputs.values_mut() {
                let Some(out_rect) = state.output_rect_for(presenter.output_id) else {
                    continue;
                };
                let clipped = state.scene.damage.clipped(out_rect);
                if !clipped.is_empty() {
                    for r in clipped {
                        presenter.pending_damage.add_rect(r);
                    }
                    presenter.needs_redraw = true;
                }
            }
        }
        state.scene.damage.clear();
    }

    /// Upload pending `wl_shm` and `wp_single_pixel_buffer_v1` buffers into the primary GPU
    /// renderer. Client DMA-BUFs are NOT eagerly imported here — they are imported lazily inside
    /// `render_and_present` only when GLES3 actually composites them (skipping Direct Scanout).
    fn upload_pending_shm_textures(&mut self, state: &mut PoiseState) {
        let Some(primary_id) = self.primary_gpu_id else {
            return;
        };
        let Some(gpu) = self.gpus.get_mut(&primary_id) else {
            return;
        };
        match &mut gpu.vulkan {
            Some(scene) => scene.flush_uploads(state),
            None => flush_pending_shm_uploads_gles(&mut gpu.renderer, state),
        }
    }

    /// Confirm a pending session lock once no screen shows a frame from before it. Also called
    /// without a vblank: an output can go away or be dark, and then no flip will come.
    fn try_confirm_lock(&self, state: &mut PoiseState) {
        let since = state.session_locking_since();
        let mut shown = true;
        for presenter in self.presenters() {
            shown &= !since.is_some_and(|t| presenter.holds_back_lock(t));
        }
        // While switched away another VT has the screens; coming back starts with a new frame.
        state.confirm_session_lock(shown || !self.session_active);
    }

    fn post_dispatch(&mut self, state: &mut PoiseState) {
        if let Some(host) = self.session.host().cloned() {
            for signal in host.take_signals() {
                match signal {
                    SeatSignal::Pause if self.session_active => {
                        self.on_pause_session(state);
                        host.paused();
                    }
                    // Already paused (a test switch): the host still waits for the answer.
                    SeatSignal::Pause => host.paused(),
                    SeatSignal::Activate if !self.session_active => {
                        self.on_activate_session(state);
                    }
                    SeatSignal::Activate => {}
                }
            }
        }
        if let Some(active) = state.test_session_switch.take() {
            self.test_session_switch(state, active);
        }
        if !self.session_active {
            self.try_confirm_lock(state);
            return;
        }
        if let Some((restore, _)) = &mut self.gpu_restore
            && restore.give_up(Instant::now())
        {
            warn!(
                limit_s = RESTORE_LIMIT.as_secs(),
                "GPU memory still not back; drawing anyway, which may block"
            );
            self.resume_drawing(state);
        }
        self.recover_lost_flips();
        self.log_health_periodically();

        self.apply_output_power(state);
        self.step_hidden_release(state);

        // Re-apply libinput settings (tap, natural scroll, accel...) after a config reload.
        let generation = state.input_protocols.input_config_generation;
        if generation != self.applied_input_generation {
            self.applied_input_generation = generation;
            for (device, id) in &mut self.input_devices {
                let in_force = libinput_config::configure(device, &state.input_settings(*id));
                state.input_device_set(*id, in_force);
            }
            info!(
                devices = self.input_devices.len(),
                "libinput devices re-configured"
            );
        }
        // Caps/Num/Scroll Lock lights on every keyboard, as sway does.
        if state.keyboard_leds.generation() != self.applied_led_generation {
            self.applied_led_generation = state.keyboard_leds.generation();
            crate::keyboard_leds::update_device_leds(
                self.input_devices.iter_mut().map(|(device, _)| device),
                state.keyboard_leds.state(),
            );
        }
        if !state.output_mgmt.test_monitors.is_empty() {
            self.take_test_monitors(state);
        }
        if state.output_mgmt.has_work() {
            self.process_output_requests(state);
        }
        // After the changes to outputs above, which decide who has to show a lock frame.
        self.try_confirm_lock(state);

        // Scripted pointer motion (`seat - cursor move|set`), handled on the exact same cursor
        // fast-path as libinput motion (marks `cursor_dirty`, not full primary-plane redraw).
        for target in std::mem::take(&mut state.pending_pointer_warps) {
            let before = state.pointer_pos;
            let now = state.now_ms() as u32;
            state.forward_pointer_motion_unconstrained(target, now);
            if state.pointer_pos != before {
                self.mark_cursor_dirty_for_motion(state, before, state.pointer_pos);
            }
        }

        if state.cursor_dirty {
            state.cursor_dirty = false;
            self.mark_cursor_dirty_at(state, state.pointer_pos);
        }

        let due = self.take_due_frames();
        let read = (!due.is_empty()).then(crate::desktop_compat::monotonic_now);
        // However often the mouse reports, what it holds moves once a frame.
        if !self.held_frame_comes(state) {
            let dt = if state.scene.has_active_animations() {
                self.step_between_refreshes(&due)
            } else {
                0.0
            };
            state.sync_scene(dt);
            self.springs.ran(state.scene.has_active_animations());
            state.rebase_pointer();
        }

        if self.gpu_restoring() {
            // No GL on this thread until the helper is done: it would block behind it.
            self.send_idle_frame_callbacks(state);
            return;
        }
        self.upload_pending_shm_textures(state);
        if let Some(gpu) = self.primary_gpu_id.and_then(|id| self.gpus.get_mut(&id)) {
            if let Some(scene) = &mut gpu.vulkan {
                service_captures(state, &mut **scene);
            } else {
                let mut scene = GlesScene {
                    renderer: &mut gpu.renderer,
                    backend: &mut gpu.gles_backend,
                    textures: CaptureTextures::State,
                };
                service_captures(state, &mut scene);
            }
        }

        self.distribute_scene_damage(state);
        if self.any_output_needs_work() {
            self.render_dirty_outputs(state);
        }
        if let Some(read) = read {
            for (dev_id, crtc) in due {
                self.drew_held(dev_id, crtc, read);
            }
        }
        self.send_idle_frame_callbacks(state);
    }

    fn next_wakeup(&self, state: &PoiseState) -> Option<Duration> {
        if !self.session_active {
            return None;
        }
        // A frame showed that an output needs another mode.
        if !state.output_mgmt.pending.is_empty() {
            return Some(Duration::ZERO);
        }
        // A cursor moved by a command answered last in the turn (`poise_motion_*`) is drawn in
        // the next one, also on an idle screen, and so is what it holds.
        if state.cursor_dirty || (state.held_motion_waits() && !self.held_frame_comes(state)) {
            return Some(Duration::ZERO);
        }
        let any_vblank_pending = self.any_output_vblank_pending();
        let mut wakeup: Option<Duration> = None;
        // Arm an animation timer ONLY while springs are moving and no pending VBlank is already
        // waking the loop at monitor refresh rate.
        if (state.scene.has_active_animations() || state.look_animating()) && !any_vblank_pending {
            wakeup = Some(ANIMATION_TICK_INTERVAL);
        }
        // Arm the flip watchdog ONLY while a page-flip is in flight.
        if any_vblank_pending {
            wakeup = Some(match wakeup {
                Some(cur) => cur.min(FLIP_TIMEOUT),
                None => FLIP_TIMEOUT,
            });
        }
        // A lock is confirmed in the end even if an output never flips.
        if let Some(since) = state.session_locking_since() {
            let left = LOCK_CONFIRM_TIMEOUT.saturating_sub(since.elapsed());
            wakeup = Some(wakeup.map_or(left, |cur| cur.min(left)));
        }
        let now = Instant::now();
        // A lock client that stops in the middle of its fade does not leave the desktop shown.
        wakeup = wakeup.into_iter().chain(state.lock_fade_wakeup(now)).min();
        if let Some((restore, _)) = &self.gpu_restore {
            wakeup = wakeup.into_iter().chain(restore.next_wakeup(now)).min();
        }
        wakeup = wakeup
            .into_iter()
            .chain(self.hidden_release.next_wakeup(now))
            .chain(self.dark_release.next_wakeup(now))
            .min();
        // A failed power-on, and clients waiting for a frame on an output with no flip coming.
        for p in self.presenters() {
            let tick = p
                .idle_frame_interval(DARK_FRAME_INTERVAL)
                .filter(|_| {
                    state.frame_callbacks_waiting && state.has_frame_callbacks_waiting(p.output_id)
                })
                .map(|i| i.saturating_sub(now.saturating_duration_since(p.frame_done_at)));
            wakeup = wakeup
                .into_iter()
                .chain(p.power.next_retry(now))
                .chain(p.stats.busy_retry_in(now))
                .chain(p.cursor_due_in(now))
                .chain(p.draw_at.map(|at| at.saturating_duration_since(now)))
                .chain(tick)
                .min();
        }
        wakeup
    }

    /// The refresh that a frame drawn now for this output follows on the screen, after the one at
    /// `flip`: a later one when the loop came too late for the next.
    ///
    /// Only from what is known now. A guess at how long the frame will take was wrong more often
    /// than right, and it moved the springs ahead for every other output too.
    fn refresh_to_follow(
        &self,
        dev_id: libc::dev_t,
        crtc: crtc::Handle,
        flip: Duration,
    ) -> Duration {
        let presenter = self.gpus.get(&dev_id).and_then(|g| g.outputs.get(&crtc));
        let Some(p) = presenter else {
            return flip;
        };
        if p.vrr.active() {
            // The screen waits for the frame: no refresh is ever over.
            return flip;
        }
        refresh_before(
            flip,
            crate::desktop_compat::monotonic_now() + mode_vblank(&p.mode),
            health::refresh_period(mode_refresh_mhz(&p.mode)),
        )
    }

    /// How far the springs move in a turn of the loop that no refresh drove. `due` are the outputs
    /// whose put-off frame is drawn in it.
    fn step_between_refreshes(&mut self, due: &[(libc::dev_t, crtc::Handle)]) -> f32 {
        let frame = self.shortest_frame();
        let put_off = due.iter().find_map(|&(dev_id, crtc)| {
            let flip = self.gpus.get(&dev_id)?.outputs.get(&crtc)?.last_refresh?;
            Some(self.refresh_to_follow(dev_id, crtc, flip))
        });
        if let Some(refresh) = put_off {
            return self.springs.to_refresh(refresh, frame);
        }
        // A client drew, or the pointer moved. The next refresh moves the springs, by the time
        // until then.
        if self
            .presenters()
            .any(|p| p.vblank_pending || p.draw_at.is_some())
        {
            return 0.0;
        }
        self.springs
            .to_now(crate::desktop_compat::monotonic_now(), frame)
    }

    /// One frame of the fastest output, for a tick that no one output's vblank drove.
    fn shortest_frame(&self) -> Duration {
        self.gpus
            .values()
            .flat_map(|gpu| gpu.outputs.values())
            .map(|p| health::refresh_period(mode_refresh_mhz(&p.mode)))
            .min()
            .unwrap_or_else(|| health::refresh_period(0))
    }

    fn any_output_vblank_pending(&self) -> bool {
        self.gpus
            .values()
            .any(|gpu| gpu.outputs.values().any(|p| p.vblank_pending))
    }

    fn any_output_needs_work(&self) -> bool {
        self.gpus
            .values()
            .any(|gpu| gpu.outputs.values().any(KmsOutputPresenter::needs_work))
    }

    fn render_dirty_outputs(&mut self, state: &mut PoiseState) {
        let targets: Vec<(libc::dev_t, crtc::Handle)> = self
            .gpus
            .iter()
            .flat_map(|(&dev_id, gpu)| {
                gpu.outputs
                    .iter()
                    .filter(|(_, p)| p.needs_work())
                    .map(move |(&crtc, _)| (dev_id, crtc))
            })
            .collect();
        for (dev_id, crtc) in targets {
            self.render_single_output(state, dev_id, crtc);
        }
    }

    fn render_single_output(
        &mut self,
        state: &mut PoiseState,
        dev_id: libc::dev_t,
        crtc: crtc::Handle,
    ) {
        if self.gpu_restoring() {
            return;
        }
        // The cursor is drawn where the pointer is now; what the pointer holds must be there too.
        // The loop has seen to it, but for an output beside the one the pointer is on.
        if state.held_motion_waits() {
            state.sync_scene(0.0);
            self.distribute_scene_damage(state);
        }
        // Upload any freshly committed SHM buffers (DMA-BUFs are imported lazily inside
        // `render_and_present` only when GLES compositing is actually needed).
        self.upload_pending_shm_textures(state);
        let Some(gpu) = self.gpus.get_mut(&dev_id) else {
            return;
        };
        let Some(presenter) = gpu.outputs.get_mut(&crtc) else {
            return;
        };
        if !presenter.needs_work() {
            return;
        }
        let on_its_way = presenter.vblank_pending;
        let was_lit = presenter.power.lit();
        let watch = self
            .stall_watch
            .get_or_insert_with(stall_watch::StallWatch::start);
        let watched = watch.as_ref().map(stall_watch::StallWatch::frame);
        let _ = poise_render::take_driver_time();
        let started = Instant::now();
        let used = stall::ThreadUse::now();
        let mut screen =
            ScreenRenderer::new(&mut gpu.vulkan, &mut gpu.renderer, &mut gpu.gles_backend);
        let fails = !was_lit && self.dark_release.released() && self.test_light_failures > 0;
        let mut result = if fails {
            self.test_light_failures -= 1;
            Err("POISE_TEST_LIGHT_FAILURES".to_string())
        } else {
            presenter.render_and_present(state, &mut screen)
        };
        if screen.failed() {
            drop(watched);
            // Not the screen's fault. Vulkan fails twice at most, then GLES draws this.
            self.replace_vulkan(state, dev_id);
            self.render_single_output(state, dev_id, crtc);
            return;
        }
        // Before HDR is blamed for its first frame, the same frame goes without VRR: that comes back
        // with the next fullscreen window, a refused HDR only with its setting.
        if let Err(err) = &result
            && !health::is_busy_error(err)
            && presenter.hdr.unproven()
            && presenter
                .vrr
                .commit_failed(&presenter.surface, &presenter.name)
        {
            state.set_vrr_active(presenter.output_id, false);
            result = presenter.render_and_present(state, &mut screen);
        }
        if let Err(err) = &result
            && !health::is_busy_error(err)
            && presenter.hdr.frame_failed()
        {
            // Never a dark screen because of HDR: the same frame again, in SDR.
            presenter.refuse_hdr(err);
            result = presenter.render_and_present(state, &mut screen);
        }
        if screen.failed() {
            drop(watched);
            self.replace_vulkan(state, dev_id);
            self.render_single_output(state, dev_id, crtc);
            return;
        }
        let elapsed = started.elapsed();
        drop(watched);
        presenter.stats.record_frame_time(elapsed);
        // Not again while that frame is on its way: it still shows the springs as they were.
        if presenter.vblank_pending && !on_its_way {
            presenter.evenness.drew(self.springs.shows());
        }
        let (last_log, unlogged) = &mut presenter.slow_frames;
        if elapsed >= SLOW_FRAME && last_log.is_some_and(|t| t.elapsed() < SLOW_FRAME_LOG_INTERVAL)
        {
            *unlogged += 1;
        } else if elapsed >= SLOW_FRAME {
            let steps = presenter.frame_steps;
            let used = used.since();
            let driver = poise_render::take_driver_time();
            let (slowest_call, slowest) = driver.slowest.unwrap_or_default();
            *last_log = Some(Instant::now());
            warn!(
                output = %presenter.name,
                total_ms = elapsed.as_millis() as u64,
                cpu_ms = used.cpu.as_millis() as u64,
                major_faults = used.major_faults,
                memory_pressure_10s = stall::memory_pressure(),
                not_logged_before = std::mem::take(unlogged),
                import_ms = steps.import.as_millis() as u64,
                draw_ms = steps.draw.as_millis() as u64,
                kms_ms = elapsed.saturating_sub(steps.import + steps.draw).as_millis() as u64,
                driver_ms = driver.total.as_millis() as u64,
                driver_calls = driver.calls,
                slowest_call,
                slowest_call_ms = slowest.as_millis() as u64,
                slowest_import = %steps.slowest_import.map_or_else(String::new, |(buffer, took)| {
                    format!("{} {} ms", client_name(state, buffer), took.as_millis())
                }),
                unfinished_clients = %presenter
                    .unfinished_buffers
                    .iter()
                    .map(|&buffer| client_name(state, buffer))
                    .collect::<Vec<_>>()
                    .join(", "),
                bind_ms = steps
                    .draw
                    .saturating_sub(gl_total(&steps.gl) + steps.wallpaper + steps.cursor)
                    .as_millis() as u64,
                wallpaper_ms = steps.wallpaper.as_millis() as u64,
                cursor_ms = steps.cursor.as_millis() as u64,
                gl_start_ms = steps.gl.start.as_millis() as u64,
                gl_setup_ms = steps.gl.setup.as_millis() as u64,
                gl_prepass_ms = steps.gl.prepasses.as_millis() as u64,
                gl_passes_ms = steps.gl.passes.as_millis() as u64,
                gl_present_ms = steps.gl.present.as_millis() as u64,
                gl_finish_ms = steps.gl.finish.as_millis() as u64,
                "slow frame"
            );
        }
        if self.test_session_switches && !state.plan.dragging {
            presenter.held_check.let_go();
        } else if self.test_session_switches
            && matches!(
                result,
                Ok(scanout::PresentOutcome::DirectScanout { .. }
                    | scanout::PresentOutcome::Composited { .. }
                    | scanout::PresentOutcome::CursorOnly)
            )
            && state.output_at(state.pointer_pos) == Some(presenter.output_id)
        {
            presenter.held_check.committed(state, presenter.scale);
        }
        if presenter.log_rebuild_frame
            && matches!(result, Ok(scanout::PresentOutcome::Composited { .. }))
        {
            // The desktop shown again (an unlock's fade, a screen lit): it was freed while
            // hidden, so this frame made its targets anew.
            presenter.log_rebuild_frame = false;
            let steps = presenter.frame_steps;
            info!(
                output = %presenter.name,
                total_ms = elapsed.as_millis() as u64,
                draw_ms = steps.draw.as_millis() as u64,
                gl_prepass_ms = steps.gl.prepasses.as_millis() as u64,
                gl_passes_ms = steps.gl.passes.as_millis() as u64,
                gl_finish_ms = steps.gl.finish.as_millis() as u64,
                "first frame after the hidden desktop's memory was freed"
            );
        }
        let stale_gamma = (presenter.gamma_stale && presenter.power.lit())
            .then(|| std::mem::take(&mut presenter.gamma_stale))
            .map(|_| presenter.output_id);
        let frame_us = elapsed.as_micros().min(u128::from(u64::MAX)) as u64;
        if let Some(guard) = &mut self.vulkan_guard
            && matches!(
                result,
                Ok(scanout::PresentOutcome::DirectScanout { .. }
                    | scanout::PresentOutcome::Composited { .. })
            )
        {
            guard.drew();
        }
        match result {
            Ok(scanout::PresentOutcome::DirectScanout { .. }) => {
                state.record_frame(frame_us, true);
            }
            Ok(scanout::PresentOutcome::Composited { .. }) => {
                state.record_frame(frame_us, false);
            }
            Ok(scanout::PresentOutcome::CursorOnly | scanout::PresentOutcome::WaitingVBlank) => {}
            Err(err) if health::is_busy_error(&err) => {
                let period = health::refresh_period(mode_refresh_mhz(&presenter.mode));
                let log = presenter.stats.held_busy(Instant::now(), period);
                let (name, total) = (presenter.name.clone(), presenter.stats.busy_commits);
                if log {
                    // Which other CRTCs on the device still had a flip in flight: a commit
                    // that the driver widens to them (shared bandwidth, watermarks) is refused
                    // until they are done.
                    let in_flight: Vec<&str> = gpu
                        .outputs
                        .iter()
                        .filter(|(c, p)| **c != crtc && p.vblank_pending)
                        .map(|(_, p)| p.name.as_str())
                        .collect();
                    info!(
                        output = %name,
                        total_busy = total,
                        ?in_flight,
                        "KMS commit busy, the frame waits for the next flip: {err}"
                    );
                }
            }
            Err(err) => {
                if presenter
                    .vrr
                    .commit_failed(&presenter.surface, &presenter.name)
                {
                    state.set_vrr_active(presenter.output_id, false);
                } else if health::is_refused_modeset(&err) && presenter.surface.commit_pending() {
                    let mode = mode_info(&presenter.mode);
                    state.frame_mode_refused(&presenter.name, mode);
                }
                if presenter.stats.record_present_error() {
                    warn!(
                        output = %presenter.name,
                        total_errors = presenter.stats.present_errors,
                        "KMS frame present failed: {err}"
                    );
                }
            }
        }
        if !was_lit {
            self.after_power_on(state, dev_id, crtc);
        }
        if let Some(oid) = stale_gamma
            && let Err(err) = self.write_gamma(oid)
        {
            debug!(output = oid.0, "gamma after a colour change: {err}");
        }
    }

    /// Flip watchdog: a page flip whose VBlank never arrived (GPU hang/reset, lost event after
    /// resume) would otherwise freeze that output forever. Reset it and log.
    fn recover_lost_flips(&mut self) {
        let now = Instant::now();
        for gpu in self.gpus.values_mut() {
            for presenter in gpu.outputs.values_mut() {
                if presenter.recover_if_flip_lost(now) {
                    if presenter.hdr.frame_failed() {
                        presenter.refuse_hdr("the first HDR frame never showed");
                    }
                    error!(
                        output = %presenter.name,
                        flip_timeouts = presenter.stats.flip_timeouts,
                        "page flip never completed (missed vblank / GPU hang?); reset KMS state"
                    );
                }
            }
        }
    }

    /// Every 30 s (checked only when already awake), log a one-line health summary per output.
    fn log_health_periodically(&mut self) {
        if self.last_health_log.elapsed() < Duration::from_secs(30) {
            return;
        }
        self.last_health_log = Instant::now();
        for gpu in self.gpus.values_mut() {
            for p in gpu.outputs.values_mut() {
                // The interval part says what happened in the last 30 s; the totals since start
                // follow. `missed` is judged by the kernel's flip timestamp; `gpu_late`
                // are flips the GPU was not done for in time, and `late_events` those whose event
                // the loop handled late. `moving` are the
                // frames of an animation, `skipped` the refreshes that got none of them,
                // by what was late for them, and
                // `uneven_us` how far, on average, they moved it beside the time that passed.
                // `fullscreen_drawn` are the frames that were drawn although something fullscreen
                // filled the output, by why they did not go straight to the screen (`direct`).
                let i = p.stats.take_interval();
                let m = std::mem::take(&mut p.evenness.interval);
                let s = &p.stats;
                let line = format!(
                    "last 30 s: frames={} vblanks={} missed={} gpu_late={} late_events={} \
                     gpu_max_ms={:.2} first_ms={} max_ms={:.2} moving={} skipped={} \
                     (poise={} gpu={} other={}) uneven_us={} worst_uneven_us={} | total: frames={} direct={} \
                     cursor_only={} vblanks={} missed={} gpu_late={} late_events={} \
                     avg_gpu_ms={:.2} kernel_timed={} gpu_timed={} timeouts={} errors={} \
                     busy={} avg_ms={:.2} max_ms={:.2} fullscreen_drawn={}",
                    i.frames,
                    i.vblanks,
                    i.missed,
                    i.gpu_late,
                    i.late_events,
                    i.max_gpu_ms,
                    i.first_frame_ms
                        .map_or_else(|| "-".to_owned(), |ms| format!("{ms:.2}")),
                    i.max_frame_ms,
                    m.frames,
                    m.skipped,
                    m.skipped_poise,
                    m.skipped_gpu,
                    m.skipped_other,
                    m.error_us.checked_div(m.frames).unwrap_or(0),
                    m.worst_us,
                    s.frames_presented,
                    s.direct_scanout_frames,
                    s.cursor_only_flips,
                    s.vblanks,
                    s.missed_vblanks,
                    s.gpu_late_flips,
                    s.late_flip_events,
                    s.avg_gpu_ms,
                    s.kernel_timed_flips,
                    s.gpu_timed_flips,
                    s.flip_timeouts,
                    s.present_errors,
                    s.busy_commits,
                    s.avg_frame_ms,
                    s.max_frame_ms,
                    s.scanout_refused_line()
                );
                if s.flip_timeouts > 0 || s.present_errors > 0 || s.busy_commits > 0 {
                    info!(output = %p.name, "output health: {line}");
                } else {
                    debug!(output = %p.name, "output health: {line}");
                }
            }
        }
    }
}

/// Take the `hdr` and `sdr_brightness` settings over; the next frame acts on them.
fn configure_hdr(
    presenter: &mut KmsOutputPresenter,
    state: &PoiseState,
    p: &HeadPlan,
    backlight: Option<&NitsBacklight>,
) {
    presenter.sdr_brightness = p.sdr_brightness;
    presenter.hdr.set_setting(p.hdr);
    presenter
        .hdr
        .set_sdr_white(p.sdr_brightness.unwrap_or_else(|| {
            backlight.map_or(DEFAULT_SDR_WHITE_NITS, |b| {
                b.sdr_white_nits(state.output_mgmt.hdr_dimming)
            })
        }));
}

fn cursor_hit_box(pos: Point) -> Rect {
    Rect::new(
        pos.x - CURSOR_HIT_MARGIN,
        pos.y - CURSOR_HIT_MARGIN,
        CURSOR_HIT_MARGIN * 2.0,
        CURSOR_HIT_MARGIN * 2.0,
    )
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

/// Read a KMS object property's raw value by name.
pub(crate) fn object_property<D: ControlDevice>(
    drm: &D,
    object: impl smithay::reexports::drm::control::ResourceHandle,
    name: &str,
) -> Option<u64> {
    let props = drm.get_properties(object).ok()?;
    let (handles, values) = props.as_props_and_values();
    handles.iter().zip(values).find_map(|(h, v)| {
        let info = drm.get_property(*h).ok()?;
        (info.name().to_str().ok()? == name).then_some(*v)
    })
}

fn connector_edid(drm: &DrmDevice, conn: connector::Handle) -> Option<Vec<u8>> {
    object_property(drm, conn, "EDID")
        .filter(|&blob| blob != 0)
        .and_then(|blob| drm.get_property_blob(blob).ok())
}

/// Tell the loop when the backlight setting changes. The source ends with the backlight.
fn watch_backlight(loop_handle: &LoopHandle<'static, PoiseState>, name: &str, path: &Path) {
    use calloop::generic::Generic;
    use calloop::{Interest, Mode as PollMode, PostAction};
    let added = std::fs::File::open(path)
        .map_err(|e| e.to_string())
        .and_then(|file| {
            // sysfs is always readable, so level triggering would never sleep; a change wakes an
            // edge-triggered poll once.
            let source = Generic::new(file, Interest::READ, PollMode::Edge);
            loop_handle
                .insert_source(source, |_, file, state| {
                    use std::io::{Read, Seek};
                    // SAFETY: the file is read, not dropped or replaced.
                    let file = unsafe { file.get_mut() };
                    let mut text = String::new();
                    if file.rewind().is_err() || file.read_to_string(&mut text).is_err() {
                        return Ok(PostAction::Remove);
                    }
                    state.output_mgmt.backlight_changed = true;
                    Ok(PostAction::Continue)
                })
                .map_err(|e| e.error.to_string())
        });
    if let Err(err) = added {
        warn!(output = %name, "cannot watch the backlight: {err}");
    }
}

/// The timing on the connector for a mode of the plan.
fn find_kms_mode(modes: &[Mode], want: &OutputModeInfo) -> Option<Mode> {
    modes
        .iter()
        .filter(|m| {
            let (w, h) = m.size();
            u32::from(w) == want.width && u32::from(h) == want.height
        })
        .min_by_key(|m| mode_refresh_mhz(m).abs_diff(want.refresh_mhz))
        .copied()
}

fn mode_info(mode: &Mode) -> OutputModeInfo {
    let c = ModeCandidate::from_drm_mode(mode);
    OutputModeInfo {
        width: c.width,
        height: c.height,
        refresh_mhz: c.refresh_mhz,
        preferred: c.preferred,
    }
}

/// Build the head description of a connected connector (modes, EDID identity, caps).
fn describe_connector(
    drm: &DrmDevice,
    res: &ResourceHandles,
    conn: connector::Handle,
    info: &connector::Info,
    name: &str,
    kms_modes: &[Mode],
    edid: Option<&[u8]>,
) -> HeadInfo {
    let mut modes: Vec<OutputModeInfo> = Vec::new();
    for m in kms_modes {
        let mi = mode_info(m);
        if !modes.iter().any(|x| {
            x.width == mi.width && x.height == mi.height && x.refresh_mhz == mi.refresh_mhz
        }) {
            modes.push(mi);
        }
    }
    let candidates: Vec<ModeCandidate> =
        kms_modes.iter().map(ModeCandidate::from_drm_mode).collect();
    let preferred = select_mode_index(&candidates, None).map(|i| candidates[i]);
    let phys_mm = info.size().unwrap_or((0, 0));
    let auto_scale = preferred.map_or(1.0, |p| {
        f64::from(resolve_output_scale((p.width, p.height), phys_mm, None))
    });

    let edid = edid.and_then(edid::parse_edid).unwrap_or_default();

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
    let vrr_capable = object_property(drm, conn, "vrr_capable") == Some(1);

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
        adaptive_sync: AdaptiveSync::Off,
        vrr_active: false,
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
            kms_hdr: true,
        },
        order: 0,
        refused: Vec::new(),
        choose_mode: false,
    }
}

/// The CPU time of a GL frame's steps together.
fn gl_total(gl: &poise_render::FrameCpuTimes) -> Duration {
    gl.start + gl.setup + gl.prepasses + gl.passes + gl.present + gl.finish
}
