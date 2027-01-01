//! Where the time goes from a change of a window's size to its first picture at the new size.
//!
//! One line per window and change, for `poisectl debug dump`. It only notes times at places the
//! loop passes anyway: it wakes nothing and keeps a handful of finished lines.
//! docs/internals/PERFORMANCE.md says how to read them.

use std::collections::VecDeque;
use std::time::Duration;

use poise_types::{OutputId, WindowId};
use poise_wayland::Serial;
use serde_json::{Value, json};

/// How many finished lines are kept.
const KEPT: usize = 16;

/// A change that is not on the screen yet. Times are on `CLOCK_MONOTONIC`.
#[derive(Debug, Clone)]
struct Change {
    window: WindowId,
    output: Option<OutputId>,
    serial: Serial,
    /// The size it had, and the one it was asked for.
    old: (i32, i32),
    new: (i32, i32),
    asked: Duration,
    /// Its configure left Poise.
    told: Duration,
    /// It waits for a frame callback since then: some apps draw only after that.
    waits_since: Option<Duration>,
    /// How long it waited for its first one.
    callback: Option<Duration>,
    acked: Option<Duration>,
    /// Pictures that came after the configure and were not the answer.
    outdated: u32,
    /// The commit with the new picture came.
    drawn: Option<Duration>,
    /// And the app's GPU was done with it.
    ready: Option<Duration>,
    /// The first frame with it: when Poise began it, and handed it over.
    frame: Option<(Duration, Duration)>,
}

/// What happened, in milliseconds. The steps follow one another; `callback` and `ack` lie inside
/// `app`.
#[derive(Debug, Clone, Copy, Default, PartialEq, serde::Serialize)]
pub struct Steps {
    /// Poise: from the key or the command until the configure was out.
    pub tell_ms: f64,
    /// The app: from there until it committed the new picture.
    pub app_ms: f64,
    /// Of that, until it was let draw, when it waited for a frame callback.
    pub callback_ms: Option<f64>,
    /// Of that, until it acknowledged the new size.
    pub ack_ms: Option<f64>,
    /// The app's GPU, after its commit.
    pub fence_ms: f64,
    /// Poise: until it began a frame with the picture, for the other windows or for the screen.
    pub wait_ms: f64,
    /// Poise: its work on that frame, on the CPU.
    pub frame_ms: f64,
    /// Poise's GPU and the screen: until the frame was seen. 0 without a real screen.
    pub flip_ms: f64,
    pub total_ms: f64,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
struct Line {
    window: u64,
    from: (i32, i32),
    to: (i32, i32),
    /// Pictures drawn at an outdated size after the configure.
    outdated: u32,
    #[serde(flatten)]
    steps: Steps,
}

#[derive(Debug, Default)]
pub(crate) struct ResizeTimes {
    /// When the input that is handled now happened.
    input: Option<Duration>,
    open: Vec<Change>,
    done: VecDeque<Line>,
    worst: Option<Line>,
    count: u64,
}

fn ms(from: Duration, to: Duration) -> f64 {
    let us = to.saturating_sub(from).as_micros() as f64;
    us / 1000.0
}

impl ResizeTimes {
    /// The shell is about to hear of an input from `at`, or is done with it.
    pub(crate) fn input(&mut self, at: Option<Duration>) {
        self.input = at;
    }

    /// The change that is made at `now` began here.
    pub(crate) fn asked(&self, now: Duration) -> Duration {
        self.input.map_or(now, |at| at.min(now))
    }

    /// A window that can be seen was asked for another size. A change that was still on its way
    /// is dropped: its picture may never come.
    pub(crate) fn told(
        &mut self,
        window: WindowId,
        output: Option<OutputId>,
        serial: Serial,
        (old, new): ((i32, i32), (i32, i32)),
        asked: Duration,
    ) {
        self.forget(window);
        self.open.push(Change {
            window,
            output,
            serial,
            old,
            new,
            asked,
            told: asked,
            waits_since: None,
            callback: None,
            acked: None,
            outdated: 0,
            drawn: None,
            ready: None,
            frame: None,
        });
    }

    /// The configures of the change that began at `asked` are out. `waits` says whether a window
    /// waits for a frame callback.
    pub(crate) fn flushed(
        &mut self,
        asked: Duration,
        now: Duration,
        waits: impl Fn(WindowId) -> bool,
    ) {
        for c in self.open.iter_mut().filter(|c| c.asked == asked) {
            c.told = now;
            c.waits_since = waits(c.window).then_some(now);
        }
    }

    fn of(&mut self, window: WindowId) -> Option<&mut Change> {
        self.open.iter_mut().find(|c| c.window == window)
    }

    /// Whether anything is on its way.
    pub(crate) fn is_idle(&self) -> bool {
        self.open.is_empty()
    }

    pub(crate) fn waits_for_callback(&mut self, window: WindowId, now: Duration) {
        if let Some(c) = self.of(window).filter(|c| c.drawn.is_none())
            && c.callback.is_none()
        {
            c.waits_since.get_or_insert(now);
        }
    }

    pub(crate) fn callback(&mut self, window: WindowId, now: Duration) {
        if let Some(c) = self.of(window).filter(|c| c.drawn.is_none())
            && c.waits_since.is_some()
        {
            c.callback.get_or_insert(now);
        }
    }

    pub(crate) fn acked(&mut self, window: WindowId, serial: Serial, now: Duration) {
        if let Some(c) = self.of(window).filter(|c| !serial.is_before(c.serial)) {
            c.acked.get_or_insert(now);
        }
    }

    /// A commit with a buffer came for `window`; its GPU may still draw it.
    pub(crate) fn came(&mut self, window: WindowId, now: Duration) {
        if let Some(c) = self.of(window).filter(|c| c.ready.is_none()) {
            // Until `ready` says that it was the answer.
            c.drawn = Some(now);
        }
    }

    /// That commit took effect, and the window has the size `size` now.
    pub(crate) fn ready(&mut self, window: WindowId, size: (i32, i32), now: Duration) {
        let Some(c) = self.of(window).filter(|c| c.ready.is_none()) else {
            return;
        };
        // One that keeps a size of its own (whole characters) answers with a third.
        if c.acked.is_some() && (size == c.new || size != c.old) {
            c.ready = Some(now);
            c.drawn.get_or_insert(now);
        } else {
            c.outdated += 1;
            c.drawn = None;
        }
    }

    /// A frame of `output` (or the only one) that was begun at `began` is on its way at `now`.
    /// `held` says which windows it still shows as they were.
    pub(crate) fn submitted(
        &mut self,
        output: Option<OutputId>,
        (began, now): (Duration, Duration),
        held: impl Fn(WindowId) -> bool,
    ) {
        for c in &mut self.open {
            let here = output.is_none() || c.output == output;
            if here && c.frame.is_none() && c.ready.is_some_and(|r| r <= began) && !held(c.window) {
                c.frame = Some((began, now));
            }
        }
    }

    /// The last submitted frame of `output` was seen at `now`.
    pub(crate) fn shown(&mut self, output: Option<OutputId>, now: Duration) {
        let mut i = 0;
        while i < self.open.len() {
            let c = &self.open[i];
            let here = output.is_none() || c.output == output;
            if here && c.frame.is_some() {
                let c = self.open.swap_remove(i);
                self.finish(&c, now);
            } else {
                i += 1;
            }
        }
    }

    fn finish(&mut self, c: &Change, now: Duration) {
        let (Some(drawn), Some(ready), Some((began, sent))) = (c.drawn, c.ready, c.frame) else {
            return;
        };
        let line = Line {
            window: c.window.0,
            from: c.old,
            to: c.new,
            outdated: c.outdated,
            steps: Steps {
                tell_ms: ms(c.asked, c.told),
                app_ms: ms(c.told, drawn),
                callback_ms: c.callback.map(|at| ms(c.told, at)),
                ack_ms: c.acked.map(|at| ms(c.told, at)),
                fence_ms: ms(drawn, ready),
                wait_ms: ms(ready, began),
                frame_ms: ms(began, sent),
                flip_ms: ms(sent, now),
                total_ms: ms(c.asked, now),
            },
        };
        self.count += 1;
        if (self.worst.as_ref()).is_none_or(|w| w.steps.total_ms < line.steps.total_ms) {
            self.worst = Some(line.clone());
        }
        self.done.truncate(KEPT - 1);
        self.done.push_front(line);
    }

    /// The windows with a change on its way.
    pub(crate) fn windows(&self) -> Vec<WindowId> {
        self.open.iter().map(|c| c.window).collect()
    }

    pub(crate) fn forget(&mut self, window: WindowId) {
        self.open.retain(|c| c.window != window);
    }

    /// For `poisectl debug dump`: the newest first.
    pub(crate) fn json(&self) -> Value {
        json!({ "count": self.count, "last": self.done, "worst": self.worst })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: WindowId = WindowId(7);
    const OUT: Option<OutputId> = Some(OutputId(1));

    const fn at(ms: u64) -> Duration {
        Duration::from_millis(1_000 + ms)
    }

    fn told(waits: bool) -> ResizeTimes {
        let mut t = ResizeTimes::default();
        t.input(Some(at(0)));
        let asked = t.asked(at(1));
        t.told(
            W,
            OUT,
            Serial::new(5).unwrap(),
            ((100, 100), (200, 100)),
            asked,
        );
        t.flushed(asked, at(2), |_| waits);
        t
    }

    #[test]
    fn the_steps_add_up_to_the_whole() {
        let mut t = told(true);
        t.callback(W, at(12));
        t.acked(W, Serial::new(5).unwrap(), at(13));
        t.came(W, at(20));
        t.ready(W, (200, 100), at(23));
        t.submitted(OUT, (at(30), at(31)), |_| false);
        t.shown(OUT, at(40));
        let s = t.done[0].steps;
        assert_eq!((s.callback_ms, s.ack_ms), (Some(10.0), Some(11.0)));
        let parts = [
            s.tell_ms, s.app_ms, s.fence_ms, s.wait_ms, s.frame_ms, s.flip_ms,
        ];
        assert_eq!(parts, [2.0, 18.0, 3.0, 7.0, 1.0, 9.0]);
        assert_eq!(s.total_ms, 40.0);
        assert!(t.is_idle());
    }

    #[test]
    fn a_picture_at_the_old_size_is_not_the_answer() {
        let mut t = told(false);
        t.came(W, at(5));
        t.ready(W, (100, 100), at(5));
        t.acked(W, Serial::new(5).unwrap(), at(6));
        t.came(W, at(7));
        t.ready(W, (100, 100), at(7));
        t.submitted(OUT, (at(8), at(9)), |_| false);
        t.shown(OUT, at(16));
        assert_eq!(t.count, 0);
        // It answers with whole characters.
        t.came(W, at(20));
        t.ready(W, (195, 98), at(20));
        t.submitted(OUT, (at(21), at(22)), |_| false);
        t.shown(OUT, at(33));
        assert_eq!((t.count, t.done[0].outdated), (1, 2));
        assert_eq!(t.done[0].steps.app_ms, 18.0);
    }

    #[test]
    fn a_frame_that_shows_the_old_picture_does_not_count() {
        let mut t = told(false);
        t.acked(W, Serial::new(5).unwrap(), at(3));
        t.came(W, at(4));
        t.ready(W, (200, 100), at(4));
        // Held for a neighbour, begun too early, and on another screen.
        t.submitted(OUT, (at(5), at(6)), |_| true);
        t.submitted(OUT, (at(3), at(6)), |_| false);
        t.submitted(Some(OutputId(2)), (at(5), at(6)), |_| false);
        t.shown(OUT, at(16));
        assert_eq!(t.count, 0);
        t.submitted(OUT, (at(17), at(18)), |_| false);
        t.shown(OUT, at(33));
        assert_eq!(t.done[0].steps.wait_ms, 13.0);
    }

    #[test]
    fn a_newer_size_replaces_the_change_and_few_are_kept() {
        let mut t = told(false);
        t.told(
            W,
            OUT,
            Serial::new(6).unwrap(),
            ((100, 100), (300, 100)),
            at(4),
        );
        assert_eq!(t.open.len(), 1);
        for n in 0..40 {
            t.told(
                W,
                OUT,
                Serial::new(7).unwrap(),
                ((100, 100), (300, 100)),
                at(n),
            );
            t.acked(W, Serial::new(7).unwrap(), at(n));
            t.ready(W, (300, 100), at(n));
            t.submitted(None, (at(n), at(n)), |_| false);
            t.shown(None, at(n + 40 - n / 2));
        }
        assert_eq!((t.count, t.done.len()), (40, KEPT));
        assert_eq!(t.worst.as_ref().map(|w| w.steps.total_ms), Some(40.0));
    }
}
