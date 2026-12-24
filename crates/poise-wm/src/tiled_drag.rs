//! A tile that the pointer carries: a small copy of it follows the pointer while its place stays
//! empty, and it lands where the pointer lets it go ([`crate::tiled_drop`]).
//!
//! Until then nothing in the tree changes: not the layout, not the focus, not the undo history,
//! and no client is told anything. So giving the drag up only forgets it.

use poise_desktop::{Motion, View};
use poise_math::{Point, Rect};

use crate::command::WmCommand;
use crate::id::{OutputId, WindowId};
use crate::state::{WmEvent, WmState};
use crate::tiled_drop::{DropTarget, Landing};

/// The size of the copy, as a part of the window's.
pub const CARRY_SCALE: f32 = 0.55;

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

    /// What letting go now does, and where that puts the window. `None`: it stays.
    #[must_use]
    pub const fn landing(&self) -> Option<&(DropTarget, Landing)> {
        self.landing.as_ref()
    }

    /// The point of the window at `outer` that the pointer has it by.
    pub(crate) fn held(&self, outer: Rect) -> Point {
        Point::new(
            outer.x + outer.w * self.grip.0,
            outer.y + outer.h * self.grip.1,
        )
    }

    /// How the window at `outer` is shown: that point is under the pointer.
    pub(crate) fn view(&self, outer: Rect) -> View {
        let held = self.held(outer);
        View {
            offset: Point::new(self.drawn.x - held.x, self.drawn.y - held.y),
            scale: CARRY_SCALE,
            opacity: 1.0,
            motion: Motion::Follow,
        }
    }

    /// Take over where the pointer is in `now`. `false`, with nothing taken, when that is not
    /// all that differs.
    pub(crate) fn follow(&mut self, now: &Self) -> bool {
        let same = Self {
            pointer: now.pointer,
            drawn: now.drawn,
            ..self.clone()
        } == *now;
        if same {
            self.pointer = now.pointer;
            self.drawn = now.drawn;
        }
        same
    }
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
        if !self.is_draggable_tile(window) {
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
        let viewport = ws.engine_state.engine(ws.layout_engine).viewport();
        let x = at.x + viewport.map_or(0.0, |v| v.x);
        let rect = container.rect;
        if rect.is_empty() || !self.is_workspace_shown(ws.id) {
            return false;
        }
        self.tiled_drag = Some(TiledDrag {
            window,
            grip: (
                ((x - rect.x) / rect.w).clamp(0.0, 1.0),
                ((at.y - rect.y) / rect.h).clamp(0.0, 1.0),
            ),
            pointer: at,
            drawn: at,
            output: None,
            landing: None,
            layout_rev: self.layout_rev,
        });
        self.carry_tile(at);
        true
    }

    /// The pointer is at `at` with the tile it carries. Lays nothing out, except on a copy when
    /// the tile gets another target.
    pub fn carry_tile(&mut self, at: Point) {
        let drawn = self.drawn_pointer(at);
        let output = self.output_at(at);
        let Some(drag) = &mut self.tiled_drag else {
            return;
        };
        drag.pointer = at;
        drag.drawn = drawn;
        // Between two outputs, or beyond them, it stays with the last one.
        drag.output = output.or(drag.output);
        let window = drag.window;
        let target = self.drop_target(window, at);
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
        if self.is_draggable_tile(drag.window) {
            self.carry_tile(drag.pointer);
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
        let landing = self.tiled_drag.as_ref().and_then(|drag| drag.landing);
        let Some((target, _)) = landing else {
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
}
