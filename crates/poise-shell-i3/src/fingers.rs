//! Fingers that hold a value: how far it is, how fast it goes, and where it lands when they let
//! go. The overview, the swipe between workspaces and a strip that scrolls all follow this.

use std::collections::VecDeque;

use poise_math::{DEFAULT_RUBBER_BAND_RESISTANCE, rubber_band_clamp};

/// How far ahead a release looks at the fingers' speed, in seconds.
pub const FLICK_TAU_S: f32 = 0.2;
/// The fingers' speed is measured over this long before the release.
const VELOCITY_WINDOW_MS: u32 = 100;
/// Held still this long before the release, the fingers had no speed.
const STILL_MS: u32 = 50;

/// What the value does at the ends of its range.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Ends {
    /// It has none.
    Free,
    /// It stops.
    Stop { min: f32, max: f32 },
    /// It pulls against a rubber band, and never gets `size` beyond.
    Band { min: f32, max: f32, size: f32 },
}

/// A value that fingers hold.
#[derive(Debug, Clone)]
pub struct Fingers {
    /// The value when they took it.
    start: f32,
    /// How far they went since, also beyond the ends.
    travel: f32,
    ends: Ends,
    /// `(time, value)` of the last updates, oldest first.
    samples: VecDeque<(u32, f32)>,
}

impl Fingers {
    /// Fingers take a value at `start`.
    #[must_use]
    pub fn hold(start: f32, ends: Ends, time_ms: u32) -> Self {
        Self {
            start,
            travel: 0.0,
            ends,
            samples: VecDeque::from([(time_ms, start)]),
        }
    }

    /// The value was at `start` when they took it. Returns where it is now.
    pub fn start_from(&mut self, start: f32) -> f32 {
        self.start = start;
        let at = self.at();
        // The step to there is none of theirs.
        let by = at - self.samples.back().map_or(at, |s| s.1);
        for sample in &mut self.samples {
            sample.1 += by;
        }
        at
    }

    /// They went `by` further. Returns where the value is.
    pub fn follow(&mut self, by: f32, time_ms: u32) -> f32 {
        self.travel += by;
        let at = self.at();
        self.samples.push_back((time_ms, at));
        while self.samples.len() > 2
            && self
                .samples
                .front()
                .is_some_and(|&(t, _)| time_ms.saturating_sub(t) > VELOCITY_WINDOW_MS)
        {
            self.samples.pop_front();
        }
        at
    }

    /// Where the value is.
    #[must_use]
    pub fn at(&self) -> f32 {
        let raw = self.start + self.travel;
        match self.ends {
            Ends::Free => raw,
            Ends::Stop { min, max } => raw.clamp(min, max),
            Ends::Band { min, max, size } => rubber_band_clamp(
                f64::from(raw),
                f64::from(min),
                f64::from(max),
                f64::from(size),
                DEFAULT_RUBBER_BAND_RESISTANCE,
            ) as f32,
        }
    }

    /// How fast the value goes at `time_ms`, a second. None when they held it still.
    #[must_use]
    pub fn speed(&self, time_ms: u32) -> f32 {
        let (Some(&(t1, p1)), Some(&(t0, p0))) = (self.samples.back(), self.samples.front()) else {
            return 0.0;
        };
        if time_ms.saturating_sub(t1) >= STILL_MS || t1 <= t0 {
            return 0.0;
        }
        (p1 - p0) / ((t1 - t0) as f32 / 1000.0)
    }

    /// Where the value would land if they let go at `time_ms`: where it is and where its speed
    /// takes it. A cancelled gesture gives it back where they took it.
    #[must_use]
    pub fn landing(&self, cancelled: bool, time_ms: u32) -> f32 {
        if cancelled {
            self.start
        } else {
            self.at() + self.speed(time_ms) * FLICK_TAU_S
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_value_stops_at_its_ends_and_the_travel_goes_on() {
        let mut f = Fingers::hold(0.0, Ends::Stop { min: 0.0, max: 1.0 }, 0);
        assert_eq!(f.follow(1.5, 10), 1.0);
        // The way beyond the end has to come back first.
        assert_eq!(f.follow(-0.25, 20), 1.0);
        assert_eq!(f.follow(-0.5, 30), 0.75);
    }

    #[test]
    fn a_rubber_band_never_reaches_its_size() {
        let ends = Ends::Band {
            min: -1000.0,
            max: 0.0,
            size: 1000.0,
        };
        let mut f = Fingers::hold(0.0, ends, 0);
        assert_eq!(f.follow(-300.0, 10), -300.0);
        let at = f.follow(100_000.0, 20);
        assert!(at > 0.0 && at < 1000.0, "{at}");
    }

    #[test]
    fn the_speed_is_that_of_the_last_100_ms() {
        let mut f = Fingers::hold(0.0, Ends::Free, 0);
        // Slowly for long, then 10 a ms.
        f.follow(1.0, 1000);
        for i in 1..=10 {
            f.follow(100.0, 1000 + i * 10);
        }
        assert!((f.speed(1110) - 10_000.0).abs() < 1.0, "{}", f.speed(1110));
        assert!((f.landing(false, 1110) - 3001.0).abs() < 1.0);
        // Held still.
        assert_eq!(f.speed(1150), 0.0);
        assert_eq!(f.landing(false, 1150), 1001.0);
        assert_eq!(f.landing(true, 1110), 0.0);
    }
}
