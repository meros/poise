//! `wp_fractional_scale_v1`: how large a surface should draw.

use poise_types::SurfaceId;
use wayland_server::{DataInit, Resource};

use crate::dispatch::{Call, Global, Host, Interface, OfSurface, Plain};
use crate::{ClientEvent, Clients, SurfaceEvent};

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use wayland_protocols::wp::fractional_scale::v1::server::{
        wp_fractional_scale_manager_v1::{self, WpFractionalScaleManagerV1},
        wp_fractional_scale_v1::WpFractionalScaleV1,
    };
}

/// What a surface was told, and through what.
#[derive(Debug, Default)]
pub(crate) struct Scale {
    object: Option<wire::WpFractionalScaleV1>,
    /// In steps of 1/120, as it is sent.
    steps: Option<u32>,
}

impl<H> Clients<H> {
    /// `surface` should draw at `scale`. An app that asks later hears it then.
    pub fn set_scale(&mut self, surface: SurfaceId, scale: f64) {
        let Some(kept) = self.surfaces.kept(surface) else {
            return;
        };
        let steps = (scale * 120.0).round() as u32;
        if kept.scale.steps.replace(steps) != Some(steps)
            && let Some(object) = &kept.scale.object
        {
            object.preferred_scale(steps);
        }
    }
}

impl Global for wire::WpFractionalScaleManagerV1 {
    const VERSION: u32 = 1;
}

impl Interface for wire::WpFractionalScaleManagerV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::wp_fractional_scale_manager_v1::{Error, Request};
        let Request::GetFractionalScale { id, surface } = request else {
            return None;
        };
        let (surface, kept) = call.clients.surfaces.entry(&surface);
        if kept.scale.object.is_some() {
            call.object.post_error(
                Error::FractionalScaleExists,
                "the surface has a wp_fractional_scale_v1 already",
            );
            return None;
        }
        let object = H::init(new, id, surface);
        if let Some(steps) = kept.scale.steps {
            object.preferred_scale(steps);
        }
        kept.scale.object = Some(object);
        Some(SurfaceEvent::ScaleAsked { surface }.into())
    }
}

impl Interface for wire::WpFractionalScaleV1 {
    type Data = OfSurface;

    fn request<H: Host>(
        _: Call<'_, Self, H>,
        _: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        None
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        _: &Self,
        surface: &OfSurface,
    ) -> Option<ClientEvent> {
        if let Some(kept) = clients.surfaces.kept(*surface) {
            kept.scale.object = None;
        }
        None
    }
}
