//! The drop of a dragged tile: [`WmCommand::DropWindow`](crate::command::WmCommand::DropWindow).

use poise_math::{Point, Rect};

use super::CommandResult;
use crate::command::{CommandError, Direction};
use crate::id::{NodeId, WindowId, WorkspaceId};
use crate::state::{ContainerChange, WmEvent, WmState};
use crate::tiled_drop::DropTarget;
use crate::tree::LayoutMode;

impl WmState {
    /// Put `window` where `target` says. On a workspace that is shown it gets the focus; the user
    /// stays where they are when it goes to another, as with `move container to workspace`.
    pub(super) fn drop_window(
        &mut self,
        window: WindowId,
        target: DropTarget,
        events: &mut Vec<WmEvent>,
    ) -> CommandResult {
        let gone = || CommandError::failed("The place to drop the window at is gone");
        let Some(&id) = self.window_to_node.get(&window) else {
            return Err(CommandError::failed("No such window"));
        };
        let tiled = !matches!(
            target,
            DropTarget::NewWorkspace(_) | DropTarget::Place { .. }
        );
        if tiled && !self.is_draggable_tile(window) {
            return Err(CommandError::failed("Only a tiled window can be dropped"));
        }
        if !self.is_carriable(window) {
            return Err(CommandError::failed("The window can't be moved now"));
        }
        let from = self.workspace_of(id).ok_or_else(gone)?;
        let old_parent = self.parent(id);
        match target {
            DropTarget::Workspace(ws) => {
                if ws == from || !self.workspaces.contains_key(&ws) {
                    return Err(gone());
                }
                self.move_to_workspace_node(id, ws);
            }
            DropTarget::Beside { container, side } => {
                let ws = self.workspace_of(container).ok_or_else(gone)?;
                if container == id || self.is_floating(container) {
                    return Err(gone());
                }
                if self.is_flat(ws) {
                    self.drop_in_flat_order(id, container, side, from, ws);
                } else if self.is_workspace_root(container) {
                    self.drop_beside_all(id, ws, container, side);
                } else {
                    self.drop_beside(id, container, side);
                }
            }
            DropTarget::Swap(other) => {
                let ws = self.workspace_of(other).ok_or_else(gone)?;
                if other == id || !self.is_window(other) || self.is_floating(other) {
                    return Err(gone());
                }
                let swap = |wm: &mut Self, ws| {
                    wm.with_engine(ws, |engine, view| engine.swap_windows(view, id, other))
                        .unwrap_or(false)
                };
                let by_engine = swap(self, from);
                if ws != from {
                    swap(self, ws);
                    self.swap_places(id, other);
                } else if !by_engine {
                    self.swap_places(id, other);
                }
                self.mark_dirty(from);
                self.mark_dirty(ws);
            }
            DropTarget::NewWorkspace(output) => {
                if !self.outputs.contains_key(&output) || self.is_sticky(id) {
                    return Err(gone());
                }
                let name = self.free_workspace_name(output);
                let ws = self.create_workspace_on(name, output);
                self.move_to_workspace_node(id, ws);
            }
            DropTarget::Place { workspace, x, y } => {
                if !self.is_floating_toplevel(id) || !self.workspaces.contains_key(&workspace) {
                    return Err(gone());
                }
                if workspace != from {
                    // It follows the user on its output, whatever workspace that shows.
                    if self.is_sticky(id) && !self.is_workspace_shown(workspace) {
                        return Err(gone());
                    }
                    self.move_to_workspace_node(id, workspace);
                }
                // On another workspace it may be a tile.
                if self.is_floating_toplevel(id) {
                    let size = self.floating_place(id).size();
                    let at = Point::new(x as f32, y as f32);
                    self.set_floating_outer(id, Rect::from_origin_size(at, size));
                }
            }
        }
        let to = self.workspace_of(id).ok_or_else(gone)?;
        self.stay_after_move(id, (from, old_parent), to, events);
        self.announce(id, ContainerChange::Move, events);
        Ok(())
    }

    /// `id` went from a workspace and a parent there to `to`, and the user stays where they are:
    /// it gets the focus only on a workspace that a screen shows.
    pub(super) fn stay_after_move(
        &mut self,
        id: NodeId,
        (from, old_parent): (WorkspaceId, Option<NodeId>),
        to: WorkspaceId,
        events: &mut Vec<WmEvent>,
    ) {
        let focused = (self.focused_node).filter(|f| *f == id || self.has_ancestor(*f, id));
        let shown = self.is_workspace_shown(to);
        let next = (focused.is_some() && !shown).then(|| self.focus_left_behind(from, old_parent));
        if let Some(parent) = old_parent {
            self.reap_empty(parent);
        }
        let moved = focused.unwrap_or(id);
        if shown {
            self.set_focus(moved, events);
        } else {
            self.set_focus_inactive(moved);
        }
        if let Some(next) = next.flatten() {
            self.set_focus(next, events);
        }
        self.lifted = Some(id);
    }

    /// To a side of everything tiled on `ws`.
    pub(super) fn drop_beside_all(
        &mut self,
        id: NodeId,
        ws: WorkspaceId,
        root: NodeId,
        side: Direction,
    ) {
        self.detach(id);
        self.reset_size(id);
        let layout = self.layout_of(root).unwrap_or(LayoutMode::SplitH);
        if !(layout.is_split() && layout.is_parallel_to(side)) {
            if !layout.turns_for(self.children(root).len()) {
                self.wrap_children(ws);
            }
            self.set_layout(root, LayoutMode::along(side));
        }
        let index = if side.is_forward() { usize::MAX } else { 0 };
        self.insert_child(root, id, index);
    }

    /// To a side of `fixed`, which is split when the containers around it lie the other way.
    fn drop_beside(&mut self, id: NodeId, fixed: NodeId, side: Direction) {
        let Some(parent) = self.parent(fixed) else {
            return;
        };
        if self.parent(id) != Some(parent) {
            self.reset_size(id);
        }
        self.detach(id);
        let layout = self.layout_of(parent).unwrap_or(LayoutMode::SplitH);
        if !layout.is_parallel_to(side) {
            self.reset_size(id);
            if layout.turns_for(self.children(parent).len()) {
                self.set_layout(parent, LayoutMode::along(side));
            } else {
                self.wrap(fixed, LayoutMode::along(side));
            }
        }
        self.add_sibling(fixed, id, side.is_forward());
    }

    /// Next to a window of a workspace whose engine places the windows.
    fn drop_in_flat_order(
        &mut self,
        id: NodeId,
        fixed: NodeId,
        side: Direction,
        from: WorkspaceId,
        ws: WorkspaceId,
    ) {
        if from != ws {
            self.add_sibling(fixed, id, side.is_forward());
            self.reset_size(id);
        }
        let by_engine = self
            .with_engine(ws, |engine, view| {
                engine.place_window(view, id, fixed, side)
            })
            .unwrap_or(false);
        if from == ws && !by_engine {
            self.add_sibling(fixed, id, side.is_forward());
        }
        self.mark_dirty(ws);
    }
}
