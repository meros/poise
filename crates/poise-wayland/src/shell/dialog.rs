//! `xdg_wm_dialog_v1`: a window that its parent waits for.

use wayland_server::{DataInit, Resource};

use super::toplevel::ToplevelAct;
use super::wire;
use crate::dispatch::{Call, Global, Host, Interface, OfSurface, Plain};
use crate::{ClientEvent, Clients, ToplevelEvent};

impl Global for wire::XdgWmDialogV1 {
    const VERSION: u32 = 1;
}

impl Interface for wire::XdgWmDialogV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::xdg_wm_dialog_v1::{Error, Request};
        let Request::GetXdgDialog { id, toplevel } = request else {
            return None;
        };
        let surface = *toplevel.own_data()?;
        let toplevel = call.clients.surfaces.toplevel_mut(surface);
        if toplevel.as_ref().is_some_and(|t| t.dialog.is_some()) {
            call.object
                .post_error(Error::AlreadyUsed, "the window is a dialog already");
            return None;
        }
        let dialog = H::init(new, id, surface);
        toplevel?.dialog = Some(dialog);
        None
    }
}

impl Interface for wire::XdgDialogV1 {
    type Data = OfSurface;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::xdg_dialog_v1::Request;
        let modal = match request {
            Request::SetModal => true,
            Request::UnsetModal => false,
            _ => return None,
        };
        set_modal(call.clients, call.object, *call.data, modal)
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        object: &Self,
        surface: &OfSurface,
    ) -> Option<ClientEvent> {
        let event = set_modal(clients, object, *surface, false);
        let toplevel = clients.surfaces.toplevel_mut(*surface)?;
        toplevel.dialog.take_if(|d| d == object);
        event
    }
}

fn set_modal<H>(
    clients: &mut Clients<H>,
    object: &wire::XdgDialogV1,
    surface: OfSurface,
    modal: bool,
) -> Option<ClientEvent> {
    // The window may be gone, and another one on its surface.
    let toplevel = clients.surfaces.toplevel_mut(surface)?;
    if toplevel.dialog.as_ref() != Some(object) || toplevel.modal == modal {
        return None;
    }
    toplevel.modal = modal;
    let act = ToplevelAct::Modal(modal);
    Some(ToplevelEvent::Did { surface, act }.into())
}
