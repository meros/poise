//! `ext_session_lock_v1`: the lock screen.
//!
//! Whether the session is locked is in [`Hold`], and that changes before the host hears of it: what
//! the host does first already happens behind the lock. The host says when every screen is covered.
//!
//! What only the client's own lock screen suffers from is refused as the protocol asks. A lock that was
//! turned down or is over is not looked at any more: its app has not heard of it yet, and is no worse
//! for it.

mod hold;

use poise_types::SurfaceId;
use smithay::wayland::compositor::{BufferAssignment, SurfaceAttributes, give_role, with_states};
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{DataInit, Resource};

use crate::dispatch::{Audience, Call, Global, Host, Interface, OfSurface, Plain};
use crate::shell::Configures;
use crate::{ClientEvent, Clients, LockEvent, Serial};
use hold::{Asked, Hold};

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use wayland_protocols::ext::session_lock::v1::server::{
        ext_session_lock_manager_v1::{self, ExtSessionLockManagerV1},
        ext_session_lock_surface_v1::{self, ExtSessionLockSurfaceV1},
        ext_session_lock_v1::{self, ExtSessionLockV1},
    };
    pub use wayland_server::protocol::wl_output::WlOutput;
}

/// What a surface is that shows a lock. Said to the copy, which refuses a second role.
const ROLE: &str = "ext_session_lock_surface_v1";

/// A request to lock. No number comes twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LockId(u64);

#[derive(Debug, Default)]
pub(crate) struct Locks {
    hold: Hold<LockId>,
    /// The lock that `hold` belongs to, to tell it that it holds.
    owner: Option<wire::ExtSessionLockV1>,
    last: u64,
}

/// A surface that shows the lock on a screen.
#[derive(Debug)]
pub(crate) struct LockFace {
    object: wire::ExtSessionLockSurfaceV1,
    lock: LockId,
    /// As the app named the screen.
    output: wire::WlOutput,
    sizes: Configures<(u32, u32)>,
    acked: Acked,
    /// The host was told of it, and hears of its end.
    told: bool,
}

/// Who answered the size that the app's pictures have to have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Acked {
    Nobody,
    /// `poise-host`, for an app on its way back. Its pictures are those that it drew for the last
    /// Poise, and after a change of the screen they have another size. They are taken as they are:
    /// around a smaller one shows what a lock without a picture shows.
    Host,
    App,
}

/// What a commit brings to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewPicture {
    /// What was there.
    Same,
    /// Nothing at all.
    Empty,
    /// A picture of this size, as it shows on a screen of scale 1. `None`: nobody can tell.
    Sized(Option<(u32, u32)>),
}

impl<H> Clients<H> {
    /// From the request on until an app that was told that it holds unlocks it.
    #[must_use]
    pub fn is_locked(&self) -> bool {
        !self.locks.hold.is_open()
    }

    /// A lock waits for [`Self::screens_covered`].
    #[must_use]
    pub fn lock_waits(&self) -> bool {
        self.locks.hold.waits()
    }

    /// If this Poise ended now, the next one would have to begin locked, whoever is there then.
    #[must_use]
    pub fn lock_must_last(&self) -> bool {
        self.locks.hold.must_last()
    }

    /// The session was locked when this Poise began. `held`: and not only asked to be.
    pub fn inherit_lock(&mut self, held: bool) {
        self.locks.hold.inherit(held);
    }

    /// Nobody is on the way back who could want the lock. Returns whether that opens the session.
    pub fn end_unclaimed_lock(&mut self) -> bool {
        self.locks.hold.nobody_came()
    }

    /// No screen shows anything but the lock. Whoever asked for it is told that it holds.
    pub fn screens_covered(&mut self) {
        if self.locks.hold.covered()
            && let Some(owner) = &self.locks.owner
        {
            owner.locked();
        }
    }

    /// The lock surface `surface` is to have this size. Its app is told if it does not know.
    pub fn resize_lock_surface(&mut self, surface: SurfaceId, size: (u32, u32)) {
        let kept = self.surfaces.kept(surface);
        let Some(face) = kept.and_then(|k| k.lock.as_mut()) else {
            return;
        };
        *face.sizes.plan() = size;
        if face.sizes.is_news() {
            let serial = Serial::next();
            face.sizes.send(serial);
            face.object.configure(serial.raw(), size.0, size.1);
        }
    }

    /// `surface` is about to commit what `picture` finds, which is asked only for a lock surface. An
    /// app that breaks the rules of those is disconnected. Until #292, where commits come here too.
    pub fn check_lock_surface(
        &self,
        surface: SurfaceId,
        picture: impl FnOnce(&WlSurface) -> NewPicture,
    ) {
        use wire::ext_session_lock_surface_v1::Error;
        let Some(owner) = self.locks.hold.owner() else {
            return;
        };
        let face = self.surfaces.look(surface).and_then(|k| k.lock.as_ref());
        let Some(face) = face.filter(|f| f.lock == *owner) else {
            return;
        };
        if face.acked == Acked::Nobody {
            let (error, why) = (Error::CommitBeforeFirstAck, "it has no size yet");
            face.object.post_error(error, why);
            return;
        }
        let Some(object) = self.surfaces.object(surface) else {
            return;
        };
        match picture(object) {
            NewPicture::Empty => {
                let why = "a lock surface always shows something";
                face.object.post_error(Error::NullBuffer, why);
            }
            NewPicture::Sized(Some(size))
                if face.acked == Acked::App && size != *face.sizes.drawn() =>
            {
                let (w, h) = face.sizes.drawn();
                let why = format!("{}x{} and not {w}x{h} as answered", size.0, size.1);
                face.object.post_error(Error::DimensionsMismatch, why);
            }
            NewPicture::Same | NewPicture::Sized(_) => {}
        }
    }
}

/// Whether `surface` has a picture, or gets one with its next commit.
fn has_picture(surface: &WlSurface) -> bool {
    with_states(surface, |states| {
        let mut attributes = states.cached_state.get::<SurfaceAttributes>();
        let new = |a: &SurfaceAttributes| matches!(a.buffer, Some(BufferAssignment::NewBuffer(_)));
        new(attributes.pending()) || new(attributes.current())
    })
}

impl Global for wire::ExtSessionLockManagerV1 {
    const VERSION: u32 = 1;
    const AUDIENCE: Audience = Audience::Trusted;
}

impl Interface for wire::ExtSessionLockManagerV1 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::ext_session_lock_manager_v1::Request;
        let Request::Lock { id } = request else {
            return None;
        };
        let may = call.clients.comeback.lets_lock(&call.client.id());
        let locks = &mut call.clients.locks;
        locks.last += 1;
        let lock = LockId(locks.last);
        let object = H::init(new, id, lock);
        // Whose connection has ended may not be cleaned up yet.
        if let Some(owner) = locks.owner.take_if(|owner| !owner.is_alive())
            && let Some(owner) = owner.own_data()
        {
            locks.hold.left(owner);
        }
        let was_open = locks.hold.is_open();
        let asked = if may {
            locks.hold.ask(lock)
        } else {
            Asked::Refused
        };
        match asked {
            Asked::Refused => {
                object.finished();
                return None;
            }
            Asked::Waits => {}
            Asked::Holds => object.locked(),
        }
        locks.owner = Some(object);
        Some(LockEvent::Asked { was_open }.into())
    }
}

impl Interface for wire::ExtSessionLockV1 {
    type Data = LockId;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::ext_session_lock_v1::{Error, Request};
        let lock = *call.data;
        let locks = &mut call.clients.locks;
        match request {
            Request::GetLockSurface {
                id,
                surface: object,
                output,
            } => {
                if give_role(&object, ROLE).is_err() {
                    let why = "the surface is something else already";
                    call.object.post_error(Error::Role, why);
                    return None;
                }
                let counts = locks.hold.owner() == Some(&lock);
                let taken = |face: &LockFace| face.lock == lock && face.output == output;
                let surfaces = &mut call.clients.surfaces;
                if counts
                    && surfaces
                        .all_kept()
                        .any(|(_, k)| k.lock.as_ref().is_some_and(taken))
                {
                    let why = "the screen has a lock surface already";
                    call.object.post_error(Error::DuplicateOutput, why);
                    return None;
                }
                if has_picture(&object) {
                    let why = "the surface has a picture already";
                    call.object.post_error(Error::AlreadyConstructed, why);
                    return None;
                }
                let screen = call.clients.screen(&output);
                let (surface, kept) = call.clients.surfaces.entry(&object);
                kept.lock = Some(LockFace {
                    object: H::init(new, id, surface),
                    lock,
                    output,
                    sizes: Configures::default(),
                    acked: Acked::Nobody,
                    told: counts,
                });
                counts.then(|| LockEvent::Surface { surface, screen }.into())
            }
            Request::UnlockAndDestroy => {
                if !locks.hold.unlock(&lock) {
                    let why = "it does not hold";
                    call.object.post_error(Error::InvalidUnlock, why);
                    return None;
                }
                locks.owner = None;
                Some(LockEvent::Unlocked.into())
            }
            Request::Destroy => {
                if locks.hold.is_held_by(&lock) {
                    let why = "it holds, and only an unlock ends it";
                    call.object.post_error(Error::InvalidDestroy, why);
                }
                None
            }
            _ => None,
        }
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        object: &Self,
        lock: &LockId,
    ) -> Option<ClientEvent> {
        clients.locks.hold.left(lock);
        clients.locks.owner.take_if(|owner| owner == object);
        None
    }
}

impl Interface for wire::ExtSessionLockSurfaceV1 {
    type Data = OfSurface;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::ext_session_lock_surface_v1::{Error, Request};
        let Request::AckConfigure { serial } = request else {
            return None;
        };
        let clients = call.clients;
        let by_host = clients.comeback.expects(&call.client.id());
        // The app may have destroyed the surface first, or given it another lock.
        let face = clients.surfaces.kept(*call.data)?.lock.as_mut()?;
        if face.object != *call.object || clients.locks.hold.owner() != Some(&face.lock) {
            return None;
        }
        // It counts at once, and not with the next commit.
        let known = Serial::new(serial).filter(|s| face.sizes.ack(*s) && face.sizes.draw(*s));
        if known.is_none() {
            let why = format!("{serial} waits for no answer");
            call.object.post_error(Error::InvalidSerial, why);
            return None;
        }
        face.acked = if by_host { Acked::Host } else { Acked::App };
        None
    }

    fn gone<H: Host>(
        clients: &mut Clients<H>,
        object: &Self,
        surface: &OfSurface,
    ) -> Option<ClientEvent> {
        let kept = clients.surfaces.kept(*surface)?;
        let face = kept.lock.take_if(|face| face.object == *object)?;
        face.told
            .then(|| LockEvent::SurfaceGone { surface: *surface }.into())
    }
}
