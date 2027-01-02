//! A window comes to a workspace: the one way in.
//!
//! Whether it is a tile or floats there depends only on the window and on the workspace, never on
//! how it came: [`WmState::place_for`] decides it, for a key, a command, a rule, the pointer and the
//! overview. How it came ([`Way`]) says only where it lands.
//!
//! What a place is, a [`Drop`] says, and [`WmState::put_at`] is all that puts a window there. The
//! preview of a drag is the place for where the pointer is now, so it cannot differ from the drop.
//!
//! The lists of what floats and the top of the tree are private to this module and its parent, so
//! no other code can bring a window to a workspace in its own way.

use poise_math::{Point, Rect, Size};

use crate::command::Direction;
use crate::exec::floating::carried;
use crate::id::{NodeId, WorkspaceId};
use crate::layout::{Put, Spot};
use crate::state::WmState;
use crate::tiled_drop::Drop;
use crate::tree::{Container, FloatReason, Workspace};

/// A window that would cover another one is this much further down and to the side.
const STEP: f32 = 32.0;

/// How a window comes to a workspace.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Way {
    /// It is sent there: after the tiles, or a step beside what floats.
    Sent,
    /// The same, and among tiles it goes right after this container.
    After(NodeId),
    /// The same, and among tiles it goes to the end of this container.
    Into(NodeId),
    /// It goes in this direction, and is at the side where it comes in. Where the manual tree runs the
    /// other way sway puts it beside the window that had the focus, and `beside_all` at that side.
    Going { dir: Direction, beside_all: bool },
    /// It is put here: what floats has its corner at `corner`, and a tile goes where `point` says.
    At { corner: Point, point: Point },
    /// It floats, and stays where it is on the screen.
    AsItIs,
}

impl WmState {
    /// Bring `id` to `ws`. [`Put::Same`]: there is no other place for it, and nothing changed.
    pub(crate) fn arrive(&mut self, id: NodeId, ws: WorkspaceId, way: Way) -> Put {
        match self.place_for(id, ws, way) {
            Some(place) => self.put_at(id, place),
            None => Put::Same,
        }
    }

    /// The place that `id` gets on `ws`. What is there already stays the tile or the floating window
    /// that it is. `None`: it has no other place there.
    pub(crate) fn place_for(&self, id: NodeId, ws: WorkspaceId, way: Way) -> Option<Drop> {
        let desktop = self.is_desktop(ws)?;
        let there = self.is_attached_to(id, ws);
        let floats_now = self.is_floating_toplevel(id);
        // The pointer takes a window out of the scratchpad for good.
        let taken_out = matches!(way, Way::At { .. }) && self.is_scratchpad_hidden(id);
        let floats =
            (desktop || (!taken_out && self.floats_anywhere(id))) && (!there || floats_now);
        let fullscreen = self.fullscreen_mode(id).is_fullscreen();
        // What is fullscreen comes in at no side.
        let way = match way {
            Way::Going { .. } if fullscreen => Way::Sent,
            way => way,
        };
        if !floats {
            let at = match way {
                Way::At { point, .. } => return self.tile_target_on(id, ws, point),
                Way::After(container) => return Some(Drop::After(container)),
                Way::Into(container) => return Some(Drop::Into(container)),
                Way::Sent | Way::AsItIs if there && !floats_now => return None,
                Way::Sent | Way::AsItIs => Spot::New,
                Way::Going { dir, beside_all } if beside_all => Spot::Entering(dir),
                Way::Going { dir, .. } => Spot::Toward(dir),
            };
            return Some(Drop::Tile { ws, at });
        }
        let now = self.floating_place(id);
        let at = match way {
            Way::At { corner, .. } if floats_now => corner,
            Way::At { corner, .. } => self
                .in_sight(ws, Rect::from_origin_size(corner, self.size_afloat(id, ws)))
                .origin(),
            Way::Going { dir, .. } => self.at_side(id, ws, dir),
            _ if there => return None,
            Way::Sent | Way::After(_) | Way::Into(_) if floats_now && !fullscreen => {
                let c = self.containers.get(&id)?;
                let (old, new) = (self.workspace_area(c.workspace), self.workspace_area(ws));
                let own = c.floating_rect;
                let to = if old == new {
                    own
                } else {
                    carried(own, old, new)
                };
                now.translate(to.x - own.x, to.y - own.y).origin()
            }
            _ if floats_now => now.origin(),
            _ => self.a_free_place(id, ws),
        };
        Some(Drop::Float { ws, at })
    }

    /// Whether windows float on `ws` because it is a floating desktop. `None`: there is no such workspace.
    fn is_desktop(&self, ws: WorkspaceId) -> Option<bool> {
        Some(self.workspaces.get(&ws)?.floats)
    }

    /// Whether `id` floats on every workspace: what the user floats, a dialog, what is sticky and what
    /// is in the scratchpad.
    pub(crate) fn floats_anywhere(&self, id: NodeId) -> bool {
        let asked =
            |c: &Container| c.floating && (c.float_reason == FloatReason::Asked || c.sticky);
        self.scratchpad.contains(&id) || self.containers.get(&id).is_some_and(asked)
    }

    /// Whether `id` floats where nothing lets it: the pointer has it, over a workspace where it will be
    /// a tile. [`Self::tile_what_was_in_hand`] ends that.
    pub(crate) fn is_in_hand(&self, id: NodeId) -> bool {
        self.is_floating_toplevel(id)
            && !self.is_scratchpad_hidden(id)
            && !self.floats_anywhere(id)
            && self.workspace_of(id).and_then(|ws| self.is_desktop(ws)) == Some(false)
    }

    /// Put `id` at `place`, which [`Self::place_for`] found or the caller has reasons for.
    pub(crate) fn put_at(&mut self, id: NodeId, place: Drop) -> Put {
        const GONE: Put = Put::Refused("The place to put the window at is gone");
        match place {
            Drop::Tile { ws, .. } | Drop::Float { ws, .. }
                if !self.workspaces.contains_key(&ws) =>
            {
                GONE
            }
            Drop::Tile { ws, at } => self.put_tile(id, ws, at),
            Drop::After(near) | Drop::Into(near) if id == near || self.has_ancestor(near, id) => {
                Put::Same
            }
            Drop::After(near) => {
                self.reset_size(id);
                if self.is_window(near) && self.is_floating_toplevel(near) {
                    self.float_beside(near, id);
                } else {
                    self.add_sibling(near, id, true);
                }
                Put::Done
            }
            Drop::Into(container) => {
                self.reset_size(id);
                self.add_child(container, id);
                Put::Done
            }
            Drop::Tree { container, side } => {
                let Some(ws) = (self.workspace_of(container))
                    .filter(|_| container != id && !self.is_floating(container))
                else {
                    return GONE;
                };
                if self.is_workspace_root(container) {
                    return self.put_tile(id, ws, Spot::Entering(side.opposite()));
                }
                if !self.is_tree_seen(ws) {
                    return GONE;
                }
                self.drop_beside(id, container, side);
                Put::Done
            }
            Drop::NewWorkspace(output) => {
                if !self.outputs.contains_key(&output) {
                    return GONE;
                }
                let name = self.free_workspace_name(output);
                let ws = self.create_workspace_on(name, output);
                self.arrive(id, ws, Way::Sent)
            }
            Drop::Float { ws, at } => {
                self.float_at(id, ws, at);
                Put::Done
            }
        }
    }

    /// Put `id` above the other floating windows of `ws`, with the corner of its frame at `at`. One
    /// that floats already keeps its size and why it floats.
    fn float_at(&mut self, id: NodeId, ws: WorkspaceId, at: Point) {
        if self.is_floating_toplevel(id) {
            let (border, bar) = self.floating_frame(id);
            let stays = at == self.floating_place(id).origin();
            if let Some(c) = self.containers.get_mut(&id).filter(|_| !stays) {
                let content = at.offset(border, border + bar);
                c.floating_rect = Rect::from_origin_size(content, c.floating_rect.size());
            }
            self.add_floating(ws, id);
        } else {
            let size = self.size_afloat(id, ws);
            self.add_floating(ws, id);
            if let Some(c) = self.containers.get_mut(&id) {
                c.float_reason = FloatReason::Desktop;
            }
            self.set_floating_outer(id, Rect::from_origin_size(at, size));
        }
        self.remember_area(id);
    }

    /// How large `id` is with its frame when it starts to float on `ws`: as when it last did or as its
    /// app wants it, as far as there is room.
    pub(crate) fn size_afloat(&self, id: NodeId, ws: WorkspaceId) -> Size {
        let own = self.containers.get(&id).map(|c| c.floating_rect.size());
        let size = match own.filter(|s| s.w > 0.0 && s.h > 0.0) {
            Some(own) => self.framed_size(id, own),
            None => self.default_floating_rect(ws).size(),
        };
        let area = self.workspace_area(ws);
        Size::new(size.w.min(area.w), size.h.min(area.h))
    }

    /// `rect`, moved into what the panels leave of `ws`.
    fn in_sight(&self, ws: WorkspaceId, rect: Rect) -> Rect {
        let area = self.workspace_area(ws);
        Rect::new(
            rect.x.min(area.right() - rect.w).max(area.x),
            rect.y.min(area.bottom() - rect.h).max(area.y),
            rect.w,
            rect.h,
        )
    }

    /// Where `id` floats on `ws` when it is sent there: in the middle, or a step beside others.
    pub(crate) fn a_free_place(&self, id: NodeId, ws: WorkspaceId) -> Point {
        let (area, size) = (self.workspace_area(ws), self.size_afloat(id, ws));
        let middle = Rect::new(
            area.x + (area.w - size.w) / 2.0,
            area.y + (area.h - size.h) / 2.0,
            size.w,
            size.h,
        );
        self.beside_others(id, ws, middle, (STEP, STEP))
    }

    /// Where `id` floats on `ws` when it comes in going `dir`: at that side, as far along it as it was
    /// along the workspace it comes from.
    fn at_side(&self, id: NodeId, ws: WorkspaceId, dir: Direction) -> Point {
        let (area, size) = (self.workspace_area(ws), self.size_afloat(id, ws));
        let from = (self.workspace_of(id)).map_or(area, |from| self.workspace_area(from));
        let seen = self.seen_rect(id, from).unwrap_or(from).center();
        let part = |at: f32, start: f32, length: f32| (at - start) / length.max(1.0);
        let x = area.x + area.w * part(seen.x, from.x, from.w) - size.w / 2.0;
        let y = area.y + area.h * part(seen.y, from.y, from.h) - size.h / 2.0;
        let (x, y) = match dir {
            Direction::Right => (area.x, y),
            Direction::Left => (area.right() - size.w, y),
            Direction::Down => (x, area.y),
            Direction::Up => (x, area.bottom() - size.h),
        };
        // From there on inwards.
        let step = match dir {
            Direction::Right | Direction::Down => (STEP, STEP),
            Direction::Left => (-STEP, STEP),
            Direction::Up => (STEP, -STEP),
        };
        let start = self.in_sight(ws, Rect::new(x, y, size.w, size.h));
        self.beside_others(id, ws, start, step)
    }

    /// `start`, or as many steps from it as it takes to cover no window that floats on `ws` already.
    fn beside_others(&self, id: NodeId, ws: WorkspaceId, start: Rect, step: (f32, f32)) -> Point {
        let area = self.workspace_area(ws);
        let others: Vec<Rect> = self.workspaces[&ws]
            .floating
            .iter()
            .filter(|n| **n != id)
            .map(|n| self.floating_place(*n))
            .collect();
        // Past the edge it goes on from the other side.
        let along =
            |from: f32, at: f32, room: f32| from + (at - from).rem_euclid((room + 1.0).max(1.0));
        (0..64)
            .map(|n| {
                let n = n as f32;
                Point::new(
                    along(area.x, start.x + step.0 * n, area.w - start.w),
                    along(area.y, start.y + step.1 * n, area.h - start.h),
                )
            })
            .find(|at| {
                let hides = |o: &Rect| (o.x - at.x).abs() < STEP && (o.y - at.y).abs() < STEP;
                !others.iter().any(hides)
            })
            .unwrap_or(start.origin())
    }

    /// Whether `id` is on `ws`, in the tree or floating. What just opened or is put away is not.
    pub(crate) fn is_attached_to(&self, id: NodeId, ws: WorkspaceId) -> bool {
        let top = self.toplevel(id);
        let shown = |w: &Workspace| self.parent(top).is_some() || w.floating.contains(&top);
        self.workspace_of(id) == Some(ws) && self.workspaces.get(&ws).is_some_and(shown)
    }

    /// Put `id` at `index` among what is at the top of the tree of `ws`.
    pub(crate) fn come_to(&mut self, id: NodeId, ws: WorkspaceId, index: usize) {
        self.detach(id);
        self.reset_size(id);
        self.insert_tiling(ws, id, index);
    }

    /// Put `id` after the tiles of `ws`. The containers in a group come one by one where nothing else
    /// is, as in sway.
    pub(crate) fn come_last(&mut self, id: NodeId, ws: WorkspaceId) {
        self.detach(id);
        if self.is_workspace_empty(ws) && !self.is_window(id) {
            self.unwrap_children(ws, id);
            self.reap_empty(id);
        } else {
            self.come_to(id, ws, usize::MAX);
        }
    }

    /// Insert below a branch, or below a workspace if `parent` is its root.
    pub(crate) fn insert_into(
        &mut self,
        parent: NodeId,
        ws: WorkspaceId,
        id: NodeId,
        index: usize,
    ) {
        if self.is_workspace_root(parent) {
            self.insert_tiling(ws, id, index);
        } else {
            self.insert_child(parent, id, index);
        }
    }

    /// `move container to mark` and the like: `id` goes to where `destination` is.
    pub(crate) fn arrive_beside(&mut self, id: NodeId, destination: NodeId) {
        let Some(ws) = self.workspace_of(destination) else {
            return;
        };
        let way = if self.is_workspace_root(destination) {
            Way::Sent
        } else if self.is_window(destination) {
            Way::After(destination)
        } else {
            Way::Into(destination)
        };
        self.arrive(id, ws, way);
    }
}
