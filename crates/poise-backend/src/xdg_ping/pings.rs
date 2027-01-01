//! Which apps were asked whether they still answer, and which of them did not in time.
//!
//! Pure: names no Wayland type.
//!
//! One question is open for an app at a time. `C` says which app, and `T` is the alarm that was set for
//! its answer: whoever gets one back from here turns it off.

use std::collections::HashMap;
use std::hash::Hash;
use std::time::{Duration, Instant};

use poise_types::WindowId;

/// A question to an app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Ping<T> {
    pub(crate) sent: Instant,
    /// The window that the user dealt with.
    pub(crate) window: WindowId,
    /// `None`: it has gone off, or could not be set.
    pub(crate) alarm: Option<T>,
}

#[derive(Debug)]
struct Open<T> {
    ping: Ping<T>,
    late: bool,
}

/// An app answered.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Answer<T> {
    pub(crate) window: WindowId,
    pub(crate) alarm: Option<T>,
    /// How long it was silent, when it counted as not responding.
    pub(crate) was_silent: Option<Duration>,
}

/// The open questions, and how many there were.
#[derive(Debug)]
pub(crate) struct Pings<C, T> {
    open: HashMap<C, Open<T>>,
    sent: u64,
    answered: u64,
}

impl<C, T> Default for Pings<C, T> {
    fn default() -> Self {
        Self {
            open: HashMap::new(),
            sent: 0,
            answered: 0,
        }
    }
}

impl<C: Eq + Hash, T: Copy> Pings<C, T> {
    /// Whether a question to `app` is open. It gets no second one.
    pub(crate) fn is_open(&self, app: &C) -> bool {
        self.open.contains_key(app)
    }

    /// `app` was asked.
    pub(crate) fn sent(&mut self, app: C, ping: Ping<T>) {
        self.sent += 1;
        self.open.insert(app, Open { ping, late: false });
    }

    /// `app` answered. `None`: nobody had asked.
    pub(crate) fn answered(&mut self, app: &C, now: Instant) -> Option<Answer<T>> {
        let Open { ping, late } = self.open.remove(app)?;
        self.answered += 1;
        Some(Answer {
            window: ping.window,
            alarm: ping.alarm,
            was_silent: late.then(|| now.saturating_duration_since(ping.sent)),
        })
    }

    /// The alarm for `app` went off: from now on it does not respond. Gives what it was asked.
    pub(crate) fn rang(&mut self, app: &C) -> Option<Ping<T>> {
        let open = self.open.get_mut(app)?;
        open.ping.alarm = None;
        open.late = true;
        Some(open.ping)
    }

    /// Forgets the apps that are not `there` any more. Gives their alarms.
    pub(crate) fn keep(&mut self, there: impl Fn(&C) -> bool) -> Vec<T> {
        let mut alarms = Vec::new();
        self.open.retain(|app, open| {
            let stays = there(app);
            if !stays {
                alarms.extend(open.ping.alarm);
            }
            stays
        });
        alarms
    }

    /// The apps that do not respond, and since when.
    pub(crate) fn silent(&self) -> impl Iterator<Item = (&C, Instant)> {
        let late = self.open.iter().filter(|(_, open)| open.late);
        late.map(|(app, open)| (app, open.ping.sent))
    }

    pub(crate) fn counts(&self) -> Counts {
        let alarms = self.open.values().filter(|open| open.ping.alarm.is_some());
        Counts {
            sent: self.sent,
            answered: self.answered,
            open: self.open.len(),
            alarms: alarms.count(),
        }
    }
}

/// For the dump.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Counts {
    pub(crate) sent: u64,
    pub(crate) answered: u64,
    pub(crate) open: usize,
    pub(crate) alarms: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    const LATE: Duration = Duration::from_secs(5);

    fn ask(pings: &mut Pings<&'static str, u8>, app: &'static str, alarm: u8) -> Instant {
        let sent = Instant::now();
        let ping = Ping {
            sent,
            window: WindowId(u64::from(alarm)),
            alarm: Some(alarm),
        };
        pings.sent(app, ping);
        sent
    }

    #[test]
    fn an_answer_in_time_leaves_nothing_behind() {
        let mut pings = Pings::default();
        let sent = ask(&mut pings, "editor", 1);
        assert!(pings.is_open(&"editor") && !pings.is_open(&"player"));
        let answer = pings.answered(&"editor", sent + LATE);
        let expected = Answer {
            window: WindowId(1),
            alarm: Some(1),
            was_silent: None,
        };
        assert_eq!(answer, Some(expected));
        assert_eq!(pings.answered(&"editor", sent), None, "it says it again");
        let counts = Counts {
            sent: 1,
            answered: 1,
            open: 0,
            alarms: 0,
        };
        assert_eq!(pings.counts(), counts);
    }

    #[test]
    fn a_silent_app_is_one_until_it_answers() {
        let mut pings = Pings::default();
        let sent = ask(&mut pings, "editor", 1);
        ask(&mut pings, "player", 2);
        assert_eq!(pings.silent().count(), 0);
        let ping = pings.rang(&"editor").expect("it was asked");
        assert_eq!((ping.window, ping.sent), (WindowId(1), sent));
        assert_eq!(pings.silent().collect::<Vec<_>>(), [(&"editor", sent)]);
        assert!(pings.is_open(&"editor"), "it is not asked again");
        assert_eq!(pings.counts().alarms, 1, "the other one's");

        let answer = pings.answered(&"editor", sent + LATE).expect("at last");
        assert_eq!((answer.alarm, answer.was_silent), (None, Some(LATE)));
        assert_eq!(pings.silent().count(), 0);
        assert_eq!(pings.rang(&"editor"), None);
    }

    #[test]
    fn an_app_that_goes_takes_its_question_along() {
        let mut pings = Pings::default();
        for (app, alarm) in [("editor", 1), ("player", 2), ("mail", 3)] {
            ask(&mut pings, app, alarm);
        }
        pings.rang(&"player");
        assert_eq!(pings.keep(|app| *app == "mail"), [1], "the other rang");
        assert_eq!(pings.silent().count(), 0);
        assert!(pings.is_open(&"mail") && !pings.is_open(&"editor"));
    }
}
