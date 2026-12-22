//! Contract 1, between the engine and a shell. See `docs/ENGINE_AND_SHELL.md`.
//!
//! [`World`] is what the engine knows, [`Event`] what it tells the shell, and [`Plan`] what the
//! shell wants clients and the keyboard to be told. `Effect` and `trait Shell` come in steps 6
//! to 8. Nothing here knows a workspace, a group, a tab or a title bar.

use std::collections::BTreeMap;

mod event;
mod gesture;
pub mod inject;
mod world;

pub use event::{Event, Request};
pub use gesture::{Gesture, GestureKind, GesturePhase};
pub use inject::{Delivered, InjectRefused, Injection, KeyInjection, KeyMotion, PointerInjection};
pub use world::{
    DeviceKind, InputDevice, OutputInfo, Seat, WindowChanges, WindowCommit, WindowInfo, World,
    X11Properties,
};

use poise_math::Size;
use poise_types::{OutputId, WindowId};

/// What the shell wants told to clients, and who has the keyboard.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Plan {
    /// Every open window, also one that is not drawn.
    pub windows: BTreeMap<WindowId, WindowPlan>,
    pub focus: Focus,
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

/// Who gets the keys. Lock, an exclusive layer surface and a popup grab come before this.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Focus {
    Window(WindowId),
    /// An overlay of the shell has them.
    Shell,
    #[default]
    None,
}
