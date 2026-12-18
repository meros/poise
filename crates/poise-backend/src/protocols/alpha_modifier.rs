//! Server implementation of `wp_alpha_modifier_v1` (version 1).
//!
//! Lets glass clients (such as swaypplet) fade surface pixels AND compositor backdrop
//! frost/glass together via a single double-buffered multiplier.

use std::sync::{Arc, Mutex};

use smithay::wayland::compositor::with_states;
use wayland_protocols::wp::alpha_modifier::v1::server::wp_alpha_modifier_surface_v1::{
    self as alpha_surface, WpAlphaModifierSurfaceV1,
};
use wayland_protocols::wp::alpha_modifier::v1::server::wp_alpha_modifier_v1::{
    self as alpha_manager, WpAlphaModifierV1,
};
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{DataInit, Dispatch, DisplayHandle, GlobalDispatch, Resource, Weak};

#[derive(Debug)]
pub struct CachedAlphaModifier {
    pub has_object: bool,
    pub pending: Option<f32>,
    pub committed: f32,
}

impl Default for CachedAlphaModifier {
    fn default() -> Self {
        Self {
            has_object: false,
            pending: None,
            committed: 1.0,
        }
    }
}

#[derive(Debug, Default)]
pub struct SurfaceAlphaSlot(pub Mutex<CachedAlphaModifier>);

pub struct AlphaModifierGlobalState {
    _global: wayland_server::backend::GlobalId,
}

impl AlphaModifierGlobalState {
    pub fn new<D>(display: &DisplayHandle) -> Self
    where
        D: GlobalDispatch<WpAlphaModifierV1, ()>
            + Dispatch<WpAlphaModifierV1, ()>
            + Dispatch<WpAlphaModifierSurfaceV1, AlphaModifierObjectData>
            + 'static,
    {
        let global = display.create_global::<D, WpAlphaModifierV1, _>(1, ());
        Self { _global: global }
    }
}

pub struct AlphaModifierObjectData {
    surface: Weak<WlSurface>,
}

/// Apply pending `wp_alpha_modifier_v1` state on `wl_surface.commit`.
pub fn commit_surface_alpha(surface: &WlSurface) -> Option<f32> {
    with_states(surface, |states| {
        let slot = states.data_map.get::<Arc<SurfaceAlphaSlot>>()?;
        let mut guard = slot.0.lock().ok()?;
        if let Some(pending) = guard.pending.take() {
            guard.committed = pending;
        }
        Some(guard.committed)
    })
}

fn ensure_slot(surface: &WlSurface) -> Arc<SurfaceAlphaSlot> {
    with_states(surface, |states| {
        states
            .data_map
            .insert_if_missing_threadsafe(|| Arc::new(SurfaceAlphaSlot::default()));
        states
            .data_map
            .get::<Arc<SurfaceAlphaSlot>>()
            .cloned()
            .expect("just inserted")
    })
}

pub fn handle_manager_request<D>(
    resource: &WpAlphaModifierV1,
    request: alpha_manager::Request,
    data_init: &mut DataInit<'_, D>,
) where
    D: Dispatch<WpAlphaModifierSurfaceV1, AlphaModifierObjectData> + 'static,
{
    match request {
        alpha_manager::Request::Destroy => {}
        alpha_manager::Request::GetSurface { id, surface } => {
            let slot = ensure_slot(&surface);
            let mut guard = slot.0.lock().expect("alpha modifier lock");
            if guard.has_object {
                resource.post_error(
                    alpha_manager::Error::AlreadyConstructed,
                    "wl_surface already has a wp_alpha_modifier_surface_v1",
                );
                return;
            }
            guard.has_object = true;
            drop(guard);
            data_init.init(
                id,
                AlphaModifierObjectData {
                    surface: surface.downgrade(),
                },
            );
        }
        _ => {}
    }
}

pub fn handle_surface_request(
    resource: &WpAlphaModifierSurfaceV1,
    request: alpha_surface::Request,
    data: &AlphaModifierObjectData,
) {
    let Ok(surface) = data.surface.upgrade() else {
        resource.post_error(
            alpha_surface::Error::NoSurface,
            "wl_surface was destroyed before wp_alpha_modifier_surface_v1",
        );
        return;
    };
    let slot = ensure_slot(&surface);
    let mut guard = slot.0.lock().expect("alpha modifier lock");
    match request {
        alpha_surface::Request::Destroy => {
            guard.has_object = false;
            guard.pending = Some(1.0);
        }
        alpha_surface::Request::SetMultiplier { factor } => {
            guard.pending = Some((f64::from(factor) / f64::from(u32::MAX)) as f32);
        }
        _ => {}
    }
}

pub fn handle_surface_destroyed(data: &AlphaModifierObjectData) {
    if let Ok(surface) = data.surface.upgrade() {
        let slot = ensure_slot(&surface);
        if let Ok(mut guard) = slot.0.lock() {
            guard.has_object = false;
            guard.pending = Some(1.0);
        }
    }
}

#[macro_export]
macro_rules! delegate_alpha_modifier {
    ($state:ty) => {
        impl wayland_server::GlobalDispatch<
            wayland_protocols::wp::alpha_modifier::v1::server::wp_alpha_modifier_v1::WpAlphaModifierV1,
            (),
        > for $state
        {
            fn bind(
                _state: &mut Self,
                _handle: &wayland_server::DisplayHandle,
                _client: &wayland_server::Client,
                resource: wayland_server::New<
                    wayland_protocols::wp::alpha_modifier::v1::server::wp_alpha_modifier_v1::WpAlphaModifierV1,
                >,
                _global_data: &(),
                data_init: &mut wayland_server::DataInit<'_, Self>,
            ) {
                data_init.init(resource, ());
            }
        }

        impl wayland_server::Dispatch<
            wayland_protocols::wp::alpha_modifier::v1::server::wp_alpha_modifier_v1::WpAlphaModifierV1,
            (),
        > for $state
        {
            fn request(
                _state: &mut Self,
                _client: &wayland_server::Client,
                resource: &wayland_protocols::wp::alpha_modifier::v1::server::wp_alpha_modifier_v1::WpAlphaModifierV1,
                request: wayland_protocols::wp::alpha_modifier::v1::server::wp_alpha_modifier_v1::Request,
                _data: &(),
                _dhandle: &wayland_server::DisplayHandle,
                data_init: &mut wayland_server::DataInit<'_, Self>,
            ) {
                $crate::protocols::alpha_modifier::handle_manager_request(resource, request, data_init);
            }
        }

        impl wayland_server::Dispatch<
            wayland_protocols::wp::alpha_modifier::v1::server::wp_alpha_modifier_surface_v1::WpAlphaModifierSurfaceV1,
            $crate::protocols::alpha_modifier::AlphaModifierObjectData,
        > for $state
        {
            fn request(
                _state: &mut Self,
                _client: &wayland_server::Client,
                resource: &wayland_protocols::wp::alpha_modifier::v1::server::wp_alpha_modifier_surface_v1::WpAlphaModifierSurfaceV1,
                request: wayland_protocols::wp::alpha_modifier::v1::server::wp_alpha_modifier_surface_v1::Request,
                data: &$crate::protocols::alpha_modifier::AlphaModifierObjectData,
                _dhandle: &wayland_server::DisplayHandle,
                _data_init: &mut wayland_server::DataInit<'_, Self>,
            ) {
                $crate::protocols::alpha_modifier::handle_surface_request(resource, request, data);
            }

            fn destroyed(
                _state: &mut Self,
                _client: wayland_server::backend::ClientId,
                _resource: &wayland_protocols::wp::alpha_modifier::v1::server::wp_alpha_modifier_surface_v1::WpAlphaModifierSurfaceV1,
                data: &$crate::protocols::alpha_modifier::AlphaModifierObjectData,
            ) {
                $crate::protocols::alpha_modifier::handle_surface_destroyed(data);
            }
        }
    };
}
