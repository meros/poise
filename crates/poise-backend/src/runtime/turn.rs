//! Says when a turn of the loop took so long that nothing answered, and what held it: under
//! `poise-host` such a Poise looks like one that hangs, and only it knows what it was doing.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use calloop::{EventIterator, EventSource, LoopHandle, Poll, PostAction, Readiness};
use calloop::{Token, TokenFactory};
use tracing::warn;

use crate::memory_pressure;
use crate::stall::ThreadUse;

/// Shorter turns are not told.
const LONG_TURN: Duration = Duration::from_secs(1);

/// The parts of a turn that are told, the longest first.
const TOLD: usize = 3;

type Woke = Rc<Cell<Option<(Instant, ThreadUse)>>>;

/// The time of a turn, from when the loop woke until it sleeps again.
pub(super) struct Turn {
    woke: Woke,
    /// The end of the last part.
    at: Instant,
    parts: Vec<(&'static str, Duration)>,
}

/// A turn that was too long.
#[derive(Debug)]
pub(super) struct LongTurn {
    took: Duration,
    parts: Vec<(&'static str, Duration)>,
    used: ThreadUse,
}

impl Turn {
    /// The loop itself says when it woke, because its sleep and its events are one call.
    pub(super) fn new<D>(handle: &LoopHandle<'_, D>) -> Self {
        let woke = Woke::default();
        if let Err(err) = handle.insert_source(WakeTime(Rc::clone(&woke)), |(), (), _| {}) {
            warn!("long turns of the loop will not be told: {err}");
        }
        Self {
            woke,
            at: Instant::now(),
            parts: Vec::new(),
        }
    }

    /// The loop came back from its events.
    pub(super) fn events_done(&mut self) {
        if let Some((at, _)) = self.woke.get() {
            self.at = at;
            self.done("events of devices, timers and poise-host");
        }
    }

    /// `part` ends here.
    pub(super) fn done(&mut self, part: &'static str) {
        let now = Instant::now();
        self.parts.push((part, now - self.at));
        self.at = now;
    }

    /// Before the loop sleeps.
    pub(super) fn ends(&mut self) {
        if let Some(long) = self.end(LONG_TURN) {
            long.tell();
        }
    }

    fn end(&mut self, limit: Duration) -> Option<LongTurn> {
        self.done("getting ready to sleep");
        let (woke, used) = self.woke.take()?;
        let took = self.at - woke;
        if took < limit {
            self.parts.clear();
            return None;
        }
        let mut parts = std::mem::take(&mut self.parts);
        parts.sort_by_key(|&(_, t)| std::cmp::Reverse(t));
        parts.truncate(TOLD);
        Some(LongTurn {
            took,
            parts,
            used: used.since(),
        })
    }
}

impl LongTurn {
    fn tell(&self) {
        let parts: Vec<String> = (self.parts.iter())
            .filter(|(_, t)| t.as_millis() > 0)
            .map(|(part, t)| format!("{} ms {part}", t.as_millis()))
            .collect();
        warn!(
            cpu_ms = self.used.cpu.as_millis() as u64,
            major_faults = self.used.major_faults,
            memory_pressure = memory_pressure::memory_pressure(),
            "Poise stood still for {} ms: {}",
            self.took.as_millis(),
            parts.join(", ")
        );
    }
}

/// Has no events of its own; the loop tells it when others come.
struct WakeTime(Woke);

impl EventSource for WakeTime {
    type Event = ();
    type Metadata = ();
    type Ret = ();
    type Error = std::convert::Infallible;

    const NEEDS_EXTRA_LIFECYCLE_EVENTS: bool = true;

    fn process_events<F>(&mut self, _: Readiness, _: Token, _: F) -> Result<PostAction, Self::Error>
    where
        F: FnMut((), &mut ()),
    {
        Ok(PostAction::Continue)
    }

    fn register(&mut self, _: &mut Poll, _: &mut TokenFactory) -> calloop::Result<()> {
        Ok(())
    }

    fn reregister(&mut self, _: &mut Poll, _: &mut TokenFactory) -> calloop::Result<()> {
        Ok(())
    }

    fn unregister(&mut self, _: &mut Poll) -> calloop::Result<()> {
        Ok(())
    }

    fn before_handle_events(&mut self, _: EventIterator<'_>) {
        self.0.set(Some((Instant::now(), ThreadUse::now())));
    }
}

#[cfg(test)]
mod tests {
    use calloop::EventLoop;
    use calloop::timer::{TimeoutAction, Timer};

    use super::*;

    const LONG: Duration = Duration::from_millis(60);

    #[test]
    fn what_held_a_long_turn_is_told_and_sleep_is_not_part_of_it() {
        let mut events: EventLoop<'_, ()> = EventLoop::try_new().unwrap();
        let mut turn = Turn::new(&events.handle());
        assert!(turn.end(LONG).is_none(), "it has not run");
        // It sleeps for long, and that is fine.
        events.dispatch(Some(LONG * 2), &mut ()).unwrap();
        turn.events_done();
        assert!(turn.end(LONG).is_none());
        // An event takes long.
        let slow = |_, _: &mut (), _: &mut ()| {
            std::thread::sleep(LONG);
            TimeoutAction::Drop
        };
        let timer = Timer::from_duration(LONG);
        events.handle().insert_source(timer, slow).unwrap();
        events.dispatch(None, &mut ()).unwrap();
        turn.events_done();
        turn.done("the frame");
        let long = turn.end(LONG).expect("a long turn");
        assert!(long.took >= LONG);
        assert!(long.parts[0].0.starts_with("events"), "{long:?}");
        assert!(long.parts[0].1 >= LONG, "{long:?}");
        // The next one starts from nothing.
        events.dispatch(Some(Duration::ZERO), &mut ()).unwrap();
        turn.events_done();
        std::thread::sleep(LONG);
        turn.done("the frame");
        let long = turn.end(LONG).expect("a long turn");
        assert_eq!(long.parts[0].0, "the frame");
        assert_eq!(long.parts.len(), 3);
    }
}
