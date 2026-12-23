//! The settle rule (docs/ENGINE_AND_SHELL.md, "Step 7c"): sway's transactions.
//!
//! One layout change (a plan build: [`Transactions::begin`] to [`Transactions::finish`]) sends a
//! configure to every window it resizes or restates. Those configures form one transaction, and
//! the change applies on screen at once: when every member has acked a serial at least as new as
//! the one sent to it and then committed, or when [`SETTLE_TIMEOUT_MS`] has passed. Until then the
//! look keeps showing the members (and the tiled windows of their spaces) as it last drew them.
//!
//! Transactions with no window in common run side by side, each with its own timeout, so a slow
//! client holds only the change it is part of: another workspace, another output or a drag of
//! another window goes on. A build that touches a window of a transaction in flight waits as that
//! transaction's next one (builds that touch several are merged with them), where a newer serial
//! for a window replaces its older one. The next starts, with its own timeout, when the one in
//! flight applies. The windows of the one that applies go to the newest layout in that frame,
//! even those the next one holds again, so a drag moves at the client's pace and never stalls.
//!
//! A client that let a transaction time out is behind: it is not waited for again until it has
//! answered the latest configure sent to it. So a hung app costs one hold, not one per action, and
//! a drag beside it follows the pointer after the first step. Its configures still go out; it is
//! drawn as when nothing waited (its old frame clipped, never stretched), and it rejoins
//! transactions by itself once it has caught up.

use std::collections::{BTreeMap, BTreeSet};

use poise_types::WindowId;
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
    /// Builds that touched one of its members while it was in flight: they start when it applies.
    next: Option<Members>,
}

impl Transaction {
    fn touches(&self, w: &WindowId) -> bool {
        self.members.contains_key(w) || self.next.as_ref().is_some_and(|n| n.contains_key(w))
    }
}

/// Add `build` to `into`: a newer serial replaces an older one, and a window with nothing to
/// answer keeps what it waits for.
fn merge(into: &mut Members, build: Members) {
    for (w, serial) in build {
        match serial {
            Some(s) => {
                into.insert(w, Some(s));
            }
            None => {
                into.entry(w).or_insert(None);
            }
        }
    }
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
    /// In flight, with no window in common (`members` and `next` together).
    flight: Vec<Transaction>,
    answers: BTreeMap<WindowId, Answer>,
    /// Clients behind: they let a transaction time out, and the newest serial sent to them since
    /// is what they must answer to be waited for again.
    behind: BTreeMap<WindowId, Serial>,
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
            flight: Vec::new(),
            answers: BTreeMap::new(),
            behind: BTreeMap::new(),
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

    /// The build ends. If it sent a configure, its windows form a transaction: in flight beside
    /// the others if it touches none of their windows, else the next one of the transaction it
    /// touches (those it touches are merged into one first).
    pub fn finish(&mut self, now_ms: u64) {
        debug_assert!(self.depth > 0, "finish without begin");
        self.depth = self.depth.saturating_sub(1);
        if self.depth > 0 || self.build.is_empty() {
            return;
        }
        let mut build = std::mem::take(&mut self.build);
        self.wait_for_none_behind(&mut build);
        if build.values().all(Option::is_none) {
            return;
        }
        for (&w, serial) in &build {
            if serial.is_some() {
                self.answers.entry(w).or_default();
            }
            // Let go in the last frame, held again from this change on.
            self.released.remove(&w);
        }
        let touched: Vec<usize> = (0..self.flight.len())
            .filter(|&i| build.keys().any(|w| self.flight[i].touches(w)))
            .collect();
        match touched.split_first() {
            None => self.flight.push(Transaction {
                members: build,
                deadline_ms: now_ms.saturating_add(self.timeout_ms),
                next: None,
            }),
            Some((&first, rest)) => {
                for &i in rest.iter().rev() {
                    let t = self.flight.swap_remove(i);
                    let into = &mut self.flight[first];
                    into.deadline_ms = into.deadline_ms.min(t.deadline_ms);
                    into.members.extend(t.members);
                    if let Some(n) = t.next {
                        merge(into.next.get_or_insert_with(Members::new), n);
                    }
                }
                merge(
                    self.flight[first].next.get_or_insert_with(Members::new),
                    build,
                );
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
        let committed = a.committed;
        if self
            .behind
            .get(&window)
            .is_some_and(|&latest| committed.is_some_and(|c| c >= latest))
        {
            self.behind.remove(&window);
        }
        self.flight.iter().any(|t| {
            t.members
                .get(&window)
                .is_some_and(|&need| done(need, committed))
        })
    }

    /// `window` unmapped or went: nothing waits for it.
    pub fn forget(&mut self, window: WindowId) {
        self.build.remove(&window);
        self.answers.remove(&window);
        self.behind.remove(&window);
        for t in &mut self.flight {
            t.members.remove(&window);
            if let Some(next) = &mut t.next {
                next.remove(&window);
            }
        }
        self.released.remove(&window);
        self.refresh_held();
    }

    /// The loop's settle phase: apply each transaction in flight whose members are all done or
    /// whose deadline passed, then start its next. Returns the windows that applied (empty, and
    /// no allocation, when nothing did).
    pub fn tick(&mut self, now_ms: u64) -> Vec<WindowId> {
        let had_released = !self.released.is_empty();
        self.released.clear();
        let mut applied = Vec::new();
        let mut i = 0;
        while i < self.flight.len() {
            let t = &self.flight[i];
            let all_done = t
                .members
                .iter()
                .all(|(w, &need)| done(need, self.answers.get(w).and_then(|a| a.committed)));
            if !all_done && now_ms < t.deadline_ms {
                i += 1;
                continue;
            }
            if !all_done {
                // Timed out: who did not answer is behind from now on.
                for (&w, &need) in &t.members {
                    let committed = self.answers.get(&w).and_then(|a| a.committed);
                    if let Some(need) = need
                        && !done(Some(need), committed)
                    {
                        self.behind.insert(w, need);
                    }
                }
            }
            let next = self.flight[i].next.take();
            let next = next.map(|mut members| {
                self.wait_for_none_behind(&mut members);
                members
            });
            let t = &mut self.flight[i];
            applied.extend(t.members.keys().copied());
            match next {
                // The next is looked at again at once: its members may have answered already.
                Some(members) => {
                    t.members = members;
                    t.deadline_ms = now_ms.saturating_add(self.timeout_ms);
                }
                None => {
                    self.flight.swap_remove(i);
                }
            }
        }
        if !applied.is_empty() {
            applied.sort_unstable();
            applied.dedup();
            self.released.extend(applied.iter().copied());
            let flight = &self.flight;
            let build = &self.build;
            let behind = &self.behind;
            self.answers.retain(|w, _| {
                build.contains_key(w)
                    || behind.contains_key(w)
                    || flight.iter().any(|t| t.touches(w))
            });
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
        self.flight.iter().any(|t| t.touches(&window))
    }

    /// When the first transaction in flight applies at the latest.
    #[must_use]
    pub fn deadline(&self) -> Option<u64> {
        self.flight.iter().map(|t| t.deadline_ms).min()
    }

    /// Whether a transaction is in flight: the loop must wake until it applies.
    #[must_use]
    pub fn is_settling(&self) -> bool {
        !self.flight.is_empty()
    }

    /// Whether `window`'s client let a transaction time out and has not caught up since.
    #[must_use]
    pub fn is_behind(&self, window: WindowId) -> bool {
        self.behind.contains_key(&window)
    }

    /// A client behind waits for nothing in `members`: it stays a member (so the layout around it
    /// still applies at once), and its serial becomes the one it must answer to catch up.
    fn wait_for_none_behind(&mut self, members: &mut Members) {
        for (w, need) in members.iter_mut() {
            if let (Some(latest), Some(serial)) = (self.behind.get_mut(w), *need) {
                if serial > *latest {
                    *latest = serial;
                }
                *need = None;
            }
        }
    }

    fn refresh_held(&mut self) {
        let released = &self.released;
        let wanted: BTreeSet<WindowId> = self
            .flight
            .iter()
            .flat_map(|t| t.members.keys().chain(t.next.iter().flat_map(|n| n.keys())))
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
    fn an_unrelated_change_runs_beside_the_one_in_flight() {
        let mut t = Transactions::default();
        build(&mut t, &[(A, 10)], 1_000);
        build(&mut t, &[(B, 11)], 1_100);
        assert_eq!(t.deadline(), Some(1_200));
        // B answers at once: the slow A does not hold it.
        answer(&mut t, B, 11);
        assert_eq!(t.tick(1_110), vec![B]);
        assert!(t.held().contains(&A));
        assert_eq!(t.tick(1_200), vec![A]);
        assert!(!t.is_settling());
    }

    #[test]
    fn a_build_that_touches_two_in_flight_merges_them() {
        let mut t = Transactions::default();
        build(&mut t, &[(A, 10)], 1_000);
        build(&mut t, &[(B, 11)], 1_100);
        build(&mut t, &[(A, 12), (B, 13), (C, 14)], 1_150);
        answer(&mut t, B, 11);
        assert!(t.tick(1_160).is_empty(), "merged with A, which waits");
        // The merged one keeps the earlier deadline; then the next starts, held for C.
        assert_eq!(t.tick(1_200), vec![A, B]);
        assert!(t.held().contains(&C));
        answer(&mut t, A, 12);
        answer(&mut t, B, 13);
        answer(&mut t, C, 14);
        assert_eq!(t.tick(1_210), vec![A, B, C]);
        assert!(!t.is_settling());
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
    fn a_client_that_timed_out_is_not_waited_for_until_it_catches_up() {
        let mut t = Transactions::default();
        build(&mut t, &[(A, 10), (B, 11)], 1_000);
        answer(&mut t, B, 11);
        assert_eq!(t.tick(1_200), vec![A, B]);
        assert!(t.is_behind(A));
        // Behind: a change with it and B waits for B only.
        build(&mut t, &[(A, 12), (B, 13)], 1_300);
        answer(&mut t, B, 13);
        assert_eq!(t.tick(1_301), vec![A, B]);
        // A change with A alone waits for nothing.
        build(&mut t, &[(A, 14)], 1_400);
        assert!(!t.is_settling());
        // An answer to an older configure is not catching up.
        answer(&mut t, A, 12);
        assert!(t.is_behind(A));
        answer(&mut t, A, 14);
        assert!(!t.is_behind(A));
        build(&mut t, &[(A, 15)], 1_500);
        assert!(t.held().contains(&A), "waited for again");
    }

    #[test]
    fn serials_compare_across_wrap() {
        let mut t = Transactions::default();
        build(&mut t, &[(A, u32::MAX)], 1_000);
        answer(&mut t, A, 2);
        assert_eq!(t.tick(1_010), vec![A]);
    }
}
