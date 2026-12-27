//! `move`: in a direction, to a workspace, an output, a mark or a position.

use poise_math::{Point, Rect};

use super::{CommandResult, Target};
use crate::command::{Amount, CommandError, Direction, PositionTarget, Unit};
use crate::id::{NodeId, OutputId, WorkspaceId};
use crate::layout::MoveStep;
use crate::placed::kept_in;
use crate::state::{ContainerChange, WmEvent, WmState};
use crate::tree::{FullscreenMode, LayoutMode};

const STICKY_STAYS: &str = "Can't move sticky container to another workspace on the same output";

/// Where a container goes that is at the edge of its workspace.
#[derive(Debug, Clone, Copy)]
enum Beyond {
    /// To what the next output in that direction shows.
    Output,
    Workspace(Option<WorkspaceId>),
}

impl WmState {
    pub(super) fn move_direction(
        &mut self,
        target: Target,
        dir: Direction,
        px: f32,
        events: &mut Vec<WmEvent>,
    ) -> CommandResult {
        let Some(id) = target.container else {
            return self.move_workspace_direction(target, dir, events);
        };
        if self.is_floating_toplevel(id) {
            return self.nudge_floating(id, dir, px, events);
        }
        let old_parent = self.parent(id);
        if self.move_tiled(id, dir, Beyond::Output) {
            if let Some(parent) = old_parent {
                self.reap_empty(parent);
            }
            self.after_move(id, events);
        }
        Ok(())
    }

    /// [`WmCommand::MoveShown`](crate::WmCommand::MoveShown): one step in its layout, or at the
    /// edge to `beyond`. A step that nobody would see, of what has that whole side already, is none.
    pub(super) fn move_shown(
        &mut self,
        target: Target,
        dir: Direction,
        px: f32,
        beyond: Option<WorkspaceId>,
        events: &mut Vec<WmEvent>,
    ) -> CommandResult {
        self.check_movable(target)?;
        let from = target.workspace;
        let id = self.container_or_group(target)?;
        if self.is_floating_toplevel(id) {
            return self.nudge_floating(id, dir, px, events);
        }
        let old_parent = self.parent(id);
        let beyond = Beyond::Workspace(beyond.filter(|ws| *ws != from));
        let moved = (self.has_whole_side(id, from, dir) && self.move_beyond(id, dir, beyond))
            || self.move_tiled(id, dir, beyond);
        if moved && let Some(to) = self.workspace_of(id) {
            self.stay_after_move(id, (from, old_parent), to, events);
            self.announce_window(id, ContainerChange::Move, events);
        }
        Ok(())
    }

    /// Whether all of the side of `ws` in direction `dir` is `id`'s, so that it has no room there.
    fn has_whole_side(&self, id: NodeId, ws: WorkspaceId, dir: Direction) -> bool {
        if self.is_floating(id) {
            return false;
        }
        let by_tree = !self.is_flat(ws);
        std::iter::successors(Some(id), |n| self.parent(*n)).all(|node| {
            let Some(parent) = self.parent(node) else {
                return true;
            };
            let siblings = self.children(parent);
            let last = if dir.is_forward() {
                siblings.last()
            } else {
                siblings.first()
            };
            // Out of tabs is a step that is seen, and an engine has its own order.
            let along =
                (self.layout_of(parent)).is_some_and(|l| l.is_split() && l.is_parallel_to(dir));
            siblings.len() == 1 || (by_tree && along && last == Some(&node))
        })
    }

    /// `move <direction> <px>` of a floating window.
    fn nudge_floating(
        &mut self,
        id: NodeId,
        dir: Direction,
        px: f32,
        events: &mut Vec<WmEvent>,
    ) -> CommandResult {
        if self.fullscreen_mode(id).is_fullscreen() {
            return Err(CommandError::failed(
                "Cannot move fullscreen floating container",
            ));
        }
        let rect = self.containers[&id].floating_rect;
        let (dx, dy) = match dir {
            Direction::Left => (-px, 0.0),
            Direction::Right => (px, 0.0),
            Direction::Up => (0.0, -px),
            Direction::Down => (0.0, px),
        };
        let rect = Rect::new(rect.x + dx, rect.y + dy, rect.w, rect.h);
        self.place_floating(id, rect, events);
        Ok(())
    }

    /// One step in its layout, or out of it at its edge. Returns whether anything moved.
    fn move_tiled(&mut self, id: NodeId, dir: Direction, beyond: Beyond) -> bool {
        if self.lies_flat(id) {
            self.move_in_flat_order(id, dir, beyond)
        } else {
            self.move_in_tree(id, dir, beyond)
        }
    }

    /// Everything tiled on a workspace fills it, so it can only go to the next output.
    fn move_workspace_direction(
        &mut self,
        target: Target,
        dir: Direction,
        events: &mut Vec<WmEvent>,
    ) -> CommandResult {
        self.check_movable(target)?;
        self.workspaces
            .get(&target.workspace)
            .and_then(|w| self.output_in_direction(w.output?, dir))
            .ok_or_else(|| CommandError::failed("There is no output in that direction"))?;
        let id = self.container_or_group(target)?;
        if self.move_beyond(id, dir, Beyond::Output) {
            self.after_move(id, events);
        }
        Ok(())
    }

    /// Keep focus on a focused container that went to another workspace, and announce the move.
    fn after_move(&mut self, id: NodeId, events: &mut Vec<WmEvent>) {
        self.lifted = Some(id);
        if let Some(focused) = self.focused_node
            && (focused == id || self.has_ancestor(focused, id))
        {
            self.follow_focus(focused, events);
        }
        self.announce_window(id, ContainerChange::Move, events);
    }

    /// The focused container moved with its workspace changed: show where it is now.
    pub(super) fn follow_focus(&mut self, focused: NodeId, events: &mut Vec<WmEvent>) {
        let from = self.active_workspace_id();
        if self.workspace_of(focused) != from {
            if let Some(left) = from.and_then(|ws| self.focus_left_behind(ws, None)) {
                self.set_focus_inactive(left);
            }
            self.set_focus(focused, events);
        }
    }

    /// Whether the workspace's engine places its tiled windows instead of the manual tree.
    pub(crate) fn is_flat(&self, ws: WorkspaceId) -> bool {
        self.workspaces
            .get(&ws)
            .is_some_and(|w| w.layout_engine.is_automatic())
    }

    /// Whether the engine of its workspace places `id`: it does not float, and nothing it is in is
    /// fullscreen. In there the tree says what lies beside what.
    pub(crate) fn lies_flat(&self, id: NodeId) -> bool {
        !self.is_floating(id)
            && self.fullscreen_ancestor(id).is_none()
            && self.workspace_of(id).is_some_and(|ws| self.is_flat(ws))
    }

    fn move_in_flat_order(&mut self, id: NodeId, dir: Direction, beyond: Beyond) -> bool {
        let Some(ws) = self.workspace_of(id) else {
            return false;
        };
        match self.with_engine(ws, |engine, view| engine.move_window(view, id, dir)) {
            Some(MoveStep::Swap(other)) => {
                self.swap_places(id, other);
                true
            }
            Some(MoveStep::Moved) => {
                self.mark_dirty(ws);
                true
            }
            Some(MoveStep::Edge) => self.move_beyond(id, dir, beyond),
            Some(MoveStep::Tree) | None => self.move_in_tree(id, dir, beyond),
        }
    }

    /// Sway `container_move_in_direction`. Returns whether anything moved.
    fn move_in_tree(&mut self, id: NodeId, dir: Direction, beyond: Beyond) -> bool {
        match self.fullscreen_mode(id) {
            FullscreenMode::None => {}
            FullscreenMode::Workspace => return self.move_beyond(id, dir, beyond),
            FullscreenMode::Global => return false,
        }

        // Find the nearest container at or above `id` that has room to move along `dir`.
        let mut current = id;
        let mut wrapped = false;
        let (ancestor, index, neighbour) = loop {
            if self.fullscreen_mode(current).is_fullscreen() || self.is_floating_toplevel(current) {
                // Nothing moves out of a fullscreen or floating container.
                return false;
            }
            let (Some(parent), Some(index)) = (self.parent(current), self.sibling_index(current))
            else {
                return false;
            };
            let parallel = self
                .layout_of(parent)
                .is_some_and(|l| l.is_parallel_to(dir));
            if !parallel {
                if !self.is_workspace_root(parent) {
                    current = parent;
                    continue;
                }
                // No parent runs this way, so turn the workspace.
                let ws = self.containers[&current].workspace;
                let Some(wrap) = self.wrap_children(ws) else {
                    return false;
                };
                self.set_layout(parent, LayoutMode::along(dir));
                self.reset_size(id);
                current = wrap;
                wrapped = true;
                continue;
            }
            let siblings = self.siblings(current);
            let neighbour = if dir.is_forward() {
                siblings.get(index + 1)
            } else {
                index.checked_sub(1).and_then(|i| siblings.get(i))
            }
            .copied();
            if current != id {
                break (current, index, neighbour);
            }
            if let Some(neighbour) = neighbour {
                self.move_next_to(id, neighbour, dir);
                return true;
            }
            if self.is_workspace_root(parent) {
                return self.move_beyond(id, dir, beyond);
            }
            // It is at the edge of its own parent: look further out.
            current = parent;
        };

        if let Some(neighbour) = neighbour {
            self.move_next_to(id, neighbour, dir);
            return true;
        }
        let parent = self.parent_container(id);
        let lone_child =
            parent.is_some_and(|p| self.is_at_workspace_level(p) && self.children(p).len() == 1);
        if !wrapped && lone_child {
            // Like i3, an only child counts as being at the edge of the workspace itself.
            return self.move_beyond(id, dir, beyond);
        }
        let (Some(outer), Some(ws)) = (self.parent(ancestor), self.workspace_of(ancestor)) else {
            return false;
        };
        self.insert_into(outer, ws, id, index + usize::from(dir.is_forward()));
        self.reset_size(ancestor);
        if let Some(parent) = parent {
            self.reap_empty(parent);
        }
        self.squash(ws);
        true
    }

    /// Insert below a branch, or below a workspace if `parent` is its root.
    fn insert_into(&mut self, parent: NodeId, ws: WorkspaceId, id: NodeId, index: usize) {
        if self.is_workspace_root(parent) {
            self.insert_tiling(ws, id, index);
        } else {
            self.insert_child(parent, id, index);
        }
    }

    /// Move `id` into or past `neighbour`, which is the next container in direction `dir`.
    fn move_next_to(&mut self, id: NodeId, neighbour: NodeId, dir: Direction) {
        let Some(ws) = self.workspace_of(neighbour) else {
            return;
        };
        if self.is_window(neighbour) {
            let (Some(parent), Some(index)) =
                (self.parent(neighbour), self.sibling_index(neighbour))
            else {
                return;
            };
            if self.parent(id) == Some(parent) {
                self.insert_child(parent, id, index);
                return;
            }
            // Sway puts it after the window when it comes from the right or from below, where
            // it enters from, and before it otherwise.
            self.insert_into(parent, ws, id, index + usize::from(!dir.is_forward()));
            self.reset_size(id);
            self.squash(ws);
            return;
        }
        if self
            .layout_of(neighbour)
            .is_some_and(|l| l.is_parallel_to(dir))
        {
            let index = if dir.is_forward() { 0 } else { usize::MAX };
            self.insert_child(neighbour, id, index);
            self.reset_size(id);
            self.squash(ws);
            return;
        }
        match self.active_child(neighbour) {
            Some(child) => self.move_next_to(id, child, dir),
            None => self.add_child(neighbour, id),
        }
    }

    /// Out of its workspace, which it is at the edge of. Returns whether there is a place to go.
    fn move_beyond(&mut self, id: NodeId, dir: Direction, beyond: Beyond) -> bool {
        let ws = match beyond {
            Beyond::Output => self
                .workspace_of(id)
                .and_then(|ws| self.workspaces.get(&ws)?.output)
                .and_then(|output| self.output_in_direction(output, dir))
                .and_then(|output| self.outputs.get(&output))
                .map(|output| output.active_workspace),
            Beyond::Workspace(ws) => ws.filter(|ws| self.workspaces.contains_key(ws)),
        };
        let Some(ws) = ws else {
            return false;
        };
        match self.fullscreen_mode(id) {
            FullscreenMode::None => {
                let turns = matches!(beyond, Beyond::Workspace(_));
                self.enter_workspace(id, ws, dir, turns);
            }
            FullscreenMode::Workspace => self.move_to_workspace_node(id, ws),
            FullscreenMode::Global => return false,
        }
        true
    }

    /// Move `id` to the side of `ws` that it enters from when it goes in direction `dir`. Where
    /// that runs the other way sway puts it beside the window that had the focus. With `turns` it
    /// goes to that side there too, of everything.
    fn enter_workspace(&mut self, id: NodeId, ws: WorkspaceId, dir: Direction, turns: bool) {
        let Some(root) = self.root_of(ws) else {
            return;
        };
        self.reset_size(id);
        let flat = self.is_flat(ws);
        if flat || self.layout_of(root).is_some_and(|l| l.is_parallel_to(dir)) {
            let index = if dir.is_forward() { 0 } else { usize::MAX };
            self.insert_tiling(ws, id, index);
            if flat {
                self.with_engine(ws, |engine, view| engine.enter(view, id, dir));
                self.mark_dirty(ws);
            }
            return;
        }
        match self.focus_inactive_layer(ws, false) {
            Some(_) if turns => self.drop_beside_all(id, ws, root, dir.opposite()),
            Some(inside) => self.move_next_to(id, self.toplevel(inside), dir),
            None => {
                self.add_tiling(ws, id);
            }
        }
    }

    /// Sway `container_move_to_workspace`: to the end of `ws`, or on top of its floating ones.
    pub(crate) fn move_to_workspace_node(&mut self, id: NodeId, ws: WorkspaceId) {
        let Some(from) = self.workspace_of(id).filter(|from| *from != ws) else {
            return;
        };
        if self.is_floating_toplevel(id) {
            let (old, new) = (self.workspace_area(from), self.workspace_area(ws));
            self.add_floating(ws, id);
            if old != new && !self.fullscreen_mode(id).is_fullscreen() {
                self.carry_over(id, old, new);
            }
            return;
        }
        self.detach(id);
        if self.is_workspace_empty(ws) && !self.is_window(id) {
            self.unwrap_children(ws, id);
            self.reap_empty(id);
        } else {
            self.reset_size(id);
            self.add_tiling(ws, id);
        }
    }

    fn move_to_container(&mut self, id: NodeId, destination: NodeId) {
        if id == destination || self.has_ancestor(destination, id) {
            return;
        }
        let Some(ws) = self.workspace_of(destination) else {
            return;
        };
        if self.is_floating_toplevel(id) {
            self.move_to_workspace_node(id, ws);
            return;
        }
        self.reset_size(id);
        if self.is_window(destination) {
            self.add_sibling(destination, id, true);
        } else {
            self.add_child(destination, id);
        }
    }

    /// The container that `move container to ...` moves. For a workspace, that is everything
    /// tiled on it.
    fn container_to_move(&mut self, target: Target) -> Result<NodeId, CommandError> {
        let id = match target.container {
            Some(id) => id,
            None => self
                .wrap_children(target.workspace)
                .ok_or_else(|| CommandError::failed("Can't move an empty workspace"))?,
        };
        if self.fullscreen_mode(id) == FullscreenMode::Global {
            return Err(CommandError::failed(
                "Can't move fullscreen global container",
            ));
        }
        Ok(id)
    }

    /// Fail early, before anything changes, when there is nothing that can be moved.
    fn check_movable(&self, target: Target) -> CommandResult {
        match target.container {
            None if self
                .root_of(target.workspace)
                .is_none_or(|r| self.children(r).is_empty()) =>
            {
                Err(CommandError::failed("Can't move an empty workspace"))
            }
            Some(id) if self.fullscreen_mode(id) == FullscreenMode::Global => Err(
                CommandError::failed("Can't move fullscreen global container"),
            ),
            _ => Ok(()),
        }
    }

    pub(super) fn move_to_workspace(
        &mut self,
        target: Target,
        name: &str,
        by_number: bool,
        events: &mut Vec<WmEvent>,
    ) -> CommandResult {
        self.check_movable(target)?;
        let ws = self.resolve_workspace_target(name, by_number)?;
        let destination = self
            .focus_inactive_layer(ws, false)
            .or_else(|| self.root_of(ws))
            .ok_or_else(|| CommandError::failed("No workspace to move to"))?;
        self.move_to_node(target, destination, events)
    }

    pub(super) fn move_to_output(
        &mut self,
        target: Target,
        name: &str,
        events: &mut Vec<WmEvent>,
    ) -> CommandResult {
        self.check_movable(target)?;
        // A column off screen counts from the edge of the screen that it is beyond.
        let screen = self.workspace_output_rect(target.workspace);
        let reference = (target.container.and_then(|id| self.screen_rect(id)))
            .map(|r| screen.map_or(r.origin(), |s| kept_in(r, s).origin()));
        let output = self
            .workspaces
            .get(&target.workspace)
            .and_then(|w| w.output)
            .and_then(|from| self.output_by_name_or_direction(name, from, reference))
            .ok_or_else(|| {
                CommandError::Failed(format!("Can't find output with name/direction '{name}'"))
            })?;
        let destination = self
            .output_focus(output)
            .ok_or_else(|| CommandError::failed("Expected output to have a workspace"))?;
        self.move_to_node(target, destination, events)
    }

    pub(super) fn move_to_mark(
        &mut self,
        target: Target,
        mark: &str,
        events: &mut Vec<WmEvent>,
    ) -> CommandResult {
        self.check_movable(target)?;
        let destination = self
            .container_with_mark(mark)
            .ok_or_else(|| CommandError::Failed(format!("Mark '{mark}' not found")))?;
        self.move_to_node(target, destination, events)
    }

    /// Sway `cmd_move_container`, after the destination is known. `destination` is a container
    /// or the root of a workspace.
    fn move_to_node(
        &mut self,
        target: Target,
        destination: NodeId,
        events: &mut Vec<WmEvent>,
    ) -> CommandResult {
        if self.is_scratchpad_hidden(destination) {
            return self.move_to_scratchpad(target, events);
        }
        let Some(ws) = self.workspace_of(destination) else {
            return Err(CommandError::failed("The destination is gone"));
        };
        let output_of = |wm: &Self, ws: WorkspaceId| wm.workspaces.get(&ws).and_then(|w| w.output);
        if let Some(id) = target.container
            && self.is_sticky(id)
            && !self.is_scratchpad_hidden(id)
            && output_of(self, target.workspace).is_some()
            && output_of(self, ws) == output_of(self, target.workspace)
        {
            return Err(CommandError::failed(STICKY_STAYS));
        }
        let id = self.container_to_move(target)?;
        let parent = self.parent(id);
        // A workspace as the target was wrapped, so its focus is on the container now.
        let focus = match self.focused_node {
            Some(f) if self.is_workspace_root(f) && target.container.is_none() => Some(id),
            other => other,
        };
        let was_hidden = self.is_scratchpad_hidden(id);
        if was_hidden {
            self.show_from_scratchpad(id, events);
        }
        if self.is_workspace_root(destination) {
            self.move_to_workspace_node(id, ws);
        } else {
            self.move_to_container(id, destination);
        }

        // Focus stays where it was: on the last used neighbour of what left.
        let left = focus
            .filter(|f| self.containers.contains_key(f))
            .is_none_or(|f| f == id || self.has_ancestor(f, id));
        if was_hidden {
            match focus {
                Some(focus) => self.set_focus(focus, events),
                None => self.sync_focus_to_active_workspace(events),
            }
        } else if left
            && self.workspace_of(id) != Some(target.workspace)
            && self.active_workspace_id() == Some(target.workspace)
            && let Some(next) = self.focus_left_behind(target.workspace, parent)
        {
            self.set_focus(next, events);
        }
        if let Some(parent) = parent {
            self.reap_empty(parent);
        }
        self.lifted = Some(id);
        self.announce_window(id, ContainerChange::Move, events);
        Ok(())
    }

    /// An output by name, or the next one from `from` in a direction. Past the last output it
    /// starts again from the other end.
    pub(crate) fn output_by_name_or_direction(
        &self,
        target: &str,
        from: OutputId,
        reference: Option<Point>,
    ) -> Option<OutputId> {
        if let Some(named) = self.find_output_by_name(target) {
            return Some(named);
        }
        if target.eq_ignore_ascii_case("current") {
            return Some(from);
        }
        let dir = Direction::parse(target)?;
        let center = self.outputs.get(&from)?.rect.center();
        self.output_from_point(from, reference.unwrap_or(center), dir)
    }

    pub(super) fn move_position(
        &mut self,
        target: Target,
        position: PositionTarget,
        absolute: bool,
        events: &mut Vec<WmEvent>,
    ) -> CommandResult {
        let id = target
            .container
            .filter(|id| self.is_floating_toplevel(*id))
            .ok_or_else(|| {
                CommandError::failed(
                    "Only floating containers can be moved to an absolute position",
                )
            })?;
        let hidden = self.is_scratchpad_hidden(id);
        // A hidden container has no workspace of its own; sway uses the focused one.
        let ws = if hidden {
            self.active_workspace_id().unwrap_or(target.workspace)
        } else {
            target.workspace
        };
        let area = self.workspace_area(ws);
        let size = self.containers[&id].floating_rect;
        let origin = match position {
            PositionTarget::Center => {
                let within = if absolute {
                    self.total_output_bounds().unwrap_or(area)
                } else {
                    area
                };
                Point::new(
                    within.x + (within.w - size.w) / 2.0,
                    within.y + (within.h - size.h) / 2.0,
                )
            }
            PositionTarget::Pointer => {
                let pointer = self
                    .pointer
                    .ok_or_else(|| CommandError::failed("No cursor device"))?;
                let mut at = Point::new(pointer.x - size.w / 2.0, pointer.y - size.h / 2.0);
                if let Some(o) = self.output_at(pointer).and_then(|o| self.outputs.get(&o)) {
                    at.x = at.x.max(o.rect.x).min(o.rect.right() - size.w);
                    at.y = at.y.max(o.rect.y).min(o.rect.bottom() - size.h);
                }
                at
            }
            PositionTarget::At { x, y } => {
                let resolve = |amount: Amount, start: f32, length: f32| match amount.unit {
                    Unit::Ppt if hidden => Err(CommandError::failed(
                        "Cannot move a hidden scratchpad container by ppt",
                    )),
                    Unit::Ppt if absolute => Err(CommandError::failed(
                        "Cannot move to absolute positions by ppt",
                    )),
                    Unit::Ppt => Ok(start + length * amount.value / 100.0),
                    _ if absolute => Ok(amount.value),
                    _ => Ok(start + amount.value),
                };
                Point::new(resolve(x, area.x, area.w)?, resolve(y, area.y, area.h)?)
            }
        };
        let rect = Rect::new(origin.x, origin.y, size.w, size.h);
        self.place_floating(id, rect, events);
        Ok(())
    }
}
