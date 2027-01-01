//! What the apps do, as `poise-wayland` tells it: each area goes to the file that knows it.
//!
//! The protocols that are still in the copy of Smithay have a handler each, where they are used.

use poise_wayland::{ClientEvent, ClientHost, Clients};

use crate::state::PoiseState;

poise_wayland::delegate!(PoiseState);

impl ClientHost for PoiseState {
    fn clients(&mut self) -> &mut Clients<Self> {
        &mut self.clients
    }

    fn client_event(&mut self, event: ClientEvent) {
        match event {
            ClientEvent::Shell(event) => self.shell_event(event),
        }
    }
}
