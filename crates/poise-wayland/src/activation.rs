//! `xdg_activation_v1`: an app hands a word to another, which asks with it to come forward.
//!
//! What a token is worth is the host's to say. Here is only how one is asked for.

use std::collections::HashMap;
use std::fmt;

use rand::distr::{Alphanumeric, SampleString};
use wayland_server::backend::ObjectId;
use wayland_server::{DataInit, Resource};

use crate::dispatch::{Call, Global, Host, Interface, Plain};
use crate::{ClientEvent, Clients, Serial, ShellEvent};

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use wayland_protocols::xdg::activation::v1::server::{
        xdg_activation_token_v1::{self, XdgActivationTokenV1},
        xdg_activation_v1::{self, XdgActivationV1},
    };
}

/// The word that one app gives to another.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Token(String);

impl Token {
    /// One that nobody can guess.
    #[must_use]
    pub fn random() -> Self {
        Self(Alphanumeric.sample_string(&mut rand::rng(), 32))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Default)]
pub(crate) struct Activation {
    /// What was said about each token that is not made yet. A token object without an entry has
    /// made its token.
    drafts: HashMap<ObjectId, Draft>,
}

#[derive(Debug, Default)]
struct Draft {
    serial: Option<Serial>,
}

impl Global for wire::XdgActivationV1 {
    const VERSION: u32 = 1;
}

impl Interface for wire::XdgActivationV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::xdg_activation_v1::Request;
        match request {
            Request::GetActivationToken { id } => {
                let token = H::init(new, id, ());
                let drafts = &mut call.clients.activation.drafts;
                drafts.insert(token.id(), Draft::default());
                None
            }
            Request::Activate { token, surface } => Some(
                ShellEvent::Activate {
                    surface: call.clients.surfaces.name(&surface),
                    token: Token(token),
                }
                .into(),
            ),
            _ => None,
        }
    }
}

impl Interface for wire::XdgActivationTokenV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::xdg_activation_token_v1::{Error, Request};
        if matches!(request, Request::Destroy) {
            return None;
        }
        let drafts = &mut call.clients.activation.drafts;
        let Some(draft) = drafts.get_mut(&call.object.id()) else {
            call.object
                .post_error(Error::AlreadyUsed, "the token is already made");
            return None;
        };
        match request {
            // There is one seat.
            Request::SetSerial { serial, .. } => draft.serial = Serial::new(serial),
            Request::Commit => {
                let serial = draft.serial;
                drafts.remove(&call.object.id());
                let token = Token::random();
                call.object.done(token.0.clone());
                let client = call.client.id();
                return Some(
                    ShellEvent::TokenMade {
                        token,
                        client,
                        serial,
                    }
                    .into(),
                );
            }
            // Nobody asks for the app's name or its window.
            _ => {}
        }
        None
    }

    fn gone<H: Host>(clients: &mut Clients<H>, object: &Self, _: &Plain) -> Option<ClientEvent> {
        clients.activation.drafts.remove(&object.id());
        None
    }
}
