//! `zwp_primary_selection_v1`: what is marked, for the middle button.

use wayland_server::{DataInit, Resource};

use super::board::Board;
use super::choice::Actions;
use super::object::{Device, SourceObject};
use super::{OfferOf, SourceId};
use crate::dispatch::{Call, Global, Host, Interface, Plain, wire};
use crate::{ClientEvent, Clients};

impl Global for wire::ZwpPrimarySelectionDeviceManagerV1 {
    const VERSION: u32 = 1;
}

impl Interface for wire::ZwpPrimarySelectionDeviceManagerV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::zwp_primary_selection_device_manager_v1::Request;
        match request {
            Request::CreateSource { id } => {
                let selections = &mut call.clients.selections;
                let source = selections.next_source();
                let object = SourceObject::Primary(new.init(id, source));
                selections.add_source(source, object, Actions::NONE);
            }
            Request::GetDevice { id, .. } => {
                let device = new.init(id, ());
                call.clients.add_device(Device::Primary(device));
            }
            _ => {}
        }
        None
    }
}

impl Interface for wire::ZwpPrimarySelectionSourceV1 {
    type Data = SourceId;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::zwp_primary_selection_source_v1::Request;
        if let Request::Offer { mime_type } = request {
            call.clients.selections.add_type(*call.data, mime_type);
        }
        None
    }

    fn gone<H: Host>(clients: &mut Clients<H>, _: &Self, source: &SourceId) -> Option<ClientEvent> {
        clients.forget_source(*source);
        None
    }
}

impl Interface for wire::ZwpPrimarySelectionDeviceV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::zwp_primary_selection_device_v1::Request;
        if let Request::SetSelection { source, serial } = request {
            let source = source.and_then(|s| s.data::<SourceId>().copied());
            let app = call.client.id();
            (call.clients).copy(Board::Primary, &app, source, serial, call.now_ms);
        }
        None
    }

    fn gone<H: Host>(clients: &mut Clients<H>, object: &Self, (): &Plain) -> Option<ClientEvent> {
        clients.forget_device(object);
        None
    }
}

impl Interface for wire::ZwpPrimarySelectionOfferV1 {
    type Data = OfferOf;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::zwp_primary_selection_offer_v1::Request;
        if let Request::Receive { mime_type, fd } = request {
            call.clients.selections.send(*call.data, mime_type, &fd);
        }
        None
    }
}
