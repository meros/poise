//! `wlrfx_background_effect_shape_v1`: an app says which round rects of its surface are glass, to a
//! part of a pixel, and how soft their edges are.

mod words;

use wayland_server::{DataInit, Resource};

use crate::dispatch::{Call, Global, Host, Interface, OfSurface, Plain};
use crate::surfaces::Only;
use crate::{ClientEvent, Clients};

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use crate::own::effect_shape::{
        wlrfx_background_effect_shape_manager_v1::{self, WlrfxBackgroundEffectShapeManagerV1},
        wlrfx_background_effect_shape_v1::{self, WlrfxBackgroundEffectShapeV1},
    };
}

impl Global for wire::WlrfxBackgroundEffectShapeManagerV1 {
    const VERSION: u32 = 2;
}

impl Interface for wire::WlrfxBackgroundEffectShapeManagerV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::wlrfx_background_effect_shape_manager_v1::{Error, Request};
        if let Request::GetShape { id, surface } = request {
            let (surface, kept) = call.clients.surfaces.entry(&surface);
            if !kept.claim(Only::Shapes) {
                call.object.post_error(
                    Error::AlreadyConstructed,
                    "the surface has a wlrfx_background_effect_shape_v1 already",
                );
                return None;
            }
            H::init(new, id, surface);
        }
        None
    }
}

impl Interface for wire::WlrfxBackgroundEffectShapeV1 {
    type Data = OfSurface;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::wlrfx_background_effect_shape_v1::{Error, Request};
        let surfaces = &mut call.clients.surfaces;
        if surfaces.object(*call.data).is_none() {
            // Also for `destroy`.
            let wrong = "the surface is gone";
            call.object.post_error(Error::SurfaceDestroyed, wrong);
            return None;
        }
        let shapes = match request {
            Request::SetShapes { shapes } => words::read(&shapes, false),
            Request::SetFeatheredShapes { shapes } => words::read(&shapes, true),
            Request::Destroy => return None,
        };
        match shapes {
            Ok(shapes) => {
                surfaces.say(*call.data, |said| said.shapes = Some(shapes.into()));
            }
            Err(words::Wrong::Invalid) => {
                let wrong = "the array is cut off, or a value in it is out of range";
                call.object.post_error(Error::InvalidShapes, wrong);
            }
            Err(words::Wrong::TooMany) => {
                let wrong = "more than 16 shapes";
                call.object.post_error(Error::TooManyShapes, wrong);
            }
        }
        None
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        _: &Self,
        surface: &OfSurface,
    ) -> Option<ClientEvent> {
        let surfaces = &mut clients.surfaces;
        surfaces.unsay(*surface, Only::Shapes, |said| said.shapes = None);
        None
    }
}
