//! What the host hears of the apps. An enum for each area, all of them in [`ClientEvent`].

use std::os::fd::{AsRawFd as _, OwnedFd};

use cursor_icon::CursorIcon;
use poise_math::Rect;
use poise_types::{AskedShortcut, LayerPlane, OutputId, ShortcutSession, SurfaceId, WindowId};
use wayland_server::Client;
use wayland_server::protocol::wl_buffer::WlBuffer;

use crate::{
    CaptureId, CaptureSource, ClientId, HeadWish, ImageId, KeyModifiers, KeyboardId, LayoutId,
    PictureId, PictureWhen, Positioner, Sandbox, Scroll, Serial, Token, ToplevelAct, WindowWish,
};

/// Something an app did.
#[derive(Debug, PartialEq)]
pub enum ClientEvent {
    Surface(SurfaceEvent),
    Shell(ShellEvent),
    Input(InputEvent),
    Cursor(CursorWish),
    Toplevel(ToplevelEvent),
    Popup(PopupEvent),
    Layer(LayerEvent),
    Lock(LockEvent),
    Drag(DragEvent),
    Sandbox(SandboxEvent),
    Screen(ScreenEvent),
    Capture(CaptureEvent),
}

/// Of surfaces, whatever they are.
#[derive(Debug, PartialEq, Eq)]
pub enum SurfaceEvent {
    /// An app wants to know how large `surface` should draw, and was told what was known. The answer
    /// is [`Clients::set_scale`](crate::Clients::set_scale), or nothing while nobody can say.
    ScaleAsked { surface: SurfaceId },
    /// An app wants to know which colours `surface` would best be drawn in. The answer is
    /// [`Clients::prefer_colors`](crate::Clients::prefer_colors).
    ColorsAsked { surface: SurfaceId, image: ImageId },
    /// There are others that keep the screen awake than before:
    /// [`Clients::idle_inhibitors`](crate::Clients::idle_inhibitors).
    InhibitorsChanged,
}

impl From<SurfaceEvent> for ClientEvent {
    fn from(event: SurfaceEvent) -> Self {
        Self::Surface(event)
    }
}

/// Of windows, and who comes to the front.
#[derive(Debug, PartialEq, Eq)]
pub enum ShellEvent {
    /// `client` made a token, and was told it. Whether anybody may come forward with it is for
    /// the host to say, as is how long it counts.
    TokenMade {
        token: Token,
        client: ClientId,
        /// What the user did in the app, if it names that: a key, a button, the keyboard's focus.
        serial: Option<Serial>,
    },
    /// An app asks that `surface` come forward. `token` is the word that it gave: it can be one
    /// that was used before, that somebody made up, or that another app got.
    Activate { surface: SurfaceId, token: Token },
    /// A task bar asks something of `window`, which is one that it was shown.
    WindowWished { window: WindowId, wish: WindowWish },
    /// An app asks for shortcuts that work without focus. `app` is its app id, as the portal knows it;
    /// it can be empty. The answer is [`Clients::tell_shortcuts`](crate::Clients::tell_shortcuts),
    /// now or later.
    ShortcutsAsked {
        session: ShortcutSession,
        app: String,
        shortcuts: Vec<AskedShortcut>,
    },
    /// The app gave the shortcuts of `session` back, or is gone. Only for one that was asked for and
    /// that is not closed.
    ShortcutsGone { session: ShortcutSession },
}

impl From<ShellEvent> for ClientEvent {
    fn from(event: ShellEvent) -> Self {
        Self::Shell(event)
    }
}

/// Of apps that move the pointer, such as one that shares the screen, or want its keys. Each time is as the
/// app says.
#[derive(Debug, PartialEq)]
pub enum InputEvent {
    PointerMoved {
        dx: f64,
        dy: f64,
        time_ms: u32,
    },
    /// The pointer is to be at this place of `screen`, or of all screens together: from 0 to 1 over
    /// its width and its height. The screen can be gone.
    PointerPlaced {
        x: f64,
        y: f64,
        screen: Option<OutputId>,
        time_ms: u32,
    },
    PointerButton {
        /// As in the kernel's `input-event-codes.h`.
        button: u32,
        pressed: bool,
        time_ms: u32,
    },
    PointerScrolled(Scroll),
    /// The app of a surface wants the shortcuts of the desktop while it has the keyboard
    /// ([`Clients::give_shortcuts`](crate::Clients::give_shortcuts)).
    ShortcutsWanted(SurfaceId),
    /// It does so no more, or is gone.
    ShortcutsGivenBack(SurfaceId),
    /// The text cursor is somewhere else ([`Clients::text_cursor`](crate::Clients::text_cursor)). It can
    /// also move with the keyboard, which the host says itself.
    TextCursorMoved,
    /// A surface shows what the input method has to choose from
    /// ([`Clients::choosers`](crate::Clients::choosers)).
    ChooserOpened(SurfaceId),
    /// It does so no more. The surface can be gone.
    ChooserClosed(SurfaceId),
    /// An app types on a keyboard of its own, which has this keymap. The answer is
    /// [`Clients::set_keymap`](crate::Clients::set_keymap), or nothing if it is none. Without one the app may
    /// not type.
    VirtualKeymap {
        keyboard: KeyboardId,
        keymap: String,
    },
    /// A key of it, by the kernel's code. For the app that is to get it: [`Clients::key`](crate::Clients::key).
    VirtualKey {
        keyboard: KeyboardId,
        key: u32,
        pressed: bool,
        time_ms: u32,
    },
    /// The same with [`Clients::modifiers`](crate::Clients::modifiers).
    VirtualModifiers {
        keyboard: KeyboardId,
        modifiers: KeyModifiers,
    },
    /// It is gone. The app with the keyboard has heard that what it held came up.
    VirtualKeyboardGone(KeyboardId),
}

impl From<InputEvent> for ClientEvent {
    fn from(event: InputEvent) -> Self {
        Self::Input(event)
    }
}

/// An app says how the pointer or a pen looks over it.
#[derive(Debug, PartialEq, Eq)]
pub struct CursorWish {
    pub of: CursorOf,
    pub look: CursorLook,
}

#[derive(Debug, PartialEq, Eq)]
pub enum CursorOf {
    /// `serial` should be of when it came over `app`. Until #290, where the pointer comes here too, it is for
    /// the host to say whether `app` has it.
    Pointer { app: ClientId, serial: u32 },
    /// The app has it.
    Pen,
}

#[derive(Debug, PartialEq, Eq)]
pub enum CursorLook {
    Hidden,
    /// Which picture shows it is for the host to choose.
    Named(CursorIcon),
    /// `hotspot` is what points, from the corner of `surface`.
    Surface {
        surface: SurfaceId,
        hotspot: (i32, i32),
    },
}

impl From<CursorWish> for ClientEvent {
    fn from(wish: CursorWish) -> Self {
        Self::Cursor(wish)
    }
}

/// Of drag and drop.
#[derive(Debug, PartialEq, Eq)]
pub enum DragEvent {
    /// An app wants to drag something, which `icon` shows. `serial`: for the press of a button that is
    /// still down. The answer is [`Clients::begin_drag`](crate::Clients::begin_drag) or
    /// [`Clients::refuse_drag`](crate::Clients::refuse_drag).
    Asked {
        serial: u32,
        icon: Option<SurfaceId>,
    },
    /// What is dragged is gone, and so may its app be. The drag runs until the host ends it.
    SourceGone,
    /// `surface` is to go with a drag, which may not have begun yet: [`Clients::dragged_window`]. If it is
    /// a window already, the host says so: [`Clients::dragged_window_shows`].
    ///
    /// [`Clients::dragged_window`]: crate::Clients::dragged_window
    /// [`Clients::dragged_window_shows`]: crate::Clients::dragged_window_shows
    WindowAttached { surface: SurfaceId },
}

impl From<DragEvent> for ClientEvent {
    fn from(event: DragEvent) -> Self {
        Self::Drag(event)
    }
}

/// Of windows one by one.
#[derive(Debug, PartialEq, Eq)]
pub enum ToplevelEvent {
    /// `surface` is a window now. It shows nothing yet.
    Opened { surface: SurfaceId },
    Did {
        surface: SurfaceId,
        act: ToplevelAct,
    },
    /// `surface` is no window any more, or is gone.
    Closed { surface: SurfaceId },
    /// `client` answered whether it is still there.
    Ponged { client: ClientId },
}

impl From<ToplevelEvent> for ClientEvent {
    fn from(event: ToplevelEvent) -> Self {
        Self::Toplevel(event)
    }
}

/// Of menus, tooltips and the like.
#[derive(Debug, PartialEq, Eq)]
pub enum PopupEvent {
    Opened {
        surface: SurfaceId,
        /// The window, menu or panel that it hangs from. `None`: a panel will say that it is its
        /// own ([`LayerEvent::Popup`]).
        parent: Option<SurfaceId>,
        rules: Positioner,
    },
    /// It wants the keyboard, and to go when the user presses somewhere else.
    Grabbed { surface: SurfaceId },
    /// It wants another place. The app hears `token` with the answer.
    Moved {
        surface: SurfaceId,
        rules: Positioner,
        token: u32,
    },
    /// `surface` is no menu any more, or is gone.
    Closed { surface: SurfaceId },
}

impl From<PopupEvent> for ClientEvent {
    fn from(event: PopupEvent) -> Self {
        Self::Popup(event)
    }
}

/// Of panels: bars, wallpapers, launchers, notifications.
#[derive(Debug, PartialEq, Eq)]
pub enum LayerEvent {
    /// `surface` is a panel now. Its place follows from
    /// [`Clients::layer_wish`](crate::Clients::layer_wish), and the answer is
    /// [`Clients::resize_layer`](crate::Clients::resize_layer).
    Opened {
        surface: SurfaceId,
        /// The one that it named, if that is still there.
        screen: Option<OutputId>,
        layer: LayerPlane,
        namespace: String,
    },
    /// `popup` belongs to the panel `parent`.
    Popup { parent: SurfaceId, popup: SurfaceId },
    /// `surface` is no panel any more, or is gone.
    Closed { surface: SurfaceId },
}

impl From<LayerEvent> for ClientEvent {
    fn from(event: LayerEvent) -> Self {
        Self::Layer(event)
    }
}

/// Of the lock screen.
#[derive(Debug, PartialEq, Eq)]
pub enum LockEvent {
    /// The session is locked now ([`Clients::is_locked`](crate::Clients::is_locked)). Whoever asked
    /// waits for [`Clients::screens_covered`](crate::Clients::screens_covered), if
    /// [`Clients::lock_waits`](crate::Clients::lock_waits).
    Asked {
        /// It was not locked before. Otherwise this is the next lock screen after one that has gone.
        was_open: bool,
    },
    /// `surface` shows the lock on `screen`. The answer is its size,
    /// [`Clients::resize_lock_surface`](crate::Clients::resize_lock_surface).
    Surface {
        surface: SurfaceId,
        /// `None`: the screen has gone, and the app may not know yet.
        screen: Option<OutputId>,
    },
    /// `surface` shows no lock any more, or is gone. The session is as locked as before.
    SurfaceGone { surface: SurfaceId },
    /// The session is open.
    Unlocked,
}

impl From<LockEvent> for ClientEvent {
    fn from(event: LockEvent) -> Self {
        Self::Lock(event)
    }
}

/// Of the screens.
#[derive(Debug, PartialEq)]
pub enum ScreenEvent {
    /// An app asks for another layout, or whether it would work (`test_only`). The answer is
    /// [`Clients::finish_layout`](crate::Clients::finish_layout).
    LayoutAsked {
        layout: LayoutId,
        /// What it saw: [`Clients::heads_serial`](crate::Clients::heads_serial) at that time.
        serial: u32,
        test_only: bool,
        /// By name, in the order in which they were said. `None`: the head is to go off.
        heads: Vec<(String, Option<HeadWish>)>,
    },
    /// An app wants these ramps on `screen`: red, green and blue, one after the other. `None`: it has
    /// gone, and the screen is as without it.
    Gamma {
        screen: OutputId,
        table: Option<Vec<u16>>,
    },
    /// An app wants `screen` on or off. It hears of the change when the screen is so:
    /// [`ScreenInfo::lit`](crate::ScreenInfo::lit).
    PowerAsked { screen: OutputId, on: bool },
}

impl From<ScreenEvent> for ClientEvent {
    fn from(event: ScreenEvent) -> Self {
        Self::Screen(event)
    }
}

/// Of pictures that apps take.
#[derive(Debug, PartialEq)]
pub enum CaptureEvent {
    /// `client` is going to take pictures of `source`. The answer is how large they are,
    /// [`Clients::set_capture_size`](crate::Clients::set_capture_size), or
    /// [`Clients::end_capture`](crate::Clients::end_capture).
    Started {
        capture: CaptureId,
        client: Client,
        source: CaptureSource,
        /// Only this part of the screen, from its corner. It can be outside.
        part: Option<Rect>,
        /// With the pointer.
        pointer: bool,
        /// A session: it takes pictures one after the other. Otherwise it takes one.
        follows: bool,
    },
    /// A picture is wanted in `buffer`, which nobody has looked at. The answer is
    /// [`Clients::picture_ready`](crate::Clients::picture_ready) or
    /// [`Clients::picture_failed`](crate::Clients::picture_failed), when it is time for it.
    PictureAsked {
        capture: CaptureId,
        picture: PictureId,
        /// Until #291, where the buffers come here too.
        buffer: WlBuffer,
        when: PictureWhen,
    },
    /// The app waits for `picture` no more.
    PictureGivenUp { picture: PictureId },
    /// The app takes no more pictures of `capture`, and a session has to answer those that it still
    /// waits for.
    Ended { capture: CaptureId },
}

impl From<CaptureEvent> for ClientEvent {
    fn from(event: CaptureEvent) -> Self {
        Self::Capture(event)
    }
}

/// Of apps that connect in a way of their own.
#[derive(Debug, PartialEq, Eq)]
pub enum SandboxEvent {
    /// Who connects to `listener` from now on is in `sandbox`. It is over when `end` can be read or is
    /// closed at the other side.
    Opened {
        listener: Handed,
        end: Handed,
        sandbox: Sandbox,
    },
}

impl From<SandboxEvent> for ClientEvent {
    fn from(event: SandboxEvent) -> Self {
        Self::Sandbox(event)
    }
}

/// A file that an app handed over. Nobody looked at it: it can be of any kind.
///
/// Two are equal when they are the same open file of this process.
#[derive(Debug)]
pub struct Handed(pub OwnedFd);

impl PartialEq for Handed {
    fn eq(&self, other: &Self) -> bool {
        self.0.as_raw_fd() == other.0.as_raw_fd()
    }
}

impl Eq for Handed {}
