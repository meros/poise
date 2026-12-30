//! A timeline that an app and we share (a DRM syncobj): numbers that only grow, each of which says
//! that a piece of work is done.
//!
//! Made from Smithay's `wayland/drm_syncobj/sync_point.rs`,
//! © 2017 Victor Berger and Victoria Brekenfeld, MIT (`vendor/smithay/LICENSE.txt`).

use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use drm::control::{Device as _, from_u32, syncobj};
use rustix::event::{EventfdFlags, eventfd};

use crate::{CardFile, Fence, WeakCardFile};

/// A timeline as one card knows it.
#[derive(Debug)]
struct OnCard {
    card: WeakCardFile,
    handle: syncobj::Handle,
}

impl OnCard {
    fn import(file: &OwnedFd, card: &CardFile) -> io::Result<Self> {
        Ok(Self {
            handle: card.fd_to_syncobj(file.as_fd(), false)?,
            card: card.downgrade(),
        })
    }

    fn card(&self) -> io::Result<CardFile> {
        let gone = || io::Error::new(io::ErrorKind::NotFound, "the timeline's card is closed");
        self.card.upgrade().ok_or_else(gone)
    }
}

impl Drop for OnCard {
    fn drop(&mut self) {
        // A closed card has forgotten it.
        if let Some(card) = self.card.upgrade() {
            let _ = card.destroy_syncobj(self.handle);
        }
    }
}

#[derive(Debug)]
struct Shared {
    /// What the app gave us. The timeline itself belongs to no card.
    file: OwnedFd,
    on: Mutex<OnCard>,
}

/// A timeline. Clones are the same one, and nothing else is equal.
#[derive(Debug, Clone)]
pub struct Timeline(Arc<Shared>);

impl PartialEq for Timeline {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Timeline {
    /// Whether `card` can tell when a point is reached. Without that, timelines are of no use here.
    #[must_use]
    pub fn works_on(card: &CardFile) -> bool {
        // No timeline has this number: a kernel that knows the question says that, and an older one
        // that it does not know the question.
        let Some(none) = from_u32::<syncobj::Handle>(u32::MAX) else {
            return false;
        };
        let asked = card.syncobj_eventfd(none, 0, card.as_fd(), false);
        asked.is_err_and(|err| err.kind() == io::ErrorKind::NotFound)
    }

    /// The timeline that `file` is, for use on `card`.
    pub fn import(card: &CardFile, file: OwnedFd) -> io::Result<Self> {
        let on = Mutex::new(OnCard::import(&file, card)?);
        Ok(Self(Arc::new(Shared { file, on })))
    }

    /// Uses `card` from now on: the one before is gone. Who waits for a point still hears of it.
    pub fn move_to(&self, card: &CardFile) -> io::Result<()> {
        let new = OnCard::import(&self.0.file, card)?;
        *self.on() = new;
        Ok(())
    }

    /// The point `value`.
    #[must_use]
    pub fn point(&self, value: u64) -> TimelinePoint {
        TimelinePoint {
            timeline: self.clone(),
            value,
        }
    }

    fn on(&self) -> MutexGuard<'_, OnCard> {
        self.0.on.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A point on a [`Timeline`]. It is reached when the timeline is at it or after it.
#[derive(Debug, Clone, PartialEq)]
pub struct TimelinePoint {
    timeline: Timeline,
    value: u64,
}

impl TimelinePoint {
    #[must_use]
    pub fn timeline(&self) -> &Timeline {
        &self.timeline
    }

    #[must_use]
    pub fn value(&self) -> u64 {
        self.value
    }

    /// Whether the point is reached. `false` when nobody can say.
    #[must_use]
    pub fn is_reached(&self) -> bool {
        let on = self.timeline.on();
        let mut at = [0];
        let asked = on
            .card()
            .and_then(|card| card.syncobj_timeline_query(&[on.handle], &mut at, false));
        asked.is_ok() && at[0] >= self.value
    }

    /// Says that the point is reached.
    pub fn reach(&self) -> io::Result<()> {
        let on = self.timeline.on();
        on.card()?
            .syncobj_timeline_signal(&[on.handle], &[self.value])
    }

    /// A file that becomes readable when the point is reached, for an event loop. Other than
    /// [`Self::fence`] it can wait for work that nobody has begun yet.
    pub fn event(&self) -> io::Result<OwnedFd> {
        let event = eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)?;
        let on = self.timeline.on();
        on.card()?
            .syncobj_eventfd(on.handle, self.value, event.as_fd(), false)?;
        Ok(event)
    }

    /// The work that reaches this point. An error when nobody has begun it yet.
    pub fn fence(&self) -> io::Result<Fence> {
        let on = self.timeline.on();
        let card = on.card()?;
        // Only a syncobj without a timeline gives a sync file.
        let single = card.create_syncobj(false)?;
        let file = card
            .syncobj_timeline_transfer(on.handle, single, self.value, 0)
            .and_then(|()| card.syncobj_to_fd(single, true));
        let _ = card.destroy_syncobj(single);
        file.map(Fence::from)
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{File, read_dir};
    use std::time::Duration;

    use super::*;

    /// A file of a card here that has timelines, opened by itself each time.
    fn open_card() -> Option<CardFile> {
        let nodes = read_dir("/dev/dri").ok()?.flatten().map(|e| e.path());
        let mut render = nodes.filter(|p| p.to_string_lossy().contains("renderD"));
        let card = render.find_map(|path| {
            let file = File::options().read(true).write(true).open(path).ok()?;
            Some(CardFile::new(file.into())).filter(Timeline::works_on)
        });
        if card.is_none() {
            eprintln!("NOT RUN: no graphics card with timelines here");
        }
        card
    }

    /// A timeline as an app makes it, and ours of it.
    fn timeline(card: &CardFile) -> Timeline {
        let handle = card.create_syncobj(false).expect("a syncobj");
        let file = card.syncobj_to_fd(handle, false).expect("its file");
        card.destroy_syncobj(handle).expect("the file keeps it");
        Timeline::import(card, file).expect("a timeline")
    }

    fn is_told(event: &OwnedFd) -> bool {
        Fence::from(event.try_clone().expect("a clone")).is_signaled()
    }

    #[test]
    fn a_file_that_is_no_card_has_no_timelines() {
        let file = || OwnedFd::from(tempfile::tempfile().expect("a file"));
        let card = CardFile::new(file());
        assert!(!Timeline::works_on(&card));
        assert!(Timeline::import(&card, file()).is_err());
    }

    #[test]
    fn points_are_reached_in_order() {
        let Some(card) = open_card() else { return };
        let line = timeline(&card);
        let points = [1, 2, 3].map(|value| line.point(value));
        let events = points.each_ref().map(|p| p.event().expect("an event"));
        assert!(points.iter().all(|p| !p.is_reached()));
        assert!(points[1].fence().is_err(), "nobody has begun it");

        points[1].reach().expect("a signal");
        assert_eq!(
            points.each_ref().map(TimelinePoint::is_reached),
            [true, true, false]
        );
        assert_eq!(events.each_ref().map(is_told), [true, true, false]);
        let late = points[0].event().expect("an event");
        assert!(is_told(&late), "of a point that is reached already");
    }

    #[test]
    fn a_reached_point_gives_a_fence_that_knows_when() {
        let Some(card) = open_card() else { return };
        let point = timeline(&card).point(7);
        point.reach().expect("a signal");
        let fence = point.fence().expect("a fence");
        assert!(fence.is_signaled());
        assert!(fence.signaled_at().is_some_and(|at| at > Duration::ZERO));
    }

    /// The card's file goes and another comes, as when it is opened again.
    #[test]
    fn a_timeline_outlives_its_card() {
        let Some(card) = open_card() else { return };
        let line = timeline(&card);
        let (point, next) = (line.point(1), line.point(2));
        let event = point.event().expect("an event");

        drop(card);
        assert!(point.reach().is_err() && point.fence().is_err() && !point.is_reached());

        let card = open_card().expect("the card again");
        line.move_to(&card).expect("a move");
        assert!(!is_told(&event) && !point.is_reached());
        point.reach().expect("a signal");
        assert!(is_told(&event), "who waited since before the move");
        assert!(point.is_reached() && !next.is_reached());
    }

    #[test]
    fn only_a_clone_is_the_same_timeline() {
        let Some(card) = open_card() else { return };
        let (one, other) = (timeline(&card), timeline(&card));
        assert_eq!(one, one.clone());
        assert_ne!(one, other);
        assert_ne!(one.point(1), other.point(1));
    }
}
