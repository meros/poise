//! The seat: who has a device of the user, and what is held on it. And `wl_seat`, which apps get the devices
//! from.
//!
//! It keeps facts and decides nothing: the host says which surface gets what a device does. A device's
//! file names none of the protocols that hang on to it, such as the shapes of the cursor. They ask it.

mod held;
pub(crate) mod input_method;
pub(crate) mod keyboard;
mod keymap;
pub(crate) mod pen;
pub(crate) mod text_input;
pub(crate) mod virtual_keyboard;
mod writing;

use wayland_server::protocol::wl_seat::Capability;
use wayland_server::{Client, DataInit, Resource as _};

use crate::dispatch::{Call, Global, Host, Interface, Plain};
use crate::{ClientEvent, Clients};

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use wayland_server::protocol::wl_seat::{self, WlSeat};
}

/// There is one, and it always has the same name.
const NAME: &str = "seat0";

#[derive(Debug, Default)]
pub(crate) struct Seats {
    objects: Vec<wire::WlSeat>,
    touch: bool,
}

impl Seats {
    /// Keyboard and pointer are always there: one can come at any time, and an app types without.
    fn has(&self) -> Capability {
        let always = Capability::Pointer | Capability::Keyboard;
        if self.touch {
            always | Capability::Touch
        } else {
            always
        }
    }
}

impl<H> Clients<H> {
    /// There is a touchscreen. It is announced once, and then stays.
    pub fn add_touchscreen(&mut self) {
        if !std::mem::replace(&mut self.seats.touch, true) {
            for seat in &self.seats.objects {
                seat.capabilities(self.seats.has());
            }
        }
    }

    #[must_use]
    pub fn has_touchscreen(&self) -> bool {
        self.seats.touch
    }
}

impl Global for wire::WlSeat {
    const VERSION: u32 = 9;

    fn bound<H: Host>(clients: &mut Clients<H>, seat: &Self) {
        if seat.version() >= 2 {
            seat.name(NAME.into());
        }
        seat.capabilities(clients.seats.has());
        clients.seats.objects.push(seat.clone());
    }
}

impl Interface for wire::WlSeat {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        if let wire::wl_seat::Request::GetKeyboard { id } = request {
            let keyboard = H::init(new, id, ());
            call.clients.add_keyboard(keyboard, call.client.id());
        }
        None
    }

    fn for_host<H: Host>(
        host: &mut H,
        client: &Client,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<Self::Request> {
        use wire::wl_seat::Request;
        match request {
            Request::GetPointer { id } => host.make_pointer(client, id, new),
            Request::GetTouch { id } => host.make_touch(client, id, new),
            _ => return Some(request),
        }
        None
    }

    fn gone<H: Host>(clients: &mut Clients<H>, seat: &Self, (): &Plain) -> Option<ClientEvent> {
        clients.seats.objects.retain(|s| s != seat);
        None
    }
}
