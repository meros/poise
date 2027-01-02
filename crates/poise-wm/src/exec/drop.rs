//! The drop of a dragged tile: [`WmCommand::DropWindow`](crate::command::WmCommand::DropWindow).

use super::CommandResult;
use crate::command::{CommandError, Direction};
use crate::id::{NodeId, WindowId, WorkspaceId};
use crate::layout::{Put, Spot};
use crate::state::{ContainerChange, WmEvent, WmState};
use crate::tiled_drop::Drop;
use crate::tree::{FloatReason, LayoutMode};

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
            self.take_out(id, to).ok_or_else(gone)?;
        }
        let tiled = matches!(to, Drop::Tile { .. } | Drop::Tree { .. });
        if tiled && self.floats_anywhere(id) {
            return Err(CommandError::failed("Only a tiled window can be dropped"));
        }
        if !self.is_carriable(window) {
            return Err(CommandError::failed("The window can't be moved now"));
        }
        let from = self.workspace_of(id).ok_or_else(gone)?;
        let old_parent = self.parent(id);
        // What is sticky follows the user on its output, whatever workspace that shows.
        let follows = match to {
            Drop::NewWorkspace(_) => false,
            Drop::Float { ws, .. } => ws == from || self.is_workspace_shown(ws),
            _ => true,
        };
        if self.is_sticky(id) && !follows {
            return Err(gone());
        }
        if matches!(to, Drop::Float { .. })
            && let Some(c) = self.containers.get_mut(&id)
        {
            // Dragged away it has its own size.
            c.maximised = false;
        }
        if let Put::Refused(why) = self.put_at(id, to) {
            return Err(CommandError::failed(why));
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

    /// Take `id` out of the scratchpad for good, to the workspace that `to` is on. Nobody lets it float
    /// from then on.
    fn take_out(&mut self, id: NodeId, to: Drop) -> Option<()> {
        let ws = match to {
            Drop::Tile { ws, .. } | Drop::Float { ws, .. } => ws,
            Drop::Tree { container, .. } | Drop::After(container) | Drop::Into(container) => {
                self.workspace_of(container)?
            }
            Drop::NewWorkspace(output) => self.outputs.get(&output)?.active_workspace,
        };
        self.workspaces.get(&ws)?;
        self.scratchpad.retain(|n| *n != id);
        self.rehome_hidden(id, ws);
        self.containers.get_mut(&id)?.float_reason = FloatReason::Desktop;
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
            return self.come_to(id, ws, usize::MAX);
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
