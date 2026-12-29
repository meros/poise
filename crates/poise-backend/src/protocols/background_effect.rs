//! `ext_background_effect_v1`: a client says behind which part of its surface it wants a blur.
//!
//! The region becomes rounded rects once, when the client sets it ([`poise_scene::blur_shapes`]).
//! What wins when a surface has more than this is decided where the glass is
//! (`SceneGraph::resolve_surface_glass`).

use std::sync::Arc;

use poise_scene::{EffectShape, blur_shapes};
use smithay::wayland::compositor::{Cacheable, SurfaceData, get_region_attributes, with_states};
use smithay::reexports::wayland_protocols::ext::background_effect::v1::server::ext_background_effect_manager_v1::{
    self as manager, Capability, ExtBackgroundEffectManagerV1,
};
use smithay::reexports::wayland_protocols::ext::background_effect::v1::server::ext_background_effect_surface_v1::{
    self as effect, ExtBackgroundEffectSurfaceV1,
};
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak,
};

use crate::state::PoiseState;
use crate::state::surfaces::region_ops;

/// The blur of a surface, double-buffered with it. `None`: the client has no effect object for it.
#[derive(Debug, Default, Clone)]
struct BlurRegion(Option<Arc<[EffectShape]>>);

impl Cacheable for BlurRegion {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        self.clone()
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        *into = self;
    }
}

/// The blur region that applies since the last commit.
pub(crate) fn committed_blur_region(states: &SurfaceData) -> Option<Arc<[EffectShape]>> {
    let mut region = states.cached_state.get::<BlurRegion>();
    region.current().0.clone()
}

fn set_pending(surface: &WlSurface, region: Option<Arc<[EffectShape]>>) {
    with_states(surface, |states| {
        states.cached_state.get::<BlurRegion>().pending().0 = region;
    });
}

pub struct BackgroundEffectGlobalState {
    _global: wayland_server::backend::GlobalId,
}

impl BackgroundEffectGlobalState {
    #[must_use]
    pub fn new(display: &DisplayHandle) -> Self {
        let global = display.create_global::<PoiseState, ExtBackgroundEffectManagerV1, _>(1, ());
        Self { _global: global }
    }
}

#[derive(Debug)]
pub struct EffectData {
    surface: Weak<WlSurface>,
}

impl GlobalDispatch<ExtBackgroundEffectManagerV1, ()> for PoiseState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ExtBackgroundEffectManagerV1>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ()).capabilities(Capability::Blur);
    }
}

impl Dispatch<ExtBackgroundEffectManagerV1, ()> for PoiseState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &ExtBackgroundEffectManagerV1,
        request: manager::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager::Request::GetBackgroundEffect { id, surface } = request else {
            return;
        };
        let data = EffectData {
            surface: surface.downgrade(),
        };
        data_init.init(id, data);
        let taken = with_states(&surface, |states| {
            let mut region = states.cached_state.get::<BlurRegion>();
            let pending = &mut region.pending().0;
            pending
                .replace(pending.clone().unwrap_or_default())
                .is_some()
        });
        if taken {
            resource.post_error(
                manager::Error::BackgroundEffectExists,
                "the wl_surface already has an ext_background_effect_surface_v1",
            );
        }
    }
}

impl Dispatch<ExtBackgroundEffectSurfaceV1, EffectData> for PoiseState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &ExtBackgroundEffectSurfaceV1,
        request: effect::Request,
        data: &EffectData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let effect::Request::SetBlurRegion { region } = request else {
            return;
        };
        let Ok(surface) = data.surface.upgrade() else {
            resource.post_error(
                effect::Error::SurfaceDestroyed,
                "the wl_surface of the effect was destroyed",
            );
            return;
        };
        let shapes = region.map_or_else(Vec::new, |region| {
            blur_shapes(&region_ops(&get_region_attributes(&region)))
        });
        set_pending(&surface, Some(shapes.into()));
    }

    fn destroyed(
        _state: &mut Self,
        _client: wayland_server::backend::ClientId,
        _resource: &ExtBackgroundEffectSurfaceV1,
        data: &EffectData,
    ) {
        if let Ok(surface) = data.surface.upgrade() {
            set_pending(&surface, None);
        }
    }
}
