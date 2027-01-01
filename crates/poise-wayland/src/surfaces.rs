//! Which [`SurfaceId`] stands for which `wl_surface`.

use std::collections::{BTreeMap, HashMap};

use poise_types::SurfaceId;
use wayland_server::Resource;
use wayland_server::backend::ObjectId;
use wayland_server::protocol::wl_surface::WlSurface;

#[derive(Debug)]
pub(crate) struct Surface {
    object: WlSurface,
}

/// The surfaces that have a number.
///
/// A surface gets one when somebody first asks, and keeps it as long as it lives, whatever it shows
/// meanwhile. No number comes twice. What is kept of a surface for a protocol goes with it.
///
/// Until #292 the surfaces themselves are the copy's, so the host passes `WlSurface` in and out, and
/// says when one is gone.
#[derive(Debug, Default)]
pub struct Surfaces {
    ids: HashMap<ObjectId, SurfaceId>,
    all: BTreeMap<SurfaceId, Surface>,
    last: u64,
}

impl Surfaces {
    /// The number of `surface`, a new one if it has none.
    pub fn name(&mut self, surface: &WlSurface) -> SurfaceId {
        if let Some(id) = self.ids.get(&surface.id()) {
            return *id;
        }
        self.last += 1;
        let id = SurfaceId(self.last);
        self.ids.insert(surface.id(), id);
        let object = surface.clone();
        self.all.insert(id, Surface { object });
        id
    }

    /// The number of `surface`, if it has one.
    #[must_use]
    pub fn id(&self, surface: &WlSurface) -> Option<SurfaceId> {
        self.id_of(&surface.id())
    }

    /// The same for an object that may be gone.
    #[must_use]
    pub fn id_of(&self, object: &ObjectId) -> Option<SurfaceId> {
        self.ids.get(object).copied()
    }

    #[must_use]
    pub fn object(&self, id: SurfaceId) -> Option<&WlSurface> {
        Some(&self.all.get(&id)?.object)
    }

    /// All of them, the oldest number first.
    pub fn iter(&self) -> impl Iterator<Item = (SurfaceId, &WlSurface)> {
        self.all.iter().map(|(id, s)| (*id, &s.object))
    }

    pub fn ids(&self) -> impl Iterator<Item = SurfaceId> {
        self.all.keys().copied()
    }

    pub fn objects(&self) -> impl Iterator<Item = &WlSurface> {
        self.all.values().map(|s| &s.object)
    }

    /// `object` is gone. Returns the number that it had.
    pub fn forget(&mut self, object: &ObjectId) -> Option<SurfaceId> {
        let id = self.ids.remove(object)?;
        self.all.remove(&id);
        Some(id)
    }
}
