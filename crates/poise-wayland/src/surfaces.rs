//! Which [`SurfaceId`] stands for which `wl_surface`.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use poise_types::{OutputId, SurfaceId};
use wayland_server::Resource;
use wayland_server::backend::ObjectId;
use wayland_server::protocol::wl_surface::WlSurface;

use crate::color_representation::Representation;
use crate::fractional_scale::Scale;
use crate::lock::LockFace;
use crate::shell::{Layer, Popup, Toplevel};

#[derive(Debug)]
struct Surface {
    object: WlSurface,
    kept: Kept,
}

/// What the protocols keep of a surface. It goes with the surface.
#[derive(Debug, Default)]
pub(crate) struct Kept {
    /// The objects that it has, of those that it can have once.
    only: BTreeSet<Only>,
    /// Its app said something of it at some time: [`Said`](crate::Said).
    pub(crate) spoke: bool,
    pub(crate) representation: Representation,
    pub(crate) scale: Scale,
    /// The screens that it is on.
    pub(crate) screens: Vec<OutputId>,
    /// It is a window.
    pub(crate) toplevel: Option<Toplevel>,
    /// It is a menu.
    pub(crate) popup: Option<Popup>,
    /// It is a panel.
    pub(crate) layer: Option<Layer>,
    /// It shows a lock.
    pub(crate) lock: Option<LockFace>,
}

/// An object that a surface can have one of at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Only {
    Alpha,
    Blur,
    Coding,
    Colors,
    ContentType,
    Shapes,
    Tearing,
}

impl Kept {
    /// The surface gets this object now. `false`: it has one already.
    pub(crate) fn claim(&mut self, object: Only) -> bool {
        self.only.insert(object)
    }

    /// The object is gone, and there can be another.
    pub(crate) fn release(&mut self, object: Only) {
        self.only.remove(&object);
    }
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
        self.id(surface).unwrap_or_else(|| self.entry(surface).0)
    }

    /// The same, and what is kept of it.
    pub(crate) fn entry(&mut self, surface: &WlSurface) -> (SurfaceId, &mut Kept) {
        let id = *self.ids.entry(surface.id()).or_insert_with(|| {
            self.last += 1;
            SurfaceId(self.last)
        });
        let new = || Surface {
            object: surface.clone(),
            kept: Kept::default(),
        };
        (id, &mut self.all.entry(id).or_insert_with(new).kept)
    }

    /// What is kept of `id`. `None`: the surface is gone.
    pub(crate) fn kept(&mut self, id: SurfaceId) -> Option<&mut Kept> {
        Some(&mut self.all.get_mut(&id)?.kept)
    }

    /// The same, to look at it.
    pub(crate) fn look(&self, id: SurfaceId) -> Option<&Kept> {
        Some(&self.all.get(&id)?.kept)
    }

    pub(crate) fn object_and_kept(&mut self, id: SurfaceId) -> Option<(&WlSurface, &mut Kept)> {
        let surface = self.all.get_mut(&id)?;
        Some((&surface.object, &mut surface.kept))
    }

    pub(crate) fn all_kept(&mut self) -> impl Iterator<Item = (&WlSurface, &mut Kept)> {
        self.all.values_mut().map(|s| (&s.object, &mut s.kept))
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

    /// The same, if its app said something of it: [`Said`](crate::Said).
    pub(crate) fn object_that_spoke(&self, id: SurfaceId) -> Option<&WlSurface> {
        let surface = self.all.get(&id)?;
        surface.kept.spoke.then_some(&surface.object)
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
