//! How far the loops advance the scene's springs in one tick.
//!
//! A loop passes the springs the time since its last tick. Two cases bound it:
//!
//! - **A stall during a running animation** (a slow frame, a missed vblank): the springs advance
//!   at most [`MAX_SPRING_STEP`], so they jump a little instead of teleporting.
//! - **The first tick after an idle gap** (no spring ran at the end of the loop's last tick): the
//!   gap is time in which nothing moved, not time the new animation missed. The springs advance
//!   at most one frame of the output, so an animation that starts from rest plays its first
//!   frame instead of jumping 50 ms into its travel.
//!
//! On a real screen the time that counts is when a frame is seen, not when it was drawn:
//! [`SpringClock`] steps from refresh to refresh.

use std::time::Duration;

/// The most the springs advance in one tick when a running animation stalls.
pub const MAX_SPRING_STEP: Duration = Duration::from_millis(50);

/// The step, in seconds, to pass to `PoiseState::sync_scene` for a tick `elapsed` after the
/// loop's last tick. `springs_ran` is whether the scene had a running spring at the end of that
/// last tick; `frame` is one frame of the output the tick draws for.
#[must_use]
pub fn spring_step(elapsed: Duration, springs_ran: bool, frame: Duration) -> f32 {
    let cap = if springs_ran { MAX_SPRING_STEP } else { frame };
    elapsed.min(cap).as_secs_f32()
}

/// The refresh that a frame done at `ready`, after the refresh at `flip`, follows on the screen: a
/// later one when the next refresh is over by then.
#[must_use]
pub fn refresh_before(flip: Duration, ready: Duration, period: Duration) -> Duration {
    let late = ready.saturating_sub(flip).as_nanos() / period.as_nanos().max(1);
    flip + period * u32::try_from(late).unwrap_or(0)
}

/// How long the frames of an animation take of late, from the start of the work until the screen can
/// show them: the middle one of the last three. One slow frame, such as the first that draws a new
/// effect, says nothing about the next.
#[derive(Debug, Clone, Copy, Default)]
pub struct FrameTime([Duration; 3]);

impl FrameTime {
    pub const fn took(&mut self, time: Duration) {
        self.0 = [self.0[1], self.0[2], time];
    }

    #[must_use]
    pub fn expected(&self) -> Duration {
        let mut times = self.0;
        times.sort_unstable();
        times[1]
    }
}

/// The springs' clock on a real screen, on `CLOCK_MONOTONIC`.
///
/// While frames follow each other, each moves the springs from its refresh to the next, by the
/// kernel's times. When the loop got to it does not matter: with the time between two turns of the
/// loop instead, a frame drawn 3 ms late moved 3 ms too far and the next one 3 ms too little.
///
/// All outputs share it. Each sees the springs at its own refreshes, so its steps are even also
/// beside an output with another rate.
#[derive(Debug, Clone, Default)]
pub struct SpringClock {
    /// The springs stand where they are at this time.
    at: Duration,
    /// Whether a spring ran after the last step.
    running: bool,
    /// The last step followed no refresh: the frame it is in is shown at one that is not known yet.
    loose: bool,
    /// How far the springs have moved in all, and how often they started from rest.
    moved: Duration,
    runs: u64,
}

impl SpringClock {
    /// A step for a frame that follows the refresh at `refresh`. `frame` is one frame of its output.
    pub fn to_refresh(&mut self, refresh: Duration, frame: Duration) -> f32 {
        // The first frame moved by one frame, and came on the screen at about this refresh. So this
        // one moves by a whole frame too, not by what was left until the refresh.
        let elapsed = if self.loose {
            frame
        } else {
            refresh.saturating_sub(self.at)
        };
        self.loose = false;
        self.step(refresh, elapsed, frame)
    }

    /// A step at `now` while no refresh is on its way.
    pub fn to_now(&mut self, now: Duration, frame: Duration) -> f32 {
        self.loose = true;
        self.step(now, now.saturating_sub(self.at), frame)
    }

    fn step(&mut self, to: Duration, elapsed: Duration, frame: Duration) -> f32 {
        let dt = spring_step(elapsed, self.running, frame);
        // Never back: another output's refresh may have come first.
        self.at = self.at.max(to);
        self.runs += u64::from(!self.running);
        self.moved += Duration::from_secs_f32(dt);
        dt
    }

    /// Whether a spring runs now, after a pass over the scene.
    pub const fn ran(&mut self, running: bool) {
        self.running = running;
    }

    /// Time that nothing saw (the session was away) is not made up for.
    pub fn restart(&mut self, now: Duration) {
        self.at = self.at.max(now);
    }

    /// What a frame drawn now shows of the springs: which run of them, and how far they are.
    #[must_use]
    pub fn shows(&self) -> Option<(u64, Duration)> {
        self.running.then_some((self.runs, self.moved))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: Duration = Duration::from_micros(16_667);

    #[test]
    fn an_animation_started_after_idle_advances_one_frame() {
        let step = spring_step(Duration::from_secs(3), false, FRAME);
        assert!((step - FRAME.as_secs_f32()).abs() < 1e-6, "{step}");
        // One frame of that output: a 144 Hz screen steps less than a 60 Hz one.
        let fast = Duration::from_nanos(1_000_000_000_000 / 144_000);
        let step = spring_step(Duration::from_secs(3), false, fast);
        assert!((step - fast.as_secs_f32()).abs() < 1e-6, "{step}");
    }

    #[test]
    fn a_first_tick_sooner_than_a_frame_advances_the_time_that_passed() {
        let step = spring_step(Duration::from_millis(4), false, FRAME);
        assert!((step - 0.004).abs() < 1e-6, "{step}");
    }

    /// Two outputs, 120 and 60 Hz, as the DRM loop drives them: one spring clock for the whole
    /// scene, ticked by each output's vblank, with the first tick from `post_dispatch` capped at
    /// the fastest output's frame. What the 60 Hz output shows moves on its first frame and never
    /// moves by more than one of its own frames (no frame without a step, no double step).
    #[test]
    fn two_outputs_at_different_rates_show_no_missing_or_double_step() {
        let fast = Duration::from_nanos(1_000_000_000_000 / 120_000);
        let slow = Duration::from_nanos(1_000_000_000_000 / 60_000);
        // The idle gap ends at 3 s with a post_dispatch tick that starts the spring; vblanks of
        // both outputs follow at offsets that do not line up.
        let start = Duration::from_secs(3);
        let mut vblanks: Vec<(Duration, bool)> = (0..40)
            .map(|i| (start + Duration::from_micros(1_300) + fast * i, false))
            .chain((0..20).map(|i| (start + Duration::from_micros(5_100) + slow * i, true)))
            .collect();
        vblanks.sort();

        let mut last_tick = Duration::ZERO;
        let mut springs_ran = false;
        let mut spring_time = 0.0_f32;
        let mut tick = |now: Duration, frame: Duration, spring_time: &mut f32| {
            *spring_time += spring_step(now - last_tick, springs_ran, frame);
            last_tick = now;
            springs_ran = true;
        };
        tick(start, fast.min(slow), &mut spring_time);
        let first = spring_time;
        assert!(first > 0.0 && first <= fast.as_secs_f32() + 1e-6, "{first}");

        let mut shown_on_slow = vec![first];
        for (at, is_slow) in vblanks {
            tick(at, if is_slow { slow } else { fast }, &mut spring_time);
            if is_slow {
                shown_on_slow.push(spring_time);
            }
        }
        for pair in shown_on_slow.windows(2) {
            let step = pair[1] - pair[0];
            assert!(
                step > 0.0 && step <= slow.as_secs_f32() + 1e-4,
                "60 Hz output stepped {step}s: {shown_on_slow:?}"
            );
        }
    }

    #[test]
    fn a_stall_mid_animation_advances_at_most_fifty_ms() {
        let step = spring_step(Duration::from_millis(200), true, FRAME);
        assert!((step - 0.05).abs() < 1e-6, "{step}");
        let step = spring_step(Duration::from_millis(30), true, FRAME);
        assert!((step - 0.03).abs() < 1e-6, "{step}");
    }

    const HZ_120: Duration = Duration::from_nanos(8_333_333);
    const US: Duration = Duration::from_micros(1);

    /// How late the loop came to each refresh, on a computer that does other work.
    const LATE_US: [u32; 12] = [
        90, 3_100, 200, 5_400, 150, 4_200, 7_000, 120, 2_600, 6_100, 80, 3_900,
    ];

    /// How far each step was from the frame it was on the screen, summed.
    fn uneven(steps: impl Iterator<Item = f32>) -> f32 {
        steps.map(|s| (s - HZ_120.as_secs_f32()).abs()).sum()
    }

    #[test]
    fn a_loop_that_comes_late_moves_every_frame_by_the_same() {
        let start = Duration::from_secs(100);
        let flips = || {
            (1u32..)
                .zip(LATE_US)
                .map(|(i, l)| (start + HZ_120 * i, US * l))
        };

        let mut last = start;
        let by_the_loop = uneven(flips().map(|(flip, late)| {
            let now = flip + late;
            spring_step(now - std::mem::replace(&mut last, now), true, HZ_120)
        }));

        let mut clock = SpringClock::default();
        clock.to_refresh(start, HZ_120);
        clock.ran(true);
        let by_the_refresh = uneven(flips().map(|(flip, late)| {
            let step = clock.to_refresh(refresh_before(flip, flip + late, HZ_120), HZ_120);
            clock.ran(true);
            step
        }));
        assert!(
            by_the_refresh * 100.0 < by_the_loop,
            "{by_the_refresh} against {by_the_loop}"
        );
    }

    #[test]
    fn an_animation_from_rest_moves_by_whole_frames_from_the_start() {
        let mut clock = SpringClock::default();
        // Drawn 5 ms before the refresh that shows it.
        let refresh = Duration::from_secs(3);
        let mut steps = vec![clock.to_now(refresh - US * 5_000, HZ_120)];
        clock.ran(true);
        for i in 0..3 {
            steps.push(clock.to_refresh(refresh + HZ_120 * i, HZ_120));
        }
        assert!(uneven(steps.iter().copied()) < 1e-6, "{steps:?}");
    }

    #[test]
    fn a_refresh_that_no_frame_can_make_is_stepped_over_at_once() {
        let mut clock = SpringClock::default();
        let flip = Duration::from_secs(3);
        clock.to_refresh(flip, HZ_120);
        clock.ran(true);
        // 10 ms late: the frame is seen one refresh later, and shows the springs as of then.
        let next = flip + HZ_120;
        let step = clock.to_refresh(refresh_before(next, next + US * 10_000, HZ_120), HZ_120);
        assert!((step - 2.0 * HZ_120.as_secs_f32()).abs() < 1e-6, "{step}");
        let step = clock.to_refresh(next + HZ_120 * 2, HZ_120);
        assert!((step - HZ_120.as_secs_f32()).abs() < 1e-6, "{step}");
    }

    #[test]
    fn two_outputs_at_different_rates_both_step_evenly() {
        let slow = HZ_120 * 2;
        let start = Duration::from_secs(3);
        let mut flips: Vec<(Duration, bool)> = (0..20)
            .map(|i| (start + HZ_120 * i, false))
            .chain((0..10).map(|i| (start + US * 3_000 + slow * i, true)))
            .collect();
        flips.sort();
        let mut clock = SpringClock::default();
        let mut seen: [Vec<Duration>; 2] = [vec![], vec![]];
        for (flip, is_slow) in flips {
            clock.to_refresh(flip, if is_slow { slow } else { HZ_120 });
            clock.ran(true);
            seen[usize::from(is_slow)].push(clock.shows().unwrap().1);
        }
        for (seen, period) in seen.iter().zip([HZ_120, slow]) {
            // After the first, which starts the springs.
            for pair in seen[1..].windows(2) {
                let off = (pair[1] - pair[0]).abs_diff(period);
                assert!(off < US, "{off:?} off at {period:?}");
            }
        }
    }

    #[test]
    fn one_slow_frame_does_not_move_the_next_ones_ahead() {
        let mut time = FrameTime::default();
        for ms in [2, 2, 60, 2] {
            time.took(US * ms * 1000);
            assert!(time.expected() <= US * 2_000, "{time:?}");
        }
        // Two in a row do: the frames have become slower.
        time.took(US * 12_000);
        time.took(US * 12_000);
        assert_eq!(time.expected(), US * 12_000);
    }

    #[test]
    fn frames_that_always_take_longer_than_a_refresh_step_by_two() {
        let mut clock = SpringClock::default();
        let start = Duration::from_secs(3);
        for i in 0..4 {
            // Begun 1 ms after a refresh and done 9 ms later: seen at every second one.
            let flip = start + HZ_120 * 2 * i;
            let step = clock.to_refresh(refresh_before(flip, flip + US * 10_000, HZ_120), HZ_120);
            clock.ran(true);
            if i > 0 {
                assert!((step - 2.0 * HZ_120.as_secs_f32()).abs() < 1e-6, "{step}");
            }
        }
    }
}
