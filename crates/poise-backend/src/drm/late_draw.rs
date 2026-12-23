//! How long to wait after a refresh before drawing the next frame, while the pointer holds
//! something: the later the pointer is read, the newer the place that the frame shows.
//!
//! The frame must be on the GPU's way out before the next refresh. What the CPU spends on it is
//! measured; what the GPU needs after that is not known in time, so a guard stands for it. The
//! guard shrinks while frames arrive, and a frame that missed its refresh puts it back up and
//! marks a floor, so that it does not try the same again and again.

use std::time::Duration;

/// Below this the wait is not worth a timer.
const WORTH: Duration = Duration::from_millis(1);
/// The guard never goes below this: the timer and the kernel's commit need some of it.
const LEAST_GUARD: Duration = Duration::from_micros(1_500);
/// The guard shrinks after this many frames in a row that made their refresh.
const CALM_FRAMES: u32 = 8;

#[derive(Debug, Clone, PartialEq)]
pub struct LateDraw {
    /// CPU time of a frame: the largest of late, falling slowly.
    cost: Duration,
    guard: Duration,
    /// A guard this small has missed a refresh.
    floor: Duration,
    calm: u32,
    /// The refresh that the frame in flight was drawn for, on `CLOCK_MONOTONIC`, and when the
    /// pointer was read for it.
    aim: Option<(Duration, Duration)>,
    pub totals: Totals,
}

/// Of all frames drawn while the pointer held something, for `poisectl debug dump`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct Totals {
    pub frames: u64,
    pub missed: u64,
    /// From reading the pointer to the refresh that showed it, summed.
    pub age_us: u64,
    /// How long after the refresh before it a frame was started, summed.
    pub waited_us: u64,
}

impl LateDraw {
    /// For an output with this refresh period. It starts with half of it as the guard.
    #[must_use]
    pub fn new(period: Duration) -> Self {
        Self {
            cost: Duration::ZERO,
            guard: (period / 2).max(LEAST_GUARD),
            floor: Duration::ZERO,
            calm: 0,
            aim: None,
            totals: Totals::default(),
        }
    }

    /// A frame was committed for the refresh at `refresh`. The pointer was read for it at
    /// `read`, `waited` after the refresh before.
    pub fn aimed(&mut self, refresh: Duration, read: Duration, waited: Duration) {
        self.aim = Some((refresh, read));
        self.totals.waited_us += waited.as_micros() as u64;
    }

    /// The screen changed at `flip`. Later than half a period after the refresh a frame was for,
    /// it missed that one: the GPU's time counts here, unlike in the output's health counters.
    pub fn flipped(&mut self, flip: Duration, period: Duration) {
        let Some((refresh, read)) = self.aim.take() else {
            return;
        };
        let missed = flip > refresh + period / 2;
        self.totals.frames += 1;
        self.totals.missed += u64::from(missed);
        self.totals.age_us += flip.saturating_sub(read).as_micros() as u64;
        self.presented(missed, period);
    }

    /// A frame took the CPU this long, from reading the pointer to the commit.
    pub fn drew(&mut self, took: Duration) {
        self.cost = took.max(self.cost - self.cost / 16);
    }

    /// A frame came on screen; `missed` when that was later than the refresh it was drawn for.
    pub fn presented(&mut self, missed: bool, period: Duration) {
        if missed {
            if self.wait(period).is_zero() {
                // It was drawn at once, or its cost alone rules a wait out: the machine was busy,
                // which says nothing about the guard.
                self.calm = 0;
                return;
            }
            self.floor = self.floor.max(self.guard);
            self.guard = (self.guard * 2).min(period);
            self.calm = 0;
            return;
        }
        self.calm += 1;
        if self.calm >= CALM_FRAMES {
            self.calm = 0;
            // A quarter above what failed.
            let least = LEAST_GUARD.max(self.floor + self.floor / 4).min(period);
            self.guard = (self.guard - self.guard / 8).max(least);
        }
    }

    /// How long after a refresh to read the pointer and draw. Zero: at once.
    #[must_use]
    pub fn wait(&self, period: Duration) -> Duration {
        let wait = period.saturating_sub(self.cost + self.guard);
        if wait < WORTH { Duration::ZERO } else { wait }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HZ_120: Duration = Duration::from_micros(8_333);

    fn us(us: u64) -> Duration {
        Duration::from_micros(us)
    }

    /// Frames that take the CPU `cpu` and then the GPU `gpu`; how many missed, and the wait.
    fn run(late: &mut LateDraw, frames: usize, cpu: Duration, gpu: Duration) -> usize {
        let mut missed = 0;
        for _ in 0..frames {
            let miss = late.wait(HZ_120) + cpu + gpu > HZ_120;
            late.drew(cpu);
            late.presented(miss, HZ_120);
            missed += usize::from(miss);
        }
        missed
    }

    #[test]
    fn a_busy_spell_does_not_end_the_wait_for_good() {
        let mut late = LateDraw::new(HZ_120);
        run(&mut late, 200, us(500), us(500));
        let before = late.wait(HZ_120);
        assert!(run(&mut late, 200, us(9_000), us(500)) >= 199);
        assert_eq!(late.wait(HZ_120), Duration::ZERO);
        assert!(run(&mut late, 400, us(500), us(500)) <= 1);
        let after = late.wait(HZ_120);
        assert!(after > before / 2, "{after:?} after {before:?}");
    }

    #[test]
    fn a_flip_one_refresh_late_is_a_miss_and_one_on_time_is_not() {
        let mut late = LateDraw::new(HZ_120);
        late.flipped(us(1_000), HZ_120);
        assert_eq!(late.totals, Totals::default(), "no frame of a drag");
        late.aimed(HZ_120, us(6_000), us(6_000));
        late.flipped(HZ_120 + us(20), HZ_120);
        late.aimed(HZ_120 * 2, us(14_000), us(5_600));
        late.flipped(HZ_120 * 3, HZ_120);
        let t = late.totals;
        assert_eq!((t.frames, t.missed), (2, 1));
        assert_eq!(t.age_us, 2_353 + 10_999);
        assert_eq!(t.waited_us, 11_600);
    }

    #[test]
    fn a_light_frame_is_drawn_late_and_misses_nothing() {
        let mut late = LateDraw::new(HZ_120);
        assert_eq!(run(&mut late, 300, us(300), us(500)), 0);
        assert_eq!(late.wait(HZ_120), HZ_120 - us(300) - LEAST_GUARD);
    }

    #[test]
    fn a_frame_that_the_gpu_needs_long_for_misses_once_at_most() {
        let mut late = LateDraw::new(HZ_120);
        assert!(run(&mut late, 2_000, us(500), us(3_000)) <= 1);
        let left = HZ_120 - late.wait(HZ_120);
        assert!(left >= us(3_500), "{left:?}");
        assert!(left <= us(5_000), "and still late: {left:?}");
    }

    #[test]
    fn a_frame_as_long_as_the_refresh_is_drawn_at_once() {
        let mut late = LateDraw::new(HZ_120);
        run(&mut late, 100, us(7_500), us(500));
        assert_eq!(late.wait(HZ_120), Duration::ZERO);
    }

    #[test]
    fn one_slow_frame_moves_the_next_ones_forward_at_once() {
        let mut late = LateDraw::new(HZ_120);
        run(&mut late, 300, us(300), us(500));
        let before = late.wait(HZ_120);
        late.drew(us(3_000));
        assert_eq!(late.wait(HZ_120), before - us(2_700));
    }
}
