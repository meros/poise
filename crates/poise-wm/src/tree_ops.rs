//! The container tree: queries, and the few primitives that every tree command is built on.
//!
//! Nothing outside this module changes `parent`, `children`, `workspace`, `floating` or the
//! floating and scratchpad lists of a live tree. The primitives keep these true:
//!
//! - parent and child links agree, and every container is reachable exactly once: from its
//!   workspace's root, from its floating list, or from the hidden scratchpad;
//! - all containers of a subtree have the workspace of its top;
//! - only the top of a floating tree has `floating` set;
//! - a workspace shows at most one fullscreen container, and the session at most one global one;
//! - nothing in the hidden scratchpad is fullscreen.
//!
//! [`WmState::detach`] can leave an empty branch behind; a command ends with
//! [`WmState::reap_empty`] on the old parent, as in sway.
//!
//! Primitives record what they touched in [`PendingChanges`]; the layout runs once per command.

use std::collections::{BTreeMap, BTreeSet};

use poise_math::Rect;

use crate::id::{NodeId, OutputId, WindowId, WorkspaceId};
use crate::state::WmState;
use crate::tree::{Container, ContainerKind, FullscreenMode, LayoutMode};

/// Work that tree changes leave for the end of a command (see `WmState::finish_changes`).
#[derive(Debug, Clone, Default)]
pub(crate) struct PendingChanges {
    /// Workspaces whose tiled/full layout must be recomputed.
    pub dirty_layout: BTreeSet<WorkspaceId>,
    /// Focus stack changed without requiring a tiled relayout.
    pub dirty_focus: bool,
    /// Windows that changed workspace, with the one they started on.
    pub moved: BTreeMap<WindowId, WorkspaceId>,
    /// Containers whose fullscreen state a primitive changed, with the one they started with.
    pub fullscreen: BTreeMap<NodeId, FullscreenMode>,
    /// The user moved [`WmState::lifted`]: the layout that follows is that move.
    pub lifts: bool,
}

/// Where a container is attached, so that another one can take its place.
#[derive(Debug, Clone, Copy)]
enum Place {
    Child {
        parent: NodeId,
        index: usize,
    },
    Floating {
        workspace: WorkspaceId,
        index: usize,
    },
    Hidden,
}

/// Queries.
impl WmState {
    pub(crate) fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.containers.get(&id)?.parent
    }

    pub(crate) fn children(&self, id: NodeId) -> &[NodeId] {
        self.containers.get(&id).map_or(&[], Container::children)
    }

    pub(crate) fn root_of(&self, ws: WorkspaceId) -> Option<NodeId> {
        self.workspaces.get(&ws).map(|w| w.root)
    }

    #[must_use]
    pub fn workspace_of(&self, id: NodeId) -> Option<WorkspaceId> {
        self.containers.get(&id).map(|c| c.workspace)
    }

    /// Whether `id` is the root branch that stands for a workspace itself.
    #[must_use]
    pub fn is_workspace_root(&self, id: NodeId) -> bool {
        self.workspace_of(id).and_then(|ws| self.root_of(ws)) == Some(id)
    }

    pub(crate) fn is_window(&self, id: NodeId) -> bool {
        self.containers.get(&id).is_some_and(Container::is_leaf)
    }

    pub(crate) fn layout_of(&self, id: NodeId) -> Option<LayoutMode> {
        self.containers.get(&id)?.layout_mode()
    }

    /// The containers `id` is listed with: its parent's children, or the floating list.
    pub(crate) fn siblings(&self, id: NodeId) -> &[NodeId] {
        let Some(c) = self.containers.get(&id) else {
            return &[];
        };
        if let Some(parent) = c.parent {
            return self.children(parent);
        }
        self.workspaces
            .get(&c.workspace)
            .map(|ws| ws.floating.as_slice())
            .filter(|list| list.contains(&id))
            .unwrap_or_default()
    }

    pub(crate) fn sibling_index(&self, id: NodeId) -> Option<usize> {
        self.siblings(id).iter().position(|s| *s == id)
    }

    /// Layout of the parent; for the top of a floating tree, that of its workspace.
    pub(crate) fn parent_layout(&self, id: NodeId) -> Option<LayoutMode> {
        let c = self.containers.get(&id)?;
        let parent = c.parent.or_else(|| self.root_of(c.workspace))?;
        self.layout_of(parent)
    }

    /// The ancestor (or `id` itself) directly below its workspace.
    #[must_use]
    pub fn toplevel(&self, id: NodeId) -> NodeId {
        let mut top = id;
        while let Some(parent) = self.parent(top) {
            if self.is_workspace_root(parent) {
                break;
            }
            top = parent;
        }
        top
    }

    /// Whether `id` sits directly in its workspace's tiling (sway: a container with no parent).
    pub(crate) fn is_at_workspace_level(&self, id: NodeId) -> bool {
        self.parent(id).is_none_or(|p| self.is_workspace_root(p))
    }

    /// The parent, unless that is the workspace itself.
    pub(crate) fn parent_container(&self, id: NodeId) -> Option<NodeId> {
        self.parent(id).filter(|p| !self.is_workspace_root(*p))
    }

    /// Whether `ancestor` is strictly above `id`.
    #[must_use]
    pub fn has_ancestor(&self, id: NodeId, ancestor: NodeId) -> bool {
        std::iter::successors(self.parent(id), |n| self.parent(*n)).any(|n| n == ancestor)
    }

    /// The user moves `id`.
    pub(crate) fn lift(&mut self, id: NodeId) {
        self.lifted = Some(id);
        self.pending.lifts = true;
    }

    /// Whether `id` is on its way because the user moved it, and not because the layout changed
    /// again since.
    #[must_use]
    pub fn is_passing(&self, id: NodeId) -> bool {
        self.passes && self.is_lifted(id)
    }

    /// Whether `id` is the container the user moved last, or inside of it.
    #[must_use]
    pub fn is_lifted(&self, id: NodeId) -> bool {
        self.lifted
            .is_some_and(|l| l == id || self.has_ancestor(id, l))
    }

    /// `id` and everything below it, parents first.
    #[must_use]
    pub fn subtree(&self, id: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut stack = vec![id];
        while let Some(n) = stack.pop() {
            out.push(n);
            stack.extend(self.children(n).iter().rev());
        }
        out
    }

    /// Windows at or below `id`, in tree order.
    #[must_use]
    pub fn windows_under(&self, id: NodeId) -> Vec<WindowId> {
        self.subtree(id)
            .into_iter()
            .filter_map(|n| self.containers.get(&n)?.as_leaf().map(|m| m.window))
            .collect()
    }

    /// Every container shown on `ws`, without its root: tiled ones first, then floating ones.
    pub(crate) fn workspace_nodes(&self, ws: WorkspaceId) -> Vec<NodeId> {
        let Some(w) = self.workspaces.get(&ws) else {
            return Vec::new();
        };
        let mut out = self.subtree(w.root);
        out.remove(0);
        for &f in &w.floating {
            out.extend(self.subtree(f));
        }
        out
    }

    /// The windows on `ws`: the tiled ones in tree order, then the floating ones.
    #[must_use]
    pub fn windows_on(&self, ws: WorkspaceId) -> Vec<WindowId> {
        let nodes = self.workspace_nodes(ws).into_iter();
        nodes
            .filter_map(|n| Some(self.containers.get(&n)?.as_leaf()?.window))
            .collect()
    }

    pub(crate) fn is_workspace_empty(&self, ws: WorkspaceId) -> bool {
        self.workspaces
            .get(&ws)
            .is_none_or(|w| w.floating.is_empty() && self.children(w.root).is_empty())
    }

    /// Whether `id` floats, by itself or inside a floating container.
    #[must_use]
    pub fn is_floating(&self, id: NodeId) -> bool {
        self.containers
            .get(&self.toplevel(id))
            .is_some_and(|c| c.floating)
    }

    pub(crate) fn is_floating_toplevel(&self, id: NodeId) -> bool {
        self.containers.get(&id).is_some_and(|c| c.floating)
    }

    /// Whether `id` follows its output's active workspace (only floating containers can).
    #[must_use]
    pub fn is_sticky(&self, id: NodeId) -> bool {
        self.containers
            .get(&self.toplevel(id))
            .is_some_and(|c| c.floating && c.sticky)
    }

    /// Whether `id` is in the scratchpad and not shown on any workspace now.
    #[must_use]
    pub fn is_scratchpad_hidden(&self, id: NodeId) -> bool {
        let top = self.toplevel(id);
        self.scratchpad.contains(&top)
            && self
                .workspaces
                .get(&self.containers[&top].workspace)
                .is_none_or(|ws| !ws.floating.contains(&top))
    }

    /// The containers in the scratchpad that no workspace shows: the first put away comes first.
    pub fn put_away(&self) -> impl Iterator<Item = NodeId> + '_ {
        let all = self.scratchpad.iter().copied();
        all.filter(|id| self.is_scratchpad_hidden(*id))
    }

    /// Whether `id` is in the scratchpad, and is seen when the container that it is in there is:
    /// not behind another tab.
    #[must_use]
    pub fn is_front_put_away(&self, id: NodeId) -> bool {
        self.is_scratchpad_hidden(id) && self.has_own_place(id)
    }

    /// Fullscreen state of exactly this container.
    pub(crate) fn fullscreen_mode(&self, id: NodeId) -> FullscreenMode {
        self.containers
            .get(&id)
            .map_or(FullscreenMode::None, |c| c.fullscreen)
    }

    /// The container covering the output of `ws`, if any.
    pub(crate) fn fullscreen_on(&self, ws: WorkspaceId) -> Option<NodeId> {
        self.containers
            .values()
            .find(|c| {
                c.workspace == ws
                    && c.fullscreen == FullscreenMode::Workspace
                    && !self.is_scratchpad_hidden(c.id)
            })
            .map(|c| c.id)
    }

    /// The container covering all outputs, if any.
    pub(crate) fn global_fullscreen(&self) -> Option<NodeId> {
        self.containers
            .values()
            .find(|c| c.fullscreen == FullscreenMode::Global)
            .map(|c| c.id)
    }

    /// Something fullscreen covers `output`: on its visible workspace, or on all outputs.
    #[must_use]
    pub fn is_output_covered(&self, output: OutputId) -> bool {
        self.global_fullscreen().is_some()
            || self
                .outputs
                .get(&output)
                .is_some_and(|o| self.fullscreen_on(o.active_workspace).is_some())
    }

    /// The nearest container at or above `id` that is fullscreen.
    #[must_use]
    pub fn fullscreen_ancestor(&self, id: NodeId) -> Option<NodeId> {
        std::iter::successors(Some(id), |n| self.parent(*n))
            .find(|n| self.fullscreen_mode(*n).is_fullscreen())
    }

    /// `id` floats and is a dialog, or a dialog of a dialog, of a window in `container`.
    pub(crate) fn is_dialog_of(&self, id: NodeId, container: NodeId) -> bool {
        let parent = |id: NodeId| -> Option<NodeId> {
            let window = self.containers.get(&id)?.as_leaf()?.transient_for?;
            self.window_to_node.get(&window).copied()
        };
        self.is_floating_toplevel(id)
            && std::iter::successors(parent(id), |n| parent(*n))
                // Clients can make a loop.
                .take(self.window_to_node.len())
                .any(|n| n == container || self.has_ancestor(n, container))
    }

    /// `id` is a dialog that shows above the fullscreen window it belongs to.
    #[must_use]
    pub fn is_above_fullscreen(&self, id: NodeId) -> bool {
        self.global_fullscreen()
            .or_else(|| self.fullscreen_on(self.workspace_of(id)?))
            .is_some_and(|f| self.is_dialog_of(id, f))
    }

    /// The fullscreen container that hides `id`, if any.
    pub(crate) fn obstructing_fullscreen(&self, id: NodeId) -> Option<NodeId> {
        let hides =
            |f: &NodeId| *f != id && !self.has_ancestor(id, *f) && !self.is_dialog_of(id, *f);
        if let Some(global) = self.global_fullscreen() {
            return Some(global).filter(hides);
        }
        // The workspace itself stays focusable below its fullscreen container.
        self.fullscreen_on(self.workspace_of(id)?)
            .filter(|_| !self.is_workspace_root(id))
            .filter(hides)
    }
}

/// Primitives.
impl WmState {
    pub(crate) fn mark_dirty(&mut self, ws: WorkspaceId) {
        self.pending.dirty_layout.insert(ws);
    }

    pub(crate) fn mark_dirty_focus(&mut self) {
        self.pending.dirty_focus = true;
    }

    pub(crate) fn mark_node_dirty(&mut self, id: NodeId) {
        if let Some(ws) = self.workspace_of(id) {
            self.mark_dirty(ws);
        }
    }

    pub(crate) fn set_layout(&mut self, id: NodeId, mode: LayoutMode) {
        if let Some(ContainerKind::Branch { layout, .. }) =
            self.containers.get_mut(&id).map(|c| &mut c.kind)
        {
            *layout = mode;
            self.mark_node_dirty(id);
        }
    }

    /// Forget a container's size, so that layout gives it a fair share.
    pub(crate) fn reset_size(&mut self, id: NodeId) {
        if let Some(c) = self.containers.get_mut(&id) {
            c.width_fraction = 0.0;
            c.height_fraction = 0.0;
        }
    }

    fn children_mut(&mut self, id: NodeId) -> Option<&mut Vec<NodeId>> {
        match &mut self.containers.get_mut(&id)?.kind {
            ContainerKind::Branch { children, .. } => Some(children),
            ContainerKind::Leaf(_) => None,
        }
    }

    fn set_subtree_workspace(&mut self, id: NodeId, ws: WorkspaceId) {
        let nodes = self.subtree(id);
        for &n in &nodes {
            let Some(c) = self.containers.get_mut(&n) else {
                continue;
            };
            let from = std::mem::replace(&mut c.workspace, ws);
            if from != ws
                && let ContainerKind::Leaf(meta) = &c.kind
            {
                self.pending.moved.entry(meta.window).or_insert(from);
            }
        }
        // The arriving fullscreen container wins over the one that was here.
        if let Some(&arrived) = nodes
            .iter()
            .find(|n| self.fullscreen_mode(**n) == FullscreenMode::Workspace)
        {
            self.end_other_fullscreen(arrived);
        }
        self.mark_dirty(ws);
    }

    /// Set the fullscreen state of exactly `id`; `finish_changes` announces it.
    fn put_fullscreen(&mut self, id: NodeId, mode: FullscreenMode) {
        if let Some(c) = self.containers.get_mut(&id)
            && c.fullscreen != mode
        {
            let before = std::mem::replace(&mut c.fullscreen, mode);
            self.pending.fullscreen.entry(id).or_insert(before);
            self.mark_node_dirty(id);
        }
    }

    /// `id` covers its workspace, or all outputs: nothing else does that in the same way.
    fn end_other_fullscreen(&mut self, id: NodeId) {
        let mode = self.fullscreen_mode(id);
        let rivals = match (mode, self.workspace_of(id)) {
            (FullscreenMode::Workspace, Some(ws)) => self.workspace_nodes(ws),
            (FullscreenMode::Global, _) => self.containers.keys().copied().collect(),
            _ => return,
        };
        for other in rivals {
            if other != id && self.fullscreen_mode(other) == mode {
                self.put_fullscreen(other, FullscreenMode::None);
                self.restore_floating_place(other);
            }
        }
    }

    /// End fullscreen of `id` and of everything in it.
    fn end_fullscreen_within(&mut self, id: NodeId) {
        for n in self.subtree(id) {
            self.put_fullscreen(n, FullscreenMode::None);
        }
    }

    /// Make the tree of another build keep the rules about fullscreen: what shows now stays.
    pub(crate) fn repair_fullscreen(&mut self) {
        for id in self.scratchpad.clone() {
            if self.is_scratchpad_hidden(id) {
                self.end_fullscreen_within(id);
            }
        }
        let workspaces: Vec<WorkspaceId> = self.workspaces.keys().copied().collect();
        let shown = workspaces.into_iter().map(|ws| self.fullscreen_on(ws));
        let shown: Vec<NodeId> = shown.chain([self.global_fullscreen()]).flatten().collect();
        for id in shown {
            self.end_other_fullscreen(id);
        }
    }

    /// Take `id` out of its parent or floating list. The caller attaches it again or removes it.
    pub(crate) fn detach(&mut self, id: NodeId) {
        let Some(c) = self.containers.get_mut(&id) else {
            return;
        };
        let (parent, ws) = (c.parent.take(), c.workspace);
        if let Some(list) = parent.and_then(|p| self.children_mut(p)) {
            list.retain(|n| *n != id);
        } else if let Some(w) = self.workspaces.get_mut(&ws) {
            w.floating.retain(|n| *n != id);
        }
        self.mark_dirty(ws);
    }

    /// Move `id` (with everything below it) to position `index` among the children of `parent`.
    pub(crate) fn insert_child(&mut self, parent: NodeId, id: NodeId, index: usize) {
        self.detach(id);
        let Some(ws) = self.workspace_of(parent) else {
            return;
        };
        let Some(list) = self.children_mut(parent) else {
            return;
        };
        list.insert(index.min(list.len()), id);
        if let Some(c) = self.containers.get_mut(&id) {
            c.parent = Some(parent);
            c.floating = false;
            c.maximised = false;
        }
        self.set_subtree_workspace(id, ws);
    }

    pub(crate) fn add_child(&mut self, parent: NodeId, id: NodeId) {
        self.insert_child(parent, id, usize::MAX);
    }

    fn insert_floating(&mut self, ws: WorkspaceId, id: NodeId, index: usize) {
        self.detach(id);
        let Some(w) = self.workspaces.get_mut(&ws) else {
            return;
        };
        w.floating.insert(index.min(w.floating.len()), id);
        if let Some(c) = self.containers.get_mut(&id) {
            c.floating = true;
        }
        self.set_subtree_workspace(id, ws);
    }

    /// Put `id` on top of the floating containers of `ws`.
    pub(crate) fn add_floating(&mut self, ws: WorkspaceId, id: NodeId) {
        self.insert_floating(ws, id, usize::MAX);
    }

    /// Take `id` off its workspace and keep it, floating, in the hidden scratchpad.
    pub(crate) fn detach_to_scratchpad(&mut self, id: NodeId) {
        self.detach(id);
        if let Some(c) = self.containers.get_mut(&id) {
            c.floating = true;
        }
        self.scratchpad.retain(|n| *n != id);
        self.scratchpad.push(id);
    }

    /// Change the workspace that a hidden scratchpad container remembers.
    pub(crate) fn rehome_hidden(&mut self, id: NodeId, ws: WorkspaceId) {
        for n in self.subtree(id) {
            if let Some(c) = self.containers.get_mut(&n) {
                c.workspace = ws;
            }
        }
    }

    /// Put `id` next to `fixed`, in whatever list that is in.
    pub(crate) fn add_sibling(&mut self, fixed: NodeId, id: NodeId, after: bool) {
        self.detach(id);
        match self.place_of(fixed) {
            Place::Child { parent, index } => {
                self.insert_child(parent, id, index + usize::from(after));
            }
            Place::Floating { workspace, index } => {
                self.insert_floating(workspace, id, index + usize::from(after));
            }
            Place::Hidden => {}
        }
    }

    /// Insert `id` directly below the workspace. With `workspace_layout tabbed|stacking` it goes
    /// into a new container of that layout, which is then what is returned.
    pub(crate) fn insert_tiling(&mut self, ws: WorkspaceId, id: NodeId, index: usize) -> NodeId {
        let Some(root) = self.root_of(ws) else {
            return id;
        };
        self.insert_child(root, id, index);
        if self.default_layout.is_split() {
            id
        } else {
            self.wrap(id, self.default_layout)
        }
    }

    pub(crate) fn add_tiling(&mut self, ws: WorkspaceId, id: NodeId) -> NodeId {
        self.insert_tiling(ws, id, usize::MAX)
    }

    fn place_of(&self, id: NodeId) -> Place {
        let index = self.sibling_index(id).unwrap_or(usize::MAX);
        match self.containers.get(&id) {
            Some(c) => match c.parent {
                Some(parent) => Place::Child { parent, index },
                None if self.is_scratchpad_hidden(id) => Place::Hidden,
                None => Place::Floating {
                    workspace: c.workspace,
                    index,
                },
            },
            None => Place::Hidden,
        }
    }

    /// A new branch that is not attached yet.
    fn new_branch(&mut self, ws: WorkspaceId, layout: LayoutMode) -> NodeId {
        let id = self.alloc_node_id();
        self.containers
            .insert(id, Container::new_branch(id, ws, layout));
        id
    }

    /// Give `new` the place of `old`: position, size, floating, scratchpad and fullscreen state.
    /// `old` ends up detached.
    pub(crate) fn replace(&mut self, old: NodeId, new: NodeId) {
        let Some(before) = self.containers.get(&old).cloned() else {
            return;
        };
        self.detach(new);
        let outer = self.floating_place(old);
        let place = self.place_of(old);
        self.put_fullscreen(old, FullscreenMode::None);
        self.detach(old);
        if let Some(c) = self.containers.get_mut(&old) {
            c.floating = false;
        }
        match place {
            Place::Child { parent, index } => self.insert_child(parent, new, index),
            Place::Floating { workspace, index } => self.insert_floating(workspace, new, index),
            Place::Hidden => {
                self.end_fullscreen_within(new);
                self.set_subtree_workspace(new, before.workspace);
            }
        }
        if let Some(slot) = self.scratchpad.iter_mut().find(|n| **n == old) {
            *slot = new;
        }
        if let Some(c) = self.containers.get_mut(&new) {
            c.width_fraction = before.width_fraction;
            c.height_fraction = before.height_fraction;
            c.rect = before.rect;
            c.floating = before.floating;
            c.float_reason = before.float_reason;
            c.scratchpad_area = before.scratchpad_area;
        }
        if before.floating {
            // The frames of the two may differ.
            self.set_floating_outer(new, outer);
            if let Some(c) = self.containers.get_mut(&new) {
                c.maximised = before.maximised;
            }
        }
        // The place is what is fullscreen, so this wins over anything inside `new`.
        if before.fullscreen.is_fullscreen() {
            self.put_fullscreen(new, before.fullscreen);
            self.end_other_fullscreen(new);
        }
    }

    /// Put a new branch in the place of `id`, with `id` as its only child.
    pub(crate) fn wrap(&mut self, id: NodeId, layout: LayoutMode) -> NodeId {
        let Some((ws, seq)) = self.containers.get(&id).map(|c| (c.workspace, c.focus_seq)) else {
            return id;
        };
        let branch = self.new_branch(ws, layout);
        self.replace(id, branch);
        self.add_child(branch, id);
        self.reset_size(id);
        self.hand_over_sticky(id, branch);
        if let Some(c) = self.containers.get_mut(&branch) {
            c.focus_seq = seq;
        }
        if self.focused_node == Some(id) {
            self.raw_focus(branch);
            self.raw_focus(id);
        }
        branch
    }

    /// Move all tiled containers of `ws` into one new branch with the workspace's layout.
    pub(crate) fn wrap_children(&mut self, ws: WorkspaceId) -> Option<NodeId> {
        let root = self.root_of(ws)?;
        let layout = self.layout_of(root)?;
        let children = self.children(root).to_vec();
        let seq = children
            .iter()
            .filter_map(|n| self.containers.get(n))
            .map(|c| c.focus_seq)
            .max()?;
        let branch = self.new_branch(ws, layout);
        for id in children {
            self.add_child(branch, id);
        }
        self.insert_child(root, branch, 0);
        if let Some(c) = self.containers.get_mut(&branch) {
            c.focus_seq = seq;
        }
        Some(branch)
    }

    /// One container with everything tiled on `ws`, for a command on the workspace itself that
    /// needs a container: the only child if there is one, else a new branch around them all. It
    /// takes over the focus of the workspace. `None` when nothing is tiled there.
    pub(crate) fn tiled_group(&mut self, ws: WorkspaceId) -> Option<NodeId> {
        let root = self.root_of(ws)?;
        let group = if let [only] = *self.children(root) {
            only
        } else {
            let group = self.wrap_children(ws)?;
            self.set_layout(root, LayoutMode::SplitH);
            group
        };
        if self.focused_node == Some(root) {
            self.raw_focus(group);
            self.focused_node = Some(group);
        }
        Some(group)
    }

    /// Make the children of `branch` the tiled containers of the empty workspace `ws`, which
    /// also takes the layout of `branch`.
    pub(crate) fn unwrap_children(&mut self, ws: WorkspaceId, branch: NodeId) {
        let Some(root) = self.root_of(ws) else {
            return;
        };
        if let Some(layout) = self.layout_of(branch) {
            self.set_layout(root, layout);
        }
        for id in self.children(branch).to_vec() {
            self.add_child(root, id);
        }
        self.mark_dirty(ws);
    }

    /// Remove a container for good. Focus goes to what sway would pick (see `focus_after_removal`).
    pub(crate) fn remove_container(&mut self, id: NodeId) {
        let above: Vec<NodeId> = std::iter::successors(
            self.parent(id).or_else(|| {
                // A floating container's parent is the workspace.
                let c = self.containers.get(&id)?;
                (c.floating && !self.is_scratchpad_hidden(id))
                    .then(|| self.root_of(c.workspace))
                    .flatten()
            }),
            |n| self.parent(*n),
        )
        .collect();
        self.detach(id);
        self.scratchpad.retain(|n| *n != id);
        self.containers.remove(&id);
        self.focus_after_removal(id, &above);
    }

    /// Remove `id` if it is a branch without children, and then its parents likewise.
    pub(crate) fn reap_empty(&mut self, id: NodeId) {
        let mut next = Some(id);
        while let Some(id) = next {
            let removable = self
                .containers
                .get(&id)
                .is_some_and(|c| !c.is_leaf() && c.children().is_empty())
                && !self.is_workspace_root(id);
            if !removable {
                return;
            }
            next = self.parent(id);
            self.remove_container(id);
        }
    }

    /// Replace `id` by its only child, and then its parents likewise.
    pub(crate) fn flatten(&mut self, id: NodeId) {
        let mut next = Some(id);
        while let Some(id) = next {
            let [only] = *self.children(id) else {
                return;
            };
            if self.is_workspace_root(id) {
                return;
            }
            next = self.parent(id);
            self.dissolve(id, only);
        }
    }

    /// Put `child` in the place of its parent `branch` and remove `branch`.
    pub(crate) fn dissolve(&mut self, branch: NodeId, child: NodeId) {
        self.replace(branch, child);
        self.hand_over_sticky(branch, child);
        self.remove_container(branch);
    }

    /// Sticky belongs to the top of a floating tree, so it goes along when the top changes.
    fn hand_over_sticky(&mut self, from: NodeId, to: NodeId) {
        if !self.is_floating_toplevel(to) {
            return;
        }
        let sticky = self
            .containers
            .get_mut(&from)
            .is_some_and(|c| std::mem::take(&mut c.sticky));
        if let Some(c) = self.containers.get_mut(&to) {
            c.sticky |= sticky;
        }
    }

    /// Remove redundant pairs of nested splits, such as `H[V[H[a b]]]`, everywhere in `ws`.
    pub(crate) fn squash(&mut self, ws: WorkspaceId) {
        if let Some(root) = self.root_of(ws) {
            self.squash_children(root);
        }
    }

    fn squash_children(&mut self, id: NodeId) {
        let mut index = 0;
        while let Some(&child) = self.children(id).get(index) {
            index += self.squash_container(child);
        }
    }

    /// Returns how many siblings are now where `id` was.
    fn squash_container(&mut self, id: NodeId) -> usize {
        let [child] = *self.children(id) else {
            self.squash_children(id);
            return 1;
        };
        let layouts = (
            self.parent_layout(id),
            self.layout_of(id),
            self.layout_of(child),
        );
        let redundant = matches!(
            layouts,
            (Some(outer), Some(middle), Some(inner))
                if middle.is_split()
                    && inner.is_split()
                    && middle.is_horizontal() != inner.is_horizontal()
                    && outer.is_horizontal() == inner.is_horizontal()
        );
        let (Some(parent), Some(index)) = (self.parent(id), self.sibling_index(id)) else {
            return 1;
        };
        if !redundant {
            self.squash_children(id);
            return 1;
        }
        let inner = self.children(child).to_vec();
        for (offset, &grandchild) in inner.iter().enumerate() {
            self.insert_child(parent, grandchild, index + offset);
        }
        self.reap_empty(child);
        inner.len()
    }

    /// Exchange the places, sizes and fullscreen states of two containers; neither may contain the
    /// other.
    pub(crate) fn swap_places(&mut self, a: NodeId, b: NodeId) {
        let (Some(ws_a), Some(ws_b)) = (self.workspace_of(a), self.workspace_of(b)) else {
            return;
        };
        // As in sway, both are fullscreen again only when they are where they belong.
        let modes = [(b, self.fullscreen_mode(a)), (a, self.fullscreen_mode(b))];
        self.put_fullscreen(a, FullscreenMode::None);
        self.put_fullscreen(b, FullscreenMode::None);
        // A stand-in keeps the place of `a` while `a` moves to that of `b`.
        let stand_in = self.new_branch(ws_a, LayoutMode::SplitH);
        self.replace(a, stand_in);
        self.replace(b, a);
        self.replace(stand_in, b);
        self.containers.remove(&stand_in);
        for (id, mode) in modes {
            if !mode.is_fullscreen() {
                continue;
            }
            if let Some(global) = self.global_fullscreen() {
                self.put_fullscreen(global, FullscreenMode::None);
                self.restore_floating_place(global);
            }
            self.put_fullscreen(id, mode);
            self.end_other_fullscreen(id);
        }
        self.mark_dirty(ws_a);
        self.mark_dirty(ws_b);
    }
}

/// The checks behind [`WmState::check_invariants`].
impl WmState {
    /// Audit all structural and geometric invariants of the WM tree.
    pub fn check_invariants(&self) -> Result<(), String> {
        self.audit_recent()?;
        let mut reachable = BTreeSet::new();
        for (ws_id, ws) in &self.workspaces {
            let root = self
                .containers
                .get(&ws.root)
                .ok_or_else(|| format!("workspace {ws_id} missing root {}", ws.root))?;
            if root.parent.is_some() || root.is_leaf() || root.floating {
                return Err(format!("workspace {ws_id} root is not a top-level branch"));
            }
            if root.fullscreen.is_fullscreen() {
                return Err(format!("workspace {ws_id} root is fullscreen"));
            }
            self.audit_subtree(ws.root, None, *ws_id, &mut reachable)?;
            self.audit_order(*ws_id)?;
            for &f in &ws.floating {
                self.audit_floating(f, *ws_id, &mut reachable)?;
            }
            let covering = self
                .workspace_nodes(*ws_id)
                .into_iter()
                .filter(|n| self.fullscreen_mode(*n) == FullscreenMode::Workspace)
                .count();
            if covering > 1 {
                return Err(format!("{covering} fullscreen containers on {ws_id}"));
            }
        }

        for (index, &id) in self.scratchpad.iter().enumerate() {
            if self.scratchpad[..index].contains(&id) {
                return Err(format!("scratchpad lists {id} twice"));
            }
            let c = self
                .containers
                .get(&id)
                .ok_or_else(|| format!("missing scratchpad node {id}"))?;
            if !self.workspaces.contains_key(&c.workspace) {
                return Err(format!("scratchpad node {id} remembers a dead workspace"));
            }
            if self.is_scratchpad_hidden(id) {
                self.audit_floating(id, c.workspace, &mut reachable)?;
                let mut inside = self.subtree(id).into_iter();
                if let Some(n) = inside.find(|n| self.fullscreen_mode(*n).is_fullscreen()) {
                    return Err(format!("{n} is fullscreen in the hidden scratchpad"));
                }
            } else if !c.floating {
                return Err(format!("scratchpad node {id} is tiled"));
            }
        }
        if reachable.len() != self.containers.len() {
            return Err(format!(
                "orphan containers detected: {} reachable vs {} total",
                reachable.len(),
                self.containers.len()
            ));
        }
        let globals = self
            .containers
            .values()
            .filter(|c| c.fullscreen == FullscreenMode::Global)
            .count();
        if globals > 1 {
            return Err(format!("{globals} global fullscreen containers"));
        }

        let mut windows = 0;
        for c in self.containers.values() {
            if let Some(meta) = c.as_leaf() {
                windows += 1;
                if self.window_to_node.get(&meta.window) != Some(&c.id) {
                    return Err(format!("window_to_node mismatch for {}", meta.window));
                }
            }
        }
        if windows != self.window_to_node.len() {
            return Err("window_to_node count does not match leaf count".to_string());
        }
        self.audit_focus()
    }

    fn audit_focus(&self) -> Result<(), String> {
        let Some(ws) = self.active_workspace_id() else {
            return Ok(());
        };
        let Some(id) = self.focused_node else {
            return if self.is_workspace_empty(ws) {
                Ok(())
            } else {
                Err("active workspace has windows but focused_node is None".to_string())
            };
        };
        if !self.containers.contains_key(&id) {
            return Err(format!("focused_node {id} does not exist"));
        }
        if self.is_scratchpad_hidden(id) {
            return Err(format!("focused_node {id} is hidden in the scratchpad"));
        }
        if let Some(cover) = self.obstructing_fullscreen(id) {
            return Err(format!("focused_node {id} is hidden by fullscreen {cover}"));
        }
        Ok(())
    }

    fn audit_floating(
        &self,
        id: NodeId,
        ws: WorkspaceId,
        reachable: &mut BTreeSet<NodeId>,
    ) -> Result<(), String> {
        if !self.is_floating_toplevel(id) {
            return Err(format!("{id} is in a floating list but not floating"));
        }
        self.audit_subtree(id, None, ws, reachable)
    }

    fn audit_subtree(
        &self,
        id: NodeId,
        parent: Option<NodeId>,
        ws: WorkspaceId,
        reachable: &mut BTreeSet<NodeId>,
    ) -> Result<(), String> {
        if !reachable.insert(id) {
            return Err(format!("cycle or duplicate reference to {id}"));
        }
        let node = self
            .containers
            .get(&id)
            .ok_or_else(|| format!("dangling child pointer {id}"))?;
        if node.parent != parent {
            return Err(format!(
                "node {id} parent mismatch: {:?} != {parent:?}",
                node.parent
            ));
        }
        if node.workspace != ws {
            return Err(format!("node {id} workspace mismatch"));
        }
        if parent.is_some() && node.floating {
            return Err(format!("node {id} floats inside another container"));
        }
        let ContainerKind::Branch { layout, children } = &node.kind else {
            return Ok(());
        };
        if children.is_empty() && !self.is_workspace_root(id) {
            return Err(format!("empty branch {id}"));
        }
        for &child in children {
            self.audit_subtree(child, Some(id), ws, reachable)?;
        }
        self.audit_split_geometry(id, *layout, children)
    }

    fn audit_split_geometry(
        &self,
        id: NodeId,
        layout: LayoutMode,
        children: &[NodeId],
    ) -> Result<(), String> {
        // Hidden containers are laid out when they are shown.
        let hidden = self.is_scratchpad_hidden(id);
        if hidden
            || !self.has_titles(id)
            || !layout.is_split()
            || self.containers[&id].rect.is_empty()
        {
            return Ok(());
        }
        let parts: Vec<&Container> = children
            .iter()
            .filter_map(|n| self.containers.get(n))
            .collect();
        let total: f32 = parts
            .iter()
            .map(|c| {
                if layout.is_horizontal() {
                    c.width_fraction
                } else {
                    c.height_fraction
                }
            })
            .sum();
        if !parts.is_empty() && (total - 1.0).abs() > 1e-3 {
            return Err(format!("children of {id} take {total} of it, not 1"));
        }
        let rects: Vec<Rect> = parts
            .iter()
            .filter(|c| !c.fullscreen.is_fullscreen())
            .map(|c| c.rect)
            .collect();
        for (i, a) in rects.iter().enumerate() {
            for b in &rects[i + 1..] {
                if a.intersection(*b).is_some_and(|o| o.w > 0.5 && o.h > 0.5) {
                    return Err(format!(
                        "overlapping tiled siblings in {id}: {a:?} vs {b:?}"
                    ));
                }
            }
        }
        Ok(())
    }
}
