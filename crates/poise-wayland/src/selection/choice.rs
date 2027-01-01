//! Pure: names no Wayland type.
//!
//! What an app has answered to a drag that is over it, and what becomes of a drop then.
//!
//! ```text
//!   Over ──drop, with an action──► Dropped ──finish──► Done
//!     │                               │
//!     └──leave, or nothing to do──► Void ◄──it lets go─┘
//! ```

/// What can be done with what is dragged: any of these together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Actions(u32);

impl Actions {
    pub(super) const NONE: Self = Self(0);
    pub(super) const COPY: Self = Self(1);
    pub(super) const MOVE: Self = Self(2);
    pub(super) const ASK: Self = Self(4);

    /// As an app says it. `None`: there is no such thing.
    pub(super) const fn from_bits(bits: u32) -> Option<Self> {
        if bits < 8 { Some(Self(bits)) } else { None }
    }

    pub(super) const fn bits(self) -> u32 {
        self.0
    }

    /// One thing, or nothing.
    pub(super) const fn is_one_at_most(self) -> bool {
        self.0.count_ones() <= 1
    }

    const fn has(self, one: Self) -> bool {
        self.0 & one.0 != 0
    }

    /// What is done if the source can do `self` and the target `wanted`, of which it would like `best`.
    /// Otherwise the user is asked, or the least harm is done.
    fn agree(self, wanted: Self, best: Self) -> Self {
        let both = Self(self.0 & wanted.0);
        let order = [best, Self::ASK, Self::COPY, Self::MOVE];
        order
            .into_iter()
            .find(|one| both.has(*one))
            .unwrap_or_default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Over,
    Dropped,
    Done,
    /// It went on, or nothing came of it.
    Void,
}

#[derive(Debug)]
pub(super) struct Choice {
    /// The app can say what it wants, and when it is done.
    chooses: bool,
    accepts: bool,
    action: Actions,
    stage: Stage,
}

/// What an app said when it is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Finish {
    Done,
    /// There is nothing to finish: the drop is still to come, or came to nothing.
    Nothing,
    /// It did so before.
    Twice,
    /// Nobody knows what was done.
    NoAction,
}

/// What the source hears when the app lets go of a drop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum End {
    Finished,
    Cancelled,
}

impl Choice {
    /// `chooses`: the app can say what it wants. One with an old protocol cannot, and a drop on it is a
    /// copy of what it accepts.
    pub(super) const fn new(chooses: bool) -> Self {
        Self {
            chooses,
            accepts: chooses,
            action: if chooses {
                Actions::NONE
            } else {
                Actions::COPY
            },
            stage: Stage::Over,
        }
    }

    /// The app can use a type that there is, or none. Returns whether the source hears of it.
    pub(super) fn accept(&mut self, can: bool) -> bool {
        let counts = self.stage == Stage::Over;
        if counts {
            self.accepts = can;
        }
        counts
    }

    /// What the app would do with what the source `offers`. Returns what is done, if that is news. After
    /// the drop it still counts: then the app has asked the user.
    pub(super) fn choose(
        &mut self,
        offers: Actions,
        wanted: Actions,
        best: Actions,
    ) -> Option<Actions> {
        if !matches!(self.stage, Stage::Over | Stage::Dropped) {
            return None;
        }
        let action = offers.agree(wanted, best);
        let news = action != self.action;
        self.action = action;
        news.then_some(action)
    }

    /// The pointer went on.
    pub(super) fn leave(&mut self) {
        if self.stage == Stage::Over {
            self.stage = Stage::Void;
        }
    }

    /// It is let go here. Returns whether something comes of it.
    pub(super) fn drop(&mut self) -> bool {
        if self.stage != Stage::Over {
            return false;
        }
        let valid = self.accepts && self.action != Actions::NONE;
        self.stage = if valid { Stage::Dropped } else { Stage::Void };
        valid
    }

    pub(super) fn finish(&mut self) -> Finish {
        match self.stage {
            Stage::Done => Finish::Twice,
            Stage::Over | Stage::Void => Finish::Nothing,
            Stage::Dropped if self.action == Actions::NONE => Finish::NoAction,
            Stage::Dropped => {
                self.stage = Stage::Done;
                Finish::Done
            }
        }
    }

    /// The app may read what is dragged.
    pub(super) const fn may_read(&self) -> bool {
        matches!(self.stage, Stage::Over | Stage::Dropped)
    }

    /// The app is done with it, or gone. One with an old protocol has no other word for it.
    pub(super) fn let_go(&mut self) -> Option<End> {
        let owed = self.stage == Stage::Dropped;
        self.stage = Stage::Void;
        owed.then_some(if self.chooses {
            End::Cancelled
        } else {
            End::Finished
        })
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const ALL: Actions = Actions(7);
    const NONE: Actions = Actions::NONE;

    fn taken() -> Choice {
        let mut choice = Choice::new(true);
        assert!(choice.accept(true));
        assert_eq!(choice.choose(ALL, ALL, Actions::MOVE), Some(Actions::MOVE));
        choice
    }

    #[test]
    fn what_both_can_is_done_and_the_wish_first() {
        let both = Actions(3);
        assert_eq!(ALL.agree(ALL, Actions::MOVE), Actions::MOVE);
        assert_eq!(ALL.agree(ALL, NONE), Actions::ASK);
        assert_eq!(both.agree(ALL, Actions::ASK), Actions::COPY);
        assert_eq!(Actions::COPY.agree(both, Actions::MOVE), Actions::COPY);
        assert_eq!(Actions::COPY.agree(Actions::MOVE, Actions::MOVE), NONE);
        assert_eq!(NONE.agree(ALL, Actions::COPY), NONE);
    }

    #[test]
    fn a_drop_needs_an_action_and_a_type() {
        assert!(taken().drop());
        assert!(!Choice::new(true).drop());
        let mut no_type = taken();
        no_type.accept(false);
        assert!(!no_type.drop());
        let mut no_action = taken();
        assert_eq!(no_action.choose(ALL, NONE, NONE), Some(NONE));
        assert!(!no_action.drop());
    }

    /// Some never say which type they take. That they name an action is enough.
    #[test]
    fn an_action_alone_is_enough() {
        let mut choice = Choice::new(true);
        choice.choose(ALL, Actions::COPY, Actions::COPY);
        assert!(choice.drop());
    }

    #[test]
    fn an_old_app_takes_a_copy_of_what_it_accepts() {
        let mut old = Choice::new(false);
        assert!(!old.drop());
        let mut old = Choice::new(false);
        old.accept(true);
        assert!(old.drop());
        assert_eq!(old.let_go(), Some(End::Finished));
        assert_eq!(old.let_go(), None);
    }

    #[test]
    fn it_is_finished_once_and_only_after_the_drop() {
        let mut choice = taken();
        assert_eq!(choice.finish(), Finish::Nothing);
        assert!(choice.drop());
        assert!(choice.may_read());
        assert_eq!(choice.finish(), Finish::Done);
        assert_eq!(choice.finish(), Finish::Twice);
        assert!(!choice.may_read());
        assert_eq!(choice.let_go(), None);
    }

    /// The user is asked after the drop.
    #[test]
    fn the_last_word_on_the_action_comes_after_the_drop() {
        let mut choice = Choice::new(true);
        choice.choose(ALL, ALL, Actions::ASK);
        assert!(choice.drop());
        assert_eq!(
            choice.choose(ALL, Actions::MOVE, Actions::MOVE),
            Some(Actions::MOVE)
        );
        assert_eq!(choice.choose(ALL, Actions::MOVE, Actions::MOVE), None);
        assert_eq!(choice.choose(ALL, NONE, NONE), Some(NONE));
        assert_eq!(choice.finish(), Finish::NoAction);
        assert_eq!(choice.let_go(), Some(End::Cancelled));
    }

    #[test]
    fn what_comes_after_the_pointer_left_counts_for_nothing() {
        let mut choice = taken();
        choice.leave();
        assert!(!choice.accept(true));
        assert_eq!(choice.choose(ALL, Actions::COPY, Actions::COPY), None);
        assert!(!choice.may_read());
        assert!(!choice.drop());
        assert_eq!(choice.finish(), Finish::Nothing);
        assert_eq!(choice.let_go(), None);
    }

    proptest! {
        /// The source hears one end of each drop that counted, and none of any other.
        #[test]
        fn a_drop_ends_once(
            chooses in any::<bool>(),
            steps in prop::collection::vec((0..7_u8, 0..8_u32, 0..3_u32), 0..30),
        ) {
            let mut choice = Choice::new(chooses);
            let (mut drops, mut ends) = (0, 0);
            for (step, bits, best) in steps {
                match step {
                    0 => { choice.accept(bits & 1 == 0); }
                    1 | 2 => {
                        choice.choose(ALL, Actions(bits), Actions(1 << best));
                    }
                    3 => choice.leave(),
                    4 => drops += i32::from(choice.drop()),
                    5 => ends += i32::from(choice.finish() == Finish::Done),
                    _ => ends += i32::from(choice.let_go().is_some()),
                }
                prop_assert!(ends <= drops && drops <= 1);
            }
            ends += i32::from(choice.let_go().is_some());
            prop_assert_eq!(ends, drops);
        }
    }
}
