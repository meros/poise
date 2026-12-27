//! Which screen draws first when two of them move on one GPU.
//!
//! The GPU draws frames in the order in which it gets them. A 4K frame begun right before the
//! refresh of a 120 Hz screen kept it busy until that screen's next frame was too late. So the
//! frame steps aside when that saves the other one, and only when its own refresh looks safe.
//!
//! It only changes when a frame is begun, never which refresh it is for, and it draws nothing
//! ahead. What a frame costs is estimated from the frames before it, so now and then a guess is
//! wrong.

use std::time::Duration;

/// Kept free before a deadline: the wake-up, and frames that cost a little more than those before.
const SPARE: Duration = Duration::from_micros(500);
/// So many frames one after the other make a screen one that moves.
const MOVING: u32 = 3;
/// How long after the refresh it waits for a put-off frame is drawn, if the other one did not come.
const PATIENCE: Duration = Duration::from_micros(1_500);

/// What one output knows of its frames. Times are on `CLOCK_MONOTONIC`.
#[derive(Debug, Clone, Default)]
pub struct Turns {
    /// GPU and CPU time of a frame: the largest of late, falling slowly.
    gpu: Option<Duration>,
    cpu: Duration,
    last_flip: Option<Duration>,
    /// Frames that followed each other without a pause.
    row: u32,
    /// The frame that waits now does so for another output.
    gives_way: bool,
    /// The last frame that was asked about gave way.
    again: bool,
    gave_way: u64,
}

/// A frame that came on the screen.
#[derive(Debug, Clone, Copy)]
pub struct Came {
    pub flip: Duration,
    pub period: Duration,
    pub commit: Option<Duration>,
    /// When the GPU was done with it. `None` when the GPU did not draw it.
    pub gpu_done: Option<Duration>,
    /// When the GPU was done with the frame that it got right before this one, of any output.
    pub gpu_free: Option<Duration>,
}

/// The output whose frame could begin now.
#[derive(Debug, Clone, Copy)]
pub struct Mine {
    pub now: Duration,
    /// When its frame must be done.
    pub deadline: Duration,
}

/// Another output on the same GPU.
#[derive(Debug, Clone, Copy)]
pub struct Other {
    /// Its frame in flight: when it was committed, and whether the GPU still draws it.
    pub commit: Duration,
    pub drawing: bool,
    pub period: Duration,
    /// How long before a refresh the frame for it is taken.
    pub blank: Duration,
}

fn risen(before: Duration, now: Duration) -> Duration {
    now.max(before.saturating_sub(before / 16))
}

impl Turns {
    /// The CPU spent this long on a frame.
    pub fn drew(&mut self, cpu: Duration) {
        self.cpu = risen(self.cpu, cpu);
    }

    pub fn came(&mut self, frame: Came) {
        let follows = self
            .last_flip
            .is_some_and(|before| frame.flip.saturating_sub(before) < frame.period * 5 / 2);
        self.row = if follows {
            self.row.saturating_add(1)
        } else {
            1
        };
        self.last_flip = Some(frame.flip);
        let (Some(commit), Some(done)) = (frame.commit, frame.gpu_done) else {
            self.gpu = None;
            return;
        };
        let begun = frame.gpu_free.map_or(commit, |free| free.max(commit));
        let cost = done.saturating_sub(begun);
        // One frame that stood still for long says nothing about the next.
        self.gpu = Some(risen(self.gpu.unwrap_or_default(), cost).min(frame.period * 2));
    }

    /// Puts the frame that could begin now off for the first of `others` that needs it. Returns
    /// when to draw it at the latest.
    pub fn give_way<'a>(
        &mut self,
        mine: Mine,
        others: impl IntoIterator<Item = (&'a Self, Other)>,
    ) -> Option<Duration> {
        let until = others
            .into_iter()
            .find_map(|(turns, other)| self.wait_for(mine, turns, other));
        self.again = until.is_some();
        until.map(|at| self.wait_until(at))
    }

    /// Puts the frame that could begin now off until `at`.
    pub const fn wait_until(&mut self, at: Duration) -> Duration {
        self.gives_way = true;
        self.gave_way += 1;
        at
    }

    /// Whether the frame that waits does so for another output.
    #[must_use]
    pub const fn gives_way(&self) -> bool {
        self.gives_way
    }

    /// The put-off frame is drawn. `false`: it was put off for something else.
    pub const fn go(&mut self) -> bool {
        std::mem::replace(&mut self.gives_way, false)
    }

    /// Frames that let another output go first, for `poisectl debug dump`.
    #[must_use]
    pub const fn gave_way(&self) -> u64 {
        self.gave_way
    }

    /// Whether the frame that could begin now waits for `other`'s next one, and until when at most.
    fn wait_for(&self, mine: Mine, turns: &Self, other: Other) -> Option<Duration> {
        let (gpu, other_gpu) = (self.gpu?, turns.gpu?);
        if self.row < MOVING || turns.row < MOVING {
            return None;
        }
        // The GPU has nothing to do from here on, but for the frame it draws.
        let free = if other.drawing {
            mine.now.max(other.commit + other_gpu)
        } else {
            mine.now
        };
        // The other's frame in flight comes at its next refresh, and only then its next begins.
        let ready = if other.drawing { free } else { other.commit };
        let mut begins = turns.last_flip? + other.period;
        while begins <= mine.now || begins < ready + other.blank {
            begins += other.period;
            if begins > mine.deadline {
                return None;
            }
        }
        let deadline = begins + other.period - other.blank;
        if deadline >= mine.deadline {
            return None;
        }
        let submitted = begins + turns.cpu;
        let first = submitted.max(free) + other_gpu;
        let behind = submitted.max(free.max(mine.now + self.cpu) + gpu) + other_gpu;
        // Near the edge it goes on as it did: motion is even while every frame does the same.
        let (near, spare) = if self.again {
            (SPARE * 2, SPARE / 2)
        } else {
            (SPARE, SPARE)
        };
        let late = behind + near > deadline;
        let saved = first <= deadline;
        let mine_done = first.max(begins + PATIENCE + turns.cpu + self.cpu) + gpu;
        (late && saved && mine_done + spare <= mine.deadline).then_some(begins + PATIENCE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const US: Duration = Duration::from_micros(1);
    const BLANK: Duration = Duration::from_micros(520);

    struct Screen {
        period: Duration,
        gpu: Duration,
        turns: Turns,
        /// Its next frame may begin then. It is the flip of the frame before, or later.
        at: Duration,
        flip: Duration,
        /// Commit, done, the refresh it comes at, and when the frame drawn before it was done.
        flight: Option<[Duration; 4]>,
        shown: u32,
    }

    /// Two screens that move for `secs` on a GPU that draws in order: the share of its refreshes
    /// that each got a new frame for. `phase`: how long after the first the second one refreshes.
    fn run(gpu_us: [u32; 2], phase: u32, ordered: bool, secs: u32) -> [f64; 2] {
        let cpu = US * 700;
        let start = Duration::from_secs(100);
        let mut s = [(8_333, 0), (16_678, phase)].map(|(period, after)| Screen {
            period: US * period,
            gpu: Duration::ZERO,
            turns: Turns::default(),
            at: start + US * after,
            flip: start + US * after,
            flight: None,
            shown: 0,
        });
        for (s, gpu) in s.iter_mut().zip(gpu_us) {
            s.gpu = US * gpu;
        }
        let mut free = start;
        let end = start + Duration::from_secs(1) * secs;
        let mut frame = 0u32;
        loop {
            let i = usize::from(s[1].at < s[0].at);
            let now = s[i].at;
            if now > end {
                break;
            }
            if let Some([commit, done, flip, before]) = s[i].flight.take() {
                s[i].shown += 1;
                s[i].flip = flip;
                let period = s[i].period;
                s[i].turns.came(Came {
                    flip,
                    period,
                    commit: Some(commit),
                    gpu_done: Some(done),
                    gpu_free: Some(before),
                });
                let o = &s[1 - i];
                if ordered
                    && let Some([commit, done, ..]) = o.flight
                    && let mine = (Mine {
                        now,
                        deadline: flip + period - BLANK,
                    })
                    && let other = (Other {
                        commit,
                        drawing: done > now,
                        period: o.period,
                        blank: BLANK,
                    })
                    && let turns = o.turns.clone()
                    && let Some(until) = s[i].turns.give_way(mine, [(&turns, other)])
                {
                    assert!(until < mine.deadline);
                    s[i].at = until;
                    continue;
                }
            }
            // The cost of a frame varies by a few percent.
            frame += 1;
            let gpu = s[i].gpu * (95 + frame * 7 % 11) / 100;
            let commit = now + cpu;
            let done = free.max(commit) + gpu;
            let before = std::mem::replace(&mut free, done);
            let mut flip = s[i].flip + s[i].period;
            while flip < done + BLANK {
                flip += s[i].period;
            }
            s[i].turns.drew(cpu);
            s[i].flight = Some([commit, done, flip, before]);
            s[i].at = flip;
        }
        s.map(|s| f64::from(s.shown) * s.period.as_secs_f64() / f64::from(secs))
    }

    /// The mean over all places of the two refreshes to each other.
    fn mean(gpu_us: [u32; 2], ordered: bool) -> [f64; 2] {
        let runs: Vec<_> = (0..16)
            .map(|i| run(gpu_us, i * 1_042, ordered, 4))
            .collect();
        [0, 1].map(|i| runs.iter().map(|r| r[i]).sum::<f64>() / runs.len() as f64)
    }

    #[test]
    fn the_fast_screen_keeps_its_rate_beside_a_big_one() {
        // Measured on Lunar Lake at 950 MHz: windows, the overview, and windows in HDR.
        for gpu in [[4_070, 6_390], [4_340, 6_580], [4_510, 6_220]] {
            let ([fast, big], [fast_now, big_now]) = (mean(gpu, false), mean(gpu, true));
            assert!(fast < 0.85, "{gpu:?}: {fast} already");
            assert!(fast_now > fast + 0.12, "{gpu:?}: {fast} -> {fast_now}");
            assert!(big_now > big - 0.01, "{gpu:?}: {big} -> {big_now}");
        }
    }

    #[test]
    fn no_screen_pays_for_the_other_when_the_gpu_is_too_slow() {
        // The same at 750 MHz: more work than fits.
        for gpu in [[4_750, 7_460], [5_400, 7_600]] {
            let ([fast, big], [fast_now, big_now]) = (mean(gpu, false), mean(gpu, true));
            assert!(fast_now > fast - 0.005, "{gpu:?}: {fast} -> {fast_now}");
            assert!(big_now > big - 0.01, "{gpu:?}: {big} -> {big_now}");
        }
    }

    #[test]
    fn a_fast_gpu_draws_every_frame_at_once() {
        for phase in (0..16_000).step_by(500) {
            assert_eq!(
                run([2_000, 3_000], phase, true, 1),
                run([2_000, 3_000], phase, false, 1)
            );
        }
    }

    /// An output after `n` frames that took the GPU `gpu` each, the last one at `flip`.
    fn after(n: u32, period: Duration, gpu: Duration, flip: Duration) -> Turns {
        let mut turns = Turns::default();
        for i in (0..n).rev() {
            let flip = flip - period * i;
            turns.came(Came {
                flip,
                period,
                commit: Some(flip - period),
                gpu_done: Some(flip - period + gpu),
                gpu_free: None,
            });
        }
        turns
    }

    #[test]
    fn it_waits_only_for_a_screen_that_moves() {
        let (fast, slow) = (US * 8_333, US * 16_667);
        let flip = Duration::from_secs(9);
        let other = Other {
            commit: flip - US * 7_000,
            drawing: false,
            period: fast,
            blank: BLANK,
        };
        let mine = Mine {
            now: flip,
            deadline: flip + slow - BLANK,
        };
        let big = after(9, slow, US * 6_400, flip);
        let ask = |frames| {
            let small = after(frames, fast, US * 4_100, flip - US * 7_300);
            big.wait_for(mine, &small, other)
        };
        assert_eq!(ask(9), Some(flip + US * 1_033 + PATIENCE));
        assert_eq!(ask(2), None);
        // A frame that the GPU did not draw needs no place in the row.
        let mut direct = after(9, fast, US * 4_100, flip - US * 7_300);
        direct.gpu = None;
        assert_eq!(big.wait_for(mine, &direct, other), None);
    }

    #[test]
    fn what_a_frame_cost_leaves_out_the_wait_for_the_one_before() {
        let mut turns = Turns::default();
        turns.came(Came {
            flip: US * 16_000,
            period: US * 8_000,
            commit: Some(US * 1_000),
            gpu_done: Some(US * 11_000),
            gpu_free: Some(US * 7_000),
        });
        assert_eq!(turns.gpu, Some(US * 4_000));
    }
}
