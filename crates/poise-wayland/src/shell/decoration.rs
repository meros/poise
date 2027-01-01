//! `zxdg_decoration_manager_v1`: who draws the title bar of a window.

use wayland_server::{DataInit, Resource, WEnum};

use super::toplevel::{TitleBar, TitleBarWish, ToplevelAct};
use super::wire;
use crate::dispatch::{Call, Global, Host, Interface, OfSurface, Plain};
use crate::{ClientEvent, Clients, ToplevelEvent};

impl Global for wire::ZxdgDecorationManagerV1 {
    const VERSION: u32 = 1;
}

impl Interface for wire::ZxdgDecorationManagerV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::zxdg_decoration_manager_v1::Request;
        use wire::zxdg_toplevel_decoration_v1::Error;
        let Request::GetToplevelDecoration { id, toplevel } = request else {
            return None;
        };
        let surface = *toplevel.own_data()?;
        let toplevel = call.clients.surfaces.toplevel_mut(surface);
        if toplevel.as_ref().is_some_and(|t| t.decoration.is_some()) {
            call.object
                .post_error(Error::AlreadyConstructed, "the window has a decoration");
            return None;
        }
        let decoration = H::init(new, id, surface);
        toplevel?.decoration = Some(decoration);
        let act = ToplevelAct::TitleBar(TitleBarWish::Open);
        Some(ToplevelEvent::Did { surface, act }.into())
    }
}

impl Interface for wire::ZxdgToplevelDecorationV1 {
    type Data = OfSurface;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::zxdg_toplevel_decoration_v1::{Mode, Request};
        let surface = *call.data;
        // The window may be gone, and another one on its surface.
        let toplevel = call.clients.surfaces.toplevel_mut(surface)?;
        if toplevel.decoration.as_ref() != Some(call.object) {
            return None;
        }
        let wish = match request {
            Request::SetMode {
                mode: WEnum::Value(mode),
            } => TitleBarWish::Drawn(match mode {
                Mode::ClientSide => TitleBar::App,
                _ => TitleBar::Host,
            }),
            Request::UnsetMode => TitleBarWish::Open,
            _ => return None,
        };
        let act = ToplevelAct::TitleBar(wish);
        Some(ToplevelEvent::Did { surface, act }.into())
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        object: &Self,
        surface: &OfSurface,
    ) -> Option<ClientEvent> {
        let toplevel = clients.surfaces.toplevel_mut(*surface)?;
        toplevel.decoration.take_if(|d| d == object);
        None
    }
}
