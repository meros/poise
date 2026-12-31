//! What happens while a case runs: the steps, and each message. The window reads it as it grows.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::client::Way;

/// More lines than this are of no use to anybody. The oldest go first.
const MOST_LINES: usize = 2000;

/// A message that was sent or came.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub way: Way,
    /// The connection: "app", "other app", "D-Bus".
    pub who: &'static str,
    /// `interface.message`
    pub what: String,
    /// The arguments of the last one, if there were several.
    pub args: String,
    /// The same message so many times in a row, such as the motion of a pointer.
    pub times: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Passed,
    Failed,
    /// Something worth knowing that is neither right nor wrong.
    Note,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub mark: Mark,
    pub text: String,
}

#[derive(Debug, Default)]
pub struct Happened {
    pub steps: Vec<Step>,
    pub lines: Vec<Line>,
    /// What the person is asked to do now.
    pub ask: Option<String>,
    /// Goes up with each change.
    pub revision: u64,
}

/// Shared between the thread of a case and whoever watches it.
#[derive(Debug, Clone, Default)]
pub struct Record(Arc<Mutex<Happened>>);

impl Record {
    /// Read it. Hold it for a short time: the case waits.
    pub fn read(&self) -> MutexGuard<'_, Happened> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> MutexGuard<'_, Happened> {
        let mut happened = self.read();
        happened.revision += 1;
        happened
    }

    pub fn step(&self, mark: Mark, text: impl Into<String>) {
        let text = text.into();
        self.write().steps.push(Step { mark, text });
    }

    pub fn ask(&self, what: Option<&str>) {
        self.write().ask = what.map(str::to_owned);
    }

    pub fn line(&self, way: Way, who: &'static str, what: &str, args: &str) {
        if is_noise(what) {
            return;
        }
        let mut happened = self.write();
        // A pointer sends `motion`, `relative_motion` and `frame` in turns: look back three lines.
        let last = happened.lines.iter_mut().rev().take(3);
        let same = last
            .into_iter()
            .find(|l| l.way == way && l.who == who && l.what == what && repeats(what));
        if let Some(line) = same {
            line.times += 1;
            args.clone_into(&mut line.args);
            return;
        }
        if happened.lines.len() >= MOST_LINES {
            happened.lines.drain(..MOST_LINES / 4);
        }
        happened.lines.push(Line {
            way,
            who,
            what: what.to_owned(),
            args: args.to_owned(),
            times: 1,
        });
    }
}

/// Bookkeeping of every connection, which says nothing about a case.
fn is_noise(what: &str) -> bool {
    let (interface, _) = what.split_once('.').unwrap_or((what, ""));
    matches!(
        interface,
        "wl_registry" | "wl_shm" | "wl_shm_pool" | "wl_buffer" | "wl_callback" | "wl_compositor"
    ) || matches!(
        what,
        "wl_display.sync" | "wl_display.get_registry" | "wl_display.delete_id"
    )
}

/// Messages that come by the dozen.
fn repeats(what: &str) -> bool {
    let (_, message) = what.split_once('.').unwrap_or(("", what));
    matches!(
        message,
        "motion"
            | "relative_motion"
            | "frame"
            | "pressure"
            | "tilt"
            | "distance"
            | "attach"
            | "commit"
            | "damage_buffer"
            | "update"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn motion_takes_one_line_and_noise_none() {
        let record = Record::default();
        for x in ["1", "2", "3"] {
            record.line(Way::Came, "app", "wl_pointer.motion", x);
            record.line(Way::Came, "app", "wl_pointer.frame", "");
        }
        record.line(Way::Came, "app", "wl_registry.global", "1, \"wl_shm\", 1");
        record.line(Way::Came, "app", "wl_pointer.leave", "7");
        let happened = record.read();
        let seen: Vec<_> = happened
            .lines
            .iter()
            .map(|l| (&*l.what, &*l.args, l.times))
            .collect();
        let expected = [
            ("wl_pointer.motion", "3", 3),
            ("wl_pointer.frame", "", 3),
            ("wl_pointer.leave", "7", 1),
        ];
        assert_eq!(seen, expected);
    }
}
