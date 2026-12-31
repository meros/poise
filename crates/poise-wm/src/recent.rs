//! The windows in the order they were used, for `poise_window_switcher`.
//!
//! It is an order of its own, beside [`crate::Container::focus_seq`]. That one says what a
//! container shows and what gets the focus next, so it has to change at once, and it does so for
//! things that nobody used: a window that opens without the focus, the neighbour of one that
//! closed, and every window that the pointer passes over. Here a window counts once somebody
//! worked in it.
//!
//! No timer runs for this. That a window had the focus long enough is worked out when it loses it.

use crate::id::WindowId;
use crate::state::WmState;

/// This long with the focus is use, also when nobody types or clicks.
pub const USED_AFTER_MS: u64 = 750;

/// Each window once, and none that is gone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Recent {
    /// The last used one first.
    order: Vec<WindowId>,
    /// What has the focus, and since when. It counts when it loses it.
    focus: Option<(WindowId, u64)>,
}

impl Recent {
    pub(crate) fn new(order: impl IntoIterator<Item = WindowId>) -> Self {
        let mut recent = Self::default();
        for window in order {
            if !recent.order.contains(&window) {
                recent.order.push(window);
            }
        }
        recent
    }

    pub(crate) fn order(&self) -> &[WindowId] {
        &self.order
    }

    fn count(&mut self, window: WindowId) {
        self.order.retain(|w| *w != window);
        self.order.insert(0, window);
    }

    fn see(&mut self, here: Option<WindowId>, now_ms: u64) {
        if self.focus.map(|(window, _)| window) == here {
            return;
        }
        if let Some((window, since)) = self.focus
            && now_ms.saturating_sub(since) >= USED_AFTER_MS
        {
            self.count(window);
        }
        self.focus = here.map(|window| (window, now_ms));
    }

    pub(crate) fn forget(&mut self, window: WindowId) {
        self.order.retain(|w| *w != window);
        self.focus.take_if(|(w, _)| *w == window);
    }
}

impl WmState {
    /// The window that the user is in: the focused one, or the last used one in the container that
    /// has the focus.
    #[must_use]
    pub fn window_in_use(&self) -> Option<WindowId> {
        let node = self.focus_inactive_window(self.focused_node?)?;
        Some(self.containers.get(&node)?.as_leaf()?.window)
    }

    /// What has the focus at `now_ms`. The shell says so after everything that happens.
    pub fn see_focus(&mut self, now_ms: u64) {
        let here = self.window_in_use();
        self.recent.see(here, now_ms);
    }

    /// Somebody typed or clicked in the focused window, or chose it: it counts as used at once.
    pub fn focus_is_used(&mut self, now_ms: u64) {
        self.see_focus(now_ms);
        if let Some(window) = self.window_in_use() {
            self.recent.count(window);
        }
    }

    /// The windows that were used, the last one first. Those that are put away in the scratchpad
    /// are left out, and have their place again when they come back.
    pub fn windows_used_last(&self) -> impl Iterator<Item = WindowId> + '_ {
        let all = self.recent.order().iter().copied();
        all.filter(|window| self.is_window_at_hand(*window))
    }

    /// Whether `window` is there and not put away in the scratchpad.
    #[must_use]
    pub fn is_window_at_hand(&self, window: WindowId) -> bool {
        (self.window_to_node.get(&window)).is_some_and(|node| !self.is_scratchpad_hidden(*node))
    }

    /// The order as the next Poise takes it over. It starts the clock anew, so the window that has
    /// the focus counts now.
    pub(crate) fn recent_for_session(&self) -> Vec<WindowId> {
        let mut recent = self.recent.clone();
        if let Some(here) = self.window_in_use() {
            recent.count(here);
        }
        recent.order
    }

    pub(crate) fn audit_recent(&self) -> Result<(), String> {
        let order = self.recent.order();
        for (at, window) in order.iter().enumerate() {
            if order[..at].contains(window) {
                return Err(format!("{window} is among the used windows twice"));
            }
            if !self.window_to_node.contains_key(window) {
                return Err(format!("{window} is gone and among the used windows"));
            }
        }
        Ok(())
    }
}
