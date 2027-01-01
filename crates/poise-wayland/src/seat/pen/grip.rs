//! Pure: names no Wayland type.
//!
//! Whom a pen is over, and what of it is held there.
//!
//! An app hears of a press only while the pen is over it, and each thing once: what is down comes up
//! before the pen goes away, and what was pressed elsewhere is not let go here.

/// What can be down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PenPart {
    /// The tip, or the eraser.
    Tip,
    /// A button on its side, by the kernel's code.
    Button(u32),
}

/// What is said to the one that the pen is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Word {
    Near,
    Down(PenPart),
    Up(PenPart),
    Away,
}

/// `O` is whom a pen can be over.
#[derive(Debug)]
pub(super) struct Grip<O> {
    over: Option<O>,
    tip: bool,
    buttons: Vec<u32>,
}

impl<O> Default for Grip<O> {
    fn default() -> Self {
        Self {
            over: None,
            tip: false,
            buttons: Vec::new(),
        }
    }
}

impl<O> Grip<O> {
    pub(super) const fn over(&self) -> Option<&O> {
        self.over.as_ref()
    }

    /// The pen is over somebody else now, or nobody.
    pub(super) fn go(&mut self, to: Option<O>, mut say: impl FnMut(&O, Word)) {
        if let Some(old) = self.over.take() {
            if std::mem::take(&mut self.tip) {
                say(&old, Word::Up(PenPart::Tip));
            }
            for button in self.buttons.drain(..) {
                say(&old, Word::Up(PenPart::Button(button)));
            }
            say(&old, Word::Away);
        }
        if let Some(new) = &to {
            say(new, Word::Near);
        }
        self.over = to;
    }

    /// `part` went down or came up.
    pub(super) fn press(&mut self, part: PenPart, down: bool, mut say: impl FnMut(&O, Word)) {
        let Some(over) = &self.over else {
            return;
        };
        let was_down = match part {
            PenPart::Tip => std::mem::replace(&mut self.tip, down),
            PenPart::Button(code) => match self.buttons.iter().position(|b| *b == code) {
                Some(at) => {
                    if !down {
                        self.buttons.remove(at);
                    }
                    true
                }
                None => {
                    if down {
                        self.buttons.push(code);
                    }
                    false
                }
            },
        };
        match (was_down, down) {
            (false, true) => say(over, Word::Down(part)),
            (true, false) => say(over, Word::Up(part)),
            _ => {}
        }
    }

    /// Whom it is over cannot hear any more.
    pub(super) fn forget(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use proptest::prelude::*;

    use super::*;

    #[derive(Debug, Clone, Copy)]
    enum Act {
        Go(Option<u8>),
        Press(PenPart, bool),
        Dies,
    }

    fn act() -> impl Strategy<Value = Act> {
        let part = prop_oneof![Just(PenPart::Tip), (0..3_u32).prop_map(PenPart::Button)];
        prop_oneof![
            3 => proptest::option::of(0..3_u8).prop_map(Act::Go),
            5 => (part, any::<bool>()).prop_map(|(part, down)| Act::Press(part, down)),
            1 => Just(Act::Dies),
        ]
    }

    proptest! {
        /// Whatever pens and apps do, each app hears a story that makes sense: near, things that go down
        /// and come up again, and away with nothing held.
        #[test]
        fn each_near_has_one_away_and_nothing_stays_held(acts in prop::collection::vec(act(), 0..60)) {
            let mut grip = Grip::default();
            // Who has the pen, and what is down there, by what they were told.
            let mut told: BTreeMap<u8, BTreeSet<String>> = BTreeMap::new();
            let hear = |told: &mut BTreeMap<u8, BTreeSet<String>>, who: u8, word| {
                match word {
                    Word::Near => assert!(told.insert(who, BTreeSet::new()).is_none(), "near twice"),
                    Word::Away => assert_eq!(told.remove(&who), Some(BTreeSet::new()), "held or not near"),
                    Word::Down(part) => {
                        let new = told.get_mut(&who).expect("near").insert(format!("{part:?}"));
                        assert!(new, "down twice");
                    }
                    Word::Up(part) => {
                        let was = told.get_mut(&who).expect("near").remove(&format!("{part:?}"));
                        assert!(was, "up without down");
                    }
                }
                assert!(told.len() <= 1, "two have the pen");
            };
            for act in acts {
                match act {
                    Act::Go(to) => grip.go(to, |who, word| hear(&mut told, *who, word)),
                    Act::Press(part, down) => grip.press(part, down, |who, word| hear(&mut told, *who, word)),
                    Act::Dies => {
                        grip.forget();
                        told.clear();
                    }
                }
                prop_assert_eq!(grip.over().copied(), told.keys().next().copied());
            }
            grip.go(None, |who, word| hear(&mut told, *who, word));
            prop_assert!(told.is_empty());
        }
    }
}
