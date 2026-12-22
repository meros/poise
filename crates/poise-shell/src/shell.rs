//! `trait Shell` and `trait Engine`: the two sides of contract 1 (`docs/ENGINE_AND_SHELL.md`,
//! Step 8).
//!
//! The engine owns a `Box<dyn Shell>`. For each call it swaps in [`NoShell`] (zero-sized, so no
//! allocation) and passes itself as `&mut dyn Engine`: the shell gets the engine's services, and
//! it cannot call back into itself through them.

use std::any::Any;
use std::collections::BTreeMap;
use std::os::fd::RawFd;
use std::sync::OnceLock;

use poise_math::{Point, Rect};
use poise_scene::{SceneGraph, SceneNodeId, SurfaceId};
use poise_types::{OutputDirective, Wallpaper, WindowId};

use crate::config::EngineConfig;
use crate::inject::{Delivered, InjectRefused, Injection};
use crate::{Event, Plan, World};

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
    /// Something the shell draws changed: call [`Shell::draw`] for the next frame.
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
    /// The cursor to show while the pointer is over the shell's parts (`None`: the client's).
    CursorShape(Option<CursorShape>),
}

/// Where [`Effect::WarpPointer`] moves the pointer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PointerWarp {
    /// By this much from where it is (or from the last warp not yet applied).
    Relative {
        dx: f32,
        dy: f32,
    },
    Absolute(Point),
}

/// Cursor shapes the shell may ask for over its own parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorShape {
    Default,
    Pointer,
    Move,
    Grabbing,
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

/// What the engine needs to know about the scene the shell drew last.
#[derive(Debug, Clone, Copy, Default)]
pub struct Drawn<'a> {
    /// Where each window's popups attach: its anchor node.
    pub anchors: Option<&'a BTreeMap<WindowId, SceneNodeId>>,
    /// Buffers that a cross-fade still shows after the client replaced them.
    pub retained_buffers: &'a [u64],
    /// A window waits for its first buffer or a layout waits for commits: keep the loop awake.
    pub settling: bool,
    /// Something the shell drew moves by itself: keep drawing frames.
    pub animating: bool,
    /// A number that changes when what the shell drew of windows changes (mapped, buffers,
    /// subsurfaces): the engine rebuilds the foreign-toplevel list on it.
    pub surface_facts: u64,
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

    /// The window's frame is frozen: a configure is unanswered and the old buffer still shows.
    fn frozen(&self, _window: WindowId) -> bool {
        false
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
    /// The engine's half of a text command (IPC `RUN_COMMAND`): ticks, captures, virtual
    /// outputs and the rest that only the engine can answer. `None`: not the engine's.
    fn engine_command(&mut self, _command: &str) -> Option<String> {
        None
    }
    /// The engine's part of a debug dump.
    fn engine_debug(&mut self) -> serde_json::Value {
        serde_json::Value::Null
    }
    /// Wake the loop and call [`Shell::poll`] whenever `fd` is readable. The shell keeps the fd
    /// open as long as it wants that.
    fn watch_fd(&mut self, _fd: RawFd) {}
    /// Stop watching `fd`.
    fn unwatch_fd(&mut self, _fd: RawFd) {}
    /// Names of the keyboard layouts (XKB), in order.
    fn keyboard_layouts(&self) -> Vec<String> {
        Vec::new()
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
    /// What clients and the keyboard should be told. Cached while nothing changed.
    fn plan(&mut self, world: &World) -> &Plan;
    /// Draw into the scene. `false`: nothing needed drawing.
    fn draw(&mut self, eng: &dyn Engine, scene: &mut SceneGraph, now_ms: u64) -> bool;
    /// What the engine needs to know about what was drawn.
    fn drawn(&self) -> Drawn<'_>;
    /// Read the shell's own sockets. Called once per loop dispatch and when a watched fd is
    /// readable.
    fn poll(&mut self, _eng: &mut dyn Engine, _fx: &mut Effects) {}
    /// Everything needed to carry on after a live switch. Sent to the host after changes.
    fn snapshot(&self) -> Vec<u8>;
    /// Carry on from a snapshot, after the engine replayed its windows and before any event.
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

    fn plan(&mut self, _world: &World) -> &Plan {
        empty_plan()
    }

    fn draw(&mut self, _eng: &dyn Engine, _scene: &mut SceneGraph, _now_ms: u64) -> bool {
        false
    }

    fn drawn(&self) -> Drawn<'_> {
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
