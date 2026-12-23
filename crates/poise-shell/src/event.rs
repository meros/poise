//! What the engine tells the shell, inline in the protocol handler that saw it, after
//! [`crate::World`] already shows the change.
//!
//! Windows, client requests and outputs since step 5; keys, the pointer, gestures, switches,
//! devices, timers, frames and the lock since step 8. While the session is locked no key and no
//! pointer event on the lock surface reaches the shell: the engine matches the locked bindings
//! itself and sends only [`Event::LockedBinding`].

use poise_math::Point;
use poise_types::{OutputId, WindowId};

use crate::input::{Axis, HitTarget, KeyId, KeyReadings, Modifiers, Switch};
use crate::{Edges, OutputInfo, WindowChanges, WindowInfo};

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// At the window's initial commit, so its title, app id and parent are known. The window has
    /// its id already.
    WindowOpened {
        window: WindowId,
    },
    WindowChanged {
        window: WindowId,
        changes: WindowChanges,
    },
    /// `World` no longer has the window; this is its last state.
    WindowClosed {
        window: WindowId,
        last: Box<WindowInfo>,
    },
    /// The client asked for something. The shell decides; the engine answers the client with a
    /// configure either way.
    Request {
        window: WindowId,
        request: Request,
    },
    OutputAdded {
        output: OutputId,
    },
    OutputChanged {
        output: OutputId,
    },
    OutputRemoved {
        output: OutputId,
        last: Box<OutputInfo>,
        /// Turned off (config or output management), not unplugged: it lights again when it
        /// comes back.
        disabled: bool,
    },
    /// What displays offer, or which are connected but off, changed in `World`
    /// ([`crate::World::output_head`], [`crate::World::disabled_outputs`]).
    OutputHeadsChanged,
    /// A key went down or up. Never sent while the session is locked. `Handled::Yes` keeps it
    /// (and its release) from the client.
    Key {
        key: KeyId,
        readings: KeyReadings,
        pressed: bool,
        time_ms: u32,
        /// The surface with keyboard focus inhibits shortcuts (and the policy honours it).
        inhibited: bool,
    },
    /// The pointer moved. `hit` is what is under it in the scene as last drawn.
    PointerMotion {
        at: Point,
        hit: Option<HitTarget>,
        time_ms: u32,
    },
    /// A button (evdev code) went down or up. `Handled::Yes` on the press keeps the press and its
    /// release from clients.
    PointerButton {
        button: u32,
        pressed: bool,
        at: Point,
        hit: Option<HitTarget>,
        modifiers: Modifiers,
        time_ms: u32,
    },
    /// A scroll. `Handled::Yes` keeps it from the client.
    PointerAxis {
        axis: Axis,
        at: Point,
        hit: Option<HitTarget>,
        modifiers: Modifiers,
        time_ms: u32,
    },
    /// A touchpad gesture. `Handled::Yes` at its begin claims the whole gesture; the engine ends
    /// a claimed gesture with `cancelled` on a lock or VT switch.
    Gesture(crate::gesture::Gesture),
    /// A hardware switch changed. Also sent while locked: lid bindings work behind the lock.
    Switch {
        switch: Switch,
        on: bool,
    },
    /// An input device came or went; [`crate::World::devices`] already shows it.
    DeviceAdded {
        name: String,
    },
    DeviceRemoved {
        name: String,
    },
    /// A timer the shell set with `Effect::Timer` is due.
    Timer(u64),
    /// An output showed a frame.
    Frame {
        output: OutputId,
        time_ms: u32,
    },
    /// The session was locked or unlocked; [`crate::World::locked`] says which.
    LockChanged,
    /// A binding of `EngineConfig::locked_bindings` (by index) was used while locked.
    LockedBinding {
        binding: usize,
        pressed: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Request {
    /// `output` is the one the client named, if any. `before_open`: the client asked before its
    /// initial commit, and the request arrives right after [`Event::WindowOpened`].
    Fullscreen {
        output: Option<OutputId>,
        before_open: bool,
    },
    Unfullscreen,
    Maximise,
    Unmaximise,
    Minimise,
    /// An interactive move or resize with the pointer (`edges` are the ones that move).
    Move,
    Resize {
        edges: Edges,
    },
    Activate,
    WindowMenu {
        at: Point,
    },
}
