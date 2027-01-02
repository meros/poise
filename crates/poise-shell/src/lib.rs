//! Contract 1, between the engine and a shell. See `docs/internals/ENGINE_AND_SHELL.md`.
//!
//! [`World`] is what the engine knows, [`Event`] what it tells the shell, [`Plan`] what the
//! shell wants clients and the keyboard to be told, [`Effect`] what else it asks of the engine,
//! and [`EngineConfig`] the engine's settings. [`Shell`] is the trait a shell implements, and
//! [`Engine`] the services the engine offers it. Nothing here knows a workspace, a
//! group, a tab or a title bar.

use std::collections::{BTreeMap, BTreeSet};

pub mod config;
mod event;
pub mod gesture;
pub mod inject;
pub mod input;
pub mod input_settings;
mod shell;
mod world;

pub use config::{
    AccelProfile, EngineConfig, InputConfig, LockedBinding, OutputConfig, OutputModeConfig,
    PointerConfig, ShortcutsInhibitorPolicy, TouchpadConfig, WallpaperConfig, XcursorTheme,
    XwaylandMode,
};
pub use event::{Event, InputEvent, Request};
pub use gesture::{Gesture, GestureKind, GesturePhase};
pub use inject::{Delivered, InjectRefused, Injection, KeyInjection, KeyMotion, PointerInjection};
pub use input::{
    Axis, HitTarget, Inhibitor, KeyId, KeyReading, KeyReadings, KeySource, Modifiers, ScrollSource,
    Switch,
};
pub use input_settings::{DeviceSettings, InputChange, InputDeviceInfo, LayoutStep};
pub use poise_scene::HitTag;
pub use poise_types::{AskedShortcut, ShortcutId, ShortcutNews, ShortcutSession, ShortcutState};
pub use shell::{
    AskedEarly, CursorShape, Drawn, ENGINE_DEBUG, Effect, Effects, Engine, FdWatch, FdWatcher,
    Frame, Handled, LayerSurfaceInfo, NoShell, OpenPreview, PointerWarp, RgbaImage, Shell,
    ShellArgs, ShellFactory, ShellView, WatchToken, default_ai_socket, ipc_relay_socket,
};
pub use world::{
    DeviceKind, InputDevice, OutputHead, OutputInfo, Place, Seat, WindowChanges, WindowCommit,
    WindowInfo, World, X11Properties,
};

use poise_math::{Rect, Size};
use poise_types::{LayerEffects, OutputId, Privacy, WindowId, WorkspaceInfo};

/// What the shell wants told to clients, and who has the keyboard.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Plan {
    /// Every open window, also one that is not drawn.
    pub windows: BTreeMap<WindowId, WindowPlan>,
    pub focus: Focus,
    /// Outputs that something fullscreen fills and that stand still (no workspace slides, no
    /// switcher shows them smaller). Their `bottom` and `top` layers hide, but for what asks for
    /// the keyboard, and `adaptive_sync fullscreen` varies the refresh rate.
    pub hidden_panels: BTreeSet<OutputId>,
    /// Outputs where something fullscreen comes or goes: their `bottom` and `top` layers (but
    /// for what asks for the keyboard) are drawn below it.
    pub panels_under: BTreeMap<OutputId, PanelsUnder>,
    /// Materials for layer surfaces, by namespace.
    pub layer_materials: BTreeMap<String, LayerEffects>,
    /// Layer surfaces that are never in a shared picture of the screen (`true`) or always
    /// (`false`), by namespace. The others are left out while their program may show a picture of
    /// a private window.
    pub private_layers: BTreeMap<String, bool>,
    /// The output that new things without one of their own go to (layer surfaces, a drag icon).
    pub focused_output: Option<OutputId>,
    /// Outputs whose display the shell turned off.
    pub outputs_off: BTreeSet<OutputId>,
    /// The workspaces, for bars, in any order. A shell without workspaces has none.
    pub workspaces: Vec<WorkspaceInfo>,
    /// A pointer drags a window (moves or resizes it): the changes it makes are continuous, and
    /// the engine applies them with the next frame instead of holding them for slow clients.
    pub dragging: bool,
    /// Another number after each step of a resize key or command. Such a step is continuous too:
    /// it shows with the next frame, whatever the clients take to draw.
    pub resize_serial: u64,
}

impl Plan {
    /// Whether `other` has the same windows with the same plan at other places, and nothing else
    /// is different: nobody has to be told anything.
    #[must_use]
    pub fn differs_in_frames_only(&self, other: &Self) -> bool {
        // Named one by one, so that a new field is looked at here too.
        let Self {
            windows,
            focus,
            hidden_panels,
            panels_under,
            layer_materials,
            private_layers,
            focused_output,
            outputs_off,
            workspaces,
            dragging,
            resize_serial,
        } = self;
        *focus == other.focus
            && *hidden_panels == other.hidden_panels
            && *panels_under == other.panels_under
            && *layer_materials == other.layer_materials
            && *private_layers == other.private_layers
            && *focused_output == other.focused_output
            && *outputs_off == other.outputs_off
            && *workspaces == other.workspaces
            && *dragging == other.dragging
            && *resize_serial == other.resize_serial
            && windows.len() == other.windows.len()
            && windows.iter().zip(&other.windows).all(|((a, p), (b, q))| {
                a == b
                    && *p
                        == WindowPlan {
                            frame: p.frame,
                            ..*q
                        }
            })
    }
}

/// Panels below something fullscreen that comes or goes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PanelsUnder {
    /// Height in the scene, where it is below that of the layer.
    pub z: i32,
    pub opacity: f32,
    /// What is fullscreen goes away: they take input again.
    pub live: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowPlan {
    pub size: SizeRule,
    /// For scale and `wl_output` while the window is not drawn. `None` without any output.
    pub output: Option<OutputId>,
    pub states: WindowStates,
    pub decoration: Decoration,
    /// `false`: takes no input, and the client may be told it is suspended. Frame callbacks do
    /// not depend on this: they go to every window that is drawn.
    pub live: bool,
    /// The shell bumps it to have a configure sent although size and states stay the same.
    pub serial: u64,
    /// The window's frame in the global space, its decoration included: where it is when it is
    /// drawn. The engine places popups, constraints and captures by it.
    pub frame: Rect,
    /// How much larger or smaller than its size the window rests on screen (1: as it is). Its
    /// client is told a scale to match. Not for a passing view (an overview, a drag, a zoom),
    /// which would have every client draw twice.
    pub shown_scale: f32,
    /// Which pictures of the screen it is kept out of.
    pub private: Privacy,
    /// It keeps the screen awake, as the user has it, whatever its app asks for. Not while the
    /// session is locked: the engine sees to that.
    pub keeps_awake: bool,
}

/// Who decides how large the client's content is, in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SizeRule {
    Exact(Size),
    /// The client picks. `gravity` is the part of the window that stays in place when it does.
    ClientChooses {
        gravity: Gravity,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Gravity {
    #[default]
    TopLeft,
    Top,
    TopRight,
    Left,
    Center,
    Right,
    BottomLeft,
    Bottom,
    BottomRight,
}

/// States that a client is told (`xdg_toplevel.state`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WindowStates {
    /// Edges that touch a neighbour or the edge of the screen.
    pub tiled: Edges,
    pub fullscreen: bool,
    pub maximised: bool,
    /// Its app may ask for that. The client is told with `xdg_toplevel.wm_capabilities`.
    pub can_maximise: bool,
    /// Its app may ask to be minimised. The client is told as for [`Self::can_maximise`].
    pub can_minimise: bool,
    /// Taskbars are told. `xdg_toplevel` has no such state.
    pub minimised: bool,
    pub resizing: bool,
    /// Several windows may be: a dialog can leave its parent active. The keyboard goes to one
    /// place, [`Plan::focus`].
    pub activated: bool,
}

/// Any of the four edges of a rectangle.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Edges {
    pub left: bool,
    pub right: bool,
    pub top: bool,
    pub bottom: bool,
}

impl Edges {
    pub const NONE: Self = Self::all(false);
    pub const ALL: Self = Self::all(true);

    const fn all(on: bool) -> Self {
        Self {
            left: on,
            right: on,
            top: on,
            bottom: on,
        }
    }
}

/// Who draws the frame around a window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Decoration {
    #[default]
    Server,
    Client,
}

/// What an app asked for with `xdg-decoration`, or KDE's `server-decoration`. An X11 window has what xwayland-satellite asks
/// for it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DecorationWish {
    /// It never asks: it has no decoration object. Such an app draws its own bar, or has none.
    #[default]
    None,
    /// It has a decoration object and leaves the choice open.
    Open,
    Server,
    Client,
}

impl DecorationWish {
    /// Who draws the frame. Only the wish counts, never the place of the window, so nothing
    /// changes under an app that runs.
    #[must_use]
    pub const fn answer(self) -> Decoration {
        match self {
            Self::Client => Decoration::Client,
            Self::None | Self::Open | Self::Server => Decoration::Server,
        }
    }

    /// The app leaves its title bar to the compositor.
    #[must_use]
    pub const fn wants_bar(self) -> bool {
        matches!(self, Self::Open | Self::Server)
    }
}

/// Who gets the keys. Lock, an exclusive layer surface and a popup grab come before this.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Focus {
    Window(WindowId),
    /// An overlay of the shell has them.
    Shell,
    #[default]
    None,
}
