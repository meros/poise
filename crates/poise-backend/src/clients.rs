//! What the apps do, as `poise-wayland` tells it: each area goes to the file that knows it.
//!
//! The protocols that are still in the copy of Smithay have a handler each, where they are used.

use poise_wayland::{ClientEvent, ClientHost, Clients, SurfaceEvent};

use smithay::reexports::wayland_server::protocol::{wl_pointer::WlPointer, wl_touch::WlTouch};
use smithay::reexports::wayland_server::{Client, DataInit, New};
use smithay::wayland::compositor::CompositorHandler as _;

use crate::desktop_compat::is_unsandboxed;
use crate::state::PoiseState;

poise_wayland::delegate!(PoiseState);

impl ClientHost for PoiseState {
    fn clients(&mut self) -> &mut Clients<Self> {
        &mut self.clients
    }

    fn now_ms(&self) -> u64 {
        Self::now_ms(self)
    }

    fn trusts(client: &Client) -> bool {
        is_unsandboxed(client)
    }

    fn client_event(&mut self, event: ClientEvent) {
        match event {
            ClientEvent::Surface(SurfaceEvent::ScaleAsked { surface }) => self.scale_asked(surface),
            ClientEvent::Surface(SurfaceEvent::ColorsAsked { surface, image }) => {
                let colors = self.best_colors_for(surface);
                self.clients.prefer_colors(image, colors);
            }
            ClientEvent::Surface(SurfaceEvent::InhibitorsChanged) => self.refresh_idle_inhibit(),
            ClientEvent::Shell(event) => self.shell_event(event),
            ClientEvent::Input(event) => self.input_event(event),
            ClientEvent::Cursor(wish) => self.cursor_wished(wish),
            ClientEvent::Toplevel(event) => self.toplevel_event(event),
            ClientEvent::Popup(event) => self.popup_event(event),
            ClientEvent::Layer(event) => self.layer_event(event),
            ClientEvent::Lock(event) => self.lock_event(event),
            ClientEvent::Drag(event) => self.drag_event(event),
            ClientEvent::Sandbox(event) => self.sandbox_event(event),
            ClientEvent::Screen(event) => self.screen_event(event),
            ClientEvent::Capture(event) => self.capture_event(event),
        }
    }

    fn make_pointer(&mut self, client: &Client, id: New<WlPointer>, new: &mut DataInit<'_, Self>) {
        let scale = self.client_compositor_state(client).clone_client_scale();
        let pointer = self.seat.get_pointer().expect("added at the start");
        pointer.make_wl_pointer(scale, id, new);
    }

    fn make_touch(&mut self, _: &Client, id: New<WlTouch>, new: &mut DataInit<'_, Self>) {
        self.create_touch(id, new);
    }
}
