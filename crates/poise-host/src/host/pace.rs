//! How long the turns of the host's loop take. A turn that stood still is logged with what held
//! it, and does not count against Poise: its answer may have waited here all the time.

use std::time::{Duration, Instant};

/// A turn that takes so long is told.
const LONG: Duration = Duration::from_secs(1);
/// What a turn, or a wake-up that comes late, may take without a word.
const NORMAL: Duration = Duration::from_millis(100);

#[derive(Debug)]
struct Step {
    what: String,
    took: Duration,
}

#[derive(Debug, Default)]
pub(super) struct Pace {
    began: Option<Instant>,
    step: Option<Instant>,
    slowest: Option<Step>,
    /// The longest turn since [`Self::take_longest`].
    longest: Option<Step>,
    /// How long the host stood still since [`Self::take_still`].
    still: Duration,
}

impl Pace {
    /// The host waited from `asleep` on, for `timeout` at most.
    pub(super) fn woke(&mut self, asleep: Instant, timeout: Option<Duration>, now: Instant) {
        let slept = now.saturating_duration_since(asleep);
        let late = timeout.map_or(Duration::ZERO, |t| slept.saturating_sub(t));
        if late > NORMAL {
            self.still += late;
            self.note(Step {
                what: "it got no processor".into(),
                took: late,
            });
        }
        self.began = Some(now);
        self.step = Some(now);
        self.slowest = None;
    }

    /// A part of the turn is done. `what` is only asked for one that took long.
    pub(super) fn did(&mut self, now: Instant, what: impl FnOnce() -> String) {
        let Some(from) = self.step.replace(now) else {
            return;
        };
        let took = now.saturating_duration_since(from);
        if took > NORMAL && self.slowest.as_ref().is_none_or(|s| s.took < took) {
            self.slowest = Some(Step { what: what(), took });
        }
    }

    /// The turn is over. What to log when it stood still.
    pub(super) fn slept(&mut self, now: Instant) -> Option<String> {
        let took = now.saturating_duration_since(self.began.take()?);
        if took <= NORMAL {
            return None;
        }
        self.still += took;
        let held = self.slowest.take().map_or_else(
            || "nothing alone".to_owned(),
            |s| format!("{} for {} ms", s.what, s.took.as_millis()),
        );
        let text = (took >= LONG)
            .then(|| format!("the host stood still for {} ms: {held}", took.as_millis()));
        self.note(Step { what: held, took });
        text
    }

    fn note(&mut self, step: Step) {
        if self.longest.as_ref().is_none_or(|l| l.took < step.took) {
            self.longest = Some(step);
        }
    }

    pub(super) fn take_still(&mut self) -> Duration {
        std::mem::take(&mut self.still)
    }

    /// The longest turn since the last call, for the log.
    pub(super) fn take_longest(&mut self) -> String {
        self.longest.take().map_or_else(
            || format!("none over {} ms", NORMAL.as_millis()),
            |l| format!("{} ms ({})", l.took.as_millis(), l.what),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn a_long_turn_is_told_with_what_held_it() {
        let mut pace = Pace::default();
        let t = Instant::now();
        pace.woke(t, None, t + MS * 9_000);
        let t = t + MS * 9_000;
        pace.did(t + MS * 20, || "app 1".into());
        pace.did(t + MS * 1_520, || "app 2".into());
        pace.did(t + MS * 1_700, || "app 3".into());
        let text = pace.slept(t + MS * 1_700).unwrap();
        assert_eq!(text, "the host stood still for 1700 ms: app 2 for 1500 ms");
        assert_eq!(pace.take_still(), MS * 1_700);
        assert_eq!(pace.take_still(), Duration::ZERO);
        assert_eq!(pace.take_longest(), "1700 ms (app 2 for 1500 ms)");
        assert_eq!(pace.take_longest(), "none over 100 ms");
    }

    #[test]
    fn a_wake_up_that_comes_late_is_the_hosts_fault() {
        let mut pace = Pace::default();
        let t = Instant::now();
        // In time, or woken by an event before the time.
        pace.woke(t, Some(MS * 500), t + MS * 510);
        assert!(pace.slept(t + MS * 511).is_none());
        pace.woke(t, Some(MS * 500), t + MS * 3);
        assert!(pace.slept(t + MS * 4).is_none());
        assert_eq!(pace.take_still(), Duration::ZERO);
        pace.woke(t, Some(MS * 500), t + MS * 4_500);
        assert_eq!(pace.take_still(), MS * 4_000);
        assert_eq!(pace.take_longest(), "4000 ms (it got no processor)");
    }
}
