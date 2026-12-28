//! The settle rule (docs/internals/ENGINE_AND_SHELL.md, "The settle rule"): sway's transactions.
//!
//! One layout change (a plan build: [`Transactions::begin`] to [`Transactions::finish`]) sends a
//! configure to every window it resizes or restates. Those configures form one transaction, and
//! the change applies on screen at once: when every member has acked a serial at least as new as
//! the one sent to it and then committed, or at its deadline. Until then the look keeps showing
//! the members (and the tiled windows of their spaces) as it last drew them.
//!
//! The deadline depends on the change. A discrete one (a key binding, a command, a window that
//! maps or goes) waits at most [`HOLD_MS`] (`layout.settle_hold_ms`), so a press never takes
//! longer than that to show. A continuous one is due at once: the scene pass that follows it
//! applies it, so it shows with the next frame its window's output draws (on two outputs, the
//! first to draw), and a drag never adds latency. Continuous are a pointer drag
//! ([`Transactions::set_dragging`]), a step of a resize key ([`Transactions::see_resize`]), and a change to a window that still owes an answer or is in a
//! transaction in flight (a held key, or presses faster than the client). A member that has not
//! answered by then is drawn as when nothing waited: its old frame clipped, never stretched, and
//! crossfaded 1:1 when its new frame comes.
//!
//! Transactions with no window in common run side by side, each with its own deadline, so a slow
//! client holds only the change it is part of: another workspace, another output or a drag of
//! another window goes on. A build that touches a window of a transaction in flight joins it as
//! its next (builds that touch several are merged with them), where a newer serial for a window
//! replaces its older one. Such a build is continuous, so both are due at once, and the windows
//! go to the newest layout in that frame.
//!
//! A client that has answered nothing for [`BEHIND_MS`] while it owes an answer is behind: it is
//! not waited for again until it has answered the latest configure sent to it. So a hung app
//! costs one hold, not one per action. Its configures still go out; it is drawn as when nothing
//! waited (its old frame clipped, never stretched), and it rejoins transactions by itself once it
//! has caught up.

use std::collections::{BTreeMap, BTreeSet};

use poise_types::WindowId;
use smithay::utils::Serial;

/// How long a client may owe an answer, with no answer at all, before it is behind: sway's
/// transaction timeout. (The wait for a new window's first buffer in the look is as long.)
pub const SETTLE_TIMEOUT_MS: u64 = 200;
/// The same, by what it means here.
pub const BEHIND_MS: u64 = SETTLE_TIMEOUT_MS;
/// How long a discrete layout change waits at most for slow clients (`layout.settle_hold_ms`).
pub const HOLD_MS: u64 = 50;

/// What a member waits for: the serial sent to it in its transaction, or nothing (a window that
/// maps joins with nothing to answer).
type Members = BTreeMap<WindowId, Option<Serial>>;

#[derive(Debug, Clone)]
struct Transaction {
    members: Members,
    deadline_ms: u64,
    /// Builds that touched one of its members while it was in flight: they start when it applies.
    next: Option<Members>,
    /// When the next applies at the latest: when it was asked for, since it is continuous.
    next_deadline_ms: u64,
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

/// A client that owes an answer: the newest serial sent to it in a transaction, and since when it
/// has answered nothing.
#[derive(Debug, Clone, Copy)]
struct Owed {
    latest: Serial,
    since_ms: u64,
    /// It answered an older serial since `since_ms` was last moved.
    answered: bool,
    behind: bool,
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
    hold_ms: u64,
    dragging: bool,
    /// The serial of the last resize step seen, and whether the open build has a new one.
    resize_serial: Option<u64>,
    resize_step: bool,
    depth: u32,
    build: Members,
    /// In flight, with no window in common (`members` and `next` together).
    flight: Vec<Transaction>,
    answers: BTreeMap<WindowId, Answer>,
    /// Clients that owe an answer, and whether they are behind.
    owed: BTreeMap<WindowId, Owed>,
    /// Those of them that were asked for another size.
    resized: BTreeSet<WindowId>,
    /// Members of the transaction that applied in the last [`Self::tick`]: shown at the newest
    /// layout for one frame, even when the next transaction holds them again.
    released: BTreeSet<WindowId>,
    held: BTreeSet<WindowId>,
}

impl Default for Transactions {
    fn default() -> Self {
        Self::new(HOLD_MS)
    }
}

impl Transactions {
    /// A tracker whose discrete changes wait at most `hold_ms`.
    #[must_use]
    pub fn new(hold_ms: u64) -> Self {
        Self {
            hold_ms,
            dragging: false,
            resize_serial: None,
            resize_step: false,
            depth: 0,
            build: Members::new(),
            flight: Vec::new(),
            answers: BTreeMap::new(),
            owed: BTreeMap::new(),
            resized: BTreeSet::new(),
            released: BTreeSet::new(),
            held: BTreeSet::new(),
        }
    }

    /// How long a discrete change waits at most (`layout.settle_hold_ms`), from the next one on.
    pub fn set_hold_ms(&mut self, hold_ms: u64) {
        self.hold_ms = hold_ms;
    }

    /// Whether a pointer drags a window: the builds it makes are continuous.
    pub fn set_dragging(&mut self, dragging: bool) {
        self.dragging = dragging;
    }

    /// The shell's count of resize steps (`Plan::resize_serial`). A new one makes the open build
    /// continuous, and only that build.
    pub fn see_resize(&mut self, serial: u64) {
        let last = self.resize_serial.replace(serial);
        self.resize_step |= last.is_some_and(|last| last != serial);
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

    /// [`Self::send`] of a configure that asks for another size.
    pub fn send_size(&mut self, window: WindowId, serial: Serial) {
        self.send(window, serial);
        if self.depth > 0 {
            self.resized.insert(window);
        }
    }

    /// Whether `window` was asked for another size and has not drawn it yet: a picture
    /// that is too small for its place is an old one, not the size its client wants.
    #[must_use]
    pub fn lags(&self, window: WindowId) -> bool {
        self.resized.contains(&window)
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
        if self.depth > 0 {
            return;
        }
        let resize_step = std::mem::take(&mut self.resize_step);
        if self.build.is_empty() {
            return;
        }
        let mut build = std::mem::take(&mut self.build);
        self.mark_behind(now_ms);
        // Continuous: a drag, a resize step, or a change to a window that has not answered the last one yet.
        let continuous = self.dragging
            || resize_step
            || build.iter().any(|(w, need)| {
                need.is_some()
                    && (self.owed.contains_key(w) || self.flight.iter().any(|t| t.touches(w)))
            });
        for (&w, serial) in &build {
            if let Some(serial) = *serial {
                self.answers.entry(w).or_default();
                self.owed
                    .entry(w)
                    .and_modify(|o| {
                        if serial > o.latest {
                            o.latest = serial;
                        }
                    })
                    .or_insert(Owed {
                        latest: serial,
                        since_ms: now_ms,
                        answered: false,
                        behind: false,
                    });
            }
        }
        self.wait_for_none_behind(&mut build);
        if build.values().all(Option::is_none) {
            return;
        }
        for w in build.keys() {
            // Let go in the last frame, held again from this change on.
            self.released.remove(w);
        }
        let touched: Vec<usize> = (0..self.flight.len())
            .filter(|&i| build.keys().any(|w| self.flight[i].touches(w)))
            .collect();
        match touched.split_first() {
            None => self.flight.push(Transaction {
                members: build,
                deadline_ms: if continuous {
                    now_ms
                } else {
                    now_ms.saturating_add(self.hold_ms)
                },
                next: None,
                next_deadline_ms: u64::MAX,
            }),
            Some((&first, rest)) => {
                for &i in rest.iter().rev() {
                    let t = self.flight.swap_remove(i);
                    let into = &mut self.flight[first];
                    into.deadline_ms = into.deadline_ms.min(t.deadline_ms);
                    into.next_deadline_ms = into.next_deadline_ms.min(t.next_deadline_ms);
                    into.members.extend(t.members);
                    if let Some(n) = t.next {
                        merge(into.next.get_or_insert_with(Members::new), n);
                    }
                }
                let into = &mut self.flight[first];
                // Continuous: what is in flight shows with the next frame, at the newest layout.
                into.deadline_ms = into.deadline_ms.min(now_ms);
                into.next_deadline_ms = into.next_deadline_ms.min(now_ms);
                merge(into.next.get_or_insert_with(Members::new), build);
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
        if let (Some(o), Some(c)) = (self.owed.get_mut(&window), committed) {
            if c >= o.latest {
                self.owed.remove(&window);
                self.resized.remove(&window);
            } else {
                // An answer, if not to the latest: not hung, but still behind if it was.
                o.answered = true;
            }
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
        self.owed.remove(&window);
        self.resized.remove(&window);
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
        self.mark_behind(now_ms);
        let mut applied = Vec::new();
        let mut i = 0;
        while i < self.flight.len() {
            let t = &self.flight[i];
            let all_done = t.members.iter().all(|(w, &need)| {
                done(need, self.answers.get(w).and_then(|a| a.committed))
                    || self.owed.get(w).is_some_and(|o| o.behind)
            });
            if !all_done && now_ms < t.deadline_ms {
                i += 1;
                continue;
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
                    // The next is continuous (it touched what was in flight): due already.
                    t.deadline_ms = t.next_deadline_ms;
                    t.next_deadline_ms = u64::MAX;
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
            let owed = &self.owed;
            self.answers.retain(|w, _| {
                build.contains_key(w) || owed.contains_key(w) || flight.iter().any(|t| t.touches(w))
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

    /// Whether `window`'s client went [`BEHIND_MS`] without an answer while it owed one, and has
    /// not caught up since.
    #[must_use]
    pub fn is_behind(&self, window: WindowId) -> bool {
        self.owed.get(&window).is_some_and(|o| o.behind)
    }

    /// Who has owed an answer for [`BEHIND_MS`] with none at all is behind from now on.
    fn mark_behind(&mut self, now_ms: u64) {
        for o in self.owed.values_mut() {
            if o.answered {
                o.answered = false;
                o.since_ms = now_ms;
            }
            if !o.behind && now_ms.saturating_sub(o.since_ms) >= BEHIND_MS {
                o.behind = true;
            }
        }
    }

    /// A client behind waits for nothing in `members`: it stays a member (so the layout around it
    /// still applies at once) and catches up by answering the latest serial sent to it.
    fn wait_for_none_behind(&self, members: &mut Members) {
        for (w, need) in members.iter_mut() {
            if self.owed.get(w).is_some_and(|o| o.behind) {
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
    fn a_resize_step_is_due_at_once_and_the_next_change_waits_again() {
        let mut t = Transactions::default();
        t.see_resize(1);
        t.begin();
        t.send(A, s(10));
        t.see_resize(2);
        t.finish(1_000);
        assert_eq!(t.tick(1_000), vec![A]);
        assert!(!answer(&mut t, A, 10));
        t.begin();
        t.send(A, s(11));
        t.see_resize(2);
        t.finish(1_100);
        assert!(t.tick(1_100).is_empty(), "another change waits for A");
        assert_eq!(t.tick(1_100 + HOLD_MS), vec![A]);
    }

    #[test]
    fn a_frozen_client_holds_a_discrete_change_for_the_hold_only() {
        let mut t = Transactions::default();
        build(&mut t, &[(A, 10), (B, 11)], 1_000);
        answer(&mut t, A, 10);
        assert!(t.tick(1_049).is_empty());
        assert_eq!(t.tick(1_050), vec![A, B]);
        assert!(!t.is_behind(B), "50 ms without an answer is not behind");
    }

    #[test]
    fn a_commit_for_an_old_serial_is_not_an_answer() {
        let mut t = Transactions::default();
        build(&mut t, &[(A, 10)], 1_000);
        assert!(!answer(&mut t, A, 9), "acked before the configure was sent");
        t.commit(A);
        assert!(t.tick(1_020).is_empty());
        // A commit before the ack is no answer either.
        t.commit(A);
        t.ack(A, s(10));
        assert!(t.tick(1_030).is_empty());
        assert!(t.commit(A));
        assert_eq!(t.tick(1_040), vec![A]);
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
    fn a_change_to_a_window_in_flight_is_continuous_and_shows_the_newest_layout_at_once() {
        let mut t = Transactions::default();
        build(&mut t, &[(A, 10)], 1_000);
        assert_eq!(t.deadline(), Some(1_050));
        build(&mut t, &[(A, 11), (B, 12)], 1_010);
        build(&mut t, &[(A, 13)], 1_012);
        assert_eq!(t.deadline(), Some(1_010), "due at once");
        assert_eq!(t.held().len(), 2);
        // The next pass applies the one in flight and its next: the newest layout.
        assert_eq!(t.tick(1_012), vec![A, B]);
        assert!(t.held().is_empty());
        assert!(!t.is_settling());
        // B still owes 12, so a change to it is continuous too.
        build(&mut t, &[(B, 14)], 1_020);
        assert_eq!(t.deadline(), Some(1_020));
    }

    #[test]
    fn a_window_lags_until_it_answers_the_newest_size() {
        let mut t = Transactions::default();
        t.begin();
        t.send(A, Serial::from(1));
        t.finish(0);
        assert!(!t.lags(A), "only its states changed");
        t.begin();
        t.send_size(A, Serial::from(2));
        t.finish(10);
        t.begin();
        t.send_size(A, Serial::from(3));
        t.finish(20);
        t.tick(20);
        assert!(
            t.lags(A),
            "a drag waits for nothing, and it has drawn nothing"
        );
        t.ack(A, Serial::from(2));
        t.commit(A);
        assert!(t.lags(A), "it drew an older size");
        t.ack(A, Serial::from(3));
        assert!(t.lags(A), "it has not drawn yet");
        t.commit(A);
        assert!(!t.lags(A));
    }

    #[test]
    fn an_unrelated_change_runs_beside_the_one_in_flight() {
        let mut t = Transactions::default();
        build(&mut t, &[(A, 10)], 1_000);
        build(&mut t, &[(B, 11)], 1_010);
        assert_eq!(t.deadline(), Some(1_050));
        // B answers at once: the slow A does not hold it.
        answer(&mut t, B, 11);
        assert_eq!(t.tick(1_020), vec![B]);
        assert!(t.held().contains(&A));
        assert_eq!(t.tick(1_050), vec![A]);
        assert!(!t.is_settling());
    }

    #[test]
    fn a_build_that_touches_two_in_flight_merges_them() {
        let mut t = Transactions::default();
        build(&mut t, &[(A, 10)], 1_000);
        build(&mut t, &[(B, 11)], 1_010);
        assert_eq!(t.flight.len(), 2);
        build(&mut t, &[(A, 12), (B, 13), (C, 14)], 1_015);
        assert_eq!(t.flight.len(), 1, "merged");
        assert_eq!(t.deadline(), Some(1_015));
        assert_eq!(t.tick(1_015), vec![A, B, C]);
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
    fn a_client_that_answers_nothing_for_200_ms_is_not_waited_for_until_it_catches_up() {
        let mut t = Transactions::default();
        build(&mut t, &[(A, 10), (B, 11)], 1_000);
        answer(&mut t, B, 11);
        assert_eq!(t.tick(1_050), vec![A, B]);
        assert!(!t.is_behind(A));
        assert!(t.tick(1_199).is_empty());
        assert!(!t.is_behind(A), "owes an answer for 199 ms");
        t.tick(1_200);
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
        assert_eq!(t.deadline(), Some(1_550), "a discrete change again");
    }

    #[test]
    fn an_answer_to_an_older_configure_restarts_the_clock() {
        let mut t = Transactions::default();
        build(&mut t, &[(A, 10)], 1_000);
        t.tick(1_050);
        build(&mut t, &[(A, 11)], 1_100);
        answer(&mut t, A, 10);
        t.tick(1_150);
        t.tick(1_300);
        assert!(!t.is_behind(A), "it answered at 1 150");
        t.tick(1_350);
        assert!(t.is_behind(A));
    }

    #[test]
    fn a_drag_is_due_at_once() {
        let mut t = Transactions::default();
        t.set_dragging(true);
        build(&mut t, &[(A, 10)], 1_000);
        assert_eq!(t.deadline(), Some(1_000));
        assert_eq!(t.tick(1_000), vec![A]);
        t.set_dragging(false);
        answer(&mut t, A, 10);
        // Answered: a change now is discrete again.
        build(&mut t, &[(A, 11)], 1_010);
        assert_eq!(t.deadline(), Some(1_060));
        t.tick(1_060);
        // A change to a window that still owes an answer is continuous.
        build(&mut t, &[(A, 12)], 1_070);
        assert_eq!(t.deadline(), Some(1_070));
    }

    #[test]
    fn the_hold_is_set_by_the_config() {
        let mut t = Transactions::default();
        t.set_hold_ms(120);
        build(&mut t, &[(A, 10)], 1_000);
        assert_eq!(t.deadline(), Some(1_120));
    }

    #[test]
    fn serials_compare_across_wrap() {
        let mut t = Transactions::default();
        build(&mut t, &[(A, u32::MAX)], 1_000);
        answer(&mut t, A, 2);
        assert_eq!(t.tick(1_010), vec![A]);
    }
}
