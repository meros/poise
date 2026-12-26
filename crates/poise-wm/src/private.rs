//! `poise_private` and `poise_private_layer`: what is kept out of shared pictures of the screen
//! (docs/PRIVATE_WINDOWS.md). The engine does the keeping out.

use std::collections::BTreeMap;

use poise_types::{Privacy, WindowId};

use crate::command::parse_command_list;
use crate::id::NodeId;
use crate::state::WmState;
use crate::{WmCommand, WmEvent};

/// `poise_private_layer`, by namespace: `true` for `on`, `false` for `off`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrivateLayers {
    /// From the config. It wins, so that no panel undoes what the user wrote there.
    pub config: BTreeMap<String, bool>,
    /// From commands. A `reload` keeps them: the panel that sent them does not send them again.
    pub commands: BTreeMap<String, bool>,
}

impl PrivateLayers {
    /// What counts, in the order of the names.
    pub fn merged(&self) -> impl Iterator<Item = (&String, &bool)> + Clone {
        let config = self.config.iter();
        let commands = self.commands.iter();
        let mut both: Vec<_> = config
            .chain(commands.filter(|(name, _)| !self.config.contains_key(*name)))
            .collect();
        both.sort_unstable();
        both.into_iter()
    }
}

impl WmState {
    /// Which pictures `window` is kept out of: its own `poise_private`, or that of a window it is a
    /// dialog of.
    #[must_use]
    pub fn privacy_of(&self, window: WindowId) -> Privacy {
        let meta = |w: WindowId| {
            let node = self.window_to_node.get(&w)?;
            self.containers.get(node)?.as_leaf()
        };
        // The bound is for windows that are dialogs of each other.
        std::iter::successors(meta(window), |m| meta(m.transient_for?))
            .take(16)
            .map(|m| m.private)
            .max()
            .unwrap_or_default()
    }

    /// The most private window in `node`, if one is.
    pub(crate) fn most_private_in(&self, node: NodeId) -> Option<WindowId> {
        self.subtree(node)
            .into_iter()
            .filter_map(|id| Some(self.containers.get(&id)?.as_leaf()?.window))
            .map(|w| (self.privacy_of(w), w))
            .filter(|(privacy, _)| privacy.is_private())
            .max()
            .map(|(_, w)| w)
    }

    /// Have new `for_window` rules make open windows private at once. Other rules wait for a window
    /// to open or to change, as in sway, but who adds this one has the window in front of them.
    pub fn apply_private_rules(&mut self) -> Vec<WmEvent> {
        let mut events = Vec::new();
        for idx in 0..self.window_rules.len() {
            let (commands, _) = match &self.window_rules[idx].command {
                Some(command) if command.contains("poise_private") => parse_command_list(command),
                _ => continue,
            };
            let private: Vec<WmCommand> = (commands.iter())
                .filter(|c| matches!(c, WmCommand::SetPrivate(Some(_))))
                .cloned()
                .collect();
            let whole = private.len() == commands.len();
            for node in self.unapplied_matches(idx, whole) {
                for command in &private {
                    let _ = self.run_command(command.clone(), Some(node), &mut events);
                }
            }
        }
        self.finish_changes(&mut events);
        events
    }
}
