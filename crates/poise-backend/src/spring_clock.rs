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
}
