//! Spec-compliant `zwlr_layer_shell_v1` (version 4) server implementation.
//!
//! Replaces Smithay 0.7's built-in handler which leaves an active `pre_commit_hook` after
//! `zwlr_layer_surface_v1.destroy`, causing a spurious `InvalidSize` protocol error when
//! `gtk4-layer-shell` (used by `swaypplet`) unmaps a hidden layer window with
//! `destroy() -> attach(null) -> commit()`.

use std::sync::{Arc, Mutex};

use poise_types::{
    LayerAnchor, LayerExclusiveZone, LayerKeyboardInteractivity, LayerMargins, LayerPlane,
};
use smithay::utils::SERIAL_COUNTER;
use smithay::wayland::compositor::with_states;
use wayland_protocols::xdg::shell::server::xdg_popup::XdgPopup;
use wayland_protocols_wlr::layer_shell::v1::server::zwlr_layer_shell_v1::{
    self as shell, ZwlrLayerShellV1,
};
use wayland_protocols_wlr::layer_shell::v1::server::zwlr_layer_surface_v1::{
    self as surface_proto, ZwlrLayerSurfaceV1,
};
use wayland_server::protocol::wl_output::WlOutput;
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{DataInit, Dispatch, DisplayHandle, GlobalDispatch, Resource, WEnum, Weak};

/// Double-buffered client-requested layer surface configuration.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LayerSurfaceConfig {
    pub size: (i32, i32),
    pub anchor: LayerAnchor,
    pub margins: LayerMargins,
    pub exclusive_zone: LayerExclusiveZone,
    pub keyboard_interactivity: LayerKeyboardInteractivity,
    pub layer: LayerPlane,
}

#[derive(Debug, Default)]
pub struct LayerSurfaceSlotInner {
    pub active: bool,
    pub pending: LayerSurfaceConfig,
    pub current: LayerSurfaceConfig,
    pub initial_configure_sent: bool,
    pub last_sent_size: Option<(u32, u32)>,
}

#[derive(Debug, Default)]
pub struct LayerSurfaceSlot(pub Mutex<LayerSurfaceSlotInner>);

/// Handle to one live `zwlr_layer_surface_v1`.
#[derive(Debug, Clone)]
pub struct PoiseLayerSurface {
    wl_surface: WlSurface,
    shell_surface: ZwlrLayerSurfaceV1,
}

impl PoiseLayerSurface {
    #[must_use]
    pub fn wl_surface(&self) -> &WlSurface {
        &self.wl_surface
    }

    #[must_use]
    pub fn shell_surface(&self) -> &ZwlrLayerSurfaceV1 {
        &self.shell_surface
    }

    #[must_use]
    pub fn is_alive(&self) -> bool {
        self.wl_surface.is_alive() && self.shell_surface.is_alive()
    }

    /// Read the last committed layer surface configuration.
    #[must_use]
    pub fn current_config(&self) -> LayerSurfaceConfig {
        with_states(&self.wl_surface, |states| {
            states
                .data_map
                .get::<Arc<LayerSurfaceSlot>>()
                .and_then(|s| s.0.lock().ok())
                .map_or_else(LayerSurfaceConfig::default, |g| g.current)
        })
    }

    /// Send `zwlr_layer_surface_v1.configure(serial, width, height)` if this is the initial
    /// configure or if `(width, height)` changed since the last configure.
    pub fn send_configure_if_needed(&self, width: u32, height: u32) {
        if !self.shell_surface.is_alive() {
            return;
        }
        let slot = ensure_slot(&self.wl_surface);
        let mut guard = slot.0.lock().expect("layer slot lock");
        if !guard.active {
            return;
        }
        if !guard.initial_configure_sent || guard.last_sent_size != Some((width, height)) {
            guard.initial_configure_sent = true;
            guard.last_sent_size = Some((width, height));
            drop(guard);
            let serial: u32 = SERIAL_COUNTER.next_serial().into();
            self.shell_surface.configure(serial, width, height);
        }
    }

    pub fn send_closed(&self) {
        if self.shell_surface.is_alive() {
            self.shell_surface.closed();
        }
    }
}

/// Global state for `zwlr_layer_shell_v1`.
pub struct LayerShellGlobalState {
    _global: wayland_server::backend::GlobalId,
}

impl LayerShellGlobalState {
    pub fn new<D>(display: &DisplayHandle) -> Self
    where
        D: GlobalDispatch<ZwlrLayerShellV1, ()>
            + Dispatch<ZwlrLayerShellV1, ()>
            + Dispatch<ZwlrLayerSurfaceV1, LayerSurfaceObjectData>
            + PoiseLayerShellHandler
            + 'static,
    {
        let global = display.create_global::<D, ZwlrLayerShellV1, _>(4, ());
        Self { _global: global }
    }
}

pub struct LayerSurfaceObjectData {
    pub surface: Weak<WlSurface>,
}

/// Compositor callbacks for `zwlr_layer_shell_v1`.
pub trait PoiseLayerShellHandler: Sized {
    fn new_layer_surface(
        &mut self,
        surface: PoiseLayerSurface,
        output: Option<WlOutput>,
        layer: LayerPlane,
        namespace: String,
    );

    /// `zwlr_layer_surface_v1.get_popup`: `popup` (made with a null parent) gets the layer
    /// surface `parent` as its parent. GTK4 with gtk4-layer-shell opens every popover this way.
    fn new_layer_popup(&mut self, parent: WlSurface, popup: &XdgPopup);

    /// The role object is gone, by request or because its client died. Its `wl_surface` may be
    /// dead already. Can be called more than once for the same object.
    fn layer_destroyed(&mut self, shell_surface: &ZwlrLayerSurfaceV1);
}

fn ensure_slot(surface: &WlSurface) -> Arc<LayerSurfaceSlot> {
    with_states(surface, |states| {
        states
            .data_map
            .insert_if_missing_threadsafe(|| Arc::new(LayerSurfaceSlot::default()));
        states
            .data_map
            .get::<Arc<LayerSurfaceSlot>>()
            .cloned()
            .expect("just inserted")
    })
}

/// Apply double-buffered pending `zwlr_layer_surface_v1` state on `wl_surface.commit`.
///
/// Returns `Some(config)` if the surface currently has an active layer-shell role,
/// or `None` if it is not an active layer surface (or its role was already destroyed).
/// Apply the pending state of a layer surface on commit. Returns whether anything is new for
/// the layout: the state changed, or the surface has not been configured yet.
pub fn commit_layer_surface_state(surface: &WlSurface) -> Option<bool> {
    with_states(surface, |states| {
        let slot = states.data_map.get::<Arc<LayerSurfaceSlot>>()?;
        let mut guard = slot.0.lock().ok()?;
        if !guard.active {
            return None;
        }
        let changed = guard.current != guard.pending || !guard.initial_configure_sent;
        guard.current = guard.pending;
        Some(changed)
    })
}

pub fn handle_shell_request<D>(
    state: &mut D,
    resource: &ZwlrLayerShellV1,
    request: shell::Request,
    data_init: &mut DataInit<'_, D>,
) where
    D: Dispatch<ZwlrLayerSurfaceV1, LayerSurfaceObjectData> + PoiseLayerShellHandler + 'static,
{
    match request {
        shell::Request::Destroy => {}
        shell::Request::GetLayerSurface {
            id,
            surface,
            output,
            layer,
            namespace,
        } => {
            let Some(plane) = decode_layer(layer) else {
                resource.post_error(shell::Error::InvalidLayer, "invalid layer value");
                return;
            };
            let slot = ensure_slot(&surface);
            {
                let mut guard = slot.0.lock().expect("layer slot lock");
                if guard.active {
                    resource.post_error(
                        shell::Error::Role,
                        "wl_surface already has a zwlr_layer_surface_v1",
                    );
                    return;
                }
                *guard = LayerSurfaceSlotInner {
                    active: true,
                    pending: LayerSurfaceConfig {
                        layer: plane,
                        ..LayerSurfaceConfig::default()
                    },
                    current: LayerSurfaceConfig {
                        layer: plane,
                        ..LayerSurfaceConfig::default()
                    },
                    initial_configure_sent: false,
                    last_sent_size: None,
                };
            }
            let shell_surface = data_init.init(
                id,
                LayerSurfaceObjectData {
                    surface: surface.downgrade(),
                },
            );
            let handle = PoiseLayerSurface {
                wl_surface: surface,
                shell_surface,
            };
            state.new_layer_surface(handle, output, plane, namespace);
        }
        _ => {}
    }
}

pub fn handle_layer_surface_request<D>(
    state: &mut D,
    resource: &ZwlrLayerSurfaceV1,
    request: surface_proto::Request,
    data: &LayerSurfaceObjectData,
) where
    D: PoiseLayerShellHandler,
{
    // Without a live `wl_surface` there is no state to change; `Destroy` is then handled by
    // `handle_layer_surface_destroyed`.
    let Ok(surface) = data.surface.upgrade() else {
        return;
    };
    let slot = ensure_slot(&surface);
    match request {
        surface_proto::Request::SetSize { width, height } => {
            let mut guard = slot.0.lock().expect("layer slot lock");
            guard.pending.size = (width as i32, height as i32);
        }
        surface_proto::Request::SetAnchor { anchor } => {
            let WEnum::Value(a) = anchor else {
                resource.post_error(surface_proto::Error::InvalidAnchor, "invalid anchor");
                return;
            };
            let mut guard = slot.0.lock().expect("layer slot lock");
            guard.pending.anchor = LayerAnchor(a.bits());
        }
        surface_proto::Request::SetExclusiveZone { zone } => {
            let mut guard = slot.0.lock().expect("layer slot lock");
            guard.pending.exclusive_zone = if zone > 0 {
                LayerExclusiveZone::Exclusive(zone as f32)
            } else if zone == 0 {
                LayerExclusiveZone::Neutral
            } else {
                LayerExclusiveZone::DontCare
            };
        }
        surface_proto::Request::SetMargin {
            top,
            right,
            bottom,
            left,
        } => {
            let mut guard = slot.0.lock().expect("layer slot lock");
            guard.pending.margins = LayerMargins {
                top: top as f32,
                right: right as f32,
                bottom: bottom as f32,
                left: left as f32,
            };
        }
        surface_proto::Request::SetKeyboardInteractivity {
            keyboard_interactivity,
        } => {
            let kb = match keyboard_interactivity {
                WEnum::Value(surface_proto::KeyboardInteractivity::None) => {
                    LayerKeyboardInteractivity::None
                }
                WEnum::Value(surface_proto::KeyboardInteractivity::Exclusive) => {
                    LayerKeyboardInteractivity::Exclusive
                }
                WEnum::Value(surface_proto::KeyboardInteractivity::OnDemand) => {
                    LayerKeyboardInteractivity::OnDemand
                }
                _ => {
                    resource.post_error(
                        surface_proto::Error::InvalidKeyboardInteractivity,
                        "invalid keyboard interactivity",
                    );
                    return;
                }
            };
            let mut guard = slot.0.lock().expect("layer slot lock");
            guard.pending.keyboard_interactivity = kb;
        }
        surface_proto::Request::SetLayer { layer } => {
            let Some(plane) = decode_layer(layer) else {
                resource.post_error(shell::Error::InvalidLayer, "invalid layer value");
                return;
            };
            let mut guard = slot.0.lock().expect("layer slot lock");
            guard.pending.layer = plane;
        }
        surface_proto::Request::AckConfigure { .. } => {}
        surface_proto::Request::GetPopup { popup } => state.new_layer_popup(surface, &popup),
        surface_proto::Request::Destroy => {
            {
                let mut guard = slot.0.lock().expect("layer slot lock");
                guard.active = false;
            }
            state.layer_destroyed(resource);
        }
        _ => {}
    }
}

pub fn handle_layer_surface_destroyed<D>(
    state: &mut D,
    resource: &ZwlrLayerSurfaceV1,
    data: &LayerSurfaceObjectData,
) where
    D: PoiseLayerShellHandler,
{
    if let Ok(surface) = data.surface.upgrade() {
        let slot = ensure_slot(&surface);
        slot.0.lock().expect("layer slot lock").active = false;
    }
    // Never depend on the upgrade above: when a client disconnects, the backend drops the whole
    // client before it runs the destructors, so every `Weak::upgrade` fails here.
    state.layer_destroyed(resource);
}

fn decode_layer(layer: WEnum<shell::Layer>) -> Option<LayerPlane> {
    match layer {
        WEnum::Value(shell::Layer::Background) => Some(LayerPlane::Background),
        WEnum::Value(shell::Layer::Bottom) => Some(LayerPlane::Bottom),
        WEnum::Value(shell::Layer::Top) => Some(LayerPlane::Top),
        WEnum::Value(shell::Layer::Overlay) => Some(LayerPlane::Overlay),
        _ => None,
    }
}

#[macro_export]
macro_rules! delegate_poise_layer_shell {
    ($state:ty) => {
        impl wayland_server::GlobalDispatch<
            wayland_protocols_wlr::layer_shell::v1::server::zwlr_layer_shell_v1::ZwlrLayerShellV1,
            (),
        > for $state
        {
            fn bind(
                _state: &mut Self,
                _handle: &wayland_server::DisplayHandle,
                _client: &wayland_server::Client,
                resource: wayland_server::New<
                    wayland_protocols_wlr::layer_shell::v1::server::zwlr_layer_shell_v1::ZwlrLayerShellV1,
                >,
                _global_data: &(),
                data_init: &mut wayland_server::DataInit<'_, Self>,
            ) {
                data_init.init(resource, ());
            }

            // Overlays and exclusive keyboard focus could imitate the lock screen or a prompt.
            fn can_view(client: wayland_server::Client, _global_data: &()) -> bool {
                $crate::desktop_compat::is_unsandboxed(&client)
            }
        }

        impl wayland_server::Dispatch<
            wayland_protocols_wlr::layer_shell::v1::server::zwlr_layer_shell_v1::ZwlrLayerShellV1,
            (),
        > for $state
        {
            fn request(
                state: &mut Self,
                _client: &wayland_server::Client,
                resource: &wayland_protocols_wlr::layer_shell::v1::server::zwlr_layer_shell_v1::ZwlrLayerShellV1,
                request: wayland_protocols_wlr::layer_shell::v1::server::zwlr_layer_shell_v1::Request,
                _data: &(),
                _dhandle: &wayland_server::DisplayHandle,
                data_init: &mut wayland_server::DataInit<'_, Self>,
            ) {
                $crate::protocols::layer_shell::handle_shell_request(
                    state,
                    resource,
                    request,
                    data_init,
                );
            }
        }

        impl wayland_server::Dispatch<
            wayland_protocols_wlr::layer_shell::v1::server::zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
            $crate::protocols::layer_shell::LayerSurfaceObjectData,
        > for $state
        {
            fn request(
                state: &mut Self,
                _client: &wayland_server::Client,
                resource: &wayland_protocols_wlr::layer_shell::v1::server::zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
                request: wayland_protocols_wlr::layer_shell::v1::server::zwlr_layer_surface_v1::Request,
                data: &$crate::protocols::layer_shell::LayerSurfaceObjectData,
                _dhandle: &wayland_server::DisplayHandle,
                _data_init: &mut wayland_server::DataInit<'_, Self>,
            ) {
                $crate::protocols::layer_shell::handle_layer_surface_request(
                    state,
                    resource,
                    request,
                    data,
                );
            }

            fn destroyed(
                state: &mut Self,
                _client: wayland_server::backend::ClientId,
                resource: &wayland_protocols_wlr::layer_shell::v1::server::zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
                data: &$crate::protocols::layer_shell::LayerSurfaceObjectData,
            ) {
                $crate::protocols::layer_shell::handle_layer_surface_destroyed(
                    state, resource, data,
                );
            }
        }
    };
}
