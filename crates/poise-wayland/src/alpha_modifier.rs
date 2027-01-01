//! `wp_alpha_modifier_v1`: an app fades a surface, and the glass behind it, without drawing it again.

use wayland_server::{DataInit, Resource};

use crate::dispatch::{Call, Global, Host, Interface, OfSurface, Plain};
use crate::surfaces::Only;
use crate::{ClientEvent, Clients};

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use wayland_protocols::wp::alpha_modifier::v1::server::{
        wp_alpha_modifier_surface_v1::{self, WpAlphaModifierSurfaceV1},
        wp_alpha_modifier_v1::{self, WpAlphaModifierV1},
    };
}

impl Global for wire::WpAlphaModifierV1 {
    const VERSION: u32 = 1;
}

impl Interface for wire::WpAlphaModifierV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::wp_alpha_modifier_v1::{Error, Request};
        if let Request::GetSurface { id, surface } = request {
            let (surface, kept) = call.clients.surfaces.entry(&surface);
            if !kept.claim(Only::Alpha) {
                call.object.post_error(
                    Error::AlreadyConstructed,
                    "the surface has a wp_alpha_modifier_surface_v1 already",
                );
                return None;
            }
            H::init(new, id, surface);
        }
        None
    }
}

impl Interface for wire::WpAlphaModifierSurfaceV1 {
    type Data = OfSurface;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::wp_alpha_modifier_surface_v1::{Error, Request};
        let surfaces = &mut call.clients.surfaces;
        if surfaces.object(*call.data).is_none() {
            // Also for `destroy`, says the protocol.
            call.object
                .post_error(Error::NoSurface, "the surface is gone");
            return None;
        }
        if let Request::SetMultiplier { factor } = request {
            let alpha = (f64::from(factor) / f64::from(u32::MAX)) as f32;
            surfaces.say(*call.data, |said| said.alpha = alpha);
        }
        None
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        _: &Self,
        surface: &OfSurface,
    ) -> Option<ClientEvent> {
        let surfaces = &mut clients.surfaces;
        surfaces.unsay(*surface, Only::Alpha, |said| said.alpha = 1.0);
        None
    }
}
