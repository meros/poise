//! Tree or flat: what a workspace's tiles are arranged by, and every question about them.
//!
//! The manual tree and the layouts of [`crate::layout`] answer the same questions, each in its own
//! way. This is the only place that asks which of them a workspace has; `change` has what moves the
//! tiles. The tree says which windows are tiled and in which groups, also on a flat workspace; a
//! flat layout has their order. It takes in who came and went whenever the workspace is laid out.
//!
//! Above all layouts alike: what floats, and what is in something fullscreen, lies as the tree
//! says ([`WmState::arrangement_of`]). A group goes as one where its windows lie together.

use std::collections::BTreeMap;

use poise_desktop::Side;
use poise_math::{Point, Rect};

use crate::command::{Asked, CommandError, Direction, NotShown};
use crate::exec::{CommandResult, FocusWrapping};
use crate::id::{NodeId, WindowId, WorkspaceId};
use crate::layout::{
    EngineCommand, Layout, Placed, ScrollCommand, Tile, View, Viewport, questions,
};
use crate::seams::Seam;
use crate::state::WmState;
use crate::tiled_drop::Drop;
use crate::tree::{LayoutMode, Workspace};
use crate::tree_layout::{Spacing, enclose_children, layout_subtree};

mod change;

/// What arranges some tiles.
enum Arrangement<'a> {
    /// sway's tree.
    Tree,
    /// A layout with an order of its own, and what it sees now.
    Flat(&'a dyn Layout, View),
}

impl WmState {
    fn arrangement(&self, ws: WorkspaceId) -> Arrangement<'_> {
        let flat = (self.workspaces.get(&ws))
            .and_then(|w| Some((w.engine_state.flat(w.layout_engine)?, self.view_of(w))));
        match flat {
            Some((layout, view)) => Arrangement::Flat(layout, view),
            None => Arrangement::Tree,
        }
    }

    /// What arranges `id` and what is beside it.
    fn arrangement_of(&self, id: NodeId) -> Arrangement<'_> {
        match self.workspace_of(id) {
            Some(ws) if !self.has_titles(id) => self.arrangement(ws),
            _ => Arrangement::Tree,
        }
    }

    fn view_of(&self, ws: &Workspace) -> View {
        let focused = self.focused_window();
        let nodes = self.subtree(ws.root).into_iter();
        let tiles: Vec<Tile> = nodes
            .filter_map(|n| {
                let c = self.containers.get(&n)?;
                Some(Tile {
                    window: c.as_leaf()?.window,
                    used: c.focus_seq,
                })
            })
            .collect();
        View {
            focused: focused.filter(|w| tiles.iter().any(|t| t.window == *w)),
            tiles,
            area: self.workspace_area(ws.id),
            gap: self.effective_workspace_gaps(ws.id).inner,
            pinned: (self.seam_grip.as_ref()).is_some_and(|grip| grip.holds(ws.id)),
        }
    }

    /// Let the flat layout of `ws` change. `None`: it has none.
    fn change_flat<R>(
        &mut self,
        ws: WorkspaceId,
        f: impl FnOnce(&mut dyn Layout, &View) -> R,
    ) -> Option<R> {
        let view = self.view_of(self.workspaces.get(&ws)?);
        let w = self.workspaces.get_mut(&ws)?;
        Some(f(w.engine_state.flat_mut(w.layout_engine)?, &view))
    }

    pub(crate) fn node_of(&self, window: WindowId) -> Option<NodeId> {
        self.window_to_node.get(&window).copied()
    }

    /// Where the flat layout of `ws` has everything.
    fn placed_flat(&self, ws: WorkspaceId) -> Option<Placed> {
        match self.arrangement(ws) {
            Arrangement::Tree => None,
            Arrangement::Flat(layout, view) => Some(layout.place(&view)),
        }
    }

    /// The place that `id` has in the flat layout of its workspace, also while it is fullscreen.
    /// `None`: there is no such layout, or `id` is not in it.
    pub(crate) fn flat_rect(&self, id: NodeId) -> Option<Rect> {
        let windows = self.windows_under(id);
        let placed = self.placed_flat(self.workspace_of(id)?)?;
        let tiles = placed.tiles.iter();
        tiles
            .filter(|t| windows.contains(&t.window))
            .map(|t| t.rect)
            .reduce(Rect::union)
    }
}

/// Laying out.
impl WmState {
    /// Give everything on `ws` its place.
    pub(crate) fn lay_out(&mut self, ws: WorkspaceId, area: Rect, spacing: Spacing) {
        let placed = self.change_flat(ws, |layout, view| {
            questions::take_in(layout, view, view.tiles.iter().map(|t| t.window), &[]);
            layout.settle(view);
            layout.place(view)
        });
        let Some(w) = self.workspaces.get(&ws) else {
            return;
        };
        match placed {
            None => layout_subtree(w.root, area, spacing, &mut self.containers),
            Some(placed) => {
                for tile in &placed.tiles {
                    let node = self.window_to_node.get(&tile.window);
                    if let Some(c) = node.and_then(|id| self.containers.get_mut(id)) {
                        c.rect = tile.rect;
                    }
                }
                enclose_children(w.root, &mut self.containers);
                if let Some(root) = self.containers.get_mut(&w.root) {
                    root.rect = area;
                }
            }
        }
        for id in w.floating.clone() {
            layout_subtree(id, self.floating_outer(id), spacing, &mut self.containers);
        }
        debug_assert_eq!(self.audit_order(ws), Ok(()));
    }

    /// The focus or the pointer's hold may have changed: a strip shows the window that had the focus
    /// last. Keys and fingers scroll the workspace in front, so they hold no other one.
    pub(crate) fn settle_layouts(&mut self) {
        let in_front = self.active_workspace_id();
        let all: Vec<WorkspaceId> = self.workspaces.keys().copied().collect();
        for ws in all {
            if Some(ws) != in_front {
                self.let_strip_go(ws);
            }
            self.change_flat(ws, |layout, view| layout.settle(view));
        }
    }

    fn let_strip_go(&mut self, ws: WorkspaceId) {
        if self.viewport(ws).is_some_and(|v| v.held) {
            self.change_flat(ws, |layout, view| {
                let _ = layout.say(view, &EngineCommand::Scroll(ScrollCommand::End));
            });
        }
    }

    /// A flat layout has the windows that the tree has.
    pub(crate) fn audit_order(&self, ws: WorkspaceId) -> Result<(), String> {
        let Arrangement::Flat(layout, view) = self.arrangement(ws) else {
            return Ok(());
        };
        let mut order = layout.order();
        let mut tiles: Vec<WindowId> = view.tiles.iter().map(|t| t.window).collect();
        order.sort_unstable();
        tiles.sort_unstable();
        if order == tiles {
            Ok(())
        } else {
            Err(format!("the layout of {ws} has {order:?}, not {tiles:?}"))
        }
    }
}

/// How it is shown.
impl WmState {
    /// Whether the tiles of `ws` are where its tree has them. A flat layout places windows only.
    pub(crate) fn is_tree_seen(&self, ws: WorkspaceId) -> bool {
        let flat = |w: &Workspace| w.engine_state.flat(w.layout_engine).is_some();
        !self.workspaces.get(&ws).is_some_and(flat)
    }

    /// Whether `id` is where the tree has it, so that a container has titles there and shows one of
    /// its tabs. What floats or is in something fullscreen is in a tree of its own.
    pub(crate) fn has_titles(&self, id: NodeId) -> bool {
        self.is_floating(id)
            || self.fullscreen_ancestor(id).is_some()
            || self.workspace_of(id).is_none_or(|ws| self.is_tree_seen(ws))
    }

    /// Whether a command may change how the tree arranges what is in `container`: only where that is
    /// seen. Every command that edits the tree within a workspace asks this before it changes
    /// anything, so that going back to the manual tree finds it as it was left.
    pub(crate) fn check_shown(&self, container: NodeId, asked: Asked) -> CommandResult {
        let on = self.workspace_of(container);
        match on.and_then(|ws| self.workspaces.get(&ws)) {
            Some(ws) if !self.has_titles(container) => Err(CommandError::NotShown(NotShown {
                asked,
                layout: ws.layout_engine,
            })),
            _ => Ok(()),
        }
    }

    /// Whether a flat layout has both `a` and `b`, on one workspace: what is between them is its own,
    /// and the tree there is not seen.
    pub(crate) fn share_flat(&self, a: NodeId, b: NodeId) -> bool {
        self.workspace_of(a) == self.workspace_of(b)
            && [a, b].map(|id| self.has_titles(id)) == [false; 2]
    }

    /// The nearest of `groups`, which go up or down the tree from `id`, that is seen to be another
    /// selection. The tree's own nesting is not seen in a flat layout, only which windows are in it.
    pub(crate) fn seen_group(
        &self,
        id: NodeId,
        groups: impl IntoIterator<Item = NodeId>,
    ) -> Option<NodeId> {
        let count = self.windows_under(id).len();
        let mut groups = groups.into_iter();
        groups.find(|g| self.has_titles(*g) || self.windows_under(*g).len() != count)
    }

    /// Whether `id` has a place of its own: it is in front in every group of tabs around it whose
    /// members share one. Nothing outside of a fullscreen container matters to what is in it.
    pub(crate) fn has_own_place(&self, id: NodeId) -> bool {
        let top = self.fullscreen_ancestor(id);
        std::iter::successors(Some(id), |n| self.parent(*n))
            .take_while(|n| Some(*n) != top)
            .all(|n| {
                self.parent(n).is_none_or(|p| {
                    self.layout_of(p).is_none_or(LayoutMode::is_split)
                        || !self.has_titles(p)
                        || self.active_child(p) == Some(n)
                })
            })
    }

    /// Where the screen is on the strip of `ws`. `None`: it does not scroll.
    pub(crate) fn viewport(&self, ws: WorkspaceId) -> Option<Viewport> {
        self.placed_flat(ws)?.scroll
    }

    /// How far the strip of `ws` is scrolled, if it has one: its space is drawn shifted left by
    /// that.
    #[must_use]
    pub fn strip_scroll(&self, ws: WorkspaceId) -> Option<f32> {
        self.viewport(ws).map(|v| v.x)
    }

    /// How much wider than the output the strip of `ws` is: how far it can scroll. 0 without one.
    #[must_use]
    pub fn strip_overflow(&self, ws: WorkspaceId) -> f32 {
        self.viewport(ws).map_or(0.0, |v| v.max)
    }

    fn own_zoom(&self, id: NodeId) -> Option<f32> {
        self.containers.get(&id)?.as_leaf()?.zoom
    }

    /// The windows of `ws` that their layout shows larger or smaller than their apps draw them, and
    /// how much. A window's own zoom goes before that, and stays when it floats or is fullscreen.
    pub(crate) fn layout_zooms(&self, ws: WorkspaceId) -> BTreeMap<NodeId, f32> {
        let tiles = self.placed_flat(ws).unwrap_or_default().tiles;
        (tiles.into_iter().filter(|t| t.zoom != 1.0))
            .filter_map(|t| Some((self.node_of(t.window)?, t.zoom)))
            .filter(|(id, _)| self.fullscreen_ancestor(*id).is_none())
            .collect()
    }

    /// How large the window `id` is shown: 1, or its zoom.
    pub(crate) fn zoom_of(&self, id: NodeId) -> f32 {
        self.own_zoom(id).unwrap_or_else(|| self.layout_zoom_of(id))
    }

    /// The same without a zoom of its own.
    pub(crate) fn layout_zoom_of(&self, id: NodeId) -> f32 {
        let ws = self.workspace_of(id);
        ws.and_then(|ws| self.layout_zooms(ws).get(&id).copied())
            .unwrap_or(1.0)
    }

    /// The rect that the frame of `window` is laid out in: [`Self::window_rect`], or another one
    /// around the same center when it is zoomed.
    #[must_use]
    pub fn frame_rect(&self, window: WindowId) -> Option<Rect> {
        let id = self.node_of(window)?;
        Some(self.window_rect(window)?.scaled(1.0 / self.zoom_of(id)))
    }

    /// The side of `id` that the next window opens at, when the user chose one.
    pub(crate) fn opens_beside(&self, id: NodeId) -> Option<Side> {
        if !self.is_window(id) || self.is_floating(id) {
            return None;
        }
        let Arrangement::Flat(layout, view) = self.arrangement(self.workspace_of(id)?) else {
            return self.tree_opens_beside(id);
        };
        let (window, side) = layout.place(&view).opens?;
        (self.node_of(window) == Some(id)).then_some(match side {
            Direction::Left => Side::Left,
            Direction::Right => Side::Right,
            Direction::Up => Side::Top,
            Direction::Down => Side::Bottom,
        })
    }
}

/// What lies where.
impl WmState {
    /// What `focus <dir>` goes to from the tiled `id`.
    pub(crate) fn tiled_neighbour(
        &self,
        id: NodeId,
        dir: Direction,
        descend: bool,
    ) -> Option<NodeId> {
        let Arrangement::Flat(layout, view) = self.arrangement_of(id) else {
            return self.tree_neighbour(id, dir, descend);
        };
        let from = self.windows_under(id);
        questions::neighbour(&layout.place(&view), &view, &from, dir)
            .and_then(|w| self.node_of(w))
            .or_else(|| self.beyond_workspace(self.workspace_of(id)?, dir))
    }

    /// What `focus next|prev` goes to from `id`, where that has an order of its own. In the tree they
    /// are directions.
    pub(crate) fn flat_next(&self, id: NodeId, forward: bool) -> Option<Option<NodeId>> {
        let Arrangement::Flat(layout, _) = self.arrangement_of(id) else {
            return None;
        };
        let around = self.focus_wrapping != FocusWrapping::No;
        let next = questions::next_in_order(layout, &self.windows_under(id), forward, around);
        Some(next.and_then(|w| self.node_of(w)))
    }

    /// The tile of `ws` that the focus gets to when it comes in going `dir`.
    pub(crate) fn entry_tile(&self, ws: WorkspaceId, dir: Direction) -> Option<NodeId> {
        match self.arrangement(ws) {
            Arrangement::Tree => self.tree_entry(ws, dir),
            Arrangement::Flat(layout, view) => {
                questions::entry(&layout.place(&view), &view, dir).and_then(|w| self.node_of(w))
            }
        }
    }

    /// What the tile `window` does when it is let go at `p`, a point of the plane of `ws`, which has
    /// tiles. `None`: it stays.
    pub(crate) fn drop_at(&self, window: WindowId, ws: WorkspaceId, p: Point) -> Option<Drop> {
        let Arrangement::Flat(layout, view) = self.arrangement(ws) else {
            return self.tree_drop_at(self.node_of(window)?, ws, p);
        };
        let at = questions::spot_at(&layout.place(&view), window, p)?;
        let stays = self.window_workspace(window) == Some(ws) && !self.would_move(window, ws, at);
        (!stays).then_some(Drop::Tile { ws, at })
    }

    /// The edges between the tiles of `ws`, as it is shown.
    #[must_use]
    pub fn seams(&self, ws: WorkspaceId) -> Vec<Seam> {
        let Some(placed) = self.placed_flat(ws) else {
            return self.tree_seams(ws);
        };
        (placed.edges.iter())
            .filter_map(|e| {
                Some(Seam {
                    before: self.node_of(e.before)?,
                    upright: e.upright,
                    rect: e.rect,
                    shares: e.shares,
                })
            })
            .collect()
    }

    /// What has the upright edges left and right of the tile `id` before it, and the level ones above
    /// and below.
    pub(crate) fn seams_around(&self, ws: WorkspaceId, id: NodeId) -> [[Option<NodeId>; 2]; 2] {
        match self.arrangement(ws) {
            Arrangement::Tree => self.tree_seams_around(id),
            Arrangement::Flat(..) => {
                let rect = self.containers.get(&id).map_or(Rect::ZERO, |c| c.rect);
                crate::seams::around(&self.seams(ws), rect)
            }
        }
    }
}
