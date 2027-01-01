//! Pure: names no Wayland type.
//!
//! What is copied, who may copy, and who hears of it.
//!
//! The protocols say that an app may copy while it has the keyboard. A screenshot tool breaks that: it
//! hides its panel, which gives the keyboard back to the window underneath, and only then copies the
//! shot, with the number of the key or click that ended the choice. Sway takes that copy, as it only
//! asks for a number that is not older than the last copy's. Here the number has to be from when the
//! app had the keyboard, a short while ago: an app that never had it cannot take the clipboard.

use std::collections::VecDeque;

use crate::Serial;

/// A place for what is copied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Board {
    Clipboard,
    /// What is marked, for the middle button.
    Primary,
}

/// What an app uses to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reader {
    /// It hears of this board while its app has the keyboard.
    Focused(Board),
    /// A clipboard manager. It hears of every copy, wherever the keyboard is.
    Manager {
        /// It knows of the primary selection.
        primary: bool,
    },
}

impl Reader {
    pub(super) const fn hears_of(self, board: Board, has_keyboard: bool) -> bool {
        match (self, board) {
            (Self::Focused(Board::Clipboard), Board::Clipboard)
            | (Self::Focused(Board::Primary), Board::Primary) => has_keyboard,
            (Self::Focused(_), _) => false,
            (Self::Manager { .. }, Board::Clipboard) => true,
            (Self::Manager { primary }, Board::Primary) => primary,
        }
    }
}

/// How many times of an app with the keyboard are remembered: enough for a tool that chooses, a menu and
/// the window under them.
const KEPT: usize = 8;

/// For how long an app may still copy after it lost the keyboard.
const GRACE_MS: u64 = 10_000;

/// A time in which `app` had the keyboard.
#[derive(Debug)]
struct Period<A> {
    app: A,
    /// The first number of it.
    from: Serial,
    /// The first number after it, and when that was.
    until: Option<(Serial, u64)>,
}

#[derive(Debug)]
struct Held<S> {
    source: Option<S>,
    /// The number that the newest copy came with.
    newest: Option<Serial>,
}

/// Both boards, and who had the keyboard when. `A` names an app, and `S` what it offers.
#[derive(Debug)]
pub(super) struct Boards<A, S> {
    periods: VecDeque<Period<A>>,
    clipboard: Held<S>,
    primary: Held<S>,
}

impl<A, S> Default for Boards<A, S> {
    fn default() -> Self {
        const fn empty<S>() -> Held<S> {
            Held {
                source: None,
                newest: None,
            }
        }
        Self {
            periods: VecDeque::new(),
            clipboard: empty(),
            primary: empty(),
        }
    }
}

impl<A: PartialEq, S: PartialEq + Copy> Boards<A, S> {
    const fn held(&mut self, board: Board) -> &mut Held<S> {
        match board {
            Board::Clipboard => &mut self.clipboard,
            Board::Primary => &mut self.primary,
        }
    }

    pub(super) const fn on(&self, board: Board) -> Option<S> {
        match board {
            Board::Clipboard => self.clipboard.source,
            Board::Primary => self.primary.source,
        }
    }

    /// Who has the keyboard.
    pub(super) fn reader(&self) -> Option<&A> {
        let last = self.periods.back()?;
        last.until.is_none().then_some(&last.app)
    }

    /// The keyboard went to `app`, or nowhere, and `from` is the first number since. Returns whether
    /// that is another app than before.
    pub(super) fn focus(&mut self, app: Option<A>, from: Serial, now_ms: u64) -> bool {
        if self.reader() == app.as_ref() {
            return false;
        }
        if let Some(last) = self.periods.back_mut()
            && last.until.is_none()
        {
            last.until = Some((from, now_ms));
        }
        if let Some(app) = app {
            self.periods.push_back(Period {
                app,
                from,
                until: None,
            });
        }
        if self.periods.len() > KEPT {
            self.periods.pop_front();
        }
        true
    }

    /// Whether `app` may copy with this number, which is the newest then. One with the keyboard may
    /// with any.
    pub(super) fn may_copy(
        &mut self,
        board: Board,
        app: &A,
        serial: Option<Serial>,
        now_ms: u64,
    ) -> bool {
        let has_keyboard = self.reader() == Some(app);
        let may = has_keyboard
            || serial.is_some_and(|serial| {
                let newest = self.held(board).newest;
                let had = |p: &Period<A>| {
                    p.app == *app
                        && !serial.is_before(p.from)
                        && p.until.is_some_and(|(end, at)| {
                            serial.is_before(end) && now_ms.saturating_sub(at) <= GRACE_MS
                        })
                };
                newest.is_none_or(|newest| !serial.is_before(newest))
                    && self.periods.iter().any(had)
            });
        if may && let Some(serial) = serial {
            let newest = &mut self.held(board).newest;
            if newest.is_none_or(|newest| newest.is_before(serial)) {
                *newest = Some(serial);
            }
        }
        may
    }

    /// `source` is what is copied now. Returns what was before it, or `None` when it is the same: a
    /// toolkit copies the same again when another app reads it, and nobody has to hear of that.
    pub(super) fn put(&mut self, board: Board, source: Option<S>) -> Option<Option<S>> {
        let held = &mut self.held(board).source;
        (*held != source).then(|| std::mem::replace(held, source))
    }

    /// `source` is gone. Returns whether the board is empty by that.
    pub(super) fn take(&mut self, board: Board, source: S) -> bool {
        self.held(board).source.take_if(|s| *s == source).is_some()
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const CLIP: Board = Board::Clipboard;

    fn n(raw: u32) -> Serial {
        Serial::new(raw).unwrap()
    }

    /// `tool` had the keyboard from 10 to 20, and `window` has it since.
    fn after_a_shot() -> Boards<&'static str, u32> {
        let mut boards = Boards::default();
        assert!(boards.focus(Some("tool"), n(10), 1_000));
        assert!(boards.focus(Some("window"), n(20), 2_000));
        boards
    }

    #[test]
    fn who_has_the_keyboard_copies_with_any_number() {
        let mut boards = after_a_shot();
        for serial in [None, Some(n(1)), Some(n(25))] {
            assert!(boards.may_copy(CLIP, &"window", serial, 3_000));
        }
    }

    #[test]
    fn who_just_had_it_copies_with_a_number_from_then() {
        assert!(after_a_shot().may_copy(CLIP, &"tool", Some(n(10)), 3_000));
        assert!(after_a_shot().may_copy(CLIP, &"tool", Some(n(19)), 12_000));
        for serial in [None, Some(n(9)), Some(n(20)), Some(n(25))] {
            let may = after_a_shot().may_copy(CLIP, &"tool", serial, 3_000);
            assert!(!may, "{serial:?}");
        }
    }

    #[test]
    fn not_for_long_and_not_who_never_had_it() {
        assert!(!after_a_shot().may_copy(CLIP, &"tool", Some(n(15)), 12_001));
        assert!(!after_a_shot().may_copy(CLIP, &"other", Some(n(15)), 3_000));
    }

    #[test]
    fn an_older_copy_does_not_replace_a_newer_one() {
        let mut boards = after_a_shot();
        assert!(boards.may_copy(CLIP, &"tool", Some(n(15)), 3_000));
        assert!(!boards.may_copy(CLIP, &"tool", Some(n(14)), 3_000));
        assert!(boards.may_copy(CLIP, &"tool", Some(n(15)), 3_000));
        // Each board for itself.
        assert!(boards.may_copy(Board::Primary, &"tool", Some(n(14)), 3_000));
        assert!(boards.may_copy(CLIP, &"window", Some(n(21)), 3_000));
        assert!(!boards.may_copy(CLIP, &"tool", Some(n(16)), 3_000));
    }

    #[test]
    fn the_same_app_again_is_no_change() {
        let mut boards = after_a_shot();
        assert!(!boards.focus(Some("window"), n(30), 3_000));
        assert!(boards.may_copy(CLIP, &"tool", Some(n(19)), 3_000));
        assert!(boards.focus(None, n(40), 4_000));
        assert!(!boards.focus(None, n(50), 4_000));
        assert_eq!(boards.reader(), None);
        assert!(boards.may_copy(CLIP, &"window", Some(n(39)), 5_000));
        assert!(!boards.may_copy(CLIP, &"window", Some(n(40)), 5_000));
    }

    #[test]
    fn old_times_are_forgotten() {
        let mut boards = Boards::<u32, u32>::default();
        for i in 1..100 {
            boards.focus(Some(i), n(i), 0);
        }
        assert_eq!(boards.periods.len(), KEPT);
    }

    #[test]
    fn what_is_there_is_replaced_once_and_goes_with_its_source() {
        let mut boards = Boards::<&str, u32>::default();
        assert_eq!(boards.put(CLIP, None), None);
        assert_eq!(boards.put(CLIP, Some(1)), Some(None));
        assert_eq!(boards.put(CLIP, Some(1)), None);
        assert_eq!(boards.put(CLIP, Some(2)), Some(Some(1)));
        assert_eq!(boards.on(Board::Primary), None);
        assert!(!boards.take(CLIP, 1));
        assert!(!boards.take(Board::Primary, 2));
        assert!(boards.take(CLIP, 2));
        assert_eq!(boards.on(CLIP), None);
    }

    #[test]
    fn each_reader_hears_what_it_knows() {
        use Board::{Clipboard, Primary};
        let focused = Reader::Focused(Clipboard);
        assert!(focused.hears_of(Clipboard, true));
        assert!(!focused.hears_of(Clipboard, false));
        assert!(!focused.hears_of(Primary, true));
        assert!(Reader::Focused(Primary).hears_of(Primary, true));
        let old = Reader::Manager { primary: false };
        assert!(old.hears_of(Clipboard, false));
        assert!(!old.hears_of(Primary, true));
        assert!(Reader::Manager { primary: true }.hears_of(Primary, false));
    }

    proptest! {
        /// Whatever goes on, an app copies only with the keyboard or with a number from when it had it.
        #[test]
        fn nobody_copies_who_never_had_the_keyboard(
            steps in prop::collection::vec((0..4_u32, 0..3_u32, any::<bool>()), 1..60)
        ) {
            let mut boards = Boards::<u32, u32>::default();
            let mut had: Vec<(u32, u32)> = Vec::new();
            let mut now = None;
            for (i, (app, back, moves)) in steps.into_iter().enumerate() {
                let at = 10 + i as u32;
                if moves {
                    now = (app != 3).then_some(app);
                    boards.focus(now, n(at), 0);
                }
                had.extend(now.map(|app| (app, at)));
                let serial = at - back;
                if app != 3 && boards.may_copy(Board::Clipboard, &app, Some(n(serial)), 0) {
                    prop_assert!(now == Some(app) || had.contains(&(app, serial)));
                }
            }
        }
    }
}
