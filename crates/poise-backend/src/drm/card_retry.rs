//! Try again to open a graphics card that could not be opened when it was announced.
//!
//! The kernel tells of a new card just before the card can be opened (`drm_minor_register` sends
//! the uevent first, then makes the number known): whoever is quick, or meets a busy machine, gets
//! `ENODEV`. The card is not announced again, so without this it stayed unused until the next
//! plug-in. Input devices have no such gap: the kernel makes them ready first.

use std::time::Duration;

use calloop::timer::{TimeoutAction, Timer};
use calloop::{LoopHandle, RegistrationToken};

/// The waits before each new try, some six seconds in all.
const WAITS: [Duration; 6] = [
    Duration::from_millis(100),
    Duration::from_millis(200),
    Duration::from_millis(400),
    Duration::from_millis(800),
    Duration::from_millis(1600),
    Duration::from_millis(3200),
];

/// What came of a try.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tried {
    Done,
    /// It may work later.
    Again,
}

/// Call `attempt` after each of the waits until it is [`Tried::Done`], from the event loop, which
/// goes on in between. `attempt` gets whether it is the last one. `None` without a timer.
pub(crate) fn retry<D>(
    handle: &LoopHandle<'static, D>,
    attempt: impl FnMut(&mut D, bool) -> Tried + 'static,
) -> Option<RegistrationToken> {
    retry_after(handle, &WAITS, attempt)
}

fn retry_after<D>(
    handle: &LoopHandle<'static, D>,
    waits: &'static [Duration],
    mut attempt: impl FnMut(&mut D, bool) -> Tried + 'static,
) -> Option<RegistrationToken> {
    let (first, mut later) = waits.split_first()?;
    let added = handle.insert_source(Timer::from_duration(*first), move |_, (), data| {
        let next = later.split_first();
        if attempt(data, next.is_none()) == Tried::Done {
            return TimeoutAction::Drop;
        }
        next.map_or(TimeoutAction::Drop, |(wait, rest)| {
            later = rest;
            TimeoutAction::ToDuration(*wait)
        })
    });
    added
        .map_err(|err| tracing::warn!("no timer to open a card again: {err}"))
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use calloop::EventLoop;

    const SHORT: [Duration; 3] = [Duration::from_millis(1); 3];

    /// The tries of a card that opens at try `opens_at`, each with whether it was the last.
    fn tries(opens_at: usize, cancel_after: Option<usize>) -> Vec<bool> {
        let mut event_loop: EventLoop<'static, Vec<bool>> = EventLoop::try_new().expect("a loop");
        let handle = event_loop.handle();
        let token = retry_after(&handle, &SHORT, move |seen: &mut Vec<bool>, last| {
            seen.push(last);
            if seen.len() == opens_at {
                Tried::Done
            } else {
                Tried::Again
            }
        })
        .expect("a timer");
        let mut seen = Vec::new();
        for _ in 0..20 {
            if cancel_after == Some(seen.len()) {
                handle.remove(token);
            }
            event_loop
                .dispatch(Some(Duration::from_millis(5)), &mut seen)
                .expect("dispatch");
        }
        seen
    }

    #[test]
    fn it_stops_when_the_card_opens() {
        assert_eq!(tries(2, None), [false, false]);
    }

    #[test]
    fn it_gives_up_after_the_last_wait() {
        assert_eq!(tries(usize::MAX, None), [false, false, true]);
    }

    #[test]
    fn a_card_that_is_unplugged_is_not_tried_again() {
        assert_eq!(tries(usize::MAX, Some(1)), [false]);
    }
}
