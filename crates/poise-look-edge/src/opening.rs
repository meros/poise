//! Where the next window opens: the ring of the focused window is heavier on that side, for a
//! moment after the user chose it, or always (`next_window`).

use poise_desktop::Side;
use poise_math::{LinearRgba, Motion, SpringConfig};
use poise_scene::HeavySides;
use poise_types::NextWindow;

/// How much wider the ring is there.
const DEPTH: f32 = 4.0;

/// The heavy side of a ring, on its way in, out or to another side.
#[derive(Debug, Clone)]
pub(crate) struct Opening {
    /// How much wider the ring is at the left, top, right and bottom.
    sides: Motion<4>,
    /// The side it heads for, until the time beside it; `u64::MAX` is for good.
    shown: Option<(Side, u64)>,
    /// The time that is drawn, in seconds.
    now: f64,
}

const fn index(side: Side) -> usize {
    match side {
        Side::Left => 0,
        Side::Top => 1,
        Side::Right => 2,
        Side::Bottom => 3,
    }
}

fn seconds(ms: u64) -> f64 {
    ms as f64 / 1000.0
}

impl Opening {
    fn new(now_ms: u64) -> Self {
        Self {
            sides: Motion {
                from: [0.0; 4],
                speed: [0.0; 4],
                since: seconds(now_ms),
                to: [0.0; 4],
                spring: SpringConfig::default(),
            },
            shown: None,
            now: seconds(now_ms),
        }
    }

    /// The next window opens at `side`; `chosen`: the user said so just now. What `shows` is with
    /// the time it takes to come.
    pub(crate) fn point(
        this: &mut Option<Self>,
        side: Side,
        chosen: bool,
        shows: NextWindow,
        now_ms: u64,
    ) {
        let until = match shows {
            NextWindow::Always => u64::MAX,
            NextWindow::For(ms) if chosen => now_ms + ms as u64,
            NextWindow::For(_) => {
                // It was there for good until the setting changed.
                if let Some(this) = this {
                    this.shown.take_if(|(_, until)| *until == u64::MAX);
                }
                return;
            }
            NextWindow::Off => {
                if let Some(this) = this {
                    this.shown = None;
                }
                return;
            }
        };
        let this = this.get_or_insert_with(|| Self::new(now_ms));
        this.shown = Some((side, until));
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
        self.now = seconds(now_ms);
        let heavy = self.shown.map(|(at, _)| index(at));
        let to = std::array::from_fn(|i| {
            if heavy == Some(i) {
                f64::from(DEPTH)
            } else {
                0.0
            }
        });
        match spring {
            Some(spring) if to != self.sides.to => self.sides = self.sides.go(self.now, to, spring),
            Some(_) => {}
            None => (self.sides.from, self.sides.to, self.sides.speed) = (to, to, [0.0; 4]),
        }
    }

    fn rests(&self) -> bool {
        self.sides.rests(self.now, [0.05; 4])
    }

    /// Whether the ring has a heavy side, or is getting one.
    pub(crate) const fn shows(&self) -> bool {
        self.shown.is_some()
    }

    /// Whether time alone still changes it.
    pub(crate) fn changes(&self) -> bool {
        self.shown.is_none_or(|(_, until)| until != u64::MAX) || !self.rests()
    }

    /// Nothing is left to draw.
    pub(crate) fn is_over(&self) -> bool {
        self.shown.is_none() && self.rests()
    }

    pub(crate) fn heavy(&self, color: LinearRgba) -> HeavySides {
        HeavySides {
            by: self.sides.at(self.now).0.map(|by| by.max(0.0) as f32),
            color,
        }
    }
}
