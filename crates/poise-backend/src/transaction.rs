//! The settle rule (docs/ENGINE_AND_SHELL.md, "Step 7c"): sway's transactions.
//!
//! One layout change (a plan build: [`Transactions::begin`] to [`Transactions::finish`]) sends a
//! configure to every window it resizes or restates. Those configures form one transaction, and
//! the change applies on screen at once: when every member has acked a serial at least as new as
//! the one sent to it and then committed, or when [`SETTLE_TIMEOUT_MS`] has passed. Until then the
//! look keeps showing the members (and the tiled windows of their spaces) as it last drew them.
//!
//! One transaction is in flight at a time. A build that touches none of its windows joins it; a
//! build that touches one of them waits as the next transaction, where a newer serial for a window
//! replaces its older one. The next starts, with its own timeout, when the one in flight applies.
//! The windows of the one that applies go to the newest layout in that frame, even those the next
//! one holds again, so a drag moves at the client's pace and never stalls.

use std::collections::{BTreeMap, BTreeSet};

use poise_wm::WindowId;
use smithay::utils::Serial;

/// How long a layout change waits for slow clients: sway's transaction timeout.
pub const SETTLE_TIMEOUT_MS: u64 = 200;

/// What a member waits for: the serial sent to it in its transaction, or nothing (a window that
/// maps joins with nothing to answer).
type Members = BTreeMap<WindowId, Option<Serial>>;

#[derive(Debug, Clone)]
struct Transaction {
    members: Members,
    deadline_ms: u64,
}

/// What a client answered: the newest serial it acked, and the newest acked serial a commit
/// followed.
#[derive(Debug, Clone, Copy, Default)]
struct Answer {
    acked: Option<Serial>,
    committed: Option<Serial>,
}

/// The engine's configure tracker and transactions.
#[derive(Debug, Clone)]
pub struct Transactions {
    timeout_ms: u64,
    depth: u32,
    build: Members,
    current: Option<Transaction>,
    next: Option<Members>,
    answers: BTreeMap<WindowId, Answer>,
    /// Members of the transaction that applied in the last [`Self::tick`]: shown at the newest
    /// layout for one frame, even when the next transaction holds them again.
    released: BTreeSet<WindowId>,
    held: BTreeSet<WindowId>,
}

impl Default for Transactions {
    fn default() -> Self {
        Self::new(SETTLE_TIMEOUT_MS)
    }
}

impl Transactions {
    #[must_use]
    pub fn new(timeout_ms: u64) -> Self {
        Self {
            timeout_ms,
            depth: 0,
            build: Members::new(),
            current: None,
            next: None,
            answers: BTreeMap::new(),
            released: BTreeSet::new(),
            held: BTreeSet::new(),
        }
    }

    /// A plan build starts. Builds nest: only the outermost [`Self::finish`] forms a transaction.
    pub fn begin(&mut self) {
        self.depth += 1;
    }

    /// Whether a build is open, so that a configure sent now joins it.
    #[must_use]
    pub fn building(&self) -> bool {
        self.depth > 0
    }

    /// A configure with `serial` went to `window` in this build. A later one in the same build
    /// replaces it. Outside a build nothing waits for it.
    pub fn send(&mut self, window: WindowId, serial: Serial) {
        if self.depth > 0 {
            self.build.insert(window, Some(serial));
        }
    }

    /// `window` is part of this build with nothing to answer: a window that maps shows when the
    /// layout it maps into applies.
    pub fn join(&mut self, window: WindowId) {
        if self.depth > 0 {
            self.build.entry(window).or_insert(None);
        }
    }

    /// The build ends. If it sent a configure, its windows form a transaction: in flight if none
    /// is, joined to the one in flight if it touches none of its windows, else the next one.
    pub fn finish(&mut self, now_ms: u64) {
        debug_assert!(self.depth > 0, "finish without begin");
        self.depth = self.depth.saturating_sub(1);
        if self.depth > 0 || self.build.is_empty() {
            return;
        }
        let build = std::mem::take(&mut self.build);
        if build.values().all(Option::is_none) {
            return;
        }
        for (&w, serial) in &build {
            if serial.is_some() {
                self.answers.entry(w).or_default();
            }
        }
        match &mut self.current {
            None => {
                self.current = Some(Transaction {
                    members: build,
                    deadline_ms: now_ms.saturating_add(self.timeout_ms),
                });
            }
            Some(current) if !build.keys().any(|w| current.members.contains_key(w)) => {
                current.members.extend(build);
            }
            Some(_) => {
                let next = self.next.get_or_insert_with(Members::new);
                for (w, serial) in build {
                    match serial {
                        Some(s) => {
                            next.insert(w, Some(s));
                        }
                        None => {
                            next.entry(w).or_insert(None);
                        }
                    }
                }
            }
        }
        self.refresh_held();
    }

    /// `xdg_surface.ack_configure` of `window`'s toplevel.
    pub fn ack(&mut self, window: WindowId, serial: Serial) {
        if let Some(a) = self.answers.get_mut(&window)
            && a.acked.is_none_or(|old| serial > old)
        {
            a.acked = Some(serial);
        }
    }

    /// A commit of `window`'s surface: it answers the newest serial it acked. True when that
    /// makes a member of the transaction in flight done, so the loop should settle.
    pub fn commit(&mut self, window: WindowId) -> bool {
        let Some(a) = self.answers.get_mut(&window) else {
            return false;
        };
        if a.acked == a.committed {
            return false;
        }
        a.committed = a.acked;
        self.current.as_ref().is_some_and(|t| {
            t.members
                .get(&window)
                .is_some_and(|&need| done(need, a.committed))
        })
    }

    /// `window` unmapped or went: nothing waits for it.
    pub fn forget(&mut self, window: WindowId) {
        self.build.remove(&window);
        self.answers.remove(&window);
        if let Some(t) = &mut self.current {
            t.members.remove(&window);
        }
        if let Some(next) = &mut self.next {
            next.remove(&window);
        }
        self.released.remove(&window);
        self.refresh_held();
    }

    /// The loop's settle phase: apply the transaction in flight when every member is done or its
    /// deadline passed, then start the next. Returns the windows that applied (empty, and no
    /// allocation, when nothing did).
    pub fn tick(&mut self, now_ms: u64) -> Vec<WindowId> {
        let had_released = !self.released.is_empty();
        self.released.clear();
        let mut applied = Vec::new();
        while let Some(t) = &self.current {
            let all_done = t
                .members
                .iter()
                .all(|(w, &need)| done(need, self.answers.get(w).and_then(|a| a.committed)));
            if !all_done && now_ms < t.deadline_ms {
                break;
            }
            let t = self.current.take().expect("checked");
            applied.extend(t.members.keys().copied());
            self.current = self.next.take().map(|members| Transaction {
                members,
                deadline_ms: now_ms.saturating_add(self.timeout_ms),
            });
        }
        if !applied.is_empty() {
            self.released.extend(applied.iter().copied());
            let waiting = |w: &WindowId| {
                self.build.contains_key(w)
                    || self
                        .current
                        .as_ref()
                        .is_some_and(|t| t.members.contains_key(w))
                    || self.next.as_ref().is_some_and(|n| n.contains_key(w))
            };
            let stale: Vec<WindowId> = self
                .answers
                .keys()
                .copied()
                .filter(|w| !waiting(w))
                .collect();
            for w in stale {
                self.answers.remove(&w);
            }
        }
        if had_released || !applied.is_empty() {
            self.refresh_held();
        }
        applied
    }

    /// The windows whose shown layout waits for a transaction.
    #[must_use]
    pub fn held(&self) -> &BTreeSet<WindowId> {
        &self.held
    }

    /// Whether a transaction (in flight or next) waits for `window`.
    #[must_use]
    pub fn waits_for(&self, window: WindowId) -> bool {
        self.current
            .as_ref()
            .is_some_and(|t| t.members.contains_key(&window))
            || self.next.as_ref().is_some_and(|n| n.contains_key(&window))
    }

    /// When the transaction in flight applies at the latest.
    #[must_use]
    pub fn deadline(&self) -> Option<u64> {
        self.current.as_ref().map(|t| t.deadline_ms)
    }

    /// Whether a transaction is in flight: the loop must wake until it applies.
    #[must_use]
    pub fn is_settling(&self) -> bool {
        self.current.is_some()
    }

    fn refresh_held(&mut self) {
        let current = self.current.iter().flat_map(|t| t.members.keys());
        let next = self.next.iter().flat_map(|n| n.keys());
        let released = &self.released;
        let wanted: BTreeSet<WindowId> = current
            .chain(next)
            .filter(|w| !released.contains(w))
            .copied()
            .collect();
        if wanted != self.held {
            self.held = wanted;
        }
    }
}

fn done(need: Option<Serial>, committed: Option<Serial>) -> bool {
    match (need, committed) {
        (None, _) => true,
        (Some(need), Some(c)) => c >= need,
        (Some(_), None) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: WindowId = WindowId(1);
    const B: WindowId = WindowId(2);
    const C: WindowId = WindowId(3);

    fn s(n: u32) -> Serial {
        Serial::from(n)
    }

    fn build(t: &mut Transactions, sends: &[(WindowId, u32)], now: u64) {
        t.begin();
        for &(w, n) in sends {
            t.send(w, s(n));
        }
        t.finish(now);
    }

    fn answer(t: &mut Transactions, w: WindowId, n: u32) -> bool {
        t.ack(w, s(n));
        t.commit(w)
    }

    #[test]
    fn applies_when_the_last_member_answers() {
        let mut t = Transactions::default();
        build(&mut t, &[(A, 10), (B, 11)], 1_000);
        assert!(t.is_settling());
        assert_eq!(t.held().len(), 2);
        assert!(answer(&mut t, A, 10));
        assert!(t.tick(1_010).is_empty(), "B has not answered");
        assert!(answer(&mut t, B, 11));
        assert_eq!(t.tick(1_020), vec![A, B]);
        assert!(!t.is_settling());
        assert!(t.held().is_empty());
    }

    #[test]
    fn a_frozen_client_holds_until_the_timeout() {
        let mut t = Transactions::default();
        build(&mut t, &[(A, 10), (B, 11)], 1_000);
        answer(&mut t, A, 10);
        assert!(t.tick(1_199).is_empty());
        assert_eq!(t.tick(1_200), vec![A, B]);
    }

    #[test]
    fn a_commit_for_an_old_serial_is_not_an_answer() {
        let mut t = Transactions::default();
        build(&mut t, &[(A, 10)], 1_000);
        assert!(!answer(&mut t, A, 9), "acked before the configure was sent");
        t.commit(A);
        assert!(t.tick(1_050).is_empty());
        // A commit before the ack is no answer either.
        t.commit(A);
        t.ack(A, s(10));
        assert!(t.tick(1_060).is_empty());
        assert!(t.commit(A));
        assert_eq!(t.tick(1_070), vec![A]);
    }

    #[test]
    fn a_window_that_maps_waits_with_the_layout_it_maps_into() {
        let mut t = Transactions::default();
        t.begin();
        t.join(C);
        t.send(A, s(10));
        t.finish(1_000);
        assert!(t.held().contains(&C));
        answer(&mut t, A, 10);
        assert_eq!(t.tick(1_010), vec![A, C]);
        // Alone, it waits for nothing.
        t.begin();
        t.join(B);
        t.finish(1_020);
        assert!(!t.is_settling());
    }

    #[test]
    fn a_change_to_a_window_in_flight_waits_as_the_next_and_replaces_older_serials() {
        let mut t = Transactions::default();
        build(&mut t, &[(A, 10)], 1_000);
        build(&mut t, &[(A, 11), (B, 12)], 1_050);
        build(&mut t, &[(A, 13)], 1_060);
        assert_eq!(t.held().len(), 2);
        // The ack of the newest answers the one in flight too.
        answer(&mut t, A, 13);
        let applied = t.tick(1_070);
        assert_eq!(applied, vec![A]);
        // A applied this frame; the next waits for B only (A answered 13 already).
        assert!(!t.held().contains(&A));
        assert!(t.held().contains(&B));
        assert_eq!(t.deadline(), Some(1_270));
        answer(&mut t, B, 12);
        assert_eq!(t.tick(1_080), vec![A, B]);
        assert!(!t.is_settling());
    }

    #[test]
    fn an_unrelated_change_joins_the_one_in_flight() {
        let mut t = Transactions::default();
        build(&mut t, &[(A, 10)], 1_000);
        build(&mut t, &[(B, 11)], 1_100);
        assert_eq!(t.deadline(), Some(1_200));
        answer(&mut t, A, 10);
        assert!(t.tick(1_150).is_empty(), "B joined and has not answered");
        assert_eq!(t.tick(1_200), vec![A, B]);
    }

    #[test]
    fn a_window_that_goes_is_not_waited_for() {
        let mut t = Transactions::default();
        build(&mut t, &[(A, 10), (B, 11)], 1_000);
        answer(&mut t, A, 10);
        t.forget(B);
        assert_eq!(t.tick(1_010), vec![A]);
    }

    #[test]
    fn nested_builds_form_one_transaction() {
        let mut t = Transactions::default();
        t.begin();
        t.send(A, s(10));
        t.begin();
        t.send(B, s(11));
        t.finish(1_000);
        assert!(!t.is_settling());
        t.finish(1_000);
        answer(&mut t, B, 11);
        assert!(t.tick(1_010).is_empty());
        answer(&mut t, A, 10);
        assert_eq!(t.tick(1_020), vec![A, B]);
    }

    #[test]
    fn serials_compare_across_wrap() {
        let mut t = Transactions::default();
        build(&mut t, &[(A, u32::MAX)], 1_000);
        answer(&mut t, A, 2);
        assert_eq!(t.tick(1_010), vec![A]);
    }
}
