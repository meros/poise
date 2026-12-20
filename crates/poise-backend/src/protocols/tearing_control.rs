//! Server implementation of `wp_tearing_control_v1` (version 1).
//!
//! Games and video players set a presentation hint (`vsync` or `async`) per surface. The hint is
//! double-buffered and applied on `wl_surface.commit`; the DRM backend may read it to allow async
//! page flips for a fullscreen surface. Until then it is stored and exposed for diagnostics.

use std::sync::Mutex;

use smithay::wayland::compositor::with_states;
use wayland_protocols::wp::tearing_control::v1::server::wp_tearing_control_manager_v1::{
    self as manager_proto, WpTearingControlManagerV1,
};
use wayland_protocols::wp::tearing_control::v1::server::wp_tearing_control_v1::{
    self as control_proto, PresentationHint, WpTearingControlV1,
};
use wayland_server::backend::{ClientId, GlobalId};
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak,
};

/// Per-surface tearing state stored in the surface data map.
#[derive(Debug, Default)]
pub struct TearingSlot(Mutex<TearingInner>);

#[derive(Debug, Default)]
struct TearingInner {
    has_object: bool,
    pending: Option<bool>,
    committed_async: bool,
}

fn with_slot<R>(surface: &WlSurface, f: impl FnOnce(&mut TearingInner) -> R) -> R {
    with_states(surface, |states| {
        states
            .data_map
            .insert_if_missing_threadsafe(TearingSlot::default);
        let slot = states.data_map.get::<TearingSlot>().expect("just inserted");
        let mut guard = slot.0.lock().expect("tearing lock");
        f(&mut guard)
    })
}

/// Apply the pending hint on commit. Returns `true` when the surface allows tearing.
pub fn commit_surface_tearing(surface: &WlSurface) -> bool {
    with_states(surface, |states| {
        let Some(slot) = states.data_map.get::<TearingSlot>() else {
            return false;
        };
        let mut guard = slot.0.lock().expect("tearing lock");
        if let Some(pending) = guard.pending.take() {
            guard.committed_async = pending;
        }
        guard.committed_async
    })
}

/// Read the currently committed `wp_tearing_control_v1` hint for `surface` (`true` = `Async`).
#[must_use]
pub fn surface_allows_tearing(surface: &WlSurface) -> bool {
    with_states(surface, |states| {
        let Some(slot) = states.data_map.get::<TearingSlot>() else {
            return false;
        };
        let guard = slot.0.lock().expect("tearing lock");
        guard.committed_async
    })
}

pub struct TearingControlState {
    _global: GlobalId,
}

impl TearingControlState {
    pub fn new<D>(display: &DisplayHandle) -> Self
    where
        D: GlobalDispatch<WpTearingControlManagerV1, ()>
            + Dispatch<WpTearingControlManagerV1, ()>
            + Dispatch<WpTearingControlV1, Weak<WlSurface>>
            + 'static,
    {
        Self {
            _global: display.create_global::<D, WpTearingControlManagerV1, _>(1, ()),
        }
    }
}

impl<D> GlobalDispatch<WpTearingControlManagerV1, (), D> for TearingControlState
where
    D: GlobalDispatch<WpTearingControlManagerV1, ()>
        + Dispatch<WpTearingControlManagerV1, ()>
        + 'static,
{
    fn bind(
        _state: &mut D,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<WpTearingControlManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, D>,
    ) {
        data_init.init(resource, ());
    }
}

impl<D> Dispatch<WpTearingControlManagerV1, (), D> for TearingControlState
where
    D: Dispatch<WpTearingControlManagerV1, ()>
        + Dispatch<WpTearingControlV1, Weak<WlSurface>>
        + 'static,
{
    fn request(
        _state: &mut D,
        _client: &Client,
        resource: &WpTearingControlManagerV1,
        request: manager_proto::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, D>,
    ) {
        if let manager_proto::Request::GetTearingControl { id, surface } = request {
            let duplicate = with_slot(&surface, |s| std::mem::replace(&mut s.has_object, true));
            if duplicate {
                resource.post_error(
                    manager_proto::Error::TearingControlExists,
                    "wl_surface already has a wp_tearing_control_v1",
                );
                return;
            }
            data_init.init(id, surface.downgrade());
        }
    }
}

impl<D> Dispatch<WpTearingControlV1, Weak<WlSurface>, D> for TearingControlState
where
    D: Dispatch<WpTearingControlV1, Weak<WlSurface>> + 'static,
{
    fn request(
        _state: &mut D,
        _client: &Client,
        _resource: &WpTearingControlV1,
        request: control_proto::Request,
        data: &Weak<WlSurface>,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, D>,
    ) {
        let Ok(surface) = data.upgrade() else {
            return;
        };
        if let control_proto::Request::SetPresentationHint { hint } = request {
            let is_async = matches!(hint.into_result(), Ok(PresentationHint::Async));
            with_slot(&surface, |s| s.pending = Some(is_async));
        }
    }

    fn destroyed(
        _state: &mut D,
        _client: ClientId,
        _resource: &WpTearingControlV1,
        data: &Weak<WlSurface>,
    ) {
        if let Ok(surface) = data.upgrade() {
            with_slot(&surface, |s| {
                s.has_object = false;
                s.pending = Some(false);
            });
        }
    }
}

/// Delegate `wp_tearing_control_v1` dispatch to [`TearingControlState`].
#[macro_export]
macro_rules! delegate_tearing_control {
    ($ty:ty) => {
        wayland_server::delegate_global_dispatch!($ty: [
            wayland_protocols::wp::tearing_control::v1::server::wp_tearing_control_manager_v1::WpTearingControlManagerV1: ()
        ] => $crate::protocols::tearing_control::TearingControlState);
        wayland_server::delegate_dispatch!($ty: [
            wayland_protocols::wp::tearing_control::v1::server::wp_tearing_control_manager_v1::WpTearingControlManagerV1: ()
        ] => $crate::protocols::tearing_control::TearingControlState);
        wayland_server::delegate_dispatch!($ty: [
            wayland_protocols::wp::tearing_control::v1::server::wp_tearing_control_v1::WpTearingControlV1:
                wayland_server::Weak<wayland_server::protocol::wl_surface::WlSurface>
        ] => $crate::protocols::tearing_control::TearingControlState);
    };
}
