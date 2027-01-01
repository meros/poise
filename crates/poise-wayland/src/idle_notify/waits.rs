//! Who waits for the user to do nothing, and when each has waited long enough.
//!
//! Times are milliseconds of the host's clock.
//!
//! Pure: names no Wayland type.

/// All who wait. `K` says who.
#[derive(Debug)]
pub(super) struct Waits<K> {
    all: Vec<Wait<K>>,
    /// When the user last did something.
    acted: u64,
    /// Something keeps the screen awake, such as a video.
    awake: bool,
    /// When that last ended.
    awake_until: u64,
}

#[derive(Debug)]
struct Wait<K> {
    who: K,
    /// How long nothing has to happen.
    time: u64,
    since: u64,
    /// Counts what the user does, and not what keeps the screen awake.
    hands_only: bool,
    /// Was told that the user is idle, and not yet that it is over.
    idle: bool,
}

impl<K> Default for Waits<K> {
    fn default() -> Self {
        Self {
            all: Vec::new(),
            acted: 0,
            awake: false,
            awake_until: 0,
        }
    }
}

impl<K: Clone + PartialEq> Waits<K> {
    pub(super) fn add(&mut self, who: K, time: u64, hands_only: bool, now: u64) {
        self.all.push(Wait {
            who,
            time,
            since: now,
            hands_only,
            idle: false,
        });
    }

    pub(super) fn remove(&mut self, who: &K) {
        self.all.retain(|w| w.who != *who);
    }

    /// The user did something. Returns for whom the idleness is over.
    pub(super) fn act(&mut self, now: u64) -> Vec<K> {
        self.acted = now;
        self.end(|_| true)
    }

    /// Whether something keeps the screen awake. Returns for whom the idleness is over.
    pub(super) fn keep_awake(&mut self, awake: bool, now: u64) -> Vec<K> {
        if self.awake == awake {
            return Vec::new();
        }
        self.awake = awake;
        if awake {
            self.end(|w| !w.hands_only)
        } else {
            self.awake_until = now;
            Vec::new()
        }
    }

    fn end(&mut self, whose: impl Fn(&Wait<K>) -> bool) -> Vec<K> {
        let over = self.all.iter_mut().filter(|w| w.idle && whose(w));
        over.map(|w| {
            w.idle = false;
            w.who.clone()
        })
        .collect()
    }

    /// When somebody has waited long enough, unless something happens before.
    pub(super) fn next(&self) -> Option<u64> {
        self.all.iter().filter_map(|w| self.due(w)).min()
    }

    /// For whom the user is idle now. Each is told once.
    pub(super) fn take_idle(&mut self, now: u64) -> Vec<K> {
        let mut told = Vec::new();
        for at in 0..self.all.len() {
            if self.due(&self.all[at]).is_some_and(|due| due <= now) {
                self.all[at].idle = true;
                told.push(self.all[at].who.clone());
            }
        }
        told
    }

    fn due(&self, wait: &Wait<K>) -> Option<u64> {
        let held = self.awake && !wait.hands_only;
        if wait.idle || held {
            return None;
        }
        let mut from = wait.since.max(self.acted);
        if !wait.hands_only {
            from = from.max(self.awake_until);
        }
        Some(from.saturating_add(wait.time))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: u64 = 1_000;
    const MINUTE: u64 = 60 * SECOND;
    const HOUR: u64 = 60 * MINUTE;
    const NOBODY: [&str; 0] = [];

    fn waits(all: &[(&'static str, u64, bool)]) -> Waits<&'static str> {
        let mut waits = Waits::default();
        for (who, time, hands_only) in all {
            waits.add(*who, *time, *hands_only, 0);
        }
        waits
    }

    #[test]
    fn each_hears_it_once_when_its_time_is_over() {
        let mut waits = waits(&[("lock", 10 * MINUTE, false), ("dim", 5 * MINUTE, false)]);
        assert_eq!(waits.next(), Some(5 * MINUTE));
        assert_eq!(waits.take_idle(5 * MINUTE - 1), NOBODY);
        assert_eq!(waits.take_idle(5 * MINUTE), ["dim"]);
        assert_eq!(waits.take_idle(5 * MINUTE), NOBODY);
        assert_eq!(waits.next(), Some(10 * MINUTE));
        assert_eq!(waits.take_idle(HOUR), ["lock"]);
        assert_eq!(waits.next(), None, "nothing more to wake up for");
        assert_eq!(waits.act(2 * HOUR), ["lock", "dim"]);
        assert_eq!(waits.act(2 * HOUR), NOBODY);
        assert_eq!(waits.next(), Some(2 * HOUR + 5 * MINUTE));
    }

    /// A day at the desk: a key each minute, and a break each hour.
    #[test]
    fn hours_of_work_with_breaks() {
        let mut waits = waits(&[("dim", 5 * MINUTE, false)]);
        let (mut dimmed, mut lit) = (0, 0);
        for minute in 0..9 * 60 {
            let now = minute * MINUTE;
            if minute % 60 < 50 {
                lit += waits.act(now).len();
            }
            dimmed += waits.take_idle(now).len();
            let due = waits.next().is_none_or(|due| due > now);
            assert!(due, "asked to wake up at once, at minute {minute}");
        }
        assert_eq!((dimmed, lit), (9, 8));
    }

    #[test]
    fn a_video_keeps_all_awake_but_who_asks_for_hands() {
        let mut waits = waits(&[("dim", MINUTE, false), ("hands", MINUTE, true)]);
        assert_eq!(waits.keep_awake(true, 0), NOBODY);
        assert_eq!(waits.next(), Some(MINUTE));
        assert_eq!(waits.take_idle(2 * HOUR), ["hands"]);
        assert_eq!(waits.next(), None);
        assert_eq!(waits.keep_awake(false, 2 * HOUR), NOBODY);
        assert_eq!(waits.keep_awake(false, 3 * HOUR), NOBODY, "said twice");
        assert_eq!(
            waits.next(),
            Some(2 * HOUR + MINUTE),
            "its time starts anew"
        );
        assert_eq!(waits.take_idle(2 * HOUR + MINUTE), ["dim"]);
        assert_eq!(waits.keep_awake(true, 3 * HOUR), ["dim"]);
        assert_eq!(waits.act(3 * HOUR), ["hands"]);
    }

    #[test]
    fn a_video_that_ends_moves_no_hands() {
        let mut waits = waits(&[("hands", MINUTE, true)]);
        waits.keep_awake(true, 0);
        waits.keep_awake(false, 30 * SECOND);
        assert_eq!(waits.next(), Some(MINUTE));
    }

    #[test]
    fn who_comes_late_waits_its_whole_time() {
        let mut waits = waits(&[]);
        waits.act(HOUR);
        waits.add("late", MINUTE, false, 2 * HOUR);
        assert_eq!(waits.next(), Some(2 * HOUR + MINUTE));
        waits.add("none", 0, false, 2 * HOUR);
        assert_eq!(waits.take_idle(2 * HOUR), ["none"]);
        waits.add("never", u64::MAX, false, 2 * HOUR);
        assert_eq!(waits.take_idle(u64::MAX - 1), ["late"]);
    }

    #[test]
    fn who_left_is_not_told() {
        let mut waits = waits(&[("dim", MINUTE, false), ("lock", MINUTE, false)]);
        waits.take_idle(MINUTE);
        waits.remove(&"dim");
        waits.remove(&"dim");
        assert_eq!(waits.act(HOUR), ["lock"]);
        waits.remove(&"lock");
        assert_eq!((waits.next(), waits.act(HOUR)), (None, vec![]));
    }
}
