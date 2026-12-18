use std::collections::BTreeMap;

use poise_math::Rect;
use serde::{Deserialize, Serialize};

use crate::id::WindowId;

/// Tracks a single pending async `xdg_toplevel.configure` handshake for one window.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PendingConfigure {
    pub serial: u32,
    pub requested_rect: Rect,
    pub issued_at_ms: u64,
    pub deadline_ms: u64,
}

/// Snapshot-assisted async configure tracker.
///
/// Logical layout commits immediately; each resizing window retains a frozen snapshot
/// of its prior buffer until it commits `serial` or hits `deadline_ms`, never stalling
/// unrelated windows or input.
#[derive(Debug, Default, Clone)]
pub struct ConfigureTracker {
    pending: BTreeMap<WindowId, PendingConfigure>,
    next_serial: u32,
    default_timeout_ms: u64,
}

impl ConfigureTracker {
    #[must_use]
    pub const fn new(default_timeout_ms: u64) -> Self {
        Self {
            pending: BTreeMap::new(),
            next_serial: 1,
            default_timeout_ms,
        }
    }

    /// Record a newly issued configure and return its assigned serial.
    pub fn issue(&mut self, window: WindowId, requested_rect: Rect, now_ms: u64) -> u32 {
        let serial = self.next_serial;
        self.next_serial = self.next_serial.wrapping_add(1).max(1);
        self.pending.insert(
            window,
            PendingConfigure {
                serial,
                requested_rect,
                issued_at_ms: now_ms,
                deadline_ms: now_ms.saturating_add(self.default_timeout_ms),
            },
        );
        serial
    }

    /// Acknowledge a client commit for `serial`. Clears snapshot hold if serial >= pending.
    pub fn ack_commit(&mut self, window: WindowId, committed_serial: u32) -> bool {
        let should_clear = self
            .pending
            .get(&window)
            .is_some_and(|p| committed_serial >= p.serial);
        if should_clear {
            self.pending.remove(&window);
        }
        should_clear
    }

    /// Remove tracking for a closed window.
    pub fn remove(&mut self, window: WindowId) {
        self.pending.remove(&window);
    }

    /// Whether the scene should keep displaying the window's frozen previous buffer snapshot.
    #[must_use]
    pub fn should_hold_snapshot(&self, window: WindowId, now_ms: u64) -> bool {
        self.pending
            .get(&window)
            .is_some_and(|p| now_ms < p.deadline_ms)
    }

    /// Expire timed-out configures so unresponsive clients never freeze indefinitely.
    pub fn expire_timeouts(&mut self, now_ms: u64) -> Vec<WindowId> {
        let expired: Vec<WindowId> = self
            .pending
            .iter()
            .filter_map(|(&win, p)| (now_ms >= p.deadline_ms).then_some(win))
            .collect();
        for win in &expired {
            self.pending.remove(win);
        }
        expired
    }

    #[must_use]
    pub fn pending_for(&self, window: WindowId) -> Option<PendingConfigure> {
        self.pending.get(&window).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_hold_releases_on_ack_or_timeout() {
        let mut tracker = ConfigureTracker::new(150);
        let w1 = WindowId(1);
        let w2 = WindowId(2);
        let s1 = tracker.issue(w1, Rect::new(0.0, 0.0, 640.0, 720.0), 1_000);
        let _s2 = tracker.issue(w2, Rect::new(640.0, 0.0, 640.0, 720.0), 1_000);

        assert!(tracker.should_hold_snapshot(w1, 1_050));
        assert!(tracker.should_hold_snapshot(w2, 1_050));

        assert!(tracker.ack_commit(w1, s1));
        assert!(!tracker.should_hold_snapshot(w1, 1_060));
        assert!(tracker.should_hold_snapshot(w2, 1_060));

        // w2 times out at 1150ms without blocking w1.
        assert!(!tracker.should_hold_snapshot(w2, 1_150));
        assert_eq!(tracker.expire_timeouts(1_150), vec![w2]);
    }
}
