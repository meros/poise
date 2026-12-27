//! A motion as a formula of time: where it began, how fast, when, where it goes and on what
//! spring. Nothing is stepped, so the place at a time does not depend on the frames drawn before.

use crate::spring::{Spring, SpringConfig};

/// `N` values on their way together, on one spring from one moment on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Motion<const N: usize> {
    pub from: [f64; N],
    /// Per second, at `since`.
    pub speed: [f64; N],
    /// In seconds. Before it, all values are `from`.
    pub since: f64,
    pub to: [f64; N],
    pub spring: SpringConfig,
}

impl<const N: usize> Motion<N> {
    /// The values at `t`, and how fast they change.
    #[must_use]
    pub fn at(&self, t: f64) -> ([f64; N], [f64; N]) {
        // The equation is linear: what is left of a distance and of a speed is the same for all.
        let part = |value, velocity| {
            let spring = Spring {
                value,
                target: 0.0,
                velocity,
                config: self.spring,
            };
            spring.evaluate(t - self.since)
        };
        let ((a, da), (b, db)) = (part(1.0, 0.0), part(0.0, 1.0));
        let far = |i: usize| self.from[i] - self.to[i];
        (
            std::array::from_fn(|i| self.to[i] + a * far(i) + b * self.speed[i]),
            std::array::from_fn(|i| da * far(i) + db * self.speed[i]),
        )
    }

    /// The motion from where this one is at `t` to other goals. It goes on at the speed it has,
    /// but a softer spring takes over no more than it can stop on the way: the speed of a stiff
    /// one, cut off in the middle, would carry it far past the goal.
    #[must_use]
    pub fn go(&self, t: f64, to: [f64; N], spring: SpringConfig) -> Self {
        let (from, mut speed) = self.at(t);
        if spring.frequency() < self.spring.frequency() {
            for i in 0..N {
                let most = spring.frequency() * (to[i] - from[i]).abs();
                speed[i] = speed[i].clamp(-most, most);
            }
        }
        Self {
            from,
            speed,
            since: t,
            to,
            spring,
        }
    }

    /// Whether what is left at `t` would not be seen: every value is within `near` of its goal,
    /// and would take a twenty-fourth of a second or more for that distance. A motion that passes
    /// its goal fast is near it but not slow.
    #[must_use]
    pub fn rests(&self, t: f64, near: [f64; N]) -> bool {
        let (values, speeds) = self.at(t);
        t >= self.since
            && (0..N).all(|i| {
                (values[i] - self.to[i]).abs() <= near[i] && speeds[i].abs() <= near[i] * SLOW
            })
    }
}

/// A critically damped spring of the usual stiffness moves this many times its distance per
/// second just before it rests.
const SLOW: f64 = 24.0;

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const PX: f64 = 0.25;

    fn slow() -> SpringConfig {
        SpringConfig::critically_damped(420.0)
    }

    /// The spring of a resize key.
    fn fast() -> SpringConfig {
        SpringConfig::critically_damped(420.0 * 320.0)
    }

    fn from_rest<const N: usize>(from: [f64; N], to: [f64; N], spring: SpringConfig) -> Motion<N> {
        Motion {
            from,
            speed: [0.0; N],
            since: 0.0,
            to,
            spring,
        }
    }

    fn furthest(m: &Motion<1>) -> f64 {
        let at = |i| m.at(m.since + f64::from(i) / 10_000.0).0[0];
        (0..10_000).map(at).fold(f64::MIN, f64::max)
    }

    /// A resize key moved an edge 40 px, and another layout takes over in the middle of that.
    #[test]
    fn a_softer_spring_does_not_go_past_its_goal() {
        for ms in [1.0, 2.7, 4.2, 8.3, 16.7] {
            for goal in [40.0, 41.0, 60.0] {
                let key = from_rest([0.0], [40.0], fast());
                let next = key.go(ms / 1000.0, [goal], slow());
                let past = furthest(&next) - goal.max(next.from[0]);
                assert!(past < PX, "{ms} ms, to {goal}: {past} px too far");
            }
        }
    }

    #[test]
    fn the_same_spring_goes_on_at_its_speed() {
        let m = from_rest([0.0], [200.0], slow());
        let speed = m.at(0.05).1;
        assert!(speed[0] > 1000.0);
        assert_eq!(m.go(0.05, [50.0], slow()).speed, speed);
        assert_eq!(m.go(0.05, [50.0], fast()).speed, speed);
    }

    fn frames_to_rest<const N: usize>(m: &Motion<N>, near: f64) -> usize {
        (1..600)
            .find(|i| m.rests(*i as f64 / 60.0, [near; N]))
            .expect("rests")
    }

    /// A tile that grows to fullscreen (1500 px) stops drawing once it is within a quarter pixel
    /// and slow, about a third of its frames sooner than at a twentieth.
    #[test]
    fn a_long_move_rests_within_a_quarter_pixel_sooner() {
        let m = from_rest(
            [14.0, 14.0, 380.0, 500.0],
            [0.0, 0.0, 1920.0, 1080.0],
            slow(),
        );
        let (full, quarter) = (frames_to_rest(&m, 0.01), frames_to_rest(&m, PX));
        assert!((29..=34).contains(&quarter), "{quarter}");
        assert!(quarter + 8 <= full, "{quarter} of {full}");
    }

    #[test]
    fn a_motion_passing_its_goal_fast_does_not_rest() {
        let mut m = from_rest([0.1], [0.0], slow());
        m.speed = [800.0];
        assert!(!m.rests(0.0, [PX]));
        assert!(m.at(1.0 / 600.0).0[0] > PX, "it went on past its goal");
    }

    /// Near and slow on three edges, but the fourth still far: no rest.
    #[test]
    fn every_value_must_be_near_and_slow() {
        let m = from_rest([0.0; 4], [0.1, 0.1, 0.1, 40.0], slow());
        assert!(!m.rests(1.0 / 60.0, [PX; 4]));
        assert!(m.rests(2.0, [PX; 4]));
    }

    proptest! {
        /// The place does not depend on the times it was asked at, nor on being sent to the same
        /// goal again.
        #[test]
        fn a_motion_is_the_same_in_one_step_or_two(
            stiffness in 20.0_f64..1200.0,
            zeta in 0.1_f64..4.0,
            from in -1000.0_f64..1000.0,
            to in -1000.0_f64..1000.0,
            speed in -2000.0_f64..2000.0,
            first in 0.001_f64..0.25,
            second in 0.001_f64..0.25,
        ) {
            let spring = SpringConfig::with_damping_ratio(stiffness, zeta, crate::SpringUnit::Pixels);
            let m = Motion { from: [from, 1.0], speed: [speed, 0.0], since: 3.0, to: [to, 0.0], spring };
            let t = 3.0 + first + second;
            let (one, two) = (m.at(t), m.go(3.0 + first, m.to, spring).at(t));
            for i in 0..2 {
                prop_assert!((one.0[i] - two.0[i]).abs() < 1e-7, "{one:?} {two:?}");
                prop_assert!((one.1[i] - two.1[i]).abs() < 1e-5, "{one:?} {two:?}");
            }
        }

        /// From rest a critically damped motion goes straight to its goal.
        #[test]
        fn from_rest_it_goes_straight(from in -3000.0_f64..3000.0, to in -3000.0_f64..3000.0) {
            let m = from_rest([from], [to], slow());
            let mut last = (to - from).abs();
            for i in 1..200 {
                let left = (to - m.at(f64::from(i) / 100.0).0[0]) * (to - from).signum();
                prop_assert!(left <= last + 1e-9 && left >= -1e-9, "{left} after {last}");
                last = left;
            }
        }
    }
}
