//! The mouse on the edges between tiles: the cursor and the look say that there is one, the left
//! button moves it, and a second click makes both sides alike. `floating_modifier` with the
//! resizing button does it from anywhere in a tile. The edges are in [`poise_wm::seams`].

use poise_math::Point;
use poise_shell::{CursorShape, Effect, Effects, Engine};
use poise_types::WindowId;

use crate::ShellI3;
use crate::hold::Owner;
use crate::pointer::{DOUBLE_CLICK_MS, DOUBLE_CLICK_PX};

const BTN_LEFT: u32 = 0x110;
/// How far the pointer goes with the button down before an edge comes along: a hand is not quite
/// still when it clicks.
const SLACK: f32 = 2.0;

/// The mouse on an edge.
#[derive(Debug, Default)]
pub(crate) struct SeamPointer {
    /// The last click that moved nothing, for double clicks.
    clicked: Option<(Point, u64)>,
    cursor: Option<CursorShape>,
}

impl ShellI3 {
    /// Whether the tiles under `at` are what the pointer is on there: no floating window, panel or
    /// menu is above them.
    fn tiles_are_on_top(&self, eng: &dyn Engine, at: Point) -> bool {
        if !self.stage.at_rest()
            || self.system_menu.is_some()
            || !self.owner.is_free()
            // Not the owner: during a press that is the shell already.
            || eng.world().seat().pointer_grabbed
            || crate::mode::on_panel(eng.scene(), at)
        {
            return false;
        }
        let window = self.window_at(eng.scene(), at);
        window.is_none_or(|w| self.wm.is_draggable_tile(w) && !self.wm.is_inside_tile(w, at))
    }

    /// The pointer moved to `at` with nothing in its hand. Returns whether it is on an edge.
    pub(crate) fn hover_seam(&mut self, eng: &dyn Engine, at: Point, fx: &mut Effects) -> bool {
        if !self.tiles_are_on_top(eng, at) || self.wm.hover_seams(at).is_none() {
            self.leave_seam(fx);
            return false;
        }
        self.show_seam(fx);
        true
    }

    /// The cursor and the look show the edges the pointer has now.
    fn show_seam(&mut self, fx: &mut Effects) {
        let shape = self.wm.seam_axes().map(|on| match (on.upright, on.level) {
            (true, true) => CursorShape::Move,
            (true, false) => CursorShape::ColResize,
            _ => CursorShape::RowResize,
        });
        if self.seam.cursor != shape {
            self.seam.cursor = shape;
            fx.push(Effect::CursorShape(shape));
        }
        fx.push(Effect::Redraw);
    }

    /// The pointer is on no edge any more.
    pub(crate) fn leave_seam(&mut self, fx: &mut Effects) {
        if self.wm.leave_seams() || self.seam.cursor.is_some() {
            self.show_seam(fx);
        }
    }

    /// A button went down at `at`: the left one takes the edge there. A second click on it gives
    /// both sides the same size. Returns whether there was one.
    pub(crate) fn press_seam(
        &mut self,
        eng: &mut dyn Engine,
        button: u32,
        at: Point,
        fx: &mut Effects,
    ) -> bool {
        if button != BTN_LEFT || !self.hover_seam(eng, at, fx) {
            return false;
        }
        let now = eng.now_ms();
        let double = self.seam.clicked.take().is_some_and(|(p, t)| {
            now.saturating_sub(t) <= DOUBLE_CLICK_MS && p.distance_to(at) <= DOUBLE_CLICK_PX
        });
        if double {
            let events = self.wm.even_seams();
            self.handle_wm_events(eng, events, fx);
            self.hover_seam(eng, at, fx);
            return true;
        }
        if self.wm.hold_seams() {
            self.seam.clicked = Some((at, now));
            self.hold(
                Owner::Seam {
                    button,
                    from: Some(at),
                },
                fx,
            );
            self.show_seam(fx);
        }
        true
    }

    /// The button went down in the tile `window`: its nearest edges come along with the pointer.
    pub(crate) fn hold_tile_edges(
        &mut self,
        eng: &dyn Engine,
        window: WindowId,
        button: u32,
        fx: &mut Effects,
    ) -> bool {
        let at = eng.world().seat().pointer;
        if !self.wm.hold_seams_of(window, at) {
            return false;
        }
        self.seam.clicked = None;
        self.hold(
            Owner::Seam {
                button,
                from: Some(at),
            },
            fx,
        );
        self.show_seam(fx);
        true
    }

    /// The pointer went to `at`: the edge that `button` holds since `from` comes along.
    pub(crate) fn carry_seam(
        &mut self,
        eng: &mut dyn Engine,
        (button, from): (u32, Option<Point>),
        at: Point,
        fx: &mut Effects,
    ) {
        if from.is_some_and(|p| (p.x - at.x).hypot(p.y - at.y) < SLACK) {
            return;
        }
        self.owner = Owner::Seam { button, from: None };
        self.seam.clicked = None;
        let events = self.wm.move_seams(at);
        self.handle_wm_events(eng, events, fx);
        fx.push(Effect::Redraw);
    }

    /// The pointer at `at` let the edge go: it stays where it is, as one step to undo, when that is
    /// `done`. Else it goes back to where it was taken.
    pub(crate) fn end_seam(
        &mut self,
        eng: &mut dyn Engine,
        done: bool,
        at: Point,
        fx: &mut Effects,
    ) {
        let events = if done {
            self.wm.drop_seams()
        } else {
            self.wm.cancel_seams()
        };
        self.show_seam(fx);
        self.handle_wm_events(eng, events, fx);
        if done {
            self.hover_seam(eng, at, fx);
        }
    }

    /// Something changed under the pointer: it is not on an edge that is gone or out of sight.
    pub(crate) fn check_seam(&mut self, fx: &mut Effects) {
        // One that it holds goes on while the workspaces settle.
        let settles = !self.stage.at_rest() && !self.holds_seam();
        if self.wm.seam_axes().is_some() && (settles || !self.wm.has_seams()) {
            self.leave_seam(fx);
        }
    }
}
