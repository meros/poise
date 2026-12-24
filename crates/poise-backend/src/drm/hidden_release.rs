//! Free the desktop's GPU memory while nothing shows it: a lock at rest, or every screen dark.
//!
//! The `xe` driver checks every buffer of a client's GPU address space before each submit, and
//! brings back any that the kernel pushed out to swap, also buffers that frame never reads. On
//! a locked screen under memory pressure the kernel pushes out the hidden desktop's targets
//! (scene, glass, pyramids) between the lock screen's once-a-minute clock frames, and each of
//! those frames then waited 0.3 to 2 s in its submit (2026-12-23 evening: 547 MB of Poise's
//! buffers out). Freed instead, the next frame makes only what it draws.
//!
//! The policy is here, apart from the GPU, so that it can be tested: the desktop must have been
//! hidden for [`REST`] (a short lock, or a screen that is dark for a moment, keeps everything),
//! nothing is freed during a lock's fade or before the lock is confirmed (the desktop is on
//! screen then), and it is freed once per hidden stretch. Then Mesa is asked twice, [`TRIM_AFTER`]
//! apart, to let the freed buffers go (`trim_freed_buffers`). Mesa's cache (iris, 26.3) acts
//! only at a free, on buffers freed more than one whole second before it, by a clock that counts
//! whole seconds: the first trim marks buffers purgeable, the second closes those (measured: 45 MB).
//! It does not reach all of them: some large buffers of the release were not marked.

use std::time::{Duration, Instant};

/// How long the desktop stays hidden before its memory is freed.
pub(crate) const REST: Duration = Duration::from_secs(10);
/// From the release to the first trim, and from the first trim to the second: more than two
/// seconds, so that Mesa's whole-second clock has always moved on by two.
pub(crate) const TRIM_AFTER: Duration = Duration::from_millis(2100);

/// What to do now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Nothing,
    /// Free what the next frame can make again.
    Release,
    /// Ask Mesa to let the freed buffers go: round 1 marks them purgeable, round 2 closes them.
    Trim {
        round: u8,
    },
    /// The desktop is shown again after a release: note the frames that make it anew.
    Shown,
}

#[derive(Debug, Default)]
pub(crate) struct HiddenRelease {
    hidden_since: Option<Instant>,
    released: bool,
    trim_at: Option<Instant>,
    trims: u8,
}

/// How many trims follow a release.
const TRIMS: u8 = 2;

impl HiddenRelease {
    /// `hidden`: the lock covers every screen at rest, or no screen is lit.
    pub(crate) fn step(&mut self, hidden: bool, now: Instant) -> Step {
        if !hidden {
            let shown_after_release = self.released;
            *self = Self::default();
            return if shown_after_release {
                Step::Shown
            } else {
                Step::Nothing
            };
        }
        let since = *self.hidden_since.get_or_insert(now);
        if !self.released && now.saturating_duration_since(since) >= REST {
            self.released = true;
            self.trim_at = Some(now + TRIM_AFTER);
            return Step::Release;
        }
        if self.trim_at.is_some_and(|at| now >= at) {
            self.trims += 1;
            self.trim_at = (self.trims < TRIMS).then(|| now + TRIM_AFTER);
            return Step::Trim { round: self.trims };
        }
        Step::Nothing
    }

    /// Whether the memory was freed and nothing has been shown since.
    pub(crate) const fn released(&self) -> bool {
        self.released
    }

    /// When `step` has something to do next if nothing else happens.
    pub(crate) fn next_wakeup(&self, now: Instant) -> Option<Duration> {
        let release = self
            .hidden_since
            .filter(|_| !self.released)
            .map(|since| since + REST);
        [release, self.trim_at]
            .into_iter()
            .flatten()
            .min()
            .map(|at| at.saturating_duration_since(now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lock_at_rest_frees_once_and_trims_after() {
        let t0 = Instant::now();
        let mut h = HiddenRelease::default();
        assert_eq!(h.step(true, t0), Step::Nothing);
        assert_eq!(h.next_wakeup(t0), Some(REST));
        assert_eq!(h.step(true, t0 + REST / 2), Step::Nothing);
        assert_eq!(h.step(true, t0 + REST), Step::Release);
        assert_eq!(h.next_wakeup(t0 + REST), Some(TRIM_AFTER));
        assert_eq!(h.step(true, t0 + REST + TRIM_AFTER / 2), Step::Nothing);
        assert_eq!(
            h.step(true, t0 + REST + TRIM_AFTER),
            Step::Trim { round: 1 }
        );
        assert_eq!(h.next_wakeup(t0 + REST + TRIM_AFTER), Some(TRIM_AFTER));
        assert_eq!(
            h.step(true, t0 + REST + TRIM_AFTER * 2),
            Step::Trim { round: 2 }
        );
        // Then the hidden desktop sits still: nothing to wake up for.
        assert_eq!(h.next_wakeup(t0 + REST + TRIM_AFTER * 2), None);
        // The clock frames of the next minutes free nothing again.
        for minute in 1..5 {
            let at = t0 + Duration::from_secs(60 * minute);
            assert_eq!(h.step(true, at), Step::Nothing);
        }
        assert_eq!(h.next_wakeup(t0 + Duration::from_secs(300)), None);
        assert_eq!(h.step(false, t0 + Duration::from_secs(301)), Step::Shown);
        assert_eq!(h.step(false, t0 + Duration::from_secs(302)), Step::Nothing);
    }

    #[test]
    fn a_short_lock_keeps_everything() {
        let t0 = Instant::now();
        let mut h = HiddenRelease::default();
        assert_eq!(h.step(true, t0), Step::Nothing);
        assert_eq!(h.step(false, t0 + REST / 2), Step::Nothing);
        // Hidden again: the rest counts from the start.
        assert_eq!(h.step(true, t0 + REST), Step::Nothing);
        assert_eq!(h.step(true, t0 + REST + REST / 2), Step::Nothing);
        assert_eq!(h.step(true, t0 + REST * 2), Step::Release);
        assert_eq!(h.next_wakeup(t0 + REST * 2), Some(TRIM_AFTER));
    }

    #[test]
    fn shown_before_the_trim_skips_it() {
        let t0 = Instant::now();
        let mut h = HiddenRelease::default();
        h.step(true, t0);
        assert_eq!(h.step(true, t0 + REST), Step::Release);
        assert_eq!(h.step(false, t0 + REST + TRIM_AFTER / 2), Step::Shown);
        assert_eq!(h.next_wakeup(t0 + REST + TRIM_AFTER), None);
    }

    #[test]
    fn shown_between_the_trims_skips_the_second() {
        let t0 = Instant::now();
        let mut h = HiddenRelease::default();
        h.step(true, t0);
        assert_eq!(h.step(true, t0 + REST), Step::Release);
        assert_eq!(
            h.step(true, t0 + REST + TRIM_AFTER),
            Step::Trim { round: 1 }
        );
        let shown = t0 + REST + TRIM_AFTER + TRIM_AFTER / 2;
        assert_eq!(h.step(false, shown), Step::Shown);
        assert_eq!(h.next_wakeup(shown), None);
        assert_eq!(h.step(false, t0 + REST + TRIM_AFTER * 2), Step::Nothing);
    }

    #[test]
    fn the_trims_wait_out_two_ticks_of_a_whole_second_clock() {
        // Mesa acts on a buffer when `now_s - freed_s > 1` in whole seconds, whatever fraction
        // of a second it was freed at.
        for tenth in 0..10 {
            let freed = f64::from(tenth) / 10.0;
            let trim = freed + TRIM_AFTER.as_secs_f64();
            assert!(trim.floor() - freed.floor() > 1.0, "freed at {freed}");
        }
    }
}
