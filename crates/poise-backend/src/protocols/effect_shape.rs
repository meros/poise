//! Server implementation of `wlrfx_background_effect_shape_v1` (version 2).
//!
//! Lets clients (such as swaypplet) pass exact sub-pixel rounded rectangles with
//! optional soft-edge feathering, double-buffered on `wl_surface.commit`.

use std::sync::{Arc, Mutex};

use poise_scene::{EffectShapeDecodeError, SurfaceEffectShapeState, decode_wl_fixed_shapes};
use smithay::wayland::compositor::{self, with_states};
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak,
};

pub mod generated {
    #![allow(dead_code, non_camel_case_types, unused_unsafe, unused_variables)]
    #![allow(non_upper_case_globals, non_snake_case, unused_imports)]
    #![allow(missing_docs, clippy::all)]

    use wayland_server;
    use wayland_server::protocol::*;

    pub mod __interfaces {
        use wayland_server::backend as wayland_backend;
        use wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/wlrfx-background-effect-shape-v1.xml");
    }
    use self::__interfaces::*;

    wayland_scanner::generate_server_code!("protocols/wlrfx-background-effect-shape-v1.xml");
}

use generated::wlrfx_background_effect_shape_manager_v1::{
    self as manager, WlrfxBackgroundEffectShapeManagerV1,
};
use generated::wlrfx_background_effect_shape_v1::{self as shape, WlrfxBackgroundEffectShapeV1};

/// Per-`wl_surface` double-buffered effect shape state stored in Smithay's `SurfaceData`.
#[derive(Debug, Default)]
pub struct CachedEffectShape {
    pub has_object: bool,
    pub pending: Option<SurfaceEffectShapeState>,
    pub committed: SurfaceEffectShapeState,
}

#[derive(Debug, Default)]
pub struct SurfaceEffectShapeSlot(pub Mutex<CachedEffectShape>);

/// Global state advertised on the Wayland display.
pub struct EffectShapeGlobalState {
    _global: wayland_server::backend::GlobalId,
}

impl EffectShapeGlobalState {
    pub fn new<D>(display: &DisplayHandle) -> Self
    where
        D: GlobalDispatch<WlrfxBackgroundEffectShapeManagerV1, ()>
            + Dispatch<WlrfxBackgroundEffectShapeManagerV1, ()>
            + Dispatch<WlrfxBackgroundEffectShapeV1, EffectShapeObjectData>
            + 'static,
    {
        let global = display.create_global::<D, WlrfxBackgroundEffectShapeManagerV1, _>(2, ());
        Self { _global: global }
    }
}

pub struct EffectShapeObjectData {
    surface: Weak<WlSurface>,
}

/// Apply pending `wlrfx_background_effect_shape_v1` state on `wl_surface.commit` and return
/// the newly committed state if present.
pub fn commit_surface_effect_shape(surface: &WlSurface) -> Option<SurfaceEffectShapeState> {
    with_states(surface, |states| {
        let slot = states.data_map.get::<Arc<SurfaceEffectShapeSlot>>()?;
        let mut guard = slot.0.lock().ok()?;
        if let Some(pending) = guard.pending.take() {
            guard.committed = pending;
        }
        Some(guard.committed.clone())
    })
}

fn ensure_slot(surface: &WlSurface) -> Arc<SurfaceEffectShapeSlot> {
    with_states(surface, |states| {
        states
            .data_map
            .insert_if_missing_threadsafe(|| Arc::new(SurfaceEffectShapeSlot::default()));
        states
            .data_map
            .get::<Arc<SurfaceEffectShapeSlot>>()
            .cloned()
            .expect("just inserted")
    })
}

pub fn handle_manager_request<D>(
    resource: &WlrfxBackgroundEffectShapeManagerV1,
    request: manager::Request,
    data_init: &mut DataInit<'_, D>,
) where
    D: Dispatch<WlrfxBackgroundEffectShapeV1, EffectShapeObjectData> + 'static,
{
    match request {
        manager::Request::Destroy => {}
        manager::Request::GetShape { id, surface } => {
            let slot = ensure_slot(&surface);
            let mut guard = slot.0.lock().expect("effect shape lock");
            if guard.has_object {
                resource.post_error(
                    manager::Error::AlreadyConstructed,
                    "wl_surface already has a wlrfx_background_effect_shape_v1",
                );
                return;
            }
            guard.has_object = true;
            drop(guard);
            let weak = surface.downgrade();
            data_init.init(id, EffectShapeObjectData { surface: weak });
        }
    }
}

pub fn handle_shape_request(
    resource: &WlrfxBackgroundEffectShapeV1,
    request: shape::Request,
    data: &EffectShapeObjectData,
) {
    let Ok(surface) = data.surface.upgrade() else {
        resource.post_error(
            shape::Error::SurfaceDestroyed,
            "wl_surface was destroyed before wlrfx_background_effect_shape_v1",
        );
        return;
    };
    let slot = ensure_slot(&surface);
    let mut guard = slot.0.lock().expect("effect shape lock");
    match request {
        shape::Request::Destroy => {
            guard.has_object = false;
            guard.pending = Some(SurfaceEffectShapeState::Unset);
        }
        shape::Request::SetShapes { shapes } => match decode_wl_fixed_shapes(&shapes, false) {
            Ok(parsed) => {
                guard.pending = Some(SurfaceEffectShapeState::Explicit(parsed));
            }
            Err(EffectShapeDecodeError::InvalidShapes) => {
                resource.post_error(shape::Error::InvalidShapes, "invalid shape array");
            }
            Err(EffectShapeDecodeError::TooManyShapes) => {
                resource.post_error(shape::Error::TooManyShapes, "more than 16 shapes");
            }
        },
        shape::Request::SetFeatheredShapes { shapes } => {
            match decode_wl_fixed_shapes(&shapes, true) {
                Ok(parsed) => {
                    guard.pending = Some(SurfaceEffectShapeState::Explicit(parsed));
                }
                Err(EffectShapeDecodeError::InvalidShapes) => {
                    resource
                        .post_error(shape::Error::InvalidShapes, "invalid feathered shape array");
                }
                Err(EffectShapeDecodeError::TooManyShapes) => {
                    resource.post_error(shape::Error::TooManyShapes, "more than 16 shapes");
                }
            }
        }
    }
}

pub fn handle_shape_destroyed(data: &EffectShapeObjectData) {
    if let Ok(surface) = data.surface.upgrade() {
        let slot = ensure_slot(&surface);
        if let Ok(mut guard) = slot.0.lock() {
            guard.has_object = false;
            guard.pending = Some(SurfaceEffectShapeState::Unset);
        }
    }
}

/// Helper macro to delegate `wlrfx_background_effect_shape_v1` global + dispatch to `$state`.
#[macro_export]
macro_rules! delegate_effect_shape {
    ($state:ty) => {
        impl wayland_server::GlobalDispatch<
            $crate::protocols::effect_shape::generated::wlrfx_background_effect_shape_manager_v1::WlrfxBackgroundEffectShapeManagerV1,
            (),
        > for $state
        {
            fn bind(
                _state: &mut Self,
                _handle: &wayland_server::DisplayHandle,
                _client: &wayland_server::Client,
                resource: wayland_server::New<
                    $crate::protocols::effect_shape::generated::wlrfx_background_effect_shape_manager_v1::WlrfxBackgroundEffectShapeManagerV1,
                >,
                _global_data: &(),
                data_init: &mut wayland_server::DataInit<'_, Self>,
            ) {
                data_init.init(resource, ());
            }
        }

        impl wayland_server::Dispatch<
            $crate::protocols::effect_shape::generated::wlrfx_background_effect_shape_manager_v1::WlrfxBackgroundEffectShapeManagerV1,
            (),
        > for $state
        {
            fn request(
                _state: &mut Self,
                _client: &wayland_server::Client,
                resource: &$crate::protocols::effect_shape::generated::wlrfx_background_effect_shape_manager_v1::WlrfxBackgroundEffectShapeManagerV1,
                request: $crate::protocols::effect_shape::generated::wlrfx_background_effect_shape_manager_v1::Request,
                _data: &(),
                _dhandle: &wayland_server::DisplayHandle,
                data_init: &mut wayland_server::DataInit<'_, Self>,
            ) {
                $crate::protocols::effect_shape::handle_manager_request(resource, request, data_init);
            }
        }

        impl wayland_server::Dispatch<
            $crate::protocols::effect_shape::generated::wlrfx_background_effect_shape_v1::WlrfxBackgroundEffectShapeV1,
            $crate::protocols::effect_shape::EffectShapeObjectData,
        > for $state
        {
            fn request(
                _state: &mut Self,
                _client: &wayland_server::Client,
                resource: &$crate::protocols::effect_shape::generated::wlrfx_background_effect_shape_v1::WlrfxBackgroundEffectShapeV1,
                request: $crate::protocols::effect_shape::generated::wlrfx_background_effect_shape_v1::Request,
                data: &$crate::protocols::effect_shape::EffectShapeObjectData,
                _dhandle: &wayland_server::DisplayHandle,
                _data_init: &mut wayland_server::DataInit<'_, Self>,
            ) {
                $crate::protocols::effect_shape::handle_shape_request(resource, request, data);
            }

            fn destroyed(
                _state: &mut Self,
                _client: wayland_server::backend::ClientId,
                _resource: &$crate::protocols::effect_shape::generated::wlrfx_background_effect_shape_v1::WlrfxBackgroundEffectShapeV1,
                data: &$crate::protocols::effect_shape::EffectShapeObjectData,
            ) {
                $crate::protocols::effect_shape::handle_shape_destroyed(data);
            }
        }
    };
}

// Keep `compositor`, `Client`, `New` referenced cleanly across macro expansions.
const _: Option<(&Client, &New<WlrfxBackgroundEffectShapeManagerV1>)> = None;
const _: fn(&WlSurface) -> bool = |s| compositor::is_sync_subsurface(s);
