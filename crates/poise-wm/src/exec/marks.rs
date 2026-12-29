//! `mark`, `unmark`, `swap` and `kill`, and per-window settings.

use std::collections::BTreeMap;

use super::{CommandResult, Target};
use crate::command::{CommandError, SwapTarget};
use crate::id::{NodeId, WindowId};
use crate::layout::{Adjust, Put};
use crate::state::{ContainerChange, WmEvent, WmState};
use crate::tree::{Container, WindowMeta, ZOOM_RANGE};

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

    /// `poise_window_zoom`. On its way past 100 percent a step stops there. What the layout gives a
    /// window anyway is no zoom of its own.
    pub(super) fn zoom_window(&mut self, target: Target, change: Option<Adjust>) -> CommandResult {
        let nodes = self.target_nodes(target).into_iter();
        let now: BTreeMap<WindowId, (f32, f32)> = nodes
            .filter_map(|id| {
                let window = self.containers.get(&id)?.as_leaf()?.window;
                Some((window, (self.zoom_of(id), self.layout_zoom_of(id))))
            })
            .collect();
        self.edit_window(target, |meta| {
            meta.zoom = change.zip(now.get(&meta.window)).and_then(|(by, was)| {
                let (from, layout) = (was.0 * 100.0, was.1);
                let to = by.apply(from);
                let passes = matches!(by, Adjust::By(_)) && (from - 100.0) * (to - 100.0) < -0.01;
                let to = if passes { 100.0 } else { to } / 100.0;
                let to = to.clamp(ZOOM_RANGE.0, ZOOM_RANGE.1);
                ((to - layout).abs() > 1e-3).then_some(to)
            });
        })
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
        let hidden = (
            self.is_scratchpad_hidden(id),
            self.is_scratchpad_hidden(other),
        );
        let focused = self.focused_node;
        let in_layout = self.share_flat(id, other);
        if let Put::Refused(why) = self.swap_flat(id, other) {
            return Err(CommandError::failed(why));
        }
        if in_layout {
            self.lifted = Some(id);
            return Ok(());
        }
        self.swap_places(id, other);
        self.lifted = Some(id);
        // Focus stays on the workspace it was on, and in sight: the other container is in its place
        // now.
        if let Some(focused) = focused
            && (workspaces.0 != workspaces.1 || hidden.0 != hidden.1)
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
