//! Focus: one stack over all containers, as in sway.
//!
//! [`Container::focus_seq`] is a container's place in the stack (the largest is the most recent)
//! and a workspace's root branch stands for the workspace. Everything else derives from it: the
//! visible tab is the child with the largest number, and switching to a workspace focuses the
//! container with the largest number on it. There is no second list to keep in step.

use std::cmp::Reverse;

use crate::id::{NodeId, OutputId, WorkspaceId};
use crate::state::{ContainerChange, WmEvent, WmState};
use crate::tree::{Container, ContainerKind, FullscreenMode, LayoutMode};
use crate::tree_ops::Way;
use poise_types::WindowId;

impl WmState {
    /// The most recently focused of `ids`; among never focused ones, the oldest.
    fn most_recent(&self, ids: impl IntoIterator<Item = NodeId>) -> Option<NodeId> {
        ids.into_iter()
            .filter_map(|id| self.containers.get(&id))
            .max_by_key(|c| (c.focus_seq, Reverse(c.id)))
            .map(|c| c.id)
    }

    /// The child that a tabbed or stacked container shows and that `focus child` goes to.
    #[must_use]
    pub fn active_child(&self, branch: NodeId) -> Option<NodeId> {
        self.most_recent(self.children(branch).iter().copied())
    }

    /// Children of `branch`, most recently focused first (sway IPC `focus`).
    #[must_use]
    pub fn focus_order(&self, ids: &[NodeId]) -> Vec<NodeId> {
        let mut ids: Vec<&Container> = ids.iter().filter_map(|n| self.containers.get(n)).collect();
        ids.sort_by_key(|c| (Reverse(c.focus_seq), c.id));
        ids.into_iter().map(|c| c.id).collect()
    }

    /// What was last focused at or below `id`: a window is itself, a branch gives a container
    /// inside it, and the root of a workspace includes its floating containers.
    pub(crate) fn focus_inactive(&self, id: NodeId) -> NodeId {
        if self.is_window(id) {
            return id;
        }
        self.most_recent(self.nodes_below(id)).unwrap_or(id)
    }

    /// The window that was last focused at or below `id`.
    #[must_use]
    pub fn focus_inactive_window(&self, id: NodeId) -> Option<NodeId> {
        if self.is_window(id) {
            return Some(id);
        }
        let windows = self
            .nodes_below(id)
            .into_iter()
            .filter(|n| self.is_window(*n));
        self.most_recent(windows)
    }

    fn nodes_below(&self, id: NodeId) -> Vec<NodeId> {
        match self.workspace_of(id) {
            Some(ws) if self.is_workspace_root(id) => self.workspace_nodes(ws),
            _ => self.subtree(id).into_iter().skip(1).collect(),
        }
    }

    /// The container on `ws` that was last focused among the tiled or the floating ones.
    pub(crate) fn focus_inactive_layer(&self, ws: WorkspaceId, floating: bool) -> Option<NodeId> {
        let w = self.workspaces.get(&ws)?;
        if floating {
            self.most_recent(w.floating.iter().flat_map(|f| self.subtree(*f)))
        } else {
            self.most_recent(self.subtree(w.root).into_iter().skip(1))
        }
    }

    /// What gets focus when `ws` does. `None` when the workspace has no windows.
    pub(crate) fn workspace_focus(&self, ws: WorkspaceId) -> Option<NodeId> {
        if self.is_workspace_empty(ws) {
            return None;
        }
        // What a fullscreen container covers cannot have focus.
        match self.fullscreen_on(ws) {
            // The fullscreen container itself may have had it.
            Some(id) => self.most_recent(self.subtree(id)),
            None => self.root_of(ws).map(|root| self.focus_inactive(root)),
        }
    }

    /// What gets focus when `output` does. Unlike [`Self::workspace_focus`], that is the whole
    /// workspace when that had it last.
    pub(crate) fn output_focus(&self, output: OutputId) -> Option<NodeId> {
        let ws = self.outputs.get(&output)?.active_workspace;
        let root = self.root_of(ws)?;
        let whole = self.focused_whole.contains(&ws);
        self.workspace_focus(ws).filter(|_| !whole).or(Some(root))
    }

    /// What gets the focus on `ws` when the focused container leaves it: the last window that
    /// stays, first in the `parent` that it was in. Never a split around that window, where what is
    /// typed goes nowhere, and the whole workspace only when that is empty.
    pub(crate) fn focus_left_behind(
        &self,
        ws: WorkspaceId,
        parent: Option<NodeId>,
    ) -> Option<NodeId> {
        let near = parent
            .filter(|p| !self.children(*p).is_empty())
            .map(|p| self.focus_inactive(p))
            .or_else(|| self.workspace_focus(ws))
            .or_else(|| self.root_of(ws))?;
        Some(self.focus_inactive_window(near).unwrap_or(near))
    }

    /// Put `id` on top of the focus stack and do nothing else.
    ///
    /// Only marks the workspace's layout dirty when a `Tabbed` or `Stacked` parent's active child
    /// actually changed, avoiding redundant relayouts on ordinary tiled/floating focus moves.
    pub(crate) fn raw_focus(&mut self, id: NodeId) {
        if let Some(ws) = self.workspace_of(id) {
            // On an empty workspace, what comes there later is what the user wants.
            if self.is_workspace_root(id) && !self.is_workspace_empty(ws) {
                self.focused_whole.insert(ws);
            } else {
                self.focused_whole.remove(&ws);
            }
        }
        let parent = self.containers.get(&id).and_then(|c| c.parent);
        let tab_changed = parent.is_some_and(|p| {
            matches!(
                self.layout_of(p),
                Some(LayoutMode::Tabbed | LayoutMode::Stacked)
            ) && self.active_child(p) != Some(id)
        });
        let seq = self.next_focus_seq;
        if let Some(c) = self.containers.get_mut(&id) {
            c.focus_seq = seq;
            let ws = c.workspace;
            self.next_focus_seq += 1;
            if tab_changed {
                self.mark_dirty(ws);
            } else {
                self.mark_dirty_focus();
            }
        }
    }

    /// Mark `window` as asking for attention, or no longer, as sway's `view_set_urgent`: the
    /// focused window never becomes urgent.
    pub fn set_urgent(&mut self, window: WindowId, urgent: bool) -> Vec<WmEvent> {
        let mut events = Vec::new();
        if self.mark_urgent(window, urgent, &mut events) {
            self.finish_changes(&mut events);
        }
        events
    }

    /// [`Self::set_urgent`] without finishing the change. Returns whether anything changed.
    pub(crate) fn mark_urgent(
        &mut self,
        window: WindowId,
        urgent: bool,
        events: &mut Vec<WmEvent>,
    ) -> bool {
        if urgent && self.focused_window() == Some(window) {
            return false;
        }
        let Some(&node) = self.window_to_node.get(&window) else {
            return false;
        };
        let leaves = self.containers.values().filter_map(Container::as_leaf);
        let last = leaves.map(|meta| meta.urgent_order).max().unwrap_or(0);
        let Some(ContainerKind::Leaf(meta)) = self.containers.get_mut(&node).map(|c| &mut c.kind)
        else {
            return false;
        };
        if meta.urgent == urgent {
            return false;
        }
        meta.urgent = urgent;
        meta.urgent_order = if urgent { last + 1 } else { 0 };
        self.mark_dirty_focus();
        events.push(WmEvent::ContainerChanged {
            node,
            change: ContainerChange::Urgent,
        });
        true
    }

    /// Whether `window`, or any window at or below a container `id`, is urgent (sway's
    /// `container_has_urgent_child`).
    #[must_use]
    pub fn has_urgent(&self, id: NodeId) -> bool {
        match self.containers.get(&id).map(|c| &c.kind) {
            Some(ContainerKind::Leaf(meta)) => meta.urgent,
            Some(ContainerKind::Branch { children, .. }) => {
                children.iter().any(|&child| self.has_urgent(child))
            }
            None => false,
        }
    }

    /// Whether a window on `ws` is urgent, tiled or floating.
    #[must_use]
    pub fn is_workspace_urgent(&self, ws: WorkspaceId) -> bool {
        self.workspaces.get(&ws).is_some_and(|ws| {
            self.has_urgent(ws.root) || ws.floating.iter().any(|&f| self.has_urgent(f))
        })
    }

    /// Put `id` on the stack after its parents and its workspace.
    fn raw_focus_path(&mut self, id: NodeId) {
        let above: Vec<NodeId> =
            std::iter::successors(self.parent_container(id), |n| self.parent_container(*n))
                .collect();
        for n in above {
            self.raw_focus(n);
        }
        if let Some(root) = self.workspace_of(id).and_then(|ws| self.root_of(ws))
            && root != id
        {
            self.raw_focus(root);
        }
        self.raw_focus(id);
    }

    /// Remember `id` as what is focused on its workspace, without taking focus from the user.
    pub(crate) fn set_focus_inactive(&mut self, id: NodeId) {
        let previous = self.focused_node;
        self.raw_focus_path(id);
        if let Some(previous) = previous.filter(|p| self.containers.contains_key(p)) {
            self.raw_focus_path(previous);
        }
    }

    /// Focus `id` (a container, or a workspace by its root) and show its workspace.
    ///
    /// Does nothing when a fullscreen container hides it, or when it is not on a workspace.
    pub(crate) fn set_focus(&mut self, id: NodeId, events: &mut Vec<WmEvent>) {
        let Some(ws) = self.workspace_of(id) else {
            return;
        };
        if self.is_scratchpad_hidden(id) || self.obstructing_fullscreen(id).is_some() {
            return;
        }
        let Some(workspace) = self.workspaces.get(&ws) else {
            return;
        };
        let output = workspace
            .output
            .filter(|o| self.outputs.contains_key(o))
            .or(self.focused_output)
            .or_else(|| self.outputs.keys().next().copied());
        // An empty workspace is focused as such; nothing in it can be.
        let target = (!self.is_workspace_empty(ws)).then_some(id);
        let before = self.active_workspace_id();
        if self.focused_node == target && before == Some(ws) {
            return;
        }
        self.raw_focus_path(id);
        let window_before = self.focused_window();
        let node_before = self.focused_node;
        self.focused_node = target;
        if let Some(output) = output {
            self.show_workspace(output, ws);
            self.focused_output = Some(output);
            // Sticky containers that came along do not get the focus.
            if target.is_none() && !self.is_workspace_empty(ws) {
                self.focused_node = self.root_of(ws);
            }
        }
        if node_before != target || window_before != self.focused_window() {
            events.push(WmEvent::FocusChanged {
                window: self.focused_window(),
            });
        }
        if before != Some(ws) {
            let name_of = |id: &WorkspaceId| self.workspaces.get(id).map(|w| w.name.clone());
            let previous = before.as_ref().and_then(name_of);
            let name = name_of(&ws).unwrap_or_default();
            if previous.is_some() {
                self.previous_workspace = previous;
                self.previous_workspace_id = before;
            }
            events.push(WmEvent::WorkspaceChanged {
                workspace: ws,
                name,
            });
        }
        // Last, as in sway.
        if let Some(window) = self.focused_window() {
            self.mark_urgent(window, false, events);
        }
    }

    /// Make `ws` the visible workspace of `output`. Sticky containers come along.
    fn show_workspace(&mut self, output: OutputId, ws: WorkspaceId) {
        if let Some(w) = self.workspaces.get_mut(&ws) {
            w.output = Some(output);
        }
        let Some(out) = self.outputs.get_mut(&output) else {
            return;
        };
        let last = std::mem::replace(&mut out.active_workspace, ws);
        if last == ws {
            return;
        }
        self.mark_dirty(ws);
        self.move_sticky(last, ws);
    }

    /// Move the sticky containers of `from` to `to`.
    pub(crate) fn move_sticky(&mut self, from: WorkspaceId, to: WorkspaceId) {
        let floating = self
            .workspaces
            .get(&from)
            .map(|w| w.floating.clone())
            .unwrap_or_default();
        for id in floating {
            if self.is_sticky(id) {
                self.arrive(id, to, Way::AsItIs);
            }
        }
    }

    /// Focus whatever was last focused on the active workspace.
    pub(crate) fn sync_focus_to_active_workspace(&mut self, events: &mut Vec<WmEvent>) {
        match self.active_workspace_id() {
            Some(ws) => self.focus_workspace_by_id(ws, events),
            None => {
                if self.focused_node.take().is_some() {
                    events.push(WmEvent::FocusChanged { window: None });
                }
            }
        }
    }

    /// Switch to `ws` and focus what was last focused there.
    pub(crate) fn focus_workspace_by_id(&mut self, ws: WorkspaceId, events: &mut Vec<WmEvent>) {
        if let Some(id) = self.workspace_focus(ws).or_else(|| self.root_of(ws)) {
            self.set_focus(id, events);
        }
    }

    /// Give focus away when what has it is gone, hidden, or covered by a fullscreen container.
    pub(crate) fn refresh_focus(&mut self, events: &mut Vec<WmEvent>) {
        // Without an output nothing has the focus until one comes.
        let Some(ws) = self.active_workspace_id() else {
            return;
        };
        if let Some(global) = self.global_fullscreen() {
            let uncovered = self
                .focused_node
                .is_some_and(|n| self.obstructing_fullscreen(n).is_none());
            if !uncovered {
                self.set_focus(self.focus_inactive(global), events);
            }
            return;
        }
        let valid = self.focused_node.is_some_and(|n| {
            self.workspace_of(n) == Some(ws)
                && !self.is_scratchpad_hidden(n)
                && self.obstructing_fullscreen(n).is_none()
        }) && !self.is_workspace_empty(ws);
        if valid {
            self.reveal_focus();
        } else if self.focused_node.is_some() || !self.is_workspace_empty(ws) {
            match self.workspace_focus(ws) {
                Some(id) => self.set_focus(id, events),
                None => {
                    self.focused_node = None;
                    events.push(WmEvent::FocusChanged { window: None });
                }
            }
        }
    }

    /// The focused container may have moved: make sure it is in the visible tab of its parents and
    /// of its workspace.
    fn reveal_focus(&mut self) {
        let Some(focused) = self.focused_node else {
            return;
        };
        let hidden = std::iter::successors(Some(focused), |n| self.parent(*n)).any(|n| {
            self.parent(n)
                .is_some_and(|p| self.active_child(p) != Some(n))
        });
        if hidden {
            self.raw_focus_path(focused);
        }
    }

    /// After `removed` is gone: focus the last used window of the nearest of the containers that
    /// were `above` it, or remember that window there when `removed` was not focused.
    pub(crate) fn focus_after_removal(&mut self, removed: NodeId, above: &[NodeId]) {
        let next = above
            .iter()
            .filter(|n| self.containers.contains_key(n))
            .find_map(|n| {
                self.focus_inactive_window(*n)
                    .or_else(|| self.is_workspace_root(*n).then_some(*n))
            });
        if self.focused_node == Some(removed) {
            self.focused_node = None;
            // `refresh_focus` then finds it on top of the stack.
            if let Some(next) = next {
                self.raw_focus_path(next);
            }
        } else if let Some(next) = next.filter(|n| !self.is_workspace_root(*n)) {
            self.set_focus_inactive(next);
        }
    }

    /// Bring the floating container that `id` is in to the front.
    pub(crate) fn raise_floating(&mut self, id: NodeId) {
        if let Some(ws) = self.bring_to_front(id) {
            self.mark_dirty(ws);
        }
    }

    /// The same without a new layout, as nothing gets another place. Returns the workspace when
    /// its order changed.
    pub(crate) fn bring_to_front(&mut self, id: NodeId) -> Option<WorkspaceId> {
        let top = self.toplevel(id);
        let ws = self.workspace_of(top)?;
        let floating = &mut self.workspaces.get_mut(&ws)?.floating;
        let at = floating.iter().position(|n| *n == top)?;
        if at + 1 == floating.len() {
            return None;
        }
        floating[at..].rotate_left(1);
        Some(ws)
    }

    /// End fullscreen of whatever hides `id`, so that it can be focused: what covers all outputs,
    /// and then what covers the workspace.
    pub(crate) fn uncover(&mut self, id: NodeId, events: &mut Vec<WmEvent>) {
        while let Some(cover) = self.obstructing_fullscreen(id) {
            self.set_fullscreen(cover, FullscreenMode::None, events);
        }
    }
}
