//! Clipboard, primary selection and drag and drop.

use std::os::fd::{AsFd, OwnedFd};
use std::time::Instant;

use smithay::input::Seat;
use smithay::reexports::wayland_protocols::wp::primary_selection::zv1::server::zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1;
use smithay::reexports::wayland_protocols::wp::primary_selection::zv1::server::zwp_primary_selection_device_v1::{self, ZwpPrimarySelectionDeviceV1};
use smithay::reexports::wayland_protocols::wp::primary_selection::zv1::server::zwp_primary_selection_source_v1::{self, ZwpPrimarySelectionSourceV1};
use smithay::reexports::wayland_server::backend::{ClientId, ObjectId};
use smithay::reexports::wayland_server::protocol::wl_data_device::{self, WlDataDevice};
use smithay::reexports::wayland_server::protocol::wl_data_device_manager::WlDataDeviceManager;
use smithay::reexports::wayland_server::protocol::wl_data_source::{self, WlDataSource};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle, Resource, delegate_dispatch, delegate_global_dispatch};
use smithay::wayland::selection::data_device::{self, ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, DataDeviceUserData, DataSourceUserData};
use smithay::wayland::selection::primary_selection::{self, PrimaryDeviceManagerGlobalData, PrimaryDeviceUserData, PrimarySelectionHandler, PrimarySelectionState, PrimarySourceUserData};
use smithay::wayland::selection::{SelectionHandler, SelectionSource, SelectionTarget};

use super::PoiseState;

/// A selection that Poise offers for an app. Smithay takes a selection only from the app with the
/// keyboard focus, which need not be the one that copied: an app that had a clipboard before a
/// switch, or one that copies just after it lost the keyboard (see [`crate::selection_focus`]).
#[derive(Debug, Clone, PartialEq)]
pub enum RestoredSource {
    Clipboard(WlDataSource),
    Primary(ZwpPrimarySelectionSourceV1),
}

impl RestoredSource {
    fn send(&self, mime_type: String, fd: &OwnedFd) {
        match self {
            Self::Clipboard(s) if s.is_alive() => s.send(mime_type, fd.as_fd()),
            Self::Primary(s) if s.is_alive() => s.send(mime_type, fd.as_fd()),
            _ => {}
        }
    }

    fn cancel(&self) {
        match self {
            Self::Clipboard(s) if s.is_alive() => s.cancelled(),
            Self::Primary(s) if s.is_alive() => s.cancelled(),
            _ => {}
        }
    }

    fn is_alive(&self) -> bool {
        match self {
            Self::Clipboard(s) => s.is_alive(),
            Self::Primary(s) => s.is_alive(),
        }
    }
}

impl PoiseState {
    fn adopt_selection(&mut self, source: RestoredSource) {
        let (dh, seat) = (self.display_handle.clone(), self.seat.clone());
        let ty = match &source {
            RestoredSource::Clipboard(_) => SelectionTarget::Clipboard,
            RestoredSource::Primary(_) => SelectionTarget::Primary,
        };
        self.drop_restored_selection(ty);
        match &source {
            RestoredSource::Clipboard(s) => {
                let types = data_device::with_source_metadata(s, |m| m.mime_types.clone());
                let types = types.unwrap_or_default();
                data_device::set_data_device_selection(&dh, &seat, types, source.clone());
            }
            RestoredSource::Primary(s) => {
                let types = self.primary_offers.remove(&s.id()).unwrap_or_default();
                primary_selection::set_primary_selection(&dh, &seat, types, source.clone());
            }
        }
        self.restored_selections.push((ty, source));
    }

    fn drop_restored_selection(&mut self, ty: SelectionTarget) {
        self.restored_selections.retain(|(t, source)| {
            if *t == ty {
                source.cancel();
            }
            *t != ty
        });
    }

    /// Withdraw what closed apps had copied, and tell the others.
    pub(crate) fn clear_dead_selections(&mut self) {
        smithay::wayland::selection::clear_dead_selections(&self.display_handle, &self.seat);
        let dead = |(ty, s): &(SelectionTarget, RestoredSource)| (!s.is_alive()).then_some(*ty);
        let dead: Vec<SelectionTarget> = self.restored_selections.iter().filter_map(dead).collect();
        for ty in dead {
            self.drop_restored_selection(ty);
            let (dh, seat) = (self.display_handle.clone(), self.seat.clone());
            match ty {
                SelectionTarget::Clipboard => data_device::clear_data_device_selection(&dh, &seat),
                SelectionTarget::Primary => primary_selection::clear_primary_selection(&dh, &seat),
            }
        }
    }

    /// Whether Poise takes a `set_selection` from `client` itself: it does not have the keyboard,
    /// but it held it when `serial` was given out, a short while ago, and the selection is not
    /// older than the current one. A request that goes on to Smithay is noted when Smithay takes
    /// it (the client has the keyboard).
    fn adopts_selection(
        &mut self,
        client: &Client,
        device: &ObjectId,
        ty: SelectionTarget,
        serial: u32,
    ) -> bool {
        let serial = smithay::utils::Serial::from(serial);
        let focused = self
            .seat
            .get_keyboard()
            .is_some_and(|k| k.client_of_object_has_focus(device));
        if focused {
            self.focus_log.taken(ty, serial);
            return false;
        }
        let adopt = self.focus_log.held(&client.id(), serial, Instant::now())
            && self.focus_log.in_order(ty, serial);
        if adopt {
            self.focus_log.taken(ty, serial);
        }
        adopt
    }
}

impl SelectionHandler for PoiseState {
    type SelectionUserData = RestoredSource;

    fn new_selection(
        &mut self,
        ty: SelectionTarget,
        _source: Option<SelectionSource>,
        _seat: Seat<Self>,
    ) {
        self.drop_restored_selection(ty);
    }

    fn send_selection(
        &mut self,
        _ty: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
        _seat: Seat<Self>,
        source: &RestoredSource,
    ) {
        source.send(mime_type, &fd);
    }
}

impl Dispatch<WlDataDevice, DataDeviceUserData> for PoiseState {
    fn request(
        state: &mut Self,
        client: &Client,
        device: &WlDataDevice,
        request: wl_data_device::Request,
        data: &DataDeviceUserData,
        display: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let source = match &request {
            wl_data_device::Request::StartDrag { source, .. }
            | wl_data_device::Request::SetSelection { source, .. } => source.as_ref(),
            _ => None,
        };
        if let Some(source) = source {
            if let wl_data_device::Request::StartDrag { icon, serial, .. } = &request
                && state.toplevel_drag.waits(source)
            {
                state.start_app_drag(device, source, icon.clone(), *serial);
                return;
            }
            if !state.toplevel_drag.use_otherwise(source) {
                return;
            }
            if let wl_data_device::Request::StartDrag { serial, .. } = &request {
                let serial = (*serial).into();
                let begins = (state.seat.get_pointer()).is_some_and(|p| p.has_grab(serial));
                state.plain_drag = begins.then(|| (source.clone(), serial));
            }
        }
        if let wl_data_device::Request::SetSelection { source, .. } = &request
            && state.is_returning(client)
        {
            if let Some(source) = source {
                state.adopt_selection(RestoredSource::Clipboard(source.clone()));
            }
            return;
        }
        if let wl_data_device::Request::SetSelection {
            source: Some(source),
            serial,
        } = &request
            && state.adopts_selection(client, &device.id(), SelectionTarget::Clipboard, *serial)
        {
            state.adopt_selection(RestoredSource::Clipboard(source.clone()));
            return;
        }
        <DataDeviceState as Dispatch<WlDataDevice, DataDeviceUserData, Self>>::request(
            state, client, device, request, data, display, data_init,
        );
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        device: &WlDataDevice,
        data: &DataDeviceUserData,
    ) {
        <DataDeviceState as Dispatch<WlDataDevice, DataDeviceUserData, Self>>::destroyed(
            state, client, device, data,
        );
    }
}

impl Dispatch<ZwpPrimarySelectionSourceV1, PrimarySourceUserData> for PoiseState {
    fn request(
        state: &mut Self,
        client: &Client,
        source: &ZwpPrimarySelectionSourceV1,
        request: zwp_primary_selection_source_v1::Request,
        data: &PrimarySourceUserData,
        display: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwp_primary_selection_source_v1::Request::Offer { mime_type } = &request {
            let types = state.primary_offers.entry(source.id()).or_default();
            types.push(mime_type.clone());
        }
        <PrimarySelectionState as Dispatch<_, PrimarySourceUserData, Self>>::request(
            state, client, source, request, data, display, data_init,
        );
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        source: &ZwpPrimarySelectionSourceV1,
        data: &PrimarySourceUserData,
    ) {
        state.primary_offers.remove(&source.id());
        <PrimarySelectionState as Dispatch<_, PrimarySourceUserData, Self>>::destroyed(
            state, client, source, data,
        );
    }
}

impl Dispatch<ZwpPrimarySelectionDeviceV1, PrimaryDeviceUserData> for PoiseState {
    fn request(
        state: &mut Self,
        client: &Client,
        device: &ZwpPrimarySelectionDeviceV1,
        request: zwp_primary_selection_device_v1::Request,
        data: &PrimaryDeviceUserData,
        display: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwp_primary_selection_device_v1::Request::SetSelection { source, .. } = &request
            && state.is_returning(client)
        {
            if let Some(source) = source {
                state.adopt_selection(RestoredSource::Primary(source.clone()));
            }
            return;
        }
        if let zwp_primary_selection_device_v1::Request::SetSelection {
            source: Some(source),
            serial,
        } = &request
            && state.adopts_selection(client, &device.id(), SelectionTarget::Primary, *serial)
        {
            state.adopt_selection(RestoredSource::Primary(source.clone()));
            return;
        }
        <PrimarySelectionState as Dispatch<
            ZwpPrimarySelectionDeviceV1,
            PrimaryDeviceUserData,
            Self,
        >>::request(state, client, device, request, data, display, data_init);
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        device: &ZwpPrimarySelectionDeviceV1,
        data: &PrimaryDeviceUserData,
    ) {
        <PrimarySelectionState as Dispatch<_, PrimaryDeviceUserData, Self>>::destroyed(
            state, client, device, data,
        );
    }
}

impl DataDeviceHandler for PoiseState {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device_state
    }
}

impl PrimarySelectionHandler for PoiseState {
    fn primary_selection_state(&self) -> &PrimarySelectionState {
        &self.primary_selection_state
    }
}

impl ClientDndGrabHandler for PoiseState {
    fn started(
        &mut self,
        _source: Option<smithay::reexports::wayland_server::protocol::wl_data_source::WlDataSource>,
        icon: Option<WlSurface>,
        _seat: Seat<Self>,
    ) {
        if let Some(icon) = icon {
            self.start_dnd_icon(icon);
        }
    }

    fn dropped(&mut self, _target: Option<WlSurface>, _validated: bool, _seat: Seat<Self>) {
        self.end_dnd_icon();
    }
}

impl Dispatch<WlDataSource, DataSourceUserData> for PoiseState {
    fn request(
        state: &mut Self,
        client: &Client,
        source: &WlDataSource,
        request: wl_data_source::Request,
        data: &DataSourceUserData,
        display: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        <DataDeviceState as Dispatch<WlDataSource, DataSourceUserData, Self>>::request(
            state, client, source, request, data, display, data_init,
        );
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        source: &WlDataSource,
        data: &DataSourceUserData,
    ) {
        state.drag_source_destroyed(&source.id());
        <DataDeviceState as Dispatch<WlDataSource, DataSourceUserData, Self>>::destroyed(
            state, client, source, data,
        );
    }
}

delegate_global_dispatch!(PoiseState: [WlDataDeviceManager: ()] => DataDeviceState);
delegate_dispatch!(PoiseState: [WlDataDeviceManager: ()] => DataDeviceState);
delegate_global_dispatch!(PoiseState: [ZwpPrimarySelectionDeviceManagerV1: PrimaryDeviceManagerGlobalData] => PrimarySelectionState);
delegate_dispatch!(PoiseState: [ZwpPrimarySelectionDeviceManagerV1: ()] => PrimarySelectionState);
