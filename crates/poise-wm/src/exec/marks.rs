//! `mark`, `unmark`, `swap` and `kill`, and per-window settings.

use super::{CommandResult, Target};
use crate::command::{CommandError, SwapTarget};
use crate::id::NodeId;
use crate::state::{ContainerChange, WmEvent, WmState};
use crate::tree::{Container, WindowMeta};

impl WmState {
    /// Every container at and below the target.
    pub(super) fn target_nodes(&self, target: Target) -> Vec<NodeId> {
        match target.container {
            Some(id) => self.subtree(id),
            None => self.workspace_nodes(target.workspace),
        }
    }

    /// The first window of the target, which decides what a toggle does to all of them.
    pub(super) fn first_window(&self, target: Target) -> Option<&WindowMeta> {
        self.target_nodes(target)
            .into_iter()
            .find_map(|id| self.containers.get(&id)?.as_leaf())
    }

    /// Change a setting of every window of the target.
    pub(super) fn edit_window(
        &mut self,
        target: Target,
        edit: impl Fn(&mut WindowMeta),
    ) -> CommandResult {
        let mut found = false;
        for id in self.target_nodes(target) {
            if let Some(meta) = self
                .containers
                .get_mut(&id)
                .and_then(Container::as_leaf_mut)
            {
                found = true;
                edit(meta);
            }
        }
        if !found {
            return Err(CommandError::failed("There is no window to change"));
        }
        self.mark_dirty(target.workspace);
        Ok(())
    }

    pub(super) fn mark(
        &mut self,
        target: Target,
        mark: &str,
        add: bool,
        toggle: bool,
        events: &mut Vec<WmEvent>,
    ) -> CommandResult {
        let id = self.container_or_group(target)?;
        let had = self.containers[&id].marks.iter().any(|m| m == mark);
        if !add && let Some(c) = self.containers.get_mut(&id) {
            c.marks.clear();
        }
        // A mark is on at most one container.
        if let Some(other) = self.container_with_mark(mark).filter(|o| *o != id) {
            self.remove_marks(other, Some(mark), events);
        }
        if let Some(c) = self.containers.get_mut(&id) {
            c.marks.retain(|m| m != mark);
            if !(toggle && had) {
                c.marks.push(mark.to_string());
            }
        }
        self.announce(id, ContainerChange::Mark, events);
        Ok(())
    }

    pub(super) fn unmark(&mut self, target: Target, mark: Option<&str>, events: &mut Vec<WmEvent>) {
        let from: Vec<NodeId> = match target.container.filter(|_| target.selected) {
            Some(id) => vec![id],
            None => self.containers.keys().copied().collect(),
        };
        for id in from {
            self.remove_marks(id, mark, events);
        }
    }

    fn remove_marks(&mut self, id: NodeId, mark: Option<&str>, events: &mut Vec<WmEvent>) {
        let Some(c) = self.containers.get_mut(&id) else {
            return;
        };
        let before = c.marks.len();
        c.marks.retain(|m| mark.is_some_and(|wanted| m != wanted));
        if c.marks.len() != before {
            self.announce(id, ContainerChange::Mark, events);
        }
    }

    pub(super) fn swap_with(
        &mut self,
        target: Target,
        with: &SwapTarget,
        events: &mut Vec<WmEvent>,
    ) -> CommandResult {
        let (kind, value, other) = match with {
            SwapTarget::ConId(id) => ("con_id", id.to_string(), self.container_by_con_id(*id)),
            SwapTarget::Id(id) => ("id", id.clone(), None),
            SwapTarget::Mark(mark) => ("mark", mark.clone(), self.container_with_mark(mark)),
        };
        let other = other
            .ok_or_else(|| CommandError::Failed(format!("Failed to find {kind} '{value}'")))?;
        if target.container.is_none()
            && self
                .root_of(target.workspace)
                .is_some_and(|root| self.has_ancestor(other, root))
        {
            return Err(CommandError::failed("Cannot swap ancestor and descendant"));
        }
        let id = self.container_or_group(target)?;
        if id == other {
            return Err(CommandError::failed("Cannot swap a container with itself"));
        }
        if self.has_ancestor(id, other) || self.has_ancestor(other, id) {
            return Err(CommandError::failed("Cannot swap ancestor and descendant"));
        }

        let workspaces = (self.workspace_of(id), self.workspace_of(other));
        let focused = self.focused_node;
        // An engine with an order of its own does not see the tree change.
        let (here, there) = workspaces;
        for ws in [here, there.filter(|_| here != there)]
            .into_iter()
            .flatten()
        {
            self.with_engine(ws, |engine, view| engine.swap_windows(view, id, other));
        }
        self.swap_places(id, other);
        self.lifted = Some(id);
        // Focus stays on the workspace it was on: the other container is in its place now.
        if let Some(focused) = focused
            && workspaces.0 != workspaces.1
        {
            let within = |top: NodeId| focused == top || self.has_ancestor(focused, top);
            let came = if within(id) {
                Some(other)
            } else if within(other) {
                Some(id)
            } else {
                None
            };
            if let Some(came) = came.filter(|c| !self.is_scratchpad_hidden(*c)) {
                self.set_focus(came, events);
            }
        }
        // In a tabbed or stacked container, the one that gave way is the next to be shown.
        if let Some(focused) = focused.filter(|f| *f == id || *f == other)
            && workspaces.0 == workspaces.1
            && self.parent_layout(focused).is_some_and(|l| !l.is_split())
        {
            let gave_way = if focused == id { other } else { id };
            self.set_focus_inactive(gave_way);
        }
        Ok(())
    }

    /// Ask every window of the target to close.
    pub(super) fn kill(&mut self, target: Target, events: &mut Vec<WmEvent>) {
        for id in self.target_nodes(target) {
            if let Some(meta) = self.containers.get(&id).and_then(Container::as_leaf) {
                events.push(WmEvent::WindowCloseRequested {
                    window: meta.window,
                });
            }
        }
    }
}
