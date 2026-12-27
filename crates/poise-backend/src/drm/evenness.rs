//! How evenly motion runs on one output: whether each frame moved an animation as far as the time
//! that passed on the screen.
//!
//! Other counters do not see this. A frame can make its refresh and still show the animation as it
//! was a few milliseconds too early or too late, which the eye sees as a stutter; and a refresh for
//! which the loop had no frame at all is nobody's missed flip.

use std::time::Duration;

use serde::Serialize;

/// What a frame shows of the springs: which run of them (from rest to rest) and the time they
/// stand at.
pub type Springs = (u64, Duration);

/// Counts of the frames in which something moved, for `poisectl debug dump` and the health log.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Totals {
    /// Frames that followed another one of the same animation.
    pub frames: u64,
    /// Refreshes between them that showed the frame before once more: the sum of the three below.
    pub skipped: u64,
    /// Because Poise committed the next frame too late for them.
    pub skipped_poise: u64,
    /// Because the GPU was not done with it, though it was committed in time.
    pub skipped_gpu: u64,
    /// Though it was done in time.
    pub skipped_other: u64,
    /// How much further or less far than the time on the screen the frames moved, summed.
    pub error_us: u64,
    pub worst_us: u64,
}

/// A frame that came on the screen. Times are on `CLOCK_MONOTONIC`.
#[derive(Debug, Clone, Copy)]
pub struct Shown {
    pub flip: Duration,
    pub period: Duration,
    /// How long before a refresh the frame for it is taken.
    pub blank: Duration,
    pub commit: Option<Duration>,
    pub gpu_done: Option<Duration>,
}

#[derive(Debug, Default)]
pub struct Evenness {
    /// Of the frame on its way to the screen, while a spring runs.
    drawn: Option<Springs>,
    /// Of the frame on the screen, and its refresh.
    shown: Option<(Springs, Duration)>,
    pub totals: Totals,
    pub interval: Totals,
}

impl Evenness {
    /// A frame was committed; `springs` is `None` at rest.
    pub const fn drew(&mut self, springs: Option<Springs>) {
        self.drawn = springs;
    }

    /// After a refresh there is nothing new for this output. A spring that runs then moves something
    /// on another one, so no refresh is lost here until the next frame.
    pub const fn nothing_to_show(&mut self) {
        self.shown = None;
    }

    /// The output is dark, or another session has it.
    pub const fn not_shown(&mut self) {
        self.drawn = None;
        self.shown = None;
    }

    /// The frame came on the screen.
    pub fn flipped(&mut self, frame: Shown) {
        let Shown { flip, period, .. } = frame;
        if frame.commit.is_some_and(|commit| commit > flip) {
            // The kernel's virtual driver tells the time of the last refresh before the screen was
            // dark, for the first one after it.
            self.not_shown();
            return;
        }
        let now = self.drawn.take().map(|springs| (springs, flip));
        if let (Some(((run, springs), _)), Some(((run_before, springs_before), flip_before))) =
            (now, self.shown)
            && run == run_before
        {
            let passed = flip.saturating_sub(flip_before);
            let error = springs.saturating_sub(springs_before).abs_diff(passed);
            let refreshes = (passed.as_secs_f64() / period.as_secs_f64()).round() as u64;
            let skipped = refreshes.saturating_sub(1);
            // The first refresh it could have made is the one after the frame before.
            let latch = (flip_before + period).saturating_sub(frame.blank);
            let late = |at: Option<Duration>| at.is_some_and(|at| at > latch);
            for t in [&mut self.totals, &mut self.interval] {
                t.frames += 1;
                t.skipped += skipped;
                *if late(frame.commit) {
                    &mut t.skipped_poise
                } else if late(frame.gpu_done) {
                    &mut t.skipped_gpu
                } else {
                    &mut t.skipped_other
                } += skipped;
                t.error_us += error.as_micros() as u64;
                t.worst_us = t.worst_us.max(error.as_micros() as u64);
            }
        }
        self.shown = now;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    /// At `flip` ms, committed `ready.0` and done by the GPU `ready.1` ms after the start.
    fn shown(flip: u32, ready: Option<(u32, u32)>) -> Shown {
        Shown {
            flip: MS * flip,
            period: MS * 8,
            blank: MS,
            commit: ready.map(|r| MS * r.0),
            gpu_done: ready.map(|r| MS * r.1),
        }
    }

    #[test]
    fn a_frame_that_moved_as_long_as_the_screen_waited_has_no_error() {
        let mut e = Evenness::default();
        for i in 1..=3 {
            e.drew(Some((1, MS * 8 * i)));
            e.flipped(shown(100 + 8 * i, None));
        }
        assert_eq!((e.totals.frames, e.totals.skipped), (2, 0));
        assert_eq!(e.totals.error_us, 0);
    }

    #[test]
    fn a_short_step_and_a_skipped_refresh_are_counted() {
        let mut e = Evenness::default();
        for (springs, flip) in [(8, 108), (13, 116), (24, 132)] {
            e.drew(Some((1, MS * springs)));
            e.flipped(shown(flip, None));
        }
        // 5 ms of motion in 8, then 11 in 16.
        assert_eq!((e.totals.error_us, e.totals.worst_us), (8_000, 5_000));
        assert_eq!((e.totals.frames, e.totals.skipped), (2, 1));
    }

    #[test]
    fn a_refresh_with_nothing_to_show_is_not_lost() {
        let mut e = Evenness::default();
        // Another output's window moves all the time; here a clock changes now and then.
        for i in [1, 12, 25] {
            e.drew(Some((1, MS * 8 * i)));
            e.flipped(shown(8 * i, Some((8 * i - 5, 8 * i - 3))));
            e.nothing_to_show();
        }
        assert_eq!(e.totals, Totals::default());
    }

    #[test]
    fn a_dark_screen_loses_no_refresh() {
        let mut e = Evenness::default();
        e.drew(Some((1, MS * 8)));
        e.flipped(shown(8, None));
        // A frame on its way goes too: its flip never comes.
        e.drew(Some((1, MS * 16)));
        e.not_shown();
        // The same animation still runs, on another output.
        e.flipped(shown(25_000, None));
        e.drew(Some((1, MS * 25_008)));
        e.flipped(shown(25_008, None));
        assert_eq!(e.totals, Totals::default());
    }

    #[test]
    fn a_refresh_from_before_its_frame_is_no_time() {
        let mut e = Evenness::default();
        e.drew(Some((1, MS * 8)));
        e.flipped(shown(100, Some((25_000, 25_002))));
        e.drew(Some((1, MS * 16)));
        e.flipped(shown(25_016, Some((25_009, 25_010))));
        assert_eq!(e.totals, Totals::default());
        e.drew(Some((1, MS * 24)));
        e.flipped(shown(25_024, Some((25_017, 25_018))));
        assert_eq!((e.totals.frames, e.totals.skipped), (1, 0));
    }

    #[test]
    fn a_skipped_refresh_is_put_down_to_what_was_late_for_it() {
        // The frame before came at 100, so the first refresh to make is at 108, taken at 107.
        for (commit, gpu_done, expected) in [
            (103, 106, (0, 0, 1)),
            (103, 109, (0, 1, 0)),
            (110, 112, (1, 0, 0)),
        ] {
            let mut e = Evenness::default();
            e.drew(Some((1, MS * 8)));
            e.flipped(shown(100, None));
            e.drew(Some((1, MS * 24)));
            e.flipped(shown(116, Some((commit, gpu_done))));
            let t = e.totals;
            assert_eq!(t.skipped, 1);
            let causes = (t.skipped_poise, t.skipped_gpu, t.skipped_other);
            assert_eq!(causes, expected, "{commit} {gpu_done}");
        }
    }

    #[test]
    fn rest_ends_an_animation() {
        let mut e = Evenness::default();
        e.drew(Some((1, MS)));
        e.flipped(shown(8, None));
        // Another animation, also when nothing was drawn between the two.
        e.drew(Some((2, MS * 900)));
        e.flipped(shown(1000, None));
        e.drew(None);
        e.flipped(shown(1008, None));
        e.drew(Some((2, MS * 916)));
        e.flipped(shown(1016, None));
        assert_eq!(e.totals, Totals::default());
    }
}
