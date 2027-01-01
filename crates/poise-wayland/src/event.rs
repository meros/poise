//! What the host hears of the apps. An enum for each area, all of them in [`ClientEvent`].

use poise_types::SurfaceId;

use crate::{ClientId, Serial, Token};

/// Something an app did.
#[derive(Debug, PartialEq, Eq)]
pub enum ClientEvent {
    Surface(SurfaceEvent),
    Shell(ShellEvent),
}

/// Of surfaces, whatever they are.
#[derive(Debug, PartialEq, Eq)]
pub enum SurfaceEvent {
    /// An app wants to know how large `surface` should draw, and was told what was known. The answer
    /// is [`Clients::set_scale`](crate::Clients::set_scale), or nothing while nobody can say.
    ScaleAsked { surface: SurfaceId },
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
}

impl From<ShellEvent> for ClientEvent {
    fn from(event: ShellEvent) -> Self {
        Self::Shell(event)
    }
}
