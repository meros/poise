//! `zwp_keyboard_shortcuts_inhibit_manager_v1`: an app, such as a remote desktop, wants the keys that the
//! desktop has shortcuts for.
//!
//! Whose turn it is depends on the keyboard and on the user, so the host says who has them.

use poise_types::SurfaceId;
use wayland_server::{DataInit, Resource as _};

use crate::dispatch::{Call, Global, Host, Interface, Plain};
use crate::{ClientEvent, Clients, InputEvent};

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::server::{
        zwp_keyboard_shortcuts_inhibit_manager_v1::{self, ZwpKeyboardShortcutsInhibitManagerV1},
        zwp_keyboard_shortcuts_inhibitor_v1::ZwpKeyboardShortcutsInhibitorV1,
    };
}

#[derive(Debug)]
struct Asker {
    object: wire::ZwpKeyboardShortcutsInhibitorV1,
    surface: SurfaceId,
    has_them: bool,
}

#[derive(Debug, Default)]
pub(crate) struct ShortcutAskers {
    all: Vec<Asker>,
}

impl<H> Clients<H> {
    /// Whether `surface` asks for the shortcuts, and if so whether it has them.
    #[must_use]
    pub fn asks_for_shortcuts(&self, surface: SurfaceId) -> Option<bool> {
        let mut all = self.shortcut_askers.all.iter();
        Some(all.find(|a| a.surface == surface)?.has_them)
    }

    /// `to` has the shortcuts from now on if it asks for them, and nobody else.
    pub fn give_shortcuts(&mut self, to: Option<SurfaceId>) {
        for asker in &mut self.shortcut_askers.all {
            let now = to == Some(asker.surface);
            if std::mem::replace(&mut asker.has_them, now) != now {
                if now {
                    asker.object.active();
                } else {
                    asker.object.inactive();
                }
            }
        }
    }
}

impl Global for wire::ZwpKeyboardShortcutsInhibitManagerV1 {
    const VERSION: u32 = 1;
}

impl Interface for wire::ZwpKeyboardShortcutsInhibitManagerV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::zwp_keyboard_shortcuts_inhibit_manager_v1::{Error, Request};
        let Request::InhibitShortcuts { id, surface, .. } = request else {
            return None;
        };
        let object = H::init(new, id, ());
        let surface = call.clients.surfaces.name(&surface);
        if call.clients.asks_for_shortcuts(surface).is_some() {
            let why = "the surface has an inhibitor";
            call.object.post_error(Error::AlreadyInhibited, why);
            return None;
        }
        call.clients.shortcut_askers.all.push(Asker {
            object,
            surface,
            has_them: false,
        });
        Some(InputEvent::ShortcutsWanted(surface).into())
    }
}

impl Interface for wire::ZwpKeyboardShortcutsInhibitorV1 {
    type Data = Plain;

    fn request<H: Host>(
        _: Call<'_, Self, H>,
        _: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        None
    }

    fn gone<H: Host>(clients: &mut Clients<H>, object: &Self, (): &Plain) -> Option<ClientEvent> {
        let all = &mut clients.shortcut_askers.all;
        let at = all.iter().position(|a| a.object == *object)?;
        Some(InputEvent::ShortcutsGivenBack(all.remove(at).surface).into())
    }
}
