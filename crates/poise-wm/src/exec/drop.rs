//! The drop of a dragged tile: [`WmCommand::DropWindow`](crate::command::WmCommand::DropWindow).

use super::CommandResult;
use crate::command::{CommandError, Direction};
use crate::id::{NodeId, WindowId, WorkspaceId};
use crate::state::{ContainerChange, WmEvent, WmState};
use crate::tiled_drop::DropTarget;
use crate::tree::LayoutMode;

impl WmState {
    /// Put the tile `window` where `target` says, and give it the focus.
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
        if !self.is_draggable_tile(window) {
            return Err(CommandError::failed("Only a tiled window can be dropped"));
        }
        let from = self.workspace_of(id).ok_or_else(gone)?;
        let old_parent = self.parent(id);
        match target {
            DropTarget::Workspace(ws) => {
                if ws == from || !self.workspaces.contains_key(&ws) {
                    return Err(gone());
                }
                self.detach(id);
                self.reset_size(id);
                self.add_tiling(ws, id);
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
        }
        if let Some(parent) = old_parent {
            self.reap_empty(parent);
        }
        self.set_focus(id, events);
        self.lifted = Some(id);
        self.announce(id, ContainerChange::Move, events);
        Ok(())
    }

    /// To a side of everything tiled on `ws`.
    fn drop_beside_all(&mut self, id: NodeId, ws: WorkspaceId, root: NodeId, side: Direction) {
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
