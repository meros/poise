//! Where a tiled window that the pointer drags lands: from the tree and a point to a
//! [`Drop`], and from that to the place the window will have there. Nothing here changes
//! anything; [`WmCommand::DropWindow`] carries a drop out (`exec/drop.rs`).
//!
//! The zones are sway's (`seatop_move_tiling.c`): on the centre of a tile the two windows trade
//! places, near one of its edges the window goes beside it, and right at the edge of a container
//! beside the whole container. Three things differ: a gap belongs to the tile nearest to it, the
//! edge of a container counts only where the tile lies at it, and a window can go to all four
//! sides of a tabbed or stacked container, not to two.

use poise_math::{Point, Rect};
use serde::{Deserialize, Serialize};

use crate::command::{Direction, WmCommand};
use crate::id::{NodeId, OutputId, WindowId, WorkspaceId};
use crate::layout::questions::{depth, distance, side_at};
use crate::layout::{SIDES, Spot};
use crate::state::WmState;
use crate::tiled_drag::TiledDrag;
use crate::tree::LayoutMode;
use crate::tree_ops::Way;

/// How near to the edge of a container the pointer means the container and not the tile there
/// (sway's `DROP_LAYOUT_BORDER`).
const CONTAINER_EDGE: f32 = 30.0;
/// The same in a small tile, as a part of its size.
const CONTAINER_EDGE_PART: f32 = 1.0 / 6.0;
/// What a dragged tile does when it is let go.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Drop {
    /// It goes to this spot among the tiles of a workspace.
    Tile { ws: WorkspaceId, at: Spot },
    /// It goes to this side of a container of the manual tree. The root of a workspace stands for
    /// everything tiled on it. Where the containers do not lie along that side already, the two
    /// share the place that the container had. Next to a tab or a stacked title it is one of them.
    Tree { container: NodeId, side: Direction },
    /// It is the first window of a new workspace on this output
    /// ([`WmState::free_workspace_name`]).
    NewWorkspace(OutputId),
    /// It goes right after this container.
    After(NodeId),
    /// It goes to the end of this container.
    Into(NodeId),
    /// It floats on this workspace, with the corner of its frame here.
    Float { ws: WorkspaceId, at: Point },
}

/// The place a drop gives a window, on the screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Landing {
    pub workspace: WorkspaceId,
    pub rect: Rect,
    /// Its title, where it is one of several tabs or stacked windows.
    pub title: Option<Rect>,
    /// How far the strip there is scrolled by then, if it is one.
    pub scroll: f32,
}

/// What the point of a drag is over.
enum Over {
    Tile(NodeId),
    /// The titles of this container.
    Titles(NodeId),
}

impl WmState {
    /// Whether `window` is a tile that can be dragged: it does not float, is not in the
    /// scratchpad, and nothing around it is fullscreen.
    #[must_use]
    pub fn is_draggable_tile(&self, window: WindowId) -> bool {
        self.window_to_node.get(&window).is_some_and(|&id| {
            !self.is_floating(id)
                && !self.is_scratchpad_hidden(id)
                && self.fullscreen_ancestor(id).is_none()
        })
    }

    /// What `window` does when it is let go at `at`, a point of the screen. `None` when
    /// it stays where it is: over its own place, beside a neighbour it lies beside already, over
    /// a panel or something fullscreen, or off the outputs.
    #[must_use]
    pub fn drop_target(&self, window: WindowId, at: Point) -> Option<Drop> {
        let output = self.output_at(at)?;
        let shown = self.outputs.get(&output)?;
        if !shown.usable_area.contains(at) || self.is_output_covered(output) {
            return None;
        }
        self.target_on(window, shown.active_workspace, at, at)
    }

    /// The same on workspace `ws`, shown or not: `at` is where the point is when it is shown.
    /// What a panel covers there belongs to the tile next to it. `None` also when something is
    /// fullscreen on it.
    #[must_use]
    pub fn drop_target_on(&self, window: WindowId, ws: WorkspaceId, at: Point) -> Option<Drop> {
        let output = self.workspaces.get(&ws)?.output?;
        let mut area = self.outputs.get(&output)?.usable_area;
        // A strip goes on beyond the edges of the output.
        if let Some(strip) = self.viewport(ws) {
            area.x -= strip.x;
            area.w += strip.max;
        }
        if self.fullscreen_on(ws).is_some() || self.global_fullscreen().is_some() {
            return None;
        }
        let within = Point::new(
            at.x.clamp(area.x, area.right().max(area.x)),
            at.y.clamp(area.y, area.bottom().max(area.y)),
        );
        // What floats does not scroll with a strip: let go beyond the screen, it stays at its edge.
        let screen = self.outputs.get(&output)?.rect;
        let held = Point::new(at.x.clamp(screen.x, screen.right()), at.y);
        self.target_on(window, ws, within, held)
    }

    /// The pointer lets `window` go over `within`, a point of what the panels leave of `ws`. It has the
    /// window by the point `held`.
    fn target_on(
        &self,
        window: WindowId,
        ws: WorkspaceId,
        within: Point,
        held: Point,
    ) -> Option<Drop> {
        let id = self.node_of(window)?;
        let size = if self.is_floating_toplevel(id) {
            self.floating_place(id).size()
        } else {
            self.size_afloat(id, ws)
        };
        let drag = self.tiled_drag().filter(|drag| drag.window() == window);
        let grip = drag.map_or((0.5, 0.5), TiledDrag::grip);
        let corner = Point::new(
            (held.x - size.w * grip.0).round(),
            (held.y - size.h * grip.1).round(),
        );
        self.place_for(
            id,
            ws,
            Way::At {
                corner,
                point: within,
            },
        )
    }

    /// The spot among the tiles of `ws` that the point `at` means for `id`.
    pub(crate) fn tile_target_on(&self, id: NodeId, ws: WorkspaceId, at: Point) -> Option<Drop> {
        if self.children(self.root_of(ws)?).is_empty() {
            return Some(Drop::Tile { ws, at: Spot::New });
        }
        let window = self.containers.get(&id)?.as_leaf()?.window;
        self.drop_at(window, ws, self.to_canvas(ws, at))
    }

    /// [`Self::drop_target`] in the tree of `ws`.
    pub(crate) fn tree_drop_at(&self, dragged: NodeId, ws: WorkspaceId, p: Point) -> Option<Drop> {
        let to = match self.over(self.root_of(ws)?, p)? {
            Over::Titles(group) => self.title_target(group, dragged, p),
            Over::Tile(tile) => self
                .container_edge_target(tile, dragged, p)
                .or_else(|| self.tile_target(tile, dragged, ws, p)),
        }?;
        (!self.is_there_already(dragged, to)).then_some(to)
    }

    fn over(&self, root: NodeId, p: Point) -> Option<Over> {
        let mut id = root;
        loop {
            let container = self.containers.get(&id)?;
            let Some(layout) = container.layout_mode() else {
                return Some(Over::Tile(id));
            };
            let children = container.children();
            if layout.is_split() {
                let rect = |id: &NodeId| self.containers.get(id).map_or(Rect::ZERO, |c| c.rect);
                id = children
                    .iter()
                    .copied()
                    .min_by(|a, b| distance(rect(a), p).total_cmp(&distance(rect(b), p)))?;
                continue;
            }
            let titles = children.last().and_then(|c| self.deco_rect_for_node(*c));
            if titles.is_some_and(|last| p.y < container.rect.y + last.bottom()) {
                return Some(Over::Titles(id));
            }
            id = self.active_child(id)?;
        }
    }

    /// Between two titles of `group`. Over the title next to its own a window goes past it: the
    /// other half of that title would leave it where it is.
    fn title_target(&self, group: NodeId, dragged: NodeId, p: Point) -> Option<Drop> {
        let container = self.containers.get(&group)?;
        let children = container.children();
        let first = self.deco_rect_for_node(*children.first()?)?;
        let across = container.layout_mode()?.is_horizontal();
        let along = if across {
            (p.x - container.rect.x) / first.w
        } else {
            (p.y - container.rect.y) / first.h
        };
        let index = (along.max(0.0) as usize).min(children.len() - 1);
        let after = match children.iter().position(|c| *c == dragged) {
            Some(own) if own == index => return None,
            Some(own) if own + 1 == index => true,
            Some(own) if own == index + 1 => false,
            _ => along - index as f32 >= 0.5,
        };
        Some(Drop::Tree {
            container: children[index],
            side: match (across, after) {
                (true, false) => Direction::Left,
                (true, true) => Direction::Right,
                (false, false) => Direction::Up,
                (false, true) => Direction::Down,
            },
        })
    }

    /// Right at the edge of `tile`: the innermost container that has its edge there too and does
    /// not lie along that side, so that the edge of the tile itself could not mean it.
    fn container_edge_target(&self, tile: NodeId, dragged: NodeId, p: Point) -> Option<Drop> {
        let rect = self.containers.get(&tile)?.rect;
        let mut near: Vec<(f32, Direction)> = SIDES
            .into_iter()
            .map(|side| (depth(rect, p, side), side))
            .filter(|(depth, side)| {
                let size = if side.is_horizontal() { rect.w } else { rect.h };
                *depth <= CONTAINER_EDGE.min(size * CONTAINER_EDGE_PART)
            })
            .collect();
        near.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut inner = tile;
        while !near.is_empty() {
            let outer = self.parent(inner)?;
            let layout = self.layout_of(outer)?;
            let across = |side: Direction| !layout.is_split() || !layout.is_parallel_to(side);
            // With nothing but the dragged window in it, it is only another name for its place.
            let holds_others = self
                .subtree(outer)
                .iter()
                .any(|n| *n != dragged && self.is_window(*n));
            if holds_others && let Some((_, side)) = near.iter().find(|(_, side)| across(*side)) {
                return Some(Drop::Tree {
                    container: outer,
                    side: *side,
                });
            }
            let siblings = self.children(outer);
            near.retain(|(_, side)| {
                let outermost = if side.is_forward() {
                    siblings.last()
                } else {
                    siblings.first()
                };
                across(*side) || outermost == Some(&inner)
            });
            inner = outer;
        }
        None
    }

    /// Beside `tile` near one of its sides, else in its place.
    fn tile_target(
        &self,
        tile: NodeId,
        dragged: NodeId,
        ws: WorkspaceId,
        p: Point,
    ) -> Option<Drop> {
        if tile == dragged {
            return None;
        }
        let container = self.containers.get(&tile)?;
        let window = container.as_leaf()?.window;
        let at = match side_at(container.rect, p, &SIDES) {
            Some(side) => Spot::Beside(window, side),
            None => Spot::Instead(window),
        };
        Some(Drop::Tile { ws, at })
    }

    /// Whether `to` is where `dragged` is now in the tree.
    fn is_there_already(&self, dragged: NodeId, to: Drop) -> bool {
        let (container, side) = match to {
            Drop::Tree { container, side } => (Some(container), side),
            Drop::Tile {
                at: Spot::Beside(window, side),
                ..
            } => (self.window_to_node.get(&window).copied(), side),
            _ => return false,
        };
        let Some(container) = container else {
            return false;
        };
        let Some(parent) = self.parent(container) else {
            return false;
        };
        let along = self
            .layout_of(parent)
            .is_some_and(|l| l.is_parallel_to(side));
        let neighbour = |id: NodeId| {
            let siblings = self.children(parent);
            let index = siblings.iter().position(|n| *n == id)?;
            if side.is_forward() {
                siblings.get(index + 1)
            } else {
                siblings.get(index.checked_sub(1)?)
            }
        };
        along && neighbour(container) == Some(&dragged)
    }

    /// Where `window` is once it is dropped at `to`, with everything else laid out around it.
    /// Found by doing it to a copy, so that it is always what the drop gives. `None` when the
    /// drop is not possible.
    #[must_use]
    pub fn drop_landing(&self, window: WindowId, to: Drop) -> Option<Landing> {
        let mut after = self.clone_without_history();
        let (_, result) = after.try_apply(WmCommand::DropWindow { window, to });
        result.ok()?;
        let id = *after.window_to_node.get(&window)?;
        let container = after.containers.get(&id)?;
        let title = container
            .parent
            .filter(|p| after.has_titles(*p) && after.layout_of(*p).is_some_and(|l| !l.is_split()))
            .and_then(|p| after.containers.get(&p))
            .and_then(|group| {
                let title = after.deco_rect_for_node(id)?;
                Some(Rect::new(
                    group.rect.x + title.x,
                    group.rect.y + title.y,
                    title.w,
                    title.h,
                ))
            });
        Some(Landing {
            workspace: container.workspace,
            rect: after.screen_rect(id)?,
            title,
            scroll: after.strip_scroll(container.workspace).unwrap_or(0.0),
        })
    }
}

impl LayoutMode {
    /// Whether a container of this layout with one child can turn to `side` instead of being
    /// split anew, as in i3 and sway.
    pub(crate) const fn turns_for(self, children: usize) -> bool {
        self.is_split() && children <= 1
    }
}
