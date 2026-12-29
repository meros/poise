//! A value that goes from one to another in a set time, also when it is called back on the way.

pub(super) const ACCELERATE: [f32; 4] = [0.3, 0.0, 1.0, 1.0];

pub(super) const DECELERATE: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

/// Posture's curves (`crates/tokens/src/motion.rs`).
pub(super) const STANDARD: [f32; 4] = [0.2, 0.0, 0.0, 1.0];

/// How far into it a change of state is in the pass that starts it: one frame at 120 Hz. One that
/// started at its old value drew nothing in that pass, so a key that moved the focus was first
/// shown a frame later, when the clock had moved (`focus_key_to_frame`, 1 ms in v0.8 and 17.5 ms
/// headless in 0.9).
const FIRST_STEP_MS: u64 = 8;

pub(super) trait Mix: Copy + PartialEq {
    fn mix(a: Self, b: Self, t: f32) -> Self;
}

impl Mix for f32 {
    fn mix(a: Self, b: Self, t: f32) -> Self {
        lerp(a, b, t)
    }
}

/// A value on its way to another one.
#[derive(Debug, Clone, Copy)]
pub(super) struct Fade<T> {
    from: T,
    pub(super) to: T,
    since: u64,
    ms: f32,
}

impl<T: Mix> Fade<T> {
    /// At `value`, and not moving.
    pub(super) const fn at(value: T, ms: f32) -> Self {
        Self {
            from: value,
            to: value,
            since: 0,
            ms,
        }
    }

    pub(super) fn now(&self, now_ms: u64) -> T {
        let t = now_ms.saturating_sub(self.since) as f32 / self.ms;
        if t >= 1.0 || self.from == self.to {
            return self.to;
        }
        T::mix(self.from, self.to, curve(STANDARD, t))
    }

    /// Head for `to` from where it is now, or be there at once.
    pub(super) fn head(&mut self, to: T, animate: bool, now_ms: u64) {
        if !animate {
            self.from = to;
            self.to = to;
        } else if self.to != to {
            self.from = self.now(now_ms);
            self.to = to;
            self.since = now_ms;
        }
    }

    /// The value to draw now. A fade that is over is [`Self::done`] after this.
    pub(super) fn draw(&mut self, now_ms: u64) -> T {
        if now_ms.saturating_sub(self.since) as f32 >= self.ms {
            self.from = self.to;
        }
        self.now(now_ms)
    }

    pub(super) fn done(&self) -> bool {
        self.from == self.to
    }

    /// As [`Self::head`], for a change of state: drawn a first step on in the pass that makes it
    /// ([`FIRST_STEP_MS`]).
    fn head_state(&mut self, to: T, animate: bool, now_ms: u64) {
        let turns = self.to != to;
        self.head(to, animate, now_ms);
        if turns && animate {
            self.since = now_ms.saturating_sub(FIRST_STEP_MS);
        }
    }

    /// As [`Self::head_state`], at the pace `ms`; one that is under way to `to` keeps its own.
    pub(super) fn head_in(&mut self, to: T, ms: f32, animate: bool, now_ms: u64) {
        let turns = self.to != to;
        self.head_state(to, animate, now_ms);
        if turns {
            self.ms = ms;
        }
    }

    /// Head for `to` beside `lead`, which has been under way for a while, perhaps to its end.
    pub(super) fn head_beside<L: Mix>(
        &mut self,
        to: T,
        lead: &Fade<L>,
        animate: bool,
        now_ms: u64,
    ) {
        self.head(to, animate, now_ms);
        self.since = lead.since;
        self.ms = lead.ms;
    }
}

/// Where a `cubic-bezier(x1, y1, x2, y2)` is at `t`.
pub(super) fn curve([x1, y1, x2, y2]: [f32; 4], t: f32) -> f32 {
    if t <= 0.0 {
        return 0.0;
    }
    if t >= 1.0 {
        return 1.0;
    }
    let at = |a: f32, b: f32, s: f32| {
        let r = 1.0 - s;
        3.0 * r * r * s * a + 3.0 * r * s * s * b + s * s * s
    };
    let (mut low, mut high) = (0.0_f32, 1.0_f32);
    for _ in 0..18 {
        let mid = (low + high) * 0.5;
        if at(x1, x2, mid) < t {
            low = mid;
        } else {
            high = mid;
        }
    }
    at(y1, y2, (low + high) * 0.5)
}

/// How far a window that opens has come after `t` of its time.
pub(crate) fn arriving(t: f32) -> f32 {
    curve(DECELERATE, t)
}

/// How far a window that closes has come after `t` of its time.
pub(crate) fn leaving(t: f32) -> f32 {
    curve(ACCELERATE, t)
}

/// The time after which a window that closes has come `far`: [`leaving`] the other way round.
pub(crate) fn left_after(far: f32) -> f32 {
    let (mut low, mut high) = (0.0_f32, 1.0_f32);
    for _ in 0..18 {
        let mid = (low + high) * 0.5;
        if leaving(mid) < far {
            low = mid;
        } else {
            high = mid;
        }
    }
    (low + high) * 0.5
}

pub(super) fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}
