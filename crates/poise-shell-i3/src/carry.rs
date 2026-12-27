//! What the pointer holds: a window that it moves or resizes, from the press until the button
//! comes up or the window is given back.
//!
//! There is one state for it, so it never holds two. A floating window really moves
//! (`poise_wm`'s floating drag), and follows from the first motion. A tile is picked up once the
//! pointer went [`PICK_UP`], as a small copy (`poise_wm::tiled_drag`), and lands under the
//! pointer. Escape gives either back, and so does whatever takes the pointer or the screen from a
//! tile.
//!
//! In the overview a press on a window is a click or the start of a drag. There a floating window
//! is carried as a tile is, and the pointer is over a point of the workspace in the picture
//! ([`OverviewMode::over`](crate::OverviewMode::over)).

use poise_math::{Point, Rect};
use poise_shell::{Effect, Effects, Engine};
use poise_types::WindowId;
use poise_wm::{Grab, WmCommand};

use crate::ShellI3;
use crate::pointer::DragEdges;

/// How far the pointer goes with the button down before it picks a tile up: a hand is not quite
/// still when it clicks.
const PICK_UP: f32 = 4.0;

/// A window that the pointer holds.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Carry {
    window: WindowId,
    /// Where the press was.
    pressed_at: Point,
    held: Held,
}

#[derive(Debug, Clone, Copy)]
enum Held {
    /// It moves, or `edges` of it do. Any button that comes up lets it go.
    Floating {
        edges: Option<DragEdges>,
        start: Rect,
        /// Set by the first motion: how the pointer holds the corner that moves with it. A press
        /// without motion leaves the window as it is.
        grab: Option<Grab>,
    },
    /// Only `button` lets it go. It is picked up at the press once it is `carried`. In a
    /// `picture` of the overview a floating window is held so too.
    Tile {
        button: u32,
        carried: bool,
        picture: bool,
    },
}

/// The corner of `rect` that moves with the pointer; the opposite one stays.
fn held_corner(edges: Option<DragEdges>, rect: Rect) -> Point {
    match edges {
        None => rect.origin(),
        Some(edges) => Point::new(
            if edges.right { rect.right() } else { rect.x },
            if edges.bottom { rect.bottom() } else { rect.y },
        ),
    }
}

impl ShellI3 {
    /// The window being resized by a drag, which clients are told (`WindowStates::resizing`).
    pub(crate) fn resizing_window(&self) -> Option<WindowId> {
        let carry = self.carry?;
        matches!(carry.held, Held::Floating { edges: Some(_), .. }).then_some(carry.window)
    }

    /// Whether the pointer holds a floating window.
    pub(crate) fn holds_floating(&self) -> bool {
        self.carry
            .is_some_and(|c| matches!(c.held, Held::Floating { .. }))
    }

    /// The button that holds a tile, if one is held.
    pub(crate) fn tile_button(&self) -> Option<u32> {
        match self.carry?.held {
            Held::Tile { button, .. } => Some(button),
            Held::Floating { .. } => None,
        }
    }

    /// Start dragging `window` when it floats: it follows the pointer until the button comes
    /// up (or, for a drag without a button, the next click).
    pub(crate) fn begin_drag(
        &mut self,
        eng: &dyn Engine,
        window: WindowId,
        edges: impl FnOnce(Rect, Point) -> Option<DragEdges>,
        fx: &mut Effects,
    ) -> bool {
        let Some(start) = self.wm.begin_floating_drag(window) else {
            return false;
        };
        self.cancel_tile_drag(fx);
        let pressed_at = eng.world().seat().pointer;
        let edges = edges(start, pressed_at);
        if let Some(edges) = edges {
            self.wm.hold_edges(edges.into());
        }
        self.carry = Some(Carry {
            window,
            pressed_at,
            held: Held::Floating {
                edges,
                start,
                grab: None,
            },
        });
        fx.push(Effect::CapturePointer);
        fx.push(Effect::Redraw);
        true
    }

    /// Focus `window`, and drag it when it floats.
    pub(crate) fn focus_and_drag(
        &mut self,
        eng: &mut dyn Engine,
        window: WindowId,
        edges: Option<DragEdges>,
        fx: &mut Effects,
    ) {
        let events = self.wm.apply(WmCommand::FocusWindow(window));
        self.handle_wm_events(eng, events, fx);
        self.begin_drag(eng, window, |_, _| edges, fx);
    }

    /// The pointer holds the window under it in the overview, until the button comes up: then it
    /// is dropped, or without a drag it was clicked. `false` when no window there can be dragged.
    pub(crate) fn begin_picture_drag(
        &mut self,
        eng: &dyn Engine,
        at: Point,
        button: u32,
        fx: &mut Effects,
    ) -> bool {
        let window = (self.stage.overview())
            .filter(|o| o.is_open() && !crate::overview::on_panel(eng.scene(), at))
            .and_then(|o| o.at(eng.scene(), at))
            .and_then(crate::overview::Target::window)
            .filter(|w| self.wm.is_carriable(*w));
        let Some(window) = window.filter(|_| self.carry.is_none()) else {
            return false;
        };
        self.carry = Some(Carry {
            window,
            pressed_at: at,
            held: Held::Tile {
                button,
                carried: false,
                picture: true,
            },
        });
        fx.push(Effect::CapturePointer);
        fx.push(Effect::Redraw);
        true
    }

    /// The pointer holds `window` when it is a tile, until the button comes up.
    pub(crate) fn begin_tile_drag(
        &mut self,
        eng: &dyn Engine,
        window: WindowId,
        button: u32,
        fx: &mut Effects,
    ) -> bool {
        if self.carry.is_some() || !self.wm.is_draggable_tile(window) {
            return false;
        }
        self.carry = Some(Carry {
            window,
            pressed_at: eng.world().seat().pointer,
            held: Held::Tile {
                button,
                carried: false,
                picture: false,
            },
        });
        fx.push(Effect::CapturePointer);
        fx.push(Effect::Redraw);
        true
    }

    /// The pointer went to `at`: what it holds comes along. Returns whether it holds anything.
    pub(crate) fn carry_to(&mut self, eng: &mut dyn Engine, at: Point, fx: &mut Effects) -> bool {
        let Some(carry) = self.carry else {
            return false;
        };
        match carry.held {
            Held::Floating { edges, start, grab } => {
                self.carry_floating(eng, carry, (edges, start, grab), at, fx);
            }
            Held::Tile {
                button,
                carried,
                picture,
            } => {
                let gone = (at.x - carry.pressed_at.x).hypot(at.y - carry.pressed_at.y);
                if !carried && gone < PICK_UP {
                    return true;
                }
                let over = |p| self.stage.overview().map(|o| o.over(p, &self.wm));
                let (from, over) = (over(carry.pressed_at), over(at));
                if over.is_some() != picture {
                    self.cancel_tile_drag(fx);
                    return true;
                }
                if !carried {
                    // It may have changed since the press.
                    let held = match from {
                        Some(from) => {
                            (self.wm).begin_picture_drag(carry.window, carry.pressed_at, from)
                        }
                        None => self.wm.begin_tiled_drag(carry.window, carry.pressed_at),
                    };
                    if !held {
                        self.cancel_tile_drag(fx);
                        return true;
                    }
                    self.carry = Some(Carry {
                        held: Held::Tile {
                            button,
                            carried: true,
                            picture,
                        },
                        ..carry
                    });
                }
                match over {
                    Some(over) => self.wm.carry_picture(at, over),
                    None => self.wm.carry_tile(at),
                }
                fx.push(Effect::Redraw);
            }
        }
        true
    }

    fn carry_floating(
        &mut self,
        eng: &mut dyn Engine,
        carry: Carry,
        (edges, mut start, grab): (Option<DragEdges>, Rect, Option<Grab>),
        at: Point,
        fx: &mut Effects,
    ) {
        // A hand is not quite still when it clicks, and here that would undo the maximising.
        let far = at.distance_to(carry.pressed_at) >= PICK_UP;
        if !far && grab.is_none() && self.wm.is_filling(carry.window) {
            return;
        }
        // Made at the first motion, from where the press was: a press without motion leaves a
        // window that still animates alone.
        let grab = match grab {
            Some(grab) => grab,
            None => {
                // Grabbed where it is drawn, which is not its place yet while it still moves.
                let shift = self.drawn_shift(eng, carry.window, carry.pressed_at);
                start.x += shift.x;
                start.y += shift.y;
                let mut grab = self.wm.grab(carry.pressed_at, held_corner(edges, start));
                if shift != Point::ZERO {
                    // Between pixels while it moved, on whole ones from now on.
                    grab.scale = None;
                }
                self.carry = Some(Carry {
                    held: Held::Floating {
                        edges,
                        start,
                        grab: Some(grab),
                    },
                    ..carry
                });
                grab
            }
        };
        // From where the pointer is, not from how far it went: nothing adds up.
        let held = self.wm.held_at(at, grab);
        let next = match edges {
            None => Rect::new(held.x, held.y, start.w, start.h),
            Some(edges) => {
                let ((min_w, min_h), (max_w, max_h)) = self.wm.floating_limits();
                let (mut x, mut y, mut w, mut h) = (start.x, start.y, start.w, start.h);
                if edges.right {
                    w = (held.x - start.x).clamp(min_w, max_w);
                } else if edges.left {
                    w = (start.right() - held.x).clamp(min_w, max_w);
                    x = start.right() - w;
                }
                if edges.bottom {
                    h = (held.y - start.y).clamp(min_h, max_h);
                } else if edges.top {
                    h = (start.bottom() - held.y).clamp(min_h, max_h);
                    y = start.bottom() - h;
                }
                Rect::new(x, y, w, h)
            }
        };
        let events = self.wm.update_floating_drag(carry.window, next);
        self.handle_wm_events(eng, events, fx);
        // A step that only moves the window has no WM event: the engine still draws it and
        // takes the new frame into its plan.
        fx.push(Effect::Redraw);
    }

    /// How far from its place `window` is drawn at the point `at` of the screen: zero, unless it
    /// still moves there.
    fn drawn_shift(&mut self, eng: &dyn Engine, window: WindowId, at: Point) -> Point {
        let node = self.look.anchor_node(window);
        let Some(drawn) = node.and_then(|n| eng.scene().get(n)).map(|n| n.local_rect) else {
            return Point::ZERO;
        };
        let Some(place) = self
            .current_desktop(eng.world())
            .placement(window)
            .map(|p| p.content)
        else {
            return Point::ZERO;
        };
        if drawn.is_empty() || drawn.approx_eq(place, 0.01) {
            return Point::ZERO;
        }
        // The same part of the window stays under the pointer, also while its size changes.
        let along = |at: f32, from: f32, len: f32, to: f32, to_len: f32| {
            at - (to + (at - from) / len * to_len)
        };
        Point::new(
            along(at.x, drawn.x, drawn.w, place.x, place.w),
            along(at.y, drawn.y, drawn.h, place.y, place.h),
        )
    }

    /// The button came up with a floating window: the pointer goes back to clients.
    pub(crate) fn end_drag(&mut self, eng: &mut dyn Engine, fx: &mut Effects) {
        let Some(window) = self.let_go_of_floating(fx) else {
            return;
        };
        let events = self.wm.end_floating_drag(window);
        self.handle_wm_events(eng, events, fx);
    }

    /// The button came up with a tile: it lands, and has the focus. One that stays where it was
    /// gets the focus too, as from any other click, when it is in sight.
    pub(crate) fn drop_tile(&mut self, eng: &mut dyn Engine, fx: &mut Effects) {
        let Some((window, carried, picture)) = self.let_go_of_tile(fx) else {
            return;
        };
        if picture {
            if carried {
                let events = self.wm.end_tiled_drag();
                self.handle_wm_events(eng, events, fx);
                if let Some(overview) = self.stage.overview_mut() {
                    overview.mark_dropped(window, &self.wm);
                }
            } else {
                let actions = self.overview_pick(Some(crate::overview::Target::Window(window)));
                self.run_actions(eng, actions, fx);
            }
            return;
        }
        let mut events = Vec::new();
        if carried {
            events = self.wm.end_tiled_drag();
        }
        if self.wm.is_draggable_tile(window) && self.wm.is_window_visible(window) {
            events.extend(self.wm.apply(WmCommand::FocusWindow(window)));
        }
        self.handle_wm_events(eng, events, fx);
    }

    /// Give up the drag of a floating window: it is where it was. Returns whether one was held.
    pub(crate) fn cancel_drag(&mut self, eng: &mut dyn Engine, fx: &mut Effects) -> bool {
        let Some(window) = self.let_go_of_floating(fx) else {
            return false;
        };
        let events = self.wm.cancel_floating_drag(window);
        self.handle_wm_events(eng, events, fx);
        true
    }

    /// Give the held tile back: it is where it was. Returns whether one was held.
    pub(crate) fn cancel_tile_drag(&mut self, fx: &mut Effects) -> bool {
        if self.let_go_of_tile(fx).is_none() {
            return false;
        }
        self.wm.cancel_tiled_drag();
        true
    }

    fn let_go_of_floating(&mut self, fx: &mut Effects) -> Option<WindowId> {
        let carry = self
            .carry
            .take_if(|c| matches!(c.held, Held::Floating { .. }))?;
        // A drag that a part of the look started ends here too.
        self.release_capture();
        fx.push(Effect::ReleasePointer);
        fx.push(Effect::Redraw);
        Some(carry.window)
    }

    /// The tile that was held, whether it was picked up, and whether that was in the overview.
    fn let_go_of_tile(&mut self, fx: &mut Effects) -> Option<(WindowId, bool, bool)> {
        let Carry { window, held, .. } = self.carry?;
        let Held::Tile {
            carried, picture, ..
        } = held
        else {
            return None;
        };
        self.carry = None;
        fx.push(Effect::ReleasePointer);
        fx.push(Effect::Redraw);
        Some((window, carried, picture))
    }

    /// A floating window that goes away ends its drag.
    pub(crate) fn forget_drag_of(&mut self, window: WindowId, fx: &mut Effects) {
        if self.holds_floating() && self.carry.is_some_and(|c| c.window == window) {
            self.carry = None;
            fx.push(Effect::ReleasePointer);
        }
    }

    /// End the drag of a tile when what happened leaves nothing to carry: the window went, floats
    /// or is fullscreen now, or the overview opened or closed.
    pub(crate) fn check_tile_drag(&mut self, fx: &mut Effects) {
        let Some(Carry {
            window,
            held: Held::Tile {
                carried, picture, ..
            },
            ..
        }) = self.carry
        else {
            return;
        };
        let still = if carried {
            self.wm.tiled_drag().is_some()
        } else if picture {
            self.wm.is_carriable(window)
        } else {
            self.wm.is_draggable_tile(window)
        };
        if !still || self.stage.overview().is_some() != picture {
            self.cancel_tile_drag(fx);
        }
    }
}
