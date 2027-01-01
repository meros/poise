//! The drop of a dragged tile: [`WmCommand::DropWindow`](crate::command::WmCommand::DropWindow).

use poise_math::{Point, Rect};

use super::CommandResult;
use crate::command::{CommandError, Direction};
use crate::id::{NodeId, WindowId, WorkspaceId};
use crate::layout::{Put, Spot};
use crate::state::{ContainerChange, WmEvent, WmState};
use crate::tiled_drop::Drop;
use crate::tree::LayoutMode;

impl WmState {
    /// Put `window` where `to` says. On a workspace that is shown it gets the focus; the user
    /// stays where they are when it goes to another, as with `move container to workspace`.
    pub(super) fn drop_window(
        &mut self,
        window: WindowId,
        to: Drop,
        events: &mut Vec<WmEvent>,
    ) -> CommandResult {
        let gone = || CommandError::failed("The place to drop the window at is gone");
        let Some(&id) = self.window_to_node.get(&window) else {
            return Err(CommandError::failed("No such window"));
        };
        if self.is_scratchpad_hidden(id) && self.is_floating_toplevel(id) {
            self.take_out(id, to, events).ok_or_else(gone)?;
        }
        if self.is_in_hand(id) {
            // It has no place that another window could take: first it is a tile there.
            let there = match to {
                Drop::Tile { ws, .. } | Drop::Float { ws, .. } => Some(ws),
                Drop::Tree { container, .. } => self.workspace_of(container),
                Drop::NewWorkspace(_) => None,
            };
            if let Some(ws) = there.filter(|ws| self.workspaces.contains_key(ws)) {
                self.move_to_workspace_node(id, ws);
            }
            if self.is_in_hand(id) {
                self.set_floating(id, false, events);
            }
        }
        let tiled = matches!(to, Drop::Tile { .. } | Drop::Tree { .. });
        if tiled && !self.is_draggable_tile(window) {
            return Err(CommandError::failed("Only a tiled window can be dropped"));
        }
        if !self.is_carriable(window) {
            return Err(CommandError::failed("The window can't be moved now"));
        }
        let from = self.workspace_of(id).ok_or_else(gone)?;
        let old_parent = self.parent(id);
        match to {
            Drop::Tile { ws, at } => {
                if !self.workspaces.contains_key(&ws) {
                    return Err(gone());
                }
                if ws != from && at == Spot::New && self.floats_at(id, ws) {
                    self.move_to_workspace_node(id, ws);
                } else if let Put::Refused(why) = self.put_tile(id, ws, at) {
                    return Err(CommandError::failed(why));
                }
            }
            Drop::Tree { container, side } => {
                let ws = self.workspace_of(container).ok_or_else(gone)?;
                if container == id || self.is_floating(container) {
                    return Err(gone());
                }
                if self.is_workspace_root(container) {
                    self.enter(id, ws, side.opposite(), true);
                } else if self.is_tree_seen(ws) {
                    self.drop_beside(id, container, side);
                } else {
                    return Err(gone());
                }
            }
            Drop::NewWorkspace(output) => {
                if !self.outputs.contains_key(&output) || self.is_sticky(id) {
                    return Err(gone());
                }
                let name = self.free_workspace_name(output);
                let ws = self.create_workspace_on(name, output);
                self.move_to_workspace_node(id, ws);
            }
            Drop::Float { ws, x, y } => {
                if !self.is_floating_toplevel(id) || !self.workspaces.contains_key(&ws) {
                    return Err(gone());
                }
                if ws != from {
                    // It follows the user on its output, whatever workspace that shows.
                    if self.is_sticky(id) && !self.is_workspace_shown(ws) {
                        return Err(gone());
                    }
                    self.move_to_workspace_node(id, ws);
                }
                // On another workspace it may be a tile.
                if self.is_floating_toplevel(id) {
                    let size = self.floating_place(id).size();
                    let at = Point::new(x as f32, y as f32);
                    self.set_floating_outer(id, Rect::from_origin_size(at, size));
                    self.raise_floating(id);
                }
            }
        }
        let now = self.workspace_of(id).ok_or_else(gone)?;
        self.stay_after_move(id, (from, old_parent), now, events);
        if let Drop::Tile {
            at: Spot::Instead(other),
            ..
        } = to
            && now == from
        {
            self.traded(id, other);
        }
        self.announce(id, ContainerChange::Move, events);
        Ok(())
    }

    /// Take `id` out of the scratchpad for good, to the workspace that `to` is on: it is a tile there,
    /// or floats where everything does.
    fn take_out(&mut self, id: NodeId, to: Drop, events: &mut Vec<WmEvent>) -> Option<()> {
        let ws = match to {
            Drop::Tile { ws, .. } | Drop::Float { ws, .. } => ws,
            Drop::Tree { container, .. } => self.workspace_of(container)?,
            Drop::NewWorkspace(output) => self.outputs.get(&output)?.active_workspace,
        };
        let floats = self.workspaces.get(&ws)?.floats;
        self.scratchpad.retain(|n| *n != id);
        self.rehome_hidden(id, ws);
        if floats {
            self.float_on(ws, id, None);
        } else {
            self.set_floating(id, false, events);
        }
        Some(())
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
        self.lift(id);
    }

    /// To a side of everything in the tree of `ws`.
    pub(crate) fn drop_beside_all(&mut self, id: NodeId, ws: WorkspaceId, side: Direction) {
        self.detach(id);
        self.reset_size(id);
        let Some(root) = self.root_of(ws).filter(|r| !self.children(*r).is_empty()) else {
            self.add_tiling(ws, id);
            return;
        };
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
    pub(crate) fn drop_beside(&mut self, id: NodeId, fixed: NodeId, side: Direction) {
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
}
