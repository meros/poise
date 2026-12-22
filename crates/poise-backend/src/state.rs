use std::collections::{BTreeMap, HashMap, HashSet};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use calloop::generic::Generic;
use calloop::{Interest, LoopHandle, Mode as CalloopMode, PostAction};
use poise_ai::presence::{Presence, ProvenanceKind};
use poise_config::{FocusFollowsMouse, FocusOnWindowActivation, LookKind, PoiseConfig};
use poise_desktop::Look;
use poise_input::{
    AgentPeekStyle, CompositionModeStack, InputAction, InputEvent, Keymap, LayoutPreviewMode,
    ModeOutcome, Modifiers, PointerButton,
};
use poise_look_fx::{ReconcilerConfig, SceneReconciler, Surroundings};
use poise_look_win31::Win31Look;
use poise_math::{ColorDescription, LinearRgba, Point, Rect};
use poise_render::gles::ImportedTexture;
use poise_render::{CursorDescriptor, RgbaFrame};
use poise_scene::{
    BufferHandle, InputRegion, InputRegionOp, OverlayState, SceneGraph, SceneNodeId, SceneNodeKind,
    SurfaceId,
};
use poise_wm::{
    LayerKeyboardInteractivity, LayerPlane, LayerSpec, LayoutDiff, OutputId, Wallpaper, WindowId,
    WmCommand, WmEvent, WmState, arrange_layers,
};
use serde_json::json;

use crate::ai_bridge::{AiRuntimeBridge, EventTopic, TelemetryBridge};
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::allocator::format::FormatSet;
use smithay::backend::allocator::{
    Buffer as AllocatorBuffer, Format as DrmFormat, Fourcc, Modifier,
};
use smithay::backend::drm::DrmDeviceFd;
use smithay::backend::egl::EGLDevice;
use smithay::backend::input::AxisSource;
use smithay::backend::renderer::ImportDma;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::sync::{Fence, SyncPoint};
use smithay::backend::renderer::utils::{
    Buffer as RendererBuffer, CommitCounter, RendererSurfaceStateUserData, on_commit_buffer_handler,
};
use smithay::input::keyboard::XkbConfig;
use smithay::input::pointer::{AxisFrame, CursorImageStatus, CursorImageSurfaceData};
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::output::{
    Mode as OutputMode, Output as SmithayOutput, PhysicalProperties, Scale as OutputScale, Subpixel,
};
use smithay::reexports::wayland_protocols::ext::session_lock::v1::server::{
    ext_session_lock_manager_v1::ExtSessionLockManagerV1,
    ext_session_lock_surface_v1::ExtSessionLockSurfaceV1,
    ext_session_lock_v1::{self, ExtSessionLockV1},
};
use smithay::reexports::wayland_protocols::wp::primary_selection::zv1::server::{
    zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1,
    zwp_primary_selection_device_v1::{self, ZwpPrimarySelectionDeviceV1},
    zwp_primary_selection_source_v1::{self, ZwpPrimarySelectionSourceV1},
};
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::backend::{
    ClientData, ClientId, DisconnectReason, GlobalId, ObjectId,
};
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_data_device::{self, WlDataDevice};
use smithay::reexports::wayland_server::protocol::wl_data_device_manager::WlDataDeviceManager;
use smithay::reexports::wayland_server::protocol::wl_data_source::WlDataSource;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_seat::WlSeat;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, Resource, delegate_dispatch,
    delegate_global_dispatch,
};
use smithay::utils::{
    Buffer as BufferCoords, Logical, Point as SmithayPoint, Rectangle, SERIAL_COUNTER,
    Size as SmithaySize,
};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    BufferAssignment, CompositorClientState, CompositorHandler, CompositorState, RectangleKind,
    RegionAttributes,
    SubsurfaceCachedState, SurfaceAttributes, SurfaceData, TraversalAction, add_blocker, add_pre_commit_hook, get_parent, with_states,
    with_surface_tree_downward,
};
use smithay::wayland::cursor_shape::CursorShapeManagerState;
use smithay::wayland::dmabuf::{
    DmabufFeedback, DmabufFeedbackBuilder, DmabufGlobal, DmabufHandler, DmabufState,
    ImportNotifier, get_dmabuf,
};
use smithay::wayland::drm_syncobj::{
    DrmSyncPoint, DrmSyncobjCachedState, DrmSyncobjHandler, DrmSyncobjState,
    supports_syncobj_eventfd,
};
use smithay::wayland::foreign_toplevel_list::{
    ForeignToplevelHandle, ForeignToplevelListHandler, ForeignToplevelListState,
};
use smithay::wayland::fractional_scale::{
    self, FractionalScaleHandler, FractionalScaleManagerState,
};
use smithay::wayland::idle_inhibit::{IdleInhibitHandler, IdleInhibitManagerState};
use smithay::wayland::idle_notify::{IdleNotifierHandler, IdleNotifierState};
use smithay::wayland::output::{OutputHandler, OutputManagerState};
use smithay::wayland::presentation::PresentationFeedbackCachedState;
use smithay::wayland::selection::data_device::{
    self, ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, DataDeviceUserData,
    DataSourceUserData, ServerDndGrabHandler, set_data_device_focus,
};
use smithay::wayland::selection::primary_selection::{
    self, PrimaryDeviceManagerGlobalData, PrimaryDeviceUserData, PrimarySelectionHandler,
    PrimarySelectionState, PrimarySourceUserData, set_primary_focus,
};
use smithay::wayland::selection::{SelectionHandler, SelectionSource, SelectionTarget};
use smithay::wayland::session_lock::{
    ExtLockSurfaceUserData, LockSurface, SessionLockHandler, SessionLockManagerGlobalData,
    SessionLockManagerState, SessionLockState, SessionLocker,
};
use smithay::wayland::shell::xdg::decoration::{XdgDecorationHandler, XdgDecorationState};
use smithay::wayland::shell::xdg::{
    PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
};
use smithay::wayland::shm::{ShmHandler, ShmState, with_buffer_contents};
use smithay::wayland::single_pixel_buffer::{SinglePixelBufferState, get_single_pixel_buffer};
use smithay::wayland::viewporter::{ViewportCachedState, ViewporterState};
use smithay::wayland::xdg_activation::{
    XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
};
use smithay::{
    delegate_compositor, delegate_cursor_shape, delegate_dmabuf,
    delegate_drm_syncobj, delegate_foreign_toplevel_list, delegate_fractional_scale,
    delegate_idle_inhibit, delegate_idle_notify, delegate_output,
    delegate_shm, delegate_single_pixel_buffer,
    delegate_viewporter, delegate_xdg_activation, delegate_xdg_decoration, delegate_xdg_shell,
};
use tracing::{debug, info, warn};

use crate::desktop_compat::DesktopCompatState;
use crate::input_protocols::InputProtocolState;
use crate::protocols::alpha_modifier::{AlphaModifierGlobalState, commit_surface_alpha};
use crate::protocols::color_management::{
    ColorManagementHandler, ColorManagementState, commit_surface_color_description,
};
use crate::protocols::effect_shape::{EffectShapeGlobalState, commit_surface_effect_shape};
use crate::protocols::layer_shell::{
    LayerShellGlobalState, LayerSurfaceConfig, PoiseLayerShellHandler, PoiseLayerSurface,
    commit_layer_surface_state,
};
use crate::protocols::screencopy::ScreencopyState;
use crate::{
    delegate_alpha_modifier, delegate_color_management, delegate_effect_shape,
    delegate_poise_layer_shell,
};
use wayland_protocols_wlr::layer_shell::v1::server::zwlr_layer_surface_v1::ZwlrLayerSurfaceV1;

/// Per-client Wayland state attached to each connected Wayland client.
#[derive(Default)]
pub struct PoiseClientState {
    pub compositor_state: CompositorClientState,
    /// Set for clients that connected through a `wp_security_context_v1` listener (Flatpak).
    pub security_context: Option<smithay::wayland::security_context::SecurityContext>,
    /// Set for clients that `poise-host` handed over.
    pub host: Option<poise_host::control::ClientInfo>,
}

impl ClientData for PoiseClientState {
    fn initialized(&self, client_id: ClientId) {
        debug!(?client_id, "wayland client connected");
    }

    fn disconnected(&self, client_id: ClientId, reason: DisconnectReason) {
        debug!(?client_id, ?reason, "wayland client disconnected");
    }
}

/// Pending CPU-backed (`wp_single_pixel_buffer_v1` or `wl_shm`) upload queued for GLES texture
/// creation or partial-damage `update_memory`.
///
/// `Shm` entries hold a lightweight `RendererBuffer` reference instead of eagerly copying 33 MB
/// per 4K commit into heap memory; pixels are uploaded straight from the SHM pool on the render
/// turn, honoring `wl_surface.damage_buffer` sub-rects whenever the existing texture is reusable.
#[derive(Debug, Clone)]
pub enum PendingShmUpload {
    SinglePixel {
        surface_id: SurfaceId,
        buffer_id: u64,
        opaque: bool,
        rgba: [u8; 4],
    },
    Shm {
        surface_id: SurfaceId,
        buffer_id: u64,
        reuse_existing: bool,
        width: u32,
        height: u32,
        opaque: bool,
        buffer: RendererBuffer,
        damage_rects: Vec<Rectangle<i32, BufferCoords>>,
    },
}

impl PendingShmUpload {
    #[must_use]
    pub fn surface_id(&self) -> SurfaceId {
        match self {
            Self::SinglePixel { surface_id, .. } | Self::Shm { surface_id, .. } => *surface_id,
        }
    }

    #[must_use]
    pub fn buffer_id(&self) -> u64 {
        match self {
            Self::SinglePixel { buffer_id, .. } | Self::Shm { buffer_id, .. } => *buffer_id,
        }
    }
}

/// Newly committed DMA-BUF queued for GLES texture import (when GPU compositing is required).
#[derive(Debug, Clone)]
pub struct PendingDmabufImport {
    pub surface_id: SurfaceId,
    pub buffer_id: u64,
    pub dmabuf: Dmabuf,
}

/// Tracked committed Wayland buffer with optional DMA-BUF and `linux-drm-syncobj-v1` acquire point.
///
/// Holding `renderer_buffer` keeps the underlying `WlBuffer` alive and ensures Smithay signals
/// any attached `linux-drm-syncobj-v1` release point + `wl_buffer.release` once all references drop.
#[derive(Debug, Clone)]
pub struct CommittedBufferRecord {
    pub buffer_id: u64,
    pub surface_id: SurfaceId,
    pub renderer_buffer: RendererBuffer,
    pub dmabuf: Option<Dmabuf>,
    pub acquire_point: Option<DrmSyncPoint>,
    pub width: u32,
    pub height: u32,
    pub opaque: bool,
}

/// Layer-shell surface tracking for swaypplet glass overlays, bars, and OSDs.
pub struct TrackedLayerSurface {
    pub id: u64,
    pub layer_surface: PoiseLayerSurface,
    pub surface_id: SurfaceId,
    pub scene_node: SceneNodeId,
    pub output_id: Option<OutputId>,
    pub namespace: String,
    pub layer: LayerPlane,
    pub rect: Rect,
    pub keyboard_interactivity: LayerKeyboardInteractivity,
    pub mapped: bool,
}

/// Child `wl_subsurface` attached to a toplevel or layer surface.
pub struct TrackedSubsurface {
    pub parent_surface: SurfaceId,
    pub surface_id: SurfaceId,
    pub scene_node: SceneNodeId,
    pub offset: Point,
    pub z_order: i32,
}

/// Tracked `ext-session-lock-v1` surface bound to a specific output.
pub struct TrackedLockSurface {
    pub lock_surface: LockSurface,
    pub surface_id: SurfaceId,
    pub output_id: OutputId,
}

/// Lifecycle state of `ext-session-lock-v1`.
pub enum SessionLockStatus {
    Unlocked,
    /// Lock requested; waiting for outputs to present a cleared/lock frame before confirming.
    Locking {
        locker: Option<SessionLocker>,
        owner: ExtSessionLockV1,
        surfaces: HashMap<OutputId, TrackedLockSurface>,
        since: Instant,
    },
    /// Lock confirmed (`ext_session_lock_v1.locked` sent to the lock client).
    Locked {
        /// `None` when the lock is from before this Poise and its client is not back yet.
        owner: Option<ExtSessionLockV1>,
        surfaces: HashMap<OutputId, TrackedLockSurface>,
    },
}

impl SessionLockStatus {
    #[must_use]
    pub fn is_locked(&self) -> bool {
        !matches!(self, Self::Unlocked)
    }

    /// The lock object that holds the session. It can be dead: a crashed locker does not unlock.
    #[must_use]
    pub fn owner(&self) -> Option<&ExtSessionLockV1> {
        match self {
            Self::Unlocked => None,
            Self::Locking { owner, .. } => Some(owner),
            Self::Locked { owner, .. } => owner.as_ref(),
        }
    }

    #[must_use]
    pub fn surfaces(&self) -> Option<&HashMap<OutputId, TrackedLockSurface>> {
        match self {
            Self::Unlocked => None,
            Self::Locking { surfaces, .. } | Self::Locked { surfaces, .. } => Some(surfaces),
        }
    }

    pub fn surfaces_mut(&mut self) -> Option<&mut HashMap<OutputId, TrackedLockSurface>> {
        match self {
            Self::Unlocked => None,
            Self::Locking { surfaces, .. } | Self::Locked { surfaces, .. } => Some(surfaces),
        }
    }
}

/// Managed Wayland output paired with Plane 1 `OutputId` and fractional scale state.
pub struct ManagedOutput {
    pub id: OutputId,
    pub name: String,
    pub smithay_output: SmithayOutput,
    pub global_id: GlobalId,
    pub physical_size: (u32, u32),
    pub refresh_mhz: i32,
    pub scale: f32,
    pub transform: poise_wm::OutputTransform,
    /// Active colorimetric & HDR description advertised via `wp-color-management-v1`.
    pub color_description: ColorDescription,
}

/// Kind of interactive floating window drag (move, or 8-way edge/corner resize).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FloatingDragKind {
    Move,
    Resize {
        left: bool,
        right: bool,
        top: bool,
        bottom: bool,
    },
}

impl FloatingDragKind {
    #[must_use]
    pub const fn is_resize(self) -> bool {
        matches!(self, Self::Resize { .. })
    }

    #[must_use]
    fn from_xdg_edge(edge: xdg_toplevel::ResizeEdge) -> Option<Self> {
        let (left, right, top, bottom) = match edge {
            xdg_toplevel::ResizeEdge::Top => (false, false, true, false),
            xdg_toplevel::ResizeEdge::Bottom => (false, false, false, true),
            xdg_toplevel::ResizeEdge::Left => (true, false, false, false),
            xdg_toplevel::ResizeEdge::Right => (false, true, false, false),
            xdg_toplevel::ResizeEdge::TopLeft => (true, false, true, false),
            xdg_toplevel::ResizeEdge::BottomLeft => (true, false, false, true),
            xdg_toplevel::ResizeEdge::TopRight => (false, true, true, false),
            xdg_toplevel::ResizeEdge::BottomRight => (false, true, false, true),
            _ => return None,
        };
        Some(Self::Resize {
            left,
            right,
            top,
            bottom,
        })
    }
}

/// Active interactive floating move/resize drag (`floating_modifier` or CSD `move`/`resize`).
#[derive(Debug, Clone, Copy)]
pub struct FloatingDrag {
    pub window: WindowId,
    pub kind: FloatingDragKind,
    pub start_pointer: Point,
    pub start_rect: Rect,
}

/// Main compositor state wiring Smithay protocol globals to Poise's 4 decoupled planes.
pub struct PoiseState {
    pub start_time: Instant,
    /// The time [`Self::now_ms`] gives when the harness drives the clock (`poise_tick`), so the
    /// look's timed effects (fades, the settle timeout) advance with the springs, not the wall.
    pub manual_clock_ms: Option<u64>,
    pub running: bool,
    pub display_handle: DisplayHandle,
    pub config_path: Option<PathBuf>,
    pub wayland_display_name: String,
    pub ipc_socket_path: PathBuf,
    pub ai_socket_path: PathBuf,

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
    pub foreign_toplevel_list: ForeignToplevelListState,
    pub seat_state: SeatState<Self>,
    pub data_device_state: DataDeviceState,
    pub primary_selection_state: PrimarySelectionState,
    pub output_manager_state: OutputManagerState,
    pub effect_shape_state: EffectShapeGlobalState,
    pub alpha_modifier_state: AlphaModifierGlobalState,
    pub color_management_state: ColorManagementState,
    pub input_protocols: InputProtocolState,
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
    pub pending_vt_switch: Option<i32>,
    /// The screens are black while Poise gets ready to draw (after a VT switch). Keys only switch
    /// the VT: nobody sees where they would go.
    pub input_held: bool,
    /// `poise_test_session pause|resume` asked the backend to act as on a VT switch. Only the
    /// DRM backend on a `noop` seat does.
    pub test_session_switch: Option<bool>,
    pub pending_output_power: Vec<(OutputId, bool)>,
    /// Pointer targets from `seat - cursor move|set`. When `defer_pointer_warps` is set (DRM),
    /// the backend applies them like libinput motion; otherwise they apply at once.
    pub pending_pointer_warps: Vec<Point>,
    pub defer_pointer_warps: bool,
    pub wallpaper: Option<Wallpaper>,

    // Poise 4-plane state
    pub config: PoiseConfig,
    /// What `GET_CONFIG` answers: the loaded file's text (see [`config_text`]).
    pub config_raw: String,
    pub wm: WmState,
    pub scene: SceneGraph,
    /// The look, chosen at start (`--look`, `appearance.look`). The same interface for every
    /// look; it becomes the look half of the shell in step 6.
    pub look: Box<dyn Look>,
    /// What the WM shows the look, kept while nothing in it changes.
    pub desktop_cache: poise_wm::desktop::DesktopCache,
    /// Agent pulses, and the styles that agents and the spotlight give windows.
    pub presence: Presence,
    /// What the engine knows: windows as clients describe them, outputs, devices, seat. The WM
    /// and the look read it; only the protocol handlers change it (`world.rs`).
    pub world: poise_shell::World,
    /// The scale of each output in `world`, for the look's metrics.
    look_scales: BTreeMap<OutputId, f32>,
    /// Overlay state for a look that draws no overlays.
    no_overlays: OverlayState,
    pub mode_stack: CompositionModeStack,
    pub keymap: Keymap,

    // Wayland <-> Plane 1/2/4 bridges
    pub pointer_pos: Point,
    pub tab_scroll_accum: f64,
    /// The window and the output that the pointer was last seen over (focus follows mouse).
    pointer_over: (Option<WindowId>, Option<OutputId>),
    /// What [`Self::rebase_pointer`] last looked at and what the pointer was last sent over.
    pointer_rebase: PointerRebase,
    pub current_modifiers: Modifiers,
    /// Which keys clients hold, and bindings that wait for a release or repeat.
    pub(crate) keys: crate::keys::KeyRouter,
    pub floating_drag: Option<FloatingDrag>,
    /// A press on a part of the look holds the pointer until its release.
    look_press: bool,
    /// The last press on a part and when, for a double click.
    last_part_press: Option<(poise_desktop::ItemKey, poise_desktop::Part, u64)>,
    pub cursor_status: CursorImageStatus,
    /// The icon of a client drag in progress (`dnd_icon.rs`).
    pub(crate) dnd_icon: Option<crate::dnd_icon::DndIcon>,
    pub cursor_dirty: bool,
    /// A surface asked for a frame callback since callbacks were last answered without a
    /// frame. A backend that draws nothing answers them from a timer at the refresh rate.
    pub frame_callbacks_waiting: bool,
    /// What `sync_wlr_foreign_toplevels` was last made from: the desktop's build count, the
    /// windows' surface facts and how many toplevels there are.
    foreign_toplevels_key: Option<(u64, u64, usize)>,
    pub window_toplevels: HashMap<WindowId, ToplevelSurface>,
    /// Newly created `xdg_toplevel` surfaces waiting for their initial `wl_surface.commit`
    /// (when `title` and `app_id` have been populated) so `SemanticRuleEngine` can route them
    /// atomically without stealing human focus.
    pub pending_toplevels: HashMap<ObjectId, ToplevelSurface>,
    pub window_foreign_handles: HashMap<WindowId, ForeignToplevelHandle>,
    pub surface_to_window: HashMap<ObjectId, WindowId>,
    pub surface_to_id: HashMap<ObjectId, SurfaceId>,
    pub surface_id_to_wl: HashMap<SurfaceId, WlSurface>,
    pub layer_surfaces: HashMap<ObjectId, TrackedLayerSurface>,
    pub subsurfaces: HashMap<SurfaceId, TrackedSubsurface>,
    pub focused_layer_surface: Option<ObjectId>,
    next_layer_id: u64,
    next_buffer_id: u64,
    pub pending_shm_uploads: Vec<PendingShmUpload>,
    pub pending_dmabuf_imports: Vec<PendingDmabufImport>,
    pub committed_buffers: HashMap<u64, CommittedBufferRecord>,
    pub surface_latest_buffer: HashMap<SurfaceId, u64>,
    surface_damage_commits: HashMap<SurfaceId, CommitCounter>,
    pub gles_textures: HashMap<u64, ImportedTexture>,
    /// Number of GLES3 composited frame buffer-release batches currently waiting on GPU finish
    /// fences before dropping `RendererBuffer` (signaling `linux-drm-syncobj-v1` release points).
    pub in_flight_gl_releases: Arc<AtomicUsize>,
    /// Lazily populated CPU RGBA8 snapshots (single-pixel buffers and frozen snapshots when
    /// explicitly captured); live `wl_shm` buffers are decoded on demand without commit-time clones.
    pub cpu_buffer_snapshots: HashMap<u64, RgbaFrame>,
    pub queued_ipc_events: Vec<WmEvent>,
    /// Cohesive AI control-plane runtime bridge (zero-sized no-op when `--no-default-features`).
    pub ai: AiRuntimeBridge,
    /// Real-time compositor and AI control-plane telemetry hook (zero-sized no-op when `ai` off).
    pub telemetry: TelemetryBridge,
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
    pub popups: crate::popups::PopupTracker,
    pub toplevel_policy: crate::toplevel_policy::ToplevelPolicy,
}

/// The text `GET_CONFIG` answers with: the config file Poise loaded, verbatim, as sway answers with
/// the main file it read (includes are not expanded). Clients parse it: swaypplet's held-Super sheet
/// builds its rows from the `bindsym` lines, and a TOML dump of the parsed config has none. Only a
/// session without a file (built-in defaults) gets the TOML dump.
fn config_text(config: &PoiseConfig, path: Option<&std::path::Path>) -> String {
    path.and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_else(|| config.to_toml_string())
}

impl PoiseState {
    /// Construct a compositor state initialized with a single output (used by headless, nested,
    /// and offscreen-GLES backends).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        display_handle: DisplayHandle,
        loop_handle: LoopHandle<'static, Self>,
        config: PoiseConfig,
        config_path: Option<PathBuf>,
        wayland_display_name: String,
        ipc_socket_path: PathBuf,
        output_name: &str,
        width: u32,
        height: u32,
        animate_layout: bool,
    ) -> Self {
        let mut state = Self::new_bare_metal(
            display_handle,
            loop_handle,
            config,
            config_path,
            wayland_display_name,
            ipc_socket_path,
            animate_layout,
        );
        // Advertise baseline zwp-linux-dmabuf-v1 formats even in headless/nested sessions so
        // clients and Tier 3 harness tests can bind the global without a DRM device.
        state.init_dmabuf_v3(default_dmabuf_formats());
        state.add_virtual_devices();
        let output_id = state.add_managed_output(
            output_name,
            width,
            height,
            60_000,
            (0, 0),
            "Poise",
            "Virtual",
            (0, 0),
            1.0,
        );
        state.register_virtual_head(output_id, Self::virtual_head_caps());
        // Apply `output` directives from the config (scale, position, ...) on first dispatch.
        state.request_output_reconcile();
        state.pointer_pos = Point::new(width as f32 * 0.5, height as f32 * 0.5);
        let init_ts = state.now_ms();
        state.ai.record_initial_timeline(init_ts, &state.wm);
        state
    }

    /// Construct a bare-metal compositor state with zero virtual outputs (physical outputs are
    /// added dynamically by the DRM/KMS + udev hotplug scanner).
    pub fn new_bare_metal(
        display_handle: DisplayHandle,
        loop_handle: LoopHandle<'static, Self>,
        config: PoiseConfig,
        config_path: Option<PathBuf>,
        wayland_display_name: String,
        ipc_socket_path: PathBuf,
        animate_layout: bool,
    ) -> Self {
        let compositor_state = CompositorState::new::<Self>(&display_handle);
        let xdg_shell_state = XdgShellState::new_with_capabilities::<Self>(
            &display_handle,
            // As sway: clients need not offer maximize, minimize or a window menu.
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
        let xdg_activation_state = XdgActivationState::new::<Self>(&display_handle);
        let idle_notifier_state = IdleNotifierState::new(&display_handle, loop_handle.clone());
        let idle_inhibit_state = IdleInhibitManagerState::new::<Self>(&display_handle);
        let foreign_toplevel_list = ForeignToplevelListState::new_with_filter::<Self>(
            &display_handle,
            crate::desktop_compat::is_unsandboxed,
        );
        let mut seat_state = SeatState::new();
        let data_device_state = DataDeviceState::new::<Self>(&display_handle);
        let primary_selection_state = PrimarySelectionState::new::<Self>(&display_handle);
        let output_manager_state = OutputManagerState::new_with_xdg_output::<Self>(&display_handle);
        let effect_shape_state = EffectShapeGlobalState::new::<Self>(&display_handle);
        let alpha_modifier_state = AlphaModifierGlobalState::new::<Self>(&display_handle);
        let color_management_state = ColorManagementState::new::<Self>(&display_handle);
        let input_protocols = InputProtocolState::new(&display_handle, &config.input);
        let desktop_compat = DesktopCompatState::new(&display_handle, &primary_selection_state);
        let screencopy = ScreencopyState::new(&display_handle);

        let mut seat = seat_state.new_wl_seat(&display_handle, "seat0");
        let xkb = XkbConfig {
            layout: &config.input.xkb_layout,
            variant: config.input.xkb_variant.as_deref().unwrap_or(""),
            options: config.input.xkb_options.clone(),
            ..Default::default()
        };
        if let Err(err) = seat.add_keyboard(
            xkb,
            config.input.repeat_delay.max(50),
            config.input.repeat_rate.max(1),
        ) {
            warn!("custom XKB config failed ({err}); falling back to default US layout");
            let _ = seat.add_keyboard(Default::default(), 200, 35);
        }
        seat.add_pointer();
        let keyboard_leds = crate::keyboard_leds::KeyboardLeds::new(
            seat.get_keyboard().as_ref(),
            config.input.xkb_numlock,
        );

        let mut wm = WmState::new();
        wm.default_layout = config.layout.default_layout;
        wm.focus_wrapping = config.focus_wrapping;
        wm.inner_gap = config.layout.inner_gap;
        wm.outer_gap = config.layout.outer_gap;
        wm.smart_gaps = config.layout.smart_gaps;
        wm.workspace_auto_back_and_forth = config.layout.workspace_auto_back_and_forth;
        wm.floating_min_size = config.layout.floating_minimum_size;
        wm.floating_max_size = config.layout.floating_maximum_size;
        wm.snap.enabled = config.layout.floating_snap;
        wm.border_width = config.appearance.border_width;
        wm.floating_border_width = config.appearance.floating_border_width;
        wm.smart_borders = config.appearance.smart_borders;
        wm.hide_edge_borders = config.appearance.hide_edge_borders;
        wm.hide_lone_tab = config.appearance.hide_lone_tab;
        wm.default_blur_enabled = config.appearance.blur.enabled;
        wm.default_shadows_enabled = config.appearance.shadow.enabled;
        wm.set_window_rules(config.window_rules.clone());
        wm.set_window_assigns(config.window_assigns.clone());
        wm.workspace_outputs = config.workspace_outputs.clone();
        wm.workspace_bindings = config.bound_workspaces();
        wm.seat_name = seat.name().to_string();
        wm.input_devices = Self::build_wm_input_devices(&config);
        for (ns, fx) in &config.layer_effects {
            wm.layer_effects.insert(ns.clone(), fx.clone());
        }

        let mut scene = SceneGraph::new();
        let mut look = make_look(&config, animate_layout);
        let world = poise_shell::World::new();
        let look_scales: BTreeMap<OutputId, f32> =
            world.outputs().map(|(id, o)| (id, o.scale)).collect();
        // Layout takes the height of titles from the look.
        look.output_metrics(&look_scales);
        wm.take_look_metrics(look.metrics_of(None));
        let mut desktop_cache = poise_wm::desktop::DesktopCache::default();
        let presence = Presence::default();
        {
            let no_spotlight = poise_scene::SpotlightConfig::default();
            let spotlight = look.overlays().map_or(&no_spotlight, |o| &o.spotlight);
            let styles = presence.styles(&wm, spotlight, 0);
            let metrics = look.output_metrics(&look_scales).clone();
            let desktop = desktop_cache.desktop(&wm, &metrics, &styles);
            let around = Surroundings {
                frozen: &std::collections::BTreeSet::new(),
                layer_effects: &wm.layer_effects,
            };
            look.draw(desktop, &world, &around, &mut scene, 0);
        }

        let keymap = crate::keys::resolve_keymap(&config);
        let config_raw = config_text(&config, config_path.as_deref());
        let wallpaper = config.wallpaper.wallpaper();

        let ai_socket_path = crate::ai_ipc::default_ai_socket_for_ipc(&ipc_socket_path);

        Self {
            start_time: Instant::now(),
            manual_clock_ms: None,
            running: true,
            display_handle,
            config_path,
            wayland_display_name,
            ipc_socket_path,
            ai_socket_path,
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
            alpha_modifier_state,
            color_management_state,
            input_protocols,
            desktop_compat,
            loop_handle,
            screencopy,
            seat,
            keyboard_leds,
            outputs: HashMap::new(),
            primary_output_id: None,
            session_lock: SessionLockStatus::Unlocked,
            pending_vt_switch: None,
            input_held: false,
            test_session_switch: None,
            pending_output_power: Vec::new(),
            pending_pointer_warps: Vec::new(),
            defer_pointer_warps: false,
            wallpaper,
            config,
            config_raw,
            wm,
            scene,
            look,
            desktop_cache,
            presence,
            world,
            look_scales,
            no_overlays: OverlayState::default(),
            mode_stack: CompositionModeStack::new(),
            keymap,
            pointer_pos: Point::new(0.0, 0.0),
            tab_scroll_accum: 0.0,
            pointer_over: (None, None),
            pointer_rebase: PointerRebase::default(),
            current_modifiers: Modifiers::NONE,
            keys: crate::keys::KeyRouter::default(),
            floating_drag: None,
            look_press: false,
            last_part_press: None,
            cursor_status: CursorImageStatus::default_named(),
            dnd_icon: None,
            cursor_dirty: true,
            frame_callbacks_waiting: false,
            foreign_toplevels_key: None,
            window_toplevels: HashMap::new(),
            pending_toplevels: HashMap::new(),
            window_foreign_handles: HashMap::new(),
            surface_to_window: HashMap::new(),
            surface_to_id: HashMap::new(),
            surface_id_to_wl: HashMap::new(),
            layer_surfaces: HashMap::new(),
            subsurfaces: HashMap::new(),
            focused_layer_surface: None,
            next_layer_id: 1,
            next_buffer_id: 1,
            pending_shm_uploads: Vec::new(),
            pending_dmabuf_imports: Vec::new(),
            committed_buffers: HashMap::new(),
            surface_latest_buffer: HashMap::new(),
            surface_damage_commits: HashMap::new(),
            gles_textures: HashMap::new(),
            in_flight_gl_releases: Arc::new(AtomicUsize::new(0)),
            cpu_buffer_snapshots: HashMap::new(),
            queued_ipc_events: Vec::new(),
            ai: AiRuntimeBridge::new(),
            telemetry: TelemetryBridge::new(),
            pending_screenshot_path: None,
            xwayland: Default::default(),
            host: None,
            restored_selections: Vec::new(),
            primary_offers: HashMap::new(),
            focus_log: Default::default(),
            popups: Default::default(),
            toplevel_policy: Default::default(),
            output_mgmt: crate::outputs::OutputManagement::default(),
        }
        .with_output_management_globals()
    }

    fn with_output_management_globals(mut self) -> Self {
        crate::protocols::output_management::init_globals(&mut self);
        self
    }

    /// Register a virtual (headless / nested / offscreen) head for an already-added output.
    pub fn register_virtual_head(&mut self, output_id: OutputId, caps: crate::outputs::HeadCaps) {
        let Some(out) = self.outputs.get(&output_id) else {
            return;
        };
        let mode = poise_wm::OutputModeInfo {
            width: out.physical_size.0,
            height: out.physical_size.1,
            refresh_mhz: out.refresh_mhz.max(1_000) as u32,
            preferred: true,
        };
        let position = self.wm.outputs.get(&output_id).map_or((0, 0), |o| {
            (o.rect.x.round() as i32, o.rect.y.round() as i32)
        });
        let head = crate::outputs::HeadInfo {
            name: out.name.clone(),
            make: "Poise".to_string(),
            model: "Virtual".to_string(),
            serial: String::new(),
            physical_mm: (0, 0),
            modes: vec![mode],
            current_mode: Some(mode),
            enabled: true,
            position,
            transform: out.transform,
            scale: f64::from(out.scale),
            adaptive_sync: false,
            auto_scale: 1.0,
            output_id: Some(output_id),
            caps,
            order: 0,
        };
        self.output_mgmt.heads.remove(&head.name);
        self.register_head(head);
    }

    /// Caps for virtual heads: any mode and transform, a 256-entry software gamma ramp.
    #[must_use]
    pub fn virtual_head_caps() -> crate::outputs::HeadCaps {
        crate::outputs::HeadCaps {
            custom_modes: true,
            mode_changes: true,
            transforms: crate::outputs::HeadCaps::ALL_TRANSFORMS,
            adaptive_sync: false,
            gamma_size: 256,
        }
    }

    /// Advertise `zwp-linux-dmabuf-v1` v4 with default device/scanout feedback (bare-metal DRM/KMS).
    pub fn init_dmabuf_with_feedback(&mut self, feedback: &DmabufFeedback) {
        if let Some(old) = self.dmabuf_global.take() {
            self.dmabuf_state
                .destroy_global::<Self>(&self.display_handle, old);
        }
        self.dmabuf_formats = FormatSet::default();
        let global = self
            .dmabuf_state
            .create_global_with_default_feedback::<Self>(&self.display_handle, feedback);
        self.dmabuf_global = Some(global);
        info!("initialized zwp-linux-dmabuf-v1 v4 global with scanout feedback");
    }

    /// Advertise `zwp-linux-dmabuf-v1` (v4 with default feedback when a DRM render node is
    /// available, otherwise v3) backed by the active `GlesRenderer`'s EGL import formats.
    pub fn init_dmabuf_from_renderer(&mut self, renderer: &GlesRenderer) {
        let formats = renderer.dmabuf_formats();
        let format_count = formats.iter().count();
        if format_count == 0 {
            warn!("GlesRenderer reported no dmabuf formats; keeping existing dmabuf global");
            return;
        }
        if let Some(old) = self.dmabuf_global.take() {
            self.dmabuf_state
                .destroy_global::<Self>(&self.display_handle, old);
        }
        self.dmabuf_formats = formats.clone();

        let drm_dev = EGLDevice::device_for_display(renderer.egl_context().display())
            .ok()
            .and_then(|dev| {
                dev.render_device_path()
                    .ok()
                    .or_else(|| dev.drm_device_path().ok())
            })
            .and_then(|path| std::fs::metadata(path).ok())
            .map(|meta| meta.rdev() as libc::dev_t)
            .filter(|&dev_t| dev_t != 0);

        if let Some(dev_t) = drm_dev {
            self.screencopy.set_dmabuf_device(dev_t, renderer);
        }
        let global = if let Some(dev_t) = drm_dev {
            match DmabufFeedbackBuilder::new(dev_t, formats.clone()).build() {
                Ok(feedback) => {
                    info!(
                        format_count,
                        "advertising zwp-linux-dmabuf-v1 v4 with default feedback"
                    );
                    self.dmabuf_state
                        .create_global_with_default_feedback::<Self>(
                            &self.display_handle,
                            &feedback,
                        )
                }
                Err(err) => {
                    warn!("dmabuf feedback build failed ({err}); falling back to v3 global");
                    self.dmabuf_state
                        .create_global::<Self>(&self.display_handle, formats)
                }
            }
        } else {
            info!(
                format_count,
                "advertising zwp-linux-dmabuf-v1 v3 (no DRM render node)"
            );
            self.dmabuf_state
                .create_global::<Self>(&self.display_handle, formats)
        };
        self.dmabuf_global = Some(global);
    }

    /// Advertise `zwp-linux-dmabuf-v1` v3 with a static format list (headless / fallback).
    pub fn init_dmabuf_v3(&mut self, formats: Vec<DrmFormat>) {
        if let Some(old) = self.dmabuf_global.take() {
            self.dmabuf_state
                .destroy_global::<Self>(&self.display_handle, old);
        }
        self.dmabuf_formats = formats.iter().copied().collect();
        let global = self
            .dmabuf_state
            .create_global::<Self>(&self.display_handle, formats);
        self.dmabuf_global = Some(global);
    }

    /// Initialize or update `linux-drm-syncobj-v1` explicit sync when the DRM kernel driver
    /// supports `DRM_IOCTL_SYNCOBJ_EVENTFD`.
    pub fn init_drm_syncobj(&mut self, import_device: DrmDeviceFd) -> bool {
        if !supports_syncobj_eventfd(&import_device) {
            warn!("DRM device does not support syncobj_eventfd; linux-drm-syncobj-v1 disabled");
            return false;
        }
        if let Some(syncobj) = &mut self.drm_syncobj_state {
            syncobj.update_device(import_device);
            info!("updated linux-drm-syncobj-v1 import device");
        } else {
            self.drm_syncobj_state = Some(DrmSyncobjState::new::<Self>(
                &self.display_handle,
                import_device,
            ));
            info!("initialized wp-linux-drm-syncobj-manager-v1 explicit sync global");
        }
        true
    }

    /// Hold back a commit until the client's GPU work on its buffer is done
    /// (`linux-drm-syncobj-v1` acquire point). Nothing else waits for it: sampled too early, the
    /// buffer is still empty, and the window stays blank until the client commits again.
    fn wait_for_acquire_point(&mut self, surface: &WlSurface) {
        let acquire_point = with_states(surface, |states| {
            states
                .cached_state
                .get::<DrmSyncobjCachedState>()
                .pending()
                .acquire_point
                .clone()
        });
        let Some(acquire_point) = acquire_point.filter(|p| !Fence::is_signaled(p)) else {
            return;
        };
        let Some(client) = surface.client() else {
            return;
        };
        let (blocker, source) = match acquire_point.generate_blocker() {
            Ok(pair) => pair,
            Err(err) => {
                warn!("cannot wait for a client's acquire point: {err}");
                return;
            }
        };
        let inserted = self.loop_handle.insert_source(source, move |(), _, state| {
            let dh = state.display_handle.clone();
            state
                .client_compositor_state(&client)
                .blocker_cleared(state, &dh);
            Ok(())
        });
        match inserted {
            Ok(_) => {
                debug!(surface = ?surface.id(), "commit waits for the client's GPU work");
                add_blocker(surface, blocker);
            }
            Err(err) => warn!("cannot watch a client's acquire point: {err}"),
        }
    }

    /// Spawn startup `exec` and `exec_always` commands from config with Sway/Wayland session env.
    pub fn run_startup_commands(&self) {
        if !self.is_first_start() {
            return;
        }
        for cmd in self
            .config
            .startup_exec
            .iter()
            .chain(self.config.startup_exec_always.iter())
        {
            self.spawn_command(cmd);
        }
    }

    /// Spawn a shell command with `WAYLAND_DISPLAY`, `SWAYSOCK`, `I3SOCK`, and Sway desktop env,
    /// minus Poise's own library environment ([`crate::child_env`]).
    pub fn spawn_command(&self, cmd_str: &str) {
        info!(command = %cmd_str, "spawning command");
        let mut child = Command::new("sh");
        child
            .arg("-c")
            .arg(cmd_str)
            .env("WAYLAND_DISPLAY", &self.wayland_display_name)
            .env("SWAYSOCK", &self.ipc_socket_path)
            .env("I3SOCK", &self.ipc_socket_path)
            .env("POISE_AI_SOCK", &self.ai_socket_path)
            .env(
                "XDG_CURRENT_DESKTOP",
                crate::session_env::XDG_CURRENT_DESKTOP,
            )
            .env("XDG_SESSION_TYPE", "wayland");
        crate::child_env::sanitize_child_env(&mut child);
        crate::xcursor::apply_child_env(&mut child);
        self.apply_display_env(&mut child);
        if let Err(err) = child.spawn() {
            warn!(command = %cmd_str, "failed to spawn: {err}");
        }
    }

    /// Collect the set of `SurfaceId`s currently visible on `output_id` (windows on that output's
    /// active workspace, layer surfaces, popups, subsurfaces, lock surfaces, active cursor surface,
    /// and unassigned bare test surfaces on the primary output).
    #[must_use]
    pub fn visible_surfaces_on_output(&self, output_id: OutputId) -> HashSet<SurfaceId> {
        let Some(output_rect) = self.output_rect_for(output_id) else {
            return HashSet::new();
        };
        let mut visible = HashSet::new();
        let paint_list = self.scene.collect_paint_order();
        for node in paint_list.iter() {
            let matches_output = node
                .only_output
                .is_none_or(|o| o.approx_eq(output_rect, 1.0));
            if !matches_output || !node.world_bounds.intersects(output_rect) {
                continue;
            }
            let sid = match node.kind {
                SceneNodeKind::SurfaceInstance { surface, .. }
                | SceneNodeKind::CrossfadeSurface { surface, .. }
                | SceneNodeKind::LayerSurface { surface, .. } => Some(surface),
                SceneNodeKind::CloneNode { source, .. } => Some(source),
                _ => None,
            };
            if let Some(sid) = sid {
                self.collect_surface_with_subsurfaces(sid, &mut visible);
            }
        }

        // A surface its client made fully transparent is not painted, but it is still on screen
        // as far as the client can tell: it may be fading in from zero.
        for (sid, bounds, only_output) in self.scene.surfaces_hidden_by_own_alpha() {
            if only_output.is_none_or(|o| o.approx_eq(output_rect, 1.0))
                && bounds.intersects(output_rect)
            {
                self.collect_surface_with_subsurfaces(sid, &mut visible);
            }
        }

        // Active client cursor surface is visible on any output intersecting the cursor.
        if let CursorImageStatus::Surface(cursor_wl) = &self.cursor_status
            && let Some(&csid) = self.surface_to_id.get(&cursor_wl.id())
        {
            let cursor_rect = Rect::new(
                self.pointer_pos.x - 64.0,
                self.pointer_pos.y - 64.0,
                192.0,
                192.0,
            );
            if cursor_rect.intersects(output_rect) {
                visible.insert(csid);
            }
        }

        // Unassigned bare `wl_surface`s (not bound to a window, layer, subsurface, popup, lock,
        // or cursor role — e.g. explicit-sync protocol clients) receive callbacks on primary output.
        if self.primary_output_id == Some(output_id) || self.outputs.len() <= 1 {
            let lock_sids: HashSet<SurfaceId> = self
                .session_lock
                .surfaces()
                .map(|m| m.values().map(|e| e.surface_id).collect())
                .unwrap_or_default();
            let cursor_key = match &self.cursor_status {
                CursorImageStatus::Surface(s) => Some(s.id()),
                _ => None,
            };
            for (obj_id, &sid) in &self.surface_to_id {
                let assigned = self.surface_to_window.contains_key(obj_id)
                    || self.layer_surfaces.contains_key(obj_id)
                    || self.subsurfaces.contains_key(&sid)
                    || self.popups.scene_node_for(obj_id).is_some()
                    || self.ime_popup_scene_node_for(obj_id).is_some()
                    || lock_sids.contains(&sid)
                    || cursor_key.as_ref() == Some(obj_id)
                    || self.is_drawn_dnd_icon(obj_id);
                if !assigned {
                    visible.insert(sid);
                }
            }
        }

        visible
    }

    fn collect_surface_with_subsurfaces(&self, sid: SurfaceId, out: &mut HashSet<SurfaceId>) {
        if !out.insert(sid) {
            return;
        }
        if let Some(src) = self.scene.surfaces.get(sid) {
            for &child in &src.subsurfaces {
                self.collect_surface_with_subsurfaces(child, out);
            }
        }
    }

    /// Fire `wl_surface.frame` callbacks ONLY for surfaces visible on `output_id`, stamped with
    /// `time_ms` (real kernel VBlank millisecond timestamp on DRM/KMS).
    pub fn send_frame_callbacks_for_output(&self, output_id: OutputId, time_ms: u32) {
        let visible = self.visible_surfaces_on_output(output_id);
        for sid in visible {
            let Some(wl_surf) = self.surface_id_to_wl.get(&sid) else {
                continue;
            };
            if !wl_surf.is_alive() {
                continue;
            }
            with_states(wl_surf, |states| {
                let mut attrs = states.cached_state.get::<SurfaceAttributes>();
                for cb in attrs.current().frame_callbacks.drain(..) {
                    cb.done(time_ms);
                }
            });
        }
    }

    /// Whether a surface visible on `output_id` waits for a `wl_surface.frame` callback.
    #[must_use]
    pub fn has_frame_callbacks_waiting(&self, output_id: OutputId) -> bool {
        self.visible_surfaces_on_output(output_id)
            .into_iter()
            .filter_map(|sid| self.surface_id_to_wl.get(&sid))
            .filter(|wl_surf| wl_surf.is_alive())
            .any(|wl_surf| {
                with_states(wl_surf, |states| {
                    let mut attrs = states.cached_state.get::<SurfaceAttributes>();
                    !attrs.current().frame_callbacks.is_empty()
                })
            })
    }

    /// Power state that IPC reports for an output.
    #[must_use]
    pub fn output_power(&self, output_id: OutputId) -> bool {
        self.wm.outputs.get(&output_id).is_none_or(|o| o.power)
    }

    /// The hardware refused a power change, or took it after all: correct what IPC reports.
    pub fn report_output_power(&mut self, output: OutputId, power: bool) {
        if let Some(out) = self.wm.outputs.get_mut(&output)
            && out.power != power
        {
            out.power = power;
            self.queued_ipc_events
                .push(WmEvent::OutputPowerChanged { output, power });
        }
    }

    /// Fire `wl_surface.frame` callbacks across outputs (used by headless/nested/offscreen loops).
    pub fn send_frame_callbacks(&self) {
        let time_ms = self.now_ms() as u32;
        for &output_id in self.outputs.keys() {
            self.send_frame_callbacks_for_output(output_id, time_ms);
        }
    }

    /// Returns `true` if any alive surface currently has a pending `wl_surface.frame` callback or
    /// `wp_presentation_feedback` waiting for a frame completion.
    #[must_use]
    pub fn has_pending_frame_callbacks(&self) -> bool {
        self.surface_id_to_wl.values().any(|wl_surf| {
            if !wl_surf.is_alive() {
                return false;
            }
            with_states(wl_surf, |states| {
                let has_frame = !states
                    .cached_state
                    .get::<SurfaceAttributes>()
                    .current()
                    .frame_callbacks
                    .is_empty();
                let has_pres = !states
                    .cached_state
                    .get::<PresentationFeedbackCachedState>()
                    .current()
                    .callbacks
                    .is_empty();
                has_frame || has_pres
            })
        })
    }

    /// Retain `buffers` (clones of `RendererBuffer`) until the GLES render finish `sync_point`
    /// signals, preventing `linux-drm-syncobj-v1` release points and `wl_buffer.release` from
    /// firing while the GPU is still sampling client DMA-BUFs.
    ///
    /// Returns `true` when an async calloop fence watcher took ownership of `buffers`. When
    /// `false` is returned (fence already reached or export unsupported), the caller is
    /// responsible for waiting on `sync_point` (if not reached) before dropping any buffers.
    pub fn retain_buffers_until_fence(
        &mut self,
        buffers: Vec<RendererBuffer>,
        sync_point: &SyncPoint,
    ) -> bool {
        if buffers.is_empty() || sync_point.is_reached() {
            return false;
        }
        let Some(fence_fd) = sync_point.export() else {
            return false;
        };
        let counter = Arc::clone(&self.in_flight_gl_releases);
        counter.fetch_add(1, Ordering::Relaxed);
        let mut held = Some(buffers);
        let inserted = self.loop_handle.insert_source(
            Generic::new(fence_fd, Interest::READ, CalloopMode::OneShot),
            move |_, _, _state| {
                drop(held.take());
                counter.fetch_sub(1, Ordering::Relaxed);
                Ok(PostAction::Remove)
            },
        );
        if let Err(err) = inserted {
            warn!("failed to register GLES release fence watcher ({err}); waiting synchronously");
            self.in_flight_gl_releases.fetch_sub(1, Ordering::Relaxed);
            let _ = sync_point.wait();
            return false;
        }
        true
    }

    /// Clean up all compositor state, scene nodes, surface entries, pending uploads, and GPU/RAM
    /// resources owned by a destroyed `wl_surface` (subsurfaces, cursors, popups, bare surfaces).
    pub(crate) fn forget_surface(&mut self, key: &ObjectId) {
        self.pending_toplevels.remove(key);
        self.toplevel_policy.forget_surface(key);
        self.forget_dnd_icon_surface(key);

        if let CursorImageStatus::Surface(cursor_wl) = &self.cursor_status
            && cursor_wl.id() == *key
        {
            self.cursor_status = CursorImageStatus::default_named();
            self.cursor_dirty = true;
        }

        if let Some(sid) = self.surface_to_id.remove(key) {
            self.surface_id_to_wl.remove(&sid);
            self.surface_latest_buffer.remove(&sid);
            self.surface_damage_commits.remove(&sid);
            if let Some(sub) = self.subsurfaces.remove(&sid) {
                self.scene.remove_node(sub.scene_node);
            }
            // Detach any child subsurfaces whose parent just disappeared.
            let children: Vec<SurfaceId> = self
                .subsurfaces
                .iter()
                .filter(|(_, s)| s.parent_surface == sid)
                .map(|(&child_sid, _)| child_sid)
                .collect();
            for child_sid in children {
                if let Some(removed) = self.subsurfaces.remove(&child_sid) {
                    self.scene.remove_node(removed.scene_node);
                }
            }
            self.pending_shm_uploads.retain(|u| u.surface_id() != sid);
            self.pending_dmabuf_imports.retain(|u| u.surface_id != sid);
            self.scene.surfaces.remove(sid);
            self.prune_unused_textures();
        }
    }

    /// Prune stale GPU textures and buffers no longer referenced by any live buffer, frozen
    /// snapshot, active resize crossfade snapshot, or closing/hiding ghost animation.
    pub fn prune_unused_textures(&mut self) {
        let mut live_ids = HashSet::new();
        for &sid in self.surface_to_id.values() {
            if let Some(src) = self.scene.surfaces.get(sid) {
                if let Some(b) = src.live_buffer {
                    live_ids.insert(b.id);
                }
                if let Some(b) = src.frozen_snapshot {
                    live_ids.insert(b.id);
                }
                if let Some(snap) = src.resize_snapshot {
                    live_ids.insert(snap.buffer.id);
                }
            }
        }
        for id in self.look.retained_buffer_ids() {
            live_ids.insert(id);
        }
        self.committed_buffers.retain(|id, _| live_ids.contains(id));
        self.gles_textures.retain(|id, _| live_ids.contains(id));
        self.cpu_buffer_snapshots
            .retain(|id, _| live_ids.contains(id));
        self.pending_dmabuf_imports
            .retain(|u| live_ids.contains(&u.buffer_id));
        self.pending_shm_uploads
            .retain(|u| live_ids.contains(&u.buffer_id()));
    }

    /// Resolve the `SurfaceId` backing a managed `WindowId`, even if the window is currently
    /// occluded, minimized, or on an inactive workspace.
    #[must_use]
    pub fn window_surface_id(&self, window: WindowId) -> Option<SurfaceId> {
        self.look.surface_for_window(window).or_else(|| {
            let toplevel = self.window_toplevels.get(&window)?;
            self.surface_to_id.get(&toplevel.wl_surface().id()).copied()
        })
    }

    /// Capture a managed window's latest or frozen RGBA8 framebuffer without switching workspaces,
    /// mutating layout, or stealing user focus.
    ///
    /// Returns `(frame, from_frozen_snapshot)`.
    pub fn capture_window_rgba(&self, window: WindowId) -> Result<(RgbaFrame, bool), String> {
        self.refuse_while_locked("window capture")
            .map_err(|e| e.to_string())?;
        let sid = self
            .window_surface_id(window)
            .ok_or_else(|| format!("window {} has no attached Wayland surface", window.raw()))?;
        let src = self
            .scene
            .surfaces
            .get(sid)
            .ok_or_else(|| format!("surface {} not registered in SurfaceStore", sid.0))?;

        if let Some(live) = src.live_buffer {
            if let Some(frame) = self.cpu_buffer_snapshots.get(&live.id) {
                return Ok((frame.clone(), false));
            }
            // Lazily decode live `wl_shm` buffers on demand so normal SHM commits avoid 33 MB
            // per-frame CPU snapshot clones.
            if let Some(wl_surf) = self.surface_id_to_wl.get(&sid)
                && let Some(frame) = decode_surface_shm_rgba(wl_surf)
            {
                return Ok((frame, false));
            }
        }
        if let Some(frozen) = src.frozen_snapshot {
            if let Some(frame) = self.cpu_buffer_snapshots.get(&frozen.id) {
                return Ok((frame.clone(), true));
            }
            if let Some(wl_surf) = self.surface_id_to_wl.get(&sid)
                && let Some(frame) = decode_surface_shm_rgba(wl_surf)
            {
                return Ok((frame, true));
            }
        }
        Err(format!(
            "window {} has no readable CPU buffer snapshot (unmapped or GPU-only DMA-BUF)",
            window.raw()
        ))
    }

    /// Whether the look waits for a new window to settle (its first buffer or the settle timeout):
    /// the loop wakes for frames meanwhile, though nothing moves.
    #[must_use]
    pub fn look_settling(&self) -> bool {
        self.look.is_settling()
    }

    #[must_use]
    pub fn now_ms(&self) -> u64 {
        self.manual_clock_ms
            .unwrap_or_else(|| self.start_time.elapsed().as_millis() as u64)
    }

    #[must_use]
    pub fn is_session_locked(&self) -> bool {
        self.session_lock.is_locked()
    }

    /// Confirm the pending lock. Backends call [`Self::confirm_session_lock`], which decides when.
    pub(crate) fn confirm_session_lock_presented(&mut self) {
        if let SessionLockStatus::Locking {
            locker,
            owner,
            surfaces,
            ..
        } = &mut self.session_lock
        {
            if let Some(l) = locker.take() {
                l.lock();
                info!("ext-session-lock-v1 confirmed locked after cleared frame presentation");
            }
            self.session_lock = SessionLockStatus::Locked {
                owner: Some(owner.clone()),
                surfaces: std::mem::take(surfaces),
            };
            self.sync_world_lock();
        }
    }

    /// Register a new physical or virtual output with fractional scale and Wayland `wl_output` global.
    #[allow(clippy::too_many_arguments)]
    pub fn add_managed_output(
        &mut self,
        name: &str,
        physical_w: u32,
        physical_h: u32,
        refresh_mhz: i32,
        physical_mm: (i32, i32),
        make: &str,
        model: &str,
        logical_pos: (i32, i32),
        scale: f32,
    ) -> OutputId {
        let scale = scale.clamp(0.25, 8.0);
        let smithay_output = SmithayOutput::new(
            name.to_string(),
            PhysicalProperties {
                size: physical_mm.into(),
                subpixel: Subpixel::Unknown,
                make: make.to_string(),
                model: model.to_string(),
            },
        );
        let mode = OutputMode {
            size: (physical_w.max(1) as i32, physical_h.max(1) as i32).into(),
            refresh: refresh_mhz.max(1_000),
        };
        smithay_output.change_current_state(
            Some(mode),
            None,
            Some(OutputScale::Fractional(f64::from(scale))),
            Some(logical_pos.into()),
        );
        smithay_output.set_preferred(mode);
        let global_id = smithay_output.create_global::<Self>(&self.display_handle);

        let logical_w = (physical_w.max(1) as f32) / scale;
        let logical_h = (physical_h.max(1) as f32) / scale;
        let output_rect = Rect::new(
            logical_pos.0 as f32,
            logical_pos.1 as f32,
            logical_w,
            logical_h,
        );
        let (output_id, events) = self.world_output_added(poise_shell::OutputInfo {
            name: name.to_string(),
            make: make.to_string(),
            model: model.to_string(),
            serial: String::new(),
            rect: output_rect,
            scale,
            refresh_mhz: refresh_mhz.max(1_000),
        });
        if self.primary_output_id.is_none() {
            self.primary_output_id = Some(output_id);
        }

        self.outputs.insert(
            output_id,
            ManagedOutput {
                id: output_id,
                name: name.to_string(),
                smithay_output,
                global_id,
                physical_size: (physical_w.max(1), physical_h.max(1)),
                refresh_mhz: refresh_mhz.max(1_000),
                scale,
                transform: poise_wm::OutputTransform::Normal,
                color_description: ColorDescription::srgb(),
            },
        );
        self.process_wm_events(events);
        self.arrange_layer_surfaces();
        output_id
    }

    /// Update an existing output's mode, position, and fractional scale atomically.
    pub fn update_managed_output(
        &mut self,
        output_id: OutputId,
        physical_w: u32,
        physical_h: u32,
        refresh_mhz: i32,
        logical_pos: (i32, i32),
        scale: f32,
    ) {
        let scale = scale.clamp(0.25, 8.0);
        let mode = OutputMode {
            size: (physical_w.max(1) as i32, physical_h.max(1) as i32).into(),
            refresh: refresh_mhz.max(1_000),
        };
        let transform = self
            .outputs
            .get(&output_id)
            .map_or(poise_wm::OutputTransform::Normal, |o| o.transform);
        if let Some(out) = self.outputs.get_mut(&output_id) {
            out.physical_size = (physical_w.max(1), physical_h.max(1));
            out.refresh_mhz = refresh_mhz.max(1_000);
            out.scale = scale;
            out.smithay_output.change_current_state(
                Some(mode),
                None,
                Some(OutputScale::Fractional(f64::from(scale))),
                Some(logical_pos.into()),
            );
        }
        let (tw, th) = transform.transformed_size(physical_w.max(1), physical_h.max(1));
        let logical_w = (tw as f32) / scale;
        let logical_h = (th as f32) / scale;
        let new_rect = Rect::new(
            logical_pos.0 as f32,
            logical_pos.1 as f32,
            logical_w,
            logical_h,
        );
        let events = self.world_output_changed(output_id, new_rect, scale);
        self.process_wm_events(events);
        self.arrange_layer_surfaces();
        self.reconfigure_lock_surface(output_id, new_rect);
    }

    /// Set an output's `wl_output.transform` (logical size follows on the next
    /// `update_managed_output`).
    pub fn set_output_transform(
        &mut self,
        output_id: OutputId,
        transform: poise_wm::OutputTransform,
    ) {
        if let Some(out) = self.outputs.get_mut(&output_id) {
            if out.transform == transform {
                return;
            }
            out.transform = transform;
            out.smithay_output.change_current_state(
                None,
                Some(crate::outputs::to_smithay_transform(transform)),
                None,
                None,
            );
            let (pw, ph) = out.physical_size;
            let refresh = out.refresh_mhz;
            let scale = out.scale;
            let pos = self.wm.outputs.get(&output_id).map_or((0, 0), |o| {
                (o.rect.x.round() as i32, o.rect.y.round() as i32)
            });
            self.update_managed_output(output_id, pw, ph, refresh, pos, scale);
        }
    }

    /// Remove a hot-unplugged output, migrating its workspaces cleanly and destroying its Wayland global.
    pub fn remove_managed_output(&mut self, output_id: OutputId) {
        if let Some(managed) = self.outputs.remove(&output_id) {
            self.color_management_state.remove_output(&managed.name);
            self.display_handle.remove_global::<Self>(managed.global_id);
            for surface in self.surface_id_to_wl.values().filter(|s| s.is_alive()) {
                managed.smithay_output.leave(surface);
            }
        }
        if let Some(surfaces) = self.session_lock.surfaces_mut()
            && let Some(removed) = surfaces.remove(&output_id)
        {
            self.scene.surfaces.remove(removed.surface_id);
        }
        let events = self.world_output_removed(output_id);
        if self.primary_output_id == Some(output_id) {
            self.primary_output_id = self
                .wm
                .focused_output
                .or_else(|| self.outputs.keys().next().copied());
        }
        for layer in self.layer_surfaces.values_mut() {
            if layer.output_id == Some(output_id) {
                layer.output_id = self.primary_output_id;
            }
        }
        self.process_wm_events(events);
        self.arrange_layer_surfaces();
    }

    #[must_use]
    pub fn output_rect(&self) -> Rect {
        self.wm
            .focused_output
            .or(self.primary_output_id)
            .and_then(|id| self.wm.outputs.get(&id))
            .map_or(Rect::new(0.0, 0.0, 1280.0, 720.0), |o| o.rect)
    }

    #[must_use]
    pub fn output_rect_for(&self, output_id: OutputId) -> Option<Rect> {
        self.wm.outputs.get(&output_id).map(|o| o.rect)
    }

    #[must_use]
    pub fn output_scale(&self, output_id: OutputId) -> f32 {
        self.outputs
            .get(&output_id)
            .map_or(1.0, |o| o.scale.clamp(0.25, 8.0))
    }

    #[must_use]
    pub fn output_color_description_for(&self, output_id: OutputId) -> ColorDescription {
        self.outputs
            .get(&output_id)
            .map_or_else(ColorDescription::srgb, |o| o.color_description.clone())
    }

    /// Update an output's active `ColorDescription` (e.g. SDR <-> HDR10) and notify
    /// `wp-color-management-v1` output & surface-feedback clients.
    pub fn set_output_color_description(
        &mut self,
        output_id: OutputId,
        description: ColorDescription,
    ) {
        let output_name = if let Some(out) = self.outputs.get_mut(&output_id) {
            if out.color_description == description {
                return;
            }
            out.color_description = description;
            out.name.clone()
        } else {
            return;
        };
        let _ = self
            .color_management_state
            .notify_output_color_changed(&output_name);
    }

    #[must_use]
    pub fn focused_output_scale(&self) -> f32 {
        self.wm
            .focused_output
            .or(self.primary_output_id)
            .map_or(1.0, |id| self.output_scale(id))
    }

    pub fn resize_primary_output(&mut self, width: u32, height: u32) {
        if let Some(id) = self.primary_output_id {
            let scale = self.output_scale(id);
            let refresh = self.outputs.get(&id).map_or(60_000, |o| o.refresh_mhz);
            self.update_managed_output(id, width, height, refresh, (0, 0), scale);
            self.sync_head_from_output(id, true);
        }
    }

    /// Mirror a directly changed output (nested window resize, `poise_set_scale`) into its head.
    pub fn sync_head_from_output(&mut self, id: OutputId, replace_modes: bool) {
        let Some(out) = self.outputs.get(&id) else {
            return;
        };
        let mode = poise_wm::OutputModeInfo {
            width: out.physical_size.0,
            height: out.physical_size.1,
            refresh_mhz: out.refresh_mhz.max(1_000) as u32,
            preferred: true,
        };
        let scale = f64::from(out.scale);
        let pos = self.wm.outputs.get(&id).map_or((0, 0), |o| {
            (o.rect.x.round() as i32, o.rect.y.round() as i32)
        });
        if let Some(h) = self
            .output_mgmt
            .heads
            .values_mut()
            .find(|h| h.output_id == Some(id))
        {
            if replace_modes {
                h.modes = vec![mode];
            }
            h.current_mode = Some(mode);
            h.scale = scale;
            h.position = pos;
        }
        self.output_heads_changed();
    }

    /// Resolve the `OutputId` corresponding to a client-provided `WlOutput` resource.
    #[must_use]
    pub fn output_id_for_wl_output(&self, wl_output: &WlOutput) -> Option<OutputId> {
        let target = SmithayOutput::from_resource(wl_output)?;
        self.outputs
            .values()
            .find(|o| o.smithay_output == target)
            .map(|o| o.id)
    }

    /// Build a `CursorDescriptor` for `poise-render`'s KMS hardware cursor plane planner.
    #[must_use]
    pub fn cursor_descriptor(&self, default_cursor_size: (u32, u32)) -> CursorDescriptor {
        self.cursor_descriptor_with_named(default_cursor_size, Point::ZERO)
    }

    /// Build a `CursorDescriptor` using explicit dimensions and hotspot for `CursorImageStatus::Named`.
    #[must_use]
    pub fn cursor_descriptor_with_named(
        &self,
        named_cursor_size: (u32, u32),
        named_hotspot: Point,
    ) -> CursorDescriptor {
        match &self.cursor_status {
            CursorImageStatus::Hidden => CursorDescriptor {
                position: self.pointer_pos,
                hotspot: Point::ZERO,
                surface: None,
                buffer: None,
                size: (0, 0),
                visible: false,
            },
            CursorImageStatus::Named(_) => CursorDescriptor {
                position: self.pointer_pos,
                hotspot: named_hotspot,
                surface: None,
                buffer: None,
                size: named_cursor_size,
                visible: true,
            },
            CursorImageStatus::Surface(wl_surface) => {
                let hotspot = with_states(wl_surface, |states| {
                    states
                        .data_map
                        .get::<CursorImageSurfaceData>()
                        .and_then(|d| d.lock().ok())
                        .map_or(Point::ZERO, |g| {
                            Point::new(g.hotspot.x as f32, g.hotspot.y as f32)
                        })
                });
                let sid = self.surface_to_id.get(&wl_surface.id()).copied();
                let buf = sid
                    .and_then(|id| self.scene.surfaces.get(id))
                    .and_then(|s| s.effective_buffer(false));
                let size = buf.map_or(named_cursor_size, |b| (b.width, b.height));
                CursorDescriptor {
                    position: self.pointer_pos,
                    hotspot,
                    surface: sid,
                    buffer: buf,
                    size,
                    visible: true,
                }
            }
        }
    }

    fn set_surface_preferred_scale(surface: &WlSurface, scale: f64) {
        with_states(surface, |states| {
            fractional_scale::with_fractional_scale(states, |fs| {
                fs.set_preferred_scale(scale);
            });
        });
    }

    /// The output that `surface` belongs to, also while it is hidden or on its way there:
    /// subsurfaces and popups are where their parent is. `None` without a role or an output.
    fn surface_output(&self, surface: &WlSurface) -> Option<OutputId> {
        let mut root = surface.clone();
        // The bound is for clients that make popups each other's parent.
        for _ in 0..64 {
            let key = root.id();
            let Some(parent) = get_parent(&root)
                .or_else(|| self.popups.parent_of(&key))
                .or_else(|| self.ime_popup_parent_of(&key))
            else {
                break;
            };
            root = parent;
        }
        let key = root.id();
        let output = if let Some(&window) = self.surface_to_window.get(&key) {
            self.wm.window_output(window)
        } else if let Some(layer) = self.layer_surfaces.get(&key) {
            layer.output_id.or(self.primary_output_id)
        } else if self.pending_toplevels.contains_key(&key) {
            self.wm.focused_output.or(self.primary_output_id)
        } else if matches!(&self.cursor_status, CursorImageStatus::Surface(c) if *c == root) {
            self.wm.output_at(self.pointer_pos)
        } else {
            self.session_lock
                .surfaces()
                .and_then(|all| all.values().find(|l| *l.lock_surface.wl_surface() == root))
                .map(|l| l.output_id)
        };
        output.filter(|id| self.outputs.contains_key(id))
    }

    /// Tell `surface` which output it is on and its scale, if that is not what it was told last.
    /// Without an output it keeps what it has.
    pub(crate) fn update_surface_output(&self, surface: &WlSurface) {
        let Some(output) = self.surface_output(surface) else {
            return;
        };
        Self::set_surface_preferred_scale(surface, f64::from(self.output_scale(output)));
        // Enter first, so that the surface is never on no output.
        if let Some(out) = self.outputs.get(&output) {
            out.smithay_output.enter(surface);
        }
        for out in self.outputs.values().filter(|o| o.id != output) {
            out.smithay_output.leave(surface);
        }
    }

    fn update_all_surface_scales(&self) {
        for surface in self.surface_id_to_wl.values().filter(|s| s.is_alive()) {
            self.update_surface_output(surface);
        }
    }

    fn reconfigure_lock_surface(&self, output_id: OutputId, rect: Rect) {
        if let Some(lock_surfaces) = self.session_lock.surfaces()
            && let Some(ls) = lock_surfaces.get(&output_id)
        {
            let (_, _, w, h) = rect.to_i32_rounded();
            ls.lock_surface.with_pending_state(|state| {
                state.size = Some((w.max(1) as u32, h.max(1) as u32).into());
            });
            ls.lock_surface.send_configure();
        }
    }

    /// Recompute all `zwlr-layer-shell-v1` geometries, exclusive zones, and `WmState::usable_area`
    /// per output using Plane 1's deterministic `arrange_layers` solver.
    pub fn arrange_layer_surfaces(&mut self) {
        let mut output_ids: Vec<OutputId> = self.outputs.keys().copied().collect();
        output_ids.sort_by_key(|o| o.0);
        if output_ids.is_empty() {
            return;
        }
        let fallback_output = self.primary_output_id.unwrap_or(output_ids[0]);

        let mut wm_events = Vec::new();
        for output_id in output_ids {
            let Some(out_rect) = self.output_rect_for(output_id) else {
                continue;
            };

            let mut entries: Vec<(ObjectId, u64)> = self
                .layer_surfaces
                .iter()
                .filter(|(_, v)| v.output_id.unwrap_or(fallback_output) == output_id)
                .map(|(k, v)| (k.clone(), v.id))
                .collect();
            entries.sort_by_key(|&(_, id)| id);

            let mut specs = Vec::with_capacity(entries.len());
            let mut key_by_id: HashMap<u64, ObjectId> = HashMap::new();
            let mut cfg_by_id: HashMap<u64, LayerSurfaceConfig> = HashMap::new();

            for (key, id) in &entries {
                let Some(tracked) = self.layer_surfaces.get(key) else {
                    continue;
                };
                let cfg = tracked.layer_surface.current_config();

                // Fallback desired size from surface viewport/buffer if client left desired size 0
                // on a non-stretched axis (common with GTK4 layer-shell widgets).
                let mut des_w = cfg.size.0 as f32;
                let mut des_h = cfg.size.1 as f32;
                if let Some(src) = self.scene.surfaces.get(tracked.surface_id) {
                    let fallback_size = src.viewport_dst.or_else(|| {
                        src.live_buffer.map(|b| {
                            let sc = src.buffer_scale.max(1) as f32;
                            (b.width as f32 / sc, b.height as f32 / sc)
                        })
                    });
                    if let Some((bw, bh)) = fallback_size {
                        if des_w <= 0.0 && !cfg.anchor.anchored_horizontally() {
                            des_w = bw;
                        }
                        if des_h <= 0.0 && !cfg.anchor.anchored_vertically() {
                            des_h = bh;
                        }
                    }
                }

                key_by_id.insert(*id, key.clone());
                cfg_by_id.insert(*id, cfg);
                specs.push(LayerSpec {
                    id: *id,
                    layer: cfg.layer,
                    anchor: cfg.anchor,
                    margins: cfg.margins,
                    desired_size: (des_w, des_h),
                    exclusive_zone: cfg.exclusive_zone,
                    keyboard_interactivity: cfg.keyboard_interactivity,
                });
            }

            let arranged = arrange_layers(out_rect, &specs);

            for (order_idx, (id, rect)) in arranged.rects.iter().enumerate() {
                let Some(key) = key_by_id.get(id) else {
                    continue;
                };
                let Some(cfg) = cfg_by_id.get(id).copied() else {
                    continue;
                };
                if let Some(tracked) = self.layer_surfaces.get_mut(key) {
                    tracked.rect = *rect;
                    tracked.layer = cfg.layer;
                    tracked.keyboard_interactivity = cfg.keyboard_interactivity;

                    let mut damage_pair = None;
                    if let Some(node) = self.scene.get_mut(tracked.scene_node) {
                        if !node.local_rect.approx_eq(*rect, 0.25) {
                            damage_pair = Some((node.local_rect, *rect));
                            node.local_rect = *rect;
                        }
                        node.z_index = cfg.layer.base_z_index() + (order_idx as i32);
                    }
                    if let Some((old_r, new_r)) = damage_pair {
                        self.scene.damage.add_rect(old_r);
                        self.scene.damage.add_rect(new_r);
                    }

                    let (_, _, w, h) = rect.to_i32_rounded();
                    tracked
                        .layer_surface
                        .send_configure_if_needed(w.max(1) as u32, h.max(1) as u32);
                }
            }

            wm_events.extend(
                self.wm
                    .set_output_usable_area(output_id, arranged.usable_area),
            );
        }

        if !wm_events.is_empty() {
            self.process_wm_events(wm_events);
        }

        self.refresh_keyboard_focus();
    }

    /// Reconcile `poise-wm` -> `poise-scene`, sync subsurfaces, apply Composition Mode Stack (or
    /// Session Lock) overrides, and tick springs.
    pub fn sync_scene(&mut self, dt_secs: f32) {
        let now = self.now_ms();
        self.wm.set_clock_ms(now);
        let expired = self.wm.configures.expire_timeouts(now);
        for win in expired {
            if let Some(sid) = self.look.surface_for_window(win) {
                self.scene.surfaces.sync_snapshot_to_live(sid);
            }
        }
        let retained_before = self.look.retained_buffer_ids().len();
        self.draw_desktop(now);
        if self.look.retained_buffer_ids().len() < retained_before {
            self.prune_unused_textures();
        }
        self.sync_layer_visibility();
        self.sync_subsurface_rects();
        // Titles, app ids, focus, fullscreen and outputs are all in the desktop; mapped is a
        // surface fact. Unchanged, the list for foreign-toplevel clients is unchanged too.
        let foreign_key = (
            self.desktop_cache.builds(),
            self.look.surface_facts(&self.scene),
            self.window_toplevels.len(),
        );
        if self.foreign_toplevels_key != Some(foreign_key) {
            self.foreign_toplevels_key = Some(foreign_key);
            self.sync_wlr_foreign_toplevels();
        }
        self.sync_popup_rects();
        self.sync_ime_popup_rects();

        if self.is_session_locked() {
            let overrides = self.session_lock_overrides();
            self.scene.set_overrides(overrides);
        } else {
            let overrides = self.mode_stack.scene_overrides(
                &self.wm,
                &|w| self.look.surface_for_window(w),
                self.output_rect(),
            );
            self.scene.set_overrides(overrides);
        }

        if dt_secs > 0.0 {
            let _ = self.scene.tick(dt_secs);
            self.sync_subsurface_rects();
            self.sync_popup_rects();
            self.sync_ime_popup_rects();
        }
        let _ = self.scene.commit_damage_diff();
        self.refresh_idle_inhibit();
    }

    /// Make the desktop anew where something changed, with the styles of this moment, and let
    /// the look draw it. Styles change every frame while an agent status breathes or a pulse
    /// fades, and only then.
    fn draw_desktop(&mut self, now: u64) {
        self.presence.prune(&self.wm, now);
        let styles = self
            .presence
            .styles(&self.wm, &self.look_overlays().spotlight, now);
        self.sync_world_seat();
        self.refresh_look_scales();
        let frozen: std::collections::BTreeSet<WindowId> = self
            .wm
            .window_to_node
            .keys()
            .copied()
            .filter(|&w| self.wm.configures.should_hold_snapshot(w, now))
            .collect();
        let metrics = self.look.output_metrics(&self.look_scales);
        let (desktop, builds) = self
            .desktop_cache
            .desktop_with_builds(&self.wm, metrics, &styles);
        let around = Surroundings {
            frozen: &frozen,
            layer_effects: &self.wm.layer_effects,
        };
        // The look runs only when the desktop (its build count), the world, the surroundings, its
        // own state or a window's buffer presence changed, or something moves (step 7a).
        if self
            .look
            .draw_if_changed(builds, desktop, &self.world, &around, &mut self.scene, now)
        {
            self.telemetry.record_scene_sync();
        }
    }

    /// The scales of the outputs in `World`, for the look's metrics, kept while they stay the
    /// same.
    fn refresh_look_scales(&mut self) {
        let scales = || self.world.outputs().map(|(id, o)| (id, o.scale));
        if !self.look_scales.iter().map(|(&k, &v)| (k, v)).eq(scales()) {
            self.look_scales = scales().collect();
        }
    }

    /// The FX look, when it is the one chosen: for its own settings and diagnostics.
    pub fn fx(&self) -> Option<&SceneReconciler> {
        self.look.as_any().downcast_ref()
    }

    pub fn fx_mut(&mut self) -> Option<&mut SceneReconciler> {
        self.look.as_any_mut().downcast_mut()
    }

    /// Spotlight, callouts and the walkthrough. A look that draws none keeps them nowhere: the
    /// state still answers the AI tools, and nothing is drawn.
    pub fn look_overlays(&self) -> &OverlayState {
        self.look.overlays().unwrap_or(&self.no_overlays)
    }

    pub fn look_overlays_mut(&mut self) -> &mut OverlayState {
        if self.look.overlays().is_some() {
            self.look.overlays_mut().expect("the look has overlays")
        } else {
            &mut self.no_overlays
        }
    }

    pub fn fx_overlay_node_count(&self) -> usize {
        self.fx()
            .map_or(0, SceneReconciler::projected_overlay_node_count)
    }

    /// The size to tell `window` when its frame is `rect`: what the look's frame for it leaves.
    /// The same rule as the content that is drawn (`LookMetrics::content_rect`).
    fn configure_size(&mut self, window: WindowId, rect: Rect) -> (i32, i32) {
        self.configure_sizes([(window, rect)])[0].1
    }

    /// [`Self::configure_size`] of several windows, from one look at the desktop.
    fn configure_sizes(
        &mut self,
        frames: impl IntoIterator<Item = (WindowId, Rect)>,
    ) -> Vec<(WindowId, (i32, i32))> {
        let now = self.now_ms();
        self.refresh_look_scales();
        let styles = self
            .presence
            .styles(&self.wm, &self.look_overlays().spotlight, now);
        let metrics = self.look.output_metrics(&self.look_scales);
        let desktop = self.desktop_cache.desktop(&self.wm, metrics, &styles);
        frames
            .into_iter()
            .map(|(window, rect)| {
                let content = desktop.placement(window).map_or(rect, |p| {
                    self.look.metrics_of(p.plan.output).content_rect(
                        p.frame.kind,
                        &p.frame.style,
                        rect,
                    )
                });
                let (_, _, w, h) = content.to_i32_rounded();
                (window, (w.max(1), h.max(1)))
            })
            .collect()
    }

    /// Whether something fullscreen takes the place of `layer`, as a bar. It is hidden instead of
    /// covered, because it would show through translucent windows and the gaps of a fullscreen
    /// group. What asks for the keyboard (a launcher) stays, and so does everything while a
    /// workspace switcher shows the workspace smaller.
    fn is_layer_under_fullscreen(&self, layer: &TrackedLayerSurface) -> bool {
        if !matches!(layer.layer, LayerPlane::Bottom | LayerPlane::Top)
            || (layer.layer == LayerPlane::Top
                && layer.keyboard_interactivity == LayerKeyboardInteractivity::Exclusive)
        {
            return false;
        }
        let Some(output) = layer.output_id.or(self.primary_output_id) else {
            return false;
        };
        self.wm.is_output_covered(output)
            && self.wm.outputs.get(&output).is_some_and(|o| {
                // A look that never moves its spaces always has them at rest.
                self.fx()
                    .is_none_or(|fx| fx.space_at_rest(o.active_workspace.into(), &self.scene))
            })
    }

    fn sync_layer_visibility(&mut self) {
        let wanted: Vec<(SceneNodeId, bool)> = self
            .layer_surfaces
            .values()
            .map(|l| (l.scene_node, !self.is_layer_under_fullscreen(l)))
            .collect();
        for (id, visible) in wanted {
            if self.scene.get(id).is_some_and(|n| n.visible != visible)
                && let Some(node) = self.scene.get_mut(id)
            {
                node.visible = visible;
            }
        }
    }

    fn sync_subsurface_rects(&mut self) {
        struct SubsurfaceUpdate {
            node_id: SceneNodeId,
            rect: Rect,
            z_index: i32,
            visible: bool,
        }

        let updates: Vec<SubsurfaceUpdate> = self
            .subsurfaces
            .values()
            .filter_map(|sub| {
                let parent_node = self.scene.get(sub.scene_node)?.parent?;
                let p = self.scene.get(parent_node)?;
                let content_offset = match p.kind {
                    SceneNodeKind::SurfaceInstance { surface, .. }
                    | SceneNodeKind::CrossfadeSurface { surface, .. } => self
                        .scene
                        .surfaces
                        .get(surface)
                        .map_or(Point::ZERO, poise_scene::SurfaceSource::content_offset),
                    _ => Point::ZERO,
                };
                // Subsurfaces are children of their parent surface inside its unified WindowGroup,
                // so they stay in unscaled layout space and inherit `Mat4` transform, opacity,
                // visibility, and `only_output` automatically.
                let origin = Point::new(
                    p.local_rect.x - content_offset.x,
                    p.local_rect.y - content_offset.y,
                );
                let src = self.scene.surfaces.get(sub.surface_id);
                let (w, h) = src
                    .and_then(|s| {
                        s.viewport_dst.or_else(|| {
                            s.live_buffer.map(|b| {
                                let sc = s.buffer_scale.max(1) as f32;
                                (b.width as f32 / sc, b.height as f32 / sc)
                            })
                        })
                    })
                    .unwrap_or((0.0, 0.0));
                let rect = Rect::new(origin.x + sub.offset.x, origin.y + sub.offset.y, w, h);
                let vis = p.visible && w > 0.0 && h > 0.0;
                Some(SubsurfaceUpdate {
                    node_id: sub.scene_node,
                    rect,
                    z_index: p.z_index + sub.z_order,
                    visible: vis,
                })
            })
            .collect();

        for u in updates {
            let unchanged = self.scene.get(u.node_id).is_some_and(|node| {
                node.local_rect.approx_eq(u.rect, 1e-4)
                    && node.z_index == u.z_index
                    && node.visible == u.visible
                    && (node.opacity - 1.0).abs() <= 1e-5
                    && node.only_output.is_none()
            });
            if !unchanged && let Some(node) = self.scene.get_mut(u.node_id) {
                node.local_rect = u.rect;
                node.z_index = u.z_index;
                node.visible = u.visible;
                node.opacity = 1.0;
                node.only_output = None;
            }
        }
    }

    /// Process events emitted by `WmState` (send Wayland configures, focus updates, spawns, close).
    pub fn process_wm_events(&mut self, events: Vec<WmEvent>) {
        // Ahead of the configures, so that a window draws once for its new output.
        self.update_all_surface_scales();
        let now_ms = self.now_ms();
        for ev in &events {
            self.ai.translate_wm_event(ev, &self.wm, now_ms);
            match ev {
                WmEvent::ConfigureRequested { window, rect, .. } => {
                    if let Some(sid) = self.look.surface_for_window(*window) {
                        self.scene.surfaces.freeze_current_frame(sid);
                    }
                    self.send_toplevel_configure(*window, *rect);
                }
                WmEvent::FocusChanged { .. } => {
                    if !self.is_session_locked() {
                        self.refresh_keyboard_focus();
                    }
                }
                WmEvent::WindowCloseRequested { window } => {
                    if let Some(toplevel) = self.window_toplevels.get(window) {
                        toplevel.send_close();
                        self.ping_window(*window, crate::xdg_ping::PingReason::Close);
                    } else {
                        let closed = self.wm.close_window(*window);
                        for c_ev in &closed {
                            self.ai.translate_wm_event(c_ev, &self.wm, now_ms);
                        }
                        self.queued_ipc_events.extend(closed);
                    }
                }
                WmEvent::SpawnRequested(cmd_str) => {
                    self.spawn_command(cmd_str);
                }
                WmEvent::OverviewToggled => {
                    self.mode_stack.toggle_overview();
                }
                WmEvent::AgentHudToggled => {
                    self.mode_stack.toggle_agent_hud();
                }
                WmEvent::TimelineScrubToggled => {
                    self.toggle_timeline_scrub_action();
                }
                WmEvent::CommandPaletteToggled => {
                    self.toggle_command_palette_action();
                }
                WmEvent::AgentPeekRequested { workspace } => {
                    self.mode_stack
                        .set_agent_peek(Some(workspace.clone()), AgentPeekStyle::Pip);
                }
                WmEvent::WindowClosed { window, .. } => {
                    self.ai.on_window_closed(*window);
                }
                WmEvent::WorkspaceDestroyed { name, .. } => {
                    if self.mode_stack.peek_workspace() == Some(name.as_str()) {
                        self.mode_stack.clear_agent_peek();
                    }
                }
                WmEvent::ReloadRequested => {
                    self.reload_config();
                }
                WmEvent::ExitRequested => {
                    info!("exit command received");
                    self.running = false;
                }
                WmEvent::OutputPowerChanged { output, power } => {
                    self.pending_output_power.push((*output, *power));
                }
                WmEvent::CursorWarpRequested(warp) => {
                    let target = match *warp {
                        poise_wm::CursorWarp::Relative { dx, dy } => {
                            let base = self.pending_pointer_warps.last().copied();
                            let base = base.unwrap_or(self.pointer_pos);
                            Point::new(base.x + dx, base.y + dy)
                        }
                        poise_wm::CursorWarp::Absolute { x, y } => Point::new(x, y),
                    };
                    if self.defer_pointer_warps {
                        self.pending_pointer_warps.push(target);
                    } else {
                        let now = self.now_ms() as u32;
                        self.forward_pointer_motion_unconstrained(target, now);
                        self.cursor_dirty = true;
                    }
                }
                WmEvent::BackgroundChanged { path, mode, .. } => {
                    self.set_wallpaper(Wallpaper::from_background(path, mode));
                }
                WmEvent::OutputConfigRequested { target, directives } => {
                    self.request_output_directives(target, directives);
                }
                WmEvent::LayerEffectsUpdated { namespace } => {
                    debug!(%namespace, "layer_effects updated");
                }
                WmEvent::WorkspaceTransformUpdated { workspace } => {
                    debug!(workspace = workspace.raw(), "workspace_transform updated");
                }
                _ => {}
            }
        }
        self.sync_toplevel_fullscreen();
        let timeline_now = self.now_ms();
        self.ai
            .record_timeline_from_events(&events, &self.wm, timeline_now);
        self.queued_ipc_events.extend(events);
        self.sync_scene(0.0);
    }

    fn set_wallpaper(&mut self, wallpaper: Option<Wallpaper>) {
        if self.wallpaper != wallpaper {
            self.wallpaper = wallpaper;
            // Nothing in the scene moved, so an idle output would keep the old one.
            self.scene.damage.mark_full();
        }
    }

    fn build_wm_input_devices(config: &PoiseConfig) -> Vec<poise_wm::InputDeviceInfo> {
        let ptr_accel_name = match config.input.pointer.accel_profile {
            poise_config::AccelProfile::Adaptive => "adaptive",
            poise_config::AccelProfile::Flat => "flat",
        };
        let tp_accel_name = match config.input.touchpad.accel_profile {
            poise_config::AccelProfile::Adaptive => "adaptive",
            poise_config::AccelProfile::Flat => "flat",
        };
        vec![
            poise_wm::InputDeviceInfo {
                identifier: "1:1:poise-keyboard".to_string(),
                name: "Poise Keyboard".to_string(),
                input_type: "keyboard".to_string(),
                vendor: 1,
                product: 1,
                repeat_delay: Some(config.input.repeat_delay),
                repeat_rate: Some(config.input.repeat_rate),
                natural_scroll: None,
                accel_profile: None,
                pointer_accel: None,
                tap: None,
                dwt: None,
                middle_emulation: None,
                click_method: None,
                scroll_factor: None,
            },
            poise_wm::InputDeviceInfo {
                identifier: "2:1:poise-pointer".to_string(),
                name: "Poise Pointer".to_string(),
                input_type: "pointer".to_string(),
                vendor: 2,
                product: 1,
                repeat_delay: None,
                repeat_rate: None,
                natural_scroll: Some(config.input.pointer.natural_scroll),
                accel_profile: Some(ptr_accel_name.to_string()),
                pointer_accel: Some(config.input.pointer.pointer_accel),
                tap: None,
                dwt: None,
                middle_emulation: None,
                click_method: None,
                scroll_factor: None,
            },
            poise_wm::InputDeviceInfo {
                identifier: "2:2:poise-touchpad".to_string(),
                name: "Poise Touchpad".to_string(),
                input_type: "touchpad".to_string(),
                vendor: 2,
                product: 2,
                repeat_delay: None,
                repeat_rate: None,
                natural_scroll: Some(config.input.touchpad.natural_scroll),
                accel_profile: Some(tp_accel_name.to_string()),
                pointer_accel: Some(config.input.touchpad.pointer_accel),
                tap: Some(config.input.touchpad.tap),
                dwt: Some(config.input.touchpad.dwt),
                middle_emulation: Some(config.input.touchpad.middle_emulation),
                click_method: Some(config.input.touchpad.click_method.clone()),
                scroll_factor: Some(config.input.touchpad.scroll_factor),
            },
        ]
    }

    /// Live-reload config from `self.config_path`, applying only changed sections via `ConfigDiff`.
    pub fn reload_config(&mut self) {
        // What the look reads of the config is compared, but a reload is rare: draw anew.
        self.look.invalidate();
        let Some(path) = self.config_path.clone() else {
            self.reload_outputs();
            return;
        };
        match PoiseConfig::load_file(&path) {
            Ok(next) => {
                info!(path = %path.display(), "reloaded config");
                for w in &next.parse_warnings {
                    warn!("config warning: {w}");
                }
                let diff = self.config.diff(&next);

                if diff.layout_changed {
                    self.wm.default_layout = next.layout.default_layout;
                    self.wm.inner_gap = next.layout.inner_gap;
                    self.wm.outer_gap = next.layout.outer_gap;
                    self.wm.smart_gaps = next.layout.smart_gaps;
                    self.wm.workspace_auto_back_and_forth =
                        next.layout.workspace_auto_back_and_forth;
                    self.wm.floating_min_size = next.layout.floating_minimum_size;
                    self.wm.floating_max_size = next.layout.floating_maximum_size;
                    self.wm.snap.enabled = next.layout.floating_snap;
                }
                if diff.behavior_changed {
                    self.wm.focus_wrapping = next.focus_wrapping;
                }
                if diff.appearance_changed {
                    crate::update_font_description(next.appearance.font.clone());
                    self.wm.border_width = next.appearance.border_width;
                    self.wm.floating_border_width = next.appearance.floating_border_width;
                    self.wm.smart_borders = next.appearance.smart_borders;
                    self.wm.hide_edge_borders = next.appearance.hide_edge_borders;
                    self.wm.hide_lone_tab = next.appearance.hide_lone_tab;
                    self.wm.default_blur_enabled = next.appearance.blur.enabled;
                    self.wm.default_shadows_enabled = next.appearance.shadow.enabled;
                    // The look is chosen at start; only the FX look takes its settings live.
                    if next.appearance.look != self.config.appearance.look {
                        warn!("appearance.look changes at the next start");
                    }
                    if let Some(fx) = self.fx_mut() {
                        fx.config.border_width = next.appearance.border_width;
                        fx.config.tab_bar_height = next.appearance.tab_bar_height;
                        fx.config.titles = next.appearance.titles;
                        fx.config.font.clone_from(&next.appearance.font);
                        fx.config.corner_radius = next.appearance.corner_radius;
                        fx.config.corner_exponent = next.appearance.corner_exponent;
                        fx.config.focused_border = next.appearance.focused_border;
                        fx.config.unfocused_border = next.appearance.unfocused_border;
                        fx.config.blur = next.appearance.blur;
                        fx.config.shadow = next.appearance.shadow;
                        fx.config.spring = next.appearance.spring_config();
                        fx.config.animate_layout = next.appearance.animate_layout;
                        fx.config.animation_duration_ms = next.appearance.animation_duration_ms;
                        fx.config.open_scale = next.appearance.open_scale;
                        let metrics = fx.config.metrics();
                        self.wm.take_look_metrics(&metrics);
                    }
                    self.scene.damage.mark_full();
                }
                if diff.window_rules_changed {
                    // Preserves `applied_window_rules` for unchanged rules so `for_window`
                    // (e.g. `floating toggle`) never re-fires on reload.
                    self.wm.set_window_rules(next.window_rules.clone());
                    self.wm.set_window_assigns(next.window_assigns.clone());
                }
                if diff.workspace_outputs_changed {
                    self.wm.workspace_outputs = next.workspace_outputs.clone();
                }
                if diff.keymap_changed {
                    self.wm.workspace_bindings = next.bound_workspaces();
                    self.keymap = crate::keys::resolve_keymap(&next);
                }
                if diff.layer_effects_changed {
                    // Replace the entire map so deleted `layer_effects` namespaces are removed.
                    // World-space diffing in `sync_scene` damages only affected glass nodes.
                    self.wm.layer_effects = next.layer_effects.clone();
                }
                if diff.wallpaper_changed || diff.outputs_changed {
                    let wp = self
                        .wm
                        .focused_output
                        .or(self.primary_output_id)
                        .and_then(|oid| self.wm.outputs.get(&oid))
                        .and_then(|o| {
                            let id = format!("{} {} {}", o.make, o.model, o.serial);
                            next.wallpaper_for_output(&o.name, id.trim())
                        })
                        .or_else(|| next.wallpaper.wallpaper());
                    self.set_wallpaper(wp);
                }

                self.config_raw = config_text(&next, Some(path.as_path()));
                let exec_always = next.startup_exec_always.clone();
                self.config = next;

                if diff.input_changed {
                    // Programs started from now on get the new pointer theme.
                    crate::xcursor::configure_theme(
                        self.config
                            .input
                            .xcursor_theme
                            .as_ref()
                            .map(|t| (t.name.clone(), t.size)),
                    );
                    self.wm.input_devices = Self::build_wm_input_devices(&self.config);
                    self.apply_input_config();
                }
                if diff.layout_changed || diff.appearance_changed {
                    let events = self.wm.set_gaps(self.wm.inner_gap, self.wm.outer_gap);
                    self.process_wm_events(events);
                }
                if diff.outputs_changed || diff.workspace_outputs_changed {
                    self.reload_outputs();
                }
                for cmd in &exec_always {
                    self.spawn_command(cmd);
                }
            }
            Err(err) => warn!(path = %path.display(), "config reload failed: {err}"),
        }
    }

    pub(crate) fn send_toplevel_configure(&mut self, window: WindowId, rect: Rect) {
        if !self.window_toplevels.contains_key(&window) {
            return;
        }
        let (w, h) = self.configure_size(window, rect);
        let Some(toplevel) = self.window_toplevels.get(&window) else {
            return;
        };
        let is_focused = self.wm.focused_window() == Some(window);
        let is_fullscreen = self.wm.is_window_fullscreen(window);
        let is_floating = self
            .wm
            .window_to_node
            .get(&window)
            .is_some_and(|&nid| self.wm.is_floating(nid));
        let is_tiled = !is_fullscreen && !is_floating;
        toplevel.with_pending_state(|state| {
            state.size = Some(SmithaySize::from((w, h)));
            for edge in [
                xdg_toplevel::State::TiledLeft,
                xdg_toplevel::State::TiledRight,
                xdg_toplevel::State::TiledTop,
                xdg_toplevel::State::TiledBottom,
            ] {
                if is_tiled {
                    state.states.set(edge);
                } else {
                    state.states.unset(edge);
                }
            }
            if is_focused {
                state.states.set(xdg_toplevel::State::Activated);
            } else {
                state.states.unset(xdg_toplevel::State::Activated);
            }
            if is_fullscreen {
                state.states.set(xdg_toplevel::State::Fullscreen);
            } else {
                state.states.unset(xdg_toplevel::State::Fullscreen);
            }
        });
        toplevel.send_configure();
    }

    /// Tell every window whose fullscreen state, tiled state, or content size (e.g. border width)
    /// changed without a container-rect configure. Looks at the tree, so it does not matter what
    /// made the change: a key, IPC, config reload, undo, or another window becoming fullscreen.
    fn sync_toplevel_fullscreen(&mut self) {
        let frames: Vec<(WindowId, Rect)> = self
            .window_toplevels
            .iter()
            .filter(|(_, t)| t.is_initial_configure_sent())
            .filter_map(|(&w, _)| Some((w, self.wm.window_rect(w)?)))
            .collect();
        let sizes: HashMap<WindowId, (i32, i32)> = if frames.is_empty() {
            HashMap::new()
        } else {
            self.configure_sizes(frames).into_iter().collect()
        };
        for (&window, toplevel) in &self.window_toplevels {
            // The first configure has the state and content size in it.
            if !toplevel.is_initial_configure_sent() {
                continue;
            }
            let is_fullscreen = self.wm.is_window_fullscreen(window);
            let is_floating = self
                .wm
                .window_to_node
                .get(&window)
                .is_some_and(|&nid| self.wm.is_floating(nid));
            let is_tiled = !is_fullscreen && !is_floating;
            let content_size = sizes.get(&window).map(|&size| SmithaySize::from(size));
            let changed = toplevel.with_pending_state(|state| {
                let mut changed = if is_fullscreen {
                    state.states.set(xdg_toplevel::State::Fullscreen)
                } else {
                    state.states.unset(xdg_toplevel::State::Fullscreen)
                };
                for edge in [
                    xdg_toplevel::State::TiledLeft,
                    xdg_toplevel::State::TiledRight,
                    xdg_toplevel::State::TiledTop,
                    xdg_toplevel::State::TiledBottom,
                ] {
                    changed |= if is_tiled {
                        state.states.set(edge)
                    } else {
                        state.states.unset(edge)
                    };
                }
                if let Some(sz) = content_size
                    && state.size != Some(sz)
                {
                    state.size = Some(sz);
                    changed = true;
                }
                changed
            });
            if changed {
                toplevel.send_configure();
            }
        }
    }

    /// Resolve keyboard focus priority:
    /// 1. Session lock surface (handled separately while locked)
    /// 2. Topmost mapped `Overlay` or `Top` layer surface with `KeyboardInteractivity::Exclusive`
    /// 3. Explicitly clicked `OnDemand` layer surface (`focused_layer_surface`)
    /// 4. Focused `poise-wm` window
    pub fn refresh_keyboard_focus(&mut self) {
        if self.is_session_locked() {
            return;
        }

        let exclusive_layer = self
            .layer_surfaces
            .values()
            .filter(|l| {
                l.mapped
                    && matches!(l.layer, LayerPlane::Overlay | LayerPlane::Top)
                    && l.keyboard_interactivity == LayerKeyboardInteractivity::Exclusive
            })
            .max_by_key(|l| (l.layer.base_z_index(), l.id))
            .map(|l| l.layer_surface.wl_surface().clone());

        let on_demand_layer = self
            .focused_layer_surface
            .as_ref()
            .and_then(|k| self.layer_surfaces.get(k))
            .filter(|l| {
                l.mapped
                    && !self.is_layer_under_fullscreen(l)
                    && matches!(
                        l.keyboard_interactivity,
                        LayerKeyboardInteractivity::OnDemand
                            | LayerKeyboardInteractivity::Exclusive
                    )
            })
            .map(|l| l.layer_surface.wl_surface().clone());

        if on_demand_layer.is_none() {
            self.focused_layer_surface = None;
        }

        let layer_target = exclusive_layer.or(on_demand_layer);
        let focused_window = if layer_target.is_some() {
            None
        } else {
            self.wm.focused_window()
        };

        for (&win, toplevel) in &self.window_toplevels {
            let active = focused_window == Some(win);
            toplevel.with_pending_state(|state| {
                if active {
                    state.states.set(xdg_toplevel::State::Activated);
                } else {
                    state.states.unset(xdg_toplevel::State::Activated);
                }
            });
            if toplevel.is_initial_configure_sent() {
                toplevel.send_pending_configure();
            }
        }

        let target_surface = layer_target.or_else(|| {
            focused_window
                .and_then(|w| self.window_toplevels.get(&w))
                .map(|t| t.wl_surface().clone())
        });

        let serial = SERIAL_COUNTER.next_serial();
        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.set_focus(self, target_surface.clone(), serial);
        }
        let client = target_surface
            .as_ref()
            .and_then(|s| self.display_handle.get_client(s.id()).ok());
        set_data_device_focus(&self.display_handle, &self.seat, client.clone());
        set_primary_focus(&self.display_handle, &self.seat, client);
    }

    /// Drop a dead lock surface (Smithay has no callback for it). The session stays locked: a lock
    /// client that dies must never reveal the desktop, so its output turns black instead.
    fn forget_lock_surface(&mut self, surface: &WlSurface) {
        let Some(surfaces) = self.session_lock.surfaces_mut() else {
            return;
        };
        let before = surfaces.len();
        surfaces.retain(|_, s| s.lock_surface.wl_surface() != surface);
        if surfaces.len() == before {
            return;
        }
        let next_focus = surfaces
            .values()
            .map(|s| s.lock_surface.wl_surface())
            .find(|s| s.is_alive())
            .cloned();
        self.forget_surface(&surface.id());
        let focus_lost = self
            .seat
            .get_keyboard()
            .and_then(|k| k.current_focus())
            .is_none_or(|f| f == *surface);
        if focus_lost {
            self.set_lock_keyboard_focus(next_focus);
        }
        self.scene.damage.mark_full();
        self.sync_scene(0.0);
    }

    fn drop_lock_surfaces(&mut self) {
        if let Some(surfaces) = self.session_lock.surfaces_mut() {
            for (_, entry) in surfaces.drain() {
                self.surface_to_id
                    .remove(&entry.lock_surface.wl_surface().id());
                self.surface_id_to_wl.remove(&entry.surface_id);
                self.scene.surfaces.remove(entry.surface_id);
            }
        }
    }

    fn set_lock_keyboard_focus(&mut self, surface: Option<WlSurface>) {
        let serial = SERIAL_COUNTER.next_serial();
        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.set_focus(self, surface, serial);
        }
        set_data_device_focus(&self.display_handle, &self.seat, None);
        set_primary_focus(&self.display_handle, &self.seat, None);
    }

    /// Trigger a visual provenance pulse on `window` in `SceneReconciler`.
    pub fn trigger_provenance_pulse(&mut self, window: WindowId, kind: ProvenanceKind) {
        let now = self.now_ms();
        self.presence.trigger(window, kind, now);
    }

    /// Trigger visual provenance pulses on all windows affected by an AI arrangement transaction.
    pub fn trigger_arrange_provenance(&mut self, diff: &LayoutDiff, commands: &[WmCommand]) {
        let now = self.now_ms();
        let mut windows = HashSet::new();
        for wc in &diff.window_changes {
            windows.insert(wc.window);
        }
        if diff.focus_after != diff.focus_before
            && let Some(fw) = diff.focus_after
        {
            windows.insert(fw);
        }
        for cmd in commands {
            match cmd {
                WmCommand::AnnotateWindow { window, .. }
                | WmCommand::FocusWindow(window)
                | WmCommand::AssignWindowToWorkspace { window, .. } => {
                    windows.insert(*window);
                }
                WmCommand::ApplyLayoutTree {
                    root: Some(tree), ..
                } => {
                    for win in tree.window_ids() {
                        windows.insert(win);
                    }
                }
                _ => {}
            }
        }
        for win in windows {
            self.presence.trigger(win, ProvenanceKind::Arrange, now);
        }
    }

    /// Enter non-destructive Ghost Layout Preview Mode without mutating `poise-wm`.
    pub fn enter_layout_preview(
        &mut self,
        label: String,
        commands: Vec<WmCommand>,
        diff: LayoutDiff,
    ) {
        self.mode_stack
            .enter_layout_preview(LayoutPreviewMode::new(label.clone(), commands, diff));
        self.sync_scene(0.0);
        self.push_ai_event(
            EventTopic::Mode,
            "mode.changed",
            json!({
                "action": "enter_preview",
                "composition_mode": self.mode_stack.active_mode_name(),
                "preview_active": true,
                "preview_label": label,
            }),
        );
    }

    /// Enter non-destructive Ghost Layout Preview Mode for a historical timeline keyframe restore
    /// without mutating `poise-wm`.
    pub fn enter_timeline_restore_preview(&mut self, seq: u64, label: String, diff: LayoutDiff) {
        self.mode_stack
            .enter_layout_preview(LayoutPreviewMode::from_timeline_restore(
                label.clone(),
                seq,
                diff,
            ));
        self.sync_scene(0.0);
        self.push_ai_event(
            EventTopic::Mode,
            "mode.changed",
            json!({
                "action": "enter_preview",
                "composition_mode": self.mode_stack.active_mode_name(),
                "preview_active": true,
                "preview_label": label,
                "restore_seq": seq,
            }),
        );
    }

    /// Commit the active Ghost Layout Preview Mode transaction atomically (recording one undo
    /// checkpoint) and emit a `mode.changed` notification.
    pub fn commit_layout_preview(&mut self) -> Option<poise_wm::TransactionOutcome> {
        let preview = self.mode_stack.take_layout_preview()?;
        let outcome = if let Some(seq) = preview.restore_seq {
            self.restore_timeline_keyframe_for_current_actor(seq).ok()?
        } else {
            let out = self
                .wm
                .apply_transaction(preview.label.clone(), preview.commands.clone());
            self.trigger_arrange_provenance(&out.diff, &preview.commands);
            self.process_wm_events(out.events.clone());
            out
        };
        self.push_ai_event(
            EventTopic::Mode,
            "mode.changed",
            json!({
                "action": "commit_preview",
                "composition_mode": self.mode_stack.active_mode_name(),
                "preview_active": false,
                "preview_label": preview.label,
                "checkpoint_id": outcome.checkpoint_id,
            }),
        );
        Some(outcome)
    }

    /// Dismiss the active Ghost Layout Preview Mode cleanly with zero `poise-wm` mutation.
    pub fn cancel_layout_preview(&mut self) -> Option<String> {
        let preview = self.mode_stack.cancel_layout_preview()?;
        self.sync_scene(0.0);
        self.push_ai_event(
            EventTopic::Mode,
            "mode.changed",
            json!({
                "action": "cancel_preview",
                "composition_mode": self.mode_stack.active_mode_name(),
                "preview_active": false,
                "preview_label": preview.label,
            }),
        );
        Some(preview.label)
    }

    /// Route a high-level `InputEvent` through Plane 3 (`CompositionModeStack` + inverse-transform hit-test).
    pub fn dispatch_input_event(&mut self, event: InputEvent) -> ModeOutcome {
        // A key or a button settles the scene first. A motion over a scene at rest hits the scene
        // as last drawn and draws nothing (step 7a). While something moves (a window fading in
        // under the pointer starts at opacity 0, where it is not hit) a motion settles it too:
        // frames are drawn then anyway, and the pointer must find what is there now.
        if !matches!(event, InputEvent::PointerMotion { .. })
            || self.scene.has_active_animations()
            || self.look_animating()
            || self.look_settling()
        {
            self.sync_scene(0.0);
        }
        let prev_preview = self
            .mode_stack
            .active_layout_preview()
            .map(|p| p.label.clone());
        let outcome = self
            .mode_stack
            .handle_event(&event, &self.wm, &self.scene, &self.keymap);
        match &outcome {
            ModeOutcome::Action(action) => self.execute_input_action(action.clone()),
            ModeOutcome::Consumed => {
                self.refresh_command_palette_preview();
                self.sync_scene(0.0);
            }
            ModeOutcome::ForwardToClient { .. }
            | ModeOutcome::Pop { .. }
            | ModeOutcome::PopAction(_)
            | ModeOutcome::PopTransaction { .. } => {}
        }
        if let Some(label) = prev_preview
            && !self.mode_stack.is_layout_preview_active()
        {
            let action = if matches!(
                outcome,
                ModeOutcome::Action(
                    InputAction::CommitTransaction { .. }
                        | InputAction::RestoreTimelineKeyframe { .. }
                )
            ) {
                "commit_preview"
            } else {
                "cancel_preview"
            };
            self.push_ai_event(
                EventTopic::Mode,
                "mode.changed",
                json!({
                    "action": action,
                    "composition_mode": self.mode_stack.active_mode_name(),
                    "preview_active": false,
                    "preview_label": label,
                }),
            );
        }
        outcome
    }

    pub fn execute_input_action(&mut self, action: InputAction) {
        match action {
            InputAction::Wm(cmd) => {
                let (events, result) = self.wm.try_apply(cmd);
                if let Err(err) = result {
                    info!("binding command failed: {err}");
                }
                self.process_wm_events(events);
            }
            InputAction::WmSequence { commands, .. } => {
                let mut all_events = Vec::new();
                for cmd in commands {
                    let (events, result) = self.wm.try_apply(cmd);
                    all_events.extend(events);
                    if let Err(err) = result {
                        info!("binding command failed: {err}");
                        if err.ends_list() {
                            break;
                        }
                    }
                }
                self.process_wm_events(all_events);
            }
            InputAction::CommitTransaction { label, commands } => {
                let outcome = self.wm.apply_transaction(label, commands.clone());
                self.trigger_arrange_provenance(&outcome.diff, &commands);
                self.process_wm_events(outcome.events);
            }
            InputAction::RestoreTimelineKeyframe { seq, .. } => {
                if let Err(err) = self.restore_timeline_keyframe_for_current_actor(seq) {
                    warn!(seq, "failed to restore timeline keyframe: {err}");
                }
                self.push_ai_event(
                    EventTopic::Mode,
                    "mode.changed",
                    json!({
                        "action": "timeline_restore",
                        "composition_mode": self.mode_stack.active_mode_name(),
                        "timeline_scrub_active": self.mode_stack.is_timeline_scrub_active(),
                        "restored_seq": seq,
                    }),
                );
            }
            InputAction::ToggleTimelineScrub => {
                self.toggle_timeline_scrub_action();
            }
            InputAction::ToggleCommandPalette => {
                self.toggle_command_palette_action();
            }
            InputAction::SubmitPaletteIntent { query } => {
                crate::ai_ipc::dispatch_local_palette_intent(self, &query);
                self.sync_scene(0.0);
                self.push_ai_event(
                    EventTopic::Mode,
                    "mode.changed",
                    json!({
                        "action": "palette_submit",
                        "composition_mode": self.mode_stack.active_mode_name(),
                        "command_palette_active": self.mode_stack.is_command_palette_active(),
                        "query": query,
                    }),
                );
            }
            InputAction::ApprovePendingRequest { workspace, window } => {
                crate::ai_ipc::dispatch_local_approval_action(self, true, workspace, window);
                self.sync_agent_hud_state();
                self.sync_scene(0.0);
            }
            InputAction::RejectPendingRequest { workspace, window } => {
                crate::ai_ipc::dispatch_local_approval_action(self, false, workspace, window);
                self.sync_agent_hud_state();
                self.sync_scene(0.0);
            }
            InputAction::Spawn(cmd) => self.spawn_command(&cmd),
            InputAction::ToggleOverview => {
                self.mode_stack.toggle_overview();
                self.sync_scene(0.0);
                self.push_ai_event(
                    EventTopic::Mode,
                    "mode.changed",
                    json!({
                        "composition_mode": self.mode_stack.active_mode_name(),
                        "overview_active": self.mode_stack.is_overview_active(),
                        "agent_hud_active": self.mode_stack.is_agent_hud_active(),
                        "pip_window": self.mode_stack.clone_preview_window().map(WindowId::raw),
                        "peek_workspace": self.mode_stack.peek_workspace(),
                    }),
                );
            }
            InputAction::ToggleAgentHud => {
                self.mode_stack.toggle_agent_hud();
                self.sync_agent_hud_state();
                self.sync_scene(0.0);
                self.push_ai_event(
                    EventTopic::Mode,
                    "mode.changed",
                    json!({
                        "composition_mode": self.mode_stack.active_mode_name(),
                        "overview_active": self.mode_stack.is_overview_active(),
                        "agent_hud_active": self.mode_stack.is_agent_hud_active(),
                        "pip_window": self.mode_stack.clone_preview_window().map(WindowId::raw),
                        "peek_workspace": self.mode_stack.peek_workspace(),
                        "pending_approvals": self.ai.pending_approvals(),
                        "focus_guard_active": self.ai.focus_guard_enabled(),
                    }),
                );
            }
            InputAction::PeekWorkspace { workspace, style } => {
                if let Some(ws) = workspace {
                    if self.wm.find_workspace_by_name(&ws).is_some() {
                        self.mode_stack.set_agent_peek(Some(ws), style);
                    }
                } else {
                    self.mode_stack.clear_agent_peek();
                }
                self.sync_scene(0.0);
                self.push_ai_event(
                    EventTopic::Mode,
                    "mode.changed",
                    json!({
                        "composition_mode": self.mode_stack.active_mode_name(),
                        "peek_workspace": self.mode_stack.peek_workspace(),
                        "peek_style": self.mode_stack.peek_style().map(|s| s.as_str()),
                        "peek_active": self.mode_stack.peek_workspace().is_some(),
                    }),
                );
            }
            InputAction::ToggleClonePreview => {
                let focused = self.wm.focused_window();
                self.mode_stack.toggle_clone_preview(focused);
                self.sync_scene(0.0);
                self.push_ai_event(
                    EventTopic::Mode,
                    "mode.changed",
                    json!({
                        "composition_mode": self.mode_stack.active_mode_name(),
                        "overview_active": self.mode_stack.is_overview_active(),
                        "pip_window": self.mode_stack.clone_preview_window().map(WindowId::raw),
                        "peek_workspace": self.mode_stack.peek_workspace(),
                    }),
                );
            }
            InputAction::SwitchVt(vt) => {
                info!(vt, "VT switch requested");
                self.pending_vt_switch = Some(vt);
            }
            InputAction::ReloadConfig => {
                self.reload_config();
            }
            InputAction::Quit => {
                info!("quit keybind pressed");
                self.running = false;
            }
        }
    }

    /// Execute hardware switch bindings (e.g. `"lid:on"`, `"lid:off"`).
    pub fn handle_switch_trigger(&mut self, trigger: &str) {
        match trigger {
            "lid:on" => self.output_mgmt.lid_closed = Some(true),
            "lid:off" => self.output_mgmt.lid_closed = Some(false),
            _ => {}
        }
        let locked = self.is_session_locked();
        let bindings: Vec<Vec<WmCommand>> = self
            .keymap
            .lookup_switch(trigger, locked)
            .into_iter()
            .map(|b| b.commands.clone())
            .collect();
        for cmds in bindings {
            let mut events = Vec::new();
            for cmd in cmds {
                events.extend(self.wm.apply(cmd));
            }
            self.process_wm_events(events);
        }
    }

    /// Handle Poise-specific diagnostic/harness IPC commands (`poise_click`, `poise_screenshot`,
    /// `poise_inspect_layers`, `poise_inspect_glass`, `poise_inspect_v2`, `poise_set_scale`).
    pub fn handle_custom_ipc_command(&mut self, cmd_str: &str) -> Option<(String, Vec<WmEvent>)> {
        let trimmed = cmd_str.trim();
        if trimmed == "poise_xwayland" {
            return Some((self.xwayland_ipc_status(), Vec::new()));
        }
        if let Some(reply) = self.handle_input_ipc_command(trimmed) {
            return Some((reply, Vec::new()));
        }
        if let Some(rest) = trimmed.strip_prefix("poise_click ") {
            let nums: Vec<f32> = rest
                .split_whitespace()
                .filter_map(|t| t.parse::<f32>().ok())
                .collect();
            if nums.len() == 2 {
                let pos = Point::new(nums[0], nums[1]);
                let t = self.now_ms() as u32;
                self.forward_pointer_motion(pos, t);
                self.forward_pointer_button(0x110, true, t);
                self.forward_pointer_button(0x110, false, t);
                let focused_layer_ns = self
                    .focused_layer_surface
                    .as_ref()
                    .and_then(|k| self.layer_surfaces.get(k))
                    .map(|l| l.namespace.clone());
                let reply = json!([{
                    "success": true,
                    "focused_window": self.wm.focused_window().map(WindowId::raw),
                    "focused_layer": focused_layer_ns,
                    "mode": self.mode_stack.active_mode_name(),
                }])
                .to_string();
                return Some((reply, Vec::new()));
            }
        } else if let Some(path) = trimmed.strip_prefix("poise_screenshot ") {
            if let Err(err) = self.refuse_while_locked("screenshot") {
                let reply = json!([{ "success": false, "error": err.to_string() }]);
                return Some((reply.to_string(), Vec::new()));
            }
            let p = PathBuf::from(path.trim());
            self.pending_screenshot_path = Some(p.clone());
            self.scene.damage.mark_full();
            let reply = json!([{
                "success": true,
                "path": p.display().to_string(),
            }])
            .to_string();
            return Some((reply, Vec::new()));
        } else if trimmed == "poise_inspect_layers" {
            self.sync_scene(0.0);
            let usable = self
                .primary_output_id
                .and_then(|id| self.wm.outputs.get(&id))
                .map(|o| o.usable_area)
                .unwrap_or_else(|| self.output_rect());
            let kb_focus_surface_id = self
                .seat
                .get_keyboard()
                .and_then(|kb| kb.current_focus())
                .and_then(|s| self.surface_to_id.get(&s.id()).copied())
                .map(|sid| sid.0);
            let kb_focus_layer_ns = self
                .seat
                .get_keyboard()
                .and_then(|kb| kb.current_focus())
                .and_then(|s| self.layer_surfaces.get(&s.id()))
                .map(|l| l.namespace.clone());
            let mut layers: Vec<_> = self
                .layer_surfaces
                .values()
                .map(|l| {
                    json!({
                        "id": l.id,
                        "surface_id": l.surface_id.0,
                        "namespace": l.namespace,
                        "rect": {
                            "x": l.rect.x,
                            "y": l.rect.y,
                            "w": l.rect.w,
                            "h": l.rect.h,
                        },
                        "mapped": l.mapped,
                        "visible": self.scene.get(l.scene_node).is_some_and(|n| n.visible),
                        "keyboard_interactivity": format!("{:?}", l.keyboard_interactivity),
                    })
                })
                .collect();
            layers.sort_by_key(|v| v["id"].as_u64().unwrap_or(0));
            let reply = json!({
                "usable_area": {
                    "x": usable.x,
                    "y": usable.y,
                    "w": usable.w,
                    "h": usable.h,
                },
                "keyboard_focus_surface_id": kb_focus_surface_id,
                "keyboard_focus_layer": kb_focus_layer_ns,
                "layers": layers,
            })
            .to_string();
            return Some((reply, Vec::new()));
        } else if trimmed == "poise_inspect_glass" {
            self.sync_scene(0.0);
            let paint = self.scene.collect_paint_order();
            let surfaces: Vec<_> = self
                .surface_to_id
                .values()
                .filter_map(|sid| self.scene.surfaces.get(*sid))
                .map(|src| {
                    json!({
                        "surface_id": src.id.0,
                        "alpha_multiplier": src.alpha_multiplier,
                        "layer_namespace": src.layer_namespace,
                        "effect_shape": src.effect_shape,
                        "translucent": src.is_translucent(),
                        "subsurface_count": src.subsurfaces.len(),
                        "viewport_src": src.viewport_src,
                        "viewport_dst": src.viewport_dst,
                    })
                })
                .collect();
            let resolved_glass: Vec<_> = paint
                .iter()
                .filter_map(|n| {
                    n.glass.as_ref().map(|g| {
                        json!({
                            "node_id": n.id.0,
                            "shape_count": g.shapes.len(),
                            "effective_alpha": g.effective_alpha,
                            "frost_radius": g.material.frost_radius,
                            "refraction": g.material.refraction,
                            "surface_kind": g.material.surface.as_str(),
                            "shapes": g.shapes,
                        })
                    })
                })
                .collect();
            let reply = json!({
                "mode": self.mode_stack.active_mode_name(),
                "locked": self.is_session_locked(),
                "layer_effects": self.wm.layer_effects,
                "surfaces": surfaces,
                "resolved_glass": resolved_glass,
            })
            .to_string();
            return Some((reply, Vec::new()));
        } else if trimmed == "poise_inspect_visuals" {
            self.sync_scene(0.0);
            let now = self.now_ms();
            let paint = self.scene.collect_paint_order();
            let mut windows = Vec::new();
            for (&win, &nid) in &self.wm.window_to_node {
                let status = self
                    .wm
                    .containers
                    .get(&nid)
                    .and_then(|c| c.as_leaf())
                    .and_then(|m| poise_wm::AgentStatus::from_annotation(&m.annotation));
                let border_color = self
                    .fx()
                    .and_then(|fx| fx.border_node_for_window(win))
                    .and_then(|id| self.scene.get(id))
                    .and_then(|n| match n.kind {
                        SceneNodeKind::HaloOutline { color, .. } => Some(color),
                        _ => None,
                    });
                let halo_visible = self
                    .fx()
                    .and_then(|fx| fx.halo_node_for_window(win))
                    .and_then(|id| self.scene.get(id))
                    .is_some_and(|n| n.visible);
                let badge_visible = self
                    .fx()
                    .and_then(|fx| fx.badge_node_for_window(win))
                    .and_then(|id| self.scene.get(id))
                    .is_some_and(|n| n.visible);
                let provenance_node_visible = self
                    .fx()
                    .and_then(|fx| fx.pulse_node_for_window(win))
                    .and_then(|id| self.scene.get(id))
                    .is_some_and(|n| n.visible);
                let pulse = self.presence.active_pulse(win, now);
                windows.push(json!({
                    "window_id": win.raw(),
                    "status": status.map(poise_wm::AgentStatus::as_str),
                    "border_color": border_color,
                    "halo_visible": halo_visible,
                    "badge_visible": badge_visible,
                    "provenance_visible": provenance_node_visible,
                    "provenance_kind": pulse.map(|(p, _)| p.kind.as_str()),
                    "provenance_intensity": pulse.map(|(_, i)| i),
                }));
            }
            let clone_count = paint.iter().filter(|n| n.is_clone()).count();
            let window_borders: HashSet<_> = self
                .wm
                .window_to_node
                .keys()
                .filter_map(|&win| self.fx().and_then(|fx| fx.border_node_for_window(win)))
                .collect();
            let outline_count = paint
                .iter()
                .filter(|n| matches!(n.kind, SceneNodeKind::HaloOutline { .. }))
                .filter(|n| !window_borders.contains(&n.id))
                .count();
            let glass_count = paint.iter().filter(|n| n.glass.is_some()).count();
            let reply = json!({
                "mode": self.mode_stack.active_mode_name(),
                "preview_active": self.mode_stack.is_layout_preview_active(),
                "preview_label": self.mode_stack.active_layout_preview().map(|p| p.label.clone()),
                "windows": windows,
                "clone_count": clone_count,
                "outline_count": outline_count,
                "glass_count": glass_count,
                "paint_node_count": paint.len(),
            })
            .to_string();
            return Some((reply, Vec::new()));
        } else if trimmed == "poise_inspect_v2" {
            let outputs: Vec<_> = self
                .outputs
                .values()
                .map(|o| {
                    let rect = self.wm.outputs.get(&o.id).map(|w| w.rect);
                    json!({
                        "id": o.id.0,
                        "name": o.name,
                        "physical_width": o.physical_size.0,
                        "physical_height": o.physical_size.1,
                        "refresh_mhz": o.refresh_mhz,
                        "scale": o.scale,
                        "logical_rect": rect,
                    })
                })
                .collect();
            let lock_surface_count = self.session_lock.surfaces().map_or(0, HashMap::len);
            let reply = json!({
                "session_locked": self.is_session_locked(),
                "lock_surface_count": lock_surface_count,
                "drag_icon": self.dnd_icon_json(),
                "dmabuf_enabled": self.dmabuf_global.is_some(),
                "drm_syncobj_enabled": self.drm_syncobj_state.is_some(),
                "fractional_scale_enabled": true,
                "outputs": outputs,
                "heads": self.output_mgmt.heads.values().map(|h| json!({
                    "name": h.name,
                    "enabled": h.enabled,
                    "position": [h.position.0, h.position.1],
                    "scale": h.scale,
                    "transform": h.transform.sway_name(),
                    "mode": h.current_mode.map(|m| [m.width, m.height, m.refresh_mhz]),
                    "gamma_size": h.caps.gamma_size,
                    "gamma_control": h.output_id.is_some_and(|id| self.output_mgmt.gamma_controls.contains_key(&id)),
                    "gamma_ramp_len": h.output_id.and_then(|id| self.output_mgmt.virtual_gamma.get(&id)).map(Vec::len),
                    "gamma_ramp_red_last": h.output_id.and_then(|id| self.output_mgmt.virtual_gamma.get(&id)).and_then(|t| t.get(t.len() / 3 - 1)).copied(),
                })).collect::<Vec<_>>(),
                "output_manager_serial": self.output_mgmt.serial,
                "lid_closed": self.output_mgmt.lid_closed,
            })
            .to_string();
            return Some((reply, Vec::new()));
        } else if trimmed == "poise_inspect_color" {
            let outputs: Vec<_> = self
                .outputs
                .values()
                .map(|o| {
                    json!({
                        "id": o.id.0,
                        "name": o.name,
                        "is_hdr": o.color_description.is_hdr(),
                        "is_wide_gamut": o.color_description.is_wide_gamut(),
                        "color_description": o.color_description,
                    })
                })
                .collect();
            let surfaces: Vec<_> = self
                .surface_to_id
                .values()
                .filter_map(|&sid| {
                    let src = self.scene.surfaces.get(sid)?;
                    let window_id = self
                        .surface_id_to_wl
                        .get(&sid)
                        .and_then(|wl| self.surface_to_window.get(&wl.id()))
                        .map(|w| w.0);
                    Some(json!({
                        "surface_id": sid.0,
                        "window_id": window_id,
                        "has_explicit_description": src.color_description.is_some(),
                        "color_description": src.effective_color_description(),
                        "rendering_intent": src.rendering_intent,
                    }))
                })
                .collect();
            let reply = json!({
                "outputs": outputs,
                "surfaces": surfaces,
            })
            .to_string();
            return Some((reply, Vec::new()));
        } else if let Some(rest) = trimmed.strip_prefix("poise_set_output_hdr ") {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            let ok = if let [target, toggle, rest_args @ ..] = parts.as_slice() {
                let enable = matches!(*toggle, "on" | "enable" | "true" | "1" | "hdr10");
                let peak = rest_args
                    .first()
                    .and_then(|s| s.parse::<f32>().ok())
                    .unwrap_or(1000.0);
                let ids: Vec<OutputId> = self
                    .outputs
                    .values()
                    .filter(|o| *target == "*" || o.name == *target)
                    .map(|o| o.id)
                    .collect();
                let desc = if enable {
                    ColorDescription::hdr10_bt2020_pq(peak, 203.0)
                } else {
                    ColorDescription::srgb()
                };
                for oid in &ids {
                    self.set_output_color_description(*oid, desc.clone());
                }
                !ids.is_empty()
            } else {
                false
            };
            let reply = json!([{ "success": ok }]).to_string();
            return Some((reply, Vec::new()));
        } else if let Some(trigger) = trimmed.strip_prefix("poise_switch ") {
            // Simulate a hardware switch (`poise_switch lid:on`) for tests and debugging.
            self.handle_switch_trigger(trigger.trim());
            let reply = json!([{ "success": true }]).to_string();
            return Some((reply, Vec::new()));
        } else if let Some(rest) = trimmed.strip_prefix("poise_add_virtual_output ") {
            // Simulated hotplug for virtual backends: `poise_add_virtual_output NAME W H`.
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if let [name, w, h, ..] = parts.as_slice()
                && let (Ok(w), Ok(h)) = (w.parse::<u32>(), h.parse::<u32>())
                && !self.output_mgmt.heads.contains_key(*name)
            {
                let mode = poise_wm::OutputModeInfo {
                    width: w.max(1),
                    height: h.max(1),
                    refresh_mhz: 60_000,
                    preferred: true,
                };
                self.register_head(crate::outputs::HeadInfo {
                    name: (*name).to_string(),
                    make: "Poise".to_string(),
                    model: "Virtual".to_string(),
                    serial: String::new(),
                    physical_mm: (0, 0),
                    modes: vec![mode],
                    current_mode: None,
                    enabled: false,
                    position: (0, 0),
                    transform: poise_wm::OutputTransform::Normal,
                    scale: 1.0,
                    adaptive_sync: false,
                    auto_scale: 1.0,
                    output_id: None,
                    caps: Self::virtual_head_caps(),
                    order: 0,
                });
                self.request_output_reconcile();
                self.process_virtual_output_requests();
                let reply = json!([{ "success": true }]).to_string();
                return Some((reply, Vec::new()));
            }
            let reply = json!([{ "success": false, "error": "bad or duplicate output" }]);
            return Some((reply.to_string(), Vec::new()));
        } else if let Some(name) = trimmed.strip_prefix("poise_remove_virtual_output ") {
            let name = name.trim().to_string();
            let ok = self.output_mgmt.heads.contains_key(&name);
            if ok {
                self.unregister_head(&name);
                self.request_output_reconcile();
                self.process_virtual_output_requests();
            }
            let reply = json!([{ "success": ok }]).to_string();
            return Some((reply, Vec::new()));
        } else if let Some(rest) = trimmed.strip_prefix("poise_set_scale ") {
            if let Ok(scale) = rest.trim().parse::<f32>()
                && let Some(id) = self.primary_output_id
                && let Some(out) = self.outputs.get(&id)
            {
                let (pw, ph) = out.physical_size;
                let refresh = out.refresh_mhz;
                self.update_managed_output(id, pw, ph, refresh, (0, 0), scale);
                self.sync_head_from_output(id, false);
                let reply = json!([{ "success": true, "scale": scale }]).to_string();
                return Some((reply, Vec::new()));
            }
        }
        None
    }

    /// Ensure `wl_surface` has an assigned `SurfaceId` in `SceneGraph::surfaces`.
    pub(crate) fn ensure_surface_id(&mut self, surface: &WlSurface) -> SurfaceId {
        let key = surface.id();
        if let Some(&sid) = self.surface_to_id.get(&key) {
            self.surface_id_to_wl.insert(sid, surface.clone());
            return sid;
        }
        let sid = self.scene.surfaces.create_surface();
        self.surface_to_id.insert(key, sid);
        self.surface_id_to_wl.insert(sid, surface.clone());
        sid
    }

    fn sync_surface_attributes(&mut self, surface: &WlSurface, sid: SurfaceId) {
        // Apply double-buffered swaypplet glass surface extensions atomically on commit.
        if let Some(alpha) = commit_surface_alpha(surface) {
            self.scene.surfaces.set_alpha_multiplier(sid, alpha);
        }
        if let Some(effect_shape) = commit_surface_effect_shape(surface) {
            self.scene.surfaces.set_effect_shape(sid, effect_shape);
        }
        if let Some((color_desc, intent)) = commit_surface_color_description(surface) {
            self.scene
                .surfaces
                .set_color_description(sid, color_desc, intent);
        }

        // Sync buffer scale, input/opaque regions, and wp_viewporter src/dst.
        let region_ops = |region: &RegionAttributes| -> Vec<InputRegionOp> {
            region
                .rects
                .iter()
                .map(|(kind, r)| {
                    let rect = Rect::new(
                        r.loc.x as f32,
                        r.loc.y as f32,
                        r.size.w as f32,
                        r.size.h as f32,
                    );
                    match kind {
                        RectangleKind::Add => InputRegionOp::Add(rect),
                        RectangleKind::Subtract => InputRegionOp::Subtract(rect),
                    }
                })
                .collect()
        };
        let (buffer_scale, input_region, opaque_region, viewport_src, viewport_dst) =
            with_states(surface, |states| {
                let mut attr_guard = states.cached_state.get::<SurfaceAttributes>();
                let attrs = attr_guard.current();
                let scale = attrs.buffer_scale.max(1);
                let input = attrs
                    .input_region
                    .as_ref()
                    .map_or(InputRegion::Infinite, |r| InputRegion::Ops(region_ops(r)));
                let opaque = attrs.opaque_region.as_ref().map_or(Vec::new(), region_ops);
                drop(attr_guard);

                let mut vp_guard = states.cached_state.get::<ViewportCachedState>();
                let vp = vp_guard.current();
                let src = vp.src.map(|r| {
                    Rect::new(
                        r.loc.x as f32,
                        r.loc.y as f32,
                        r.size.w as f32,
                        r.size.h as f32,
                    )
                });
                let dst = vp.dst.map(|s| (s.w as f32, s.h as f32));
                (scale, input, opaque, src, dst)
            });

        self.scene.surfaces.set_buffer_scale(sid, buffer_scale);
        self.scene.surfaces.set_input_region(sid, input_region);
        self.scene.surfaces.set_opaque_region(sid, opaque_region);
        self.scene
            .surfaces
            .set_viewport(sid, viewport_src, viewport_dst);
    }

    fn record_committed_buffer(
        &mut self,
        surface: &WlSurface,
        surface_id: SurfaceId,
        acquire_point: Option<DrmSyncPoint>,
    ) {
        let prev_commit = self.surface_damage_commits.get(&surface_id).copied();
        let (renderer_buf_opt, new_commit, buffer_damage) = with_states(surface, |states| {
            let guard = states
                .data_map
                .get::<RendererSurfaceStateUserData>()
                .and_then(|d| d.lock().ok());
            match guard {
                Some(g) => {
                    let buf = g.buffer().cloned();
                    let cur = g.current_commit();
                    let dmg: Vec<Rectangle<i32, BufferCoords>> =
                        g.damage_since(prev_commit).into_iter().collect();
                    (buf, Some(cur), dmg)
                }
                None => (None, None, Vec::new()),
            }
        });
        if let Some(cur) = new_commit {
            self.surface_damage_commits.insert(surface_id, cur);
        }

        let Some(renderer_buffer) = renderer_buf_opt else {
            return;
        };

        // 1. DMA-BUF (`zwp-linux-dmabuf-v1`) — zero-copy direct scanout & lazy GLES import.
        if let Ok(dmabuf) = get_dmabuf(&renderer_buffer) {
            let size = dmabuf.size();
            let width = size.w.max(1) as u32;
            let height = size.h.max(1) as u32;
            let opaque = is_fourcc_opaque(dmabuf.format().code);
            let buffer_id = self.next_buffer_id;
            self.next_buffer_id += 1;

            let handle = BufferHandle {
                id: buffer_id,
                width,
                height,
                opaque,
                generation: buffer_id,
            };
            let surface_dmg = buffer_damage_to_scene_rects(&buffer_damage, width, height);
            self.scene
                .surfaces
                .commit_buffer(surface_id, Some(handle), surface_dmg);
            // DMA-BUF frames have no CPU pixel copy; GPU edge sampling runs lazily on grow.
            self.scene.surfaces.set_edge_color(surface_id, None);

            self.surface_latest_buffer.insert(surface_id, buffer_id);

            let dmabuf_cloned = dmabuf.clone();
            self.committed_buffers.insert(
                buffer_id,
                CommittedBufferRecord {
                    buffer_id,
                    surface_id,
                    renderer_buffer,
                    dmabuf: Some(dmabuf_cloned.clone()),
                    acquire_point,
                    width,
                    height,
                    opaque,
                },
            );
            // Keep `pending_dmabuf_imports` populated for non-DRM backends; DRM imports lazily
            // from `committed_buffers` only when GLES actually composites the buffer.
            self.pending_dmabuf_imports
                .retain(|u| u.surface_id != surface_id);
            self.pending_dmabuf_imports.push(PendingDmabufImport {
                surface_id,
                buffer_id,
                dmabuf: dmabuf_cloned,
            });
            self.prune_unused_textures();
            self.mark_surface_damage(surface_id, width, height, &buffer_damage);
            return;
        }

        // 2. `wp_single_pixel_buffer_v1` (used heavily by GTK4).
        if let Ok(spb) = get_single_pixel_buffer(&renderer_buffer) {
            let r = (spb.r >> 24) as u8;
            let g = (spb.g >> 24) as u8;
            let b = (spb.b >> 24) as u8;
            let a = (spb.a >> 24) as u8;
            let opaque = a == 255;
            let buffer_id = self.next_buffer_id;
            self.next_buffer_id += 1;
            let handle = BufferHandle {
                id: buffer_id,
                width: 1,
                height: 1,
                opaque,
                generation: buffer_id,
            };
            self.scene.surfaces.commit_buffer(
                surface_id,
                Some(handle),
                vec![Rect::new(0.0, 0.0, 1.0, 1.0)],
            );
            self.scene.surfaces.set_edge_color(
                surface_id,
                Some(poise_math::Srgba::from_u8(r, g, b, a).to_linear()),
            );
            self.surface_latest_buffer.insert(surface_id, buffer_id);
            let rgba = [r, g, b, a];
            if let Ok(frame) = RgbaFrame::from_rgba(1, 1, rgba.to_vec()) {
                self.cpu_buffer_snapshots.insert(buffer_id, frame);
            }
            self.pending_shm_uploads
                .retain(|u| u.surface_id() != surface_id);
            self.pending_shm_uploads
                .push(PendingShmUpload::SinglePixel {
                    surface_id,
                    buffer_id,
                    opaque,
                    rgba,
                });
            self.prune_unused_textures();
            self.mark_surface_damage(surface_id, 1, 1, &[]);
            drop(renderer_buffer);
            return;
        }

        // 3. `wl_shm`: zero-copy commit staging (no 33 MB pixel copy or 33 MB snapshot clone).
        let mut shm_meta: Option<(u32, u32, bool, Option<LinearRgba>)> = None;
        let _ = with_buffer_contents(&renderer_buffer, |ptr, len, spec| {
            if spec.width > 0 && spec.height > 0 && spec.stride > 0 {
                let w = spec.width as u32;
                let h = spec.height as u32;
                let stride = spec.stride as usize;
                let offset = spec.offset.max(0) as usize;
                let needed = offset.saturating_add(stride.saturating_mul(h as usize));
                if len >= needed && stride >= (w as usize).saturating_mul(4) {
                    let opaque = matches!(
                        spec.format,
                        wayland_server::protocol::wl_shm::Format::Xrgb8888
                            | wayland_server::protocol::wl_shm::Format::Xbgr8888
                    );
                    let swap_rb = matches!(
                        spec.format,
                        wayland_server::protocol::wl_shm::Format::Argb8888
                            | wayland_server::protocol::wl_shm::Format::Xrgb8888
                    );
                    // SAFETY: `with_buffer_contents` guarantees `ptr` is valid for `len` bytes.
                    let slice = unsafe {
                        std::slice::from_raw_parts(ptr.add(offset), stride * (h as usize))
                    };
                    let edge = sample_shm_edge_color(slice, stride, w, h, swap_rb, opaque);
                    shm_meta = Some((w, h, opaque, edge));
                }
            }
        });

        if let Some((width, height, opaque, edge_color)) = shm_meta {
            // Check whether we can update the surface's existing GLES texture in place via
            // partial-damage `update_memory` instead of allocating a fresh GPU texture.
            let prev_id = self.surface_latest_buffer.get(&surface_id).copied();
            let can_reuse = prev_id.is_some_and(|old_id| {
                let same_dims = self
                    .scene
                    .surfaces
                    .get(surface_id)
                    .and_then(|s| s.live_buffer)
                    .is_some_and(|b| {
                        b.id == old_id
                            && b.width == width
                            && b.height == height
                            && b.opaque == opaque
                    });
                let pinned_elsewhere = self.scene.surfaces.get(surface_id).is_some_and(|s| {
                    s.resize_snapshot.is_some_and(|r| r.buffer.id == old_id)
                        || s.frozen_snapshot.is_some_and(|f| {
                            f.id == old_id && s.live_buffer.map(|l| l.id) != Some(old_id)
                        })
                }) || self.look.retained_buffer_ids().contains(&old_id);
                same_dims && !pinned_elsewhere && self.gles_textures.contains_key(&old_id)
            });

            let (buffer_id, reuse_existing) = if can_reuse {
                (prev_id.unwrap(), true)
            } else {
                let id = self.next_buffer_id;
                self.next_buffer_id += 1;
                (id, false)
            };

            let handle = BufferHandle {
                id: buffer_id,
                width,
                height,
                opaque,
                generation: self.next_buffer_id,
            };
            let surface_dmg = buffer_damage_to_scene_rects(&buffer_damage, width, height);
            self.scene
                .surfaces
                .commit_buffer(surface_id, Some(handle), surface_dmg);
            self.scene.surfaces.set_edge_color(surface_id, edge_color);
            self.surface_latest_buffer.insert(surface_id, buffer_id);

            // Coalesce or supersede any un-uploaded SHM entry for this surface so queued uploads
            // stay O(1) even in headless mode without a GLES renderer.
            let mut merged_damage = buffer_damage.clone();
            let mut merged_reuse = reuse_existing;
            self.pending_shm_uploads.retain(|existing| {
                if existing.surface_id() != surface_id {
                    return true;
                }
                if let PendingShmUpload::Shm {
                    buffer_id: old_id,
                    reuse_existing: old_reuse,
                    damage_rects: old_dmg,
                    ..
                } = existing
                    && *old_id == buffer_id
                {
                    if !*old_reuse || old_dmg.is_empty() {
                        merged_reuse = false;
                        merged_damage.clear();
                    } else if !merged_damage.is_empty() {
                        merged_damage.extend_from_slice(old_dmg);
                    }
                }
                false
            });

            self.pending_shm_uploads.push(PendingShmUpload::Shm {
                surface_id,
                buffer_id,
                reuse_existing: merged_reuse,
                width,
                height,
                opaque,
                buffer: renderer_buffer,
                damage_rects: merged_damage,
            });
            self.prune_unused_textures();
            self.mark_surface_damage(surface_id, width, height, &buffer_damage);
        }
    }

    /// Translate surface-local buffer damage rects into exact world-space scene damage through
    /// each referencing node's `world_transform` (`Mat4::transform_rect_aabb`), covering scaled
    /// windows, subsurfaces, popups, and `CloneNode` thumbnails without falling back to full-desktop
    /// damage across unaffected outputs.
    fn mark_surface_damage(
        &mut self,
        surface_id: SurfaceId,
        buf_w: u32,
        buf_h: u32,
        buffer_damage: &[Rectangle<i32, BufferCoords>],
    ) {
        if self.is_session_locked() {
            self.scene.damage.mark_full();
            return;
        }
        // Cursor surfaces are handled on the hardware cursor plane (or cursor fallback), never via
        // full desktop damage.
        if let CursorImageStatus::Surface(cursor_wl) = &self.cursor_status
            && self.surface_to_id.get(&cursor_wl.id()) == Some(&surface_id)
        {
            return;
        }

        let paint_list = self.scene.collect_paint_order();
        let mut matched_any = false;
        let mut world_damage = Vec::new();
        for node in paint_list.iter() {
            if node.surface_id() != Some(surface_id) || node.world_bounds.is_empty() {
                continue;
            }
            matched_any = true;
            if buffer_damage.is_empty() || buf_w == 0 || buf_h == 0 {
                world_damage.push(node.world_bounds);
                continue;
            }
            if node
                .buffer
                .is_none_or(|b| b.width != buf_w || b.height != buf_h)
            {
                // The node still shows an older buffer of another size: redraw all of it.
                world_damage.push(node.world_bounds);
                continue;
            }
            // Through the node's crop of the buffer (window geometry, viewport), as drawn.
            world_damage.extend(buffer_damage.iter().filter_map(|d| {
                node.buffer_damage_to_world(Rect::new(
                    d.loc.x as f32,
                    d.loc.y as f32,
                    d.size.w as f32,
                    d.size.h as f32,
                ))
            }));
        }

        if matched_any {
            self.scene.damage.add_rects(world_damage);
            return;
        }

        // Fallback when the surface hasn't been projected into the scene graph yet (first commit).
        // A surface whose node exists but is not in the paint order is not drawn (a window on a
        // hidden workspace, a panel under a fullscreen window): its commit damages nothing.
        let Some(wl_surf) = self.surface_id_to_wl.get(&surface_id) else {
            self.scene.damage.mark_full();
            return;
        };
        let key = wl_surf.id();
        let projected =
            |node: Option<SceneNodeId>| node.is_some_and(|n| self.scene.get(n).is_some());
        let bounds = if let Some(&win) = self.surface_to_window.get(&key) {
            if projected(self.look.anchor_node(win)) {
                return;
            }
            self.wm.window_rect(win)
        } else if let Some(layer) = self.layer_surfaces.get(&key) {
            if projected(Some(layer.scene_node)) {
                return;
            }
            Some(layer.rect)
        } else if let Some(sub) = self.subsurfaces.get(&surface_id) {
            if projected(Some(sub.scene_node)) {
                return;
            }
            self.scene.world_bounds(sub.scene_node)
        } else if let Some(node_id) = self.popups.scene_node_for(&key) {
            if projected(Some(node_id)) {
                return;
            }
            self.scene.world_bounds(node_id)
        } else {
            None
        };
        if let Some(world_rect) = bounds.filter(|r| !r.is_empty()) {
            self.scene.damage.add_rect(world_rect);
        } else {
            self.scene.damage.mark_full();
        }
    }

    fn sync_subsurface_tree(&mut self, root_surface: &WlSurface) {
        let root_sid = self.ensure_surface_id(root_surface);
        let root_key = root_surface.id();
        let parent_scene_node = if let Some(&win) = self.surface_to_window.get(&root_key) {
            self.look.anchor_node(win)
        } else {
            self.layer_surfaces
                .get(&root_key)
                .map(|l| l.scene_node)
                .or_else(|| self.popups.scene_node_for(&root_key))
                .or_else(|| self.ime_popup_scene_node_for(&root_key))
        };
        let parent_window = self
            .surface_to_window
            .get(&root_key)
            .copied()
            .or_else(|| self.popups.window_for(&root_key));

        // Where a surface's (0, 0) lies in the root surface: its parent's offset plus its own
        // `wl_subsurface.set_position`. Smithay hands the filter and the processor the value the
        // parent passed down, so both add the surface's own location to it.
        let own_offset = |surf: &WlSurface, states: &SurfaceData, parent_off: &Point| {
            if surf == root_surface {
                return *parent_off;
            }
            let loc = states
                .cached_state
                .get::<SubsurfaceCachedState>()
                .current()
                .location;
            Point::new(parent_off.x + loc.x as f32, parent_off.y + loc.y as f32)
        };
        let mut collected: Vec<(WlSurface, Point)> = Vec::new();
        with_surface_tree_downward(
            root_surface,
            Point::ZERO,
            |surf, states, parent_off| {
                TraversalAction::DoChildren(own_offset(surf, states, parent_off))
            },
            |surf, states, parent_off| {
                if surf != root_surface {
                    collected.push((surf.clone(), own_offset(surf, states, parent_off)));
                }
            },
            |_, _, _| true,
        );

        let mut active_child_sids = Vec::with_capacity(collected.len());
        for (idx, (child_wl, offset)) in collected.into_iter().enumerate() {
            let child_sid = self.ensure_surface_id(&child_wl);
            self.sync_surface_attributes(&child_wl, child_sid);
            if self
                .scene
                .surfaces
                .get(child_sid)
                .and_then(|s| s.live_buffer)
                .is_none()
            {
                self.record_committed_buffer(&child_wl, child_sid, None);
            }
            active_child_sids.push(child_sid);

            if let Some(p_node) = parent_scene_node {
                let z_order = (idx as i32) + 1;
                if let Some(existing) = self.subsurfaces.get_mut(&child_sid) {
                    existing.offset = offset;
                    existing.z_order = z_order;
                } else {
                    let node_id = self.scene.add_node(
                        p_node,
                        SceneNodeKind::SurfaceInstance {
                            surface: child_sid,
                            window: parent_window,
                            use_frozen_snapshot: false,
                        },
                        Rect::ZERO,
                    );
                    self.subsurfaces.insert(
                        child_sid,
                        TrackedSubsurface {
                            parent_surface: root_sid,
                            surface_id: child_sid,
                            scene_node: node_id,
                            offset,
                            z_order,
                        },
                    );
                }
            }
        }

        // Remove any subsurfaces that were detached from this root surface.
        let active_set: HashSet<SurfaceId> = active_child_sids.iter().copied().collect();
        let stale: Vec<SurfaceId> = self
            .subsurfaces
            .iter()
            .filter(|(_, sub)| {
                sub.parent_surface == root_sid && !active_set.contains(&sub.surface_id)
            })
            .map(|(&sid, _)| sid)
            .collect();
        let mut detached_any = false;
        for sid in stale {
            if let Some(removed) = self.subsurfaces.remove(&sid) {
                self.scene.remove_node(removed.scene_node);
                self.scene.surfaces.clear_buffers(sid);
                self.surface_latest_buffer.remove(&sid);
                self.pending_shm_uploads.retain(|u| u.surface_id() != sid);
                self.pending_dmabuf_imports.retain(|u| u.surface_id != sid);
                detached_any = true;
                if let Some(wl) = self.surface_id_to_wl.get(&sid).cloned()
                    && !wl.is_alive()
                {
                    self.forget_surface(&wl.id());
                }
            }
        }
        if detached_any {
            self.prune_unused_textures();
        }

        self.scene
            .surfaces
            .set_subsurfaces(root_sid, active_child_sids);
    }

    /// Absolute pointer motion without pointer-constraint handling (see `input_protocols`).
    /// Keep any active `AgentHudMode` synchronized with live pending approvals & Focus Guard state.
    pub fn sync_agent_hud_state(&mut self) {
        let pending = self.ai.pending_approvals();
        let fg_active = self.ai.focus_guard_enabled();
        if let Some(hud) = self.mode_stack.active_agent_hud_mut() {
            hud.pending_approvals = pending;
            hud.focus_guard_active = fg_active;
        }
    }

    pub(crate) fn forward_pointer_motion_unconstrained(&mut self, pos: Point, time_msec: u32) {
        self.idle_notifier_state.notify_activity(&self.seat);
        let now_ms = self.now_ms();
        self.ai.record_human_input(now_ms);
        self.pointer_pos = self.clamp_pointer_to_outputs(pos);
        self.wm.pointer = Some(self.pointer_pos);
        self.sync_dnd_icon();

        if let Some(drag) = self.floating_drag {
            let dx = self.pointer_pos.x - drag.start_pointer.x;
            let dy = self.pointer_pos.y - drag.start_pointer.y;
            let ((min_w, min_h), (max_w, max_h)) = self.wm.floating_limits();
            let next_rect = match drag.kind {
                FloatingDragKind::Move => Rect::new(
                    drag.start_rect.x + dx,
                    drag.start_rect.y + dy,
                    drag.start_rect.w,
                    drag.start_rect.h,
                ),
                FloatingDragKind::Resize {
                    left,
                    right,
                    top,
                    bottom,
                } => {
                    let mut x = drag.start_rect.x;
                    let mut y = drag.start_rect.y;
                    let mut w = drag.start_rect.w;
                    let mut h = drag.start_rect.h;
                    if right {
                        w = (drag.start_rect.w + dx).clamp(min_w, max_w);
                    } else if left {
                        let new_w = (drag.start_rect.w - dx).clamp(min_w, max_w);
                        x = drag.start_rect.right() - new_w;
                        w = new_w;
                    }
                    if bottom {
                        h = (drag.start_rect.h + dy).clamp(min_h, max_h);
                    } else if top {
                        let new_h = (drag.start_rect.h - dy).clamp(min_h, max_h);
                        y = drag.start_rect.bottom() - new_h;
                        h = new_h;
                    }
                    Rect::new(x, y, w, h)
                }
            };
            let events = self.wm.update_floating_drag(drag.window, next_rect);
            self.process_wm_events(events);
            return;
        }

        if self.is_session_locked() {
            if let Some(pointer) = self.seat.get_pointer() {
                let focus = self.lock_surface_focus_at(self.pointer_pos);
                let serial = SERIAL_COUNTER.next_serial();
                pointer.motion(
                    self,
                    focus,
                    &smithay::input::pointer::MotionEvent {
                        location: (f64::from(self.pointer_pos.x), f64::from(self.pointer_pos.y))
                            .into(),
                        serial,
                        time: time_msec,
                    },
                );
                pointer.frame(self);
            }
            return;
        }

        let outcome = self.dispatch_input_event(InputEvent::PointerMotion {
            pos: self.pointer_pos,
        });
        let hovered_tab = match poise_input::hit_test_scene(&self.scene, self.pointer_pos) {
            Some(poise_input::SceneHit::Tab(tab)) => Some(SceneReconciler::slot_of(
                tab.container_id.raw(),
                tab.child,
                tab.is_leaf,
            )),
            _ => None,
        };
        if self.look.set_hovered_tab(hovered_tab) {
            self.tab_scroll_accum = 0.0;
            self.sync_scene(0.0);
        }
        if let ModeOutcome::ForwardToClient { hit } = outcome {
            // Focus-follows-mouse for normal windows (do not steal focus from exclusive layers).
            if self.config.focus_follows_mouse.is_enabled() && self.focused_layer_surface.is_none()
            {
                self.focus_follows_pointer(hit.and_then(|h| h.window_id));
            }

            self.pointer_rebase.target = hit.map(|h| (h.surface_id, h.local_pos));
            if let Some(pointer) = self.seat.get_pointer() {
                let focus = hit.and_then(|h| {
                    let wl_surf = self.surface_id_to_wl.get(&h.surface_id)?.clone();
                    if !wl_surf.is_alive() {
                        return None;
                    }
                    // Virtual focus origin `pointer_pos - hit.local_pos` so Smithay delivers the
                    // exact inverse-transformed `hit.local_pos` to Wayland clients under scaling,
                    // rotation, 3D perspective, `workspace_transform`, and interactive clones.
                    let origin_x = f64::from(self.pointer_pos.x) - f64::from(h.local_pos.x);
                    let origin_y = f64::from(self.pointer_pos.y) - f64::from(h.local_pos.y);
                    Some((
                        wl_surf,
                        SmithayPoint::<f64, Logical>::from((origin_x, origin_y)),
                    ))
                });
                let serial = SERIAL_COUNTER.next_serial();
                pointer.motion(
                    self,
                    focus,
                    &smithay::input::pointer::MotionEvent {
                        location: (f64::from(self.pointer_pos.x), f64::from(self.pointer_pos.y))
                            .into(),
                        serial,
                        time: time_msec,
                    },
                );
                pointer.frame(self);
            }
        }
    }

    /// Whether the look runs a timed effect (a window opening or closing, a resize crossfade, a
    /// callout that animates or expires): the loop keeps drawing until it ends, as it does for
    /// the scene's springs.
    #[must_use]
    pub fn look_animating(&self) -> bool {
        self.look.has_running_effects(self.now_ms())
    }

    /// Give pointer focus to what is under a cursor that did not move, once the scene changed
    /// under it: a window mapped, closed, moved, resized or went with its workspace. Sway calls
    /// this a cursor rebase. Without it a window that appears under the cursor gets no
    /// `wl_pointer.enter`, and one that leaves keeps getting scrolls, until the mouse moves.
    ///
    /// The backends call it once a frame, after [`Self::sync_scene`]. It looks only when the paint
    /// list or the pointer changed, and sends events only when the surface under the cursor or
    /// the position on it did. It never moves keyboard focus: focus follows the mouse only when
    /// the mouse moves, as in sway.
    pub fn rebase_pointer(&mut self) {
        let paint = self.scene.collect_paint_order();
        let seen = self
            .pointer_rebase
            .paint
            .as_ref()
            .is_some_and(|last| std::ptr::eq(last.as_ptr(), Arc::as_ptr(&paint)))
            && self.pointer_rebase.pos == self.pointer_pos;
        if seen || !self.scene_owns_pointer() {
            return;
        }
        self.pointer_rebase.paint = Some(Arc::downgrade(&paint));
        self.pointer_rebase.pos = self.pointer_pos;
        drop(paint);
        self.point_pointer_at_scene();
    }

    /// Whether pointer focus follows the scene under the cursor. A lock, held input, a drag, a
    /// grab, an overlay mode or a pointer constraint each decide themselves where pointer events
    /// go.
    fn scene_owns_pointer(&self) -> bool {
        let Some(pointer) = self.seat.get_pointer() else {
            return false;
        };
        !(self.is_session_locked()
            || self.input_held
            || self.floating_drag.is_some()
            || pointer.is_grabbed()
            || self.mode_stack.active_mode_name() != "normal"
            || self.active_pointer_constraint().is_some())
    }

    /// Send enter, leave or motion if the surface under the cursor, or the place on it, is not
    /// the one the pointer was last sent over.
    fn point_pointer_at_scene(&mut self) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let hit = poise_input::hit_test(&self.scene, self.pointer_pos).filter(|h| {
            self.surface_id_to_wl
                .get(&h.surface_id)
                .is_some_and(WlSurface::is_alive)
        });
        let target = hit.map(|h| (h.surface_id, h.local_pos));
        // Smithay's focus, not only what was recorded here: a lock, a mode or a grab may have
        // moved it since.
        let same_surface = pointer.current_focus().as_ref()
            == hit.and_then(|h| self.surface_id_to_wl.get(&h.surface_id));
        let same_place = match (self.pointer_rebase.target, target) {
            (None, None) => true,
            (Some((was, at)), Some((now, to))) => {
                was == now && (at.x - to.x).abs() < 0.5 && (at.y - to.y).abs() < 0.5
            }
            _ => false,
        };
        if same_surface && same_place {
            return;
        }
        self.pointer_rebase.target = target;
        let focus = hit.and_then(|h| {
            let wl_surf = self.surface_id_to_wl.get(&h.surface_id)?.clone();
            let origin_x = f64::from(self.pointer_pos.x) - f64::from(h.local_pos.x);
            let origin_y = f64::from(self.pointer_pos.y) - f64::from(h.local_pos.y);
            Some((
                wl_surf,
                SmithayPoint::<f64, Logical>::from((origin_x, origin_y)),
            ))
        });
        self.send_pointer_focus(&pointer, focus);
    }

    fn send_pointer_focus(
        &mut self,
        pointer: &smithay::input::pointer::PointerHandle<Self>,
        focus: Option<(WlSurface, SmithayPoint<f64, Logical>)>,
    ) {
        let serial = SERIAL_COUNTER.next_serial();
        pointer.motion(
            self,
            focus,
            &smithay::input::pointer::MotionEvent {
                location: (f64::from(self.pointer_pos.x), f64::from(self.pointer_pos.y)).into(),
                serial,
                time: self.now_ms() as u32,
            },
        );
        pointer.frame(self);
    }

    /// `client` asks for a `wl_pointer` (`create` makes it). Smithay sends enter only when the
    /// focus changes, so a pointer made while its client already has pointer focus would never
    /// hear that it is over the surface, and the client would ignore it until the cursor left and
    /// came back. As in wlroots, the new pointer gets an enter: the focus is dropped first (its
    /// other pointers, if any, get a leave) and given back by [`Self::finish_new_pointers`] once
    /// the request is done (until then the new object has no user data, and smithay cannot send
    /// to it).
    pub(crate) fn create_pointer_for(
        &mut self,
        client: &smithay::reexports::wayland_server::Client,
        create: impl FnOnce(&mut Self),
    ) {
        let focused_here = self.seat.get_pointer().is_some_and(|p| {
            p.current_focus()
                .and_then(|s| s.client())
                .is_some_and(|c| c.id() == client.id())
        });
        if !focused_here || !self.scene_owns_pointer() {
            create(self);
            return;
        }
        if let Some(pointer) = self.seat.get_pointer() {
            self.send_pointer_focus(&pointer, None);
        }
        self.pointer_rebase.target = None;
        self.pointer_rebase.reenter = true;
        create(self);
    }

    /// Give the pointer focus back after [`Self::create_pointer_for`] dropped it. The runtime
    /// calls this after each round of client requests.
    pub fn finish_new_pointers(&mut self) {
        if !std::mem::take(&mut self.pointer_rebase.reenter) {
            return;
        }
        // Looked at again on the next frame, also if the scene does not own the pointer now.
        self.pointer_rebase.paint = None;
        if self.scene_owns_pointer() {
            self.point_pointer_at_scene();
        }
    }

    /// Focus what the pointer is over, honoring `focus_follows_mouse yes|always`.
    fn focus_follows_pointer(&mut self, window: Option<WindowId>) {
        let output = self.wm.output_at(self.pointer_pos);
        let under = (window, output);
        let always = self.config.focus_follows_mouse == FocusFollowsMouse::Always;
        if self.pointer_over == under {
            if always
                && let Some(win) = window
                && self.wm.focused_window() != Some(win)
            {
                let events = self.wm.apply(WmCommand::FocusWindow(win));
                self.process_wm_events(events);
            }
            return;
        }
        let entered_window = window.filter(|w| always || self.pointer_over.0 != Some(*w));
        self.pointer_over = under;
        let command = match (entered_window, output) {
            (Some(win), _) => WmCommand::FocusWindow(win),
            (None, Some(output)) if self.wm.focused_output != Some(output) => {
                WmCommand::FocusOutput(output)
            }
            _ => return,
        };
        let events = self.wm.apply(command);
        self.process_wm_events(events);
    }

    /// A click focuses the output it is on and brings a floating window to the front.
    /// What a press on a part of the look does, as the shell will decide from step 6. Returns
    /// whether the press was on a part.
    fn press_look_part(&mut self, button_code: u32, now_ms: u64) -> bool {
        use poise_desktop::{ItemKey, Part, ResizeEdge};
        const DOUBLE_CLICK_MS: u64 = 400;
        if self.mode_stack.active_mode_name() != "normal" {
            return false;
        }
        let Some(at) = self.look.part_at(&self.scene, self.pointer_pos) else {
            return false;
        };
        let double = self.last_part_press.is_some_and(|(item, part, t)| {
            item == at.item && part == at.part && now_ms.saturating_sub(t) <= DOUBLE_CLICK_MS
        });
        self.last_part_press = (!double).then_some((at.item, at.part, now_ms));
        let left = button_code == 0x110;
        let middle = button_code == 0x112;
        let command = match (at.item, at.part) {
            (ItemKey::Window(win), Part::Close) if left && double => {
                Some(WmCommand::CloseWindow(win))
            }
            (ItemKey::Window(win), Part::Title | Part::Close | Part::Menu) if left => {
                self.focus_and_drag(win, FloatingDragKind::Move);
                None
            }
            (ItemKey::Window(win), Part::Edge(edge)) if left => {
                let (l, r, t, b) = match edge {
                    ResizeEdge::Left => (true, false, false, false),
                    ResizeEdge::Right => (false, true, false, false),
                    ResizeEdge::Top => (false, false, true, false),
                    ResizeEdge::Bottom => (false, false, false, true),
                    ResizeEdge::TopLeft => (true, false, true, false),
                    ResizeEdge::TopRight => (false, true, true, false),
                    ResizeEdge::BottomLeft => (true, false, false, true),
                    ResizeEdge::BottomRight => (false, true, false, true),
                };
                let kind = FloatingDragKind::Resize {
                    left: l,
                    right: r,
                    top: t,
                    bottom: b,
                };
                self.focus_and_drag(win, kind);
                None
            }
            (ItemKey::Group(group), Part::Slot(slot)) => {
                let container = poise_wm::NodeId::from(group);
                let child = match slot {
                    ItemKey::Window(w) => self.wm.window_to_node.get(&w).copied(),
                    ItemKey::Group(g) => Some(poise_wm::NodeId::from(g)),
                };
                match (child, slot) {
                    (_, ItemKey::Window(w)) if middle => Some(WmCommand::CloseWindow(w)),
                    (Some(child), _) if left => Some(WmCommand::ActivateTab { container, child }),
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some(command) = command {
            let events = self.wm.apply(command);
            self.process_wm_events(events);
        }
        true
    }

    /// Focus `win`, and drag it when it floats.
    fn focus_and_drag(&mut self, win: WindowId, kind: FloatingDragKind) {
        let events = self.wm.apply(WmCommand::FocusWindow(win));
        self.process_wm_events(events);
        if let Some(start_rect) = self.wm.begin_floating_drag(win) {
            self.start_floating_drag(win, kind, start_rect);
        }
    }

    fn focus_on_press(&mut self) {
        let window =
            poise_input::hit_test(&self.scene, self.pointer_pos).and_then(|hit| hit.window_id);
        let events = match (window, self.wm.output_at(self.pointer_pos)) {
            (Some(window), _) => self.wm.raise_window(window),
            (None, Some(output)) if self.wm.focused_output != Some(output) => {
                self.wm.apply(WmCommand::FocusOutput(output))
            }
            _ => return,
        };
        self.process_wm_events(events);
    }

    fn clamp_pointer_to_outputs(&self, pos: Point) -> Point {
        if let Some(bounds) = self.wm.total_output_bounds() {
            Point::new(
                pos.x.clamp(bounds.x, (bounds.right() - 1.0).max(bounds.x)),
                pos.y.clamp(bounds.y, (bounds.bottom() - 1.0).max(bounds.y)),
            )
        } else {
            pos
        }
    }

    pub(crate) fn lock_surface_focus_at(
        &self,
        pos: Point,
    ) -> Option<(WlSurface, SmithayPoint<f64, Logical>)> {
        let oid = self.wm.output_at(pos).or(self.primary_output_id)?;
        let ls = self.session_lock.surfaces()?.get(&oid)?;
        let rect = self.output_rect_for(oid)?;
        Some((
            ls.lock_surface.wl_surface().clone(),
            SmithayPoint::from((f64::from(rect.x), f64::from(rect.y))),
        ))
    }

    pub fn forward_pointer_button(&mut self, button_code: u32, pressed: bool, time_msec: u32) {
        self.idle_notifier_state.notify_activity(&self.seat);
        let now_ms = self.now_ms();
        self.ai.record_human_input(now_ms);

        if !pressed && let Some(drag) = self.floating_drag.take() {
            // A drag that a part of the look started ends here too.
            self.look_press = false;
            if drag.kind.is_resize()
                && let Some(toplevel) = self.window_toplevels.get(&drag.window)
            {
                toplevel.with_pending_state(|state| {
                    state.states.unset(xdg_toplevel::State::Resizing);
                });
                toplevel.send_pending_configure();
            }
            let events = self.wm.end_floating_drag(drag.window);
            self.process_wm_events(events);
            return;
        }
        if pressed {
            self.dismiss_popups_on_outside_press();
            self.ping_window_under_pointer();
        }

        if self.is_session_locked() {
            if let Some(pointer) = self.seat.get_pointer() {
                let serial = SERIAL_COUNTER.next_serial();
                pointer.button(
                    self,
                    &smithay::input::pointer::ButtonEvent {
                        button: button_code,
                        state: if pressed {
                            smithay::backend::input::ButtonState::Pressed
                        } else {
                            smithay::backend::input::ButtonState::Released
                        },
                        serial,
                        time: time_msec,
                    },
                );
                pointer.frame(self);
            }
            return;
        }

        // Configured `floating_modifier` + Left/Right drag to move/resize floating windows.
        if pressed
            && self
                .config
                .floating_modifier
                .matches(self.current_modifiers)
            && matches!(button_code, 0x110 | 0x111)
            && let Some(hit) = poise_input::hit_test(&self.scene, self.pointer_pos)
            && let Some(win) = hit.window_id
            && let Some(start_rect) = self.wm.begin_floating_drag(win)
        {
            let is_resize = (button_code == 0x111) ^ self.config.floating_modifier.inverse;
            let kind = if is_resize {
                let center = start_rect.center();
                let left = self.pointer_pos.x < center.x;
                let top = self.pointer_pos.y < center.y;
                FloatingDragKind::Resize {
                    left,
                    right: !left,
                    top,
                    bottom: !top,
                }
            } else {
                FloatingDragKind::Move
            };
            self.start_floating_drag(win, kind, start_rect);
            return;
        }

        // Parts the look drew (title bars, resize borders, slots) mean something to the WM.
        if !pressed && std::mem::take(&mut self.look_press) {
            return;
        }
        if pressed && self.press_look_part(button_code, now_ms) {
            self.look_press = true;
            return;
        }

        // Handle OnDemand layer surface keyboard focus on click (and release focus when clicking
        // outside of any layer surface).
        if pressed {
            self.focus_on_press();
            let hit_layer_key =
                poise_input::hit_test(&self.scene, self.pointer_pos).and_then(|hit| {
                    self.layer_surfaces.iter().find_map(|(key, l)| {
                        let is_direct = l.surface_id == hit.surface_id;
                        let is_child = self
                            .subsurfaces
                            .get(&hit.surface_id)
                            .is_some_and(|sub| sub.parent_surface == l.surface_id);
                        (is_direct || is_child).then(|| key.clone())
                    })
                });
            if let Some(layer_key) = hit_layer_key {
                if let Some(layer) = self.layer_surfaces.get(&layer_key)
                    && matches!(
                        layer.keyboard_interactivity,
                        LayerKeyboardInteractivity::OnDemand
                            | LayerKeyboardInteractivity::Exclusive
                    )
                {
                    self.focused_layer_surface = Some(layer_key);
                    self.refresh_keyboard_focus();
                }
            } else if self.focused_layer_surface.take().is_some() {
                self.refresh_keyboard_focus();
            }
        }

        let button = match button_code {
            0x110 => PointerButton::Left,
            0x111 => PointerButton::Right,
            0x112 => PointerButton::Middle,
            other => PointerButton::Other(other),
        };
        let outcome = self.dispatch_input_event(InputEvent::PointerButton {
            pos: self.pointer_pos,
            button,
            pressed,
        });
        if matches!(
            outcome,
            ModeOutcome::ForwardToClient { .. }
                | ModeOutcome::Action(InputAction::Wm(WmCommand::FocusWindow(_)))
        ) && let Some(pointer) = self.seat.get_pointer()
        {
            let serial = SERIAL_COUNTER.next_serial();
            pointer.button(
                self,
                &smithay::input::pointer::ButtonEvent {
                    button: button_code,
                    state: if pressed {
                        smithay::backend::input::ButtonState::Pressed
                    } else {
                        smithay::backend::input::ButtonState::Released
                    },
                    serial,
                    time: time_msec,
                },
            );
            pointer.frame(self);
        }
    }

    pub fn forward_pointer_axis(&mut self, frame: AxisFrame) {
        self.idle_notifier_state.notify_activity(&self.seat);
        let now_ms = self.now_ms();
        self.ai.record_human_input(now_ms);

        // Scroll wheel / touchpad swipe over a tab bar cycles active tabs without scrolling clients.
        if !self.is_session_locked() && self.mode_stack.active_mode_name() == "normal" {
            self.sync_scene(0.0);
            if let Some(poise_input::SceneHit::Tab(tab)) =
                poise_input::hit_test_scene(&self.scene, self.pointer_pos)
            {
                let (hx, vy) = frame.axis;
                let primary = if vy.abs() >= hx.abs() { vy } else { hx };
                if primary.abs() > 0.0 {
                    self.tab_scroll_accum += primary;
                    let threshold = 10.0;
                    if self.tab_scroll_accum.abs() >= threshold {
                        let delta = if self.tab_scroll_accum > 0.0 { 1 } else { -1 };
                        self.tab_scroll_accum = 0.0;
                        let events = self.wm.apply(WmCommand::CycleTab {
                            container: tab.container_id,
                            delta,
                        });
                        self.process_wm_events(events);
                    }
                }
                return;
            }
        }

        if let Some(pointer) = self.seat.get_pointer() {
            pointer.axis(self, frame);
            pointer.frame(self);
        }
    }

    pub fn forward_pointer_axis_simple(
        &mut self,
        horizontal: f64,
        vertical: f64,
        source: AxisSource,
        time_msec: u32,
    ) {
        let mut frame = AxisFrame::new(time_msec).source(source);
        if horizontal != 0.0 {
            frame = frame.value(smithay::backend::input::Axis::Horizontal, horizontal);
        }
        if vertical != 0.0 {
            frame = frame.value(smithay::backend::input::Axis::Vertical, vertical);
        }
        self.forward_pointer_axis(frame);
    }
}

fn buffer_damage_to_scene_rects(
    damage: &[Rectangle<i32, BufferCoords>],
    width: u32,
    height: u32,
) -> Vec<Rect> {
    if damage.is_empty() {
        return vec![Rect::new(0.0, 0.0, width as f32, height as f32)];
    }
    let out: Vec<Rect> = damage
        .iter()
        .filter(|d| d.size.w > 0 && d.size.h > 0)
        .map(|d| {
            Rect::new(
                d.loc.x as f32,
                d.loc.y as f32,
                d.size.w as f32,
                d.size.h as f32,
            )
        })
        .collect();
    if out.is_empty() {
        vec![Rect::new(0.0, 0.0, width as f32, height as f32)]
    } else {
        out
    }
}

/// Lazily decode a surface's current `wl_shm` (or `wp_single_pixel_buffer_v1`) buffer into a
/// top-down `RgbaFrame` on demand (used by `capture_window_rgba` and software offscreen capture).
fn decode_surface_shm_rgba(surface: &WlSurface) -> Option<RgbaFrame> {
    let buffer = with_states(surface, |states| {
        states
            .data_map
            .get::<RendererSurfaceStateUserData>()
            .and_then(|d| d.lock().ok())
            .and_then(|g| g.buffer().cloned())
    })?;
    if let Ok(spb) = get_single_pixel_buffer(&buffer) {
        let rgba = vec![
            (spb.r >> 24) as u8,
            (spb.g >> 24) as u8,
            (spb.b >> 24) as u8,
            (spb.a >> 24) as u8,
        ];
        return RgbaFrame::from_rgba(1, 1, rgba).ok();
    }
    decode_shm_buffer_rgba(&buffer)
}

/// Decode a `wl_shm` `WlBuffer` into a top-down RGBA8 [`RgbaFrame`].
pub(crate) fn decode_shm_buffer_rgba(buffer: &WlBuffer) -> Option<RgbaFrame> {
    let mut out = None;
    let _ = with_buffer_contents(buffer, |ptr, len, spec| {
        if spec.width <= 0 || spec.height <= 0 || spec.stride <= 0 {
            return;
        }
        let w = spec.width as u32;
        let h = spec.height as u32;
        let stride = spec.stride as usize;
        let offset = spec.offset.max(0) as usize;
        let needed = offset.saturating_add(stride.saturating_mul(h as usize));
        if len < needed || stride < (w as usize).saturating_mul(4) {
            return;
        }
        let opaque = matches!(
            spec.format,
            wayland_server::protocol::wl_shm::Format::Xrgb8888
                | wayland_server::protocol::wl_shm::Format::Xbgr8888
        );
        let swap_rb = matches!(
            spec.format,
            wayland_server::protocol::wl_shm::Format::Argb8888
                | wayland_server::protocol::wl_shm::Format::Xrgb8888
        );
        // SAFETY: `with_buffer_contents` guarantees `ptr` is valid for `len` bytes.
        let slice = unsafe { std::slice::from_raw_parts(ptr.add(offset), stride * (h as usize)) };
        let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];
        for row in 0..(h as usize) {
            let src_row = &slice[row * stride..row * stride + (w as usize) * 4];
            let dst_row = &mut rgba[row * (w as usize) * 4..(row + 1) * (w as usize) * 4];
            if swap_rb {
                for px in 0..(w as usize) {
                    let i = px * 4;
                    dst_row[i] = src_row[i + 2];
                    dst_row[i + 1] = src_row[i + 1];
                    dst_row[i + 2] = src_row[i];
                    dst_row[i + 3] = if opaque { 255 } else { src_row[i + 3] };
                }
            } else if opaque {
                for px in 0..(w as usize) {
                    let i = px * 4;
                    dst_row[i] = src_row[i];
                    dst_row[i + 1] = src_row[i + 1];
                    dst_row[i + 2] = src_row[i + 2];
                    dst_row[i + 3] = 255;
                }
            } else {
                dst_row.copy_from_slice(src_row);
            }
        }
        out = RgbaFrame::from_rgba(w, h, rgba).ok();
    });
    out
}

/// Zero-allocation dominant edge-color vote directly over a `wl_shm` pixel slice.
fn sample_shm_edge_color(
    slice: &[u8],
    stride: usize,
    width: u32,
    height: u32,
    swap_rb: bool,
    opaque: bool,
) -> Option<LinearRgba> {
    let w = width as usize;
    let h = height as usize;
    if w < 4 || h < 4 || slice.len() < stride.saturating_mul(h) {
        return None;
    }
    let inset = 2usize.min(w / 4).min(h / 4);
    let strip = 6usize;
    let mut buckets: BTreeMap<u16, (u32, u64, u64, u64, u64)> = BTreeMap::new();
    let mut sample_px = |x: usize, y: usize| {
        let idx = y * stride + x * 4;
        let (r, g, b, a) = if swap_rb {
            (
                slice[idx + 2],
                slice[idx + 1],
                slice[idx],
                if opaque { 255 } else { slice[idx + 3] },
            )
        } else {
            (
                slice[idx],
                slice[idx + 1],
                slice[idx + 2],
                if opaque { 255 } else { slice[idx + 3] },
            )
        };
        if a < 16 {
            return;
        }
        let key = (((r as u16) >> 3) << 10) | (((g as u16) >> 3) << 5) | ((b as u16) >> 3);
        let entry = buckets.entry(key).or_insert((0, 0, 0, 0, 0));
        entry.0 += 1;
        entry.1 += u64::from(r);
        entry.2 += u64::from(g);
        entry.3 += u64::from(b);
        entry.4 += u64::from(a);
    };

    let y_step = (h / 48).max(1);
    let x_step = (w / 48).max(1);

    let rx_end = w.saturating_sub(inset);
    let rx_start = rx_end.saturating_sub(strip).max(inset);
    for y in (inset..h.saturating_sub(inset)).step_by(y_step) {
        for x in rx_start..rx_end {
            sample_px(x, y);
        }
    }

    let by_end = h.saturating_sub(inset);
    let by_start = by_end.saturating_sub(strip).max(inset);
    for y in by_start..by_end {
        for x in (inset..w.saturating_sub(inset)).step_by(x_step) {
            sample_px(x, y);
        }
    }

    let &(count, sum_r, sum_g, sum_b, sum_a) =
        buckets.values().max_by_key(|&&(count, ..)| count)?;
    if count == 0 {
        return None;
    }
    let c = u64::from(count);
    let r = (sum_r / c).min(255) as u8;
    let g = (sum_g / c).min(255) as u8;
    let b = (sum_b / c).min(255) as u8;
    let a = (sum_a / c).min(255) as u8;
    Some(poise_math::Srgba::from_u8(r, g, b, a).to_linear())
}

#[must_use]
pub fn is_fourcc_opaque(fourcc: Fourcc) -> bool {
    matches!(
        fourcc,
        Fourcc::Xrgb8888
            | Fourcc::Xbgr8888
            | Fourcc::Rgbx8888
            | Fourcc::Bgrx8888
            | Fourcc::Xrgb2101010
            | Fourcc::Xbgr2101010
            | Fourcc::Rgb565
            | Fourcc::Nv12
    )
}

#[must_use]
pub fn default_dmabuf_formats() -> Vec<DrmFormat> {
    let mut formats = Vec::new();
    for code in [
        Fourcc::Argb8888,
        Fourcc::Xrgb8888,
        Fourcc::Abgr8888,
        Fourcc::Xbgr8888,
        Fourcc::Argb2101010,
        Fourcc::Xrgb2101010,
    ] {
        formats.push(DrmFormat {
            code,
            modifier: Modifier::Linear,
        });
        formats.push(DrmFormat {
            code,
            modifier: Modifier::Invalid,
        });
    }
    formats
}

// ── Smithay & Poise Protocol Handlers ────────────────────────────────────

impl CompositorHandler for PoiseState {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(
        &self,
        client: &'a wayland_server::Client,
    ) -> &'a CompositorClientState {
        &client
            .get_data::<PoiseClientState>()
            .expect("PoiseClientState attached")
            .compositor_state
    }

    fn new_surface(&mut self, surface: &WlSurface) {
        add_pre_commit_hook::<Self, _>(surface, |state, _dh, surface| {
            state.wait_for_acquire_point(surface);
        });
    }

    fn destroyed(&mut self, surface: &WlSurface) {
        self.forget_lock_surface(surface);
        self.forget_ime_popup_surface(surface);
        self.forget_surface(&surface.id());
    }

    fn commit(&mut self, surface: &WlSurface) {
        // Capture `linux-drm-syncobj-v1` acquire point and explicit `BufferAssignment::Removed`
        // BEFORE `on_commit_buffer_handler` consumes them.
        let (acquire_point, buffer_removed, new_buffer) = with_states(surface, |states| {
            let acquire = {
                let mut cached = states.cached_state.get::<DrmSyncobjCachedState>();
                cached.current().acquire_point.clone()
            };
            let mut attrs = states.cached_state.get::<SurfaceAttributes>();
            let buffer = &attrs.current().buffer;
            let removed = matches!(buffer, Some(BufferAssignment::Removed));
            let new = matches!(buffer, Some(BufferAssignment::NewBuffer(_)));
            (acquire, removed, new)
        });

        on_commit_buffer_handler::<Self>(surface);
        Self::commit_desktop_compat(surface);
        // The DRM idle timer answers frame callbacks only while this is set. A synchronized
        // subsurface's callback becomes current with its parent's commit, so look at the tree.
        if !self.frame_callbacks_waiting {
            let any = std::cell::Cell::new(false);
            with_surface_tree_downward(
                surface,
                (),
                |_, _, ()| TraversalAction::DoChildren(()),
                |_, states, ()| {
                    let mut attrs = states.cached_state.get::<SurfaceAttributes>();
                    if !attrs.current().frame_callbacks.is_empty() {
                        any.set(true);
                    }
                },
                |_, _, ()| !any.get(),
            );
            self.frame_callbacks_waiting = any.get();
        }
        let sid = self.ensure_surface_id(surface);
        // Step 7a: a commit that changes nothing in the world goes to the surface store and
        // damage only. Whatever else it changes asks for the full pass at the end.
        let scene_gen = self.scene.generation();
        let surfaces_gen = self.scene.surfaces.generation();
        self.sync_surface_attributes(surface, sid);
        let mut world_changed = self.scene.surfaces.generation() != surfaces_gen || buffer_removed;
        let had_buffer = self.scene.surfaces.get(sid).and_then(|s| s.live_buffer);

        if buffer_removed {
            let damaged: Vec<Rect> = self
                .scene
                .collect_paint_order()
                .iter()
                .filter(|n| n.surface_id() == Some(sid))
                .map(|n| n.world_bounds)
                .collect();
            if let Some(prev_id) = self.surface_latest_buffer.remove(&sid) {
                self.committed_buffers.remove(&prev_id);
                self.gles_textures.remove(&prev_id);
            }
            self.scene.surfaces.clear_buffers(sid);
            if damaged.is_empty() {
                self.scene.damage.mark_full();
            } else {
                self.scene.damage.add_rects(damaged);
            }
        } else if new_buffer {
            // A commit without a new buffer (only a frame callback, say) leaves the content as
            // it is: no upload and no damage.
            self.record_committed_buffer(surface, sid, acquire_point);
            let now_buffer = self.scene.surfaces.get(sid).and_then(|s| s.live_buffer);
            let same_shape = |a: BufferHandle, b: BufferHandle| {
                a.width == b.width && a.height == b.height && a.opaque == b.opaque
            };
            if !matches!((had_buffer, now_buffer), (Some(a), Some(b)) if same_shape(a, b)) {
                world_changed = true;
            }
        }

        // Resolve root surface if this commit came from a subsurface and sync subsurface tree.
        let mut root_surface = surface.clone();
        while let Some(parent) = get_parent(&root_surface) {
            root_surface = parent;
        }
        self.sync_subsurface_tree(&root_surface);
        if self.input_protocols.ime_popups.contains_key(&surface.id()) {
            self.sync_ime_popup_rects();
            world_changed = true;
        }
        if self.popups.scene_node_for(&surface.id()).is_some() {
            world_changed = true;
        }
        self.dnd_icon_committed(surface);

        self.update_surface_output(surface);

        // Mark hardware cursor dirty if this commit updated the active client cursor surface.
        if let CursorImageStatus::Surface(cursor_surface) = &self.cursor_status
            && cursor_surface == surface
        {
            self.cursor_dirty = true;
        }

        // Materialize pending `xdg_toplevel` surfaces on their initial commit once `title` and
        // `app_id` are populated, so `SemanticRuleEngine` routes them atomically with zero focus
        // theft.
        let mut just_materialized = false;
        if let Some(toplevel) = self.pending_toplevels.remove(&surface.id()) {
            self.open_toplevel(surface, toplevel, sid);
            world_changed = true;
            just_materialized = true;
        }

        // If this surface is a managed xdg_toplevel, handle initial configure, title/app_id rules,
        // visual-change dirty notifications, and foreign-toplevel-list updates.
        if let Some(&window_id) = self.surface_to_window.get(&surface.id()) {
            let geometry_gen = self.scene.surfaces.generation();
            self.scene
                .surfaces
                .set_window_geometry(sid, crate::popups::window_geometry(surface));
            world_changed |= self.scene.surfaces.generation() != geometry_gen;
            if !just_materialized {
                world_changed |= self.toplevel_committed(window_id, surface, sid);
            }
            if self
                .scene
                .surfaces
                .get(sid)
                .and_then(|s| s.live_buffer)
                .is_some()
            {
                if let Some(pending) = self.wm.configures.pending_for(window_id) {
                    self.wm.configures.ack_commit(window_id, pending.serial);
                    world_changed = true;
                }
                self.scene.surfaces.sync_snapshot_to_live(sid);
                if !buffer_removed {
                    self.ai.mark_window_visually_dirty(window_id);
                }
            }
        }

        // If this surface is a custom zwlr-layer-shell surface, commit double-buffered layer state
        // and re-run the exclusive-zone solver.
        // A panel that only draws a new frame (a clock ticking) keeps its place: no arrange.
        if let Some(state_changed) = commit_layer_surface_state(surface)
            && let Some(layer_entry) = self.layer_surfaces.get_mut(&surface.id())
        {
            let has_buf = self
                .scene
                .surfaces
                .get(sid)
                .and_then(|s| s.live_buffer)
                .is_some();
            if state_changed || layer_entry.mapped != has_buf {
                layer_entry.mapped = has_buf;
                self.arrange_layer_surfaces();
                world_changed = true;
            }
        }

        // A new buffer of the same size, or no buffer at all, is damage only: the scene, the
        // look and the WM have nothing to do (step 7a). Anything that moved a scene node, a role
        // or a window's state takes the full pass, as before.
        if world_changed || self.scene.generation() != scene_gen {
            self.sync_scene(0.0);
        }
    }
}

impl BufferHandler for PoiseState {
    fn buffer_destroyed(&mut self, buffer: &WlBuffer) {
        let destroyed_ids: Vec<u64> = self
            .committed_buffers
            .iter()
            .filter_map(|(&id, rec)| (*rec.renderer_buffer == *buffer).then_some(id))
            .collect();
        for id in destroyed_ids {
            self.committed_buffers.remove(&id);
            if !self.look.retained_buffer_ids().contains(&id) {
                self.gles_textures.remove(&id);
            }
        }
    }
}

impl ShmHandler for PoiseState {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl DmabufHandler for PoiseState {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf_state
    }

    fn dmabuf_imported(
        &mut self,
        _global: &DmabufGlobal,
        dmabuf: Dmabuf,
        notifier: ImportNotifier,
    ) {
        let size = dmabuf.size();
        if size.w <= 0 || size.h <= 0 || dmabuf.num_planes() == 0 {
            notifier.failed();
            return;
        }
        if self.dmabuf_formats.iter().next().is_some()
            && !self.dmabuf_formats.contains(&dmabuf.format())
        {
            warn!(format = ?dmabuf.format(), "rejecting unsupported dmabuf format");
            notifier.failed();
            return;
        }
        if notifier.successful::<Self>().is_err() {
            debug!("dmabuf client disconnected before import confirmation");
        }
    }
}

impl DrmSyncobjHandler for PoiseState {
    fn drm_syncobj_state(&mut self) -> Option<&mut DrmSyncobjState> {
        self.drm_syncobj_state.as_mut()
    }
}

impl SessionLockHandler for PoiseState {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        &mut self.session_lock_state
    }

    fn lock(&mut self, confirmation: SessionLocker) {
        if !self.may_lock(confirmation.ext_session_lock().client().as_ref()) {
            warn!("rejecting a lock request while the lock client is on its way back");
            return;
        }
        // The client was told that the lock holds, and nothing was shown since.
        let confirmed = self.inherits_confirmed_lock();
        match self.session_lock.owner() {
            Some(owner) if owner.is_alive() => {
                // Per ext-session-lock-v1 spec: reject duplicate lock attempts by dropping
                // `confirmation`, which emits `ext_session_lock_v1.finished`.
                warn!("rejecting duplicate ext-session-lock-v1 lock request");
                drop(confirmation);
                return;
            }
            // The spec lets a new client take over a lock whose client died. Nothing else could
            // unlock the session. It goes from locked to locking, so the desktop stays hidden.
            Some(_) => warn!("ext-session-lock-v1 lock client is gone; a new one takes over"),
            None => info!(
                "ext-session-lock-v1 lock requested; clearing regular client focus and hiding scene"
            ),
        }
        if self.floating_drag.is_some() {
            // Ends the drag as releasing the button does.
            self.forward_pointer_button(0x110, false, self.now_ms() as u32);
        }
        self.drop_lock_surfaces();
        self.set_lock_keyboard_focus(None);
        let owner = confirmation.ext_session_lock().clone();
        self.session_lock = if confirmed {
            confirmation.lock();
            SessionLockStatus::Locked {
                owner: Some(owner),
                surfaces: HashMap::new(),
            }
        } else {
            SessionLockStatus::Locking {
                owner,
                locker: Some(confirmation),
                surfaces: HashMap::new(),
                since: Instant::now(),
            }
        };
        self.sync_world_lock();
        self.move_pointer_to_lock_surface();
        self.scene.damage.mark_full();
        self.sync_scene(0.0);
    }

    fn unlock(&mut self) {
        info!("ext-session-lock-v1 unlocked; restoring workspace scene and keyboard focus");
        self.drop_lock_surfaces();
        self.session_lock = SessionLockStatus::Unlocked;
        self.sync_world_lock();
        self.scene.damage.mark_full();
        self.refresh_keyboard_focus();
        self.sync_scene(0.0);
        self.return_pointer_from_lock_surface();
    }

    fn new_surface(&mut self, surface: LockSurface, output: WlOutput) {
        // A rejected locker can ask for surfaces before it reads `finished`. They must not replace
        // those of the client that holds the lock.
        let owner = self.session_lock.owner().and_then(Resource::client);
        if owner.is_none() || owner != surface.wl_surface().client() {
            debug!("ignoring an ext-session-lock-v1 surface from a client without the lock");
            return;
        }
        let Some(output_id) = self
            .output_id_for_wl_output(&output)
            .or(self.primary_output_id)
        else {
            warn!("ext-session-lock-v1 surface requested for unknown output");
            return;
        };

        let wl_surface = surface.wl_surface().clone();
        let sid = self.ensure_surface_id(&wl_surface);
        let scale = f64::from(self.output_scale(output_id));
        Self::set_surface_preferred_scale(&wl_surface, scale);

        let rect = self
            .output_rect_for(output_id)
            .unwrap_or_else(|| self.output_rect());
        let (_, _, w, h) = rect.to_i32_rounded();
        surface.with_pending_state(|state| {
            state.size = Some((w.max(1) as u32, h.max(1) as u32).into());
        });
        surface.send_configure();

        let give_focus = self.wm.focused_output.or(self.primary_output_id) == Some(output_id);
        if let Some(surfaces) = self.session_lock.surfaces_mut() {
            surfaces.insert(
                output_id,
                TrackedLockSurface {
                    lock_surface: surface,
                    surface_id: sid,
                    output_id,
                },
            );
        }
        if give_focus {
            self.set_lock_keyboard_focus(Some(wl_surface));
        }
        self.move_pointer_to_lock_surface();
        self.scene.damage.mark_full();
        self.sync_scene(0.0);
    }
}

/// Stands in for this part of Smithay's `delegate_session_lock!`: Smithay 0.7.1 reports an
/// `unlock_and_destroy` on a lock that was never confirmed as an error, but still calls
/// [`SessionLockHandler::unlock`], so any client could unlock the session.
impl Dispatch<ExtSessionLockV1, SessionLockState> for PoiseState {
    fn request(
        state: &mut Self,
        client: &Client,
        lock: &ExtSessionLockV1,
        request: ext_session_lock_v1::Request,
        data: &SessionLockState,
        display: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if matches!(request, ext_session_lock_v1::Request::UnlockAndDestroy)
            && !matches!(&state.session_lock, SessionLockStatus::Locked { owner: Some(owner), .. } if owner == lock)
        {
            warn!("rejecting ext-session-lock-v1 unlock from a client without the lock");
            lock.post_error(
                ext_session_lock_v1::Error::InvalidUnlock,
                "This lock does not hold the session.",
            );
            return;
        }
        <SessionLockManagerState as Dispatch<ExtSessionLockV1, SessionLockState, Self>>::request(
            state, client, lock, request, data, display, data_init,
        );
    }
}

impl IdleNotifierHandler for PoiseState {
    fn idle_notifier_state(&mut self) -> &mut IdleNotifierState<Self> {
        &mut self.idle_notifier_state
    }
}

impl IdleInhibitHandler for PoiseState {
    fn inhibit(&mut self, surface: WlSurface) {
        self.idle_inhibitor_added(&surface);
    }

    fn uninhibit(&mut self, surface: WlSurface) {
        self.idle_inhibitor_removed(&surface);
    }
}

impl ForeignToplevelListHandler for PoiseState {
    fn foreign_toplevel_list_state(&mut self) -> &mut ForeignToplevelListState {
        &mut self.foreign_toplevel_list
    }
}

impl FractionalScaleHandler for PoiseState {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        // Without a role yet, it will most likely open on the focused output.
        let scale = self
            .surface_output(&surface)
            .map_or_else(|| self.focused_output_scale(), |id| self.output_scale(id));
        Self::set_surface_preferred_scale(&surface, f64::from(scale));
    }
}

impl XdgActivationHandler for PoiseState {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.xdg_activation_state
    }

    fn request_activation(
        &mut self,
        _token: XdgActivationToken,
        token_data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        if token_data.timestamp.elapsed().as_secs() >= 10 {
            return;
        }
        let Some(&win) = self.surface_to_window.get(&surface.id()) else {
            return;
        };
        let should_focus = match self.config.focus_on_window_activation {
            FocusOnWindowActivation::Focus => true,
            FocusOnWindowActivation::Smart => {
                self.wm.window_workspace(win) == self.wm.active_workspace_id()
            }
            FocusOnWindowActivation::Urgent | FocusOnWindowActivation::None => false,
        };
        // As sway's `view_request_activate`: what is not focused asks for attention instead.
        let events = match self.config.focus_on_window_activation {
            _ if should_focus => self.wm.apply(WmCommand::FocusWindow(win)),
            FocusOnWindowActivation::None => return,
            _ => self.wm.set_urgent(win, true),
        };
        self.process_wm_events(events);
    }
}

impl XdgDecorationHandler for PoiseState {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(DecorationMode::ServerSide);
        });
        if toplevel.is_initial_configure_sent() {
            toplevel.send_configure();
        }
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, mode: DecorationMode) {
        let wish = match mode {
            DecorationMode::ClientSide => poise_shell::Decoration::Client,
            _ => poise_shell::Decoration::Server,
        };
        self.wished_decoration(&toplevel, Some(wish));
        // Poise tiles with server-side Oklch squircle borders.
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(DecorationMode::ServerSide);
        });
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        self.wished_decoration(&toplevel, None);
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(DecorationMode::ServerSide);
        });
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
    }
}

impl XdgShellHandler for PoiseState {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn client_pong(&mut self, client: smithay::wayland::shell::xdg::ShellClient) {
        self.xdg_client_pong(&client);
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let wl_surface = surface.wl_surface().clone();
        let _sid = self.ensure_surface_id(&wl_surface);
        self.pending_toplevels.insert(wl_surface.id(), surface);
        self.update_surface_output(&wl_surface);
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        let key = surface.wl_surface().id();
        self.pending_toplevels.remove(&key);
        self.toplevel_policy.forget_surface(&key);
        if let Some(window_id) = self.surface_to_window.remove(&key) {
            if self
                .floating_drag
                .is_some_and(|drag| drag.window == window_id)
            {
                self.floating_drag = None;
            }
            self.window_toplevels.remove(&window_id);
            if let Some(handle) = self.window_foreign_handles.remove(&window_id) {
                handle.send_closed();
            }
            self.remove_wlr_foreign_toplevel(window_id);
            self.close_toplevel(window_id);
        }
        if let Some(sid) = self.surface_to_id.remove(&key) {
            self.surface_id_to_wl.remove(&sid);
            if let Some(buf_id) = self.surface_latest_buffer.remove(&sid) {
                self.committed_buffers.remove(&buf_id);
                self.gles_textures.remove(&buf_id);
            }
            self.scene.surfaces.remove(sid);
        }
        self.prune_unused_textures();
    }

    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        self.track_new_popup(surface, positioner);
    }

    fn grab(&mut self, surface: PopupSurface, _seat: WlSeat, _serial: smithay::utils::Serial) {
        self.grab_popup(&surface);
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        self.reposition_popup(&surface, positioner, token);
    }

    fn popup_destroyed(&mut self, surface: PopupSurface) {
        self.untrack_popup(&surface);
    }

    fn parent_changed(&mut self, surface: ToplevelSurface) {
        if let Some(&window) = self.surface_to_window.get(&surface.wl_surface().id()) {
            self.toplevel_parent_changed(window, &surface);
        }
    }

    fn fullscreen_request(&mut self, surface: ToplevelSurface, output: Option<WlOutput>) {
        self.toplevel_fullscreen_requested(&surface, true, output.as_ref());
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        self.toplevel_fullscreen_requested(&surface, false, None);
    }

    fn move_request(
        &mut self,
        surface: ToplevelSurface,
        _seat: WlSeat,
        _serial: smithay::utils::Serial,
    ) {
        if self.is_session_locked() {
            return;
        }
        let Some(&win) = self.surface_to_window.get(&surface.wl_surface().id()) else {
            return;
        };
        let Some(start_rect) = self.wm.begin_floating_drag(win) else {
            return;
        };
        self.start_floating_drag(win, FloatingDragKind::Move, start_rect);
    }

    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        _seat: WlSeat,
        _serial: smithay::utils::Serial,
        edges: xdg_toplevel::ResizeEdge,
    ) {
        if self.is_session_locked() {
            return;
        }
        let Some(kind) = FloatingDragKind::from_xdg_edge(edges) else {
            return;
        };
        let Some(&win) = self.surface_to_window.get(&surface.wl_surface().id()) else {
            return;
        };
        let Some(start_rect) = self.wm.begin_floating_drag(win) else {
            return;
        };
        self.start_floating_drag(win, kind, start_rect);
    }

    // As in sway, windows are never maximized or minimized: the answer is what they have now.
    fn maximize_request(&mut self, surface: ToplevelSurface) {
        self.toplevel_requested(&surface, poise_shell::Request::Maximise);
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        self.toplevel_requested(&surface, poise_shell::Request::Unmaximise);
    }

    fn minimize_request(&mut self, surface: ToplevelSurface) {
        self.toplevel_requested(&surface, poise_shell::Request::Minimise);
    }
}

impl PoiseState {
    fn start_floating_drag(&mut self, win: WindowId, kind: FloatingDragKind, start_rect: Rect) {
        self.floating_drag = Some(FloatingDrag {
            window: win,
            kind,
            start_pointer: self.pointer_pos,
            start_rect,
        });
        // The WM's drag makes the window follow the pointer (`Motion::Follow`).
        if kind.is_resize() {
            if let Some(toplevel) = self.window_toplevels.get(&win) {
                toplevel.with_pending_state(|state| {
                    state.states.set(xdg_toplevel::State::Resizing);
                });
                toplevel.send_pending_configure();
            }
        }
    }
}

impl PoiseLayerShellHandler for PoiseState {
    fn new_layer_popup(
        &mut self,
        parent: WlSurface,
        popup: &smithay::reexports::wayland_protocols::xdg::shell::server::xdg_popup::XdgPopup,
    ) {
        if let Some(surface) = self.xdg_shell_state.get_popup(popup) {
            self.adopt_layer_popup(parent, &surface);
        }
    }

    fn new_layer_surface(
        &mut self,
        surface: PoiseLayerSurface,
        output: Option<WlOutput>,
        layer: LayerPlane,
        namespace: String,
    ) {
        let wl_surface = surface.wl_surface().clone();
        let output_id = output
            .as_ref()
            .and_then(|o| self.output_id_for_wl_output(o))
            .or(self.wm.focused_output)
            .or(self.primary_output_id);
        if let Some(out) = output_id.and_then(|id| self.outputs.get(&id)) {
            out.smithay_output.enter(&wl_surface);
        }

        let sid = self.ensure_surface_id(&wl_surface);
        self.scene
            .surfaces
            .set_layer_namespace(sid, Some(namespace.clone()));

        let out_rect = output_id
            .and_then(|id| self.output_rect_for(id))
            .unwrap_or_else(|| self.output_rect());
        let scale =
            output_id.map_or_else(|| self.focused_output_scale(), |id| self.output_scale(id));
        Self::set_surface_preferred_scale(&wl_surface, f64::from(scale));

        let scene_node = self.scene.add_node(
            self.scene.root,
            SceneNodeKind::LayerSurface {
                surface: sid,
                namespace: namespace.clone(),
            },
            out_rect,
        );
        if let Some(n) = self.scene.get_mut(scene_node) {
            n.z_index = layer.base_z_index();
        }

        let id = self.next_layer_id;
        self.next_layer_id += 1;

        let layer_ns = namespace.clone();
        self.layer_surfaces.insert(
            wl_surface.id(),
            TrackedLayerSurface {
                id,
                layer_surface: surface,
                surface_id: sid,
                scene_node,
                output_id,
                namespace,
                layer,
                rect: out_rect,
                keyboard_interactivity: LayerKeyboardInteractivity::None,
                mapped: false,
            },
        );
        self.push_ai_event(
            EventTopic::Layer,
            "layer.opened",
            json!({
                "id": id,
                "namespace": layer_ns,
                "layer": format!("{layer:?}").to_ascii_lowercase(),
            }),
        );
        self.sync_scene(0.0);
    }

    fn layer_destroyed(&mut self, shell_surface: &ZwlrLayerSurfaceV1) {
        let Some(key) = self
            .layer_surfaces
            .iter()
            .find(|(_, l)| l.layer_surface.shell_surface() == shell_surface)
            .map(|(k, _)| k.clone())
        else {
            return;
        };
        if self.focused_layer_surface.as_ref() == Some(&key) {
            self.focused_layer_surface = None;
        }
        if let Some(entry) = self.layer_surfaces.remove(&key) {
            self.push_ai_event(
                EventTopic::Layer,
                "layer.closed",
                json!({
                    "id": entry.id,
                    "namespace": entry.namespace,
                }),
            );
            self.scene.remove_node(entry.scene_node);
        }
        self.forget_surface(&key);
        self.arrange_layer_surfaces();
        self.sync_scene(0.0);
    }
}

impl SeatHandler for PoiseState {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }

    fn focus_changed(&mut self, _seat: &Seat<Self>, focused: Option<&WlSurface>) {
        let client = focused.and_then(|s| self.display_handle.get_client(s.id()).ok());
        let next = || SERIAL_COUNTER.next_serial();
        self.focus_log
            .focus(client.map(|c| c.id()), next, Instant::now());
        self.on_keyboard_focus_changed(focused);
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        self.cursor_status = image;
        self.cursor_dirty = true;
        if let CursorImageStatus::Surface(surface) = &self.cursor_status {
            self.update_surface_output(surface);
        }
    }

    fn led_state_changed(
        &mut self,
        _seat: &Seat<Self>,
        led_state: smithay::input::keyboard::LedState,
    ) {
        self.on_led_state_changed(led_state);
    }
}

impl SelectionHandler for PoiseState {
    type SelectionUserData = RestoredSource;

    fn new_selection(
        &mut self,
        ty: SelectionTarget,
        _source: Option<SelectionSource>,
        _seat: Seat<Self>,
    ) {
        self.drop_restored_selection(ty);
    }

    fn send_selection(
        &mut self,
        _ty: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
        _seat: Seat<Self>,
        source: &RestoredSource,
    ) {
        source.send(mime_type, &fd);
    }
}

/// A selection that Poise offers for an app. Smithay takes a selection only from the app with the
/// keyboard focus, which need not be the one that copied: an app that had a clipboard before a
/// switch, or one that copies just after it lost the keyboard (see [`crate::selection_focus`]).
#[derive(Debug, Clone, PartialEq)]
pub enum RestoredSource {
    Clipboard(WlDataSource),
    Primary(ZwpPrimarySelectionSourceV1),
}

impl RestoredSource {
    fn send(&self, mime_type: String, fd: &OwnedFd) {
        match self {
            Self::Clipboard(s) if s.is_alive() => s.send(mime_type, fd.as_fd()),
            Self::Primary(s) if s.is_alive() => s.send(mime_type, fd.as_fd()),
            _ => {}
        }
    }

    fn cancel(&self) {
        match self {
            Self::Clipboard(s) if s.is_alive() => s.cancelled(),
            Self::Primary(s) if s.is_alive() => s.cancelled(),
            _ => {}
        }
    }

    fn is_alive(&self) -> bool {
        match self {
            Self::Clipboard(s) => s.is_alive(),
            Self::Primary(s) => s.is_alive(),
        }
    }
}

impl PoiseState {
    fn adopt_selection(&mut self, source: RestoredSource) {
        let (dh, seat) = (self.display_handle.clone(), self.seat.clone());
        let ty = match &source {
            RestoredSource::Clipboard(_) => SelectionTarget::Clipboard,
            RestoredSource::Primary(_) => SelectionTarget::Primary,
        };
        self.drop_restored_selection(ty);
        match &source {
            RestoredSource::Clipboard(s) => {
                let types = data_device::with_source_metadata(s, |m| m.mime_types.clone());
                let types = types.unwrap_or_default();
                data_device::set_data_device_selection(&dh, &seat, types, source.clone());
            }
            RestoredSource::Primary(s) => {
                let types = self.primary_offers.remove(&s.id()).unwrap_or_default();
                primary_selection::set_primary_selection(&dh, &seat, types, source.clone());
            }
        }
        self.restored_selections.push((ty, source));
    }

    fn drop_restored_selection(&mut self, ty: SelectionTarget) {
        self.restored_selections.retain(|(t, source)| {
            if *t == ty {
                source.cancel();
            }
            *t != ty
        });
    }

    /// Withdraw what closed apps had copied.
    pub(crate) fn prune_restored_selections(&mut self) {
        let dead = |(ty, s): &(SelectionTarget, RestoredSource)| (!s.is_alive()).then_some(*ty);
        let dead: Vec<SelectionTarget> = self.restored_selections.iter().filter_map(dead).collect();
        for ty in dead {
            self.drop_restored_selection(ty);
            let (dh, seat) = (self.display_handle.clone(), self.seat.clone());
            match ty {
                SelectionTarget::Clipboard => data_device::clear_data_device_selection(&dh, &seat),
                SelectionTarget::Primary => primary_selection::clear_primary_selection(&dh, &seat),
            }
        }
    }

    /// Whether Poise takes a `set_selection` from `client` itself: it does not have the keyboard,
    /// but it held it when `serial` was given out, a short while ago, and the selection is not
    /// older than the current one. A request that goes on to Smithay is noted when Smithay takes
    /// it (the client has the keyboard).
    fn adopts_selection(
        &mut self,
        client: &Client,
        device: &ObjectId,
        ty: SelectionTarget,
        serial: u32,
    ) -> bool {
        let serial = smithay::utils::Serial::from(serial);
        let focused = self
            .seat
            .get_keyboard()
            .is_some_and(|k| k.client_of_object_has_focus(device));
        if focused {
            self.focus_log.taken(ty, serial);
            return false;
        }
        let adopt = self.focus_log.held(&client.id(), serial, Instant::now())
            && self.focus_log.in_order(ty, serial);
        if adopt {
            self.focus_log.taken(ty, serial);
        }
        adopt
    }

    /// The process behind a surface, also when `poise-host` is in between.
    pub(crate) fn client_pid(&self, surface: &WlSurface) -> Option<i32> {
        let client = surface.client()?;
        if let Some(info) = crate::host::host_info(&client) {
            return Some(info.pid);
        }
        let credentials = client.get_credentials(&self.display_handle);
        credentials.ok().map(|c| c.pid)
    }
}

impl Dispatch<WlDataDevice, DataDeviceUserData> for PoiseState {
    fn request(
        state: &mut Self,
        client: &Client,
        device: &WlDataDevice,
        request: wl_data_device::Request,
        data: &DataDeviceUserData,
        display: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let wl_data_device::Request::SetSelection { source, .. } = &request
            && state.is_returning(client)
        {
            if let Some(source) = source {
                state.adopt_selection(RestoredSource::Clipboard(source.clone()));
            }
            return;
        }
        if let wl_data_device::Request::SetSelection {
            source: Some(source),
            serial,
        } = &request
            && state.adopts_selection(client, &device.id(), SelectionTarget::Clipboard, *serial)
        {
            state.adopt_selection(RestoredSource::Clipboard(source.clone()));
            return;
        }
        <DataDeviceState as Dispatch<WlDataDevice, DataDeviceUserData, Self>>::request(
            state, client, device, request, data, display, data_init,
        );
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        device: &WlDataDevice,
        data: &DataDeviceUserData,
    ) {
        <DataDeviceState as Dispatch<WlDataDevice, DataDeviceUserData, Self>>::destroyed(
            state, client, device, data,
        );
    }
}

impl Dispatch<ZwpPrimarySelectionSourceV1, PrimarySourceUserData> for PoiseState {
    fn request(
        state: &mut Self,
        client: &Client,
        source: &ZwpPrimarySelectionSourceV1,
        request: zwp_primary_selection_source_v1::Request,
        data: &PrimarySourceUserData,
        display: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwp_primary_selection_source_v1::Request::Offer { mime_type } = &request {
            let types = state.primary_offers.entry(source.id()).or_default();
            types.push(mime_type.clone());
        }
        <PrimarySelectionState as Dispatch<_, PrimarySourceUserData, Self>>::request(
            state, client, source, request, data, display, data_init,
        );
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        source: &ZwpPrimarySelectionSourceV1,
        data: &PrimarySourceUserData,
    ) {
        state.primary_offers.remove(&source.id());
        <PrimarySelectionState as Dispatch<_, PrimarySourceUserData, Self>>::destroyed(
            state, client, source, data,
        );
    }
}

impl Dispatch<ZwpPrimarySelectionDeviceV1, PrimaryDeviceUserData> for PoiseState {
    fn request(
        state: &mut Self,
        client: &Client,
        device: &ZwpPrimarySelectionDeviceV1,
        request: zwp_primary_selection_device_v1::Request,
        data: &PrimaryDeviceUserData,
        display: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwp_primary_selection_device_v1::Request::SetSelection { source, .. } = &request
            && state.is_returning(client)
        {
            if let Some(source) = source {
                state.adopt_selection(RestoredSource::Primary(source.clone()));
            }
            return;
        }
        if let zwp_primary_selection_device_v1::Request::SetSelection {
            source: Some(source),
            serial,
        } = &request
            && state.adopts_selection(client, &device.id(), SelectionTarget::Primary, *serial)
        {
            state.adopt_selection(RestoredSource::Primary(source.clone()));
            return;
        }
        <PrimarySelectionState as Dispatch<
            ZwpPrimarySelectionDeviceV1,
            PrimaryDeviceUserData,
            Self,
        >>::request(state, client, device, request, data, display, data_init);
    }
}

impl DataDeviceHandler for PoiseState {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device_state
    }
}

impl PrimarySelectionHandler for PoiseState {
    fn primary_selection_state(&self) -> &PrimarySelectionState {
        &self.primary_selection_state
    }
}

impl ClientDndGrabHandler for PoiseState {
    fn started(
        &mut self,
        _source: Option<smithay::reexports::wayland_server::protocol::wl_data_source::WlDataSource>,
        icon: Option<WlSurface>,
        _seat: Seat<Self>,
    ) {
        if let Some(icon) = icon {
            self.start_dnd_icon(icon);
        }
    }

    fn dropped(&mut self, _target: Option<WlSurface>, _validated: bool, _seat: Seat<Self>) {
        self.end_dnd_icon();
    }
}
impl ServerDndGrabHandler for PoiseState {}

impl smithay::wayland::tablet_manager::TabletSeatHandler for PoiseState {}

impl OutputHandler for PoiseState {}

delegate_compositor!(PoiseState);
delegate_shm!(PoiseState);
delegate_dmabuf!(PoiseState);
delegate_drm_syncobj!(PoiseState);
delegate_single_pixel_buffer!(PoiseState);
delegate_global_dispatch!(PoiseState: [ExtSessionLockManagerV1: SessionLockManagerGlobalData] => SessionLockManagerState);
delegate_dispatch!(PoiseState: [ExtSessionLockManagerV1: ()] => SessionLockManagerState);
delegate_dispatch!(PoiseState: [ExtSessionLockSurfaceV1: ExtLockSurfaceUserData] => SessionLockManagerState);
delegate_fractional_scale!(PoiseState);
delegate_viewporter!(PoiseState);
delegate_cursor_shape!(PoiseState);
delegate_xdg_activation!(PoiseState);
delegate_xdg_shell!(PoiseState);
delegate_xdg_decoration!(PoiseState);
delegate_poise_layer_shell!(PoiseState);
delegate_idle_notify!(PoiseState);
delegate_idle_inhibit!(PoiseState);
delegate_foreign_toplevel_list!(PoiseState);
// `delegate_seat!`, but `wl_seat` requests go through `crate::late_pointer` first.
smithay::reexports::wayland_server::delegate_global_dispatch!(PoiseState: [
    smithay::reexports::wayland_server::protocol::wl_seat::WlSeat: smithay::wayland::seat::SeatGlobalData<PoiseState>
] => smithay::input::SeatState<PoiseState>);
smithay::reexports::wayland_server::delegate_dispatch!(PoiseState: [
    smithay::reexports::wayland_server::protocol::wl_seat::WlSeat: smithay::wayland::seat::SeatUserData<PoiseState>
] => crate::late_pointer::SeatRequests);
smithay::reexports::wayland_server::delegate_dispatch!(PoiseState: [
    smithay::reexports::wayland_server::protocol::wl_pointer::WlPointer: smithay::wayland::seat::PointerUserData<PoiseState>
] => smithay::input::SeatState<PoiseState>);
smithay::reexports::wayland_server::delegate_dispatch!(PoiseState: [
    smithay::reexports::wayland_server::protocol::wl_keyboard::WlKeyboard: smithay::wayland::seat::KeyboardUserData<PoiseState>
] => smithay::input::SeatState<PoiseState>);
smithay::reexports::wayland_server::delegate_dispatch!(PoiseState: [
    smithay::reexports::wayland_server::protocol::wl_touch::WlTouch: smithay::wayland::seat::TouchUserData<PoiseState>
] => smithay::input::SeatState<PoiseState>);
delegate_global_dispatch!(PoiseState: [WlDataDeviceManager: ()] => DataDeviceState);
delegate_dispatch!(PoiseState: [WlDataDeviceManager: ()] => DataDeviceState);
delegate_dispatch!(PoiseState: [WlDataSource: DataSourceUserData] => DataDeviceState);
delegate_global_dispatch!(PoiseState: [ZwpPrimarySelectionDeviceManagerV1: PrimaryDeviceManagerGlobalData] => PrimarySelectionState);
delegate_dispatch!(PoiseState: [ZwpPrimarySelectionDeviceManagerV1: ()] => PrimarySelectionState);
delegate_output!(PoiseState);
delegate_effect_shape!(PoiseState);
impl ColorManagementHandler for PoiseState {
    fn color_management_state(&mut self) -> &mut ColorManagementState {
        &mut self.color_management_state
    }

    fn output_color_description(&self, output_name: &str) -> Option<ColorDescription> {
        self.outputs
            .values()
            .find(|o| o.name == output_name)
            .map(|o| o.color_description.clone())
    }

    fn preferred_surface_color_description(&self, surface: &WlSurface) -> ColorDescription {
        // Prefer the color description of the output currently hosting this window or layer surface,
        // falling back to the focused/primary output and finally standard SDR sRGB.
        if let Some(&win_id) = self.surface_to_window.get(&surface.id())
            && let Some(out_id) = self
                .wm
                .window_rect(win_id)
                .and_then(|r| self.wm.output_at(Point::new(r.x + 1.0, r.y + 1.0)))
            && let Some(out) = self.outputs.get(&out_id)
        {
            return out.color_description.clone();
        }
        if let Some(out_id) = self
            .layer_surfaces
            .get(&surface.id())
            .and_then(|l| l.output_id)
            && let Some(out) = self.outputs.get(&out_id)
        {
            return out.color_description.clone();
        }
        self.wm
            .focused_output
            .or(self.primary_output_id)
            .and_then(|id| self.outputs.get(&id))
            .map_or_else(ColorDescription::srgb, |o| o.color_description.clone())
    }
}

delegate_alpha_modifier!(PoiseState);
delegate_color_management!(PoiseState);

/// The look the config asks for. The only place that names a look; in step 6 it moves to the
/// shell.
fn make_look(config: &PoiseConfig, animate_layout: bool) -> Box<dyn Look> {
    match config.appearance.look {
        LookKind::Fx => Box::new(SceneReconciler::new(ReconcilerConfig {
            spring: config.appearance.spring_config(),
            border_width: config.appearance.border_width,
            tab_bar_height: config.appearance.tab_bar_height,
            corner_radius: config.appearance.corner_radius,
            corner_exponent: config.appearance.corner_exponent,
            focused_border: config.appearance.focused_border,
            unfocused_border: config.appearance.unfocused_border,
            blur: config.appearance.blur,
            shadow: config.appearance.shadow,
            animate_layout,
            animation_duration_ms: config.appearance.animation_duration_ms,
            open_scale: config.appearance.open_scale,
            settle_timeout_ms: poise_look_fx::settle::SETTLE_TIMEOUT_MS,
            titles: config.appearance.titles,
            font: config.appearance.font.clone(),
            // Title bars are as high as the renderer's font.
            text_measure: Some(Arc::new(poise_render::font::RendererTextMeasure::new())),
            ..ReconcilerConfig::default()
        })),
        // The 3.1 look jumps: a new window is drawn as soon as it has a buffer, nothing settles.
        LookKind::Win31 => Box::new(
            Win31Look::default().with_measure(Box::new(poise_render::font::measure_text_width_in)),
        ),
    }
}

/// The state of [`PoiseState::rebase_pointer`].
#[derive(Debug, Default)]
struct PointerRebase {
    /// The paint list it last looked at (a `Weak`, so it keeps no frame alive).
    paint: Option<std::sync::Weak<[poise_scene::ResolvedNode]>>,
    /// The pointer position it last looked at.
    pos: Point,
    /// The surface the pointer was last sent over, and where on it.
    target: Option<(SurfaceId, Point)>,
    /// A client made a `wl_pointer` while it had pointer focus, which was dropped for it.
    reenter: bool,
}
