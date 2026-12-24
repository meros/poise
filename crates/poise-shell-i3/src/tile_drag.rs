//! A tile that `floating_modifier` and the button that moves windows pick up: it is carried
//! (`poise_wm::tiled_drag`) until the button comes up, and lands under the pointer. Escape gives
//! it back, and so does whatever takes the pointer or the screen from the drag.

use poise_math::Point;
use poise_shell::{Effect, Effects, Engine};
use poise_types::WindowId;
use poise_wm::WmCommand;

use crate::ShellI3;

/// How far the pointer goes with the button down before it picks the tile up: a hand is not quite
/// still when it clicks.
const PICK_UP: f32 = 4.0;

/// A tile that the pointer holds.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TileDrag {
    window: WindowId,
    button: u32,
    /// Where the press was. The tile is picked up there once the pointer is [`PICK_UP`] away.
    pressed_at: Point,
    carried: bool,
}

impl ShellI3 {
    /// The button that holds a tile, if one is held.
    pub(crate) fn tile_button(&self) -> Option<u32> {
        self.tile_drag.map(|drag| drag.button)
    }

    /// The pointer holds `window` when it is a tile, until the button comes up.
    pub(crate) fn begin_tile_drag(
        &mut self,
        eng: &dyn Engine,
        window: WindowId,
        button: u32,
        fx: &mut Effects,
    ) -> bool {
        if !self.wm.is_draggable_tile(window) {
            return false;
        }
        self.tile_drag = Some(TileDrag {
            window,
            button,
            pressed_at: eng.world().seat().pointer,
            carried: false,
        });
        fx.push(Effect::CapturePointer);
        fx.push(Effect::Redraw);
        true
    }

    /// The pointer went to `at`. Returns whether it holds a tile.
    pub(crate) fn carry_tile(&mut self, at: Point, fx: &mut Effects) -> bool {
        let Some(drag) = &mut self.tile_drag else {
            return false;
        };
        if !drag.carried {
            let (x, y) = (at.x - drag.pressed_at.x, at.y - drag.pressed_at.y);
            if x.hypot(y) < PICK_UP {
                return true;
            }
            drag.carried = true;
            // It may have changed since the press.
            if !self.wm.begin_tiled_drag(drag.window, drag.pressed_at) {
                self.cancel_tile_drag(fx);
                return true;
            }
        }
        self.wm.carry_tile(at);
        fx.push(Effect::Redraw);
        true
    }

    /// The button came up: the tile lands, and has the focus. One that stays where it was gets the
    /// focus too, as from any other click, when it is in sight. Returns whether one was held.
    pub(crate) fn drop_tile(&mut self, eng: &mut dyn Engine, fx: &mut Effects) -> bool {
        let Some(drag) = self.tile_drag.take() else {
            return false;
        };
        fx.push(Effect::ReleasePointer);
        fx.push(Effect::Redraw);
        let mut events = Vec::new();
        if drag.carried {
            events = self.wm.end_tiled_drag();
        }
        if self.wm.is_draggable_tile(drag.window) && self.wm.is_window_visible(drag.window) {
            events.extend(self.wm.apply(WmCommand::FocusWindow(drag.window)));
        }
        self.handle_wm_events(eng, events, fx);
        true
    }

    /// Give the held tile back: it is where it was. Returns whether one was held.
    pub(crate) fn cancel_tile_drag(&mut self, fx: &mut Effects) -> bool {
        if self.tile_drag.take().is_none() {
            return false;
        }
        self.wm.cancel_tiled_drag();
        fx.push(Effect::ReleasePointer);
        fx.push(Effect::Redraw);
        true
    }

    /// End the drag when what happened leaves nothing to carry: the window went, floats or is
    /// fullscreen now, or a mode such as the overview has the screen.
    pub(crate) fn check_tile_drag(&mut self, fx: &mut Effects) {
        let Some(drag) = self.tile_drag else {
            return;
        };
        let still = if drag.carried {
            self.wm.tiled_drag().is_some()
        } else {
            self.wm.is_draggable_tile(drag.window)
        };
        if !still || self.mode_stack.active_mode_name() != "normal" {
            self.cancel_tile_drag(fx);
        }
    }
}
