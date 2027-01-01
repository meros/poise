//! Pure: names no Wayland type.
//!
//! Whether the session is locked, and by whom.
//!
//! ```text
//!   Open ──ask──► Asked ──covered──► Held ──unlock──► Open
//!                   ▲                 │
//!                   └───────ask───────┘  only when the owner has gone
//! ```
//!
//! [`Hold::unlock`] is the one way to open a lock that held. Whatever else happens, and in whatever
//! order, it stays locked. The owner can go at any time, and then anybody can take its place: so
//! nobody is locked out by a lock screen that crashed.

/// `L` names a lock: one request of an app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Hold<L> {
    stage: Stage,
    /// Who can unlock. `None`: it has gone, or is not back yet.
    owner: Option<L>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Open,
    /// Nothing may be seen or typed any more, and something may still show on a screen.
    Asked {
        /// It held before, for an owner that has gone.
        held: bool,
    },
    /// The owner was told that it holds.
    Held,
    /// It was locked when this Poise began, and nobody has asked since.
    Inherited {
        /// It held. Otherwise it was only asked for.
        held: bool,
    },
}

/// What became of a request to lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Asked {
    /// Somebody else has it.
    Refused,
    /// It holds when the screens are covered.
    Waits,
    /// It held all the time.
    Holds,
}

impl<L> Default for Hold<L> {
    fn default() -> Self {
        Self {
            stage: Stage::Open,
            owner: None,
        }
    }
}

impl<L: PartialEq> Hold<L> {
    pub(crate) fn is_open(&self) -> bool {
        self.stage == Stage::Open
    }

    /// The owner waits to hear that it holds.
    pub(crate) const fn waits(&self) -> bool {
        matches!(self.stage, Stage::Asked { .. })
    }

    /// The next Poise has to start locked, whoever is there then.
    pub(crate) const fn must_last(&self) -> bool {
        match self.stage {
            Stage::Open => false,
            Stage::Asked { held } | Stage::Inherited { held } => held,
            Stage::Held => true,
        }
    }

    pub(crate) const fn owner(&self) -> Option<&L> {
        self.owner.as_ref()
    }

    /// It was locked before this Poise began. `held`: and not only asked for.
    pub(crate) fn inherit(&mut self, held: bool) {
        self.stage = Stage::Inherited { held };
        self.owner = None;
    }

    pub(crate) fn ask(&mut self, by: L) -> Asked {
        if self.owner.is_some() {
            return Asked::Refused;
        }
        self.owner = Some(by);
        if self.stage == (Stage::Inherited { held: true }) {
            self.stage = Stage::Held;
            return Asked::Holds;
        }
        let held = self.must_last();
        self.stage = Stage::Asked { held };
        Asked::Waits
    }

    /// Every screen shows the lock and nothing else. Returns whether the owner has to hear of it.
    pub(crate) const fn covered(&mut self) -> bool {
        let waited = self.waits();
        if waited {
            self.stage = Stage::Held;
        }
        waited
    }

    /// `by` was told that it holds, and can unlock.
    pub(crate) fn is_held_by(&self, by: &L) -> bool {
        self.stage == Stage::Held && self.owner.as_ref() == Some(by)
    }

    /// Returns whether it is open now.
    pub(crate) fn unlock(&mut self, by: &L) -> bool {
        let may = self.is_held_by(by);
        if may {
            *self = Self::default();
        }
        may
    }

    /// `by` has gone without unlocking.
    pub(crate) fn left(&mut self, by: &L) {
        if self.owner.as_ref() == Some(by) {
            self.owner = None;
        }
    }

    /// All apps of the last Poise are back. Returns whether that opens it: it was only asked for,
    /// and who asked has gone.
    pub(crate) fn nobody_came(&mut self) -> bool {
        let opens = self.stage == (Stage::Inherited { held: false });
        if opens {
            self.stage = Stage::Open;
        }
        opens
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn held_by(by: u8) -> Hold<u8> {
        let mut lock = Hold::default();
        assert_eq!(lock.ask(by), Asked::Waits);
        assert!(lock.covered());
        lock
    }

    #[test]
    fn from_open_to_open() {
        let mut lock = Hold::default();
        assert!(lock.is_open() && !lock.must_last());
        assert_eq!(lock.ask(1), Asked::Waits);
        assert!(!lock.is_open() && lock.waits() && !lock.must_last());
        assert!(!lock.unlock(&1), "it does not hold yet");
        assert!(lock.covered());
        assert!(!lock.covered(), "told once");
        assert!(lock.must_last() && !lock.waits());
        assert!(lock.unlock(&1));
        assert!(lock.is_open());
        assert!(!lock.unlock(&1));
    }

    #[test]
    fn one_at_a_time() {
        let mut lock = held_by(1);
        assert_eq!(lock.ask(2), Asked::Refused);
        assert!(!lock.unlock(&2));
        lock.left(&2);
        assert!(lock.is_held_by(&1));
        assert!(lock.unlock(&1));
    }

    #[test]
    fn who_died_is_replaced_and_it_holds_meanwhile() {
        let mut lock = held_by(1);
        lock.left(&1);
        assert!(!lock.is_open() && lock.must_last());
        assert!(!lock.unlock(&1));
        assert_eq!(lock.ask(2), Asked::Waits);
        assert!(lock.must_last(), "if Poise dies now, too");
        assert!(!lock.unlock(&2), "not told yet");
        assert!(lock.covered());
        assert!(lock.unlock(&2));
    }

    #[test]
    fn who_gave_up_before_it_held_leaves_it_locked() {
        let mut lock = Hold::default();
        lock.ask(1);
        lock.left(&1);
        assert!(!lock.is_open());
        assert!(lock.covered());
        assert!(lock.must_last());
        assert_eq!(lock.ask(2), Asked::Waits);
    }

    #[test]
    fn a_lock_of_the_last_poise_holds_at_once_for_who_comes_back() {
        let mut lock = Hold::default();
        lock.inherit(true);
        assert!(!lock.is_open() && lock.must_last() && !lock.waits());
        assert!(!lock.nobody_came(), "it stays locked");
        assert_eq!(lock.ask(1), Asked::Holds);
        assert!(lock.unlock(&1));
    }

    #[test]
    fn one_that_was_only_asked_for_opens_when_nobody_came() {
        let mut lock = Hold::<u8>::default();
        lock.inherit(false);
        assert!(!lock.is_open() && !lock.must_last());
        assert!(lock.nobody_came());
        assert!(lock.is_open());

        lock.inherit(false);
        assert_eq!(lock.ask(1), Asked::Waits);
        lock.left(&1);
        assert!(!lock.nobody_came(), "somebody did");
        assert!(!lock.is_open());
    }

    #[derive(Debug, Clone)]
    enum Step {
        Ask(u8),
        Covered,
        Unlock(u8),
        Left(u8),
        NobodyCame,
        /// Poise ends, and the next one knows what the host was told.
        NextPoise,
    }

    fn steps() -> impl Strategy<Value = Vec<Step>> {
        let step = prop_oneof![
            (0..3u8).prop_map(Step::Ask),
            Just(Step::Covered),
            (0..3u8).prop_map(Step::Unlock),
            (0..3u8).prop_map(Step::Left),
            Just(Step::NobodyCame),
            Just(Step::NextPoise),
        ];
        prop::collection::vec(step, 0..40)
    }

    proptest! {
        /// Whatever three lock screens do, in any order: once one was told that it holds, only that
        /// one opens it, or one that took over from it and was told so too. And somebody always can.
        #[test]
        fn only_who_was_told_opens_it(steps in steps()) {
            let mut lock = Hold::default();
            let mut holds = false;
            // Who was told last, if it is still there.
            let mut told = None;
            for step in steps {
                match step {
                    Step::Ask(by) => match lock.ask(by) {
                        Asked::Holds => {
                            prop_assert!(holds, "nothing was covered");
                            told = Some(by);
                        }
                        Asked::Waits => told = None,
                        Asked::Refused => prop_assert!(lock.owner().is_some()),
                    },
                    Step::Covered => {
                        if lock.covered() {
                            holds = true;
                            told = lock.owner().copied();
                        }
                    }
                    Step::Unlock(by) => {
                        let opened = lock.unlock(&by);
                        prop_assert_eq!(opened, told == Some(by));
                        if opened {
                            (holds, told) = (false, None);
                        }
                    }
                    Step::Left(by) => {
                        lock.left(&by);
                        told = told.filter(|t| *t != by);
                    }
                    Step::NobodyCame => {
                        prop_assert!(!(lock.nobody_came() && holds));
                    }
                    Step::NextPoise => {
                        if !lock.is_open() {
                            let held = lock.must_last();
                            lock = Hold::default();
                            lock.inherit(held);
                        }
                        told = None;
                    }
                }
                prop_assert_eq!(lock.must_last(), holds);
                prop_assert!(!(holds && lock.is_open()));
            }
            // Nobody is locked out: when the owner has gone, a new one can open it.
            if let Some(owner) = lock.owner().copied() {
                lock.left(&owner);
            }
            prop_assert!(lock.ask(9) != Asked::Refused);
            lock.covered();
            prop_assert!(lock.unlock(&9));
            prop_assert!(lock.is_open());
        }
    }
}
