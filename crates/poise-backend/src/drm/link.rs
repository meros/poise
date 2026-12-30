//! What to do when the kernel says that a connector's link went bad.
//!
//! A cable, adapter or dock that cannot carry the mode any more leaves the screen without a picture.
//! The kernel then sets the connector's `link-status` to `BAD` and sends a hotplug event, and waits
//! for a new mode set with `link-status` `GOOD`. This is pure, so every path is tested here.

use std::time::{Duration, Instant};

/// A link that fails again this soon after its mode was set does not carry that mode.
const AGAIN: Duration = Duration::from_secs(30);

/// The value of the connector property `link-status`.
pub const GOOD: u64 = 0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkFix {
    /// Set the same mode again: the driver trains the link anew.
    SetAgain,
    /// That did not help: a lower mode, if one is left.
    LowerMode,
}

/// The bad links of one screen.
#[derive(Debug, Default)]
pub struct Link {
    /// When a mode was last set because of the link.
    fixed_at: Option<Instant>,
    /// The next frame lights the screen anew.
    set_mode: bool,
}

impl Link {
    /// The kernel says that the link is bad. `None` while the answer to that is still to come.
    pub fn went_bad(&self, now: Instant) -> Option<LinkFix> {
        if self.set_mode {
            return None;
        }
        Some(match self.fixed_at {
            Some(at) if now.saturating_duration_since(at) < AGAIN => LinkFix::LowerMode,
            _ => LinkFix::SetAgain,
        })
    }

    pub const fn set_mode(&mut self) {
        self.set_mode = true;
    }

    /// Whether the frame about to be drawn has to light the screen anew.
    #[must_use]
    pub const fn mode_due(&self) -> bool {
        self.set_mode
    }

    pub const fn mode_set(&mut self, now: Instant) {
        self.set_mode = false;
        self.fixed_at = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_mode_once_and_then_lower_ones() {
        let t0 = Instant::now();
        let mut link = Link::default();
        assert_eq!(link.went_bad(t0), Some(LinkFix::SetAgain));
        link.set_mode();
        assert!(link.mode_due());
        assert_eq!(link.went_bad(t0), None, "one mode set for many events");
        link.mode_set(t0);
        assert!(!link.mode_due());
        let soon = t0 + Duration::from_secs(2);
        assert_eq!(link.went_bad(soon), Some(LinkFix::LowerMode));
        link.set_mode();
        link.mode_set(soon);
        assert_eq!(
            link.went_bad(soon + Duration::from_secs(2)),
            Some(LinkFix::LowerMode)
        );
    }

    #[test]
    fn a_link_that_held_for_a_while_gets_its_mode_again() {
        let t0 = Instant::now();
        let mut link = Link::default();
        link.set_mode();
        link.mode_set(t0);
        assert_eq!(link.went_bad(t0 + AGAIN), Some(LinkFix::SetAgain));
    }
}
