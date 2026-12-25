//! Where the next window opens: the ring of the focused window is heavier on that side, for a
//! moment after the user chose it.

use poise_desktop::Side;
use poise_math::{LinearRgba, Spring, SpringConfig};
use poise_scene::HeavySides;

/// How long it stays after the user chose the side, with the time it takes to come.
const SHOWN_MS: u64 = 1400;
/// How much wider the ring is there.
const DEPTH: f32 = 4.0;

/// The heavy side of a ring, on its way in, out or to another side.
#[derive(Debug, Clone)]
pub(crate) struct Opening {
    /// How much wider the ring is at the left, top, right and bottom.
    sides: [Spring; 4],
    /// The side it heads for, until the time beside it.
    shown: Option<(Side, u64)>,
    /// The time that `sides` are at.
    now_ms: u64,
}

const fn index(side: Side) -> usize {
    match side {
        Side::Left => 0,
        Side::Top => 1,
        Side::Right => 2,
        Side::Bottom => 3,
    }
}

impl Opening {
    fn new(now_ms: u64) -> Self {
        Self {
            sides: [Spring::new(0.0, SpringConfig::default()); 4],
            shown: None,
            now_ms,
        }
    }

    /// The user chose `side`.
    pub(crate) fn choose(this: &mut Option<Self>, side: Side, now_ms: u64) {
        let this = this.get_or_insert_with(|| Self::new(now_ms));
        this.shown = Some((side, now_ms + SHOWN_MS));
    }

    /// Move on to `now_ms`, at once without a `spring`. `side` is where the next window opens
    /// still; `waits` while one that opened there is not drawn yet.
    pub(crate) fn step(
        &mut self,
        side: Option<Side>,
        waits: bool,
        spring: Option<SpringConfig>,
        now_ms: u64,
    ) {
        self.shown
            .take_if(|&mut (at, until)| !waits && (side != Some(at) || now_ms >= until));
        let dt = now_ms.saturating_sub(self.now_ms) as f64 / 1000.0;
        self.now_ms = now_ms;
        for (i, s) in self.sides.iter_mut().enumerate() {
            let heavy = self.shown.is_some_and(|(at, _)| index(at) == i);
            let target = if heavy { f64::from(DEPTH) } else { 0.0 };
            if let Some(spring) = spring {
                s.step(dt);
                s.config = spring;
                s.set_target(target);
            } else {
                s.snap_to(target);
            }
        }
    }

    /// Whether the ring has a heavy side, or is getting one.
    pub(crate) const fn shows(&self) -> bool {
        self.shown.is_some()
    }

    /// Nothing is left to draw.
    pub(crate) fn is_over(&self) -> bool {
        self.shown.is_none() && self.sides.iter().all(Spring::is_settled)
    }

    pub(crate) fn heavy(&self, color: LinearRgba) -> HeavySides {
        HeavySides {
            by: self.sides.map(|s| s.value_f32().max(0.0)),
            color,
        }
    }
}
