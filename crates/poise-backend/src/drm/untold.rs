//! A session that went away and came back while nobody told Poise.
//!
//! At a console switch logind revokes the input devices and drops DRM master at once, and says that
//! the session is not active only when it reads which console is in front. When that is ours again
//! by then, it gives the devices back and says nothing, because "active" never changed. libseat
//! waits for that word, so neither it nor `poise-host` hears of the switch. What is left is a
//! revoked descriptor: it stays dead, however late somebody looks. So a device that libinput had to
//! let go of, and that the kernel still has, means that the session was away.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use smithay::backend::session::Session;
use smithay::reexports::rustix::event::{PollFd, PollFlags, poll};
use smithay::reexports::rustix::fs::OFlags;
use smithay::reexports::rustix::time::Timespec;
use tracing::{debug, warn};

use super::DrmRuntime;
use crate::state::PoiseState;

/// How often to look whether the session is back. In an ordinary switch the word that it went away
/// comes first, and ends this.
const LOOK_EVERY: Duration = Duration::from_millis(100);

/// The input devices that libinput has open, and those it lost although they are still there.
/// By their name in `/sys/class/input`, with where that points: a device that is plugged in again may
/// get the same name, and never the same place.
#[derive(Debug, Default)]
pub(super) struct Untold {
    open: HashMap<String, PathBuf>,
    lost: HashMap<String, PathBuf>,
    look_at: Option<Instant>,
}

impl Untold {
    pub(super) fn added(&mut self, name: &str, place: Option<PathBuf>) {
        self.lost.remove(name);
        if let Some(place) = place {
            self.open.insert(name.to_owned(), place);
        }
    }

    /// `active`: as far as Poise knows, the session is here, so nothing should let a device go.
    pub(super) fn removed(&mut self, name: &str, active: bool, now: Instant) {
        if let Some(place) = self.open.remove(name)
            && active
        {
            self.lost.insert(name.to_owned(), place);
            self.look_at.get_or_insert(now + LOOK_EVERY);
        }
    }

    /// The session went away or came back in the ordinary way.
    pub(super) fn told(&mut self) {
        self.lost.clear();
        self.look_at = None;
    }

    /// A device that was revoked, when it is time to look whether the session is back. Those that
    /// were unplugged, or are open again, are forgotten.
    fn due(&mut self, now: Instant, there: impl Fn(&Path) -> bool) -> Option<String> {
        if self.look_at.is_none_or(|at| now < at) {
            return None;
        }
        self.lost.retain(|_, place| there(place));
        let name = self.lost.keys().next().cloned();
        self.look_at = name.is_some().then_some(now + LOOK_EVERY);
        name
    }

    pub(super) fn next_look(&self, now: Instant) -> Option<Duration> {
        self.look_at.map(|at| at.saturating_duration_since(now))
    }
}

/// Where a device is in `/sys`.
pub(super) fn place_of(name: &str) -> Option<PathBuf> {
    std::fs::canonicalize(Path::new("/sys/class/input").join(name)).ok()
}

impl DrmRuntime {
    /// Does what an ordinary switch away and back does, once the session is back from one that
    /// nobody told of. Another session may have changed the screens meanwhile, so they are set up
    /// again too.
    pub(super) fn notice_untold_return(&mut self, state: &mut PoiseState) {
        if !self.session_active {
            return;
        }
        let Some(name) = self.untold.due(Instant::now(), Path::exists) else {
            return;
        };
        if !self
            .gpus
            .values()
            .all(|gpu| gpu.drm.device_fd().is_master())
        {
            debug!(device = name, "revoked, and the card is not ours: away");
            return;
        }
        // logind does one thing at a time: its answer comes after all of a switch that has begun.
        if !self.opens_alive(&name) || !self.gpus.values().all(|g| g.drm.device_fd().is_master()) {
            return;
        }
        warn!(
            device = name,
            "the session went away and came back, and nobody said so; opening the devices again"
        );
        self.on_pause_session(state);
        self.on_activate_session(state);
    }

    /// Whether the seat gives out this device, and not already revoked.
    fn opens_alive(&mut self, name: &str) -> bool {
        let path = Path::new("/dev/input").join(name);
        let flags = OFlags::RDWR | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let fd = match self.session.open(&path, flags) {
            Ok(fd) => fd,
            Err(err) => {
                debug!(device = name, "revoked, and does not open: {err}");
                return false;
            }
        };
        let mut fds = [PollFd::new(&fd, PollFlags::empty())];
        let polled = poll(&mut fds, Some(&Timespec::default()));
        let alive = polled.is_ok() && !fds[0].revents().intersects(PollFlags::HUP | PollFlags::ERR);
        if let Err(err) = self.session.close(fd) {
            warn!(device = name, "closing a device failed: {err}");
        }
        alive
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVERY: Duration = LOOK_EVERY;

    fn with(names: &[&str]) -> Untold {
        let mut untold = Untold::default();
        for name in names {
            untold.added(name, Some(format!("/sys/devices/{name}").into()));
        }
        untold
    }

    #[test]
    fn a_revoked_device_is_looked_at_until_it_is_open_again() {
        let t0 = Instant::now();
        let mut untold = with(&["event1", "event2"]);
        assert_eq!(untold.next_look(t0), None, "nothing wakes Poise for this");
        untold.removed("event1", true, t0);
        untold.removed("event2", true, t0 + EVERY / 2);
        assert_eq!(untold.next_look(t0), Some(EVERY));
        assert_eq!(untold.due(t0, |_| true), None);
        // Poise may be held for any time before it looks, and the session away for any time.
        for late in [EVERY, EVERY * 40, EVERY * 400] {
            assert!(untold.due(t0 + late, |_| true).is_some());
            assert_eq!(untold.next_look(t0 + late), Some(EVERY));
        }
        untold.added("event1", Some("/sys/devices/event1".into()));
        untold.added("event2", Some("/sys/devices/event2".into()));
        assert_eq!(untold.due(t0 + EVERY * 500, |_| true), None);
        assert_eq!(untold.next_look(t0), None);
    }

    /// Also when another one got its name at once.
    #[test]
    fn an_unplugged_device_is_no_switch() {
        let t0 = Instant::now();
        let mut untold = with(&["event1"]);
        untold.removed("event1", true, t0);
        assert_eq!(untold.due(t0 + EVERY, |_| false), None);
        assert_eq!(untold.next_look(t0), None);
        untold.removed("event1", true, t0);
        untold.added("event1", Some("/sys/devices/other".into()));
        assert_eq!(untold.due(t0 + EVERY * 9, |_| true), None);
    }

    #[test]
    fn an_ordinary_switch_ends_the_wait() {
        let t0 = Instant::now();
        let mut untold = with(&["event1", "event2"]);
        // logind revokes first; the word comes after.
        untold.removed("event1", true, t0);
        untold.told();
        untold.removed("event2", false, t0);
        assert_eq!(untold.next_look(t0), None);
        assert_eq!(untold.due(t0 + EVERY, |_| true), None);
    }

    /// Poise hears of the way there and back in one turn: what libinput says of the closed devices
    /// comes when the session is active again, and right before the new ones.
    #[test]
    fn devices_that_poise_closed_itself_are_no_switch() {
        let t0 = Instant::now();
        let mut untold = with(&["event1", "event2"]);
        untold.told();
        for name in ["event1", "event2"] {
            untold.removed(name, true, t0);
        }
        for name in ["event1", "event2"] {
            untold.added(name, Some(format!("/sys/devices/{name}").into()));
        }
        assert_eq!(untold.due(t0 + EVERY, |_| true), None);
        assert_eq!(untold.next_look(t0), None);
    }
}
