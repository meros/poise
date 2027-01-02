//! Poise on real screens: the kernel's DRM/KMS, udev, libinput and libseat.
//!
//! [`run_drm`] opens the seat and runs the loop ([`crate::runtime::SharedRuntime`]). `DrmRuntime`
//! holds what lives as long as the session. Its work is in one file for each task:
//!
//! - [`gpus`]: the graphics cards, and what draws on them
//! - [`connectors`]: the monitors on their ports, and the output plan (mode, scale, HDR)
//! - [`frames`]: when each screen draws; [`scanout`] draws one frame, and [`screen`] shows it
//!   through `poise-kms`
//! - [`input`]: keyboards, pointers, touch and pens
//! - [`power_and_gamma`]: screens off and on, and colour ramps
//! - [`away`]: a VT switch or sleep, and the GPU memory that is freed meanwhile
//! - [`sleep`]: notices that the computer slept
//! - [`takeover`]: the screens of the last Poise under `poise-host`

mod away;
pub mod backlight;
mod card_retry;
mod card_state;
mod connectors;
mod drawing;
pub mod edid;
mod evenness;
mod frames;
pub mod gpu_restore;
mod gpus;
pub mod hdr;
pub mod health;
mod hidden_release;
pub mod host_session;
mod input;
mod late_draw;
mod link;
pub mod output;
pub mod power;
mod power_and_gamma;
mod priority;
pub mod scanout;
mod sleep;
#[cfg(any(test, feature = "fake"))]
pub mod stage;
mod stall_watch;
mod takeover;
mod turns;
mod vrr;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::os::fd::{AsFd, OwnedFd};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use calloop::generic::Generic;
use calloop::{Interest, LoopHandle, Mode, PostAction, RegistrationToken};
use poise_devices::cards::{CardNews, Cards, primary_card};
use poise_devices::devices::NoReader;
use poise_devices::libinput::LibinputReader;
use poise_devices::opener::place_in_sys;
use poise_devices::recording::Recorder;
use poise_devices::{Devices, LibSeat, Opener, Reader, SharedSession};
use poise_kms::pretend;
use poise_render::{Renderer, RendererPreference};
use serde_json::json;
use smithay::reexports::drm::control::PlaneType;
use tracing::{debug, info, warn};

use crate::auto_renderer::Guard;
use crate::capture::service_captures;
use crate::clock;
use crate::drm::gpu_restore::{GpuRestore, RESTORE_LIMIT, VulkanWaker};
use crate::drm::health::FLIP_TIMEOUT;
use crate::drm::host_session::HostSession;
use crate::drm::scanout::KmsOutputPresenter;
use crate::host::Pretend;
use crate::keys::emergency::EmergencyChord;
use crate::outputs::TestMonitor;
use crate::runtime::{BackendLoopHooks, SharedRuntime, WaylandSocketSpec};
use crate::safety;
use crate::session_lock::LOCK_CONFIRM_TIMEOUT;
use crate::spring_clock::SpringClock;
use crate::state::PoiseState;

use gpus::{GpuDevice, canonical_device_list, no_card};
use takeover::Takeover;

/// Animation tick pacing interval when springs are actively moving and no VBlank is pending.
const ANIMATION_TICK_INTERVAL: Duration = Duration::from_millis(8);
/// A dark output has no vblank. Who may draw there all the same, the lock and a window whose
/// picture is awaited, gets a frame callback this often.
const DARK_FRAME_INTERVAL: Duration = Duration::from_secs(1);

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
    /// Write all that the input devices do to this file, to play it again in a test.
    pub record_input: Option<PathBuf>,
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
            record_input: None,
            renderer: RendererPreference::Auto,
        }
    }
}

struct DrmRuntime {
    session: SharedSession,
    /// The same session, when `poise-host` has the seat.
    host: Option<HostSession>,
    /// The input devices, and whether the session is here.
    devices: Devices,
    gpus: HashMap<libc::dev_t, GpuDevice>,
    /// Every card that was opened, also one that could not be used.
    opened_cards: HashMap<libc::dev_t, PathBuf>,
    /// Why each card is passed over that Poise cannot use.
    unusable_cards: Vec<String>,
    /// Cards that could not be opened when they were announced, and the timers of the next try.
    cards_to_retry: HashMap<libc::dev_t, RegistrationToken>,
    primary_gpu_id: Option<libc::dev_t>,
    loop_handle: LoopHandle<'static, PoiseState>,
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
    input_recorder: Option<Recorder>,
    applied_input_generation: u64,
    /// `state.keyboard_leds` generation last set on the keyboards.
    applied_led_generation: u64,
    /// `DrmConfig::devices`, canonicalized. Empty: every card on the seat.
    device_allowlist: Vec<PathBuf>,
    /// `POISE_TEST_HDR`, only on a seat of its own.
    pretend_hdr: Option<pretend::Hdr>,
    /// Brings the primary GPU's memory back after a return, off the main loop. `None` without a
    /// second GL context: then a return draws directly, and may block.
    gpu_restore: Option<(GpuRestore, RegistrationToken)>,
    /// Frees the desktop's GPU memory while a lock at rest or dark screens hide it.
    hidden_release: hidden_release::HiddenRelease,
    /// The same for what only a lit screen needs: the screens' own buffers.
    dark_release: hidden_release::HiddenRelease,
    /// Notes what a slow frame waits for. Made with the first frame; `None` inside when it cannot.
    stall_watch: Option<Option<stall_watch::StallWatch>>,
    /// A frame may let another output go first ([`turns`]); not with `POISE_URGENT_FIRST=0`.
    urgent_first: bool,
    /// `POISE_TEST_GIVE_WAY`, only on a seat of its own: a frame lets every frame of another output
    /// go first, whatever it costs. Without a real GPU none is late enough for that.
    test_give_way: bool,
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
    sleep_watch: sleep::SleepWatch,
    /// By port: monitors that only seem to be there (`poise_test_monitor`).
    test_monitors: HashMap<String, TestMonitor>,
    /// `poise_test_bad_link`, until the next look at the connectors.
    test_bad_links: Vec<String>,
    /// Not the first Poise under `poise-host`: the screens show the last one's frames, and are
    /// taken over as they are (no outputs turned off, no modeset when the mode is the same).
    takeover: Option<Takeover>,
    /// Gives the card of a test.
    #[cfg(any(test, feature = "fake"))]
    stage: Option<stage::Stage>,
}

struct DrmHooks {
    rt: Rc<RefCell<DrmRuntime>>,
    /// Start and stop the user's systemd services that belong to the session.
    services: bool,
    #[cfg(any(test, feature = "fake"))]
    stage: Option<stage::Stage>,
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
            // The primary GPU draws every output. Computed only when a dump is asked for.
            let gpu_memory = rt_ref
                .primary_gpu_id
                .and_then(|id| rt_ref.gpus.get(&id))
                .map(|gpu| match &gpu.vulkan {
                    Some(scene) => {
                        let mut memory = json!(scene.renderer.memory());
                        memory["gles_beside"] = json!(gpu.gles.renderer.memory().renderer);
                        memory
                    }
                    None => json!(gpu.gles.renderer.memory()),
                });
            let extra = json!({
                "gpu_memory": gpu_memory,
                "dmabuf_imports": state_dmabuf_imports,
                "session_active": rt_ref.devices.is_here(),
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
        let start = clock::now();
        self.rt.borrow_mut().post_dispatch(state);
        let ms = clock::since(start).as_millis();
        if self.rt.borrow().presenters().any(|p| p.power.lit()) {
            info!(ms, "first frame drawn; starting the session");
        } else {
            warn!(ms, "no screen shows a picture yet; starting the session");
        }
        if self.services {
            state.start_systemd_session();
        }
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
        for gpu in rt.gpus.values_mut() {
            gpu.scene().release_uploads();
        }
    }

    fn next_wakeup(&self, state: &PoiseState) -> Option<Duration> {
        self.rt.borrow().next_wakeup(state)
    }

    #[cfg(any(test, feature = "fake"))]
    fn wait(&self, timeout: Option<Duration>) -> Option<Duration> {
        match &self.stage {
            Some(stage) => stage.instead_of_waiting(timeout),
            None => timeout,
        }
    }

    #[cfg(any(test, feature = "fake"))]
    fn should_stop(&self) -> bool {
        self.stage.as_ref().is_some_and(stage::Stage::stops)
    }
}

/// A socket that wakes the loop, and what reads it.
type Socket = (OwnedFd, Box<dyn FnMut()>);

/// What Poise finds where it starts: its seat, the input devices and the graphics cards.
struct Place {
    session: SharedSession,
    /// The same session, when `poise-host` has the seat.
    host: Option<HostSession>,
    takeover: Option<Takeover>,
    seat_name: String,
    /// The seat, when it is ours. Under the host its word comes over the control socket, and is
    /// taken in `post_dispatch`.
    seat_news: Option<Socket>,
    devices: Devices,
    input_socket: Option<OwnedFd>,
    cards: Vec<(libc::dev_t, PathBuf)>,
    /// The one that draws, if it is there.
    first_card: Option<PathBuf>,
    card_socket: OwnedFd,
    card_news: Box<dyn FnMut() -> Vec<CardNews>>,
    #[cfg(any(test, feature = "fake"))]
    stage: Option<stage::Stage>,
}

/// What Poise does there.
struct Plan {
    wayland: WaylandSocketSpec,
    shell: Box<dyn poise_shell::Shell>,
    input_recorder: Option<Recorder>,
    device_allowlist: Vec<PathBuf>,
}

/// Launch Poise on bare-metal hardware using `poise-kms`, `udev` + `libinput` + `libseat`.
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
    let (session, host, seat_news, takeover): (SharedSession, _, Option<Socket>, _) =
        match &wayland_spec {
            WaylandSocketSpec::Host(host) => {
                let Some(seat) = &host.welcome.seat else {
                    return Err("poise --drm under poise-host needs `poise-host --seat`".into());
                };
                if !seat.active {
                    // The host starts the next Poise when the session is back.
                    return Err(
                        "the session is not active; poise-host starts Poise on return".into(),
                    );
                }
                let session = HostSession::new(host.channel(), seat);
                let takeover = (host.welcome.generation > 1).then(|| Takeover {
                    outputs_off: crate::host::outputs_off(&host.welcome)
                        .into_iter()
                        .collect(),
                });
                let shared = Rc::new(RefCell::new(session.clone()));
                (shared, Some(session), None, takeover)
            }
            _ => {
                let session = LibSeat::open().map_err(|e| {
                    format!("cannot open the seat (is logind or seatd running?): {e}")
                })?;
                let session = Rc::new(RefCell::new(session));
                let socket = session.borrow_mut().poll_fd()?;
                let libseat = Rc::clone(&session);
                let read = move || libseat.borrow_mut().dispatch();
                (
                    session as SharedSession,
                    None,
                    Some((socket, Box::new(read))),
                    None,
                )
            }
        };
    let session_seat = session.borrow().seat();
    let seat_name = cfg.seat.clone().unwrap_or_else(|| session_seat.clone());
    info!(
        seat = %session_seat,
        udev_seat = %seat_name,
        hosted = host.is_some(),
        takeover = takeover.is_some(),
        "opened the seat session"
    );
    let device_allowlist = canonical_device_list(&cfg.devices)?;

    let mut cards =
        Cards::new(&seat_name).map_err(|e| format!("cannot watch for graphics cards: {e}"))?;
    let card_socket = cards.as_fd().try_clone_to_owned()?;

    let opener = Opener::new(Rc::clone(&session), Box::new(place_in_sys));
    let opener = Rc::new(RefCell::new(opener));
    let (reader, input_socket): (Box<dyn Reader>, _) = if cfg.libinput {
        let reader = LibinputReader::new(Rc::clone(&opener), &seat_name)?;
        let socket = reader.as_fd().try_clone_to_owned()?;
        (Box::new(reader), Some(socket))
    } else {
        info!("libinput disabled (--no-libinput): no input devices are opened");
        (Box::new(NoReader), None)
    };
    let devices = Devices::new(Rc::clone(&session), opener, reader);
    let input_recorder = match &cfg.record_input {
        Some(path) => {
            let recorder = Recorder::open(path)
                .map_err(|e| format!("cannot record the input in {}: {e}", path.display()))?;
            warn!(path = %path.display(), "every key that is typed goes into this file, passwords too");
            Some(recorder)
        }
        None => None,
    };

    let place = Place {
        cards: cards.all(),
        first_card: primary_card(&seat_name).ok().flatten(),
        session,
        host,
        takeover,
        seat_name,
        seat_news,
        devices,
        input_socket,
        card_socket,
        card_news: Box::new(move || cards.news()),
        #[cfg(any(test, feature = "fake"))]
        stage: None,
    };
    let plan = Plan {
        wayland: wayland_spec,
        shell,
        input_recorder,
        device_allowlist,
    };
    run_at(place, plan, &cfg, |wayland| {
        println!(
            "POISE_READY WAYLAND_DISPLAY={wayland} SWAYSOCK={}",
            cfg.ipc_socket.display()
        );
    })
}

/// Runs Poise as a test wants it, on the thread that calls this, until [`stage::Stage::stop`].
/// `ready` is called once the apps can connect.
#[cfg(any(test, feature = "fake"))]
pub fn run_on_stage(
    stage: &stage::Stage,
    wayland_socket: PathBuf,
    cfg: &DrmConfig,
    ready: impl FnOnce(),
) -> Result<(), Box<dyn std::error::Error>> {
    let _ended = stage.begin();
    let args = crate::runtime::shell_args(&cfg.ipc_socket, cfg.ai_socket.as_deref());
    let plan = Plan {
        wayland: WaylandSocketSpec::ExplicitPath(wayland_socket),
        shell: cfg.shell.make(&args),
        input_recorder: None,
        device_allowlist: Vec::new(),
    };
    let cfg = DrmConfig {
        run_startup: false,
        // Its own renderer draws.
        renderer: RendererPreference::Gles,
        ..cfg.clone()
    };
    run_at(stage.place()?, plan, &cfg, |_| ready())
}

fn run_at(
    place: Place,
    plan: Plan,
    cfg: &DrmConfig,
    ready: impl FnOnce(&str),
) -> Result<(), Box<dyn std::error::Error>> {
    let Place {
        session,
        host,
        takeover,
        seat_name,
        seat_news,
        devices,
        input_socket,
        cards: initial_devices,
        first_card: preferred_primary,
        card_socket,
        mut card_news,
        #[cfg(any(test, feature = "fake"))]
        stage,
    } = place;
    #[cfg(any(test, feature = "fake"))]
    let real = stage.is_none();
    #[cfg(not(any(test, feature = "fake")))]
    let real = true;
    let mut runtime = SharedRuntime::new(plan.wayland, &cfg.ipc_socket)?;
    let loop_handle = runtime.loop_handle.clone();

    let mut poise = PoiseState::new_bare_metal(
        runtime.display.handle(),
        loop_handle.clone(),
        plan.shell,
        runtime.wayland_label.clone(),
    );
    // `seat - cursor move|set` goes through the same cursor fast-path as libinput motion.
    poise.defer_pointer_warps = true;
    // Before the screens light up below, so that a takeover needs no modeset.
    runtime.restore_outputs(&mut poise);

    let hosted = host.is_some();
    let drm_rt = Rc::new(RefCell::new(DrmRuntime {
        session,
        host,
        devices,
        gpus: HashMap::new(),
        opened_cards: HashMap::new(),
        unusable_cards: Vec::new(),
        cards_to_retry: HashMap::new(),
        primary_gpu_id: None,
        loop_handle: loop_handle.clone(),
        springs: SpringClock::default(),
        emergency: EmergencyChord::default(),
        paused_at: None,
        session_pauses: 0,
        drm_errors: 0,
        ignored_secondary_gpus: HashSet::new(),
        last_health_log: clock::now(),
        input_recorder: plan.input_recorder,
        applied_input_generation: 0,
        applied_led_generation: 0,
        device_allowlist: plan.device_allowlist,
        pretend_hdr: std::env::var("LIBSEAT_BACKEND")
            .is_ok_and(|b| b == "noop")
            .then(|| std::env::var("POISE_TEST_HDR").ok())
            .flatten()
            .and_then(|answer| match answer.as_str() {
                "accept" => Some(pretend::Hdr::Accept),
                "refuse-test" => Some(pretend::Hdr::RefuseTest),
                "refuse-frame" => Some(pretend::Hdr::RefuseFrame),
                _ => None,
            }),
        gpu_restore: None,
        hidden_release: hidden_release::HiddenRelease::default(),
        dark_release: hidden_release::HiddenRelease::default(),
        stall_watch: None,
        urgent_first: std::env::var("POISE_URGENT_FIRST").as_deref() != Ok("0"),
        test_give_way: std::env::var("LIBSEAT_BACKEND").is_ok_and(|b| b == "noop")
            && std::env::var_os("POISE_TEST_GIVE_WAY").is_some(),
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
            || !real
            || std::env::var("LIBSEAT_BACKEND").is_ok_and(|b| b == "noop"),
        sleep_watch: sleep::SleepWatch::new(),
        test_monitors: HashMap::new(),
        test_bad_links: Vec::new(),
        takeover,
        #[cfg(any(test, feature = "fake"))]
        stage: stage.clone(),
    }));

    let session_token = seat_news
        .map(|(socket, mut read)| {
            let weak = Rc::downgrade(&drm_rt);
            wake_for(&loop_handle, socket, move |state| {
                read();
                if let Some(rt) = weak.upgrade() {
                    rt.borrow_mut().take_device_news(state);
                }
            })
        })
        .transpose()?;

    let input_token = input_socket
        .map(|socket| {
            let weak = Rc::downgrade(&drm_rt);
            wake_for(&loop_handle, socket, move |state| {
                if let Some(rt) = weak.upgrade() {
                    let mut rt = rt.borrow_mut();
                    rt.devices.readable();
                    rt.take_device_news(state);
                }
            })
        })
        .transpose()?;

    let weak = Rc::downgrade(&drm_rt);
    let card_token = wake_for(&loop_handle, card_socket, move |state| {
        let Some(rt) = weak.upgrade() else { return };
        for news in card_news() {
            match news {
                CardNews::Added { id, node } => DrmRuntime::card_announced(&rt, state, id, &node),
                CardNews::Changed { id } => rt.borrow_mut().scan_gpu_connectors(state, id),
                CardNews::Removed { id } => rt.borrow_mut().remove_gpu_device(state, id),
            }
        }
    })?;

    sleep::wake_after_sleep(&loop_handle);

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
        if let Some(why) = no_card(rt_ref.gpus.len(), &rt_ref.unusable_cards) {
            return Err(why.into());
        }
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
    ready(&runtime.wayland_label);

    // XWayland, or the apps the host hands over. The systemd session, `exec` lines and `--exec`
    // start in `on_start`, after the first frame.
    runtime.start_session(&mut poise);

    let mut hooks = DrmHooks {
        rt: Rc::clone(&drm_rt),
        services: real,
        #[cfg(any(test, feature = "fake"))]
        stage,
        run_startup: cfg.run_startup,
        exec_on_start: cfg.exec_on_start.clone(),
    };
    if real {
        priority::go_first();
    }
    let run_result = runtime.run(&mut poise, &mut hooks);
    if run_result.is_ok() {
        drm_rt.borrow_mut().vulkan_ended();
    }

    if safety::shutdown_requested() {
        info!(
            signal = safety::shutdown_signal(),
            "shutdown requested; giving back the cards and the session"
        );
    } else {
        info!("compositor exiting; giving back the cards and the session");
    }
    if real {
        poise.stop_systemd_session();
    }
    // Explicit teardown order: remove loop sources and clear KMS surfaces/GPUs first (while we
    // still hold the libseat session), then drop the session to hand the VT back to logind/seatd.
    for token in session_token.into_iter().chain(input_token) {
        loop_handle.remove(token);
    }
    loop_handle.remove(card_token);
    {
        let mut rt = drm_rt.borrow_mut();
        let tokens: Vec<RegistrationToken> = rt.gpus.values().map(|g| g.events_token).collect();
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
        if rt.host.is_some() {
            // The host keeps the cards open for the next Poise. Leave the screen as it is, as a crash
            // would; the kernel frees what was this process's own.
            std::mem::forget(std::mem::take(&mut rt.gpus));
        }
        rt.gpus.clear();
    }
    drop(hooks);
    drop(drm_rt);
    run_result
}

/// Calls `read` while `socket` has something to read.
fn wake_for(
    loop_handle: &LoopHandle<'static, PoiseState>,
    socket: OwnedFd,
    mut read: impl FnMut(&mut PoiseState) + 'static,
) -> Result<RegistrationToken, Box<dyn std::error::Error>> {
    let source = Generic::new(socket, Interest::READ, Mode::Level);
    let added = loop_handle.insert_source(source, move |_, _, state| {
        read(state);
        Ok(PostAction::Continue)
    });
    Ok(added.map_err(|e| e.error)?)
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
            // Read from the kernel, so a dump shows a screen that is lit against our own state.
            let has = gpu.card.objects().unwrap_or_default();
            let mut planes = Vec::new();
            for crtc in gpu.card.screens() {
                for (plane, all) in has.planes.iter().filter(|p| p.0.crtcs.contains(&crtc)) {
                    let kind = match plane.kind {
                        PlaneType::Primary => "primary",
                        PlaneType::Cursor => "cursor",
                        PlaneType::Overlay => "overlay",
                    };
                    let value = |name: &str| all.iter().find(|p| p.name == name).map(|p| p.value);
                    planes.push(json!({
                        "plane": u32::from(plane.id),
                        "type": kind,
                        "possible_for_crtc": u32::from(crtc),
                        "bound_crtc": value("CRTC_ID").filter(|v| *v != 0),
                        "fb": value("FB_ID").filter(|v| *v != 0),
                        // The kernel's `DRM_MODE_ROTATE_*` and `_REFLECT_*`.
                        "rotation": value("rotation"),
                    }));
                }
            }
            let outputs = gpu.outputs.values().map(|p| {
                let mut output = p.debug_json(&gpu.card);
                let port = p.show.screen.connector;
                let found = has.connectors.iter().find(|c| c.0 == port);
                let all = found.map_or(&[][..], |c| &c.1);
                output["kernel"] = card_state::connector_json(&gpu.card, all);
                output
            });
            let outputs: Vec<serde_json::Value> = outputs.collect();
            let crtcs = has.crtcs.iter();
            let crtcs: Vec<serde_json::Value> = crtcs
                .map(|(id, all)| card_state::crtc_json(&gpu.card, *id, all))
                .collect();
            json!({
                "dev_id": dev_id,
                "node": gpu.node.and_then(|n| n.dev_path()).map(|p| p.display().to_string()),
                "render_node": gpu
                    .render_node
                    .and_then(|n| n.dev_path())
                    .map(|p| p.display().to_string()),
                "primary": primary == Some(*dev_id),
                "cursor_size": gpu.card.about().pointer,
                "renderer_dmabuf_formats": gpu.reads.len(),
                "outputs": outputs,
                "crtcs": crtcs,
                "planes": planes,
            })
        })
        .collect();
    json!({ "kind": "drm", "state": extra, "gpus": gpus_json })
}

impl DrmRuntime {
    fn presenters_mut(&mut self) -> impl Iterator<Item = &mut KmsOutputPresenter> {
        self.gpus.values_mut().flat_map(|g| g.outputs.values_mut())
    }

    fn presenters(&self) -> impl Iterator<Item = &KmsOutputPresenter> {
        self.gpus.values().flat_map(|g| g.outputs.values())
    }

    fn post_dispatch(&mut self, state: &mut PoiseState) {
        if let Some(active) = state.test_session_switch.take() {
            self.test_session_switch(active);
        }
        self.take_device_news(state);
        self.notice_sleep(state);
        if !self.devices.is_here() {
            self.try_confirm_lock(state);
            return;
        }
        if let Some((restore, _)) = &mut self.gpu_restore
            && restore.give_up(clock::now())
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

        // New settings for devices that are there.
        let generation = state.input_protocols.input_config_generation;
        if generation != self.applied_input_generation {
            self.applied_input_generation = generation;
            let all = self.devices.ids().to_vec();
            info!(
                devices = all.len(),
                "the input devices get their settings again"
            );
            for id in all {
                self.set_input_device(state, id);
            }
        }
        // Caps/Num/Scroll Lock lights on every keyboard, as sway does.
        if state.keyboard_leds.generation() != self.applied_led_generation {
            self.applied_led_generation = state.keyboard_leds.generation();
            let lights = crate::keyboard_leds::lights(state.keyboard_leds.state());
            self.devices.set_lights(lights);
        }
        if !state.output_mgmt.test_bad_links.is_empty() {
            self.take_test_bad_links(state);
        }
        if !state.output_mgmt.test_monitors.is_empty() {
            self.take_test_monitors(state);
        }
        if state.output_mgmt.has_work() {
            self.process_output_requests(state);
        }
        // After the changes to outputs above, which decide who has to show a lock frame.
        self.try_confirm_lock(state);

        // The shell moves the pointer (`seat - cursor move|set`, `mouse_warping`), handled on the
        // exact same cursor fast-path as libinput motion (marks `cursor_dirty`, not full primary-plane redraw).
        for warp in std::mem::take(&mut state.pending_pointer_warps) {
            let before = state.pointer_pos;
            state.warp_pointer(warp);
            if state.pointer_pos != before {
                self.mark_cursor_dirty_for_motion(state, before, state.pointer_pos);
            }
        }

        if state.cursor_dirty {
            state.cursor_dirty = false;
            self.mark_cursor_dirty_at(state, state.pointer_pos);
        }

        let due = self.take_due_frames();
        let read = (!due.is_empty()).then(clock::monotonic_now);
        // However often the mouse reports, what it holds moves once a frame.
        if !self.held_frame_comes(state) {
            let dt = if state.motion_runs() {
                self.step_between_refreshes(&due)
            } else {
                0.0
            };
            if dt == 0.0 {
                // It is drawn at the next refresh, on its way since now.
                let since = self.springs.since(clock::monotonic_now());
                state.scene.begins_after(since.as_secs_f64());
            }
            state.sync_scene(dt);
            self.springs.ran(state.motion_runs());
            state.rebase_pointer();
        }

        if self.gpu_restoring() {
            // No GL on this thread until the helper is done: it would block behind it.
            self.send_idle_frame_callbacks(state);
            return;
        }
        self.upload_pending_shm_textures(state);
        if let Some(gpu) = self.primary_gpu_id.and_then(|id| self.gpus.get_mut(&id)) {
            service_captures(state, gpu.scene());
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
        if !self.devices.is_here() {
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
            let left = LOCK_CONFIRM_TIMEOUT.saturating_sub(clock::since(since));
            wakeup = Some(wakeup.map_or(left, |cur| cur.min(left)));
        }
        let now = clock::now();
        // A lock client that stops in the middle of its fade does not leave the desktop shown.
        wakeup = wakeup.into_iter().chain(state.lock_fade_wakeup(now)).min();
        if let Some((restore, _)) = &self.gpu_restore {
            wakeup = wakeup.into_iter().chain(restore.next_wakeup(now)).min();
        }
        wakeup = wakeup
            .into_iter()
            .chain(self.hidden_release.next_wakeup(now))
            .chain(self.dark_release.next_wakeup(now))
            .chain(self.devices.wake_in(now))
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
                .chain(p.hdr.sdr_first_ends_in(now))
                .chain(p.hdr.leaves_for(now))
                .chain(p.draw_at.map(|at| at.saturating_duration_since(now)))
                .chain(tick)
                .min();
        }
        wakeup
    }

    /// Every 30 s (checked only when already awake), log a one-line health summary per output.
    fn log_health_periodically(&mut self) {
        if clock::since(self.last_health_log) < Duration::from_secs(30) {
            return;
        }
        self.last_health_log = clock::now();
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
