//! `wp_color_representation_v1`: an app says how the colours of its video buffers are coded.
//!
//! Alpha is always premultiplied after encoding, which is all that is offered. Where the colour of
//! four pixels lies between them may be said and is not used: it is read in the middle, as Mesa does.

use poise_math::{YuvCoding, YuvMatrix, YuvRange};
use poise_types::SurfaceId;
use wayland_server::{DataInit, Resource, WEnum};

use crate::dispatch::{Call, Global, Host, Interface, OfSurface, Plain};
use crate::surfaces::Only;
use crate::{ClientEvent, Clients};

use wire::wp_color_representation_surface_v1::{AlphaMode, Coefficients, Range};

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use wayland_protocols::wp::color_representation::v1::server::{
        wp_color_representation_manager_v1::{self, WpColorRepresentationManagerV1},
        wp_color_representation_surface_v1::{self, WpColorRepresentationSurfaceV1},
    };
}

/// What an app says about the numbers in its buffers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Coding {
    /// They are red, green and blue.
    Rgb,
    Yuv(YuvCoding),
}

/// What a commit does to the buffer that a surface has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BufferChange {
    /// It stays.
    Same,
    Removed,
    /// There is another one, of a format that is YUV or is not.
    New {
        yuv: bool,
    },
}

/// What one surface has of this. No commit delays it.
#[derive(Debug, Default)]
pub(crate) struct Representation {
    object: Option<wire::WpColorRepresentationSurfaceV1>,
    /// Whether the last buffer that was committed is YUV. It may still wait to be shown.
    yuv: Option<bool>,
}

/// Every matrix and range that is taken, as the protocol names them.
const OFFERED: [(Coefficients, Range, Coding); 7] = {
    use Coefficients::{Bt601, Bt709, Bt2020, Identity};
    use Range::{Full, Limited};
    const fn narrow(matrix: YuvMatrix) -> Coding {
        Coding::Yuv(YuvCoding::new(matrix, YuvRange::Narrow))
    }
    const fn full(matrix: YuvMatrix) -> Coding {
        Coding::Yuv(YuvCoding::new(matrix, YuvRange::Full))
    }
    [
        (Identity, Full, Coding::Rgb),
        (Bt601, Limited, narrow(YuvMatrix::Bt601)),
        (Bt601, Full, full(YuvMatrix::Bt601)),
        (Bt709, Limited, narrow(YuvMatrix::Bt709)),
        (Bt709, Full, full(YuvMatrix::Bt709)),
        (Bt2020, Limited, narrow(YuvMatrix::Bt2020)),
        (Bt2020, Full, full(YuvMatrix::Bt2020)),
    ]
};

fn offered(coefficients: WEnum<Coefficients>, range: WEnum<Range>) -> Option<Coding> {
    OFFERED.into_iter().find_map(|(c, r, coding)| {
        (coefficients == WEnum::Value(c) && range == WEnum::Value(r)).then_some(coding)
    })
}

impl<H> Clients<H> {
    /// `surface` is about to commit: an RGB matrix with a YUV buffer, or the other way around, is an
    /// error of the app. `replayed`: `poise-host` sends older buffers again after the newest state,
    /// and those may not fit.
    pub fn check_coding(&mut self, surface: SurfaceId, buffer: BufferChange, replayed: bool) {
        let Some(kept) = self.surfaces.kept(surface) else {
            return;
        };
        let has = &mut kept.representation;
        match buffer {
            BufferChange::Same => {}
            BufferChange::Removed => has.yuv = None,
            BufferChange::New { yuv } => has.yuv = Some(yuv),
        }
        let (Some(object), Some(yuv), false) = (has.object.clone(), has.yuv, replayed) else {
            return;
        };
        let said = self.surfaces.about_to_say(surface, |said| said.coding);
        let fits = said
            .flatten()
            .is_none_or(|c| yuv == matches!(c, Coding::Yuv(_)));
        if !fits {
            object.post_error(
                wire::wp_color_representation_surface_v1::Error::PixelFormat,
                "the matrix does not fit the pixel format of the buffer",
            );
        }
    }
}

impl Global for wire::WpColorRepresentationManagerV1 {
    const VERSION: u32 = 1;

    fn bound<H: Host>(_: &mut Clients<H>, manager: &Self) {
        manager.supported_alpha_mode(AlphaMode::PremultipliedElectrical);
        for (coefficients, range, _) in OFFERED {
            manager.supported_coefficients_and_ranges(coefficients, range);
        }
        manager.done();
    }
}

impl Interface for wire::WpColorRepresentationManagerV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::wp_color_representation_manager_v1::{Error, Request};
        if let Request::GetSurface { id, surface } = request {
            let (surface, kept) = call.clients.surfaces.entry(&surface);
            if !kept.claim(Only::Coding) {
                call.object.post_error(
                    Error::SurfaceExists,
                    "the surface has a wp_color_representation_surface_v1 already",
                );
                return None;
            }
            kept.representation.object = Some(H::init(new, id, surface));
        }
        None
    }
}

impl Interface for wire::WpColorRepresentationSurfaceV1 {
    type Data = OfSurface;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::wp_color_representation_surface_v1::{Error, Request};
        if let Request::Destroy = request {
            return None;
        }
        let surfaces = &mut call.clients.surfaces;
        if surfaces.object(*call.data).is_none() {
            call.object.post_error(Error::Inert, "the surface is gone");
            return None;
        }
        match request {
            Request::SetAlphaMode { alpha_mode }
                if alpha_mode != WEnum::Value(AlphaMode::PremultipliedElectrical) =>
            {
                let wrong = "this alpha mode is not offered";
                call.object.post_error(Error::AlphaMode, wrong);
            }
            Request::SetChromaLocation {
                chroma_location: WEnum::Unknown(_),
            } => {
                let wrong = "no such chroma location";
                call.object.post_error(Error::ChromaLocation, wrong);
            }
            Request::SetCoefficientsAndRange {
                coefficients,
                range,
            } => {
                if let Some(coding) = offered(coefficients, range) {
                    surfaces.say(*call.data, |said| said.coding = Some(coding));
                } else {
                    let wrong = "this matrix and range are not offered";
                    call.object.post_error(Error::Coefficients, wrong);
                }
            }
            _ => {}
        }
        None
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        _: &Self,
        surface: &OfSurface,
    ) -> Option<ClientEvent> {
        let surfaces = &mut clients.surfaces;
        if let Some(kept) = surfaces.kept(*surface) {
            kept.representation.object = None;
        }
        surfaces.unsay(*surface, Only::Coding, |said| said.coding = None);
        None
    }
}
