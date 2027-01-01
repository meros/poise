//! How long each window has waited to draw, for the log and `poisectl debug dump`.
//!
//! An app that stands still while all others work waits for one of two things from here: the answer to
//! its frame callback, or the end of the graphics work that its last commit is held back for. A window
//! in sight gets both within a frame or two. One that waits for [`TOO_LONG_MS`] is said once.
//!
//! It only looks: nothing here answers an app. Times are in `now_ms`.
//!
//! Pure: names no Wayland type.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;

use poise_types::{SurfaceId, WindowId};
use serde_json::{Value, json};

/// A window in sight that waits for this long stands still for whoever looks at it.
const TOO_LONG_MS: u64 = 2_000;

/// What a surface waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WaitsFor {
    FrameCallback,
    /// The app's own, on the picture that it committed.
    GraphicsWork,
}

impl WaitsFor {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::FrameCallback => "the answer to its frame callback",
            Self::GraphicsWork => "the graphics work on the picture it committed",
        }
    }
}

/// A surface that waits for too long.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stuck {
    pub(crate) surface: SurfaceId,
    pub(crate) waits_for: WaitsFor,
    pub(crate) since: u64,
}

#[derive(Debug, Default)]
struct Surface {
    committed_at: Option<u64>,
    answered_at: Option<u64>,
    /// The oldest frame callback without an answer.
    asked_at: Option<u64>,
    /// The commits that are held back, by number, and since when.
    held: BTreeMap<u64, u64>,
    /// Its window came into sight. What it waited for before that does not count.
    seen_at: u64,
    /// The wait that was looked at already, by when it began.
    looked_at: Option<u64>,
}

impl Surface {
    fn waits(&self) -> Option<(WaitsFor, u64)> {
        // A held commit may have the next callback with it, so it comes first.
        let held = self.held.values().next();
        held.map(|at| (WaitsFor::GraphicsWork, *at))
            .or_else(|| self.asked_at.map(|at| (WaitsFor::FrameCallback, at)))
    }
}

#[derive(Debug, Default)]
pub(crate) struct FrameWaits {
    surfaces: BTreeMap<SurfaceId, Surface>,
    /// The windows in sight, and since when.
    seen: BTreeMap<WindowId, u64>,
    last_hold: u64,
}

impl FrameWaits {
    /// A commit of `surface` took effect, and `asks` for a frame or has asked before.
    pub(crate) fn committed(&mut self, surface: SurfaceId, asks: bool, now: u64) {
        let it = self.surfaces.entry(surface).or_default();
        it.committed_at = Some(now);
        if asks {
            it.asked_at.get_or_insert(now);
        }
    }

    /// The frame callbacks of `surface` were answered.
    pub(crate) fn answered(&mut self, surface: SurfaceId, now: u64) {
        let it = self.surfaces.entry(surface).or_default();
        it.answered_at = Some(now);
        it.asked_at = None;
    }

    /// A commit of `surface` is held back. Returns its number, for [`Self::let_go`].
    pub(crate) fn hold(&mut self, surface: SurfaceId, now: u64) -> u64 {
        self.last_hold += 1;
        let it = self.surfaces.entry(surface).or_default();
        it.held.insert(self.last_hold, now);
        self.last_hold
    }

    pub(crate) fn let_go(&mut self, surface: SurfaceId, hold: u64) {
        if let Some(it) = self.surfaces.get_mut(&surface) {
            it.held.remove(&hold);
        }
    }

    pub(crate) fn forget(&mut self, surface: SurfaceId) {
        self.surfaces.remove(&surface);
    }

    /// Whether somebody sees `window`, whose surfaces are `parts`. One that comes into sight has
    /// waited for nothing before.
    pub(crate) fn sight(
        &mut self,
        window: WindowId,
        seen: bool,
        parts: impl FnOnce() -> Vec<SurfaceId>,
        now: u64,
    ) {
        if !seen {
            self.seen.remove(&window);
        } else if let Entry::Vacant(new) = self.seen.entry(window) {
            new.insert(now);
            for part in parts() {
                let it = self.surfaces.entry(part).or_default();
                it.seen_at = now;
                it.looked_at = None;
            }
        }
    }

    pub(crate) fn close(&mut self, window: WindowId) {
        self.seen.remove(&window);
    }

    /// When the next surface that nobody looked at has waited for too long.
    fn next(&self) -> Option<(u64, Stuck)> {
        let waits = self.surfaces.iter().filter_map(|(&surface, it)| {
            let (waits_for, since) = it.waits()?;
            let stuck = Stuck {
                surface,
                waits_for,
                since,
            };
            (it.looked_at != Some(since)).then_some((since.max(it.seen_at) + TOO_LONG_MS, stuck))
        });
        waits.min_by_key(|(at, _)| *at)
    }

    /// In how many ms [`Self::take_due`] has something. `None`: nobody waits.
    pub(crate) fn next_due(&self, now: u64) -> Option<u64> {
        self.next().map(|(at, _)| at.saturating_sub(now))
    }

    /// A surface that has waited for too long, each wait once.
    pub(crate) fn take_due(&mut self, now: u64) -> Option<Stuck> {
        let (_, stuck) = self.next().filter(|(at, _)| *at <= now)?;
        let it = self.surfaces.get_mut(&stuck.surface)?;
        it.looked_at = Some(stuck.since);
        Some(stuck)
    }

    /// How long `window` in sight has stood still because of `stuck`. `None`: nobody sees it, or not
    /// for long enough.
    pub(crate) fn stands_still(&self, window: WindowId, stuck: Stuck, now: u64) -> Option<u64> {
        let seen = *self.seen.get(&window)?;
        let waited = now.saturating_sub(stuck.since.max(seen));
        (waited >= TOO_LONG_MS).then_some(waited)
    }

    /// What `window` waits for, for the dump. `parts` are its surfaces.
    pub(crate) fn json(&self, window: WindowId, parts: &[SurfaceId], now: u64) -> Value {
        let parts = || parts.iter().filter_map(|part| self.surfaces.get(part));
        let ago = |at: Option<u64>| at.map(|at| now.saturating_sub(at));
        json!({
            "window": window.raw(),
            "in_sight_ms": ago(self.seen.get(&window).copied()),
            "waits_for_callback_ms": ago(parts().filter_map(|p| p.asked_at).min()),
            "waits_for_graphics_ms": ago(parts().filter_map(|p| p.held.values().next().copied()).min()),
            "commits_held": parts().map(|p| p.held.len()).sum::<usize>(),
            "last_commit_ms_ago": ago(parts().filter_map(|p| p.committed_at).max()),
            "last_callback_ms_ago": ago(parts().filter_map(|p| p.answered_at).max()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: SurfaceId = SurfaceId(3);
    const W: WindowId = WindowId(7);

    fn in_sight(at: u64) -> FrameWaits {
        let mut waits = FrameWaits::default();
        waits.sight(W, true, || vec![S], at);
        waits
    }

    /// What is said at `now`, as the loop does.
    fn said(waits: &mut FrameWaits, now: u64) -> Vec<(WaitsFor, u64)> {
        let mut said = Vec::new();
        while let Some(stuck) = waits.take_due(now) {
            said.extend(
                waits
                    .stands_still(W, stuck, now)
                    .map(|ms| (stuck.waits_for, ms)),
            );
        }
        said
    }

    #[test]
    fn a_callback_without_an_answer_is_said_once() {
        let mut waits = in_sight(0);
        waits.committed(S, true, 100);
        assert_eq!(waits.next_due(100), Some(TOO_LONG_MS));
        // It asks again: it still waits for the first.
        waits.committed(S, true, 1_000);
        assert_eq!(said(&mut waits, 2_099), []);
        assert_eq!(
            said(&mut waits, 2_100),
            [(WaitsFor::FrameCallback, TOO_LONG_MS)]
        );
        assert_eq!(said(&mut waits, 60_000), []);
        assert_eq!(waits.next_due(60_000), None, "no timer runs for it");

        waits.answered(S, 60_000);
        waits.committed(S, true, 60_010);
        assert_eq!(said(&mut waits, 62_010).len(), 1, "another wait");
    }

    #[test]
    fn who_gets_its_frames_is_not_said() {
        let mut waits = in_sight(0);
        for now in (0..10_000).step_by(16) {
            waits.committed(S, true, now);
            assert_eq!(said(&mut waits, now), []);
            waits.answered(S, now + 8);
        }
        assert_eq!(waits.next_due(10_000), None);
        waits.committed(S, false, 10_000);
        assert_eq!(waits.next_due(10_000), None, "it asks for nothing");
    }

    #[test]
    fn a_held_commit_is_said_until_it_is_let_go() {
        let mut waits = in_sight(0);
        let first = waits.hold(S, 0);
        let second = waits.hold(S, 500);
        assert_eq!(said(&mut waits, 2_000), [(WaitsFor::GraphicsWork, 2_000)]);
        waits.let_go(S, first);
        assert_eq!(waits.next_due(2_000), Some(500));
        waits.let_go(S, second);
        assert_eq!(waits.next_due(2_000), None);
    }

    /// Its callback waits for as long as it is hidden, as it should.
    #[test]
    fn out_of_sight_nobody_waits() {
        let mut waits = in_sight(0);
        waits.committed(S, true, 0);
        waits.sight(W, false, Vec::new, 10);
        assert_eq!(said(&mut waits, 5_000), []);
        assert_eq!(waits.next_due(5_000), None, "no timer runs for it");

        waits.sight(W, true, || vec![S], 9_000);
        assert_eq!(said(&mut waits, 9_000), [], "it came into sight now");
        assert_eq!(said(&mut waits, 11_000), [(WaitsFor::FrameCallback, 2_000)]);
    }

    #[test]
    fn what_is_gone_waits_for_nothing() {
        let mut waits = in_sight(0);
        let hold = waits.hold(S, 0);
        waits.forget(S);
        waits.let_go(S, hold);
        waits.close(W);
        assert_eq!(waits.next_due(0), None);
        assert_eq!(waits.json(W, &[S], 9)["in_sight_ms"], Value::Null);
    }

    #[test]
    fn the_dump_has_the_longest_wait_of_all_parts() {
        let part = SurfaceId(4);
        let mut waits = in_sight(0);
        waits.committed(S, true, 300);
        waits.committed(part, true, 200);
        waits.hold(part, 400);
        let says = waits.json(W, &[S, part], 1_000);
        assert_eq!(says["in_sight_ms"], 1_000);
        assert_eq!(says["waits_for_callback_ms"], 800);
        assert_eq!(says["waits_for_graphics_ms"], 600);
        assert_eq!(says["commits_held"], 1);
        assert_eq!(says["last_commit_ms_ago"], 700);
        assert_eq!(says["last_callback_ms_ago"], Value::Null);
    }
}
