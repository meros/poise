//! Waiting in tests without trusting the wall clock.
//!
//! A test waits for a condition, never for a time. The only deadline left is a guard against a
//! real hang, and it is generous: [`guard`] is 30 s, scaled by `POISE_TEST_TIMEOUT_SCALE`
//! (default 1; the nix check sets it). It counts only time the test process could run: a gap of
//! more than [`MAX_STEP`] between two polls (the process was stopped, frozen or starved) counts as
//! [`MAX_STEP`], so a `SIGSTOP` or a frozen cgroup cannot use the guard up.

use std::sync::OnceLock;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

/// The env var that stretches every test deadline (a float; values below 1 are ignored).
pub const SCALE_ENV: &str = "POISE_TEST_TIMEOUT_SCALE";

/// The hang guard before scaling.
const GUARD: Duration = Duration::from_secs(30);

/// The harness's IPC read and write timeout before scaling. Longer than [`GUARD`], so a slow
/// reply (an llvmpipe capture on a loaded machine) shows up as the wait that was slow.
const IPC_TIMEOUT: Duration = Duration::from_secs(60);

/// The most one gap between two polls counts against a guard.
pub const MAX_STEP: Duration = Duration::from_millis(250);

/// How long a poll loop sleeps between checks.
pub const POLL: Duration = Duration::from_millis(5);

/// `POISE_TEST_TIMEOUT_SCALE`, at least 1.
#[must_use]
pub fn scale() -> f64 {
    static SCALE: OnceLock<f64> = OnceLock::new();
    *SCALE.get_or_init(|| {
        std::env::var(SCALE_ENV)
            .ok()
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|s| s.is_finite() && *s >= 1.0)
            .unwrap_or(1.0)
    })
}

/// The hang guard for one wait: 30 s × [`scale`].
#[must_use]
pub fn guard() -> Duration {
    GUARD.mul_f64(scale())
}

/// The read and write timeout of the harness's IPC sockets: 60 s × [`scale`].
#[must_use]
pub fn ipc_timeout() -> Duration {
    IPC_TIMEOUT.mul_f64(scale())
}

/// A hang guard that counts only the time the process ran (see the module docs).
#[derive(Debug)]
pub struct Patience {
    budget: Duration,
    spent: Duration,
    last: Instant,
}

impl Default for Patience {
    fn default() -> Self {
        Self::new()
    }
}

impl Patience {
    /// A guard of [`guard`].
    #[must_use]
    pub fn new() -> Self {
        Self::with_budget(guard())
    }

    #[must_use]
    pub fn with_budget(budget: Duration) -> Self {
        Self {
            budget,
            spent: Duration::ZERO,
            last: Instant::now(),
        }
    }

    /// Count the time since the last call and say whether the budget is gone.
    pub fn exhausted(&mut self) -> bool {
        let now = Instant::now();
        self.spent += now.saturating_duration_since(self.last).min(MAX_STEP);
        self.last = now;
        self.spent >= self.budget
    }

    /// The budget, for messages.
    #[must_use]
    pub fn budget(&self) -> Duration {
        self.budget
    }
}

/// Poll `done` until it holds; panic naming `what` if the guard runs out first.
pub fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    wait_for_some(what, || done().then_some(()));
}

/// Poll `f` until it returns `Some`; panic naming `what` if the guard runs out first.
pub fn wait_for_some<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let mut patience = Patience::new();
    loop {
        if let Some(v) = f() {
            return v;
        }
        if patience.exhausted() {
            // One last look: the guard may have run out while the condition became true.
            if let Some(v) = f() {
                return v;
            }
            panic!(
                "timed out after {:?} of run time waiting for {what}",
                patience.budget()
            );
        }
        std::thread::sleep(POLL);
    }
}

/// Like [`wait_for_some`], but returns `None` instead of panicking.
pub fn poll_for<T>(mut f: impl FnMut() -> Option<T>) -> Option<T> {
    let mut patience = Patience::new();
    loop {
        if let Some(v) = f() {
            return Some(v);
        }
        if patience.exhausted() {
            return f();
        }
        std::thread::sleep(POLL);
    }
}

/// Receive from `rx`; panic naming `what` if the guard runs out or the sender is gone.
pub fn recv<T>(rx: &Receiver<T>, what: &str) -> T {
    try_recv(rx).unwrap_or_else(|| panic!("timed out waiting for {what}"))
}

/// Receive from `rx`, or `None` once the guard runs out or the sender is gone.
pub fn try_recv<T>(rx: &Receiver<T>) -> Option<T> {
    let mut patience = Patience::new();
    loop {
        match rx.recv_timeout(MAX_STEP) {
            Ok(v) => return Some(v),
            Err(RecvTimeoutError::Disconnected) => return None,
            Err(RecvTimeoutError::Timeout) if patience.exhausted() => return rx.try_recv().ok(),
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

/// The least number of roundtrips a `pump(duration)` makes: about one per 10 ms of `duration`
/// and never fewer than two. The compositor handles a client's requests and flushes what they
/// caused within one loop iteration, so each roundtrip is one iteration whatever the clock says.
#[must_use]
pub fn min_roundtrips(duration: Duration) -> u32 {
    u32::try_from(duration.as_millis() / 10)
        .unwrap_or(u32::MAX)
        .max(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_gap_counts_as_one_step() {
        let mut p = Patience::with_budget(Duration::from_millis(300));
        p.last -= Duration::from_secs(10);
        assert!(!p.exhausted(), "a 10 s freeze counts as {MAX_STEP:?}");
        p.last -= Duration::from_millis(100);
        assert!(p.exhausted());
    }

    #[test]
    fn min_roundtrips_has_a_floor() {
        assert_eq!(min_roundtrips(Duration::from_millis(5)), 2);
        assert_eq!(min_roundtrips(Duration::from_millis(80)), 8);
    }
}
