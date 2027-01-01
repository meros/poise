//! Which program got a picture of which window, and the private windows that closed a moment ago.
//!
//! Pure: names no Wayland type.
//!
//! Times are milliseconds of the engine's clock.

use std::collections::{HashMap, HashSet};

use poise_types::{Privacy, WindowId};

/// A window that closed this long ago is on no picture any more: its fade is over, and panels have
/// drawn again without it.
const CLOSED_MS: u64 = 3_000;

#[derive(Debug, Default)]
pub(crate) struct Pictures {
    /// By process, the windows whose pictures it got.
    got: HashMap<i32, HashSet<WindowId>>,
    closed: Vec<Closed>,
}

#[derive(Debug)]
struct Closed {
    window: WindowId,
    privacy: Privacy,
    at: u64,
}

impl Pictures {
    /// The program `pid` got pictures of `windows`.
    pub(super) fn gave(&mut self, pid: i32, windows: impl IntoIterator<Item = WindowId>) {
        let mut windows = windows.into_iter().peekable();
        if windows.peek().is_some() {
            self.got.entry(pid).or_default().extend(windows);
        }
    }

    /// Whether the program `pid` got a picture of one of `windows`.
    pub(super) fn has_one_of(&self, pid: i32, windows: &[WindowId]) -> bool {
        let got = self.got.get(&pid);
        got.is_some_and(|got| windows.iter().any(|w| got.contains(w)))
    }

    /// `window` closes: what is still drawn of it stays as private as it was.
    pub(super) fn closes(&mut self, window: WindowId, privacy: Privacy, now: u64) {
        if privacy.is_private() && !self.is_closed(window) {
            self.closed.push(Closed {
                window,
                privacy,
                at: now,
            });
        }
    }

    fn is_closed(&self, window: WindowId) -> bool {
        self.closed.iter().any(|c| c.window == window)
    }

    /// The private windows that closed and may still be seen.
    pub(super) fn closed(&self) -> impl Iterator<Item = (WindowId, Privacy)> {
        self.closed.iter().map(|c| (c.window, c.privacy))
    }

    /// Lets go of what closed long ago.
    pub(super) fn forget(&mut self, now: u64, is_open: impl Fn(WindowId) -> bool) {
        self.closed.retain(|c| now.saturating_sub(c.at) < CLOSED_MS);
        let closed = &self.closed;
        self.got.retain(|_, windows| {
            windows.retain(|w| is_open(*w) || closed.iter().any(|c| c.window == *w));
            !windows.is_empty()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PANEL: i32 = 7;
    const BANK: WindowId = WindowId(1);
    const MAIL: WindowId = WindowId(2);

    #[test]
    fn a_program_has_what_it_got_and_no_other() {
        let mut pictures = Pictures::default();
        pictures.gave(PANEL, [BANK]);
        pictures.gave(8, []);
        assert!(pictures.has_one_of(PANEL, &[MAIL, BANK]));
        assert!(!pictures.has_one_of(PANEL, &[MAIL]));
        assert!(!pictures.has_one_of(8, &[BANK]) && !pictures.has_one_of(PANEL, &[]));
    }

    #[test]
    fn a_window_that_closed_stays_private_until_nothing_shows_it() {
        let mut pictures = Pictures::default();
        pictures.gave(PANEL, [BANK, MAIL]);
        pictures.closes(BANK, Privacy::Always, 1_000);
        // It is told twice, and is no longer in the plan the second time.
        pictures.closes(BANK, Privacy::On, 2_000);
        pictures.closes(MAIL, Privacy::Off, 1_000);
        let closed = |p: &Pictures| p.closed().collect::<Vec<_>>();
        assert_eq!(closed(&pictures), [(BANK, Privacy::Always)]);

        pictures.forget(999 + CLOSED_MS, |_| false);
        assert!(pictures.has_one_of(PANEL, &[BANK]), "a panel may show it");
        assert!(!pictures.has_one_of(PANEL, &[MAIL]), "it was not private");
        pictures.forget(1_000 + CLOSED_MS, |_| false);
        assert!(closed(&pictures).is_empty());
        assert!(!pictures.has_one_of(PANEL, &[BANK]));
    }

    #[test]
    fn an_open_window_is_never_forgotten() {
        let mut pictures = Pictures::default();
        pictures.gave(PANEL, [BANK, MAIL]);
        pictures.forget(u64::MAX, |w| w == MAIL);
        assert!(pictures.has_one_of(PANEL, &[MAIL]) && !pictures.has_one_of(PANEL, &[BANK]));
    }
}
