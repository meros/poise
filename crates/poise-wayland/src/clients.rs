//! [`Clients`], and who has one.

use std::marker::PhantomData;

use wayland_server::DisplayHandle;

use crate::activation::Activation;
use crate::dispatch::{Audience, Host, announce, wire};
use crate::{ClientEvent, Surfaces};

/// What Poise holds for an app that does not read, before it closes the connection. As much as
/// `poise-host` holds (`poise_host::app::MAX_BACKLOG`), which reads for the apps when it is there.
/// The library's 4 KiB had Poise close apps that were busy for a moment.
const UNREAD_BYTES: usize = 16 * 1024 * 1024;

/// Who has the [`Clients`] and hears of what the apps do: Poise, or the host of a test.
///
/// It is also what the Wayland library hands to every request. [`delegate!`](crate::delegate) says
/// so for all protocols of this crate.
pub trait ClientHost: Sized + 'static {
    fn clients(&mut self) -> &mut Clients<Self>;

    /// An app did something. Commands to [`Self::clients`] may be given in here.
    fn client_event(&mut self, event: ClientEvent);
}

/// Every protocol object of the apps, and its state.
///
/// `H` is the host: a command that makes an object (an offer, a tablet) has to say who handles the
/// requests of it.
#[derive(Debug)]
pub struct Clients<H> {
    /// Until #292, where the host still handles surfaces itself.
    pub surfaces: Surfaces,
    pub(crate) activation: Activation,
    host: PhantomData<fn(&mut H)>,
}

impl<H: Host> Clients<H> {
    /// Announce the protocols on `display`. Call it before the first app connects.
    #[must_use]
    pub fn new(display: &DisplayHandle) -> Self {
        display
            .backend_handle()
            .set_default_max_buffer_size(UNREAD_BYTES);
        announce::<wire::XdgActivationV1, H>(display, Audience::All);
        Self {
            surfaces: Surfaces::default(),
            activation: Activation::default(),
            host: PhantomData,
        }
    }
}
