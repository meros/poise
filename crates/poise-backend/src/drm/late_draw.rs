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
        }
    }

    /// A frame took the CPU this long, from reading the pointer to the commit.
    pub fn drew(&mut self, took: Duration) {
        self.cost = took.max(self.cost - self.cost / 16);
    }

    /// A frame came on screen; `missed` when that was later than the refresh it was drawn for.
    pub fn presented(&mut self, missed: bool, period: Duration) {
        if missed {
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
