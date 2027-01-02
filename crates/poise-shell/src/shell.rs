//! `trait Shell` and `trait Engine`: the two sides of contract 1 (`docs/internals/ENGINE_AND_SHELL.md`,
//! "Contract 1").
//!
//! The engine owns a `Box<dyn Shell>`. For each call it swaps in [`NoShell`] (zero-sized, so no
//! allocation) and passes itself as `&mut dyn Engine`: the shell gets the engine's services, and
//! it cannot call back into itself through them.

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::os::fd::BorrowedFd;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::OnceLock;

use poise_math::{Point, Rect};
use poise_scene::{SceneGraph, SceneNodeId, SceneOverride};
use poise_types::{OutputDirective, OutputId, SurfaceId, Wallpaper, WindowId};

use crate::config::EngineConfig;
use crate::inject::{Delivered, InjectRefused, Injection};
use crate::input_settings::{InputDeviceInfo, LayoutStep};
use crate::{Event, Plan, ShortcutNews, WindowStates, World};

/// Whether the shell took an input event. The engine pairs releases with presses and a
/// gesture's updates and end with its begin, so only the first of a pair counts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[must_use]
pub enum Handled {
    /// The client does not get it.
    Yes,
    /// The engine goes on with it: to the popup grab, the layer surface or the client.
    #[default]
    No,
    /// Only for a gesture's begin and updates: the shell has not decided yet. The engine holds
    /// the phase back from the client. The first answer that is not `Pending` decides: `Yes`
    /// drops the held phases, `No` replays them to the client under the pointer, in order, before
    /// the current one. An end is never answered `Pending`; a held gesture cancelled by a lock or
    /// a VT switch never reaches the client. Any other event treats `Pending` as `No`.
    Pending,
}

impl Handled {
    pub const fn from_bool(handled: bool) -> Self {
        if handled { Self::Yes } else { Self::No }
    }

    #[must_use]
    pub const fn is_handled(self) -> bool {
        matches!(self, Self::Yes)
    }
}

/// What the shell asks of the engine, besides the [`Plan`].
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Something the shell draws or plans changed: read [`Shell::plan`] and call [`Shell::draw`].
    /// A call that asks for no effect at all changed neither.
    Redraw,
    /// Ask the window's client to close it (`xdg_toplevel.close`), and ping it.
    Close(WindowId),
    /// Start a command with the session's environment.
    Spawn(String),
    /// Switch to another VT.
    SwitchVt(i32),
    /// End the session.
    Quit,
    /// New engine settings (a reload): outputs, input devices, XWayland, locked bindings.
    Configure(Box<EngineConfig>),
    /// Set the outputs up from the config again (a reload), dropping what output commands changed
    /// since. What a display tool arranged goes too when the config's outputs `changed`.
    ReloadOutputs {
        changed: bool,
    },
    /// Close the popups that hold a grab, as a click outside them would.
    DismissPopups,
    /// Apply a runtime `output` command to the outputs that `target` names (`*` for all).
    OutputDirectives {
        target: String,
        directives: Vec<OutputDirective>,
    },
    /// Fill outputs with this wallpaper (`None`: the plain background).
    Wallpaper(Option<Wallpaper>),
    /// Draw every output whole: the look's settings changed.
    DamageAll,
    /// Move the pointer.
    WarpPointer(PointerWarp),
    /// Turn an output's display on or off.
    OutputPower {
        output: String,
        on: bool,
    },
    /// Go to another layout on the keyboards that `selector` names (`*`, `type:keyboard` or an
    /// identifier).
    SwitchLayout {
        selector: String,
        step: LayoutStep,
    },
    /// Send every pointer motion to the shell (at most one per frame) and no pointer event to
    /// clients, until [`Effect::ReleasePointer`] or the last button comes up.
    CapturePointer,
    ReleasePointer,
    /// Send [`Event::Timer`] with `token` after `after_ms`. A token that is set again moves.
    Timer {
        token: u64,
        after_ms: u64,
    },
    /// Suspend or resume the shortcuts inhibitor of the surface with keyboard focus.
    ToggleShortcutsInhibitor,
    /// The cursor to show while the pointer is over the shell's parts: no client has the pointer
    /// then. `None`: it is what is under it again, and that says how it looks.
    CursorShape(Option<CursorShape>),
    /// The engine's half of a text command (IPC `RUN_COMMAND`): ticks, captures, virtual
    /// outputs and the rest that only the engine can answer, and [`ENGINE_DEBUG`] for its part
    /// of a debug dump. The engine answers after the call, with the shell in place again (a
    /// command may send input), in order, each with [`crate::Event::EngineReply`].
    EngineCommand(String),
    /// Tell an app about the shortcuts it asked for ([`crate::Event::ShortcutsAsked`]).
    TellShortcuts(ShortcutNews),
}

/// The [`Effect::EngineCommand`] whose reply is the engine's part of a debug dump (JSON).
pub const ENGINE_DEBUG: &str = "poise_engine_debug";

/// Where [`Effect::WarpPointer`] moves the pointer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PointerWarp {
    /// By this much from where it is (or from the last warp not yet applied).
    Relative {
        dx: f32,
        dy: f32,
    },
    Absolute(Point),
    /// To `to`, where the focus is, unless the pointer is in one of `unless_in` already. Not
    /// while the pointer is in use: a button is down, something is dragged, an app has locked or
    /// confined it, or the session is locked.
    ToFocus {
        to: Point,
        unless_in: [Option<Rect>; 2],
    },
}

/// Cursor shapes the shell may ask for over its own parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorShape {
    Default,
    Pointer,
    Move,
    Grabbing,
    /// The edge between two things side by side.
    ColResize,
    /// The edge between two things above each other.
    RowResize,
    ResizeN,
    ResizeS,
    ResizeE,
    ResizeW,
    ResizeNe,
    ResizeNw,
    ResizeSe,
    ResizeSw,
}

/// The effects of one call, in the order the shell asked for them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Effects(Vec<Effect>);

impl Effects {
    #[must_use]
    pub const fn new() -> Self {
        Self(Vec::new())
    }

    pub fn push(&mut self, effect: Effect) {
        self.0.push(effect);
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[must_use]
    pub fn as_slice(&self) -> &[Effect] {
        &self.0
    }

    /// Take the effects out, leaving none (keeps the capacity: no allocation while idle).
    pub fn drain(&mut self) -> std::vec::Drain<'_, Effect> {
        self.0.drain(..)
    }
}

impl Extend<Effect> for Effects {
    fn extend<T: IntoIterator<Item = Effect>>(&mut self, iter: T) {
        self.0.extend(iter);
    }
}

/// What the shell draws from: the engine's state at the frame, without the scene it draws into.
#[derive(Clone, Copy)]
pub struct Frame<'a> {
    pub world: &'a World,
    /// The windows that a transaction holds ([`Engine::held`]).
    pub held: &'a BTreeSet<WindowId>,
    /// The surface that draws each window ([`Engine::window_surface`]).
    pub surfaces: &'a dyn Fn(WindowId) -> Option<SurfaceId>,
    pub now_ms: u64,
}

impl Frame<'_> {
    #[must_use]
    pub fn window_surface(&self, window: WindowId) -> Option<SurfaceId> {
        (self.surfaces)(window)
    }
}

impl std::fmt::Debug for Frame<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Frame")
            .field("held", &self.held)
            .field("now_ms", &self.now_ms)
            .finish_non_exhaustive()
    }
}

/// A window that the shell shows, live, in something it draws itself ([`Shell::window_views`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShellView {
    /// The node it is drawn in. Nothing of it shows outside of the node's `local_rect`.
    pub host: SceneNodeId,
    /// Tells it from the other views in the same node.
    pub id: u64,
    pub window: WindowId,
    /// The part of the window's content to show; `None` is all of it.
    pub source: Option<Rect>,
    /// Where it shows, from the top left of the node's `local_rect`. It is covered, and what is
    /// too much is cut: a window is never stretched.
    pub to: Rect,
    /// Top left, top right, bottom right, bottom left.
    pub radii: [f32; 4],
}

/// What the engine needs to know about the scene the shell drew last.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Drawn {
    /// A window waits for its first buffer or a layout waits for commits: keep the loop awake.
    pub settling: bool,
    /// Something the shell drew moves by itself: keep drawing frames.
    pub animating: bool,
    /// The shell shows something that decides itself where the pointer goes (an overlay mode):
    /// the engine does not move pointer focus when the scene moves under a still cursor.
    pub overlay: bool,
}

/// A layer surface as the engine sees it, for automation.
#[derive(Debug, Clone, PartialEq)]
pub struct LayerSurfaceInfo {
    pub id: u64,
    pub namespace: String,
    /// `background`, `bottom`, `top` or `overlay`.
    pub layer: String,
    pub output: Option<String>,
    pub rect: Rect,
    /// `top`, `bottom`, `left`, `right`, in that order.
    pub anchor: Vec<String>,
    /// The exclusive zone in pixels; 0 neutral, -1 don't care.
    pub exclusive_zone: i32,
    /// `none`, `exclusive` or `on_demand`.
    pub interactivity: String,
    pub mapped: bool,
}

/// An image in RGBA8, rows top to bottom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// What a window asked for before it mapped.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AskedEarly {
    /// Fullscreen, on that output if it named one.
    pub fullscreen: Option<Option<OutputId>>,
    pub maximised: bool,
}

impl AskedEarly {
    /// The same as requests, which come right after [`Event::WindowOpened`].
    pub fn requests(self) -> impl Iterator<Item = crate::Request> {
        let before_open = true;
        let maximise = (self.maximised).then_some(crate::Request::Maximise { before_open });
        let fullscreen = self.fullscreen.map(|output| crate::Request::Fullscreen {
            output,
            before_open,
        });
        maximise.into_iter().chain(fullscreen)
    }
}

/// The first configure of a window that has not mapped ([`Shell::preview_open`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OpenPreview {
    /// The content size, in logical pixels; 0 lets the app choose.
    pub size: (i32, i32),
    pub states: WindowStates,
    /// The output it will open on, for its scale. `None`: the engine takes the focused one.
    pub output: Option<OutputId>,
}

/// One fd a shell asked the engine's loop to wake for ([`FdWatcher::watch`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WatchToken(pub u64);

/// The engine's loop, for a shell's own fds: while an fd is watched, the loop wakes when it is
/// readable (or writable, when asked) and then calls [`Shell::poll`].
pub trait FdWatcher {
    /// Watch `fd` (the engine keeps its own duplicate) until [`FdWatcher::unwatch`].
    fn watch(&self, fd: BorrowedFd<'_>, writable: bool) -> Option<WatchToken>;
    fn unwatch(&self, token: WatchToken);
}

/// A shared [`FdWatcher`], kept by each of the shell's sockets.
pub type FdWatch = Rc<dyn FdWatcher>;

/// What the engine offers a shell. Only [`Engine::world`], [`Engine::scene`] and
/// [`Engine::now_ms`] are for every shell; the rest are the optional services of contract 1, for
/// shells with automation or IPC.
pub trait Engine {
    fn world(&self) -> &World;
    /// The scene as last drawn: what the user saw.
    fn scene(&self) -> &SceneGraph;
    fn now_ms(&self) -> u64;
    /// The surface that draws `window` in a scene node (`SceneNodeKind::SurfaceInstance`). The
    /// engine adds its subsurfaces and popups.
    fn window_surface(&self, window: WindowId) -> Option<SurfaceId>;

    /// The windows that a transaction holds: a configure is unanswered, and they keep
    /// the rect and the frame they had until the whole layout change applies.
    fn held(&self) -> &BTreeSet<WindowId> {
        empty_windows()
    }
    /// `Err` with a message while the session is locked: capture and injected input are refused
    /// here, whoever asks.
    fn refuse_while_locked(&self, what: &'static str) -> Result<(), String> {
        if self.world().locked() {
            Err(format!("{what} refused: session locked"))
        } else {
            Ok(())
        }
    }
    /// The window's content as the client last drew it, and whether that frame is opaque.
    fn capture_window(&self, _window: WindowId) -> Result<(RgbaImage, bool), String> {
        Err("capture is not offered".to_string())
    }
    /// The size of each window's current buffer, in buffer pixels.
    fn window_buffer_sizes(&self) -> BTreeMap<WindowId, (u32, u32)> {
        BTreeMap::new()
    }
    fn layer_surfaces(&self) -> Vec<LayerSurfaceInfo> {
        Vec::new()
    }
    /// Deliver input to a window as if a person gave it.
    fn inject(
        &mut self,
        _window: WindowId,
        _injection: &Injection,
    ) -> Result<Delivered, InjectRefused> {
        Err(InjectRefused::NoTarget(
            "injected input is not offered".to_string(),
        ))
    }
    /// Do what `fx` asks so far, tell clients the shell's plan and draw the scene: afterwards
    /// clients, [`Engine::world`] and [`Engine::scene`] show what the shell did. For a handler
    /// that reads the result back before it answers (an IPC reply, a capture). A shell that never
    /// calls it gets the same at the end of its call.
    fn settle(&mut self, _shell: &mut dyn Shell, _fx: &mut Effects) {}
    /// Where the shell asks the engine's loop to wake for its own fds (its sockets). `None`
    /// when the engine has no loop (tests).
    fn fd_watch(&self) -> Option<FdWatch> {
        None
    }
    /// The input devices, with what is in force for each.
    fn input_devices(&mut self) -> Vec<InputDeviceInfo> {
        Vec::new()
    }
    /// The windows whose app asks that the screen stay on, also those that nobody sees.
    fn idle_inhibitors(&self) -> BTreeSet<WindowId> {
        BTreeSet::new()
    }
    /// Whether `poise-host` relays the shell's IPC socket: its clients connect to the host,
    /// which keeps them over a live switch and connects here for each. The shell then listens
    /// at [`ipc_relay_socket`] of its IPC socket. Known when [`Shell::start`] runs.
    fn ipc_relayed(&self) -> bool {
        false
    }
}

/// A shell: a WM, a look, bindings, overlays, and whatever IPC it has. See the module docs.
pub trait Shell {
    /// The engine's settings as the shell's config has them now.
    fn engine_config(&self) -> &EngineConfig;
    /// Once, after the engine has its first outputs and before the first frame.
    fn start(&mut self, eng: &mut dyn Engine, fx: &mut Effects);
    /// One event. [`World`] already shows the change.
    fn event(&mut self, eng: &mut dyn Engine, ev: &Event, fx: &mut Effects) -> Handled;
    /// What clients and the keyboard should be told at `now_ms`. Cached while nothing changed.
    fn plan(&mut self, world: &World, now_ms: u64) -> &Plan;
    /// Draw into the scene. `false`: nothing needed drawing.
    fn draw(&mut self, frame: &Frame<'_>, scene: &mut SceneGraph) -> bool;
    /// How the scene is shown besides what was drawn (a mode's clone), unless the session
    /// is locked. The engine sets them each frame; the scene compares.
    fn overrides(&self, _frame: &Frame<'_>) -> Vec<SceneOverride> {
        Vec::new()
    }
    /// The windows that show in nodes of the shell, as last drawn. Those of one node follow each
    /// other, from the bottom up. The engine draws them with the subsurfaces, at the pace of the
    /// screen they are on, and covers private ones in shared pictures, as it does the views of
    /// panels.
    fn window_views(&self) -> &[ShellView] {
        &[]
    }
    /// What the engine needs to know about what was drawn, at `now_ms`.
    fn drawn(&self, scene: &SceneGraph, now_ms: u64) -> Drawn;
    /// A number that changes when what the shell drew of windows changes (mapped, buffers,
    /// subsurfaces): the engine rebuilds the foreign-toplevel list on it. Apart from `drawn`,
    /// which the engine reads on every pointer motion: this one walks every window.
    fn surface_facts(&self, _scene: &SceneGraph) -> u64 {
        0
    }
    /// The first configure of `window`, which is in `world` but has not mapped: what it would
    /// get if it opened now. The shell changes nothing. `None`: the client picks its size.
    fn preview_open(
        &mut self,
        _world: &World,
        _window: WindowId,
        _asked: AskedEarly,
        _now_ms: u64,
    ) -> Option<OpenPreview> {
        None
    }
    /// Where a new window would open now. The engine gives it back in
    /// [`crate::WindowInfo::started_at`] of the window of an app that starts now.
    fn place(&self) -> Option<crate::Place> {
        None
    }
    /// The node a window's popups and subsurfaces attach to: where its content is drawn.
    fn anchor(&self, _window: WindowId) -> Option<SceneNodeId> {
        None
    }
    /// Buffers that the shell still shows after their client replaced them (a cross-fade): the
    /// engine keeps their textures.
    fn retained_buffers(&self) -> Vec<u64> {
        Vec::new()
    }
    /// Read the shell's own sockets. Called once per loop dispatch and when a watched fd is
    /// readable.
    fn poll(&mut self, _eng: &mut dyn Engine, _fx: &mut Effects) {}
    /// Everything needed to carry on after a live switch: a JSON object, whose keys go beside
    /// the engine's in the host's snapshot (so none of `windows`, `next_window_id`,
    /// `xkb_layout`, `pointer`, `outputs_off`, `settings`). Sent to the host after changes.
    fn snapshot(&self) -> Vec<u8>;
    /// Carry on from a snapshot (empty: there is none) when Poise joins the host, before the
    /// windows of the last session come back ([`Event::WindowReturned`]); [`Event::Restored`]
    /// follows once they have.
    fn restore(&mut self, eng: &mut dyn Engine, bytes: &[u8], fx: &mut Effects);
    /// For tests and diagnostics that need the concrete shell.
    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
}

/// The shell that stands in while the real one is out for a call, and before a shell is set.
/// It does nothing; it must never be reached from inside a call to the real shell.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoShell;

impl NoShell {
    /// A boxed `NoShell`. It is zero-sized, so this does not allocate.
    #[must_use]
    pub fn boxed() -> Box<dyn Shell> {
        Box::new(Self)
    }
}

fn empty_plan() -> &'static Plan {
    static PLAN: OnceLock<Plan> = OnceLock::new();
    PLAN.get_or_init(Plan::default)
}

fn empty_windows() -> &'static BTreeSet<WindowId> {
    static WINDOWS: BTreeSet<WindowId> = BTreeSet::new();
    &WINDOWS
}

fn empty_config() -> &'static EngineConfig {
    static CONFIG: OnceLock<EngineConfig> = OnceLock::new();
    CONFIG.get_or_init(EngineConfig::default)
}

impl Shell for NoShell {
    fn engine_config(&self) -> &EngineConfig {
        empty_config()
    }

    fn start(&mut self, _eng: &mut dyn Engine, _fx: &mut Effects) {}

    fn event(&mut self, _eng: &mut dyn Engine, _ev: &Event, _fx: &mut Effects) -> Handled {
        Handled::No
    }

    fn plan(&mut self, _world: &World, _now_ms: u64) -> &Plan {
        empty_plan()
    }

    fn draw(&mut self, _frame: &Frame<'_>, _scene: &mut SceneGraph) -> bool {
        false
    }

    fn drawn(&self, _scene: &SceneGraph, _now_ms: u64) -> Drawn {
        Drawn::default()
    }

    fn snapshot(&self) -> Vec<u8> {
        Vec::new()
    }

    fn restore(&mut self, _eng: &mut dyn Engine, _bytes: &[u8], _fx: &mut Effects) {}

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

/// What a shell is made with: where the engine's sockets for it are.
#[derive(Debug, Clone)]
pub struct ShellArgs {
    /// The Sway IPC socket (`SWAYSOCK`).
    pub ipc_socket: PathBuf,
    /// Where the agents' socket (`POISE_AI_SOCK`) goes, if the shell has one.
    pub ai_socket: PathBuf,
    /// `--ai-socket` was given: the shell has that socket whatever its config says.
    pub ai_socket_asked: bool,
}

impl ShellArgs {
    /// The sockets at `ipc_socket` and `ai_socket`, or for the agents beside the IPC socket
    /// ([`default_ai_socket`]).
    #[must_use]
    pub fn new(ipc_socket: &std::path::Path, ai_socket: Option<&std::path::Path>) -> Self {
        Self {
            ipc_socket: ipc_socket.to_path_buf(),
            ai_socket: ai_socket.map_or_else(|| default_ai_socket(ipc_socket), Into::into),
            ai_socket_asked: ai_socket.is_some(),
        }
    }
}

/// Where a shell listens for IPC when `poise-host` has `ipc_socket` and relays it
/// ([`Engine::ipc_relayed`]).
#[must_use]
pub fn ipc_relay_socket(ipc_socket: &std::path::Path) -> PathBuf {
    let mut path = ipc_socket.as_os_str().to_owned();
    path.push(".poise");
    PathBuf::from(path)
}

/// The agents' socket beside `ipc_socket` when no `--ai-socket` was given (so isolated
/// harnesses in temporary folders never collide): `poise-ai.<id>.sock` beside
/// `sway-ipc.<id>.sock`, so that it stays the same over a live switch.
#[must_use]
pub fn default_ai_socket(ipc_socket: &std::path::Path) -> PathBuf {
    let name = ipc_socket.file_name().and_then(|n| n.to_str());
    if let Some(id) = name.and_then(|n| n.strip_prefix("sway-ipc.")) {
        return ipc_socket.with_file_name(format!("poise-ai.{id}"));
    }
    let parent = ipc_socket
        .parent()
        .unwrap_or_else(|| std::path::Path::new("/tmp"));
    let stem = ipc_socket
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("poise");
    parent.join(format!("{stem}.ai.sock"))
}

/// Makes the shell a Poise process runs: the compositor picks it (`--shell`), the harness hands
/// one in. A live switch makes a new one in each process.
#[derive(Clone)]
pub struct ShellFactory(Arc<MakeShell>);

/// What makes a shell from its arguments ([`ShellFactory`]).
type MakeShell = dyn Fn(&ShellArgs) -> Box<dyn Shell> + Send + Sync;

impl ShellFactory {
    pub fn new(make: impl Fn(&ShellArgs) -> Box<dyn Shell> + Send + Sync + 'static) -> Self {
        Self(Arc::new(make))
    }

    #[must_use]
    pub fn make(&self, args: &ShellArgs) -> Box<dyn Shell> {
        (self.0)(args)
    }
}

/// No shell: nothing is placed or drawn but what the engine draws itself.
impl Default for ShellFactory {
    fn default() -> Self {
        Self::new(|_| NoShell::boxed())
    }
}

impl fmt::Debug for ShellFactory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ShellFactory")
    }
}
