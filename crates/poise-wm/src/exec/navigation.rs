//! `focus`: in a direction, between siblings, up and down the tree, and between layers.

use serde::{Deserialize, Serialize};

use poise_math::Point;

use super::{CommandResult, Target};
use crate::command::{Asked, CommandError, Direction, FocusLayer, NotShown, WmCommand};
use crate::id::{NodeId, OutputId, WindowId, WorkspaceId};
use crate::state::{WmEvent, WmState};
use crate::tree::FullscreenMode;

/// What `focus <direction>` does at the edge of a container (sway `focus_wrapping`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FocusWrapping {
    /// Stop at the edge.
    No,
    /// Wrap when there is no container or output further on.
    #[default]
    Yes,
    /// Always wrap inside the container.
    Force,
    /// Wrap inside the workspace, never going to another output.
    Workspace,
}

impl FocusWrapping {
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "no" | "disable" | "off" | "false" | "0" => Some(Self::No),
            "yes" | "enable" | "on" | "true" | "1" => Some(Self::Yes),
            "force" => Some(Self::Force),
            "workspace" => Some(Self::Workspace),
            _ => None,
        }
    }
}

impl WmState {
    /// `[criteria] focus`.
    pub(super) fn focus_target(
        &mut self,
        target: Target,
        events: &mut Vec<WmEvent>,
    ) -> CommandResult {
        let id = target.container_or("No container to focus was specified.")?;
        self.focus_container(id, events);
        events.push(WmEvent::POINTER_FOLLOWS);
        Ok(())
    }

    pub(super) fn focus_window(
        &mut self,
        window: WindowId,
        events: &mut Vec<WmEvent>,
    ) -> CommandResult {
        let id = self
            .window_to_node
            .get(&window)
            .copied()
            .filter(|id| !self.is_scratchpad_hidden(*id))
            .ok_or_else(|| CommandError::failed("No such window on a workspace"))?;
        // Unlike a command by the user, this must not end a fullscreen window's fullscreen.
        self.set_focus(id, events);
        Ok(())
    }

    /// A client may bring `window` forward: focus it, show it from the scratchpad if it is hidden
    /// there, and raise it if it floats.
    pub fn bring_forward(&mut self, window: WindowId) -> Vec<WmEvent> {
        let mut events = Vec::new();
        if let Some(&id) = self.window_to_node.get(&window) {
            if self.is_scratchpad_hidden(id) {
                self.focus_container(id, &mut events);
            } else {
                events = self.apply(WmCommand::FocusWindow(window));
                self.raise_floating(id);
            }
            self.finish_changes(&mut events);
        }
        events
    }

    /// Focus `id` whatever it takes: show it from the scratchpad, end the fullscreen of what
    /// covers it, switch to its workspace and raise it.
    pub(super) fn focus_container(&mut self, id: NodeId, events: &mut Vec<WmEvent>) {
        if self.is_scratchpad_hidden(id) {
            self.show_from_scratchpad(id, events);
        }
        self.uncover(id, events);
        self.set_focus(id, events);
        self.raise_floating(id);
    }

    pub(super) fn focus_parent(
        &mut self,
        target: Target,
        events: &mut Vec<WmEvent>,
    ) -> CommandResult {
        if let Some(id) = target.container
            && !self.fullscreen_mode(id).is_fullscreen()
        {
            let around = std::iter::successors(self.parent(id), |n| self.parent(*n));
            // What floats has no parent, and goes to the workspace.
            let root = self.root_of(target.workspace);
            let parent = match self.parent(id) {
                Some(_) => self.seen_group(id, around),
                None => root,
            };
            let layout = (self.workspaces.get(&target.workspace)).map(|w| w.layout_engine);
            let parent = parent.ok_or(CommandError::NotShown(NotShown {
                asked: Asked::Groups,
                layout: layout.unwrap_or_default(),
            }))?;
            self.set_focus(parent, events);
            events.push(WmEvent::POINTER_FOLLOWS);
        }
        Ok(())
    }

    pub(super) fn focus_child(
        &mut self,
        target: Target,
        events: &mut Vec<WmEvent>,
    ) -> CommandResult {
        let from = target.container.or_else(|| self.root_of(target.workspace));
        if let Some(from) = from
            && let Some(child) = self.active_child(from)
        {
            let inside = std::iter::successors(Some(child), |n| self.active_child(*n));
            let child = self.seen_group(from, inside).unwrap_or(child);
            // A container around one window is not seen in a flat layout, so it is that window.
            let alone = !self.has_titles(child) && self.windows_under(child).len() == 1;
            let window = self.focus_inactive_window(child).filter(|_| alone);
            let child = window.unwrap_or(child);
            self.set_focus(child, events);
            events.push(WmEvent::POINTER_FOLLOWS);
        }
        Ok(())
    }

    pub(super) fn focus_layer(
        &mut self,
        target: Target,
        layer: FocusLayer,
        events: &mut Vec<WmEvent>,
    ) -> CommandResult {
        let floating = match layer {
            FocusLayer::Floating => true,
            FocusLayer::Tiling => false,
            FocusLayer::Toggle => !target.container.is_some_and(|id| self.is_floating(id)),
        };
        let id = self
            .focus_inactive_layer(target.workspace, floating)
            .ok_or_else(|| {
                CommandError::Failed(format!(
                    "Failed to find a {} container in workspace.",
                    if floating { "floating" } else { "tiling" }
                ))
            })?;
        self.set_focus(self.focus_inactive_window(id).unwrap_or(id), events);
        events.push(WmEvent::PointerFollowsFocus { other_layer: true });
        Ok(())
    }

    pub(super) fn focus_sibling(
        &mut self,
        target: Target,
        forward: bool,
        descend: bool,
        events: &mut Vec<WmEvent>,
    ) -> CommandResult {
        if let Some(next) = (target.container).and_then(|id| self.flat_next(id, forward)) {
            if let Some(next) = next {
                self.set_focus(next, events);
                events.push(WmEvent::POINTER_FOLLOWS);
            }
            return Ok(());
        }
        let Some(layout) = target.container.and_then(|id| self.parent_layout(id)) else {
            return Ok(());
        };
        let dir = match (layout.is_horizontal(), forward) {
            (true, true) => Direction::Right,
            (true, false) => Direction::Left,
            (false, true) => Direction::Down,
            (false, false) => Direction::Up,
        };
        self.focus_direction(target, dir, descend, events)
    }

    pub(super) fn focus_direction(
        &mut self,
        target: Target,
        dir: Direction,
        descend: bool,
        events: &mut Vec<WmEvent>,
    ) -> CommandResult {
        let covered = target
            .container
            .is_some_and(|id| self.fullscreen_ancestor(id).is_some());
        let floats = !covered
            && self
                .workspaces
                .get(&target.workspace)
                .is_some_and(|w| w.floats);
        let next = match target.container {
            Some(id) if floats => {
                self.neighbour_in_sight(target.workspace, id, dir)
                    .or_else(|| {
                        let output = self.next_output(target.workspace, dir)?;
                        self.entry_of_output(output, dir)
                    })
            }
            None => self
                .next_output(target.workspace, dir)
                .and_then(|output| self.entry_of_output(output, dir)),
            Some(id)
                if self.is_floating_toplevel(id) && !self.fullscreen_mode(id).is_fullscreen() =>
            {
                self.floating_neighbour(id, dir)
            }
            Some(id) => self.tiled_neighbour(id, dir, descend),
        };
        if let Some(next) = next {
            self.set_focus(next, events);
            self.raise_floating(next);
            events.push(WmEvent::POINTER_FOLLOWS);
        }
        Ok(())
    }

    fn next_output(&self, ws: WorkspaceId, dir: Direction) -> Option<OutputId> {
        self.output_in_direction(self.workspaces.get(&ws)?.output?, dir)
    }

    /// What to focus on `output` when focus gets there in direction `dir`.
    fn entry_of_output(&self, output: OutputId, dir: Direction) -> Option<NodeId> {
        let ws = self.outputs.get(&output)?.active_workspace;
        if let Some(fullscreen) = self.fullscreen_on(ws) {
            return Some(self.focus_inactive(fullscreen));
        }
        let root = self.root_of(ws)?;
        if self.workspaces.get(&ws)?.floats {
            // The one nearest to where the focus comes from.
            let nearest = self.windows_in_sight(ws).into_iter().min_by(|a, b| {
                let along = |id| self.along(id, dir).0;
                along(*a).total_cmp(&along(*b))
            });
            return Some(nearest.unwrap_or(root));
        }
        let entry = self.entry_tile(ws, dir);
        Some(entry.map_or(root, |id| self.focus_inactive_window(id).unwrap_or(id)))
    }

    /// The container of the tree of `ws` that focus going in direction `dir` comes to.
    pub(crate) fn tree_entry(&self, ws: WorkspaceId, dir: Direction) -> Option<NodeId> {
        let root = self.root_of(ws)?;
        if !self.layout_of(root)?.is_parallel_to(dir) {
            return self.focus_inactive_layer(ws, false);
        }
        let children = self.children(root);
        if dir.is_forward() {
            children.first()
        } else {
            children.last()
        }
        .copied()
    }

    /// What the focus gets to on the next output, when `focus_wrapping` lets it go there.
    pub(crate) fn beyond_workspace(&self, ws: WorkspaceId, dir: Direction) -> Option<NodeId> {
        if self.focus_wrapping == FocusWrapping::Workspace {
            return None;
        }
        self.entry_of_output(self.next_output(ws, dir)?, dir)
    }

    /// Sway `node_get_in_direction_tiling`.
    pub(crate) fn tree_neighbour(
        &self,
        id: NodeId,
        dir: Direction,
        descend: bool,
    ) -> Option<NodeId> {
        let ws = self.workspace_of(id)?;
        let into = |id: NodeId| self.focus_inactive_window(id).unwrap_or(id);
        let mut wrap_to = None;
        let mut current = Some(id);
        while let Some(id) = current {
            match self.fullscreen_mode(id) {
                FullscreenMode::None => {}
                FullscreenMode::Workspace => {
                    let output = self.next_output(ws, dir)?;
                    return self.entry_of_output(output, dir);
                }
                FullscreenMode::Global => return None,
            }
            if self.parent_layout(id)?.is_parallel_to(dir) {
                let siblings = self.siblings(id);
                let at = self.sibling_index(id)?;
                let next = if dir.is_forward() {
                    siblings.get(at + 1)
                } else {
                    at.checked_sub(1).and_then(|i| siblings.get(i))
                };
                if let Some(&next) = next {
                    return Some(if descend { into(next) } else { next });
                }
                if self.focus_wrapping != FocusWrapping::No
                    && wrap_to.is_none()
                    && siblings.len() > 1
                {
                    wrap_to = if dir.is_forward() {
                        siblings.first()
                    } else {
                        siblings.last()
                    }
                    .copied();
                    if self.focus_wrapping == FocusWrapping::Force {
                        return wrap_to.map(into);
                    }
                }
            }
            current = self.parent_container(id);
        }
        self.beyond_workspace(ws, dir).or_else(|| wrap_to.map(into))
    }

    /// How far the center of `id` is in direction `dir`, and where it is across that.
    fn along(&self, id: NodeId, dir: Direction) -> (f32, f32) {
        let rect = self.screen_rect(id);
        let center = rect.map_or(Point::ZERO, |r| r.center());
        let (along, across) = if dir.is_horizontal() {
            (center.x, center.y)
        } else {
            (center.y, center.x)
        };
        (if dir.is_forward() { along } else { -along }, across)
    }

    /// The windows of `ws` that are not behind a tab.
    fn windows_in_sight(&self, ws: WorkspaceId) -> Vec<NodeId> {
        let windows = self.window_to_node.iter();
        windows
            .filter(|(_, id)| self.workspace_of(**id) == Some(ws))
            .filter(|(w, _)| self.is_window_visible(**w))
            .map(|(_, id)| *id)
            .collect()
    }

    /// On a floating desktop: the window nearest to `id` in direction `dir`, tile or not. Its
    /// center is ahead, and at most twice as far to the side.
    fn neighbour_in_sight(&self, ws: WorkspaceId, id: NodeId, dir: Direction) -> Option<NodeId> {
        let (from, beside) = self.along(id, dir);
        let ahead = |n: NodeId| {
            let (along, across) = self.along(n, dir);
            let (far, aside) = (along - from, (across - beside).abs());
            (far > 0.5 && aside <= 2.0 * far).then_some((n, far + aside))
        };
        let near = |a: &(NodeId, f32), b: &(NodeId, f32)| a.1.total_cmp(&b.1);
        let windows = self.windows_in_sight(ws).into_iter();
        let next = windows.filter(|n| *n != id && !self.has_ancestor(*n, id));
        next.filter_map(ahead).min_by(near).map(|(n, _)| n)
    }

    /// The floating container whose center is the closest one in direction `dir`.
    fn floating_neighbour(&self, id: NodeId, dir: Direction) -> Option<NodeId> {
        let along = |n: NodeId| {
            let center = self.floating_outer(n).center();
            if dir.is_horizontal() {
                center.x
            } else {
                center.y
            }
        };
        let from = along(id);
        self.siblings(id)
            .iter()
            .copied()
            .filter(|n| *n != id)
            .map(|n| {
                let distance = along(n) - from;
                (
                    n,
                    if dir.is_forward() {
                        distance
                    } else {
                        -distance
                    },
                )
            })
            .filter(|(_, distance)| *distance >= 0.0)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(n, _)| n)
    }
}
