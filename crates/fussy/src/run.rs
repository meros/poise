//! Runs a case and says how it ended.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use serde_json::{Value, json};

use crate::case::{Case, Stop};
use crate::client::Way;
use crate::offers::{Found, Offers};
use crate::record::{Mark, Record};
use crate::stage::{Options, Stage};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Passed,
    Failed,
    NotOffered,
    NeedsPerson,
    Cancelled,
}

impl Verdict {
    /// For JSON.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::NotOffered => "not-offered",
            Self::NeedsPerson => "needs-person",
            Self::Cancelled => "cancelled",
        }
    }

    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Passed => "Passed",
            Self::Failed => "Failed",
            Self::NotOffered => "Not offered",
            Self::NeedsPerson => "Needs a person",
            Self::Cancelled => "Stopped",
        }
    }
}

/// How a case ended.
pub struct Report {
    pub case: &'static Case,
    pub verdict: Verdict,
    /// Why it did not pass, in a sentence.
    pub why: Option<String>,
    pub found: Vec<Found>,
    pub record: Record,
    pub took_ms: u64,
}

/// Run one case to its end, in this thread. Its windows are gone when this returns.
#[must_use]
pub fn run(
    case: &'static Case,
    offers: &Offers,
    options: &Options,
    record: Record,
    cancel: Arc<AtomicBool>,
) -> Report {
    let start = Instant::now();
    let (verdict, why) = if let Some(missing) = offers.missing(case) {
        (Verdict::NotOffered, Some(missing))
    } else {
        let mut stage = Stage::new(options.clone(), record.clone(), cancel);
        // The client panics on what would break a real library, such as an event for an object that
        // the app has never seen. That is an answer too.
        match catch_unwind(AssertUnwindSafe(|| (case.run)(&mut stage))) {
            Ok(Ok(())) => (Verdict::Passed, None),
            Ok(Err(Stop::Failed(why))) => (Verdict::Failed, Some(why)),
            Ok(Err(Stop::NeedsPerson(what))) => (Verdict::NeedsPerson, Some(what)),
            Ok(Err(Stop::NotOffered(what))) => (Verdict::NotOffered, Some(what)),
            Ok(Err(Stop::Cancelled)) => (Verdict::Cancelled, None),
            Err(panic) => {
                let why = format!("An app would crash on this: {}", message(&*panic));
                (Verdict::Failed, Some(why))
            }
        }
    };
    record.ask(None);
    Report {
        case,
        verdict,
        why,
        found: offers.of(case),
        record,
        took_ms: start.elapsed().as_millis() as u64,
    }
}

fn message(panic: &(dyn Any + Send)) -> String {
    let text = panic.downcast_ref::<String>().cloned();
    text.or_else(|| panic.downcast_ref::<&str>().map(|s| (*s).to_owned()))
        .unwrap_or_else(|| "no message".into())
}

impl Report {
    #[must_use]
    pub fn to_json(&self) -> Value {
        let happened = self.record.read();
        let steps: Vec<_> = happened
            .steps
            .iter()
            .map(|s| {
                let mark = match s.mark {
                    Mark::Passed => "passed",
                    Mark::Failed => "failed",
                    Mark::Note => "note",
                };
                json!({ "mark": mark, "text": s.text })
            })
            .collect();
        let lines = happened.lines.iter().map(|l| {
            let way = if l.way == Way::Sent { "sent" } else { "came" };
            json!({ "way": way, "who": l.who, "what": l.what, "args": l.args, "times": l.times })
        });
        let needs = self
            .found
            .iter()
            .map(|f| json!({ "name": f.need.name(), "version": f.version, "enough": f.enough() }));
        json!({
            "name": self.case.name,
            "group": self.case.group.name(),
            "verdict": self.verdict.name(),
            "why": self.why,
            "ms": self.took_ms,
            "needs": needs.collect::<Vec<_>>(),
            "steps": steps,
            "messages": lines.collect::<Vec<_>>(),
        })
    }
}

/// The exit code for all these ends together (`docs/internals/FUSSY.md`).
#[must_use]
pub fn exit_code(verdicts: &[Verdict]) -> u8 {
    let any = |v| verdicts.contains(&v);
    if any(Verdict::Failed) || any(Verdict::Cancelled) {
        1
    } else if any(Verdict::NeedsPerson) {
        3
    } else if any(Verdict::Passed) {
        0
    } else {
        4
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Verdict::{Failed, NeedsPerson, NotOffered, Passed};

    #[test]
    fn the_exit_code_names_the_worst_end() {
        assert_eq!(exit_code(&[Passed, NotOffered]), 0);
        assert_eq!(exit_code(&[Passed, NeedsPerson, Failed]), 1);
        assert_eq!(exit_code(&[Passed, NeedsPerson, NotOffered]), 3);
        assert_eq!(exit_code(&[NotOffered]), 4);
        assert_eq!(exit_code(&[]), 4);
    }
}
