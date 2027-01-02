//! What the engine tells the shell, inline in the protocol handler that saw it, after
//! [`crate::World`] already shows the change.
//!
//! Windows, client requests and outputs since step 5; keys, the pointer, gestures, switches,
//! devices, timers, frames and the lock since step 8. While the session is locked no key and no
//! pointer event on the lock surface reaches the shell: the engine matches the locked bindings
//! itself and sends only [`Event::LockedBinding`].

use poise_math::Point;
use poise_types::{OutputId, WindowId, WorkspaceKey};

use crate::input::{Axis, HitTarget, KeyId, KeyReadings, Modifiers, Switch};
use crate::input_settings::InputDeviceInfo;
use crate::{AskedShortcut, Edges, OutputInfo, ShortcutSession, WindowChanges, WindowInfo};

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// At the window's initial commit, so its title, app id and parent are known. The window has
    /// its id already.
    WindowOpened {
        window: WindowId,
    },
    /// A window the last Poise had came back after a live switch: it goes where the restored
    /// session ([`crate::Shell::restore`]) put it. A shell that kept nothing opens it.
    WindowReturned {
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
        /// The shortcuts inhibitor of the surface with keyboard focus. The shell toggles it with
        /// `Effect::ToggleShortcutsInhibitor`.
        inhibitor: crate::Inhibitor,
        /// It comes from a keyboard of the session, not from a client's virtual keyboard or a
        /// command. What only the owner may do takes no other key.
        from_device: bool,
        /// The session has gone away (a VT switch, suspend) and nobody sees where input goes:
        /// the client never gets the key, and only a VT switch should run.
        held: bool,
    },
    /// A client's virtual keyboard says that other modifiers are down, which it does without a key
    /// ([`crate::World::modifiers`]). Never sent while the session is locked.
    ModifiersChanged,
    /// The pointer moved. `hit` is what is under it in the scene as last drawn.
    ///
    /// While the shell holds the pointer (`Effect::CapturePointer`) this comes once a frame at
    /// most, right before the frame is drawn, with the newest place and no `hit`: what follows
    /// the pointer is then shown exactly where the cursor of that frame is, and a mouse that
    /// reports 1000 times a second costs one step per frame. Any other event of the shell is
    /// preceded by the motion that came before it.
    ///
    /// `to_focus`: no mouse moved, the pointer went where the focus is
    /// ([`crate::PointerWarp::ToFocus`]). The focus must not follow it.
    PointerMotion {
        at: Point,
        hit: Option<HitTarget>,
        time_ms: u32,
        to_focus: bool,
    },
    /// A button (evdev code) went down or up. `Handled::Yes` on the press keeps the press and its
    /// release from clients. `from_device`: of a real mouse, not of a client or a command.
    PointerButton {
        button: u32,
        pressed: bool,
        at: Point,
        hit: Option<HitTarget>,
        modifiers: Modifiers,
        time_ms: u32,
        from_device: bool,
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
    /// Something about an input device changed: [`crate::Engine::input_devices`] shows it already.
    InputChanged {
        change: InputEvent,
        device: Box<InputDeviceInfo>,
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
    /// On release it comes for the binding the press used and, if one is bound to the release,
    /// for that one. While `held` (see [`Event::Key`]) only a VT switch should run.
    LockedBinding {
        binding: usize,
        pressed: bool,
        held: bool,
    },
    /// A layer surface (a panel, a launcher, a lock screen's background) appeared. `layer` is
    /// `background`, `bottom`, `top` or `overlay`.
    LayerOpened {
        id: u64,
        namespace: String,
        layer: String,
    },
    LayerClosed {
        id: u64,
        namespace: String,
    },
    /// Windows that showed new content since the last time, for automation that waits for it.
    /// Comes before [`crate::Shell::poll`].
    ContentChanged(Vec<WindowId>),
    /// The engine presented a frame that took `frame_us` to draw, scanning a client buffer out
    /// directly or not.
    Presented {
        frame_us: u64,
        direct_scanout: bool,
    },
    /// A program asks that the display of `output` go on or off. A shell that does so says it in
    /// [`crate::Plan::outputs_off`], and with [`crate::Effect::OutputPower`].
    OutputPowerAsked {
        output: OutputId,
        on: bool,
    },
    /// The display of `output` took a power change or refused it (`power`: it is lit): what
    /// the shell reports may need correcting.
    OutputPowered {
        output: OutputId,
        power: bool,
    },
    /// After a live switch, the apps of the last session are back or have gone: what the
    /// restored session ([`crate::Shell::restore`]) holds that did not come back is gone.
    Restored,
    /// After a crash or a hang the outputs stay out of HDR, although it is asked for, because it may
    /// be why. `false`: it is asked for again (a reload, a command), or it was never held.
    /// Comes after [`Event::Restored`]. The shell tells the user.
    HdrHeldOff(bool),
    /// The engine's reply to the oldest [`crate::Effect::EngineCommand`] not yet answered:
    /// `None` when the command is not the engine's.
    EngineReply(Option<String>),
    /// An app asks for shortcuts that work without focus. `app` is its app id, as the portal knows
    /// it; it can be empty. `Handled::Yes`: the shell answers now or later, with
    /// [`crate::Effect::TellShortcuts`]. After a live switch every app asks again.
    ShortcutsAsked {
        session: ShortcutSession,
        app: String,
        shortcuts: Vec<AskedShortcut>,
    },
    /// A bar asks that `workspace` be shown. It can be gone.
    WorkspaceAsked {
        workspace: WorkspaceKey,
    },
    /// The app gave these shortcuts back, or went away.
    ShortcutsGone {
        session: ShortcutSession,
    },
}

/// What [`Event::InputChanged`] tells, as sway's `input` event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputEvent {
    Added,
    Removed,
    Keymap,
    Layout,
    Settings,
}

impl InputEvent {
    /// The word in sway's event.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Removed => "removed",
            Self::Keymap => "xkb_keymap",
            Self::Layout => "xkb_layout",
            Self::Settings => "libinput_config",
        }
    }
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
    /// `before_open`: as for [`Self::Fullscreen`].
    Maximise {
        before_open: bool,
    },
    Unmaximise,
    Minimise,
    /// A taskbar asks that a minimised window come back.
    Unminimise,
    /// An interactive move or resize with the pointer (`edges` are the ones that move).
    Move,
    Resize {
        edges: Edges,
    },
    /// The app drags something, and the window goes with the pointer (xdg-toplevel-drag). The app
    /// goes on with its drag below, so the shell must not capture the pointer, and
    /// [`Event::PointerMotion`] comes as if it had. `held`: the point of the content that the
    /// pointer has it by. A window that opens so has [`crate::WindowInfo::carried`] as well, and
    /// this follows its [`Event::WindowOpened`].
    Carry {
        held: Point,
    },
    /// That is over: the window was let go where it is, or else the drag was given up.
    CarryEnd {
        dropped: bool,
    },
    /// The client asks that the window come forward (xdg-activation). `by_user`: a key, a click,
    /// a touch or the pen stands behind it; else the client only wants attention.
    Activate {
        by_user: bool,
    },
    /// Another program (a taskbar, through foreign toplevel management) asks that the window get
    /// the focus.
    Focus,
    WindowMenu {
        at: Point,
    },
}
