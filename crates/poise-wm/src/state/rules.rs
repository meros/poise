//! `for_window` and `assign` rules, each of which runs at most once for a window, and `no_focus`.

use std::collections::BTreeSet;

use poise_types::Border;

use super::WmState;
use super::event::WmEvent;
use crate::command::parse_command_list;
use crate::criteria::WindowCriteria;
use crate::id::{NodeId, WindowId, WorkspaceId};
use crate::tree::{Container, WindowAssignRule, WindowMeta, WindowRule};

impl WmState {
    /// Replace `for_window` rules, pre-compiling regexes and preserving `applied_window_rules`
    /// indices for unchanged rules so hot-reloading config never re-fires existing rules
    /// (such as `floating toggle`).
    pub fn set_window_rules(&mut self, mut rules: Vec<WindowRule>) {
        for rule in &mut rules {
            rule.precompile();
        }
        let old_rules = std::mem::replace(&mut self.window_rules, rules);
        for applied in self.applied_window_rules.values_mut() {
            let mut remapped = BTreeSet::new();
            for &old_idx in applied.iter() {
                if let Some(old_rule) = old_rules.get(old_idx) {
                    for (new_idx, new_rule) in self.window_rules.iter().enumerate() {
                        if new_rule == old_rule && remapped.insert(new_idx) {
                            break;
                        }
                    }
                }
            }
            *applied = remapped;
        }
    }

    /// Replace `assign [criteria] [→] [number] <workspace>` rules, pre-compiling all regexes.
    pub fn set_window_assigns(&mut self, assigns: &[WindowAssignRule]) {
        if self.window_assigns == assigns {
            return;
        }
        let mut assigns = assigns.to_vec();
        for assign in &mut assigns {
            assign.precompile();
        }
        self.window_assigns = assigns;
    }

    /// Replace the criteria of `no_focus`. They count for windows that open from now on.
    pub fn set_no_focus(&mut self, no_focus: &[WindowCriteria]) {
        if self.no_focus == no_focus {
            return;
        }
        self.no_focus = no_focus.to_vec();
        for criteria in &mut self.no_focus {
            criteria.precompile();
        }
    }

    /// Whether `no_focus` keeps the new window `id` from the focus, as sway's `should_focus` has
    /// it: not when nothing else is on its workspace.
    pub(super) fn opens_without_focus(&self, id: NodeId) -> bool {
        let Some(container) = self
            .containers
            .get(&id)
            .filter(|_| !self.no_focus.is_empty())
        else {
            return false;
        };
        self.windows_on(container.workspace).len() > 1
            && (self.no_focus.iter()).any(|criteria| self.container_matches(container, criteria))
    }

    pub(super) fn matching_assign_for_meta(
        &self,
        meta: &WindowMeta,
        ws_id: WorkspaceId,
    ) -> Option<(String, bool)> {
        if self.window_assigns.is_empty() {
            return None;
        }
        let probe = Container::new_leaf(NodeId(0), ws_id, meta.clone());
        for assign in &self.window_assigns {
            if self.container_matches(&probe, &assign.criteria) {
                return Some((assign.workspace.clone(), assign.by_number));
            }
        }
        None
    }

    pub(super) fn apply_assign_for_window(&mut self, window: WindowId, events: &mut Vec<WmEvent>) {
        if self.window_assigns.is_empty() || self.applied_window_assigns.contains(&window) {
            return;
        }
        let Some(&node_id) = self.window_to_node.get(&window) else {
            return;
        };
        let Some(container) = self.containers.get(&node_id) else {
            return;
        };
        let matched = self.window_assigns.iter().find_map(|assign| {
            self.container_matches(container, &assign.criteria)
                .then(|| (assign.workspace.clone(), assign.by_number))
        });
        if let Some((target_ws, by_number)) = matched {
            self.applied_window_assigns.insert(window);
            events.extend(self.assign_window_to_workspace(window, &target_ws, by_number));
        }
    }

    /// Count the rules that match `window` now as applied.
    pub(crate) fn skip_matching_rules(&mut self, window: WindowId) {
        let Some(container) = self
            .window_to_node
            .get(&window)
            .and_then(|n| self.containers.get(n))
        else {
            return;
        };
        let Some(meta) = container.as_leaf() else {
            return;
        };
        let matches = self.window_rules.iter().enumerate().filter(|(_, rule)| {
            rule.criteria.as_ref().map_or_else(
                || rule.matches(meta),
                |c| self.container_matches(container, c),
            )
        });
        let matches: BTreeSet<usize> = matches.map(|(i, _)| i).collect();
        self.applied_window_rules
            .entry(window)
            .or_default()
            .extend(matches);
        self.applied_window_assigns.insert(window);
    }

    /// The windows that rule `idx` matches and was not run for; with `mark` it counts as run now.
    pub(crate) fn unapplied_matches(&mut self, idx: usize, mark: bool) -> Vec<NodeId> {
        let rule = &self.window_rules[idx];
        let matches: Vec<(WindowId, NodeId)> = (self.window_to_node.iter())
            .filter(|(w, _)| {
                let applied = self.applied_window_rules.get(w);
                !applied.is_some_and(|a| a.contains(&idx))
            })
            .filter(|(_, id)| {
                let Some(container) = self.containers.get(id) else {
                    return false;
                };
                match &rule.criteria {
                    Some(criteria) => self.container_matches(container, criteria),
                    None => container.as_leaf().is_some_and(|meta| rule.matches(meta)),
                }
            })
            .map(|(&w, &id)| (w, id))
            .collect();
        if mark {
            for (w, _) in &matches {
                self.applied_window_rules.entry(*w).or_default().insert(idx);
            }
        }
        matches.into_iter().map(|(_, id)| id).collect()
    }

    pub(super) fn apply_rules_for_window(&mut self, window: WindowId, events: &mut Vec<WmEvent>) {
        let rule_count = self.window_rules.len();
        for idx in 0..rule_count {
            if self
                .applied_window_rules
                .get(&window)
                .is_some_and(|applied| applied.contains(&idx))
            {
                continue;
            }
            let Some(&node_id) = self.window_to_node.get(&window) else {
                return;
            };
            let Some(container) = self.containers.get(&node_id) else {
                return;
            };
            let Some(meta) = container.as_leaf() else {
                return;
            };
            let rule = &self.window_rules[idx];
            let matched = match &rule.criteria {
                Some(criteria) => self.container_matches(container, criteria),
                None => rule.matches(meta),
            };
            if !matched {
                continue;
            }
            let rule = rule.clone();
            self.applied_window_rules
                .entry(window)
                .or_default()
                .insert(idx);

            if let Some(cmd_str) = &rule.command {
                let (commands, _) = parse_command_list(cmd_str);
                for cmd in commands {
                    if !self.containers.contains_key(&node_id) {
                        return;
                    }
                    let start = events.len();
                    let _ = self.run_command(cmd, Some(node_id), events);
                    crate::news::unasked(events, start);
                    self.finish_changes(events);
                }
            } else {
                if let Some(want_float) = rule.floating {
                    self.set_floating(node_id, want_float, events);
                }
                if let Some(sticky) = rule.sticky {
                    self.set_sticky(node_id, sticky);
                }
                if let Some(meta) = self
                    .containers
                    .get_mut(&node_id)
                    .and_then(Container::as_leaf_mut)
                {
                    if let Some(border_none) = rule.border_none {
                        meta.border = border_none.then_some(Border::None);
                    }
                    if let Some(fmt) = rule.title_format {
                        meta.title_format = Some(fmt);
                    }
                }
            }
        }
    }
}
