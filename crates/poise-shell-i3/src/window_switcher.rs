//! The window switcher (`poise_window_switcher`): back to the windows used last.
//!
//! It follows the rules of the [workspace switcher](crate::switcher), and shares what tells that the
//! user let go ([`Held`]): a step focuses nothing, letting go of the modifier goes to the picked
//! window, and Escape goes nowhere. It draws nothing, so the pointer works as always, but it moves
//! no focus meanwhile, and a press of a button gives the switcher up.
//!
//! While it is up no window has the keyboard. Otherwise the app that the user leaves would hear
//! Alt go down and up with nothing in between, which opens the menu bar in many.
//!
//! The window manager has the order ([`poise_wm::recent`]).

use poise_shell::{Effect, Effects, Engine, KeyId};
use poise_types::WindowId;
use poise_wm::{WmCommand, WmState};

use crate::ShellI3;
use crate::switcher::Held;

#[derive(Debug, Clone)]
pub struct WindowSwitcher {
    held: Held,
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
    pub fn open(wm: &WmState, held: Held) -> Option<Self> {
        let start = wm.window_in_use();
        let back: Vec<_> = (wm.windows_used_last())
            .filter(|w| Some(*w) != start)
            .collect();
        (!back.is_empty()).then_some(Self {
            held,
            start,
            back,
            picked: 1,
        })
    }

    #[must_use]
    pub const fn held(&self) -> Held {
        self.held
    }

    /// One further, or `back` towards where it started. It stops at both ends.
    pub fn step(&mut self, back: bool) {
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
        let here = wm.window_in_use();
        if here != self.start {
            if self
                .start
                .is_none_or(|w| wm.window_to_node.contains_key(&w))
            {
                return false;
            }
            // It closed, and the focus had to go somewhere. The user still goes to the picked one.
            self.start = here;
        }
        let picked = self.picked();
        self.back
            .retain(|w| Some(*w) != here && wm.is_window_at_hand(*w));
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

impl ShellI3 {
    /// `poise_window_switcher` was run.
    pub(crate) fn step_window_switcher(
        &mut self,
        eng: &mut dyn Engine,
        back: bool,
        fx: &mut Effects,
    ) {
        if eng.world().locked() {
            return;
        }
        // What had the focus until now may count from here on.
        self.wm.see_focus(eng.now_ms());
        let source = self.binding_from.unwrap_or(KeyId::SEAT);
        let held = Held::now(eng, source);
        if self.stage.step_window_switcher(back, held, &self.wm) {
            fx.push(Effect::Redraw);
        }
    }

    /// After anything happened, as [`Self::check_switcher`]; and the window manager hears what has
    /// the focus.
    pub(crate) fn check_window_switcher(&mut self, eng: &mut dyn Engine, fx: &mut Effects) {
        if self.stage.window_switcher().is_some() {
            let held = self.stage.keep_window_switcher_up(&self.wm);
            if !held.is_some_and(|held| held.is_down(eng)) {
                // It ends, and a window has the keyboard again.
                fx.push(Effect::Redraw);
                let commands = self.stage.end_window_switcher(true, &self.wm);
                if !commands.is_empty() {
                    // Both count, so that the next tap returns.
                    self.wm.focus_is_used(eng.now_ms());
                    self.go(eng, commands, fx);
                    self.wm.focus_is_used(eng.now_ms());
                }
            }
        }
        self.wm.see_focus(eng.now_ms());
    }

    /// The user did something else with the pointer.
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
    use poise_shell::Modifiers;

    use super::*;

    const HELD: Held = Held {
        source: KeyId::SEAT,
        modifiers: Modifiers {
            alt: true,
            ..Modifiers::NONE
        },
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
}
