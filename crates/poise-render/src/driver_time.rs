//! How long the graphics driver held the drawing thread, call by call.
//!
//! Most driver calls return in microseconds. Some can wait for the kernel: for a lock that another
//! program holds, for memory, for the GPU. [`driver_call`] notes the time of those on the thread
//! that makes them, so the log of a slow frame can name the call. It costs two clock readings.

use std::cell::Cell;
use std::time::{Duration, Instant};

/// The driver calls of a thread since [`take_driver_time`] was last called there.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DriverTime {
    pub calls: u32,
    pub total: Duration,
    /// The one that took longest.
    pub slowest: Option<(&'static str, Duration)>,
}

impl DriverTime {
    const NONE: Self = Self {
        calls: 0,
        total: Duration::ZERO,
        slowest: None,
    };

    fn add(&mut self, name: &'static str, took: Duration) {
        self.calls += 1;
        self.total += took;
        if self.slowest.is_none_or(|(_, longest)| took > longest) {
            self.slowest = Some((name, took));
        }
    }
}

thread_local! {
    static TIME: Cell<DriverTime> = const { Cell::new(DriverTime::NONE) };
}

/// Makes `call` and notes how long it took. Not for one inside another: both would count.
pub fn driver_call<T>(name: &'static str, call: impl FnOnce() -> T) -> T {
    let started = Instant::now();
    let out = call();
    let took = started.elapsed();
    TIME.with(|time| {
        let mut all = time.get();
        all.add(name, took);
        time.set(all);
    });
    out
}

/// The calls of this thread since the last time, and starts over.
#[must_use]
pub fn take_driver_time() -> DriverTime {
    TIME.with(|time| time.replace(DriverTime::NONE))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_slowest_call_is_named_and_reading_starts_over() {
        let _ = take_driver_time();
        driver_call("quick", || ());
        let out = driver_call("slow", || {
            std::thread::sleep(Duration::from_millis(20));
            7
        });
        driver_call("quick again", || ());
        assert_eq!(out, 7);
        let time = take_driver_time();
        assert_eq!(time.calls, 3);
        let (name, took) = time.slowest.unwrap();
        assert_eq!(name, "slow");
        assert!(took >= Duration::from_millis(20) && time.total >= took);
        assert_eq!(take_driver_time(), DriverTime::NONE);
    }

    #[test]
    fn another_threads_calls_are_not_ours() {
        let _ = take_driver_time();
        std::thread::spawn(|| driver_call("elsewhere", || ()))
            .join()
            .unwrap();
        assert_eq!(take_driver_time().calls, 0);
    }
}
