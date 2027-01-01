//! `wl_data_device_manager`: the clipboard, and the apps' half of drag and drop.

use smithay::wayland::compositor::give_role;
use wayland_server::{DataInit, Resource, WEnum};

use super::board::Board;
use super::choice::Actions;
use super::drag::Drag;
use super::object::{Device, SourceObject};
use super::wire;
use super::{OfferOf, SourceId};
use crate::dispatch::{Call, Global, Host, Interface, Plain};
use crate::{ClientEvent, Clients, DragEvent};

/// What a surface is that shows what is dragged. Said to the copy, which refuses a second role.
const ICON_ROLE: &str = "dnd_icon";

type DndAction = wire::wl_data_device_manager::DndAction;

impl From<Actions> for DndAction {
    fn from(actions: Actions) -> Self {
        Self::from_bits_truncate(actions.bits())
    }
}

/// `None`: nobody knows what that is.
fn said(actions: WEnum<DndAction>) -> Option<Actions> {
    Actions::from_bits(actions.into_result().ok()?.bits())
}

impl Global for wire::WlDataDeviceManager {
    const VERSION: u32 = 3;
}

impl Interface for wire::WlDataDeviceManager {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::wl_data_device_manager::Request;
        match request {
            Request::CreateDataSource { id } => {
                let selections = &mut call.clients.selections;
                let source = selections.next_source();
                let object = H::init(new, id, source);
                // An old app cannot say what can be done with it: it is copied.
                let says = object.version() >= wire::wl_data_source::REQ_SET_ACTIONS_SINCE;
                let can = if says { Actions::NONE } else { Actions::COPY };
                selections.add_source(source, SourceObject::Core(object), can);
            }
            Request::GetDataDevice { id, .. } => {
                let device = H::init(new, id, ());
                call.clients.add_device(Device::Core(device));
            }
            _ => {}
        }
        None
    }
}

impl Interface for wire::WlDataSource {
    type Data = SourceId;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::wl_data_source::Request;
        let selections = &mut call.clients.selections;
        match request {
            Request::Offer { mime_type } => selections.add_type(*call.data, mime_type),
            Request::SetActions { dnd_actions } => {
                if let Some(source) = selections.sources.get_mut(call.data)
                    && let Some(actions) = said(dnd_actions)
                {
                    source.actions = actions;
                }
            }
            _ => {}
        }
        None
    }

    fn gone<H: Host>(clients: &mut Clients<H>, _: &Self, source: &SourceId) -> Option<ClientEvent> {
        let dragged = clients.forget_source(*source);
        dragged.then(|| DragEvent::SourceGone.into())
    }
}

impl Interface for wire::WlDataDevice {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::wl_data_device::{Error, Request};
        let clients = call.clients;
        match request {
            Request::SetSelection { source, serial } => {
                let source = source.and_then(|s| s.own_data().copied());
                if source.is_some_and(|source| !clients.selections.use_plainly(source)) {
                    return None;
                }
                let app = call.client.id();
                clients.copy(Board::Clipboard, &app, source, serial, call.now_ms);
                None
            }
            Request::StartDrag {
                source,
                icon,
                serial,
                ..
            } => {
                let source = source.and_then(|s| s.own_data().copied());
                let selections = &mut clients.selections;
                if let Some(source) = source
                    && !selections.waits_for_window(source)
                    && !selections.use_plainly(source)
                {
                    return None;
                }
                if icon
                    .as_ref()
                    .is_some_and(|icon| give_role(icon, ICON_ROLE).is_err())
                {
                    let why = "Given surface already has an other role";
                    call.object.post_error(Error::Role, why);
                    return None;
                }
                selections.asked = Some(Drag::new(source, call.client.id()));
                let icon = icon.map(|icon| clients.surfaces.name(&icon));
                Some(DragEvent::Asked { serial, icon }.into())
            }
            _ => None,
        }
    }

    fn gone<H: Host>(clients: &mut Clients<H>, object: &Self, (): &Plain) -> Option<ClientEvent> {
        clients.forget_device(object);
        None
    }
}

impl Interface for wire::WlDataOffer {
    type Data = OfferOf;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::wl_data_offer::{Error, Request};
        let selections = &mut call.clients.selections;
        match request {
            Request::Accept { mime_type, .. } => selections.accept(*call.data, mime_type),
            Request::Receive { mime_type, fd } => selections.send(*call.data, mime_type, &fd),
            Request::SetActions {
                dnd_actions,
                preferred_action,
            } => {
                let best = said(preferred_action).unwrap_or_default();
                if !best.is_one_at_most() {
                    let why = "Invalid preferred action.";
                    call.object.post_error(Error::InvalidAction, why);
                    return None;
                }
                let wanted = said(dnd_actions).unwrap_or_default();
                selections.choose(*call.data, wanted, best);
            }
            Request::Finish => {
                if let Err(why) = selections.finish(*call.data) {
                    call.object.post_error(Error::InvalidFinish, why);
                }
            }
            _ => {}
        }
        None
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        object: &Self,
        offer: &OfferOf,
    ) -> Option<ClientEvent> {
        clients.selections.offer_gone(*offer, object);
        None
    }
}
