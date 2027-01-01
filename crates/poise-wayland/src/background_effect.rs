//! `ext_background_effect_v1`: an app says behind which part of its surface it wants a blur.

use std::sync::Arc;

use wayland_server::{DataInit, Resource};

use crate::dispatch::{Call, Global, Host, Interface, OfSurface, Plain};
use crate::region::region_of;
use crate::surfaces::Only;
use crate::{ClientEvent, Clients};

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use wayland_protocols::ext::background_effect::v1::server::{
        ext_background_effect_manager_v1::{self, ExtBackgroundEffectManagerV1},
        ext_background_effect_surface_v1::{self, ExtBackgroundEffectSurfaceV1},
    };
}

impl Global for wire::ExtBackgroundEffectManagerV1 {
    const VERSION: u32 = 1;

    fn bound<H: Host>(_: &mut Clients<H>, manager: &Self) {
        manager.capabilities(wire::ext_background_effect_manager_v1::Capability::Blur);
    }
}

impl Interface for wire::ExtBackgroundEffectManagerV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::ext_background_effect_manager_v1::{Error, Request};
        if let Request::GetBackgroundEffect { id, surface } = request {
            let surfaces = &mut call.clients.surfaces;
            let (surface, kept) = surfaces.entry(&surface);
            if !kept.claim(Only::Blur) {
                call.object.post_error(
                    Error::BackgroundEffectExists,
                    "the surface has an ext_background_effect_surface_v1 already",
                );
                return None;
            }
            H::init(new, id, surface);
            // Nowhere, until the app says where.
            surfaces.say(surface, |said| said.blur = Some(Arc::default()));
        }
        None
    }
}

impl Interface for wire::ExtBackgroundEffectSurfaceV1 {
    type Data = OfSurface;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::ext_background_effect_surface_v1::{Error, Request};
        if let Request::SetBlurRegion { region } = request {
            let surfaces = &mut call.clients.surfaces;
            if surfaces.object(*call.data).is_none() {
                let wrong = "the surface is gone";
                call.object.post_error(Error::SurfaceDestroyed, wrong);
                return None;
            }
            let region = region.map_or_else(Arc::default, |r| region_of(&r).into());
            surfaces.say(*call.data, |said| said.blur = Some(region));
        }
        None
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        _: &Self,
        surface: &OfSurface,
    ) -> Option<ClientEvent> {
        let surfaces = &mut clients.surfaces;
        surfaces.unsay(*surface, Only::Blur, |said| said.blur = None);
        None
    }
}
