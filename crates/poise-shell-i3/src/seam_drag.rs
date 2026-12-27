//! The mouse on the edges between tiles: the cursor and the look say that there is one, the left
//! button moves it, and a second click makes both sides alike. `floating_modifier` with the
//! resizing button does it from anywhere in a tile. The edges are in [`poise_wm::seams`].

use poise_math::Point;
use poise_shell::{CursorShape, Effect, Effects, Engine};
use poise_types::WindowId;

use crate::ShellI3;
use crate::pointer::DOUBLE_CLICK_MS;

const BTN_LEFT: u32 = 0x110;
/// How far the pointer goes with the button down before an edge comes along: a hand is not quite
/// still when it clicks.
const SLACK: f32 = 2.0;

/// The mouse on an edge.
#[derive(Debug, Default)]
pub(crate) struct SeamPointer {
    /// The button that holds one, and where it went down. No place once the edge moved.
    hold: Option<(u32, Option<Point>)>,
    /// The last click that moved nothing, for double clicks.
    clicked: Option<(Point, u64)>,
    cursor: Option<CursorShape>,
}

impl ShellI3 {
    /// The button that holds an edge, if one is held.
    pub(crate) fn seam_button(&self) -> Option<u32> {
        self.seam.hold.map(|(button, _)| button)
    }

    /// Whether the tiles under `at` are what the pointer is on there: no floating window, panel or
    /// menu is above them.
    fn tiles_are_on_top(&self, eng: &dyn Engine, at: Point) -> bool {
        if self.stage.overview().is_some()
            || self.system_menu.is_some()
            || self.carry.is_some()
            || eng.world().seat().pointer_grabbed
            || crate::overview::on_panel(eng.scene(), at)
        {
            return false;
        }
        let window = poise_input::hit_test(eng.scene(), at).and_then(|h| h.window_id);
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

    /// The pointer is on no edge any more; one that it holds stays where it is.
    pub(crate) fn leave_seam(&mut self, fx: &mut Effects) {
        if self.seam.hold.take().is_some() {
            fx.push(Effect::ReleasePointer);
        }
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
            now.saturating_sub(t) <= DOUBLE_CLICK_MS && (p.x - at.x).hypot(p.y - at.y) <= 4.0
        });
        if double {
            let events = self.wm.even_seams();
            self.handle_wm_events(eng, events, fx);
            self.take_press();
            self.hover_seam(eng, at, fx);
            return true;
        }
        if self.wm.hold_seams() {
            self.seam.clicked = Some((at, now));
            self.hold_seam(button, at, fx);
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
        if self.carry.is_some() || !self.wm.hold_seams_of(window, at) {
            return false;
        }
        self.seam.clicked = None;
        self.hold_seam(button, at, fx);
        true
    }

    fn hold_seam(&mut self, button: u32, at: Point, fx: &mut Effects) {
        self.seam.hold = Some((button, Some(at)));
        fx.push(Effect::CapturePointer);
        self.show_seam(fx);
    }

    /// The pointer went to `at`: the edge it holds comes along. Returns whether it holds one.
    pub(crate) fn carry_seam(&mut self, eng: &mut dyn Engine, at: Point, fx: &mut Effects) -> bool {
        let Some((button, from)) = self.seam.hold else {
            return false;
        };
        if from.is_some_and(|p| (p.x - at.x).hypot(p.y - at.y) < SLACK) {
            return true;
        }
        self.seam.hold = Some((button, None));
        self.seam.clicked = None;
        let events = self.wm.move_seams(at);
        self.handle_wm_events(eng, events, fx);
        fx.push(Effect::Redraw);
        true
    }

    /// The button came up: the edge stays.
    pub(crate) fn drop_seam(&mut self, eng: &mut dyn Engine, at: Point, fx: &mut Effects) {
        self.seam.hold = None;
        let events = self.wm.drop_seams();
        self.handle_wm_events(eng, events, fx);
        fx.push(Effect::ReleasePointer);
        self.hover_seam(eng, at, fx);
    }

    /// The edge goes back to where it was taken. Returns whether one was held.
    pub(crate) fn cancel_seam(&mut self, eng: &mut dyn Engine, fx: &mut Effects) -> bool {
        if self.seam.hold.take().is_none() {
            return false;
        }
        let events = self.wm.cancel_seams();
        self.handle_wm_events(eng, events, fx);
        fx.push(Effect::ReleasePointer);
        self.leave_seam(fx);
        true
    }

    /// Something changed under the pointer: an edge that is gone or out of sight is let go.
    pub(crate) fn check_seam(&mut self, fx: &mut Effects) {
        if self.wm.seam_axes().is_some()
            && (self.stage.overview().is_some() || !self.wm.has_seams())
        {
            self.leave_seam(fx);
        }
    }
}
