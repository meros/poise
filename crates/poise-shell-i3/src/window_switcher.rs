//! The window switcher (`poise_window_switcher`): back to the windows used last.
//!
//! It follows the rules of the [workspace switcher](crate::switcher), and shares what tells that the
//! user let go ([`Held`]): a step focuses nothing, letting go of the modifier goes to the picked
//! window, and Escape goes nowhere.
//!
//! A tap shows nothing. The row ([`crate::window_row`]) shows after [`SHOWS_AFTER_MS`], or with the
//! second step. Until then the pointer works as always, but it moves no focus, and a press of a
//! button gives the switcher up. Once the row shows, the pointer is the row's.
//!
//! With `stay` nobody has to hold a key: the row shows at once and ends with Enter, Escape or a click.
//!
//! While it is up no window has the keyboard. Otherwise the app that the user leaves would hear
//! Alt go down and up with nothing in between, which opens the menu bar in many.
//!
//! The window manager has the order ([`poise_wm::recent`]).

use poise_shell::{Effect, Effects, Engine, KeyId, KeyReading, Modifiers};
use poise_types::{OutputId, WindowId};
use poise_wm::{WindowRow, WmCommand, WmState, WorkspaceId};

use crate::ShellI3;
use crate::switcher::Held;

/// Longer than a tap.
pub const SHOWS_AFTER_MS: u64 = 170;
/// The row is made ready, and nothing of it can be seen: the first copies of large windows need new
/// memory, which can take longer than a frame has, and apps that wake up draw. Most taps end sooner.
pub const READY_AFTER_MS: u64 = 110;
/// The token of the timers that make the row ready and show it.
pub(crate) const ROW_TIMER: u64 = 4;

/// What opens it, and how.
#[derive(Debug, Clone, Copy)]
pub struct Opening {
    pub held: Held,
    pub row: WindowRow,
    pub now_ms: u64,
}

/// What a key does in a row that stays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RowKey {
    Step { back: bool },
    Go,
}

#[derive(Debug, Clone)]
pub struct WindowSwitcher {
    opening: Opening,
    /// The screen that it shows on.
    output: OutputId,
    /// Only windows on this one.
    workspace: Option<WorkspaceId>,
    /// Whether the row is made ready.
    ready: bool,
    /// Whether the row shows.
    shows: bool,
    /// The window it started in. None on an empty workspace.
    start: Option<WindowId>,
    /// Those used before it, the last one first.
    back: Vec<WindowId>,
    /// How far back the picked one is. 0 is the start.
    picked: usize,
}

impl WindowSwitcher {
    /// With the last used window picked. `None` when there is no other to go to.
    #[must_use]
    pub fn open(wm: &WmState, opening: Opening) -> Option<Self> {
        let start = wm.window_in_use();
        let workspace = wm.active_workspace_id().filter(|_| opening.row.workspace);
        let back: Vec<_> = (wm.windows_used_last())
            .filter(|w| Some(*w) != start && is_on(wm, *w, workspace))
            .collect();
        (!back.is_empty()).then_some(Self {
            opening,
            output: wm.focused_output?,
            workspace,
            ready: false,
            shows: opening.row.stay,
            start,
            back,
            picked: 1,
        })
    }

    #[must_use]
    pub const fn held(&self) -> Held {
        self.opening.held
    }

    /// It needs no key that is held.
    #[must_use]
    pub const fn stays(&self) -> bool {
        self.opening.row.stay
    }

    #[must_use]
    pub const fn shows(&self) -> bool {
        self.shows
    }

    /// The row is drawn: it shows, or is made ready to.
    #[must_use]
    pub const fn draws(&self) -> bool {
        self.ready || self.shows
    }

    /// Make the row ready, or show it, when it is time. Returns whether one of them is new.
    pub fn show_when_due(&mut self, now_ms: u64) -> bool {
        let before = (self.draws(), self.shows);
        let due = |after| now_ms >= self.opening.now_ms + after;
        self.ready |= due(READY_AFTER_MS);
        self.shows |= due(SHOWS_AFTER_MS);
        before != (self.draws(), self.shows)
    }

    /// Tells one opening from the next.
    #[must_use]
    pub const fn opened_ms(&self) -> u64 {
        self.opening.now_ms
    }

    #[must_use]
    pub const fn output(&self) -> OutputId {
        self.output
    }

    /// The windows of the row from the left, and which of them is picked. `None`: it started on an
    /// empty workspace, and that is.
    #[must_use]
    pub fn row(&self) -> (Vec<WindowId>, Option<usize>) {
        let row = self.start.iter().chain(&self.back).copied().collect();
        let picked = match self.start {
            Some(_) => Some(self.picked),
            None => self.picked.checked_sub(1),
        };
        (row, picked)
    }

    #[must_use]
    pub const fn start(&self) -> Option<WindowId> {
        self.start
    }

    /// Pick `window`, which is in the row.
    pub fn pick(&mut self, window: WindowId) {
        if self.start == Some(window) {
            self.picked = 0;
        } else if let Some(at) = self.back.iter().position(|w| *w == window) {
            self.picked = at + 1;
        }
    }

    /// What a key does that no binding has. Only where the row stays: while a modifier is held, a
    /// key that is pressed may be the next shortcut already.
    pub(crate) fn key(&self, reading: &KeyReading) -> Option<RowKey> {
        let Modifiers {
            ctrl, super_key, ..
        } = reading.modifiers;
        if !self.stays() || ctrl || super_key {
            return None;
        }
        let back = reading.modifiers.shift;
        match reading.key.to_ascii_lowercase().as_str() {
            "tab" => Some(RowKey::Step { back }),
            "iso_left_tab" | "left" => Some(RowKey::Step { back: true }),
            "right" => Some(RowKey::Step { back: false }),
            "return" | "kp_enter" => Some(RowKey::Go),
            _ => None,
        }
    }

    /// One further, or `back` towards where it started. It stops at both ends. Whoever steps a
    /// second time looks for something.
    pub fn step(&mut self, back: bool) {
        self.shows = true;
        self.picked = if back {
            self.picked.saturating_sub(1)
        } else {
            (self.picked + 1).min(self.back.len())
        };
    }

    /// Where letting go goes to: nowhere from the start.
    #[must_use]
    pub fn picked(&self) -> Option<WindowId> {
        self.back.get(self.picked.checked_sub(1)?).copied()
    }

    /// Take out the windows that went or were put away. `false` when the switcher has nothing to do
    /// any more: something else moved the focus, or nothing is left to go to.
    pub fn keep_up(&mut self, wm: &WmState) -> bool {
        if !wm.outputs.contains_key(&self.output) {
            return false;
        }
        let here = wm.window_in_use();
        if here != self.start {
            let is_there = |w: &WindowId| wm.window_to_node.contains_key(w);
            let is_new = here.is_some_and(|w| !wm.windows_used_last().any(|used| used == w));
            match self.start.filter(is_there) {
                // One that opened took the focus. The user did nothing, and still goes to the
                // picked one.
                Some(before) if is_new => {
                    self.back.insert(0, before);
                    self.picked += 1;
                }
                None if is_new && self.start.is_none() => {}
                // It closed, and the focus had to go somewhere.
                None if self.start.is_some() => {}
                _ => return false,
            }
            self.start = here;
        }
        let picked = self.picked();
        let workspace = self.workspace;
        self.back
            .retain(|w| Some(*w) != here && wm.is_window_at_hand(*w) && is_on(wm, *w, workspace));
        if picked.is_some() && picked == here {
            self.picked = 0;
        } else if picked.is_some() {
            // The next one takes the place of the picked one.
            let place = self.back.iter().position(|w| Some(*w) == picked);
            self.picked = place.map_or(self.picked, |at| at + 1).min(self.back.len());
        }
        !self.back.is_empty()
    }

    /// What goes to the picked window, whatever covers it.
    #[must_use]
    pub fn target(&self, wm: &WmState) -> Option<WmCommand> {
        let node = wm.window_to_node.get(&self.picked()?)?;
        Some(WmCommand::Focus.on_container(*node))
    }
}

fn is_on(wm: &WmState, window: WindowId, workspace: Option<WorkspaceId>) -> bool {
    workspace.is_none_or(|ws| wm.window_workspace(window) == Some(ws))
}

impl ShellI3 {
    /// `poise_window_switcher` was run.
    pub(crate) fn step_window_switcher(
        &mut self,
        eng: &mut dyn Engine,
        back: bool,
        row: WindowRow,
        fx: &mut Effects,
    ) {
        if eng.world().locked() {
            return;
        }
        // What had the focus until now may count from here on.
        self.wm.see_focus(eng.now_ms());
        let source = self.binding_from.unwrap_or(KeyId::SEAT);
        let opening = Opening {
            held: Held::now(eng, source),
            row,
            now_ms: eng.now_ms(),
        };
        if (self.stage).step_window_switcher(back, Some(opening), &self.wm) {
            fx.push(Effect::Redraw);
            if !self.stage.shows_windows() {
                fx.push(Effect::Timer {
                    token: ROW_TIMER,
                    after_ms: READY_AFTER_MS,
                });
            }
        }
    }

    /// The modifier is down for longer than a tap.
    pub(crate) fn window_row_due(&mut self, now_ms: u64, fx: &mut Effects) {
        if self.stage.show_window_row(now_ms) {
            fx.push(Effect::Redraw);
            if let Some(windows) = self.stage.window_switcher().filter(|w| !w.shows()) {
                let shows_at = windows.opened_ms() + SHOWS_AFTER_MS;
                fx.push(Effect::Timer {
                    token: ROW_TIMER,
                    after_ms: shows_at.saturating_sub(now_ms),
                });
            }
        }
    }

    /// The switcher ends, and the user goes to the picked window, or nowhere.
    pub(crate) fn leave_window_switcher(
        &mut self,
        eng: &mut dyn Engine,
        go: bool,
        fx: &mut Effects,
    ) {
        // A window has the keyboard again.
        fx.push(Effect::Redraw);
        let commands = self.stage.end_window_switcher(go, &self.wm);
        if !commands.is_empty() {
            // Both count, so that the next tap returns.
            self.wm.focus_is_used(eng.now_ms());
            self.go(eng, commands, fx);
            self.wm.focus_is_used(eng.now_ms());
        }
    }

    /// After anything happened, as [`Self::check_switcher`]; and the window manager hears what has
    /// the focus.
    pub(crate) fn check_window_switcher(&mut self, eng: &mut dyn Engine, fx: &mut Effects) {
        if self.stage.window_switcher().is_some() {
            let up = self.stage.keep_window_switcher_up(&self.wm);
            let (stays, held) = up.map_or((false, None), |s| (s.stays(), Some(s.held())));
            if eng.world().locked() {
                self.leave_window_switcher(eng, false, fx);
            } else if !stays && !held.is_some_and(|held| held.is_down(eng)) {
                self.leave_window_switcher(eng, true, fx);
            }
        }
        self.wm.see_focus(eng.now_ms());
    }

    /// The user did something else, or nobody sees the screen.
    pub(crate) fn give_up_window_switcher(&mut self, fx: &mut Effects) {
        if self.stage.window_switcher().is_some() {
            self.stage.end_window_switcher(false, &self.wm);
            fx.push(Effect::Redraw);
        }
    }
}

#[cfg(test)]
mod tests {
    use poise_math::Rect;

    use super::*;

    const HELD: Opening = Opening {
        held: Held {
            source: KeyId::SEAT,
            modifiers: Modifiers {
                alt: true,
                ..Modifiers::NONE
            },
        },
        row: WindowRow {
            workspace: false,
            stay: false,
        },
        now_ms: 0,
    };

    /// `n` windows, each used after the one before it.
    fn desk(n: usize) -> (WmState, Vec<WindowId>) {
        let mut wm = WmState::new();
        wm.add_output("A", Rect::new(0.0, 0.0, 1600.0, 1000.0), 1.0);
        let open = |_| {
            let (window, _) = wm.open_window("w", "app");
            wm.focus_is_used(0);
            window
        };
        let windows = (0..n).map(open).collect();
        (wm, windows)
    }

    #[test]
    fn it_stops_at_both_ends_and_goes_nowhere_from_the_start() {
        let (wm, w) = desk(3);
        let mut s = WindowSwitcher::open(&wm, HELD).unwrap();
        assert_eq!(s.picked(), Some(w[1]));
        for _ in 0..5 {
            s.step(false);
        }
        assert_eq!(s.picked(), Some(w[0]));
        for _ in 0..5 {
            s.step(true);
        }
        assert_eq!((s.picked(), s.target(&wm)), (None, None));
        assert!(WindowSwitcher::open(&desk(1).0, HELD).is_none());
        assert!(WindowSwitcher::open(&desk(0).0, HELD).is_none());
    }

    #[test]
    fn the_next_one_takes_the_place_of_a_picked_one_that_closes() {
        let (mut wm, w) = desk(4);
        let mut s = WindowSwitcher::open(&wm, HELD).unwrap();
        s.step(false);
        assert_eq!(s.picked(), Some(w[1]));
        wm.close_window(w[2]);
        assert!(s.keep_up(&wm));
        assert_eq!(s.picked(), Some(w[1]), "it stays picked");
        wm.close_window(w[1]);
        assert!(s.keep_up(&wm));
        assert_eq!(s.picked(), Some(w[0]));
        wm.close_window(w[0]);
        assert!(!s.keep_up(&wm), "nothing is left");
    }

    #[test]
    fn it_goes_on_when_the_window_it_started_in_closes() {
        let (mut wm, w) = desk(4);
        let mut s = WindowSwitcher::open(&wm, HELD).unwrap();
        s.step(false);
        wm.close_window(w[3]);
        assert!(s.keep_up(&wm));
        assert_eq!(s.picked(), Some(w[1]));
        // The focus went to the picked one by itself: there is nowhere to go.
        let mut s = WindowSwitcher::open(&wm, HELD).unwrap();
        let here = wm.window_in_use().unwrap();
        wm.close_window(here);
        assert!(s.keep_up(&wm));
        assert_eq!((s.picked(), wm.window_in_use()), (None, Some(w[1])));
    }

    #[test]
    fn another_focus_ends_it_and_a_window_put_away_leaves() {
        let (mut wm, w) = desk(3);
        let mut s = WindowSwitcher::open(&wm, HELD).unwrap();
        let node = wm.window_to_node[&w[1]];
        wm.apply(WmCommand::MoveToScratchpad.on_container(node));
        assert!(s.keep_up(&wm));
        assert_eq!(s.picked(), Some(w[0]));
        wm.apply(WmCommand::FocusWindow(w[0]));
        assert!(!s.keep_up(&wm));
    }

    /// A window that opens takes the focus. The user did not ask for it, and still goes where they
    /// were going.
    #[test]
    fn a_window_that_opens_does_not_end_it() {
        let (mut wm, w) = desk(3);
        let mut s = WindowSwitcher::open(&wm, HELD).unwrap();
        s.step(false);
        let (new, _) = wm.open_window("w", "app");
        assert!(s.keep_up(&wm));
        assert_eq!(s.picked(), Some(w[0]));
        assert_eq!(s.row(), (vec![new, w[2], w[1], w[0]], Some(3)));
    }

    #[test]
    fn it_shows_when_it_is_time_or_with_the_second_step() {
        let (wm, _) = desk(3);
        let mut s = WindowSwitcher::open(&wm, HELD).unwrap();
        assert!(!s.show_when_due(READY_AFTER_MS - 1) && !s.draws());
        assert!(s.show_when_due(READY_AFTER_MS) && s.draws() && !s.shows());
        assert!(!s.show_when_due(SHOWS_AFTER_MS - 1) && !s.shows());
        assert!(s.show_when_due(SHOWS_AFTER_MS) && s.shows());
        assert!(!s.show_when_due(SHOWS_AFTER_MS + 1), "once");
        let mut s = WindowSwitcher::open(&wm, HELD).unwrap();
        s.step(true);
        assert!(s.shows());
    }

    #[test]
    fn the_windows_of_the_workspace_only() {
        let (mut wm, w) = desk(3);
        wm.run_commands("workspace 2");
        let (a, _) = wm.open_window("w", "app");
        wm.focus_is_used(0);
        let row = WindowRow {
            workspace: true,
            stay: false,
        };
        let here = Opening { row, ..HELD };
        assert!(WindowSwitcher::open(&wm, here).is_none(), "no other");
        let (b, _) = wm.open_window("w", "app");
        wm.focus_is_used(0);
        let s = WindowSwitcher::open(&wm, here).unwrap();
        assert_eq!(s.row().0, [b, a]);
        let s = WindowSwitcher::open(&wm, HELD).unwrap();
        assert_eq!(s.row().0, [b, a, w[2], w[1], w[0]]);
    }

    #[test]
    fn only_a_row_that_stays_has_keys() {
        let (wm, _) = desk(3);
        let row = WindowRow {
            workspace: false,
            stay: true,
        };
        let stays = WindowSwitcher::open(&wm, Opening { row, ..HELD }).unwrap();
        let held = WindowSwitcher::open(&wm, HELD).unwrap();
        let key = |key: &str, modifiers| KeyReading {
            modifiers,
            key: key.into(),
        };
        let shift = Modifiers {
            shift: true,
            ..Modifiers::NONE
        };
        for (name, with, want) in [
            ("Tab", Modifiers::NONE, Some(RowKey::Step { back: false })),
            ("Tab", shift, Some(RowKey::Step { back: true })),
            ("ISO_Left_Tab", shift, Some(RowKey::Step { back: true })),
            ("Left", Modifiers::NONE, Some(RowKey::Step { back: true })),
            ("Right", Modifiers::NONE, Some(RowKey::Step { back: false })),
            ("Return", Modifiers::NONE, Some(RowKey::Go)),
            ("a", Modifiers::NONE, None),
        ] {
            assert_eq!(stays.key(&key(name, with)), want, "{name}");
            assert_eq!(held.key(&key(name, with)), None, "{name}");
        }
    }
}
