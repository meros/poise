//! `xdg_popup`: menus, tooltips and the like.

use poise_types::SurfaceId;
use wayland_server::{DataInit, Resource};

use super::configures::Configures;
use super::wire;
use super::xdg::{ShellSaid, role_ended};
use super::{Place, Positioner};
use crate::dispatch::{Call, Host, Interface, OfSurface};
use crate::{ClientEvent, Clients, PopupEvent, Serial, Surfaces};

/// A surface that is a menu.
#[derive(Debug)]
pub(crate) struct Popup {
    object: wire::XdgPopup,
    pub(super) xdg: wire::XdgSurface,
    parent: Option<SurfaceId>,
    /// Where it is, and the rules that this is from.
    pub(super) places: Configures<(Place, Positioner)>,
    /// As of its last commit.
    pub(super) said: ShellSaid,
}

impl Popup {
    pub(super) fn new(
        object: wire::XdgPopup,
        xdg: wire::XdgSurface,
        parent: Option<SurfaceId>,
        rules: Positioner,
    ) -> Self {
        let mut places = Configures::default();
        *places.plan() = (rules.place(), rules);
        Self {
            object,
            xdg,
            parent,
            places,
            said: ShellSaid::default(),
        }
    }

    pub(super) fn committed(&mut self, said: ShellSaid) {
        self.said = said;
        if let Some(serial) = said.acked {
            self.places.draw(serial);
        }
    }

    /// Whether it can be told a place. Later ones than the first are for menus that ask for them.
    fn can_hear(&self) -> bool {
        let (_, rules) = self.places.drawn();
        let later = self.object.version() >= wire::xdg_popup::EVT_REPOSITIONED_SINCE;
        !self.places.started() || (later && rules.reactive)
    }

    fn configure(&mut self, token: Option<u32>) {
        let serial = Serial::next();
        let (place, _) = self.places.send(serial).state;
        if let Some(token) = token {
            self.object.repositioned(token);
        }
        self.object.configure(place.x, place.y, place.w, place.h);
        self.xdg.configure(serial.raw());
    }
}

impl<H> Clients<H> {
    /// The rules that the menu `surface` is placed by.
    #[must_use]
    pub fn popup_rules(&self, surface: SurfaceId) -> Option<Positioner> {
        Some(self.surfaces.popup(surface)?.places.planned().1)
    }

    /// Where the menu `surface` is or is going to be, in the window geometry of its parent.
    #[must_use]
    pub fn popup_place(&self, surface: SurfaceId) -> Option<Place> {
        Some(self.surfaces.popup(surface)?.places.planned().0)
    }

    /// The menu `surface` goes there. Its app hears that with the next answer.
    pub fn place_popup(&mut self, surface: SurfaceId, place: Place) {
        if let Some(popup) = self.surfaces.popup_mut(surface) {
            popup.places.plan().0 = place;
        }
    }

    /// Tell the app of the menu `surface` its place. `false`: it cannot hear of another one, or
    /// has yet to take the rules that ask for this.
    pub fn configure_popup(&mut self, surface: SurfaceId) -> bool {
        let popup = self.surfaces.popup_mut(surface);
        let Some(popup) = popup.filter(|p| p.can_hear()) else {
            return false;
        };
        popup.configure(None);
        true
    }

    /// The same, as the answer to [`PopupEvent::Moved`].
    pub fn answer_moved_popup(&mut self, surface: SurfaceId, token: u32) {
        if let Some(popup) = self.surfaces.popup_mut(surface) {
            popup.configure(Some(token));
        }
    }

    /// Tell the app of the menu `surface` that the user is done with it. It is there until the app
    /// destroys it.
    pub fn dismiss_popup(&self, surface: SurfaceId) {
        if let Some(popup) = self.surfaces.popup(surface) {
            popup.object.popup_done();
        }
    }

    /// The panel `parent` says that `popup` is its own. Returns which menu that is, unless it has a
    /// parent already, which it then keeps.
    pub(super) fn adopt(&mut self, popup: &wire::XdgPopup, parent: SurfaceId) -> Option<SurfaceId> {
        let surface = *popup.own_data()?;
        let popup = self.surfaces.popup_mut(surface)?;
        if popup.parent.is_some() {
            return None;
        }
        popup.parent = Some(parent);
        Some(surface)
    }
}

impl Surfaces {
    fn popup(&self, surface: SurfaceId) -> Option<&Popup> {
        self.look(surface)?.popup.as_ref()
    }

    fn popup_mut(&mut self, surface: SurfaceId) -> Option<&mut Popup> {
        self.kept(surface)?.popup.as_mut()
    }
}

impl Interface for wire::XdgPopup {
    type Data = OfSurface;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::xdg_popup::Request;
        let surface = *call.data;
        // The app may have destroyed the surface first, or this is a second object for it.
        let popup = call.clients.surfaces.popup(surface)?;
        if popup.object != *call.object {
            return None;
        }
        let event = match request {
            Request::Grab { .. } => PopupEvent::Grabbed { surface },
            Request::Reposition { positioner, token } => {
                let rules = call.clients.rules(&positioner);
                call.clients.surfaces.popup_mut(surface)?.places.plan().1 = rules;
                PopupEvent::Moved {
                    surface,
                    rules,
                    token,
                }
            }
            _ => return None,
        };
        Some(event.into())
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        object: &Self,
        surface: &OfSurface,
    ) -> Option<ClientEvent> {
        let surface = *surface;
        if let Some(kept) = clients.surfaces.kept(surface) {
            kept.popup.take_if(|popup| popup.object == *object)?;
            role_ended(clients, surface);
        }
        Some(PopupEvent::Closed { surface }.into())
    }
}
