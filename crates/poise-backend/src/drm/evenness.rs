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
    /// Refreshes between them that showed the frame before once more.
    pub skipped: u64,
    /// How much further or less far than the time on the screen the frames moved, summed.
    pub error_us: u64,
    pub worst_us: u64,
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

    /// The frame came on the screen at `flip`.
    pub fn flipped(&mut self, flip: Duration, period: Duration) {
        let now = self.drawn.take().map(|springs| (springs, flip));
        if let (Some(((run, springs), _)), Some(((run_before, springs_before), flip_before))) =
            (now, self.shown)
            && run == run_before
        {
            let passed = flip.saturating_sub(flip_before);
            let error = springs.saturating_sub(springs_before).abs_diff(passed);
            let refreshes = (passed.as_secs_f64() / period.as_secs_f64()).round() as u64;
            for t in [&mut self.totals, &mut self.interval] {
                t.frames += 1;
                t.skipped += refreshes.saturating_sub(1);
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

    #[test]
    fn a_frame_that_moved_as_long_as_the_screen_waited_has_no_error() {
        let mut e = Evenness::default();
        for i in 1..=3 {
            e.drew(Some((1, MS * 8 * i)));
            e.flipped(MS * (100 + 8 * i), MS * 8);
        }
        assert_eq!((e.totals.frames, e.totals.skipped), (2, 0));
        assert_eq!(e.totals.error_us, 0);
    }

    #[test]
    fn a_short_step_and_a_skipped_refresh_are_counted() {
        let mut e = Evenness::default();
        for (springs, flip) in [(8, 108), (13, 116), (24, 132)] {
            e.drew(Some((1, MS * springs)));
            e.flipped(MS * flip, MS * 8);
        }
        // 5 ms of motion in 8, then 11 in 16.
        assert_eq!((e.totals.error_us, e.totals.worst_us), (8_000, 5_000));
        assert_eq!((e.totals.frames, e.totals.skipped), (2, 1));
    }

    #[test]
    fn rest_ends_an_animation() {
        let mut e = Evenness::default();
        e.drew(Some((1, MS)));
        e.flipped(MS * 8, MS * 8);
        // Another animation, also when nothing was drawn between the two.
        e.drew(Some((2, MS * 900)));
        e.flipped(MS * 1000, MS * 8);
        e.drew(None);
        e.flipped(MS * 1008, MS * 8);
        e.drew(Some((2, MS * 916)));
        e.flipped(MS * 1016, MS * 8);
        assert_eq!(e.totals, Totals::default());
    }
}
