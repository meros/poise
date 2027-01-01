//! `zwp_idle_inhibit_manager_v1`: a surface, such as a video, keeps the screen awake.
//!
//! Whether one counts depends on what can be seen, which is the host's to say.

use std::collections::HashMap;

use poise_types::SurfaceId;
use wayland_server::backend::ObjectId;
use wayland_server::{DataInit, Resource};

use crate::dispatch::{Call, Global, Host, Interface, Plain};
use crate::{ClientEvent, Clients, SurfaceEvent};

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use wayland_protocols::wp::idle_inhibit::zv1::server::{
        zwp_idle_inhibit_manager_v1::{self, ZwpIdleInhibitManagerV1},
        zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
    };
}

#[derive(Debug, Default)]
pub(crate) struct Inhibitors {
    all: HashMap<ObjectId, SurfaceId>,
}

impl<H> Clients<H> {
    /// The surface of each inhibitor. One with two of them comes twice, one that is gone not at all.
    pub fn idle_inhibitors(&self) -> impl Iterator<Item = SurfaceId> {
        let all = self.inhibitors.all.values().copied();
        all.filter(|surface| self.surfaces.object(*surface).is_some())
    }
}

impl Global for wire::ZwpIdleInhibitManagerV1 {
    const VERSION: u32 = 1;
}

impl Interface for wire::ZwpIdleInhibitManagerV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::zwp_idle_inhibit_manager_v1::Request;
        let Request::CreateInhibitor { id, surface } = request else {
            return None;
        };
        let inhibitor = H::init(new, id, ());
        let surface = call.clients.surfaces.name(&surface);
        let all = &mut call.clients.inhibitors.all;
        all.insert(inhibitor.id(), surface);
        Some(SurfaceEvent::InhibitorsChanged.into())
    }
}

impl Interface for wire::ZwpIdleInhibitorV1 {
    type Data = Plain;

    fn request<H: Host>(
        _: Call<'_, Self, H>,
        _: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        None
    }

    fn gone<H: Host>(clients: &mut Clients<H>, object: &Self, _: &Plain) -> Option<ClientEvent> {
        clients.inhibitors.all.remove(&object.id())?;
        Some(SurfaceEvent::InhibitorsChanged.into())
    }
}
