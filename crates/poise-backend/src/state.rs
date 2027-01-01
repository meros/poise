//! The engine's state. The files below it hold what is done with each part.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;

use calloop::LoopHandle;
use poise_buffer::FormatSet;
use poise_input::Modifiers;
use poise_math::Point;
use poise_render::RgbaFrame;
use poise_render::gles::ImportedTexture;
use poise_scene::{SceneGraph, SurfaceId};
use poise_shell::{Focus, Shell};
use poise_types::{OutputId, Wallpaper, WindowId};
use smithay::backend::renderer::utils::CommitCounter;
use smithay::input::pointer::CursorImageStatus;
use smithay::input::{Seat, SeatState};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::backend::{
    ClientData, ClientId, DisconnectReason, ObjectId,
};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DisplayHandle, Resource};
use smithay::wayland::compositor::{CompositorClientState, CompositorState};
use smithay::wayland::cursor_shape::CursorShapeManagerState;
use smithay::wayland::dmabuf::{DmabufGlobal, DmabufState};
use smithay::wayland::drm_syncobj::DrmSyncobjState;
use smithay::wayland::fractional_scale::FractionalScaleManagerState;
use smithay::wayland::idle_inhibit::IdleInhibitManagerState;
use smithay::wayland::idle_notify::IdleNotifierState;
use smithay::wayland::output::OutputManagerState;
use smithay::wayland::selection::SelectionTarget;
use smithay::wayland::selection::data_device::DataDeviceState;
use smithay::wayland::selection::primary_selection::PrimarySelectionState;
use smithay::wayland::session_lock::SessionLockManagerState;
use smithay::wayland::shell::xdg::decoration::XdgDecorationState;
use smithay::wayland::shell::xdg::{ToplevelSurface, XdgShellState};
use smithay::wayland::shm::ShmState;
use smithay::wayland::single_pixel_buffer::SinglePixelBufferState;
use smithay::wayland::tablet_manager::TabletManagerState;
use smithay::wayland::viewporter::ViewporterState;
use smithay::wayland::xdg_activation::XdgActivationState;
use tracing::{debug, info, warn};

use crate::desktop_compat::DesktopCompatState;
use crate::input_protocols::InputProtocolState;
use crate::protocols::alpha_modifier::AlphaModifierGlobalState;
use crate::protocols::background_effect::BackgroundEffectGlobalState;
use crate::protocols::color_management::ColorManagementState;
use crate::protocols::color_representation::ColorRepresentationState;
use crate::protocols::effect_shape::EffectShapeGlobalState;
use crate::protocols::foreign_toplevel_list::ForeignToplevelList;
use crate::protocols::global_shortcuts::GlobalShortcuts;
use crate::protocols::layer_shell::LayerShellGlobalState;
use crate::protocols::screencopy::ScreencopyState;
use crate::protocols::toplevel_drag::ToplevelDragState;
use crate::protocols::window_view::WindowViewGlobalState;

mod buffers;
mod commands;
mod frame_callbacks;
mod layers;
mod leaving;
mod lock;
mod managed_outputs;
mod pen;
mod pointer;
mod scene_sync;
mod screen_input;
mod seat;
mod selection;
pub(crate) mod surfaces;
mod toplevels;
mod touch;
mod window_views;
mod x11_pointer;

pub use buffers::{
    CommittedBufferRecord, PendingDmabufImport, PendingShmUpload, default_dmabuf_formats,
    is_fourcc_opaque,
};
pub(crate) use buffers::{decode_shm_buffer_rgba, render_node_of};
pub use layers::TrackedLayerSurface;
pub use lock::{SessionLockStatus, TrackedLockSurface};
pub use managed_outputs::ManagedOutput;
pub use pen::{PenAxes, PenEvent};
use pointer::PointerRebase;
pub(crate) use screen_input::ScreenInput;
pub use screen_input::{ScreenDevice, ScreenInputKind};
pub use selection::RestoredSource;
pub use surfaces::TrackedSubsurface;

/// What Poise holds for an app that does not read, before it closes the connection. As much as
/// `poise-host` holds (`poise_host::app::MAX_BACKLOG`), which reads for the apps when it is there.
/// The library's 4 KiB had Poise close apps that were busy for a moment.
const UNREAD_BYTES: usize = 16 * 1024 * 1024;

/// Per-client Wayland state attached to each connected Wayland client.
#[derive(Default)]
pub struct PoiseClientState {
    pub compositor_state: CompositorClientState,
    /// Set for clients that connected through a `wp_security_context_v1` listener (Flatpak).
    pub security_context: Option<smithay::wayland::security_context::SecurityContext>,
    /// Set for clients that `poise-host` handed over.
    pub host: Option<poise_host::control::ClientInfo>,
    /// The process that connected, when it did so without `poise-host` in between.
    pub pid: Option<i32>,
    /// Its protocol error is in the log: one request can raise several.
    pub error_logged: AtomicBool,
    /// What it asked pictures of.
    pub asked: crate::privacy::Asked,
}

impl PoiseClientState {
    /// The state of a client that connected on `stream`.
    pub fn connected_on(stream: &UnixStream) -> Self {
        Self {
            pid: peer_pid(stream),
            ..Self::default()
        }
    }

    /// What to call the client in the log: its name and its process.
    fn log_name(&self) -> String {
        let pid = self.host.as_ref().map(|h| h.pid).or(self.pid);
        let sandboxed = self
            .security_context
            .as_ref()
            .and_then(|c| c.app_id.clone())
            .or_else(|| self.host.as_ref()?.sandbox.as_ref()?.app_id.clone());
        let name = sandboxed.or_else(|| process_name(pid?));
        format!(
            "{} (pid {})",
            name.as_deref().unwrap_or("unknown"),
            pid.map_or_else(|| "unknown".to_string(), |p| p.to_string()),
        )
    }
}

/// The process at the other end of `stream`, as the kernel knows it.
fn peer_pid(stream: &UnixStream) -> Option<i32> {
    smithay::reexports::rustix::net::sockopt::socket_peercred(stream)
        .ok()
        .map(|c| c.pid.as_raw_nonzero().get())
}

/// The kernel's short name (15 bytes at most) of a running process.
pub(crate) fn process_name(pid: i32) -> Option<String> {
    let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
    Some(name.trim().to_string())
}

impl ClientData for PoiseClientState {
    fn initialized(&self, client_id: ClientId) {
        debug!(?client_id, "wayland client connected");
    }

    fn disconnected(&self, client_id: ClientId, reason: DisconnectReason) {
        if let DisconnectReason::ProtocolError(err) = &reason
            && !self.error_logged.swap(true, Ordering::Relaxed)
        {
            // The app loses all its windows, and often says nothing itself.
            warn!(
                "disconnected {}: {}@{} error {}: {}",
                self.log_name(),
                err.object_interface,
                err.object_id,
                err.code,
                err.message,
            );
        }
        debug!(?client_id, ?reason, "wayland client disconnected");
    }
}

/// Main compositor state wiring Smithay protocol globals to Poise's 4 decoupled planes.
pub struct PoiseState {
    pub start_time: Instant,
    /// The time [`Self::now_ms`] gives when the harness drives the clock (`poise_tick`), so the
    /// look's timed effects (fades, the settle timeout) advance with the springs, not the wall.
    pub manual_clock_ms: Option<u64>,
    pub running: bool,
    pub display_handle: DisplayHandle,
    pub wayland_display_name: String,

    // Smithay + custom Poise protocol states
    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    /// Pings in flight and clients that stopped answering (`xdg_ping.rs`).
    pub(crate) xdg_ping: crate::xdg_ping::XdgPing,
    pub xdg_decoration_state: XdgDecorationState,
    pub layer_shell_state: LayerShellGlobalState,
    pub shm_state: ShmState,
    pub dmabuf_state: DmabufState,
    pub dmabuf_global: Option<DmabufGlobal>,
    pub dmabuf_formats: FormatSet,
    pub drm_syncobj_state: Option<DrmSyncobjState>,
    pub single_pixel_buffer_state: SinglePixelBufferState,
    pub session_lock_state: SessionLockManagerState,
    pub fractional_scale_state: FractionalScaleManagerState,
    pub viewporter_state: ViewporterState,
    pub cursor_shape_state: CursorShapeManagerState,
    pub xdg_activation_state: XdgActivationState,
    pub idle_notifier_state: IdleNotifierState<Self>,
    pub idle_inhibit_state: IdleInhibitManagerState,
    pub idle_inhibitors: HashSet<ObjectId>,
    /// Which inhibitors are visible (`idle_inhibit.rs`).
    pub(crate) idle_inhibit: crate::idle_inhibit::IdleInhibit,
    pub foreign_toplevel_list: ForeignToplevelList,
    pub seat_state: SeatState<Self>,
    pub data_device_state: DataDeviceState,
    pub primary_selection_state: PrimarySelectionState,
    pub output_manager_state: OutputManagerState,
    pub effect_shape_state: EffectShapeGlobalState,
    pub background_effect_state: BackgroundEffectGlobalState,
    pub alpha_modifier_state: AlphaModifierGlobalState,
    _window_view_state: WindowViewGlobalState,
    /// Windows that the scene draws inside the surfaces of clients.
    pub(crate) window_views: window_views::WindowViews,
    pub(crate) global_shortcuts: GlobalShortcuts,
    pub color_management_state: ColorManagementState,
    _color_representation_state: ColorRepresentationState,
    pub input_protocols: InputProtocolState,
    pub(crate) input_devices: crate::input_devices::InputDevices,
    pub desktop_compat: DesktopCompatState,
    pub loop_handle: LoopHandle<'static, Self>,
    pub screencopy: ScreencopyState,
    pub seat: Seat<Self>,
    /// Caps/Num/Scroll Lock lights (`keyboard_leds.rs`).
    pub keyboard_leds: crate::keyboard_leds::KeyboardLeds,

    // Multi-output registry
    pub outputs: HashMap<OutputId, ManagedOutput>,
    pub primary_output_id: Option<OutputId>,

    // Session lock, VT switching, DPMS, wallpaper
    pub session_lock: SessionLockStatus,
    pub(crate) lock_fade: crate::lock_fade::LockFade,
    pub pending_vt_switch: Option<i32>,
    /// The screens are black while Poise gets ready to draw (after a VT switch). Keys only switch
    /// the VT: nobody sees where they would go.
    pub input_held: bool,
    /// `poise_test_session pause|resume` asked the backend to act as on a VT switch. Only the
    /// DRM backend on a `noop` seat does.
    pub test_session_switch: Option<bool>,
    /// `poise_test_session sleep`: act as after a sleep, on the same seats.
    pub test_sleep: bool,
    pub pending_output_power: Vec<(OutputId, bool)>,
    /// Outputs that should be on, but whose last commit was refused.
    pub(crate) failed_to_light: HashSet<OutputId>,
    /// Where the shell moves the pointer ([`poise_shell::Effect::WarpPointer`]). When
    /// `defer_pointer_warps` is set (DRM), the backend applies them like libinput motion; otherwise they apply at once.
    pub pending_pointer_warps: Vec<poise_shell::PointerWarp>,
    pub defer_pointer_warps: bool,
    pub wallpaper: Option<Wallpaper>,
    /// The serial of each window's plan that its client was last configured for.
    pub(crate) configure_serials: HashMap<WindowId, u64>,
    /// An output is going because it was turned off, or because it was unplugged: the shell
    /// hears which ([`poise_shell::Event::OutputRemoved`]).
    pub(crate) disabling_output: bool,
    pub(crate) unplugging_output: bool,
    /// The engine's settings, as the shell last handed them over (contract 1).
    pub engine_config: poise_shell::EngineConfig,
    /// The shell's plan as the engine last applied it.
    pub(crate) plan: poise_shell::Plan,
    /// The focus of the plan that keyboard focus last followed.
    pub(crate) applied_focus: Focus,

    // Poise 4-plane state
    pub scene: SceneGraph,
    /// The i3 shell: the config and the bindings, the semantic rules in front of the WM, the
    /// modes, and the look chosen at start (`--look`, `appearance.look`). The WM is still `wm`.
    pub shell: crate::shell_box::ShellBox,
    /// What the engine knows: windows as clients describe them, outputs, devices, seat. The WM
    /// and the look read it; only the protocol handlers change it (`world.rs`).
    pub world: poise_shell::World,

    // Wayland <-> Plane 1/2/4 bridges
    pub pointer_pos: Point,
    /// The screen that the pointer was on when it last moved.
    pub(crate) pointer_screen: Option<OutputId>,
    /// What [`Self::rebase_pointer`] last looked at and what the pointer was last sent over.
    pointer_rebase: PointerRebase,
    pub current_modifiers: Modifiers,
    /// The keys that are down and the virtual keyboards' XKB state; what bindings do is the
    /// shell's.
    pub(crate) keys: crate::keys::KeyRouter,
    /// Touchscreens and pens.
    pub(crate) screen_input: ScreenInput,
    pub cursor_status: CursorImageStatus,
    x11_pointers: x11_pointer::X11Pointers,
    /// The icon of a client drag in progress (`dnd_icon.rs`).
    pub(crate) dnd_icon: Option<crate::dnd_icon::DndIcon>,
    /// Which windows go with drags of their apps, and the last such drag (`app_drag.rs`).
    pub(crate) toplevel_drag: ToplevelDragState,
    pub(crate) app_drag: Option<crate::app_drag::AppDrag>,
    /// What an app drags with the pointer in any other drag, and the serial of its grab.
    pub(crate) plain_drag: Option<(
        smithay::reexports::wayland_server::protocol::wl_data_source::WlDataSource,
        smithay::utils::Serial,
    )>,
    pub cursor_dirty: bool,
    /// A surface asked for a frame callback since callbacks were last answered without a
    /// frame. A backend that draws nothing answers them from a timer at the refresh rate.
    pub frame_callbacks_waiting: bool,
    /// A commit or a configure ack changed the world: the full pass (`sync_scene`) runs once
    /// after the dispatch that carried it, not once per commit, so the acks of one layout change
    /// from 40 windows cost one pass. Any `sync_scene` in between clears it.
    pub scene_sync_pending: bool,
    /// The settle rule: the configures of one layout change, the clients' answers, and
    /// the windows whose shown layout waits for them.
    pub transactions: crate::transaction::Transactions,
    /// What `has_pending_frame_callbacks` found last, until a commit, a callback sent or a
    /// surface gone can change it. Callbacks become pending only with a commit, so a kept
    /// `false` cannot hide one; a kept `true` costs at most a wakeup (step 7b part 2, item D).
    pending_callbacks_kept: std::cell::Cell<Option<bool>>,
    /// What `sync_wlr_foreign_toplevels` was last made from: the desktop's build count, the
    /// windows' surface facts and how many toplevels there are.
    foreign_toplevels_key: Option<(u64, u64, u64, usize)>,
    /// Changes whenever [`Self::plan`] does.
    plan_rev: u64,
    /// The effects of the shell call in progress (kept for its capacity).
    pub(crate) effects: poise_shell::Effects,
    pub(crate) effect_batch: Vec<poise_shell::Effect>,
    /// The loop, for the shell's sockets (`Engine::fd_watch`).
    pub(crate) fd_watch: poise_shell::FdWatch,
    /// Windows that committed new content since the shell last heard (`Event::ContentChanged`).
    pub(crate) content_changed: Vec<WindowId>,
    /// The shell's commands for the engine, oldest first, answered after its call
    /// ([`Self::answer_engine_commands`]).
    pub(crate) engine_commands: std::collections::VecDeque<String>,
    /// Switch bindings that run once the shell is back from a call.
    pub(crate) deferred_switch_triggers: Vec<&'static str>,
    /// The shell takes every pointer motion and no client gets pointer events.
    pub(crate) shell_pointer_capture: bool,
    /// The pointer moved while the shell holds it, and the shell was not told yet: when the last
    /// motion was. [`Self::deliver_held_motion`] tells it.
    pub(crate) held_motion: Option<u32>,
    /// When that motion came ([`Self::now_ms`]).
    pub(crate) held_since_ms: u64,
    /// A pass over the scene is about to run: a shell call before it leaves the drawing to it.
    pub(crate) about_to_draw: bool,
    /// Buttons that are down, and of those the ones whose press a client got.
    buttons_down: HashSet<u32>,
    buttons_to_client: HashSet<u32>,
    /// The shell's timers: token and when it is due.
    pub(crate) shell_timers: BTreeMap<u64, u64>,
    /// The cursor the shell wants over its own parts.
    pub(crate) shell_cursor_shape: Option<poise_shell::CursorShape>,
    /// `Shell::start` ran, or is running: programs it starts wait in `startup_commands`.
    shell_started: bool,
    /// `poise-host` relays the shell's IPC socket (`Engine::ipc_relayed`).
    pub(crate) ipc_relayed: bool,
    /// The window anchors of the shell's last draw ([`Self::window_anchor`]).
    window_anchors: HashMap<WindowId, poise_scene::SceneNodeId>,
    pub(crate) shell_starting: bool,
    pub(crate) startup_commands: Vec<String>,
    /// Programs that are started before their command runs.
    pub(crate) keep_ready: crate::keep_ready::KeepReady,
    pub window_toplevels: HashMap<WindowId, ToplevelSurface>,
    /// Newly created `xdg_toplevel` surfaces waiting for their initial `wl_surface.commit`
    /// (when `title` and `app_id` have been populated) so `SemanticRuleEngine` can route them
    /// atomically without stealing human focus.
    pub pending_toplevels: HashMap<ObjectId, ToplevelSurface>,
    /// The windows that were `live` in the plan last applied.
    pub(crate) live_windows: std::collections::BTreeSet<WindowId>,
    /// The windows that nobody sees, and which of them were told.
    pub(crate) suspension: crate::suspend::Suspension,
    /// When the change that is made now began.
    pub(crate) change_began: std::time::Duration,
    /// Where the time goes until a window shows its new size.
    pub(crate) resize_times: std::cell::RefCell<crate::resize_times::ResizeTimes>,
    /// When each window last had its callbacks answered ahead of a frame (`let_draw_now`), in
    /// `now_ms`.
    pub(crate) let_draw_at: std::collections::BTreeMap<WindowId, u64>,
    /// The windows in sight that were told another size and may draw once ahead of a frame for it
    /// ([`Self::let_draw_its_size`]).
    pub(crate) draws_at_once: std::collections::BTreeSet<WindowId>,
    /// When each window in sight was last told another size, in `now_ms`.
    pub(crate) sized_at: std::collections::BTreeMap<WindowId, u64>,
    pub(crate) own_sizes: crate::own_size::OwnSizes,
    /// The windows that are filmed: what lets them draw at full speed out of sight.
    pub(crate) filmed: std::cell::RefCell<frame_callbacks::Filmed>,
    pub surface_to_window: HashMap<ObjectId, WindowId>,
    pub surface_to_id: HashMap<ObjectId, SurfaceId>,
    pub surface_id_to_wl: poise_scene::SurfaceMap<WlSurface>,
    pub layer_surfaces: HashMap<ObjectId, TrackedLayerSurface>,
    pub subsurfaces: poise_scene::SurfaceMap<TrackedSubsurface>,
    /// The list `sync_subsurface_rects` reuses for the nodes it moves.
    subsurface_updates: Vec<surfaces::SubsurfaceUpdate>,
    pub focused_layer_surface: Option<ObjectId>,
    next_layer_id: u64,
    next_buffer_id: u64,
    pub pending_shm_uploads: Vec<PendingShmUpload>,
    pub pending_dmabuf_imports: Vec<PendingDmabufImport>,
    /// Client DMA-BUFs GLES has imported (made an EGLImage of). Each commit gets a new buffer
    /// id, but the renderer keeps one texture per DMA-BUF, so only a buffer it has not seen
    /// costs an import.
    pub imported_dmabufs: std::collections::HashSet<poise_buffer::WeakDmabuf>,
    /// DMA-BUFs imported for the first time since start. A steady frame adds none.
    pub dmabuf_imports: u64,
    pub committed_buffers: HashMap<u64, CommittedBufferRecord>,
    pub surface_latest_buffer: poise_scene::SurfaceMap<u64>,
    /// The generation of the surfaces, and what the shell retained, when unused buffers were
    /// last let go.
    pruned_at: (u64, Vec<u64>),
    surface_damage_commits: poise_scene::SurfaceMap<CommitCounter>,
    pub gles_textures: HashMap<u64, ImportedTexture>,
    /// Clients' buffers whose picture the next frame copies: their clients get them back after it.
    pub(crate) copied_buffers: Vec<u64>,
    /// The last pictures of windows that went, while the look fades them out.
    pub(crate) leaving: Vec<leaving::Leaving>,
    pub(crate) privacy: crate::privacy::PrivacyState,
    /// Client buffers the Vulkan renderer has a texture of, when it draws. It frees those that are
    /// taken out of here.
    pub vulkan_textures: HashSet<u64>,
    /// Which renderer draws, and why not the one that was asked for.
    pub renderer: Option<poise_render::RendererSelectionReport>,
    /// Number of GLES3 composited frame buffer-release batches currently waiting on GPU finish
    /// fences before dropping `RendererBuffer` (signaling `linux-drm-syncobj-v1` release points).
    pub in_flight_gl_releases: Arc<AtomicUsize>,
    /// Lazily populated CPU RGBA8 snapshots (single-pixel buffers and frozen snapshots when
    /// explicitly captured); live `wl_shm` buffers are decoded on demand without commit-time clones.
    pub cpu_buffer_snapshots: HashMap<u64, RgbaFrame>,
    pub pending_screenshot_path: Option<PathBuf>,

    /// Heads, runtime output overrides, `wlr-output-management` and `wlr-gamma-control` state.
    pub output_mgmt: crate::outputs::OutputManagement,
    // XWayland (xwayland-satellite), xdg_popup rendering, first-commit window placement
    pub xwayland: crate::xwayland::XwaylandState,
    /// Set when `poise-host` owns the connections of the apps.
    pub host: Option<crate::host::HostLink>,
    /// Selections that Poise offers for apps (see [`RestoredSource`]).
    restored_selections: Vec<(SelectionTarget, RestoredSource)>,
    /// What apps offer as primary selection, which Smithay does not tell.
    pub(crate) primary_offers: HashMap<ObjectId, Vec<String>>,
    /// Who held the keyboard when each serial was given out (see [`crate::selection_focus`]).
    focus_log: crate::selection_focus::FocusLog,
    pub(crate) activation: crate::activation::Activation,
    pub popups: crate::popups::PopupTracker,
    pub toplevel_policy: crate::toplevel_policy::ToplevelPolicy,
}

impl PoiseState {
    /// Construct a compositor state initialized with a single output (used by headless, nested,
    /// and offscreen-GLES backends).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        display_handle: DisplayHandle,
        loop_handle: LoopHandle<'static, Self>,
        shell: Box<dyn Shell>,
        wayland_display_name: String,
        output_name: &str,
        width: u32,
        height: u32,
    ) -> Self {
        let mut state =
            Self::new_bare_metal(display_handle, loop_handle, shell, wayland_display_name);
        // Advertise baseline zwp-linux-dmabuf-v1 formats even in headless/nested sessions so
        // clients and Tier 3 harness tests can bind the global without a DRM device.
        state.init_dmabuf_v3(default_dmabuf_formats());
        state.add_virtual_devices();
        state.add_virtual_input_devices();
        let output_id = state.add_managed_output(
            output_name,
            width,
            height,
            60_000,
            (0, 0),
            ["Poise", "Virtual", ""],
            (0, 0),
            1.0,
        );
        state.register_virtual_head(output_id, Self::virtual_head_caps());
        // Apply `output` directives from the config (scale, position, ...) on first dispatch.
        state.request_output_reconcile();
        state.pointer_pos = Point::new(width as f32 * 0.5, height as f32 * 0.5);
        state
    }

    /// Construct a bare-metal compositor state with zero virtual outputs (physical outputs are
    /// added dynamically by the DRM/KMS + udev hotplug scanner).
    pub fn new_bare_metal(
        display_handle: DisplayHandle,
        loop_handle: LoopHandle<'static, Self>,
        mut shell: Box<dyn Shell>,
        wayland_display_name: String,
    ) -> Self {
        // For every app that connects from here on.
        display_handle
            .backend_handle()
            .set_default_max_buffer_size(UNREAD_BYTES);
        let config = shell.engine_config().clone();
        let settle_hold_ms = config.settle_hold_ms.unwrap_or(crate::transaction::HOLD_MS);
        let compositor_state = CompositorState::new::<Self>(&display_handle);
        let xdg_shell_state = XdgShellState::new_with_capabilities::<Self>(
            &display_handle,
            // As sway: clients need not offer maximize, minimize or a window menu. The plan adds
            // the first two for the windows that can be.
            [xdg_toplevel::WmCapabilities::Fullscreen],
        );
        let xdg_decoration_state = XdgDecorationState::new::<Self>(&display_handle);
        let layer_shell_state = LayerShellGlobalState::new::<Self>(&display_handle);
        let shm_state = ShmState::new::<Self>(&display_handle, vec![]);
        let dmabuf_state = DmabufState::new();
        let single_pixel_buffer_state = SinglePixelBufferState::new::<Self>(&display_handle);
        let session_lock_state = SessionLockManagerState::new::<Self, _>(
            &display_handle,
            crate::desktop_compat::is_unsandboxed,
        );
        let fractional_scale_state = FractionalScaleManagerState::new::<Self>(&display_handle);
        let viewporter_state = ViewporterState::new::<Self>(&display_handle);
        let cursor_shape_state = CursorShapeManagerState::new::<Self>(&display_handle);
        TabletManagerState::new::<Self>(&display_handle);
        let xdg_activation_state = XdgActivationState::new::<Self>(&display_handle);
        let idle_notifier_state = IdleNotifierState::new(&display_handle, loop_handle.clone());
        let fd_watch = crate::engine::LoopWatch::shared(loop_handle.clone());
        let idle_inhibit_state = IdleInhibitManagerState::new::<Self>(&display_handle);
        let foreign_toplevel_list = ForeignToplevelList::new(&display_handle);
        let mut seat_state = SeatState::new();
        let data_device_state = DataDeviceState::new::<Self>(&display_handle);
        let primary_selection_state = PrimarySelectionState::new::<Self>(&display_handle);
        let output_manager_state = OutputManagerState::new_with_xdg_output::<Self>(&display_handle);
        let effect_shape_state = EffectShapeGlobalState::new::<Self>(&display_handle);
        let background_effect_state = BackgroundEffectGlobalState::new(&display_handle);
        let alpha_modifier_state = AlphaModifierGlobalState::new::<Self>(&display_handle);
        let window_view_state = WindowViewGlobalState::new(&display_handle);
        let global_shortcuts = GlobalShortcuts::new(&display_handle);
        let color_management_state = ColorManagementState::new::<Self>(&display_handle);
        let color_representation_state = ColorRepresentationState::new(&display_handle);
        let toplevel_drag = ToplevelDragState::new::<Self>(&display_handle);
        let input_protocols = InputProtocolState::new(&display_handle, &config.input);
        let desktop_compat = DesktopCompatState::new(&display_handle, &primary_selection_state);
        let screencopy = ScreencopyState::new(&display_handle);

        let mut seat = seat_state.new_wl_seat(&display_handle, "seat0");
        let keyboard = config.input.for_device("", "keyboard");
        let input_devices = crate::input_devices::InputDevices::new(&keyboard);
        let (rate, delay) = crate::input_devices::repeat_of(&keyboard);
        let keymap = keyboard.keymap();
        let xkb = crate::input_devices::xkb_config(&keymap);
        if let Err(err) = seat.add_keyboard(xkb, delay, rate) {
            warn!("custom XKB config failed ({err}); falling back to default US layout");
            let _ = seat.add_keyboard(Default::default(), 200, 35);
        }
        seat.add_pointer();
        let keyboard_leds = crate::keyboard_leds::KeyboardLeds::new(
            seat.get_keyboard().as_ref(),
            config.input.xkb_numlock,
            keyboard.xkb_capslock.unwrap_or_default(),
        );

        let wallpaper = config.wallpaper.wallpaper();
        // Decoded while the GPU and the outputs start, so the first frame does not wait for it.
        if let Some(Wallpaper::Image(path)) = &wallpaper {
            poise_render::gles::prefetch_wallpaper(path);
        }
        let mut scene = SceneGraph::new();
        let world = poise_shell::World::new();
        {
            let no_surfaces = |_| None;
            let frame = poise_shell::Frame {
                world: &world,
                held: &std::collections::BTreeSet::new(),
                surfaces: &no_surfaces,
                now_ms: 0,
            };
            shell.draw(&frame, &mut scene);
        }

        Self {
            start_time: Instant::now(),
            manual_clock_ms: None,
            running: true,
            display_handle,
            wayland_display_name,
            compositor_state,
            xdg_shell_state,
            xdg_ping: crate::xdg_ping::XdgPing::default(),
            xdg_decoration_state,
            layer_shell_state,
            shm_state,
            dmabuf_state,
            dmabuf_global: None,
            dmabuf_formats: FormatSet::default(),
            drm_syncobj_state: None,
            single_pixel_buffer_state,
            session_lock_state,
            fractional_scale_state,
            viewporter_state,
            cursor_shape_state,
            xdg_activation_state,
            idle_notifier_state,
            idle_inhibit_state,
            idle_inhibitors: HashSet::new(),
            idle_inhibit: crate::idle_inhibit::IdleInhibit::default(),
            foreign_toplevel_list,
            seat_state,
            data_device_state,
            primary_selection_state,
            output_manager_state,
            effect_shape_state,
            background_effect_state,
            alpha_modifier_state,
            _window_view_state: window_view_state,
            window_views: window_views::WindowViews::default(),
            global_shortcuts,
            color_management_state,
            _color_representation_state: color_representation_state,
            input_protocols,
            input_devices,
            desktop_compat,
            loop_handle,
            screencopy,
            seat,
            keyboard_leds,
            outputs: HashMap::new(),
            primary_output_id: None,
            session_lock: SessionLockStatus::Unlocked,
            lock_fade: crate::lock_fade::LockFade::default(),
            pending_vt_switch: None,
            input_held: false,
            test_session_switch: None,
            test_sleep: false,
            pending_output_power: Vec::new(),
            failed_to_light: HashSet::new(),
            pending_pointer_warps: Vec::new(),
            defer_pointer_warps: false,
            wallpaper,
            configure_serials: HashMap::new(),
            plan: poise_shell::Plan::default(),
            disabling_output: false,
            unplugging_output: false,
            applied_focus: Focus::None,
            scene,
            shell: crate::shell_box::ShellBox::new(shell),
            engine_config: config,
            world,
            pointer_pos: Point::new(0.0, 0.0),
            pointer_screen: None,
            pointer_rebase: PointerRebase::default(),
            current_modifiers: Modifiers::NONE,
            keys: crate::keys::KeyRouter::default(),
            screen_input: ScreenInput::default(),
            cursor_status: CursorImageStatus::default_named(),
            x11_pointers: x11_pointer::X11Pointers::default(),
            dnd_icon: None,
            toplevel_drag,
            app_drag: None,
            plain_drag: None,
            cursor_dirty: true,
            frame_callbacks_waiting: false,
            scene_sync_pending: false,
            transactions: crate::transaction::Transactions::new(settle_hold_ms),
            pending_callbacks_kept: std::cell::Cell::new(None),
            foreign_toplevels_key: None,
            plan_rev: 0,
            effects: poise_shell::Effects::default(),
            effect_batch: Vec::new(),
            fd_watch,
            content_changed: Vec::new(),
            engine_commands: std::collections::VecDeque::new(),
            deferred_switch_triggers: Vec::new(),
            shell_pointer_capture: false,
            held_motion: None,
            held_since_ms: 0,
            about_to_draw: false,
            buttons_down: HashSet::new(),
            buttons_to_client: HashSet::new(),
            shell_timers: BTreeMap::new(),
            shell_cursor_shape: None,
            shell_started: false,
            ipc_relayed: false,
            window_anchors: HashMap::new(),
            shell_starting: false,
            startup_commands: Vec::new(),
            keep_ready: crate::keep_ready::KeepReady::default(),
            window_toplevels: HashMap::new(),
            pending_toplevels: HashMap::new(),
            live_windows: std::collections::BTreeSet::new(),
            suspension: crate::suspend::Suspension::default(),
            change_began: std::time::Duration::ZERO,
            resize_times: std::cell::RefCell::default(),
            let_draw_at: std::collections::BTreeMap::new(),
            draws_at_once: std::collections::BTreeSet::new(),
            sized_at: std::collections::BTreeMap::new(),
            own_sizes: crate::own_size::OwnSizes::default(),
            filmed: std::cell::RefCell::default(),
            surface_to_window: HashMap::new(),
            surface_to_id: HashMap::new(),
            surface_id_to_wl: Default::default(),
            layer_surfaces: HashMap::new(),
            subsurfaces: Default::default(),
            subsurface_updates: Vec::new(),
            focused_layer_surface: None,
            next_layer_id: 1,
            next_buffer_id: 1,
            pending_shm_uploads: Vec::new(),
            pending_dmabuf_imports: Vec::new(),
            imported_dmabufs: std::collections::HashSet::new(),
            dmabuf_imports: 0,
            committed_buffers: HashMap::new(),
            surface_latest_buffer: Default::default(),
            pruned_at: Default::default(),
            surface_damage_commits: Default::default(),
            gles_textures: HashMap::new(),
            copied_buffers: Vec::new(),
            leaving: Vec::new(),
            privacy: Default::default(),
            vulkan_textures: HashSet::new(),
            renderer: None,
            in_flight_gl_releases: Arc::new(AtomicUsize::new(0)),
            cpu_buffer_snapshots: HashMap::new(),
            pending_screenshot_path: None,
            xwayland: Default::default(),
            host: None,
            restored_selections: Vec::new(),
            primary_offers: HashMap::new(),
            focus_log: Default::default(),
            activation: Default::default(),
            popups: Default::default(),
            toplevel_policy: Default::default(),
            output_mgmt: crate::outputs::OutputManagement::default(),
        }
        .with_output_management_globals()
    }

    fn with_output_management_globals(mut self) -> Self {
        crate::protocols::output_management::init_globals(&mut self);
        self.load_first_keymap_file();
        self
    }

    /// Start the shell once (`Shell::start`). The programs it asks to start wait for
    /// [`Self::run_startup_commands`].
    pub(crate) fn start_shell(&mut self) {
        if self.shell_started {
            return;
        }
        self.shell_started = true;
        self.shell_starting = true;
        self.call_shell(|shell, me, fx| shell.start(me, fx));
        self.shell_starting = false;
    }

    /// Spawn what the shell asked to start when it started (the config's `exec` and
    /// `exec_always`), with the Sway/Wayland session env, on the first start of a session.
    pub fn run_startup_commands(&mut self) {
        self.start_shell();
        self.start_keep_ready();
        let commands = std::mem::take(&mut self.startup_commands);
        if !self.is_first_start() {
            return;
        }
        for cmd in commands {
            self.spawn_command(&cmd);
        }
    }

    /// Spawn a shell command with `WAYLAND_DISPLAY`, `SWAYSOCK`, `I3SOCK`, and Sway desktop env,
    /// minus Poise's own library environment ([`crate::child_env`]). Its first window opens where
    /// a new one would open now.
    pub fn spawn_command(&mut self, cmd_str: &str) {
        let place = self.with_shell(|shell, _| shell.place());
        self.spawn_app(cmd_str, place);
    }

    /// [`Self::spawn_command`], with the first window at `place`.
    pub(crate) fn spawn_app(&mut self, cmd_str: &str, place: Option<poise_shell::Place>) {
        let token = self.start_token(place);
        // As sway: `DESKTOP_STARTUP_ID` is the same thing for X11 apps.
        let env = [
            ("XDG_ACTIVATION_TOKEN", token.as_str()),
            ("DESKTOP_STARTUP_ID", token.as_str()),
        ];
        if let Some(pid) = self.spawn_with(cmd_str, &env) {
            self.app_started(pid, token);
        }
    }

    /// Spawn a shell command that opens no window. Returns its process id.
    pub(crate) fn spawn_with(&self, cmd_str: &str, env: &[(&str, &str)]) -> Option<u32> {
        info!(command = %cmd_str, "spawning command");
        let mut child = Command::new("sh");
        child
            .arg("-c")
            .arg(cmd_str)
            .env("WAYLAND_DISPLAY", &self.wayland_display_name)
            .envs(self.engine_config.child_env().iter().map(|(k, v)| (k, v)))
            .env(
                "XDG_CURRENT_DESKTOP",
                crate::session_env::XDG_CURRENT_DESKTOP,
            )
            .env("XDG_SESSION_TYPE", "wayland")
            // Never the ones that Poise was started with.
            .env_remove("XDG_ACTIVATION_TOKEN")
            .env_remove("DESKTOP_STARTUP_ID")
            .envs(env.iter().copied());
        crate::child_env::sanitize_child_env(&mut child);
        crate::xcursor::apply_child_env(&mut child);
        self.apply_display_env(&mut child);
        match child.spawn() {
            Ok(mut child) => {
                let pid = child.id();
                // Until somebody waits for it, a program that ended stays in the process list,
                // and whoever looks for it by name finds it running.
                let waiting = std::thread::Builder::new()
                    .name("poise-app-wait".into())
                    .stack_size(64 * 1024)
                    .spawn(move || child.wait());
                if let Err(err) = waiting {
                    warn!(command = %cmd_str, "cannot wait for its end: {err}");
                }
                Some(pid)
            }
            Err(err) => {
                warn!(command = %cmd_str, "failed to spawn: {err}");
                None
            }
        }
    }

    #[must_use]
    pub fn now_ms(&self) -> u64 {
        self.manual_clock_ms
            .unwrap_or_else(|| self.start_time.elapsed().as_millis() as u64)
    }

    /// A frame of `output` that was begun at `began` is on its way, for [`crate::resize_times`].
    pub(crate) fn note_frame(&self, output: Option<OutputId>, began: std::time::Duration) {
        let mut times = self.resize_times.borrow_mut();
        if !times.is_idle() {
            let now = crate::desktop_compat::monotonic_now();
            times.submitted(output, (began, now), |w| self.transactions.waits_for(w));
        }
    }

    /// The same where a frame is on the screen as soon as it is drawn.
    pub(crate) fn note_shown_frame(&self, began: std::time::Instant) {
        let now = crate::desktop_compat::monotonic_now();
        self.note_frame(None, now.saturating_sub(began.elapsed()));
        self.resize_times.borrow_mut().shown(None, now);
    }

    /// Count a presented frame (the engine's counter) and tell the shell its time.
    pub fn record_frame(&mut self, frame_us: u64, direct_scanout: bool) {
        crate::counters::FRAMES.fetch_add(1, Ordering::Relaxed);
        self.give_back_copied();
        self.deliver(&poise_shell::Event::Presented {
            frame_us,
            direct_scanout,
        });
    }

    /// Execute hardware switch bindings (e.g. `"lid:on"`, `"lid:off"`).
    pub fn handle_switch_trigger(&mut self, trigger: &str) {
        match trigger {
            "lid:on" => self.output_mgmt.lid_closed = Some(true),
            "lid:off" => self.output_mgmt.lid_closed = Some(false),
            _ => {}
        }
        let (switch, on) = match trigger {
            "lid:on" => (poise_shell::Switch::Lid, true),
            "lid:off" => (poise_shell::Switch::Lid, false),
            "tablet:on" => (poise_shell::Switch::Tablet, true),
            "tablet:off" => (poise_shell::Switch::Tablet, false),
            _ => return,
        };
        self.deliver(&poise_shell::Event::Switch { switch, on });
    }

    /// The process behind a surface, also when `poise-host` is in between.
    pub(crate) fn client_pid(&self, surface: &WlSurface) -> Option<i32> {
        self.pid_of(&surface.client()?)
    }

    /// The process behind a client, also when `poise-host` is in between.
    pub(crate) fn pid_of(&self, client: &Client) -> Option<i32> {
        if let Some(info) = crate::host::host_info(client) {
            return Some(info.pid);
        }
        let credentials = client.get_credentials(&self.display_handle);
        credentials.ok().map(|c| c.pid)
    }
}
