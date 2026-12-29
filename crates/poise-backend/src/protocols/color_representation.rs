//! `wp_color_representation_v1`: an app says how the colours of its video buffers are coded.
//!
//! Alpha is always premultiplied after encoding, which is all that is offered. Where the colour of
//! four pixels lies between them may be said and is not used: it is read in the middle, as Mesa does.

use std::sync::Mutex;

use poise_math::{ColorDescription, ColorPrimaries};
use poise_math::{NamedPrimaries, PrimariesSpec, YuvCoding, YuvMatrix, YuvRange, is_yuv_format};
use smithay::backend::allocator::Buffer as _;
use smithay::reexports::wayland_protocols::wp::color_representation::v1::server::{
    wp_color_representation_manager_v1::{self as manager, WpColorRepresentationManagerV1},
    wp_color_representation_surface_v1::{
        self as object, AlphaMode, Coefficients, Range, WpColorRepresentationSurfaceV1,
    },
};
use smithay::wayland::compositor::{
    BufferAssignment, Cacheable, SurfaceAttributes, SurfaceData, with_states,
};
use smithay::wayland::dmabuf::get_dmabuf;
use wayland_server::backend::GlobalId;
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum, Weak,
};

use crate::state::PoiseState;

/// What an app says about the numbers in its buffers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Coding {
    /// They are red, green and blue.
    Rgb,
    Yuv(YuvCoding),
}

/// Every matrix and range that is taken, as the protocol names them.
const OFFERED: [(Coefficients, Range, Coding); 7] = {
    use Coefficients::{Bt601, Bt709, Bt2020, Identity};
    const fn yuv(matrix: YuvMatrix, range: YuvRange) -> Coding {
        Coding::Yuv(YuvCoding::new(matrix, range))
    }
    [
        (Identity, Range::Full, Coding::Rgb),
        (
            Bt601,
            Range::Limited,
            yuv(YuvMatrix::Bt601, YuvRange::Narrow),
        ),
        (Bt601, Range::Full, yuv(YuvMatrix::Bt601, YuvRange::Full)),
        (
            Bt709,
            Range::Limited,
            yuv(YuvMatrix::Bt709, YuvRange::Narrow),
        ),
        (Bt709, Range::Full, yuv(YuvMatrix::Bt709, YuvRange::Full)),
        (
            Bt2020,
            Range::Limited,
            yuv(YuvMatrix::Bt2020, YuvRange::Narrow),
        ),
        (Bt2020, Range::Full, yuv(YuvMatrix::Bt2020, YuvRange::Full)),
    ]
};

/// Double-buffered state of a surface.
#[derive(Debug, Default, Clone, Copy)]
struct Representation {
    coding: Option<Coding>,
}

impl Cacheable for Representation {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        *self
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        *into = self;
    }
}

/// What a surface has besides, which no commit delays.
#[derive(Debug, Default)]
struct Slot(Mutex<Inner>);

#[derive(Debug, Default)]
struct Inner {
    object: Option<WpColorRepresentationSurfaceV1>,
    /// Whether the last buffer that was committed is YUV. It may still wait to be shown.
    yuv: Option<bool>,
}

fn with_slot<R>(states: &SurfaceData, f: impl FnOnce(&mut Inner) -> R) -> R {
    states.data_map.insert_if_missing_threadsafe(Slot::default);
    let slot = states.data_map.get::<Slot>().expect("put there above");
    f(&mut slot.0.lock().expect("no panic with the lock held"))
}

pub struct ColorRepresentationState {
    _global: GlobalId,
}

impl ColorRepresentationState {
    pub fn new(display: &DisplayHandle) -> Self {
        Self {
            _global: display.create_global::<PoiseState, WpColorRepresentationManagerV1, _>(1, ()),
        }
    }
}

/// How a video buffer that `surface` shows is coded: as its app says, or else in BT.709 narrow range,
/// or BT.2020 if the app has said that its picture has those primaries.
pub(crate) fn video_coding(
    surface: &WlSurface,
    description: Option<&ColorDescription>,
) -> YuvCoding {
    let said = with_states(surface, |states| {
        states.cached_state.get::<Representation>().current().coding
    });
    if let Some(Coding::Yuv(coding)) = said {
        return coding;
    }
    let bt2020 = description.is_some_and(|d| match &d.primaries {
        PrimariesSpec::Named(named) => *named == NamedPrimaries::Bt2020,
        PrimariesSpec::Custom(custom) => custom.approx_eq(&ColorPrimaries::BT2020, 1e-3),
    });
    if bt2020 {
        YuvCoding::new(YuvMatrix::Bt2020, YuvRange::Narrow)
    } else {
        YuvCoding::default()
    }
}

/// Before a commit: an RGB matrix with a YUV buffer, or the other way around, is an error of the app.
/// `replayed`: `poise-host` sends older buffers again after the newest state, and those may not fit.
pub(crate) fn check_pixel_format(surface: &WlSurface, replayed: bool) {
    let wrong = with_states(surface, |states| {
        let buffer = {
            let mut attributes = states.cached_state.get::<SurfaceAttributes>();
            match &attributes.pending().buffer {
                Some(BufferAssignment::NewBuffer(buffer)) => Some(Some(
                    get_dmabuf(buffer).is_ok_and(|d| is_yuv_format(d.format().code as u32)),
                )),
                Some(BufferAssignment::Removed) => Some(None),
                None => None,
            }
        };
        let (object, yuv) = with_slot(states, |slot| {
            if let Some(yuv) = buffer {
                slot.yuv = yuv;
            }
            (slot.object.clone(), slot.yuv)
        });
        let coding = states.cached_state.get::<Representation>().pending().coding;
        let fits = match (coding, yuv) {
            (Some(Coding::Rgb), Some(yuv)) => !yuv,
            (Some(Coding::Yuv(_)), Some(yuv)) => yuv,
            _ => true,
        };
        object.filter(|_| !fits && !replayed)
    });
    if let Some(object) = wrong {
        object.post_error(
            object::Error::PixelFormat,
            "the matrix does not fit the pixel format of the buffer",
        );
    }
}

impl GlobalDispatch<WpColorRepresentationManagerV1, ()> for PoiseState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<WpColorRepresentationManagerV1>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager = data_init.init(resource, ());
        manager.supported_alpha_mode(AlphaMode::PremultipliedElectrical);
        for (coefficients, range, _) in OFFERED {
            manager.supported_coefficients_and_ranges(coefficients, range);
        }
        manager.done();
    }
}

impl Dispatch<WpColorRepresentationManagerV1, ()> for PoiseState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &WpColorRepresentationManagerV1,
        request: manager::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager::Request::GetSurface { id, surface } = request else {
            return;
        };
        let object = data_init.init(id, surface.downgrade());
        let taken = with_states(&surface, |states| {
            with_slot(states, |slot| {
                let taken = slot.object.is_some();
                slot.object.get_or_insert(object);
                taken
            })
        });
        if taken {
            resource.post_error(
                manager::Error::SurfaceExists,
                "the surface has a wp_color_representation_surface_v1 already",
            );
        }
    }
}

impl Dispatch<WpColorRepresentationSurfaceV1, Weak<WlSurface>> for PoiseState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &WpColorRepresentationSurfaceV1,
        request: object::Request,
        surface: &Weak<WlSurface>,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let surface = surface.upgrade().ok();
        if let object::Request::Destroy = request {
            // At once and not in `destroyed`: the app may make the next object right after this.
            if let Some(surface) = surface {
                with_states(&surface, |states| {
                    with_slot(states, |slot| slot.object = None);
                    set(states, None);
                });
            }
            return;
        }
        let Some(surface) = surface else {
            resource.post_error(object::Error::Inert, "the surface is gone");
            return;
        };
        match request {
            object::Request::SetAlphaMode {
                alpha_mode: WEnum::Value(AlphaMode::PremultipliedElectrical),
            }
            | object::Request::SetChromaLocation {
                chroma_location: WEnum::Value(_),
            } => {}
            object::Request::SetAlphaMode { .. } => {
                resource.post_error(object::Error::AlphaMode, "this alpha mode is not offered");
            }
            object::Request::SetChromaLocation { .. } => {
                resource.post_error(object::Error::ChromaLocation, "no such chroma location");
            }
            object::Request::SetCoefficientsAndRange {
                coefficients,
                range,
            } => {
                let coding = OFFERED.into_iter().find_map(|(c, r, coding)| {
                    (coefficients == WEnum::Value(c) && range == WEnum::Value(r)).then_some(coding)
                });
                if coding.is_some() {
                    with_states(&surface, |states| set(states, coding));
                } else {
                    resource.post_error(
                        object::Error::Coefficients,
                        "this matrix and range are not offered",
                    );
                }
            }
            _ => {}
        }
    }
}

fn set(states: &SurfaceData, coding: Option<Coding>) {
    states.cached_state.get::<Representation>().pending().coding = coding;
}
