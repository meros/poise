//! A tile that the pointer carries: a small copy of it follows the pointer while its place stays
//! empty, and it lands where the pointer lets it go ([`crate::tiled_drop`]).
//!
//! Until then nothing in the tree changes: not the layout, not the focus, not the undo history,
//! and no client is told anything. So giving the drag up only forgets it.
//!
//! While the shell shows the workspaces as pictures, it says what the pointer is over ([`Over`]):
//! a workspace need not be shown to be dropped on. A floating window is carried so too there, as
//! what the pointer moves is only its picture.
//!
//! One from the scratchpad comes to stay: it lands as a tile does, and is one from then on, also when
//! the pictures are gone before it is let go. On a workspace that floats it floats as the others do.
//!
//! A window can also open in the hand: an app drags a tab out of its window, and the tab is a window
//! from there on. It has no place yet, so it floats with the size its app gave it, and the tiles
//! stay as they are until it lands ([`WmState::is_in_hand`]).

use poise_desktop::{Motion, View};
use poise_math::{Point, Rect};

use crate::command::WmCommand;
use crate::exec::floating::Grab;
use crate::id::{NodeId, OutputId, WindowId, WorkspaceId};
use crate::state::{WmEvent, WmState};
use crate::tiled_drop::{Drop, Landing};

/// The size of the copy, as a part of the window's.
pub const CARRY_SCALE: f32 = 0.55;

/// What the pointer is over while the workspaces are shown as pictures.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Over {
    /// This point of a workspace, where it is on the screen when the workspace is shown. On a
    /// strip that is wider than the screen it can be beyond the edges.
    Workspace(WorkspaceId, Point),
    /// The place on this output of a workspace that is not there yet.
    NewWorkspace(OutputId),
    /// The windows that are put away: one of a workspace goes to them, into the scratchpad.
    PutAway,
    Nothing,
}

/// A tile that the pointer carries.
#[derive(Debug, Clone, PartialEq)]
pub struct TiledDrag {
    window: WindowId,
    /// The point of the window that the pointer has it by, as parts of its width and height.
    grip: (f32, f32),
    pointer: Point,
    /// Where the pointer is drawn, on a whole pixel of its output.
    drawn: Point,
    output: Option<OutputId>,
    /// `None`: what is on the screen there. Else the shell draws the copy in its own way.
    over: Option<Over>,
    /// It came out of the scratchpad, and is in there until it lands.
    put_away: bool,
    landing: Option<(Drop, Landing)>,
    /// `WmState::layout_rev` when `landing` was worked out.
    layout_rev: u64,
}

impl TiledDrag {
    #[must_use]
    pub const fn window(&self) -> WindowId {
        self.window
    }

    /// The output that the pointer is on.
    #[must_use]
    pub const fn output(&self) -> Option<OutputId> {
        self.output
    }

    /// What the pointer is over, while the workspaces are shown as pictures.
    #[must_use]
    pub const fn over(&self) -> Option<Over> {
        self.over
    }

    /// Where the pointer is drawn.
    #[must_use]
    pub const fn drawn_at(&self) -> Point {
        self.drawn
    }

    /// What letting go now does, and where that puts the window. `None`: it stays. A floating
    /// window goes where its picture is, which is no news and not said here.
    #[must_use]
    pub const fn landing(&self) -> Option<&(Drop, Landing)> {
        self.landing.as_ref()
    }

    /// The point of the window at `outer` that the pointer has it by.
    #[must_use]
    pub fn held(&self, outer: Rect) -> Point {
        Point::new(
            outer.x + outer.w * self.grip.0,
            outer.y + outer.h * self.grip.1,
        )
    }

    /// How the window at `outer`, which its place shows at `zoom`, is shown: that point is under the
    /// pointer.
    pub(crate) fn view(&self, outer: Rect, zoom: f32) -> View {
        let held = self.held(outer);
        View {
            offset: Point::new(self.drawn.x - held.x, self.drawn.y - held.y),
            scale: CARRY_SCALE * zoom,
            opacity: 1.0,
            motion: Motion::Follow,
        }
    }

    /// Take over where the pointer is in `now`. `false`, with nothing taken, when that is not
    /// all that differs: also when it comes to the pictures or leaves them.
    pub(crate) fn follow(&mut self, now: &Self) -> bool {
        let moved = Self {
            pointer: now.pointer,
            drawn: now.drawn,
            over: now.over,
            ..self.clone()
        };
        let same = moved == *now && self.over.is_some() == now.over.is_some();
        if same {
            self.pointer = now.pointer;
            self.drawn = now.drawn;
            self.over = now.over;
        }
        same
    }
}

/// The point `at` of a window at `rect`, as parts of its width and height.
fn grip(rect: Rect, at: Point) -> (f32, f32) {
    (
        ((at.x - rect.x) / rect.w).clamp(0.0, 1.0),
        ((at.y - rect.y) / rect.h).clamp(0.0, 1.0),
    )
}

impl WmState {
    /// The tile that the pointer carries, if any.
    #[must_use]
    pub const fn tiled_drag(&self) -> Option<&TiledDrag> {
        self.tiled_drag.as_ref()
    }

    /// The pointer picks up the tile `window` at `at`, a point of the screen. `false` when it is
    /// no tile that can be dragged ([`Self::is_draggable_tile`]) or it is not on screen.
    pub fn begin_tiled_drag(&mut self, window: WindowId, at: Point) -> bool {
        self.pick_up(window, at, None)
    }

    /// The same from a picture of its workspace, for a floating window too
    /// ([`Self::is_carriable`]): the pointer is at `at`, and `over` that window.
    pub fn begin_picture_drag(&mut self, window: WindowId, at: Point, over: Over) -> bool {
        self.pick_up(window, at, Some(over))
    }

    /// The pointer at `at` picks up `window` where it shows that it is put away, by the part `grip`
    /// of its width and height.
    pub fn begin_put_away_drag(&mut self, window: WindowId, grip: (f32, f32), at: Point) -> bool {
        let picks = self.is_window_put_away(window) && self.is_carriable(window);
        if picks {
            self.carry_copy(window, grip, at, Some(Over::PutAway));
        }
        picks
    }

    fn pick_up(&mut self, window: WindowId, at: Point, over: Option<Over>) -> bool {
        // One that is put away is picked up where it is seen: `begin_put_away_drag`.
        if !self.can_carry(window, over) || self.is_window_put_away(window) {
            return false;
        }
        let Some(container) = self
            .window_to_node
            .get(&window)
            .and_then(|id| self.containers.get(id))
        else {
            return false;
        };
        let Some(ws) = self.workspaces.get(&container.workspace) else {
            return false;
        };
        let held = match over {
            None if self.is_workspace_shown(ws.id) => at,
            Some(Over::Workspace(of, p)) if of == ws.id => p,
            _ => return false,
        };
        let Some(rect) = self.screen_rect(container.id) else {
            return false;
        };
        if rect.is_empty() {
            return false;
        }
        self.carry_copy(window, grip(rect, held), at, over);
        true
    }

    /// The pointer at `at` has `window` because a drag of its app says so, by the point `held` of
    /// its content: a tile, or what opened in the hand. `false` when it is neither.
    pub fn begin_app_drag(
        &mut self,
        window: WindowId,
        held: Point,
        at: Point,
        over: Option<Over>,
    ) -> bool {
        if (self.tiled_drag.as_ref()).is_some_and(|drag| drag.window == window) {
            self.carry_on(at, over);
            return true;
        }
        if !self.can_carry(window, over)
            || self.floats_for_itself(window)
            || self.is_window_put_away(window)
        {
            return false;
        }
        let place = |id| Some(self.containers.get(id)?.rect);
        let Some(rect) = self.window_to_node.get(&window).and_then(place) else {
            return false;
        };
        if rect.is_empty() {
            return false;
        }
        // Below the pointer already, it does not move there.
        let held = if self.is_window_visible(window) && rect.contains(at) {
            at
        } else {
            Point::new(rect.x + held.x, rect.y + held.y)
        };
        self.carry_copy(window, grip(rect, held), at, over);
        true
    }

    /// The same for a window that floats for itself: the pointer moves the window. Returns where that
    /// is, and how the pointer holds its corner.
    pub fn begin_app_move(
        &mut self,
        window: WindowId,
        held: Point,
        at: Point,
    ) -> Option<(Rect, Grab)> {
        let start = self.begin_floating_drag(window)?;
        let top = self.toplevel(*self.window_to_node.get(&window)?);
        let content = self.containers.get(&top)?.floating_rect;
        let held = if self.is_window_visible(window) && start.contains(at) {
            at
        } else {
            Point::new(content.x + held.x, content.y + held.y)
        };
        let offset = Point::new(start.x - held.x, start.y - held.y);
        Some((
            start,
            Grab {
                offset,
                scale: None,
            },
        ))
    }

    fn carry_copy(&mut self, window: WindowId, grip: (f32, f32), at: Point, over: Option<Over>) {
        self.tiled_drag = Some(TiledDrag {
            window,
            grip,
            pointer: at,
            drawn: at,
            output: None,
            over,
            put_away: self.is_window_put_away(window),
            landing: None,
            layout_rev: self.layout_rev,
        });
        self.carry_on(at, over);
    }

    /// The pointer moves the floating window `window`, and goes on with a copy of it, which it has
    /// by the same point: it is `over` a picture now. The window is where it was picked up.
    pub fn floating_drag_to_copy(
        &mut self,
        window: WindowId,
        at: Point,
        over: Over,
    ) -> Vec<WmEvent> {
        let held = self.floating_rect(window);
        let events = self.cancel_floating_drag(window);
        if let Some(rect) = held.filter(|_| self.is_carriable(window)) {
            self.carry_copy(window, grip(rect, at), at, Some(over));
        }
        events
    }

    /// And back: the pointer goes on with the floating window itself. Returns where that was and
    /// how the pointer holds its corner.
    pub fn copy_to_floating_drag(&mut self) -> Option<(Rect, Grab)> {
        let drag = self.tiled_drag.take()?;
        let start = self.begin_floating_drag(drag.window)?;
        let held = drag.held(start);
        let offset = Point::new(start.x - held.x, start.y - held.y);
        Some((
            start,
            Grab {
                offset,
                scale: None,
            },
        ))
    }

    /// Whether the pointer can carry `window` from a picture: a tile, or a window that floats by
    /// itself, also in the scratchpad.
    #[must_use]
    pub fn is_carriable(&self, window: WindowId) -> bool {
        self.is_draggable_tile(window)
            || self.window_to_node.get(&window).is_some_and(|&id| {
                self.is_floating_toplevel(id) && self.fullscreen_ancestor(id).is_none()
            })
    }

    /// Whether `window` is by itself in the scratchpad, and no workspace shows it.
    fn is_window_put_away(&self, window: WindowId) -> bool {
        (self.window_to_node.get(&window))
            .is_some_and(|&id| self.is_floating_toplevel(id) && self.is_scratchpad_hidden(id))
    }

    /// Whether `id` opened in the hand and did not land yet: it floats, though nobody asked for that
    /// and its workspace has tiles.
    pub(crate) fn is_in_hand(&self, id: NodeId) -> bool {
        self.is_floating_toplevel(id)
            && !self.is_scratchpad_hidden(id)
            && (self.workspace_of(id)).is_some_and(|ws| !self.floats_at(id, ws))
    }

    /// The new window `id` is in the hand of the pointer, by the point `held` of its content.
    pub(crate) fn open_in_hand(&mut self, id: NodeId, held: Point) {
        let Some(c) = self.containers.get(&id) else {
            return;
        };
        let (Some(window), content) = (c.as_leaf().map(|m| m.window), c.floating_rect) else {
            return;
        };
        if !self.is_in_hand(id) {
            return;
        }
        let area = self.workspace_area(c.workspace);
        let at = self.pointer.unwrap_or_else(|| area.center());
        let held = Point::new(content.x + held.x, content.y + held.y);
        self.tiled_drag = Some(TiledDrag {
            window,
            grip: grip(self.floating_outer(id), held),
            pointer: at,
            drawn: self.drawn_pointer(at),
            output: self.output_at(at),
            over: None,
            put_away: false,
            landing: None,
            layout_rev: self.layout_rev,
        });
    }

    /// What opened in the hand and is held no more is a tile. Part of [`Self::finish_changes`], so no
    /// change leaves one floating.
    pub(crate) fn tile_what_was_in_hand(&mut self, events: &mut Vec<WmEvent>) {
        let held = (self.tiled_drag.as_ref())
            .filter(|drag| self.can_carry(drag.window, drag.over))
            .and_then(|drag| self.window_to_node.get(&drag.window).copied());
        let let_go = |id: &NodeId| Some(*id) != held && self.is_in_hand(*id);
        let floating = self.workspaces.values().filter(|ws| !ws.floats);
        let loose: Vec<NodeId> = floating
            .flat_map(|ws| ws.floating.iter().copied().filter(let_go))
            .collect();
        for id in loose {
            self.set_floating(id, false, events);
        }
    }

    fn can_carry(&self, window: WindowId, over: Option<Over>) -> bool {
        let in_hand = |id: &NodeId| self.is_in_hand(*id) && self.fullscreen_ancestor(*id).is_none();
        match over {
            None => {
                self.is_draggable_tile(window)
                    || self.is_window_put_away(window)
                    || self.window_to_node.get(&window).is_some_and(in_hand)
            }
            Some(_) => self.is_carriable(window),
        }
    }

    /// The pointer is at `at` with the tile it carries. Lays nothing out, except on a copy when
    /// the tile gets another target.
    pub fn carry_tile(&mut self, at: Point) {
        self.carry_on(at, None);
    }

    /// The same while the workspaces are shown as pictures, and the pointer is `over` that.
    pub fn carry_picture(&mut self, at: Point, over: Over) {
        self.carry_on(at, Some(over));
    }

    fn carry_on(&mut self, at: Point, over: Option<Over>) {
        let drawn = self.drawn_pointer(at);
        let output = self.output_at(at);
        let Some(drag) = &mut self.tiled_drag else {
            return;
        };
        drag.pointer = at;
        drag.drawn = drawn;
        // Between two outputs, or beyond them, it stays with the last one.
        drag.output = output.or(drag.output);
        drag.over = over;
        let window = drag.window;
        // One that was put away goes where it is let go on a workspace that floats.
        let stays_floating = |ws| {
            self.is_window_put_away(window) && self.workspaces.get(&ws).is_some_and(|ws| ws.floats)
        };
        let target = match over {
            None => self.drop_target(window, at),
            Some(Over::Workspace(..)) if self.floats_for_itself(window) => None,
            Some(Over::Workspace(ws, _)) if stays_floating(ws) => None,
            Some(Over::Workspace(ws, p)) => self.drop_target_on(window, ws, p),
            Some(Over::NewWorkspace(output)) => Some(Drop::NewWorkspace(output)),
            Some(Over::PutAway | Over::Nothing) => None,
        };
        let known = self.tiled_drag.as_ref().is_some_and(|drag| {
            drag.landing.map(|(t, _)| t) == target && drag.layout_rev == self.layout_rev
        });
        if known {
            return;
        }
        let landing = target.and_then(|t| Some((t, self.drop_landing(window, t)?)));
        if let Some(drag) = &mut self.tiled_drag {
            drag.landing = landing;
            drag.layout_rev = self.layout_rev;
        }
    }

    /// Whether the carried `window` floats where it is let go. One that opened in the hand does not,
    /// and one from the scratchpad does not either.
    #[must_use]
    pub fn floats_for_itself(&self, window: WindowId) -> bool {
        self.floating_rect(window).is_some()
            && !self.is_window_put_away(window)
            && !(self.window_to_node.get(&window)).is_some_and(|&id| self.is_in_hand(id))
    }

    /// Something changed while a tile is carried: it may be no tile any more, or have another
    /// target under the pointer.
    pub(crate) fn refresh_tiled_drag(&mut self) {
        let Some(drag) = &self.tiled_drag else {
            return;
        };
        // One that was put away on the way is let go, and so is one that was brought back.
        let as_before = drag.put_away == self.is_window_put_away(drag.window);
        if as_before && self.can_carry(drag.window, drag.over) {
            self.carry_on(drag.pointer, drag.over);
        } else {
            self.tiled_drag = None;
        }
    }

    /// Give the drag up. The tile is where it was, and goes back there above the others. A window
    /// that opened in the hand was nowhere: it is a tile where it would have opened.
    pub fn cancel_tiled_drag(&mut self) -> Vec<WmEvent> {
        let mut events = Vec::new();
        if let Some(drag) = self.tiled_drag.take()
            && let Some(&id) = self.window_to_node.get(&drag.window)
        {
            if self.is_in_hand(id) {
                self.lift(id);
                self.finish_changes(&mut events);
            } else {
                // No layout follows.
                (self.lifted, self.passes) = (Some(id), true);
            }
        }
        events
    }

    /// The window `id`, which opened in the hand, is let go where it has no target: it is a tile
    /// of what `output` shows, with the focus.
    fn land_anywhere(&mut self, id: NodeId, output: Option<OutputId>) -> Vec<WmEvent> {
        let mut events = Vec::new();
        self.tiled_drag = None;
        self.lift(id);
        let shown = output.and_then(|o| Some(self.outputs.get(&o)?.active_workspace));
        if let Some(ws) = shown {
            self.move_to_workspace_node(id, ws);
        }
        if self.is_in_hand(id) {
            self.set_floating(id, false, &mut events);
        }
        if self.obstructing_fullscreen(id).is_none() {
            self.set_focus(id, &mut events);
        }
        self.finish_changes(&mut events);
        events
    }

    /// The pointer lets the tile go: it lands, as one step to undo, or stays without a target.
    pub fn end_tiled_drag(&mut self) -> Vec<WmEvent> {
        // What changed since the last motion may have taken the target.
        self.refresh_tiled_drag();
        if let Some(drag) = self.tiled_drag.as_ref()
            && drag.over == Some(Over::PutAway)
            && !self.is_window_put_away(drag.window)
            && let Some(id) = self.window_to_node.get(&drag.window).copied()
        {
            self.tiled_drag = None;
            let put_away = WmCommand::MoveToScratchpad.on_container(id);
            return self.apply_transaction("move window", vec![put_away]).events;
        }
        let target = self.tiled_drag.as_ref().and_then(|drag| {
            let landing = drag.landing.map(|(target, _)| target);
            landing.or_else(|| self.floating_target(drag))
        });
        let new = self.tiled_drag.as_ref().and_then(|drag| {
            let id = *self.window_to_node.get(&drag.window)?;
            self.is_in_hand(id).then_some((id, drag.output))
        });
        let Some(to) = target else {
            return match new {
                Some((id, output)) => self.land_anywhere(id, output),
                None => self.cancel_tiled_drag(),
            };
        };
        let Some(drag) = self.tiled_drag.take() else {
            return Vec::new();
        };
        let drop = WmCommand::DropWindow {
            window: drag.window,
            to,
        };
        if let Some((id, output)) = new {
            // The end of its opening, and as that no step to undo.
            let (events, result) = self.try_apply(drop);
            return match result {
                Ok(()) => events,
                Err(_) => self.land_anywhere(id, output),
            };
        }
        self.apply_transaction("move window", vec![drop]).events
    }

    /// Where a floating window goes that is let go in a picture: where that shows it.
    fn floating_target(&self, drag: &TiledDrag) -> Option<Drop> {
        let Some(Over::Workspace(workspace, at)) = drag.over else {
            return None;
        };
        let id: NodeId = *self.window_to_node.get(&drag.window)?;
        let rect = self.containers.get(&id).filter(|c| c.floating)?.rect;
        if self.fullscreen_on(workspace).is_some() {
            return None;
        }
        // What floats does not scroll with a strip: let go beyond the screen, it stays at its edge.
        let screen = self.workspace_output_rect(workspace)?;
        let x = at.x.clamp(screen.x, screen.right());
        Some(Drop::Float {
            ws: workspace,
            x: (x - rect.w * drag.grip.0).round() as i32,
            y: (at.y - rect.h * drag.grip.1).round() as i32,
        })
    }
}
