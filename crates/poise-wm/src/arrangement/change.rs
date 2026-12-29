//! What moves, sizes and orders tiles, in the tree or in a flat layout.
//!
//! On a flat workspace only its layout changes. The tree changes when a window comes from another
//! workspace, so that going back to the manual tree finds it as it was.

use super::Arrangement;
use crate::command::{Asked, CommandError, Direction, NotShown, ResizeEdge};
use crate::id::{NodeId, WindowId, WorkspaceId};
use crate::layout::{
    EngineCommand, EngineState, LayoutEngineKind, Put, Spot, Unsaid, View, questions,
};
use crate::seams::Seam;
use crate::state::{ContainerChange, WmEvent, WmState};

/// Put `what` at a spot in the layout `kind`. Where that changes nothing that is seen, or is not
/// possible, the state is as it was.
fn put(
    state: &mut EngineState,
    kind: LayoutEngineKind,
    view: &View,
    what: &[WindowId],
    to: Spot,
) -> Put {
    let was = state.clone();
    let Some(layout) = state.flat_mut(kind) else {
        return Put::Same;
    };
    questions::take_in(layout, view, view.tiles.iter().map(|t| t.window), what);
    // A block in the order that it has there.
    let order = layout.order();
    let mut what = what.to_vec();
    what.sort_by_key(|w| order.iter().position(|o| o == w).unwrap_or(usize::MAX));
    let before = layout.place(view);
    let put = match layout.put(view, &what, to) {
        Put::Done if layout.place(view) == before => Put::Same,
        put => put,
    };
    if put != Put::Done {
        *state = was;
    }
    put
}

impl WmState {
    fn put_flat(&mut self, ws: WorkspaceId, what: &[WindowId], to: Spot) -> Put {
        let Some(w) = self.workspaces.get(&ws) else {
            return Put::Same;
        };
        let view = self.view_of(w);
        let Some(w) = self.workspaces.get_mut(&ws) else {
            return Put::Same;
        };
        let put = put(&mut w.engine_state, w.layout_engine, &view, what, to);
        if put == Put::Done {
            self.mark_dirty(ws);
        }
        put
    }

    /// Whether `window` would be anywhere else on its flat workspace `ws` at that spot.
    pub(super) fn would_move(&self, window: WindowId, ws: WorkspaceId, to: Spot) -> bool {
        self.workspaces.get(&ws).is_some_and(|w| {
            let mut copy = w.engine_state.clone();
            put(&mut copy, w.layout_engine, &self.view_of(w), &[window], to) == Put::Done
        })
    }

    /// Put the tiled `id` at a spot of `ws`, which it may come to now.
    pub(crate) fn put_tile(&mut self, id: NodeId, ws: WorkspaceId, to: Spot) -> Put {
        const GONE: Put = Put::Refused("The place to put the window at is gone");
        let next_to = match to {
            Spot::Toward(dir) => return self.step(id, dir, false),
            Spot::Entering(dir) => {
                self.enter(id, ws, dir, true);
                return Put::Done;
            }
            Spot::New => None,
            Spot::Beside(window, _) | Spot::Instead(window) => match self.node_of(window) {
                Some(n) if n != id && self.workspace_of(n) == Some(ws) && !self.is_floating(n) => {
                    Some(n)
                }
                _ => return GONE,
            },
        };
        if let (Spot::Instead(_), Some(other)) = (to, next_to) {
            return self.swap_tiles(id, other);
        }
        let comes = self.workspace_of(id) != Some(ws);
        if matches!(self.arrangement(ws), Arrangement::Tree) {
            match (to, next_to) {
                (Spot::Beside(_, side), Some(fixed)) => self.drop_beside(id, fixed, side),
                _ if comes => self.come_to(id, ws, usize::MAX),
                _ => return Put::Same,
            }
            return Put::Done;
        }
        if comes {
            match (to, next_to) {
                (Spot::Beside(_, side), Some(fixed)) => {
                    self.add_sibling(fixed, id, side.is_forward());
                    self.reset_size(id);
                }
                _ => self.come_to(id, ws, usize::MAX),
            }
        }
        self.put_flat(ws, &self.windows_under(id), to)
    }

    fn come_to(&mut self, id: NodeId, ws: WorkspaceId, index: usize) {
        self.detach(id);
        self.reset_size(id);
        self.insert_tiling(ws, id, index);
    }

    /// `id` comes to `ws` going `dir`, to the side that it comes in at. Where the tree runs the other
    /// way sway puts it beside the window that had the focus; `beside_all` puts it at that side
    /// there too.
    pub(crate) fn enter(&mut self, id: NodeId, ws: WorkspaceId, dir: Direction, beside_all: bool) {
        match self.arrangement(ws) {
            Arrangement::Tree if beside_all => self.drop_beside_all(id, ws, dir.opposite()),
            Arrangement::Tree => self.enter_tree(id, ws, dir),
            Arrangement::Flat(..) => {
                if self.workspace_of(id) != Some(ws) {
                    self.come_to(id, ws, if dir.is_forward() { 0 } else { usize::MAX });
                }
                self.put_flat(ws, &self.windows_under(id), Spot::Entering(dir));
            }
        }
    }

    /// `move container to mark` between two tiles of one flat workspace, which is all in its layout.
    pub(crate) fn go_beside(&mut self, id: NodeId, destination: NodeId) -> Put {
        let what = self.windows_under(id);
        let there = self.windows_under(destination);
        let next_to = there.into_iter().rfind(|w| !what.contains(w));
        match (self.workspace_of(destination), next_to) {
            (Some(ws), Some(next_to)) => {
                self.put_flat(ws, &what, Spot::Beside(next_to, Direction::Right))
            }
            _ => Put::Same,
        }
    }

    /// `id` went next to `destination` in the tree, as with `move container to mark`: so it does in the
    /// flat layout there.
    pub(crate) fn follow_to(&mut self, id: NodeId, destination: NodeId) {
        if self.share_flat(id, destination) {
            self.go_beside(id, destination);
        }
    }

    /// One step of `id` in what arranges it. In the tree, `seen` leaves out the steps that nobody
    /// would see: of what has all of that side already.
    pub(crate) fn step(&mut self, id: NodeId, dir: Direction, seen: bool) -> Put {
        let Arrangement::Flat(layout, view) = self.arrangement_of(id) else {
            return if seen && self.has_whole_side(id, dir) {
                Put::Edge
            } else {
                self.move_in_tree(id, dir)
            };
        };
        let what = self.windows_under(id);
        let there = questions::neighbour(&layout.place(&view), &view, &what, dir);
        let Some(ws) = self.workspace_of(id) else {
            return Put::Same;
        };
        let put = self.put_flat(ws, &what, Spot::Toward(dir));
        if put == Put::Done
            && let Some(other) = there
        {
            self.traded(id, other);
        }
        put
    }

    /// `id` and `other` changed places in a flat layout. When `id` has the focus, `other` is the one
    /// that had it before, so that the step back finds the same window again.
    pub(crate) fn traded(&mut self, id: NodeId, other: WindowId) {
        let has_focus = (self.focused_node).is_some_and(|f| f == id || self.has_ancestor(f, id));
        if let Some(other) = self.node_of(other).filter(|_| has_focus)
            && matches!(self.arrangement_of(other), Arrangement::Flat(..))
        {
            self.set_focus_inactive(other);
        }
    }

    /// `a` and `b` change places: on one flat workspace in its layout, else in the tree and in the
    /// layouts of both.
    fn swap_tiles(&mut self, a: NodeId, b: NodeId) -> Put {
        let put = self.swap_flat(a, b);
        let ws = self
            .workspace_of(a)
            .filter(|ws| Some(*ws) == self.workspace_of(b));
        let in_layout = ws.is_some_and(|ws| !self.is_tree_seen(ws));
        if !in_layout {
            self.swap_places(a, b);
            return Put::Done;
        }
        put
    }

    /// The part of the flat layouts when `a` and `b` change places in the tree. [`Put::Refused`]: they
    /// can't, as neither of two groups on one workspace goes as one.
    pub(crate) fn swap_flat(&mut self, a: NodeId, b: NodeId) -> Put {
        let tiled_on = |wm: &Self, id: NodeId| {
            let tiled = !wm.is_floating(id) && !wm.is_scratchpad_hidden(id);
            wm.workspace_of(id)
                .filter(|ws| tiled && !wm.is_tree_seen(*ws))
        };
        let windows = [self.windows_under(a), self.windows_under(b)];
        let [of_a, of_b] = [a, b].map(|id| tiled_on(self, id));
        if let (Some(ws), true) = (of_a, of_a == of_b) {
            return match [&windows[0][..], &windows[1][..]] {
                [what, [other]] | [[other], what] => self.put_flat(ws, what, Spot::Instead(*other)),
                _ => Put::Refused("Two groups can't change places in this layout"),
            };
        }
        // What leaves with the first one goes when the workspace is laid out.
        for (ws, leaves, comes) in [(of_a, 0, 1), (of_b, 1, 0)] {
            if let (Some(ws), Some(first)) = (ws, windows[leaves].first()) {
                self.put_flat(ws, &windows[comes], Spot::Instead(*first));
            }
        }
        Put::Done
    }

    /// Make the tiled `id` larger by `px` at `edge` in its flat layout, and return what is resized
    /// along. `None`: the tree does it.
    pub(crate) fn resize_flat(
        &mut self,
        id: NodeId,
        edge: ResizeEdge,
        px: f32,
    ) -> Option<(Put, Vec<WindowId>)> {
        let ws = self.workspace_of(id)?;
        let within = self.parent(id).and_then(|p| self.fullscreen_ancestor(p));
        if self.is_floating(id) || within.is_some() {
            return None;
        }
        let windows = self.windows_under(id);
        let (put, all) = self.change_flat(ws, |layout, view| {
            let put = match view.last_used(windows) {
                Some(window) => layout.resize(view, window, edge, px),
                None => Put::Same,
            };
            (put, layout.order())
        })?;
        if put == Put::Done {
            self.mark_dirty(ws);
        }
        Some((put, all))
    }

    /// Move `seam` by `px`, or as far as there is room. Returns whether it moved.
    pub(crate) fn shift_seam(&mut self, ws: WorkspaceId, seam: &Seam, px: f32) -> bool {
        if px.abs() < 0.01 {
            return false;
        }
        let window = self.focus_inactive_window(seam.before);
        let window = window.and_then(|id| Some(self.containers.get(&id)?.as_leaf()?.window));
        let flat = self.change_flat(ws, |layout, view| {
            window.map(|w| layout.resize(view, w, seam.edge(), px))
        });
        match flat {
            None => self.shift_tree_seam(seam, px),
            Some(put) => put == Some(Put::Done),
        }
    }

    /// Give both sides of `seam` the same length.
    pub(crate) fn even_seam(&mut self, ws: WorkspaceId, seam: &Seam) {
        let window = (self.containers.get(&seam.before))
            .and_then(|c| c.as_leaf())
            .map(|m| m.window);
        let flat = self.change_flat(ws, |layout, view| {
            window.map(|w| layout.even(view, w, seam.edge()));
        });
        if flat.is_none() {
            self.even_tree_seam(seam);
        }
    }

    /// `poise_engine`: arrange `ws` by `kind`. A flat layout that takes over from another one starts
    /// with the order of that.
    pub(crate) fn choose_layout(&mut self, ws: WorkspaceId, kind: LayoutEngineKind) {
        // Nothing holds a strip that is not shown.
        self.let_strip_go(ws);
        let order = match self.arrangement(ws) {
            Arrangement::Tree => None,
            Arrangement::Flat(layout, _) => Some(layout.order()),
        };
        if let Some(w) = self.workspaces.get_mut(&ws) {
            w.layout_engine = kind;
        }
        if let Some(order) = order {
            self.change_flat(ws, |layout, view| {
                questions::take_in(layout, view, order, &[]);
            });
        }
        self.mark_dirty(ws);
    }

    /// `poise_layout ...` on the focused workspace.
    pub(crate) fn say_to_layout(
        &mut self,
        word: &EngineCommand,
        events: &mut Vec<WmEvent>,
    ) -> Result<(), CommandError> {
        let no_workspace = || CommandError::failed("No workspace is focused");
        let ws = self.active_workspace_id().ok_or_else(no_workspace)?;
        // Fingers may still hold the strip that a window covers now.
        let hidden = !self.is_tree_seen(ws) && self.fullscreen_on(ws).is_some();
        if hidden && !matches!(word, EngineCommand::Scroll(_)) {
            return Err(CommandError::failed("A window is fullscreen here"));
        }
        let outcome = self
            .change_flat(ws, |layout, view| layout.say(view, word))
            .unwrap_or(Err(Unsaid::NoSuchWord));
        let outcome = outcome.map_err(|unsaid| match unsaid {
            Unsaid::Because(why) => CommandError::Failed(why),
            Unsaid::NoSuchWord => {
                let layout = self.workspaces.get(&ws).map(|w| w.layout_engine);
                CommandError::NotShown(NotShown {
                    asked: Asked::Word(word.name()),
                    layout: layout.unwrap_or_default(),
                })
            }
        })?;
        if outcome.relayout {
            self.mark_dirty(ws);
        }
        if let Some(id) = self
            .focused_node
            .filter(|_| outcome.relayout && word.reorders())
        {
            if let Some(other) = outcome.traded {
                self.traded(id, other);
            }
            self.lifted = Some(id);
            self.announce_window(id, ContainerChange::Move, events);
        }
        if outcome.side_chosen {
            self.split_command_seq = self.split_command_seq.wrapping_add(1);
        }
        if let Some(id) = outcome.focus.and_then(|w| self.node_of(w)) {
            self.set_focus(id, events);
        }
        Ok(())
    }
}
