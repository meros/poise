//! Where a tiled window that the pointer drags lands: from the tree and a point to a
//! [`DropTarget`], and from that to the place the window will have there. Nothing here changes
//! anything; [`WmCommand::DropWindow`] carries a target out (`exec/drop.rs`).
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
use crate::layout::LayoutEngineKind;
use crate::state::WmState;
use crate::tree::LayoutMode;

/// How near to the edge of a container the pointer means the container and not the tile there
/// (sway's `DROP_LAYOUT_BORDER`).
const CONTAINER_EDGE: f32 = 30.0;
/// The same in a small tile, as a part of its size.
const CONTAINER_EDGE_PART: f32 = 1.0 / 6.0;
/// How deep the edges of a tile go, as a part of its shorter side; the rest is its centre.
const TILE_EDGE_PART: f32 = 0.3;

const SIDES: [Direction; 4] = [
    Direction::Up,
    Direction::Left,
    Direction::Right,
    Direction::Down,
];

/// What a dragged tile does when it is let go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DropTarget {
    /// It is the first window of this workspace.
    Workspace(WorkspaceId),
    /// It goes to this side of a container. The root of a workspace stands for everything tiled
    /// on it. Where the containers do not lie along that side already, the two share the place
    /// that the container had. Next to a tab or a stacked title it is one of them.
    Beside { container: NodeId, side: Direction },
    /// It trades places with this window.
    Swap(NodeId),
    /// It is the first window of a new workspace on this output
    /// ([`WmState::free_workspace_name`]).
    NewWorkspace(OutputId),
    /// It floats on this workspace, with its corner here.
    Place {
        workspace: WorkspaceId,
        x: i32,
        y: i32,
    },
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

/// From `p` to `rect`, squared; 0 inside.
fn distance(rect: Rect, p: Point) -> f32 {
    let dx = (rect.x - p.x).max(p.x - rect.right()).max(0.0);
    let dy = (rect.y - p.y).max(p.y - rect.bottom()).max(0.0);
    dx * dx + dy * dy
}

/// From `p` to the side of `rect`; less than 0 beyond it.
fn depth(rect: Rect, p: Point, side: Direction) -> f32 {
    match side {
        Direction::Left => p.x - rect.x,
        Direction::Right => rect.right() - p.x,
        Direction::Up => p.y - rect.y,
        Direction::Down => rect.bottom() - p.y,
    }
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

    /// What the tile `window` does when it is let go at `at`, a point of the screen. `None` when
    /// it stays where it is: over its own place, beside a neighbour it lies beside already, over
    /// a panel or something fullscreen, or off the outputs.
    #[must_use]
    pub fn drop_target(&self, window: WindowId, at: Point) -> Option<DropTarget> {
        let output = self.output_at(at)?;
        let shown = self.outputs.get(&output)?;
        if !shown.usable_area.contains(at) || self.is_output_covered(output) {
            return None;
        }
        self.target_on(window, shown.active_workspace, at)
    }

    /// The same on workspace `ws`, shown or not: `at` is where the point is when it is shown.
    /// What a panel covers there belongs to the tile next to it. `None` also when something is
    /// fullscreen on it.
    #[must_use]
    pub fn drop_target_on(
        &self,
        window: WindowId,
        ws: WorkspaceId,
        at: Point,
    ) -> Option<DropTarget> {
        let output = self.workspaces.get(&ws)?.output?;
        let mut area = self.outputs.get(&output)?.usable_area;
        // A strip goes on beyond the edges of the output.
        area.x -= self.strip_scroll(ws).unwrap_or(0.0);
        area.w += self.strip_overflow(ws);
        if self.fullscreen_on(ws).is_some() || self.global_fullscreen().is_some() {
            return None;
        }
        let within = Point::new(
            at.x.clamp(area.x, area.right().max(area.x)),
            at.y.clamp(area.y, area.bottom().max(area.y)),
        );
        self.target_on(window, ws, within)
    }

    fn target_on(&self, window: WindowId, ws: WorkspaceId, at: Point) -> Option<DropTarget> {
        let dragged = *self.window_to_node.get(&window)?;
        let ws = self.workspaces.get(&ws)?;
        // On a strip, containers are where they are when it is not scrolled.
        let viewport = ws.engine_state.engine(ws.layout_engine).viewport();
        let p = at.offset(viewport.map_or(0.0, |v| v.x), 0.0);
        if self.children(ws.root).is_empty() {
            return Some(DropTarget::Workspace(ws.id));
        }
        let target = if ws.layout_engine == LayoutEngineKind::ManualTree {
            match self.over(ws.root, p)? {
                Over::Titles(group) => self.title_target(group, dragged, p),
                Over::Tile(tile) => self
                    .container_edge_target(tile, dragged, p)
                    .or_else(|| self.tile_target(tile, dragged, p, &SIDES)),
            }
        } else {
            let tiles = self.engine_windows(ws.id);
            let rect = |id: &NodeId| self.containers[id].rect;
            let tile = tiles
                .into_iter()
                .min_by(|a, b| distance(rect(a), p).total_cmp(&distance(rect(b), p)))?;
            // The windows of a master and a stack lie below each other, nothing else.
            let sides: &[Direction] = match ws.layout_engine {
                LayoutEngineKind::MasterStack => &[Direction::Up, Direction::Down],
                _ => &SIDES,
            };
            self.tile_target(tile, dragged, p, sides)
        }?;
        (!self.is_there_already(dragged, target)).then_some(target)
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
    fn title_target(&self, group: NodeId, dragged: NodeId, p: Point) -> Option<DropTarget> {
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
        Some(DropTarget::Beside {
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
    fn container_edge_target(&self, tile: NodeId, dragged: NodeId, p: Point) -> Option<DropTarget> {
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
                return Some(DropTarget::Beside {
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

    /// Beside `tile` near one of `sides`, else in its place.
    fn tile_target(
        &self,
        tile: NodeId,
        dragged: NodeId,
        p: Point,
        sides: &[Direction],
    ) -> Option<DropTarget> {
        if tile == dragged {
            return None;
        }
        let rect = self.containers.get(&tile)?.rect;
        let (depth, side) = sides
            .iter()
            .map(|side| (depth(rect, p, *side), *side))
            .min_by(|a, b| a.0.total_cmp(&b.0))?;
        Some(if depth <= rect.w.min(rect.h) * TILE_EDGE_PART {
            DropTarget::Beside {
                container: tile,
                side,
            }
        } else {
            DropTarget::Swap(tile)
        })
    }

    /// Whether `target` is where `dragged` is now.
    fn is_there_already(&self, dragged: NodeId, target: DropTarget) -> bool {
        let DropTarget::Beside { container, side } = target else {
            return false;
        };
        let Some(ws) = self.workspace_of(container) else {
            return false;
        };
        if self.is_flat(ws) {
            return self
                .ask_engine(ws, |engine, view| {
                    engine.is_beside(view, dragged, container, side)
                })
                .unwrap_or(false);
        }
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

    /// Where `window` is once it is dropped on `target`, with everything else laid out around it.
    /// Found by doing it to a copy, so that it is always what the drop gives. `None` when the
    /// drop is not possible.
    #[must_use]
    pub fn drop_landing(&self, window: WindowId, target: DropTarget) -> Option<Landing> {
        let mut after = self.clone_without_history();
        let (_, result) = after.try_apply(WmCommand::DropWindow { window, target });
        result.ok()?;
        let id = *after.window_to_node.get(&window)?;
        let container = after.containers.get(&id)?;
        let ws = after.workspaces.get(&container.workspace)?;
        let viewport = ws.engine_state.engine(ws.layout_engine).viewport();
        let scroll = viewport.map_or(0.0, |v| v.x);
        let on_screen = |r: Rect| Rect::new(r.x - scroll, r.y, r.w, r.h);
        let title = container
            .parent
            .filter(|p| {
                ws.layout_engine == LayoutEngineKind::ManualTree
                    && after.layout_of(*p).is_some_and(|l| !l.is_split())
            })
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
            workspace: ws.id,
            rect: on_screen(container.rect),
            title,
            scroll,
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
