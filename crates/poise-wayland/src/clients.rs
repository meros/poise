//! What the [`Clients`] are told from outside that is for more than one protocol, and who has them.

use wayland_server::protocol::{wl_pointer::WlPointer, wl_touch::WlTouch};
use wayland_server::{Client, DataInit, New};

pub use crate::protocols::Clients;

use crate::dispatch::Host;
use crate::screens::News;
use crate::{ClientEvent, ScreenInfo};

/// Who has the [`Clients`] and hears of what the apps do: Poise, or the host of a test.
///
/// It is also what the Wayland library hands to every request. [`delegate!`](crate::delegate) says
/// so for all protocols of this crate.
pub trait ClientHost: Sized + 'static {
    fn clients(&mut self) -> &mut Clients<Self>;

    /// The host's clock. Every time that a command takes is of the same one.
    fn now_ms(&self) -> u64;

    /// Whether `client` may see what is not for apps in a sandbox.
    fn trusts(client: &Client) -> bool;

    /// An app did something. Commands to [`Self::clients`] may be given in here.
    fn client_event(&mut self, event: ClientEvent);

    /// `client` gets the pointer. Until #290 the copy of Smithay has it.
    fn make_pointer(&mut self, client: &Client, id: New<WlPointer>, new: &mut DataInit<'_, Self>);

    /// The same for the touchscreen, which the host has until then.
    fn make_touch(&mut self, client: &Client, id: New<WlTouch>, new: &mut DataInit<'_, Self>);
}

impl<H: Host> Clients<H> {
    /// These are the screens now. Apps hear what is new, what is different and what is gone, each
    /// screen in one piece.
    ///
    /// The screens know of no protocol. Those that keep something for each are told from here.
    pub fn set_screens(&mut self, now: Vec<ScreenInfo>, now_ms: u64) {
        for id in self.screens.not_in(&now) {
            let (screens, surfaces) = (&mut self.screens, &mut self.surfaces);
            screens.remove::<H>(&self.display, surfaces, id, now_ms);
            self.screen_gone(id);
        }
        self.screens.end_late::<H>(&self.display, now_ms);
        for info in now {
            let id = info.id;
            match self.screens.put::<H>(&self.display, info) {
                News::Same => {}
                News::Came => self.screen_came(id),
                News::Changed(old) => {
                    self.screen_changed(&old);
                    self.screens.say_changes(old);
                }
            }
        }
    }
}
