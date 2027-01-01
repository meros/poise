//! `ext_data_control_v1`, and `zwlr_data_control_v1`, which it was made from: clipboard managers. They
//! read and copy without the keyboard, so no app in a sandbox gets one.

use wayland_server::{DataInit, Resource};

use super::board::Board;
use super::choice::Actions;
use super::object::{Device, SourceObject};
use super::{OfferOf, SourceId};
use crate::dispatch::{Audience, Call, Global, Host, Interface, Plain, wire};
use crate::{ClientEvent, Clients};

/// The two differ in their names.
macro_rules! data_control {
    (
        $kind:ident $version:literal:
        $manager:ident $manager_requests:ident
        $source:ident $source_requests:ident
        $device:ident $device_requests:ident
        $offer:ident $offer_requests:ident
    ) => {
        impl Global for wire::$manager {
            const VERSION: u32 = $version;
            const AUDIENCE: Audience = Audience::Trusted;
        }

        impl Interface for wire::$manager {
            type Data = Plain;

            fn request<H: Host>(
                call: Call<'_, Self, H>,
                request: Self::Request,
                new: &mut DataInit<'_, H>,
            ) -> Option<ClientEvent> {
                use wire::$manager_requests::Request;
                match request {
                    Request::CreateDataSource { id } => {
                        let selections = &mut call.clients.selections;
                        let source = selections.next_source();
                        let object = SourceObject::$kind(new.init(id, source));
                        selections.add_source(source, object, Actions::NONE);
                    }
                    Request::GetDataDevice { id, .. } => {
                        let device = new.init(id, ());
                        call.clients.add_device(Device::$kind(device));
                    }
                    _ => {}
                }
                None
            }
        }

        impl Interface for wire::$source {
            type Data = SourceId;

            fn request<H: Host>(
                call: Call<'_, Self, H>,
                request: Self::Request,
                _: &mut DataInit<'_, H>,
            ) -> Option<ClientEvent> {
                use wire::$source_requests::Request;
                if let Request::Offer { mime_type } = request {
                    call.clients.selections.add_type(*call.data, mime_type);
                }
                None
            }

            fn gone<H: Host>(
                clients: &mut Clients<H>,
                _: &Self,
                source: &SourceId,
            ) -> Option<ClientEvent> {
                clients.forget_source(*source);
                None
            }
        }

        impl Interface for wire::$device {
            type Data = Plain;

            fn request<H: Host>(
                call: Call<'_, Self, H>,
                request: Self::Request,
                _: &mut DataInit<'_, H>,
            ) -> Option<ClientEvent> {
                use wire::$device_requests::Request;
                let (board, source) = match request {
                    Request::SetSelection { source } => (Board::Clipboard, source),
                    Request::SetPrimarySelection { source } => (Board::Primary, source),
                    _ => return None,
                };
                let source = source.and_then(|s| s.data::<SourceId>().copied());
                call.clients.put(board, source);
                None
            }

            fn gone<H: Host>(
                clients: &mut Clients<H>,
                object: &Self,
                (): &Plain,
            ) -> Option<ClientEvent> {
                clients.forget_device(object);
                None
            }
        }

        impl Interface for wire::$offer {
            type Data = OfferOf;

            fn request<H: Host>(
                call: Call<'_, Self, H>,
                request: Self::Request,
                _: &mut DataInit<'_, H>,
            ) -> Option<ClientEvent> {
                use wire::$offer_requests::Request;
                if let Request::Receive { mime_type, fd } = request {
                    call.clients.selections.send(*call.data, mime_type, &fd);
                }
                None
            }
        }
    };
}

data_control! {
    Ext 1:
    ExtDataControlManagerV1 ext_data_control_manager_v1
    ExtDataControlSourceV1 ext_data_control_source_v1
    ExtDataControlDeviceV1 ext_data_control_device_v1
    ExtDataControlOfferV1 ext_data_control_offer_v1
}

data_control! {
    Wlr 2:
    ZwlrDataControlManagerV1 zwlr_data_control_manager_v1
    ZwlrDataControlSourceV1 zwlr_data_control_source_v1
    ZwlrDataControlDeviceV1 zwlr_data_control_device_v1
    ZwlrDataControlOfferV1 zwlr_data_control_offer_v1
}
