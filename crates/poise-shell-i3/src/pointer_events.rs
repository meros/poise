//! The pointer as contract 1 hands it to the i3 shell (step 8): motion, buttons and the wheel,
//! focus that follows the mouse, and the drags that move and resize floating windows, which
//! hold the pointer with `Effect::CapturePointer`.

use poise_config::{FocusFollowsMouse, InputAction};
use poise_math::{Point, Rect};
use poise_shell::{Axis, Effect, Effects, Engine, Handled, Modifiers};
use poise_types::{OutputId, WindowId};
use poise_wm::WmCommand;
use serde_json::json;

use crate::ShellI3;
use crate::mode::{InputEvent, ModeOutcome, PointerButton};
use crate::pointer::DragEdges;

/// A floating window that follows the pointer: moved, or resized by `edges`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Drag {
    pub window: WindowId,
    pub edges: Option<DragEdges>,
    pub start_pointer: Point,
    pub start_rect: Rect,
    /// Set by the first motion: how the pointer holds the corner that moves with it. A press
    /// without motion leaves the window as it is.
    pub grab: Option<poise_wm::Grab>,
}

impl Drag {
    /// The corner of `rect` that moves with the pointer; the opposite one stays.
    fn held_corner(&self, rect: Rect) -> Point {
        match self.edges {
            None => rect.origin(),
            Some(edges) => Point::new(
                if edges.right { rect.right() } else { rect.x },
                if edges.bottom { rect.bottom() } else { rect.y },
            ),
        }
    }
}

/// Where the pointer was last, for focus that follows it.
pub(crate) type PointerOver = (Option<WindowId>, Option<OutputId>);

impl ShellI3 {
    /// The window being resized by a drag, which clients are told (`WindowStates::resizing`).
    pub(crate) fn resizing_window(&self) -> Option<WindowId> {
        self.drag.filter(|d| d.edges.is_some()).map(|d| d.window)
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
        let Some(start_rect) = self.wm.begin_floating_drag(window) else {
            return false;
        };
        let start_pointer = eng.world().seat().pointer;
        let edges = edges(start_rect, start_pointer);
        if let Some(edges) = edges {
            self.wm.hold_edges(edges.into());
        }
        self.drag = Some(Drag {
            window,
            edges,
            start_pointer,
            start_rect,
            grab: None,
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

    fn drag_motion(&mut self, eng: &mut dyn Engine, at: Point, fx: &mut Effects) {
        let Some(mut drag) = self.drag else {
            return;
        };
        // Made at the first motion, from where the press was: a press without motion leaves a
        // window that still animates alone.
        let grab = match drag.grab {
            Some(grab) => grab,
            None => {
                // Grabbed where it is drawn, which is not its place yet while it still moves.
                let shift = self.drawn_shift(eng, drag.window, drag.start_pointer);
                drag.start_rect.x += shift.x;
                drag.start_rect.y += shift.y;
                let mut grab = self
                    .wm
                    .grab(drag.start_pointer, drag.held_corner(drag.start_rect));
                if shift != Point::ZERO {
                    // Between pixels while it moved, on whole ones from now on.
                    grab.scale = None;
                }
                drag.grab = Some(grab);
                self.drag = Some(drag);
                grab
            }
        };
        // From where the pointer is, not from how far it went: nothing adds up.
        let held = self.wm.held_at(at, grab);
        let start = drag.start_rect;
        let next = match drag.edges {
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
        let events = self.wm.update_floating_drag(drag.window, next);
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

    /// The drag ends: the pointer goes back to clients.
    pub(crate) fn end_drag(&mut self, eng: &mut dyn Engine, fx: &mut Effects) {
        let Some(drag) = self.drag.take() else {
            return;
        };
        // A drag that a part of the look started ends here too.
        self.release_capture();
        fx.push(Effect::ReleasePointer);
        fx.push(Effect::Redraw);
        let events = self.wm.end_floating_drag(drag.window);
        self.handle_wm_events(eng, events, fx);
    }

    /// Give up the drag of a floating window: it is where it was. Returns whether one was held.
    pub(crate) fn cancel_drag(&mut self, eng: &mut dyn Engine, fx: &mut Effects) -> bool {
        let Some(drag) = self.drag.take() else {
            return false;
        };
        self.release_capture();
        fx.push(Effect::ReleasePointer);
        fx.push(Effect::Redraw);
        let events = self.wm.cancel_floating_drag(drag.window);
        self.handle_wm_events(eng, events, fx);
        true
    }

    /// A window that goes away ends its drag.
    pub(crate) fn forget_drag_of(&mut self, window: WindowId, fx: &mut Effects) {
        if self.drag.is_some_and(|d| d.window == window) {
            self.drag = None;
            fx.push(Effect::ReleasePointer);
        }
    }

    pub(crate) fn pointer_motion_event(
        &mut self,
        eng: &mut dyn Engine,
        at: Point,
        fx: &mut Effects,
    ) -> Handled {
        self.ai.record_human_input(eng.now_ms());
        self.wm.pointer = Some(at);
        let quiet = std::mem::take(&mut self.pointer_quiet);
        if self.drag.is_some() {
            self.drag_motion(eng, at, fx);
            return Handled::Yes;
        }
        if self.carry_tile(at, fx) {
            return Handled::Yes;
        }
        let outcome = self.dispatch_routed(eng, InputEvent::PointerMotion { pos: at }, fx);
        if self.pointer_motion(eng.scene(), at) {
            fx.push(Effect::Redraw);
        }
        // The shell's menu takes the pointer from the window below it.
        if self.pointer_over_menu(eng.scene(), at) {
            return Handled::Yes;
        }
        let ModeOutcome::ForwardToClient { hit } = outcome else {
            return Handled::Yes;
        };
        // Focus follows the mouse for windows; an exclusive layer surface keeps the keyboard.
        if !quiet && self.config.focus_follows_mouse.is_enabled() && !eng.world().seat().layer_focus
        {
            self.focus_follows_pointer(eng, at, hit.and_then(|h| h.window_id), fx);
        }
        Handled::No
    }

    /// Focus what the pointer is over, honoring `focus_follows_mouse yes|always`.
    fn focus_follows_pointer(
        &mut self,
        eng: &mut dyn Engine,
        at: Point,
        window: Option<WindowId>,
        fx: &mut Effects,
    ) {
        let output = eng
            .world()
            .outputs()
            .find(|(_, o)| o.rect.contains(at))
            .map(|(id, _)| id);
        let under = (window, output);
        let always = self.config.focus_follows_mouse == FocusFollowsMouse::Always;
        if self.pointer_over == under {
            if always
                && let Some(win) = window
                && self.wm.focused_window() != Some(win)
            {
                let events = self.wm.apply(WmCommand::FocusWindow(win));
                self.handle_wm_events(eng, events, fx);
            }
            return;
        }
        let entered_window = window.filter(|w| always || self.pointer_over.0 != Some(*w));
        self.pointer_over = under;
        let command = match (entered_window, output) {
            (Some(win), _) => WmCommand::FocusWindow(win),
            (None, Some(output)) if self.wm.focused_output != Some(output) => {
                WmCommand::FocusOutput(output)
            }
            _ => return,
        };
        let events = self.wm.apply(command);
        self.handle_wm_events(eng, events, fx);
    }

    pub(crate) fn pointer_button_event(
        &mut self,
        eng: &mut dyn Engine,
        button: u32,
        pressed: bool,
        at: Point,
        modifiers: Modifiers,
        fx: &mut Effects,
    ) -> Handled {
        let now = eng.now_ms();
        self.ai.record_human_input(now);
        if !pressed && self.drag.is_some() {
            self.end_drag(eng, fx);
            return Handled::Yes;
        }
        if let Some(held) = self.tile_button() {
            // Another button changes nothing while the tile is held.
            if !pressed && held == button {
                self.drop_tile(eng, fx);
            }
            return Handled::Yes;
        }
        // Configured `floating_modifier` + Left/Right drag to move/resize floating windows, and
        // to move tiles.
        if pressed
            && let Some(is_resize) = self.floating_modifier_drag(button, modifiers)
            && let Some(win) = poise_input::hit_test(eng.scene(), at).and_then(|h| h.window_id)
        {
            let edges = |rect: Rect, pointer: Point| {
                is_resize.then(|| {
                    let center = rect.center();
                    let left = pointer.x < center.x;
                    let top = pointer.y < center.y;
                    DragEdges {
                        left,
                        right: !left,
                        top,
                        bottom: !top,
                    }
                })
            };
            if self.begin_drag(eng, win, edges, fx)
                || (!is_resize && self.begin_tile_drag(eng, win, button, fx))
            {
                return Handled::Yes;
            }
        }
        // A drag that holds no button (Move or Size from the system menu) ends with the next
        // click: the press is eaten here and its release ends the drag above.
        if pressed && self.drag.is_some() {
            return Handled::Yes;
        }
        // The parts the look drew (title bars, resize borders, slots, the system-menu box) and
        // the system menu.
        if let Some(actions) = self.pointer_button(eng.scene(), at, button, pressed, now) {
            self.run_actions(eng, actions, fx);
            return Handled::Yes;
        }
        if pressed {
            self.focus_on_press(eng, at, fx);
        }
        let button = match button {
            0x110 => PointerButton::Left,
            0x111 => PointerButton::Right,
            0x112 => PointerButton::Middle,
            other => PointerButton::Other(other),
        };
        let event = InputEvent::PointerButton {
            pos: at,
            button,
            pressed,
        };
        let outcome = self.dispatch_routed(eng, event, fx);
        let forward = matches!(
            outcome,
            ModeOutcome::ForwardToClient { .. }
                | ModeOutcome::Action(InputAction::Wm(WmCommand::FocusWindow(_)))
        );
        Handled::from_bool(!forward)
    }

    /// A click focuses the output it is on and brings a floating window to the front.
    fn focus_on_press(&mut self, eng: &mut dyn Engine, at: Point, fx: &mut Effects) {
        let window = poise_input::hit_test(eng.scene(), at).and_then(|hit| hit.window_id);
        let output = eng
            .world()
            .outputs()
            .find(|(_, o)| o.rect.contains(at))
            .map(|(id, _)| id);
        let events = match (window, output) {
            (Some(window), _) => self.wm.raise_window(window),
            (None, Some(output)) if self.wm.focused_output != Some(output) => {
                self.wm.apply(WmCommand::FocusOutput(output))
            }
            _ => return,
        };
        self.handle_wm_events(eng, events, fx);
    }

    pub(crate) fn pointer_axis_event(
        &mut self,
        eng: &mut dyn Engine,
        axis: Axis,
        at: Point,
        fx: &mut Effects,
    ) -> Handled {
        self.ai.record_human_input(eng.now_ms());
        // The wheel over a tab bar cycles its tabs without scrolling the client.
        if !self.takes_wheel() {
            return Handled::No;
        }
        self.settle_scene(eng, fx);
        match self.pointer_axis(eng.scene(), at, (axis.horizontal, axis.vertical)) {
            Some(actions) => {
                self.run_actions(eng, actions, fx);
                Handled::Yes
            }
            None => Handled::No,
        }
    }

    /// Let the engine settle and draw, so that what follows hits the scene as it is now.
    fn settle_scene(&mut self, eng: &mut dyn Engine, fx: &mut Effects) {
        fx.push(Effect::Redraw);
        eng.settle(self, fx);
    }

    /// An input event through the modes, as the engine ran it before step 8. A button settles
    /// the scene first; a motion hits the scene as last drawn (the engine settles it first
    /// while something moves).
    fn dispatch_routed(
        &mut self,
        eng: &mut dyn Engine,
        event: InputEvent,
        fx: &mut Effects,
    ) -> ModeOutcome {
        if !matches!(event, InputEvent::PointerMotion { .. }) {
            self.settle_scene(eng, fx);
        }
        let routed = self.route_input(&event, eng.scene());
        self.run_actions(eng, routed.actions, fx);
        let outcome = routed.outcome;
        match &outcome {
            ModeOutcome::Action(action) => self.execute_input_action(eng, action.clone(), fx),
            ModeOutcome::Consumed => {
                self.refresh_palette_preview();
                fx.push(Effect::Redraw);
            }
            ModeOutcome::ForwardToClient { .. }
            | ModeOutcome::Pop { .. }
            | ModeOutcome::PopAction(_)
            | ModeOutcome::PopTransaction { .. } => {}
        }
        if let Some(label) = routed.preview_closed {
            let action = if matches!(
                outcome,
                ModeOutcome::Action(
                    InputAction::CommitTransaction { .. }
                        | InputAction::RestoreTimelineKeyframe { .. }
                )
            ) {
                "commit_preview"
            } else {
                "cancel_preview"
            };
            let now = eng.now_ms();
            self.ai.push_event(
                now,
                crate::ai::EventTopic::Mode,
                "mode.changed",
                json!({
                    "action": action,
                    "composition_mode": self.mode_stack.active_mode_name(),
                    "preview_active": false,
                    "preview_label": label,
                }),
            );
        }
        outcome
    }
}
