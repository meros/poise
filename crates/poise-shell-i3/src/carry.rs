//! How the pointer carries a window: it moves it, resizes it, or takes it somewhere else.
//!
//! On the desktop a floating window really moves (`poise_wm`'s floating drag), and follows from the
//! first motion. A tile is carried as a small copy (`poise_wm::tiled_drag`), and lands under the
//! pointer. Where the workspaces are shown in other places than the WM's, a floating window is
//! carried as a copy too, and the pointer is over a point of a workspace there
//! ([`Stage::over`](crate::stage::Stage::over)). It goes from one form to the other as the
//! workspaces do, so what is in the hand stays there.
//!
//! A drag of an app can carry a window too, a tab that is dragged out ([`ShellI3::app_carries`]).
//! It is carried just so; only the pointer stays the app's, and the engine says when that ends.
//!
//! When it begins and ends is in [`crate::hold`].

use poise_desktop::View;
use poise_math::{Point, Rect};
use poise_shell::{Effect, Effects, Engine};
use poise_types::WindowId;
use poise_wm::{Grab, Over, TiledDrag, WmCommand, WmEvent};

use crate::ShellI3;
use crate::hold::{Owner, PICK_UP, Why};
use crate::pointer::DragEdges;

/// A window that the pointer carries.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Carry {
    pub window: WindowId,
    /// What lets it go. `None`: any button.
    pub button: Option<u32>,
    /// A drag of its app carries it: the pointer is the app's, and the drag's end lets it go
    /// ([`poise_shell::Request::CarryEnd`]).
    pub by_app: bool,
    pub how: How,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum How {
    /// It moves, or `edges` of it do.
    Floating {
        edges: Option<DragEdges>,
        start: Rect,
        hand: Hand,
    },
    /// As a small copy, which the WM has.
    Copy,
}

/// How the pointer has the corner that moves with it.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Hand {
    /// It went down here and did not move yet: the window stays as it is.
    At(Point),
    Holds(Grab),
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
        match self.owner {
            Owner::Carry(Carry {
                window,
                how: How::Floating { edges: Some(_), .. },
                ..
            }) => Some(window),
            _ => None,
        }
    }

    /// Start dragging `window` when it floats: it follows the pointer until the button that is
    /// down comes up (or, for a drag without a button, the next click). One without a button makes
    /// way for the next.
    pub(crate) fn begin_drag(
        &mut self,
        eng: &mut dyn Engine,
        window: WindowId,
        edges: impl FnOnce(Rect, Point) -> Option<DragEdges>,
        fx: &mut Effects,
    ) -> bool {
        let no_button = |c: Carry| c.button.is_none() && !c.by_app;
        if matches!(self.owner, Owner::Carry(c) if no_button(c)) {
            self.end_hold(eng, Why::Up, fx);
        }
        if !self.owner.is_free() {
            return false;
        }
        let Some(start) = self.wm.begin_floating_drag(window) else {
            return false;
        };
        let pressed_at = eng.world().seat().pointer;
        let edges = edges(start, pressed_at);
        if let Some(edges) = edges {
            self.wm.hold_edges(edges.into());
        }
        let carry = Carry {
            window,
            button: self.pressed_button(),
            by_app: false,
            how: How::Floating {
                edges,
                start,
                hand: Hand::At(pressed_at),
            },
        };
        self.hold(Owner::Carry(carry), fx);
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

    /// A drag of its app carries `window`, by the point `held` of its content.
    pub(crate) fn app_carries(
        &mut self,
        eng: &mut dyn Engine,
        window: WindowId,
        held: Point,
        fx: &mut Effects,
    ) {
        let at = eng.world().seat().pointer;
        let over = self.stage.over(at, &self.wm);
        let how = if !self.owner.is_free() {
            None
        } else if self.wm.floats_for_itself(window) {
            let moved = self.wm.begin_app_move(window, held, at);
            moved.map(|(start, grab)| How::Floating {
                edges: None,
                start,
                hand: Hand::Holds(grab),
            })
        } else {
            let picked = self.wm.begin_app_drag(window, held, at, over);
            picked.then_some(How::Copy)
        };
        let Some(how) = how else {
            // It opened in the hand, and there is none.
            if (self.wm.tiled_drag()).is_some_and(|drag| drag.window() == window) {
                let events = self.wm.cancel_tiled_drag();
                self.handle_wm_events(eng, events, fx);
            }
            return;
        };
        let carry = Carry {
            window,
            button: None,
            by_app: true,
            how,
        };
        self.hold(Owner::Carry(carry), fx);
        self.carry_to(eng, carry, at, fx);
    }

    /// The drag of its app that carried `window` is over.
    pub(crate) fn app_lets_go(
        &mut self,
        eng: &mut dyn Engine,
        window: WindowId,
        dropped: bool,
        fx: &mut Effects,
    ) {
        if matches!(self.owner, Owner::Carry(c) if c.by_app && c.window == window) {
            if dropped {
                self.drop_carried(eng, fx);
            } else {
                self.end_hold(eng, Why::Gone, fx);
            }
        }
    }

    /// The pointer went to `at` from `from`, where `button` went down on `window`: it takes that
    /// along. A window that can't be carried stays pressed.
    pub(crate) fn pick_up(
        &mut self,
        eng: &mut dyn Engine,
        window: WindowId,
        (button, from): (u32, Point),
        at: Point,
        fx: &mut Effects,
    ) {
        let picked = match self.stage.over(from, &self.wm) {
            Some(Over::PutAway) => (self.stage.grip_of_put_away(window, from))
                .is_some_and(|grip| self.wm.begin_put_away_drag(window, grip, from)),
            Some(over) => self.wm.begin_picture_drag(window, from, over),
            None => self.wm.begin_tiled_drag(window, from),
        };
        if picked {
            let carry = Carry {
                window,
                button: Some(button),
                by_app: false,
                how: How::Copy,
            };
            self.hold(Owner::Carry(carry), fx);
            self.carry_to(eng, carry, at, fx);
        }
    }

    /// Whether `carry` can go on when the workspaces are shown in other places.
    pub(crate) fn goes_along(&self, carry: Carry) -> bool {
        match carry.how {
            How::Floating { edges, .. } => edges.is_none() && self.wm.is_carriable(carry.window),
            How::Copy => true,
        }
    }

    /// The pointer is at `at` with what it carries.
    pub(crate) fn carry_to(
        &mut self,
        eng: &mut dyn Engine,
        carry: Carry,
        at: Point,
        fx: &mut Effects,
    ) {
        let copy_floats = || self.wm.floats_for_itself(carry.window);
        match (carry.how, self.stage.over(at, &self.wm)) {
            (How::Floating { edges, start, hand }, None) => {
                self.carry_floating(eng, carry, (edges, start, hand), at, fx);
            }
            (How::Floating { .. }, Some(_)) if !self.goes_along(carry) => {
                self.end_hold(eng, Why::Swipe, fx);
            }
            (How::Floating { .. }, Some(over)) => {
                let events = self.wm.floating_drag_to_copy(carry.window, at, over);
                self.owner = Owner::Carry(Carry {
                    how: How::Copy,
                    ..carry
                });
                self.handle_wm_events(eng, events, fx);
            }
            (How::Copy, Some(over)) => self.wm.carry_picture(at, over),
            (How::Copy, None) if copy_floats() => {
                if let Some((start, grab)) = self.wm.copy_to_floating_drag() {
                    let hand = Hand::Holds(grab);
                    self.carry_floating(eng, carry, (None, start, hand), at, fx);
                }
            }
            (How::Copy, None) => self.wm.carry_tile(at),
        }
        fx.push(Effect::Redraw);
    }

    fn carry_floating(
        &mut self,
        eng: &mut dyn Engine,
        carry: Carry,
        (edges, mut start, hand): (Option<DragEdges>, Rect, Hand),
        at: Point,
        fx: &mut Effects,
    ) {
        // A hand is not quite still when it clicks, and here that would undo the maximising.
        if let Hand::At(from) = hand
            && at.distance_to(from) < PICK_UP
            && self.wm.is_filling(carry.window)
        {
            return;
        }
        // Made at the first motion, from where the press was: a press without motion leaves a
        // window that still animates alone.
        let grab = match hand {
            Hand::Holds(grab) => grab,
            Hand::At(pressed_at) => {
                // Grabbed where it is drawn, which is not its place yet while it still moves.
                let shift = self.drawn_shift(eng, carry.window, pressed_at);
                start.x += shift.x;
                start.y += shift.y;
                let mut grab = self.wm.grab(pressed_at, held_corner(edges, start));
                if shift != Point::ZERO {
                    // Between pixels while it moved, on whole ones from now on.
                    grab.scale = None;
                }
                grab
            }
        };
        self.owner = Owner::Carry(Carry {
            how: How::Floating {
                edges,
                start,
                hand: Hand::Holds(grab),
            },
            ..carry
        });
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
        let scene = eng.scene();
        let node = self.look.anchor_node(window).and_then(|n| scene.get(n));
        let Some(node) = node else {
            return Point::ZERO;
        };
        // The frame around it is what gets a zoom.
        let frame = node.parent.and_then(|f| scene.get(f));
        let drawn = frame.map_or(node.local_rect, |f| {
            f.transform.transform_rect_aabb(node.local_rect)
        });
        let Some(place) = self
            .current_desktop(eng.world())
            .placement(window)
            .map(|p| {
                let view = p.view.unwrap_or(View::REST);
                view.camera(p.outer.center()).rect_to_screen(p.content)
            })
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

    /// The pointer lets go: what it carried is where it is, and a tile that lands has the focus.
    /// One that stays where it was gets the focus too, as from any other click, when it is in
    /// sight.
    pub(crate) fn land(&mut self, eng: &mut dyn Engine, carry: Carry, fx: &mut Effects) {
        let window = carry.window;
        let events = match carry.how {
            How::Floating { .. } => {
                let mut events = self.wm.end_floating_drag(window);
                if carry.by_app {
                    // No press on it gave it the focus.
                    events.extend(self.wm.apply(WmCommand::FocusWindow(window)));
                }
                events
            }
            How::Copy => {
                if let Some(Over::Workspace(ws, _)) = self.wm.tiled_drag().and_then(TiledDrag::over)
                    && let Some(name) = self.stage.land(ws)
                {
                    let mut events = self.wm.apply(WmCommand::FocusWorkspace(name));
                    // The pointer brought it there.
                    events.retain(|e| !matches!(e, WmEvent::PointerFollowsFocus { .. }));
                    self.handle_wm_events(eng, events, fx);
                }
                let mut events = self.wm.end_tiled_drag();
                if self.stage.on_desktop() {
                    events.extend(self.focus_tile(window));
                }
                events
            }
        };
        self.handle_wm_events(eng, events, fx);
        self.stage.dropped(window, &self.wm);
    }

    /// What the pointer carried is where it was.
    pub(crate) fn give_back(&mut self, eng: &mut dyn Engine, carry: Carry, fx: &mut Effects) {
        match carry.how {
            How::Floating { .. } => {
                let events = self.wm.cancel_floating_drag(carry.window);
                self.handle_wm_events(eng, events, fx);
            }
            How::Copy => {
                let events = self.wm.cancel_tiled_drag();
                self.handle_wm_events(eng, events, fx);
            }
        }
    }

    /// A tile that was clicked gets the focus, when it is in sight.
    pub(crate) fn focus_tile(&mut self, window: WindowId) -> Vec<WmEvent> {
        if self.wm.is_draggable_tile(window) && self.wm.is_window_visible(window) {
            self.wm.apply(WmCommand::FocusWindow(window))
        } else {
            Vec::new()
        }
    }
}
