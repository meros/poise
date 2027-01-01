//! What a window, a menu or a panel was told, what its app answered, and what it draws.
//!
//! ```text
//!   plan ──► send ──► (the app) ──► ack ──► commit
//!   next     sent                   acked   drawn
//! ```
//!
//! An app answers each configure or only the last one, and nobody waits here: a new state can go out
//! whatever is open.

use std::collections::VecDeque;

use crate::Serial;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Configures<T> {
    /// What the next configure says, if that was set since the last one.
    next: Option<T>,
    /// Told and not answered, the oldest first.
    sent: VecDeque<(Serial, T)>,
    /// Answered, and no picture came with it yet, the oldest first.
    acked: VecDeque<(Serial, T)>,
    /// What the picture that shows was made for.
    drawn: (Option<Serial>, T),
    /// The first configure went out. An app that hides its window starts over.
    started: bool,
}

impl<T: Default> Default for Configures<T> {
    fn default() -> Self {
        Self {
            next: None,
            sent: VecDeque::new(),
            acked: VecDeque::new(),
            drawn: (None, T::default()),
            started: false,
        }
    }
}

/// A configure on its way to the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sent<T> {
    pub(crate) state: T,
    /// What the app was told before. `None`: this is its first.
    pub(crate) before: Option<T>,
}

impl<T: Clone + PartialEq> Configures<T> {
    /// The newest that the app was told. `None`: nothing yet.
    pub(crate) fn told(&self) -> Option<&T> {
        let drawn = self.drawn.0.map(|_| &self.drawn.1);
        let open = self.sent.back().or_else(|| self.acked.back());
        open.map(|(_, state)| state).or(drawn)
    }

    /// What the next configure says.
    pub(crate) fn planned(&self) -> &T {
        let told = || self.told().unwrap_or(&self.drawn.1);
        self.next.as_ref().unwrap_or_else(told)
    }

    /// The same, to change it.
    pub(crate) fn plan(&mut self) -> &mut T {
        let planned = self.planned().clone();
        self.next.insert(planned)
    }

    /// Whether the next configure says something that the app does not know.
    pub(crate) fn is_news(&self) -> bool {
        !self.started || self.told() != Some(self.planned())
    }

    /// The first configure went out.
    pub(crate) const fn started(&self) -> bool {
        self.started
    }

    /// What is planned goes out with `serial`, which has to be newer than all before it.
    pub(crate) fn send(&mut self, serial: Serial) -> Sent<T> {
        let state = self.planned().clone();
        let before = self.told().filter(|_| self.started).cloned();
        self.next = None;
        self.started = true;
        self.sent.push_back((serial, state.clone()));
        Sent { state, before }
    }

    /// The app answers `serial`, and with it all that came before. `false`: it was not told that, or
    /// has answered it already.
    pub(crate) fn ack(&mut self, serial: Serial) -> bool {
        let Some(at) = self.sent.iter().position(|(s, _)| *s == serial) else {
            return false;
        };
        self.acked.extend(self.sent.drain(..=at).last());
        true
    }

    /// A picture shows that was made for `serial`, the last one that was answered before it.
    pub(crate) fn draw(&mut self, serial: Serial) {
        if let Some(at) = self.acked.iter().position(|(s, _)| *s == serial)
            && let Some((serial, state)) = self.acked.drain(..=at).last()
        {
            self.drawn = (Some(serial), state);
        }
    }

    /// What the picture that shows was made for.
    #[allow(dead_code, reason = "for windows and menus, which come next (#285)")]
    pub(crate) const fn drawn(&self) -> &T {
        &self.drawn.1
    }

    /// The picture that shows was made for the newest that the app was told.
    #[allow(dead_code, reason = "for windows and menus, which come next (#285)")]
    pub(crate) fn settled(&self) -> bool {
        self.sent.is_empty() && self.acked.is_empty()
    }

    /// The app hides what it has, and starts over with a first configure.
    #[allow(dead_code, reason = "for windows and menus, which come next (#285)")]
    pub(crate) const fn start_over(&mut self) {
        self.started = false;
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn serial(n: u32) -> Serial {
        Serial::new(n).unwrap()
    }

    fn queue(sent: &[(u32, u8)]) -> Configures<u8> {
        let mut all = Configures::default();
        for &(n, state) in sent {
            *all.plan() = state;
            all.send(serial(n));
        }
        all
    }

    #[test]
    fn the_first_one_is_always_news() {
        let mut all = Configures::<u8>::default();
        assert!(all.is_news());
        assert_eq!(all.told(), None);
        let first = Sent {
            state: 0,
            before: None,
        };
        assert_eq!(all.send(serial(1)), first);
        assert!(!all.is_news());
        *all.plan() = 0;
        assert!(!all.is_news(), "it says the same");
        *all.plan() = 5;
        assert!(all.is_news());
        assert_eq!(all.told(), Some(&0));
    }

    #[test]
    fn an_answer_is_for_all_before_it() {
        let mut all = queue(&[(1, 10), (2, 20), (3, 30)]);
        assert!(all.ack(serial(2)));
        assert!(!all.ack(serial(1)), "answered with the second");
        assert!(!all.ack(serial(2)), "answered once");
        assert!(!all.ack(serial(9)), "never told");
        assert_eq!((all.told(), all.drawn()), (Some(&30), &0));
        all.draw(serial(2));
        assert_eq!((all.told(), all.drawn()), (Some(&30), &20));
        assert!(!all.settled());
        assert!(all.ack(serial(3)));
        all.draw(serial(3));
        assert!(all.settled());
    }

    /// The picture waits for the graphics card, and the app answers the next size meanwhile.
    #[test]
    fn a_picture_shows_what_it_was_made_for() {
        let mut all = queue(&[(1, 10), (2, 20)]);
        assert!(all.ack(serial(1)));
        assert!(all.ack(serial(2)));
        all.draw(serial(1));
        assert_eq!(all.drawn(), &10);
        all.draw(serial(1));
        assert_eq!(all.drawn(), &10, "said twice");
        all.draw(serial(2));
        assert_eq!(all.drawn(), &20);
    }

    #[test]
    fn who_starts_over_gets_a_first_one_with_what_it_knew() {
        let mut all = queue(&[(1, 10)]);
        all.start_over();
        assert!(all.is_news());
        let first = Sent {
            state: 10,
            before: None,
        };
        assert_eq!(all.send(serial(2)), first);
        assert!(all.ack(serial(1)), "an answer that was on its way");
    }

    #[derive(Debug, Clone)]
    enum Step {
        Plan(u8),
        Send,
        /// One of those that are open.
        Ack(usize),
        /// One of those that were answered.
        Draw(usize),
        StartOver,
    }

    fn steps() -> impl Strategy<Value = Vec<Step>> {
        let step = prop_oneof![
            (0..4u8).prop_map(Step::Plan),
            Just(Step::Send),
            (0..5usize).prop_map(Step::Ack),
            (0..5usize).prop_map(Step::Draw),
            Just(Step::StartOver),
        ];
        prop::collection::vec(step, 0..40)
    }

    proptest! {
        /// Whatever happened, the answer to the newest one settles everything: nobody waits for an
        /// answer that cannot come.
        #[test]
        fn one_answer_settles_it(steps in steps()) {
            let mut all = Configures::<u8>::default();
            let mut last = 0;
            for step in steps {
                match step {
                    Step::Plan(state) => *all.plan() = state,
                    Step::Send => {
                        last += 1;
                        let said = all.send(serial(last)).state;
                        prop_assert_eq!(all.told(), Some(&said));
                        prop_assert!(!all.is_news());
                    }
                    Step::Ack(n) => {
                        if let Some(open) = all.sent.get(n).map(|(s, _)| *s) {
                            prop_assert!(all.ack(open));
                        }
                    }
                    Step::Draw(n) => {
                        if let Some((done, state)) = all.acked.get(n).cloned() {
                            all.draw(done);
                            prop_assert_eq!(all.drawn(), &state);
                        }
                    }
                    Step::StartOver => all.start_over(),
                }
                let serials: Vec<_> = all.acked.iter().chain(&all.sent).map(|(s, _)| s.raw()).collect();
                prop_assert!(serials.is_sorted());
            }
            *all.plan() = 9;
            last += 1;
            all.send(serial(last));
            prop_assert!(all.ack(serial(last)));
            all.draw(serial(last));
            prop_assert!(all.settled());
            prop_assert_eq!((all.told(), all.drawn()), (Some(&9), &9));
        }
    }
}
