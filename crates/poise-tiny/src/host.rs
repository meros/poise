//! What Tiny answers to what the apps do.

use poise_types::SurfaceId;
use poise_wayland::{
    ClientEvent, ClientHost, Clients, DragEvent, Place, PopupEvent, Positioner, SurfaceEvent,
    TitleBar, ToplevelAct, ToplevelEvent,
};
use smithay::wayland::compositor::CompositorHandler;
use wayland_server::protocol::{wl_pointer::WlPointer, wl_touch::WlTouch};
use wayland_server::{Client, DataInit, New};

use crate::{Shown, Tiny};

/// How far a window is from the one before it, so that the corner of each can be seen.
const STEP: i32 = 40;

impl ClientHost for Tiny {
    fn clients(&mut self) -> &mut Clients<Self> {
        &mut self.clients
    }

    fn now_ms(&self) -> u64 {
        self.now_ms
    }

    fn trusts(_: &Client) -> bool {
        true
    }

    fn client_event(&mut self, event: ClientEvent) {
        match event {
            ClientEvent::Toplevel(ToplevelEvent::Did { surface, act }) => self.wished(surface, act),
            ClientEvent::Popup(event) => self.menu_event(event),
            ClientEvent::Toplevel(ToplevelEvent::Closed { surface }) => self.hide(surface),
            ClientEvent::Surface(SurfaceEvent::ScaleAsked { surface }) => {
                self.clients.set_scale(surface, 1.0);
            }
            // Until #290 the seat holds the pointer for a drag in a way that takes 100 lines.
            ClientEvent::Drag(DragEvent::Asked { .. }) => self.clients.refuse_drag(),
            _ => {}
        }
    }

    fn make_pointer(&mut self, client: &Client, id: New<WlPointer>, new: &mut DataInit<'_, Self>) {
        let scale = self.client_compositor_state(client).clone_client_scale();
        self.pointer.make_wl_pointer(scale, id, new);
    }

    fn make_touch(&mut self, _: &Client, id: New<WlTouch>, new: &mut DataInit<'_, Self>) {
        new.init(id, ());
    }
}

poise_wayland::delegate!(Tiny);

impl Tiny {
    /// An app asks for something of its window. It gets no more than an answer, and its title bar.
    fn wished(&mut self, surface: SurfaceId, act: ToplevelAct) {
        match act {
            ToplevelAct::TitleBar(_) => {
                self.clients
                    .plan_toplevel(surface, |state| state.title_bar = Some(TitleBar::App));
            }
            ToplevelAct::Fullscreen { .. } | ToplevelAct::Maximise(_) => {}
            _ => return,
        }
        if self.clients.toplevel_started(surface) {
            self.clients.configure_toplevel(surface);
        }
    }

    fn menu_event(&mut self, event: PopupEvent) {
        match event {
            PopupEvent::Opened {
                surface,
                parent,
                rules,
            } => {
                let place = self.menu_place(parent, &rules);
                self.clients.place_popup(surface, place);
                self.clients.configure_popup(surface);
                let corner = self.corner(parent);
                self.shown.push(Shown {
                    surface,
                    at: (corner.0 + place.x, corner.1 + place.y),
                    grabs: false,
                });
            }
            PopupEvent::Grabbed { surface } => {
                if let Some(menu) = self.shown.iter_mut().find(|s| s.surface == surface) {
                    menu.grabs = true;
                }
            }
            PopupEvent::Moved {
                surface,
                rules,
                token,
            } => {
                let Some(old) = self.clients.popup_place(surface) else {
                    return;
                };
                let Some(menu) = self.shown.iter().position(|s| s.surface == surface) else {
                    return;
                };
                let at = self.shown[menu].at;
                let corner = (at.0 - old.x, at.1 - old.y);
                let place = self.menu_place_at(corner, &rules);
                self.shown[menu].at = (corner.0 + place.x, corner.1 + place.y);
                self.clients.place_popup(surface, place);
                self.clients.answer_moved_popup(surface, token);
                self.changed();
            }
            PopupEvent::Closed { surface } => self.hide(surface),
        }
    }

    /// Where the window geometry of `surface` is.
    fn corner(&self, surface: Option<SurfaceId>) -> (i32, i32) {
        let shown = self.shown.iter().find(|s| Some(s.surface) == surface);
        shown.map_or((0, 0), |s| s.at)
    }

    fn menu_place(&self, parent: Option<SurfaceId>, rules: &Positioner) -> Place {
        self.menu_place_at(self.corner(parent), rules)
    }

    /// Inside the screen that `corner` is on.
    fn menu_place_at(&self, corner: (i32, i32), rules: &Positioner) -> Place {
        let screen = self.screens.iter().find(|s| s.holds(corner));
        screen.map_or_else(
            || rules.place(),
            |screen| {
                let (w, h) = screen.info.logical_size();
                let (x, y) = screen.info.place;
                rules.place_in(Place {
                    x: x - corner.0,
                    y: y - corner.1,
                    w,
                    h,
                })
            },
        )
    }

    /// A commit of `surface` counts now. `picture`: it has one, or has none any more.
    pub(crate) fn committed(&mut self, surface: SurfaceId, picture: Option<bool>) {
        self.clients.shell_committed(surface);
        let is_window = self.clients.toplevel_wish(surface).is_some();
        let shows = self.shown.iter().any(|s| s.surface == surface);
        match picture {
            Some(false) if shows || is_window => {
                self.clients.restart(surface);
                self.hide(surface);
            }
            Some(true) if is_window && !shows => self.show_window(surface),
            _ if is_window && !shows && !self.clients.toplevel_started(surface) => {
                self.clients.configure_toplevel(surface);
            }
            _ => {}
        }
        if picture.is_some() {
            self.changed();
        }
    }

    fn show_window(&mut self, surface: SurfaceId) {
        let step = self.shown.len() as i32 * STEP;
        let corner = self.screens.first().map_or((0, 0), |s| s.info.place);
        self.shown.push(Shown {
            surface,
            at: (corner.0 + step, corner.1 + step),
            grabs: false,
        });
    }

    /// `surface` is no window and no menu any more, or shows nothing.
    fn hide(&mut self, surface: SurfaceId) {
        self.shown.retain(|s| s.surface != surface);
        self.changed();
    }
}
