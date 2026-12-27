//! A tile that the pointer carries: a small copy of it follows the pointer while its place stays
//! empty, and it lands where the pointer lets it go ([`crate::tiled_drop`]).
//!
//! Until then nothing in the tree changes: not the layout, not the focus, not the undo history,
//! and no client is told anything. So giving the drag up only forgets it.
//!
//! While the shell shows the workspaces as pictures, it says what the pointer is over ([`Over`]):
//! a workspace need not be shown to be dropped on. A floating window is carried so too there, as
//! what the pointer moves is only its picture.

use poise_desktop::{Motion, View};
use poise_math::{Point, Rect};

use crate::command::WmCommand;
use crate::exec::floating::Grab;
use crate::id::{NodeId, OutputId, WindowId, WorkspaceId};
use crate::state::{WmEvent, WmState};
use crate::tiled_drop::{DropTarget, Landing};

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
    landing: Option<(DropTarget, Landing)>,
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
    pub const fn landing(&self) -> Option<&(DropTarget, Landing)> {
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

    fn pick_up(&mut self, window: WindowId, at: Point, over: Option<Over>) -> bool {
        if !self.can_carry(window, over) {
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
        let viewport = ws.engine_state.engine(ws.layout_engine).viewport();
        // Floating windows do not scroll with a strip.
        let scroll = viewport.filter(|_| !container.floating);
        let x = held.x + scroll.map_or(0.0, |v| v.x);
        let rect = container.rect;
        if rect.is_empty() {
            return false;
        }
        self.carry_copy(window, grip(rect, Point::new(x, held.y)), at, over);
        true
    }

    fn carry_copy(&mut self, window: WindowId, grip: (f32, f32), at: Point, over: Option<Over>) {
        self.tiled_drag = Some(TiledDrag {
            window,
            grip,
            pointer: at,
            drawn: at,
            output: None,
            over,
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
    /// itself.
    #[must_use]
    pub fn is_carriable(&self, window: WindowId) -> bool {
        self.is_draggable_tile(window)
            || self.window_to_node.get(&window).is_some_and(|&id| {
                self.is_floating_toplevel(id)
                    && !self.is_scratchpad_hidden(id)
                    && self.fullscreen_ancestor(id).is_none()
            })
    }

    fn can_carry(&self, window: WindowId, over: Option<Over>) -> bool {
        match over {
            None => self.is_draggable_tile(window),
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
        let target = match over {
            None => self.drop_target(window, at),
            Some(Over::Workspace(..)) if self.floating_rect(window).is_some() => None,
            Some(Over::Workspace(ws, p)) => self.drop_target_on(window, ws, p),
            Some(Over::NewWorkspace(output)) => Some(DropTarget::NewWorkspace(output)),
            Some(Over::Nothing) => None,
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

    /// Something changed while a tile is carried: it may be no tile any more, or have another
    /// target under the pointer.
    pub(crate) fn refresh_tiled_drag(&mut self) {
        let Some(drag) = &self.tiled_drag else {
            return;
        };
        if self.can_carry(drag.window, drag.over) {
            self.carry_on(drag.pointer, drag.over);
        } else {
            self.tiled_drag = None;
        }
    }

    /// Give the drag up. The tile is where it was, and goes back there above the others.
    pub fn cancel_tiled_drag(&mut self) {
        if let Some(drag) = self.tiled_drag.take()
            && let Some(&id) = self.window_to_node.get(&drag.window)
        {
            self.lifted = Some(id);
        }
    }

    /// The pointer lets the tile go: it lands, as one step to undo, or stays without a target.
    pub fn end_tiled_drag(&mut self) -> Vec<WmEvent> {
        // What changed since the last motion may have taken the target.
        self.refresh_tiled_drag();
        let target = self.tiled_drag.as_ref().and_then(|drag| {
            let landing = drag.landing.map(|(target, _)| target);
            landing.or_else(|| self.floating_target(drag))
        });
        let Some(target) = target else {
            self.cancel_tiled_drag();
            return Vec::new();
        };
        let Some(drag) = self.tiled_drag.take() else {
            return Vec::new();
        };
        let drop = WmCommand::DropWindow {
            window: drag.window,
            target,
        };
        self.apply_transaction("move window", vec![drop]).events
    }

    /// Where a floating window goes that is let go in a picture: where that shows it.
    fn floating_target(&self, drag: &TiledDrag) -> Option<DropTarget> {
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
        Some(DropTarget::Place {
            workspace,
            x: (x - rect.w * drag.grip.0).round() as i32,
            y: (at.y - rect.h * drag.grip.1).round() as i32,
        })
    }
}
