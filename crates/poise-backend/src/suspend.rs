//! A window that nobody sees is told so (`suspended` in xdg-shell 6), so that browsers and web
//! apps stop drawing and slow their timers down.
//!
//! **Nobody sees it** when no screen that is on draws it: on a workspace that is not shown, behind
//! another tab, in the scratchpad, under something fullscreen, scrolled out of a strip, behind the
//! lock, or with the screens off. That is read from what the scene paints, so a window in the
//! overview, in a peek, or on its way in or out in an animation is seen.
//!
//! **Not hidden:**
//! - A window that somebody takes pictures of: a share, or a live picture in a panel.
//! - One that other windows cover. A moved window or a see-through one would uncover it with an old
//!   picture for a moment, and what covers it exactly changes with every step of a drag.
//!
//! It is told after [`AFTER_MS`], as Mutter does, so that a look at another workspace costs the
//! apps nothing. It is taken back at once, ahead of the frame that shows the window. A layout
//! change takes it back too: a suspended app may not draw, and would come into sight at its old
//! size. It draws, and is told again [`AFTER_MS`] later.
//!
//! Nothing here runs while the scene stays the same, and no timer while no window waits.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use poise_scene::SurfaceSet;
use poise_types::WindowId;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::Resource;
use smithay::wayland::shell::xdg::ToplevelSurface;

use crate::state::PoiseState;

/// How long a window is out of sight before it is told.
const AFTER_MS: u64 = 3_000;

#[derive(Debug, Default)]
pub(crate) struct Suspension {
    /// Windows that nobody sees and that were not told yet, and since when.
    hidden: BTreeMap<WindowId, u64>,
    told: BTreeSet<WindowId>,
    /// The scene, the plan and the lock that this was last worked out from.
    made_from: Option<(u64, u64, bool)>,
    /// Kept for its capacity.
    seen: SurfaceSet,
}

impl Suspension {
    pub(crate) fn forget(&mut self, window: WindowId) {
        self.hidden.remove(&window);
        self.told.remove(&window);
    }

    /// `window` has a reason to draw though it may be out of sight: it is told again later. Puts
    /// that it is not suspended into the next configure, and returns whether that is news to it.
    pub(crate) fn let_draw(
        &mut self,
        window: WindowId,
        toplevel: &ToplevelSurface,
        now: u64,
    ) -> bool {
        let told = self.told.remove(&window);
        if told {
            set_suspended(toplevel, false);
            self.hidden.insert(window, now);
        } else if let Some(since) = self.hidden.get_mut(&window) {
            *since = now;
        }
        told
    }

    /// The windows that were told, for the next Poise.
    pub(crate) fn told(&self) -> Vec<WindowId> {
        self.told.iter().copied().collect()
    }

    /// What the last Poise told its windows.
    pub(crate) fn restore(&mut self, told: Vec<WindowId>) {
        self.told.extend(told);
    }

    /// `window` came back from the last Poise. Its first configure says what it was told there.
    pub(crate) fn returned(&self, window: WindowId, toplevel: &ToplevelSurface) {
        if self.told.contains(&window) {
            set_suspended(toplevel, true);
        }
    }
}

/// For the next configure of `toplevel`. Smithay leaves the state out for clients below version 6.
pub(crate) fn set_suspended(toplevel: &ToplevelSurface, on: bool) {
    toplevel.with_pending_state(|state| {
        if on {
            state.states.set(xdg_toplevel::State::Suspended);
        } else {
            state.states.unset(xdg_toplevel::State::Suspended);
        }
    });
}

impl PoiseState {
    /// After a pass over the scene, before it is drawn: which windows can be seen now. Those that
    /// can and were told otherwise hear of it at once.
    pub(crate) fn refresh_suspended(&mut self) {
        let made_from = (
            self.scene.generation(),
            self.plan_rev(),
            self.is_session_locked(),
        );
        if self.suspension.made_from == Some(made_from) {
            return;
        }
        self.suspension.made_from = Some(made_from);
        let now = self.now_ms();
        let mut seen = std::mem::take(&mut self.suspension.seen);
        seen.clear();
        self.collect_painted_surfaces(&mut seen);

        let mut back = Vec::new();
        for (&window, toplevel) in &self.window_toplevels {
            let Some(sid) = self.surface_to_id.get(&toplevel.wl_surface().id()) else {
                continue;
            };
            if seen.contains(sid) {
                self.suspension.hidden.remove(&window);
                if self.suspension.told.remove(&window) {
                    back.push(window);
                }
            } else if !self.suspension.told.contains(&window)
                // One that has not drawn yet is not hidden, it is slow.
                && self.scene.surfaces.get(*sid).is_some_and(|s| s.live_buffer.is_some())
            {
                self.suspension.hidden.entry(window).or_insert(now);
            }
        }
        self.suspension.seen = seen;
        if back.is_empty() {
            return;
        }
        for window in back {
            self.tell_seen(window);
        }
        // What follows may draw the frame that shows them.
        let _ = self.display_handle.flush_clients();
    }

    /// The surfaces that a screen that is on paints, or would but for their client's own alpha.
    fn collect_painted_surfaces(&self, seen: &mut SurfaceSet) {
        let on_screen = |bounds: poise_math::Rect, only: Option<poise_math::Rect>| {
            self.outputs.keys().any(|&output| {
                !self.output_off(output)
                    && self.output_rect_for(output).is_some_and(|rect| {
                        only.is_none_or(|o| o.approx_eq(rect, 1.0)) && bounds.intersects(rect)
                    })
            })
        };
        for node in self.scene.collect_paint_order().iter() {
            if let Some(sid) = node.surface_id()
                && !seen.contains(&sid)
                && on_screen(node.world_bounds, node.only_output)
            {
                seen.insert(sid);
            }
        }
        for (sid, bounds, only) in self.scene.surfaces_hidden_by_own_alpha() {
            if on_screen(bounds, only) {
                seen.insert(sid);
            }
        }
    }

    /// Tell `window` that it is not suspended, and let it draw.
    fn tell_seen(&mut self, window: WindowId) {
        if let Some(toplevel) = self.window_toplevels.get(&window) {
            set_suspended(toplevel, false);
            if toplevel.is_initial_configure_sent() {
                toplevel.send_pending_configure();
            }
        }
        self.let_draw_now(window);
    }

    /// Somebody wants something of `window`, which may be out of sight: a picture, or an answer to
    /// the input of an agent.
    pub(crate) fn window_in_use(&mut self, window: WindowId) {
        if self.is_session_locked() {
            return;
        }
        let now = self.now_ms();
        if let Some(toplevel) = self.window_toplevels.get(&window)
            && self.suspension.let_draw(window, toplevel, now)
        {
            self.tell_seen(window);
        }
    }

    /// Whether a client waits for a new picture of `window`. While locked it gets none.
    fn picture_awaited(&self, window: WindowId) -> bool {
        !self.is_session_locked() && self.screencopy.awaited_windows().any(|w| w == window)
    }

    /// In how long the next window has been out of sight long enough. `None` when none waits.
    #[must_use]
    pub fn next_suspend(&self) -> Option<Duration> {
        let now = self.now_ms();
        let hidden = self.suspension.hidden.iter();
        hidden
            .filter(|(w, _)| !self.picture_awaited(**w))
            .map(|(_, since)| Duration::from_millis((since + AFTER_MS).saturating_sub(now)))
            .min()
    }

    /// Tell the windows that have been out of sight long enough.
    pub fn tick_suspend(&mut self) {
        while self.next_suspend() == Some(Duration::ZERO) {
            let now = self.now_ms();
            let due = self.suspension.hidden.iter();
            let due = due
                .filter(|(w, since)| **since + AFTER_MS <= now && !self.picture_awaited(**w))
                .map(|(w, _)| *w)
                .next();
            let Some(window) = due else { return };
            self.suspension.hidden.remove(&window);
            if let Some(toplevel) = self.window_toplevels.get(&window) {
                self.suspension.told.insert(window);
                set_suspended(toplevel, true);
                toplevel.send_pending_configure();
            }
        }
    }
}
