//! Power state of one KMS output: what was asked for, and whether its CRTC really drives a screen.
//!
//! The two differ while a page flip is in flight at `power off`, between `power on` and the first
//! frame, and when the kernel refuses a commit. Pure, so every path is unit-tested here.

use std::time::{Duration, Instant};

/// First wait after a refused power-on; it doubles for every further failure.
const RETRY_MIN: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Default)]
pub struct OutputPower {
    /// What the user asked for (`output X power on|off`).
    wanted: bool,
    /// The CRTC is enabled in the kernel, so the screen can show a frame.
    lit: bool,
    failures: u32,
    retry_at: Option<Instant>,
}

impl OutputPower {
    /// A new output that should be on. `lit` is the kernel's current state of its CRTC.
    #[must_use]
    pub const fn new(lit: bool) -> Self {
        Self {
            wanted: true,
            lit,
            failures: 0,
            retry_at: None,
        }
    }

    #[must_use]
    pub const fn wanted(&self) -> bool {
        self.wanted
    }

    #[must_use]
    pub const fn lit(&self) -> bool {
        self.lit
    }

    /// Ask for on or off. Asking again for on also ends the wait after a failure.
    pub fn set_wanted(&mut self, on: bool) {
        self.wanted = on;
        self.failures = 0;
        self.retry_at = None;
    }

    /// Whether the CRTC must be disabled now. A flip in flight has to complete first: its event
    /// would otherwise arrive later and be taken for the first flip after power on.
    #[must_use]
    pub const fn must_turn_off(&self, flip_pending: bool) -> bool {
        self.lit && !self.wanted && !flip_pending
    }

    /// Whether a frame may be drawn and committed now.
    #[must_use]
    pub fn may_render(&self, now: Instant) -> bool {
        self.wanted && (self.lit || self.retry_at.is_none_or(|at| now >= at))
    }

    /// The CRTC was disabled.
    pub const fn turned_off(&mut self) {
        self.lit = false;
    }

    /// A frame was committed, which also enables the CRTC.
    pub const fn committed(&mut self) {
        self.lit = true;
        self.failures = 0;
        self.retry_at = None;
    }

    /// The frame that should have lit the output failed. Returns the wait before the next try.
    pub fn power_on_failed(&mut self, now: Instant) -> Duration {
        let wait = RETRY_MIN
            .saturating_mul(1 << self.failures.min(5))
            .min(RETRY_MAX);
        self.failures += 1;
        self.retry_at = Some(now + wait);
        wait
    }

    /// Something changed (another mode): try a wanted output again at once.
    pub const fn try_now(&mut self) {
        self.failures = 0;
        self.retry_at = None;
    }

    /// Somebody else used the device (VT switch, suspend): take over the kernel's state, and try
    /// a wanted output again at once.
    pub const fn kernel_state_reset(&mut self, lit: bool) {
        self.lit = lit;
        self.failures = 0;
        self.retry_at = None;
    }

    /// When the event loop must wake up to try a failed power-on again.
    #[must_use]
    pub fn next_retry(&self, now: Instant) -> Option<Duration> {
        self.retry_at
            .filter(|_| self.wanted && !self.lit)
            .map(|at| at.saturating_duration_since(now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_waits_for_the_flip_in_flight() {
        let mut p = OutputPower::new(true);
        p.set_wanted(false);
        assert!(p.lit(), "the screen still shows its last frame");
        assert!(!p.must_turn_off(true));
        assert!(!p.may_render(Instant::now()));
        assert!(p.must_turn_off(false));
        p.turned_off();
        assert!(!p.lit());
        assert!(!p.must_turn_off(false));
    }

    #[test]
    fn on_before_the_flip_completed_never_turns_off() {
        let mut p = OutputPower::new(true);
        p.set_wanted(false);
        p.set_wanted(true);
        assert!(!p.must_turn_off(false));
        assert!(p.lit() && p.may_render(Instant::now()));
    }

    #[test]
    fn on_is_lit_only_after_a_commit() {
        let mut p = OutputPower::new(true);
        p.set_wanted(false);
        p.turned_off();
        p.set_wanted(true);
        assert!(!p.lit());
        assert!(p.may_render(Instant::now()));
        p.committed();
        assert!(p.lit());
    }

    #[test]
    fn failed_power_on_backs_off_and_a_new_request_retries_at_once() {
        let now = Instant::now();
        let mut p = OutputPower::new(false);
        let waits: Vec<u64> = (0..8).map(|_| p.power_on_failed(now).as_secs()).collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 30, 30, 30]);
        assert!(!p.may_render(now));
        assert_eq!(p.next_retry(now), Some(Duration::from_secs(30)));
        assert!(p.may_render(now + Duration::from_secs(30)));

        p.set_wanted(true);
        assert!(p.may_render(now));
        assert_eq!(p.next_retry(now), None);
        assert_eq!(p.power_on_failed(now), RETRY_MIN);

        p.set_wanted(false);
        assert_eq!(
            p.next_retry(now),
            None,
            "an output that is off needs no timer"
        );
    }

    #[test]
    fn vt_return_takes_over_the_kernel_state() {
        // Another compositor lit the CRTC while we were away: it must be turned off again.
        let mut p = OutputPower::new(true);
        p.set_wanted(false);
        p.turned_off();
        p.kernel_state_reset(true);
        assert!(p.must_turn_off(false));

        // The device reset disabled it: nothing to do, and it stays off.
        p.kernel_state_reset(false);
        assert!(!p.must_turn_off(false));
        assert!(!p.may_render(Instant::now()));

        // A wanted output that is dark after the reset is drawn at once.
        let now = Instant::now();
        let mut p = OutputPower::new(false);
        p.power_on_failed(now);
        p.kernel_state_reset(false);
        assert!(p.may_render(now));
    }
}
