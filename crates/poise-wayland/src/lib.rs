//! Speaks Wayland with the apps: every protocol object and its state.
//!
//! ```text
//!   app ── request ──► Clients ── ClientEvent ──► host (Poise, or the host of the tests)
//!   app ◄── event ──── Clients ◄── command ────── host
//! ```
//!
//! [`Clients`] is all of it, [`ClientHost`] is who has one, and [`ClientEvent`] is what the host
//! hears. The crate knows nothing of windows on screen, of the shell or of drawing.
//!
//! # The rules
//!
//! 1. **An event is sent where the request is read,** after the borrow of [`Clients`] has ended. So
//!    the host sees the requests of an app in their order, and each finds what the one before it
//!    did. The object that a request makes is there before the event.
//! 2. **A command never sends an event to the host.** What the host has to know of it is what the
//!    command returns. So no handler runs inside another by surprise. A command may be called
//!    while an event is handled: that is how a question of an app is answered.
//! 3. **Values are owned and plain.** A surface is a [`SurfaceId`](poise_types::SurfaceId). No
//!    protocol object leaves the crate. What still does is marked with the issue that ends it: #290, #291, #292.
//! 4. **There is no clock and no loop here.** The host has both: it tells the time, asks when something
//!    is due next, and then asks for that.
//! 5. **State that changes is in [`Clients`],** as plain fields: Wayland is read on one thread. The
//!    data of an object holds only what stays the same as long as it lives. What belongs to a surface
//!    is in its record in `surfaces.rs`, and goes with the surface. What an app says of one counts from
//!    its next commit on: that is a field of [`Said`].
//! 6. **An end is told once,** whether the app destroyed the object or is gone itself.
//! 7. **The half of a protocol that is not Wayland** (a table, a state machine) is a file of its
//!    own that names no protocol object, with its tests in it. Its first lines say `Pure: names no Wayland
//!    type.`, and `dev/check-pure-files.py` holds it to that.
//!
//! 8. **A protocol keeps to itself.** The fields of its state are private, and others use its methods. It may
//!    ask the core: surfaces, screens, and who is on the way back (`comeback.rs`). The core names no
//!    protocol. What it has to tell them, such as a screen that is gone, goes through [`Clients`].
//!
//! # To add a protocol
//!
//! - Its file: the names of its objects (`mod wire`), an [`Interface`](dispatch::Interface) for each kind of
//!   them, and its state. The data of an object is any type of the file: [`Of`](dispatch::Of) wraps it. A
//!   [`Global`](dispatch::Global) says who may see it (`AUDIENCE`) and what an app hears when it binds
//!   (`bound`).
//! - Its line in the list of `protocols.rs`. From there come its field in [`Clients`], its [`Offer`], and what
//!   `poise-host` lets through.
//! - Its events in [`event`].
//!
//! The host calls [`delegate!`] once, names what it [offers](Offer), and needs no other change for it.

mod activation;
mod alpha_modifier;
mod background_effect;
mod capture;
mod clients;
mod color_management;
mod color_representation;
mod comeback;
mod content_type;
mod cursor_shape;
#[doc(hidden)]
pub mod dispatch;
mod effect_shape;
pub mod event;
mod fractional_scale;
mod gamma_control;
mod global_shortcuts;
mod idle_inhibit;
mod idle_notify;
mod lock;
mod output_management;
mod output_power;
mod own;
mod presentation;
mod protocols;
mod region;
mod said;
mod screens;
mod seat;
mod security_context;
mod selection;
mod serial;
mod shell;
mod shortcuts_inhibit;
mod surface;
mod surfaces;
mod tearing_control;
mod virtual_pointer;
mod window_control;
mod window_list;
mod window_view;

pub use activation::Token;
pub use capture::{
    CaptureFormats, CaptureId, CaptureSource, PictureDone, PictureFailure, PictureId, PictureWhen,
};
pub use clients::{ClientHost, Clients};
pub use color_management::ImageId;
pub use color_representation::{BufferChange, Coding};
pub use content_type::ContentType;
pub use event::{
    CaptureEvent, ClientEvent, CursorLook, CursorOf, CursorWish, DragEvent, Handed, InputEvent,
    LayerEvent, LockEvent, PopupEvent, SandboxEvent, ScreenEvent, ShellEvent, SurfaceEvent,
    ToplevelEvent,
};
pub use lock::NewPicture;
pub use output_management::{Head, HeadState, HeadWish, LayoutId, LayoutResult, ModeWish};
pub use presentation::{Flip, Refresh, Shown};
pub use protocols::{Offer, globals};
pub use region::region_steps;
pub use said::Said;
pub use screens::ScreenInfo;
pub use seat::keyboard::{FOCUS_STEPS, FocusStep, KeyModifiers, KeyStroke, KeyboardId};
pub use seat::pen::{PenId, PenPart, TabletId};
pub use seat::text_input::TextCursor;
pub use security_context::Sandbox;
pub use selection::DragPlace;
pub use serial::Serial;
pub use shell::{
    Adjust, Answers, LayerWish, Place, Positioner, Side, Sides, TitleBar, TitleBarWish,
    ToplevelAct, ToplevelState, ToplevelWish,
};
pub use surfaces::Surfaces;
pub use virtual_pointer::{Scroll, ScrollAxis};
pub use wayland_server::backend::ClientId;
pub use window_control::{ShownWindow, WindowWish};
pub use window_view::WindowView;

#[doc(hidden)]
pub use wayland_server;
