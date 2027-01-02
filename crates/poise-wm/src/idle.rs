//! `inhibit_idle`: the windows that keep the screen awake by rule (sway's `idle_inhibit_v1.c`).
//! The engine adds the inhibitors of apps, and lets no rule count while the session is locked.

use std::collections::BTreeSet;

use poise_types::{InhibitIdle, WindowId};

use crate::state::WmState;
use crate::tree::Container;

/// What the engine knows of idleness, for IPC `get_tree`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IdleFacts {
    pub locked: bool,
    /// The windows whose app asks that the screen stay on.
    pub apps: BTreeSet<WindowId>,
}

impl WmState {
    /// What the rule of `window` is, if it has one.
    #[must_use]
    pub fn inhibit_idle_of(&self, window: WindowId) -> Option<InhibitIdle> {
        let node = self.window_to_node.get(&window)?;
        (self.containers.get(node).and_then(Container::as_leaf))?.inhibit_idle
    }

    /// Whether its rule has `window` keep the screen awake now, if the session is not locked.
    #[must_use]
    pub fn keeps_awake(&self, window: WindowId) -> bool {
        let Some(mode) = self.inhibit_idle_of(window) else {
            return false;
        };
        match mode {
            InhibitIdle::Focus => self.focused_window() == Some(window),
            InhibitIdle::Fullscreen => {
                let id = self.window_to_node[&window];
                self.fullscreen_ancestor(id).is_some() && self.is_seen(window)
            }
            InhibitIdle::Open => true,
            InhibitIdle::Visible => self.is_seen(window),
        }
    }

    /// Whether `window` keeps the screen awake, by its rule or because its app asks for it: sway's
    /// `inhibit_idle` in `get_tree`.
    #[must_use]
    pub fn inhibits_idle(&self, window: WindowId) -> bool {
        let app = self.idle_facts.apps.contains(&window);
        !self.idle_facts.locked && (self.keeps_awake(window) || app && self.is_seen(window))
    }

    /// It is visible, on a screen that is on. In sway one that is off counts too.
    fn is_seen(&self, window: WindowId) -> bool {
        let output = (self.window_workspace(window))
            .and_then(|ws| self.workspaces.get(&ws)?.output)
            .and_then(|output| self.outputs.get(&output));
        self.is_window_visible(window) && output.is_some_and(|o| o.power)
    }
}
