//! The pointer as contract 1 hands it to the i3 shell: motion, buttons and the wheel,
//! and focus that follows the mouse. What the pointer holds is in [`crate::carry`].

use poise_config::{FocusFollowsMouse, InputAction};
use poise_math::{Point, Rect};
use poise_shell::{Axis, Effect, Effects, Engine, Handled, Modifiers};
use poise_types::{OutputId, WindowId};
use poise_wm::WmCommand;

use crate::ShellI3;
use crate::mode::{InputEvent, ModeOutcome, PointerButton};
use crate::pointer::{DragEdges, window_at};

/// Where the pointer was last, for focus that follows it.
pub(crate) type PointerOver = (Option<WindowId>, Option<OutputId>);

impl ShellI3 {
    pub(crate) fn pointer_motion_event(
        &mut self,
        eng: &mut dyn Engine,
        at: Point,
        fx: &mut Effects,
    ) -> Handled {
        self.ai.record_human_input(eng.now_ms());
        self.wm.pointer = Some(at);
        let quiet = std::mem::take(&mut self.pointer_quiet);
        if self.carry_to(eng, at, fx) || self.carry_seam(eng, at, fx) {
            return Handled::Yes;
        }
        let outcome = self.dispatch_routed(eng, InputEvent::PointerMotion { pos: at }, fx);
        if self.pointer_motion(eng.scene(), at) {
            fx.push(Effect::Redraw);
        }
        // The shell's menu and its notice take the pointer from the window below them.
        if self.pointer_over_menu(eng.scene(), at) || self.on_config_notice(at) {
            self.leave_seam(fx);
            self.point_at_edge(eng, None, fx);
            return Handled::Yes;
        }
        let ModeOutcome::ForwardToClient { .. } = outcome else {
            self.leave_seam(fx);
            self.point_at_edge(eng, None, fx);
            return Handled::Yes;
        };
        if self.hover_seam(eng, at, fx) {
            self.edge_cursor_at(eng.scene(), None);
            return Handled::Yes;
        }
        self.point_at_edge(eng, Some(at), fx);
        // Focus follows the mouse for windows; an exclusive layer surface keeps the keyboard.
        if !quiet && self.config.focus_follows_mouse.is_enabled() && !eng.world().seat().layer_focus
        {
            let window = window_at(eng.scene(), at);
            self.focus_follows_pointer(eng, at, window, fx);
        }
        Handled::No
    }

    /// The cursor says which edge of a floating window is at `at`.
    fn point_at_edge(&mut self, eng: &dyn Engine, at: Option<Point>, fx: &mut Effects) {
        if let Some(shape) = self.edge_cursor_at(eng.scene(), at) {
            fx.push(Effect::CursorShape(shape));
        }
    }

    /// Focus what the pointer is over, honoring `focus_follows_mouse yes|always`.
    fn focus_follows_pointer(
        &mut self,
        eng: &mut dyn Engine,
        at: Point,
        window: Option<WindowId>,
        fx: &mut Effects,
    ) {
        let output_at = |at| {
            let mut outputs = eng.world().outputs();
            outputs.find(|(_, o)| o.rect.contains(at)).map(|(id, _)| id)
        };
        let output = output_at(at);
        let under = (window, output);
        let was_at = self.pointer_over_at.replace(at);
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
        // The windows moved and not the pointer: what is under it now is also where it was. It
        // entered nothing, as in sway, so the focus stays, for example with a workspace that
        // went to another output.
        let came_to_pointer = was_at.is_some_and(|was| {
            let window = window_at(eng.scene(), was);
            (window, output_at(was)) == under
        });
        if came_to_pointer && !always {
            self.pointer_over = under;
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
        self.no_tap();
        if !pressed && self.holds_floating() {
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
        if let Some(held) = self.seam_button() {
            if !pressed && held == button {
                self.drop_seam(eng, at, fx);
            }
            return Handled::Yes;
        }
        if self.config_notice_button(button, pressed, at) {
            fx.push(Effect::Redraw);
            return Handled::Yes;
        }
        // Configured `floating_modifier` + Left/Right drag to move/resize floating windows, and
        // tiles.
        if pressed
            && self.stage.overview().is_none()
            && let Some(is_resize) = self.floating_modifier_drag(button, modifiers)
            && let Some(win) = window_at(eng.scene(), at)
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
                || (is_resize && self.hold_tile_edges(eng, win, button, fx))
                || (!is_resize && self.begin_tile_drag(eng, win, button, fx))
            {
                return Handled::Yes;
            }
        }
        // In the overview a window goes where the pointer takes it, or is clicked.
        if pressed && button == 0x110 && self.begin_picture_drag(eng, at, button, fx) {
            return Handled::Yes;
        }
        // A drag that holds no button (Move or Size from the system menu) ends with the next
        // click: the press is eaten here and its release ends the drag above.
        if pressed && self.holds_floating() {
            return Handled::Yes;
        }
        if pressed && self.press_seam(eng, button, at, fx) {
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
        let window = window_at(eng.scene(), at);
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
        self.no_tap();
        if self.on_config_notice(at) {
            return Handled::Yes;
        }
        // In the overview only a panel scrolls.
        if self.stage.overview().is_some() {
            return Handled::from_bool(!crate::overview::on_panel(eng.scene(), at));
        }
        // The wheel over a tab bar cycles its tabs without scrolling the client.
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
            ModeOutcome::Consumed => fx.push(Effect::Redraw),
            ModeOutcome::ForwardToClient { .. } | ModeOutcome::Pop { .. } => {}
        }
        outcome
    }
}
