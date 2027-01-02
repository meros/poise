//! The time, for all that decides by it. What only measures itself for the log may ask here too.
//!
//! On a card of a test ([`crate::drm::stage`]) the time stands still until the test moves it, so that
//! hours pass in no time and a busy computer changes nothing.

use std::time::{Duration, Instant};

#[cfg(any(test, feature = "fake"))]
thread_local! {
    /// For this thread: when its time was stopped, and how far the test has moved it since.
    static STOPPED: std::cell::Cell<Option<(Instant, Duration, Duration)>> = const { std::cell::Cell::new(None) };
}

#[must_use]
pub fn now() -> Instant {
    #[cfg(any(test, feature = "fake"))]
    if let Some((at, _, moved)) = STOPPED.get() {
        return at + moved;
    }
    Instant::now()
}

#[must_use]
pub fn since(then: Instant) -> Duration {
    now().saturating_duration_since(then)
}

/// `CLOCK_MONOTONIC` now: the clock that the presentation times of Wayland and of the kernel count in.
#[must_use]
pub fn monotonic_now() -> Duration {
    #[cfg(any(test, feature = "fake"))]
    if let Some((_, at, moved)) = STOPPED.get() {
        return at + moved;
    }
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid, writable timespec and CLOCK_MONOTONIC is always available on Linux.
    unsafe {
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut ts);
    }
    Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32)
}

/// From now on this thread's time stands still. `CLOCK_MONOTONIC` says `monotonic`.
#[cfg(any(test, feature = "fake"))]
pub fn stop_at(monotonic: Duration) {
    STOPPED.set(Some((Instant::now(), monotonic, Duration::ZERO)));
}

/// # Panics
///
/// The time of this thread runs by itself.
#[cfg(any(test, feature = "fake"))]
pub fn advance(by: Duration) {
    let (at, monotonic, moved) = STOPPED.get().expect("a clock that was stopped");
    STOPPED.set(Some((at, monotonic, moved + by)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stopped_clock_moves_only_when_it_is_told_to() {
        stop_at(Duration::from_secs(7));
        let then = now();
        std::thread::sleep(Duration::from_millis(2));
        assert_eq!(
            (since(then), monotonic_now()),
            (Duration::ZERO, Duration::from_secs(7))
        );
        advance(Duration::from_secs(3600));
        assert_eq!(since(then), Duration::from_secs(3600));
        assert_eq!(monotonic_now(), Duration::from_secs(3607));
        let other = std::thread::spawn(|| monotonic_now() == Duration::from_secs(3607));
        assert!(
            !other.join().expect("the thread"),
            "another thread's time runs on"
        );
    }
}
