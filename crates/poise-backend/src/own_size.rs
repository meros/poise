//! Whether an app changed the size of its window by itself, or answered a size that it was asked
//! for. A floating window follows the first; the second leaves it the size it was given, also when
//! the app takes another one (a terminal takes whole letters only).

use std::collections::BTreeMap;

use poise_types::WindowId;
use poise_wayland::Answers;

type Size = (i32, i32);

/// An app that took another size than it was asked for may still be on its way to it, as X11 apps
/// are, for this long. What it draws later is its own.
const ANSWER_MS: u64 = 1000;

#[derive(Debug, Clone, Copy)]
struct Window {
    asked: Size,
    /// It has had the size it was asked for, or was asked for the size it had.
    settled: bool,
    /// When it answered `asked` with another size.
    answered_ms: Option<u64>,
    /// What it draws now, if it chose that and was not asked for anything since.
    own: Option<Size>,
}

#[derive(Debug, Default)]
pub(crate) struct OwnSizes(BTreeMap<WindowId, Window>);

impl OwnSizes {
    pub(crate) fn forget(&mut self, window: WindowId) {
        self.0.remove(&window);
    }

    /// `window` drew `size`, and `before` until now. Whether that is a new size of its own.
    pub(crate) fn drew(
        &mut self,
        window: WindowId,
        asked: Answers,
        before: Size,
        size: Size,
        now_ms: u64,
    ) -> bool {
        let latest = asked.latest;
        let known = self.0.get(&window).copied().filter(|w| w.asked == latest);
        let w = known.unwrap_or(Window {
            asked: latest,
            settled: latest == before || latest == (0, 0),
            answered_ms: None,
            own: None,
        });
        // Asked for on the way to the newest.
        let late = !asked.all && size == asked.answered;
        let had_time = (w.answered_ms).is_some_and(|at| now_ms.saturating_sub(at) >= ANSWER_MS);
        let own = size != before && size != latest && !late && (w.settled || had_time);
        let kept = w.own.filter(|_| size == before);
        self.0.insert(
            window,
            Window {
                own: own.then_some(size).or(kept),
                settled: w.settled || size == latest,
                answered_ms: w.answered_ms.or(asked.all.then_some(now_ms)),
                ..w
            },
        );
        own
    }

    /// `window` is asked for `size` now. Whether it draws that already, because it chose it: then
    /// nothing has to wait for its answer.
    pub(crate) fn has_already(&mut self, window: WindowId, size: Size) -> bool {
        let own = self.0.get_mut(&window).and_then(|w| w.own.take());
        own == Some(size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: WindowId = WindowId(1);
    const A: Size = (300, 200);
    const B: Size = (400, 300);
    const C: Size = (500, 350);

    const fn asked(latest: Size, answered: Size, all: bool) -> Answers {
        Answers {
            latest,
            answered,
            all,
        }
    }

    #[test]
    fn a_size_that_nobody_asked_for_is_its_own() {
        let mut sizes = OwnSizes::default();
        let free = asked((0, 0), (0, 0), true);
        assert!(sizes.drew(W, free, (0, 0), A, 0), "it may choose");
        assert!(!sizes.drew(W, asked(A, (0, 0), false), A, A, 1));
        assert!(sizes.drew(W, asked(A, A, true), A, B, 2));
        assert!(sizes.has_already(W, B));
        // It goes on before it hears that it has it.
        assert!(sizes.drew(W, asked(B, A, false), B, C, 3));
        assert!(!sizes.drew(W, asked(C, B, false), C, B, 4), "a late answer");
        assert!(!sizes.drew(W, asked(C, C, true), B, C, 5));
    }

    #[test]
    fn an_answer_is_not() {
        let mut sizes = OwnSizes::default();
        assert!(!sizes.drew(W, asked(B, A, false), A, A, 0));
        assert!(!sizes.drew(W, asked(B, B, true), A, (396, 290), 10));
        // Still on its way.
        assert!(!sizes.drew(W, asked(B, B, true), (396, 290), (398, 290), 500));
        assert!(sizes.drew(W, asked(B, B, true), (398, 290), C, 1100));
        assert!(!sizes.has_already(W, A));
        assert!(
            !sizes.has_already(W, C),
            "it is on its way to the other one"
        );
        // Each size that somebody else asks for starts anew.
        assert!(!sizes.drew(W, asked(A, A, true), C, (310, 210), 1200));
        assert!(!sizes.drew(W, asked(A, A, true), (310, 210), A, 1210));
        assert!(sizes.drew(W, asked(A, A, true), A, (310, 210), 1220));
    }
}
