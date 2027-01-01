//! `wp_tearing_control_v1`: a game would rather have its picture on the screen at once than whole.

use wayland_server::{DataInit, Resource, WEnum};

use crate::dispatch::{Call, Global, Host, Interface, OfSurface, Plain};
use crate::surfaces::Only;
use crate::{ClientEvent, Clients};

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use wayland_protocols::wp::tearing_control::v1::server::{
        wp_tearing_control_manager_v1::{self, WpTearingControlManagerV1},
        wp_tearing_control_v1::{self, WpTearingControlV1},
    };
}

impl Global for wire::WpTearingControlManagerV1 {
    const VERSION: u32 = 1;
}

impl Interface for wire::WpTearingControlManagerV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::wp_tearing_control_manager_v1::{Error, Request};
        if let Request::GetTearingControl { id, surface } = request {
            let (surface, kept) = call.clients.surfaces.entry(&surface);
            if !kept.claim(Only::Tearing) {
                call.object.post_error(
                    Error::TearingControlExists,
                    "the surface has a wp_tearing_control_v1 already",
                );
                return None;
            }
            H::init(new, id, surface);
        }
        None
    }
}

impl Interface for wire::WpTearingControlV1 {
    type Data = OfSurface;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::wp_tearing_control_v1::{PresentationHint, Request};
        if let Request::SetPresentationHint { hint } = request {
            let tears = hint == WEnum::Value(PresentationHint::Async);
            let surfaces = &mut call.clients.surfaces;
            surfaces.say(*call.data, |said| said.tears = tears);
        }
        None
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        _: &Self,
        surface: &OfSurface,
    ) -> Option<ClientEvent> {
        let surfaces = &mut clients.surfaces;
        surfaces.unsay(*surface, Only::Tearing, |said| said.tears = false);
        None
    }
}
