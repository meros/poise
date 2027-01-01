//! Which programs are started ahead of time, when the next one is, and which window is whose.
//!
//! Pure: names no Wayland type.
//!
//! Times are milliseconds of the engine's clock. Whoever calls starts and ends the programs, and says
//! whether one still runs.

use poise_shell::Place;
use poise_types::SurfaceId;
use tracing::{info, warn};

/// The next one starts so long after a window opened, to leave the processor to that window.
const NEXT_AFTER_MS: u64 = 1_000;

/// At the start of a session the other programs go first.
const FIRST_AFTER_MS: u64 = 2_000;

/// A program that ends sooner than this without being used is not started again.
const LEAST_LIFE_MS: u64 = 10_000;

/// One program that is kept ready.
#[derive(Debug, Default)]
struct Kept {
    command: String,
    start_at: Option<u64>,
    started_at: u64,
    pid: Option<i32>,
    /// Its window, once that has something to show.
    surface: Option<SurfaceId>,
}

#[derive(Debug, Default)]
pub(super) struct Ready {
    /// Programs may start: the startup commands have run.
    on: bool,
    kept: Vec<Kept>,
    /// Windows whose command ran, and where they open.
    opening: Vec<(SurfaceId, Option<Place>)>,
}

/// A program that is not kept ready any more.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Gone {
    pub(super) surface: Option<SurfaceId>,
    pub(super) pid: Option<i32>,
}

/// A program that is to start now. [`Ready::started`] takes it back.
#[derive(Debug)]
pub(super) struct Due {
    at: usize,
    pub(super) command: String,
}

impl Ready {
    /// The commands are now `commands`. One that is named twice has two windows. Gives those that no
    /// command names any more.
    pub(super) fn set(&mut self, commands: &[String], now: u64) -> Vec<Gone> {
        let mut old = std::mem::take(&mut self.kept);
        for command in commands {
            let known = old.iter().position(|k| k.command == *command);
            let kept = known.map_or_else(
                || Kept {
                    command: command.clone(),
                    start_at: self.on.then_some(now),
                    ..Kept::default()
                },
                |at| old.remove(at),
            );
            self.kept.push(kept);
        }
        let gone = old.into_iter().map(|k| Gone {
            surface: k.surface,
            pid: k.pid,
        });
        gone.collect()
    }

    /// The session has started, so the programs may.
    pub(super) fn begin(&mut self, now: u64) {
        self.on = true;
        for kept in self.kept.iter_mut().filter(|k| k.pid.is_none()) {
            kept.start_at = Some(now + FIRST_AFTER_MS);
        }
    }

    /// What the next Poise of a live switch must know: each command and its process.
    pub(super) fn told(&self) -> Vec<(String, i32)> {
        let kept = self.kept.iter();
        kept.filter_map(|k| Some((k.command.clone(), k.pid?)))
            .collect()
    }

    /// The last Poise told this. Gives the processes that no command stands for.
    pub(super) fn restore(&mut self, told: Vec<(String, i32)>, now: u64) -> Vec<i32> {
        let mut unknown = Vec::new();
        for (command, pid) in told {
            let mut waiting = self.kept.iter_mut();
            let Some(kept) = waiting.find(|k| k.command == command && k.pid.is_none()) else {
                unknown.push(pid);
                continue;
            };
            kept.pid = Some(pid);
            kept.start_at = None;
            kept.started_at = now;
        }
        unknown
    }

    /// When the next program is to start.
    pub(super) fn next(&self) -> Option<u64> {
        self.kept.iter().filter_map(|k| k.start_at).min()
    }

    /// A program that is to start by `now`. Each is given once.
    pub(super) fn due(&mut self, now: u64) -> Option<Due> {
        let mut all = self.kept.iter_mut().enumerate();
        let (at, kept) = all.find(|(_, k)| k.start_at.is_some_and(|due| due <= now))?;
        kept.start_at = None;
        kept.started_at = now;
        Some(Due {
            at,
            command: kept.command.clone(),
        })
    }

    /// `due` is the process `pid`. `None`: it did not start.
    pub(super) fn started(&mut self, due: &Due, pid: Option<i32>) {
        if let Some(kept) = self.kept.get_mut(due.at) {
            kept.pid = pid;
        }
    }

    /// `command` runs: whether a window that is ready opens for it, at `place`.
    pub(super) fn open(
        &mut self,
        command: &str,
        place: Option<&Place>,
        now: u64,
        can_open: impl Fn(SurfaceId) -> bool,
        runs: impl Fn(i32) -> bool,
    ) -> bool {
        let next = now + NEXT_AFTER_MS;
        let command = command.trim();
        for kept in self.kept.iter_mut().filter(|k| k.command == command) {
            if let Some(surface) = kept.surface.take_if(|s| can_open(*s)) {
                info!(command, "opening the window that is ready");
                kept.pid = None;
                kept.start_at = Some(next);
                self.opening.push((surface, place.cloned()));
                return true;
            }
            // It ended before it had a window.
            if kept.pid.is_some_and(|pid| !runs(pid)) {
                kept.pid = None;
                kept.start_at = Some(next);
            }
        }
        false
    }

    /// The windows whose command ran since the last call, and where.
    pub(super) fn take_opening(&mut self) -> Vec<(SurfaceId, Option<Place>)> {
        std::mem::take(&mut self.opening)
    }

    /// Whether `surface`, which has a picture and would map now, is one to keep ready. `family`: its
    /// process, the one that started that, and so on. Only the first window of a program is.
    pub(super) fn keeps(&mut self, surface: SurfaceId, family: impl Iterator<Item = i32>) -> bool {
        if self.kept.is_empty() {
            return false;
        }
        if self.kept.iter().any(|k| k.surface == Some(surface)) {
            return true;
        }
        for pid in family {
            let Some(kept) = self.kept.iter_mut().find(|k| k.pid == Some(pid)) else {
                continue;
            };
            if kept.surface.is_some() {
                return false;
            }
            info!(command = %kept.command, "a window is ready");
            kept.surface = Some(surface);
            return true;
        }
        false
    }

    /// The window `surface` is gone. When it was one that is ready, another one starts.
    pub(super) fn forget(&mut self, surface: SurfaceId, now: u64) {
        let mut all = self.kept.iter_mut();
        let Some(kept) = all.find(|k| k.surface == Some(surface)) else {
            return;
        };
        kept.surface = None;
        kept.pid = None;
        if now.saturating_sub(kept.started_at) >= LEAST_LIFE_MS {
            kept.start_at = Some(now + NEXT_AFTER_MS);
        } else {
            warn!(
                command = %kept.command,
                "closed its window at once, so none is kept ready until the config is read again"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: SurfaceId = SurfaceId(5);

    fn commands(all: &[&str]) -> Vec<String> {
        all.iter().map(|&c| c.to_owned()).collect()
    }

    /// A terminal, started at 2000 as process 10, and its window.
    fn terminal() -> Ready {
        let mut ready = Ready::default();
        ready.set(&commands(&["term"]), 0);
        ready.begin(0);
        let due = ready.due(FIRST_AFTER_MS).expect("the terminal");
        ready.started(&due, Some(10));
        assert!(ready.keeps(WINDOW, [12, 11, 10].into_iter()));
        ready
    }

    fn open(ready: &mut Ready, now: u64) -> bool {
        ready.open(" term ", None, now, |_| true, |_| true)
    }

    #[test]
    fn programs_start_after_the_session_and_each_once() {
        let mut ready = Ready::default();
        ready.set(&commands(&["term", "term"]), 0);
        assert_eq!(ready.next(), None, "the session is not up");
        ready.begin(500);
        assert_eq!(ready.next(), Some(500 + FIRST_AFTER_MS));
        assert!(ready.due(FIRST_AFTER_MS).is_none());
        for pid in [10, 11] {
            let due = ready.due(500 + FIRST_AFTER_MS).expect("one of the two");
            ready.started(&due, Some(pid));
        }
        assert!(ready.due(u64::MAX).is_none());
        let told = [10, 11].map(|pid| ("term".to_owned(), pid));
        assert_eq!(ready.told(), told);
    }

    #[test]
    fn a_window_opens_for_its_command_once_and_the_next_program_starts() {
        let mut ready = terminal();
        assert!(!ready.open("term -e top", None, 5_000, |_| true, |_| true));
        assert!(!ready.open("term", None, 5_000, |_| false, |_| true));
        assert!(open(&mut ready, 5_000));
        assert_eq!(ready.next(), Some(5_000 + NEXT_AFTER_MS));
        assert!(!open(&mut ready, 5_000), "that window is taken");
        let opening = ready.take_opening();
        assert_eq!(opening.len(), 1);
        assert_eq!(opening[0].0, WINDOW);
        assert!(ready.take_opening().is_empty());
    }

    #[test]
    fn a_program_that_ended_before_its_window_is_replaced() {
        let mut ready = Ready::default();
        ready.set(&commands(&["term"]), 0);
        ready.begin(0);
        let due = ready.due(FIRST_AFTER_MS).expect("the terminal");
        ready.started(&due, Some(10));
        assert!(!ready.open("term", None, 3_000, |_| true, |_| true));
        assert_eq!(ready.next(), None, "it still runs");
        assert!(!ready.open("term", None, 3_000, |_| true, |_| false));
        assert_eq!(ready.next(), Some(3_000 + NEXT_AFTER_MS));
    }

    #[test]
    fn only_the_first_window_of_a_program_is_kept() {
        let mut ready = terminal();
        assert!(ready.keeps(WINDOW, std::iter::empty()), "known by now");
        assert!(!ready.keeps(SurfaceId(6), [10].into_iter()), "its second");
        assert!(!ready.keeps(SurfaceId(7), [30].into_iter()), "another's");
    }

    #[test]
    fn a_program_that_closes_its_window_at_once_is_left_alone() {
        for (lived, next) in [
            (LEAST_LIFE_MS - 1, None),
            (
                LEAST_LIFE_MS,
                Some(FIRST_AFTER_MS + LEAST_LIFE_MS + NEXT_AFTER_MS),
            ),
        ] {
            let mut ready = terminal();
            ready.forget(SurfaceId(6), 0);
            assert!(ready.keeps(WINDOW, std::iter::empty()), "not its window");
            ready.forget(WINDOW, FIRST_AFTER_MS + lived);
            assert_eq!(ready.next(), next, "after {lived} ms");
        }
    }

    #[test]
    fn a_new_config_keeps_what_it_still_names() {
        let mut ready = terminal();
        assert!(ready.set(&commands(&["mail", "term"]), 9_000).is_empty());
        assert_eq!(ready.next(), Some(9_000), "the new one, at once");
        let gone = Gone {
            surface: Some(WINDOW),
            pid: Some(10),
        };
        assert_eq!(ready.set(&commands(&["mail"]), 9_000), [gone]);
    }

    #[test]
    fn the_next_poise_takes_the_programs_over() {
        let told = terminal().told();
        let mut next = Ready::default();
        next.set(&commands(&["term", "mail"]), 0);
        let more = [told, vec![("term".to_owned(), 11)]].concat();
        assert_eq!(next.restore(more, 100), [11], "one too many");
        next.begin(100);
        let due = next.due(u64::MAX).expect("the one that did not run");
        assert_eq!(due.command, "mail");
        assert!(next.due(u64::MAX).is_none());
        assert!(next.keeps(WINDOW, [10].into_iter()));
    }
}
