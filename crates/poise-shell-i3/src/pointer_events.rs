//! The pointer as contract 1 hands it to the i3 shell: motion, buttons and the wheel,
//! and focus that follows the mouse. What the pointer holds is in [`crate::hold`].

use poise_config::{FocusFollowsMouse, InputAction, MouseWarping};
use poise_math::{Point, Rect};
use poise_scene::SceneGraph;
use poise_shell::{Axis, Effect, Effects, Engine, Handled, Modifiers, PointerWarp};
use poise_types::{OutputId, WindowId};
use poise_wm::{Adjust, WindowCriteria, WmCommand, WmEvent};

use crate::ShellI3;
use crate::hold::{On, Owner};
use crate::mode::{InputEvent, ModeOutcome, PointerButton, on_panel};
use crate::pointer::{BTN_MIDDLE, DragEdges};
use crate::stage::Pressed;

/// How far a click of the wheel scrolls, for a device that only tells how far.
pub(crate) const WHEEL_CLICK: f64 = 15.0;

/// Where the pointer was last, for focus that follows it.
pub(crate) type PointerOver = (Option<WindowId>, Option<OutputId>);

fn output_at(eng: &dyn Engine, at: Point) -> Option<OutputId> {
    let mut outputs = eng.world().outputs();
    outputs.find(|(_, o)| o.rect.contains(at)).map(|(id, _)| id)
}

impl ShellI3 {
    /// Whether `at` is on what is drawn above all else and is not in the scene. From the top: an
    /// agent's request, an app's question, the notice about the config. A press asks them in this
    /// order too.
    pub(crate) fn on_card(&self, at: Point) -> bool {
        self.on_approval_prompt(at) || self.on_shortcut_question(at) || self.on_config_notice(at)
    }

    pub(crate) fn pointer_motion_event(
        &mut self,
        eng: &mut dyn Engine,
        at: Point,
        to_focus: bool,
        fx: &mut Effects,
    ) -> Handled {
        self.wm.pointer = Some(at);
        let mut quiet = std::mem::take(&mut self.pointer_quiet);
        // While the user goes to a window by keys, the mouse moves the focus nowhere else.
        if to_focus || self.stage.window_switcher().is_some() {
            // What is under it now is nothing that the next motion of the mouse enters.
            let output = output_at(eng, at);
            self.pointer_over = (self.in_sight_at(eng.scene(), at), output);
            self.pointer_over_at = Some(at);
            quiet = true;
        }
        if !to_focus {
            self.ai.record_human_input(eng.now_ms());
        }
        if self.hold_moves(eng, at, fx) {
            return Handled::Yes;
        }
        // It hits the scene as last drawn: the engine settles it first while something moves.
        // What an app drags, a selection for example, goes on below a card.
        let on_card = !matches!(self.owner, Owner::ClientGrab) && self.on_card(at);
        let for_client = if on_card {
            if self.stage.pointer_left() {
                fx.push(Effect::Redraw);
            }
            false
        } else {
            let motion = InputEvent::PointerMotion { pos: at };
            let outcome = self.route_input(&motion, eng.scene()).outcome;
            if outcome == ModeOutcome::Consumed {
                fx.push(Effect::Redraw);
            }
            matches!(outcome, ModeOutcome::ForwardToClient { .. })
        };
        if self.pointer_motion(eng.scene(), at) {
            fx.push(Effect::Redraw);
        }
        // The shell's menu takes the pointer from the window below it. Also a pin, and it is left
        // before what is below says how the cursor looks.
        let on_menu = self.pointer_over_menu(eng.scene(), at);
        if self.hover_pin(eng.scene(), at, fx) || on_menu || !for_client {
            self.leave_seam(fx);
            self.point_at_edge(eng, None, fx);
            return Handled::Yes;
        }
        if self.hover_seam(eng, at, fx) {
            self.edge_cursor_at(eng.scene(), None);
            return Handled::Yes;
        }
        self.point_at_edge(eng, Some(at), fx);
        // Focus follows the mouse for windows; an exclusive layer surface keeps the keyboard.
        if !quiet && self.config.focus_follows_mouse.is_enabled() && !eng.world().seat().layer_focus
        {
            let window = self.in_sight_at(eng.scene(), at);
            self.focus_follows_pointer(eng, at, window, fx);
        }
        Handled::No
    }

    /// Where `mouse_warping` moves the pointer now that the focus moved, as sway's
    /// `seat_consider_warp_to_focus`: to the middle of what has the focus. With `output` not when
    /// it is on that output, and never when it is in that container, but for `other_layer`.
    pub(crate) fn warp_to_focus(&self, other_layer: bool) -> Option<PointerWarp> {
        let by_output = match self.config.mouse_warping {
            MouseWarping::None => return None,
            MouseWarping::Output => true,
            MouseWarping::Container => false,
        };
        let output = self.wm.outputs.get(&self.wm.focused_output?)?.rect;
        let container = (self.wm.focused_node)
            .filter(|n| !self.wm.is_workspace_root(*n))
            .and_then(|n| self.wm.screen_rect(n));
        // Of a column that is wider than the screen, the part in sight.
        let container = container.map(|r| r.intersection(output).unwrap_or(r));
        let to = match container {
            Some(rect) => rect,
            None => self.wm.workspace_area(self.wm.active_workspace_id()?),
        };
        Some(PointerWarp::ToFocus {
            to: to.center(),
            unless_in: [
                by_output.then_some(output),
                container.filter(|_| by_output || !other_layer),
            ],
        })
    }

    /// The cursor says which edge of a floating window is at `at`.
    fn point_at_edge(&mut self, eng: &dyn Engine, at: Option<Point>, fx: &mut Effects) {
        if let Some(shape) = self.edge_cursor_at(eng.scene(), at) {
            fx.push(Effect::CursorShape(shape));
        }
    }

    /// The window at `at` that can get the focus from the pointer: not one behind another tab, whose
    /// title is there, as in sway.
    fn in_sight_at(&self, scene: &SceneGraph, at: Point) -> Option<WindowId> {
        self.window_at(scene, at)
            .filter(|w| self.wm.is_window_visible(*w))
    }

    /// Focus what the pointer is over, honoring `focus_follows_mouse yes|always`.
    fn focus_follows_pointer(
        &mut self,
        eng: &mut dyn Engine,
        at: Point,
        window: Option<WindowId>,
        fx: &mut Effects,
    ) {
        let output = output_at(eng, at);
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
            let window = self.in_sight_at(eng.scene(), was);
            (window, output_at(eng, was)) == under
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
        self.ai.record_human_input(eng.now_ms());
        self.no_tap();
        if !pressed {
            let ended = self.button_up(eng, button, fx);
            self.release_bound(eng, button, at, modifiers, fx);
            if ended {
                return Handled::Yes;
            }
            // It hits the scene as it is now.
            self.settle_scene(eng, fx);
            return Handled::No;
        }
        self.mouse_down(button);
        if !self.stage.shows_windows() {
            self.give_up_window_switcher(fx);
        }
        // Another button changes nothing while something is held.
        if !self.owner.is_free() {
            return Handled::Yes;
        }
        let on = On::Nothing;
        self.hold(Owner::Press { button, at, on }, fx);
        let taken = self.press(eng, button, at, modifiers, fx);
        if self.stage.on_desktop()
            && let Some(window) = self.window_at(eng.scene(), at)
            && self.wm.focused_window() == Some(window)
        {
            self.wm.focus_is_used(eng.now_ms());
        }
        if taken {
            return Handled::Yes;
        }
        self.hold(Owner::Free, fx);
        Handled::No
    }

    /// Whose the press of `button` at `at` is, the first that wants it. The shell has it as an
    /// [`Owner::Press`] on nothing, and what takes it makes something else of that. `false`: it is
    /// the client's.
    fn press(
        &mut self,
        eng: &mut dyn Engine,
        button: u32,
        at: Point,
        modifiers: Modifiers,
        fx: &mut Effects,
    ) -> bool {
        if self.on_approval_prompt(at) {
            return true;
        }
        if self.press_config_notice(at) {
            fx.push(Effect::Redraw);
            return true;
        }
        if self.stage.shows_windows() {
            self.press_window_row(eng, button, at, fx);
            return true;
        }
        if !self.stage.on_desktop() {
            return self.press_on_stage(eng, button, at, fx);
        }
        if self.press_pin(eng, button, at, fx) {
            return true;
        }
        if self.system_menu.is_none()
            && (self.press_bound(eng, button, at, modifiers, fx)
                || self.press_with_modifiers(eng, button, at, modifiers, fx)
                || self.press_seam(eng, button, at, fx))
        {
            return true;
        }
        // The parts the look drew (title bars, resize borders, slots, the system-menu box) and
        // the system menu.
        let now = eng.now_ms();
        let on_menu = self.system_menu.is_some();
        if let Some(actions) = self.pointer_button(eng.scene(), at, button, now, fx) {
            if !on_menu {
                self.focus_on_press(eng, at, fx);
            }
            self.run_actions(eng, actions, fx);
            return true;
        }
        self.press_on_client(eng, button, at, fx)
    }

    /// Where the workspaces are not on the desktop, a window goes where the pointer takes it, or is
    /// clicked. A panel works as always.
    fn press_on_stage(
        &mut self,
        eng: &mut dyn Engine,
        button: u32,
        at: Point,
        fx: &mut Effects,
    ) -> bool {
        match self.stage.press(eng.scene(), at, button, &self.wm) {
            Pressed::Panel => return self.press_on_client(eng, button, at, fx),
            Pressed::Window(window) => self.press_is_on(On::Window(window), fx),
            Pressed::Plate(window, act) => self.press_is_on(On::Plate(window, act), fx),
            Pressed::Taken(commands) => self.go(eng, commands, fx),
        }
        true
    }

    /// What a press means with modifiers, before the desktop and the client get it:
    /// `floating_modifier` with the left and the right button moves and resizes a floating window
    /// or a tile from anywhere in it, and the middle button with the keys for a zoom takes that of
    /// the window back. What the wheel means with them is in
    /// [`Self::wheel_with_modifiers`].
    fn press_with_modifiers(
        &mut self,
        eng: &mut dyn Engine,
        button: u32,
        at: Point,
        modifiers: Modifiers,
        fx: &mut Effects,
    ) -> bool {
        if button == BTN_MIDDLE && self.zooms_with(modifiers) {
            let window = self.window_at(eng.scene(), at);
            if let Some(window) = window {
                self.zoom(eng, window, None, fx);
            }
            return window.is_some();
        }
        let Some(is_resize) = self.floating_modifier_drag(button, modifiers) else {
            return false;
        };
        let Some(win) = self.window_at(eng.scene(), at) else {
            return false;
        };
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
        if self.begin_drag(eng, win, edges, fx) {
            self.focus_held(eng, win, is_resize, fx);
            true
        } else if is_resize {
            self.hold_tile_edges(eng, win, button, fx)
        } else {
            let is_tile = self.wm.is_draggable_tile(win);
            if is_tile {
                self.press_is_on(On::Window(win), fx);
            }
            is_tile
        }
    }

    /// `floating_modifier` took `window`, which floats: as in sway it gets the focus, and a group
    /// that is resized gets it as a whole.
    fn focus_held(
        &mut self,
        eng: &mut dyn Engine,
        window: WindowId,
        whole: bool,
        fx: &mut Effects,
    ) {
        let Some(&node) = self.wm.window_to_node.get(&window) else {
            return;
        };
        let id = if whole { self.wm.toplevel(node) } else { node };
        let mut events = self.wm.apply(WmCommand::Focus.on_container(id));
        // The pointer is there.
        events.retain(|e| !matches!(e, WmEvent::PointerFollowsFocus { .. }));
        self.handle_wm_events(eng, events, fx);
    }

    /// The press goes to what is below it: that gets the focus. Returns whether it is the shell's.
    fn press_on_client(
        &mut self,
        eng: &mut dyn Engine,
        button: u32,
        at: Point,
        fx: &mut Effects,
    ) -> bool {
        self.focus_on_press(eng, at, fx);
        self.settle_scene(eng, fx);
        let event = InputEvent::PointerButton {
            pos: at,
            button: match button {
                0x110 => PointerButton::Left,
                0x111 => PointerButton::Right,
                0x112 => PointerButton::Middle,
                other => PointerButton::Other(other),
            },
            pressed: true,
        };
        match self.route_input(&event, eng.scene()).outcome {
            ModeOutcome::ForwardToClient { .. } => false,
            ModeOutcome::Consumed => {
                fx.push(Effect::Redraw);
                true
            }
            ModeOutcome::Action(action) => {
                let focuses = matches!(action, InputAction::Wm(WmCommand::FocusWindow(_)));
                self.execute_input_action(eng, action, fx);
                !focuses
            }
        }
    }

    /// A click focuses the output it is on and brings a floating window to the front.
    fn focus_on_press(&mut self, eng: &mut dyn Engine, at: Point, fx: &mut Effects) {
        let window = self.window_at(eng.scene(), at);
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
        modifiers: Modifiers,
        fx: &mut Effects,
    ) -> Handled {
        self.ai.record_human_input(eng.now_ms());
        self.no_tap();
        if self.on_card(at)
            || self.pointer_over_menu(eng.scene(), at)
            || self.is_on_pin(eng.scene(), at)
        {
            return Handled::Yes;
        }
        // Elsewhere than on the desktop only a panel scrolls.
        if !self.stage.on_desktop() {
            return Handled::from_bool(!on_panel(eng.scene(), at));
        }
        if self.owner.is_free()
            && (self.wheel_bound(eng, axis, at, modifiers, fx)
                || self.wheel_with_modifiers(eng, axis, at, modifiers, fx))
        {
            return Handled::Yes;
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

    /// What the wheel means with modifiers on the desktop, before a tab bar and the client get it,
    /// as [`Self::press_with_modifiers`] says it for the buttons: it zooms the window at `at`, ten
    /// percent for a click of the wheel.
    fn wheel_with_modifiers(
        &mut self,
        eng: &mut dyn Engine,
        axis: Axis,
        at: Point,
        modifiers: Modifiers,
        fx: &mut Effects,
    ) -> bool {
        // The fingers went up: what is left of a click counts no more, and the app that they
        // scrolled before the keys went down has to know.
        if axis.horizontal == 0.0 && axis.vertical == 0.0 {
            self.pointer.zooming = (None, 0.0);
            return false;
        }
        if !self.zooms_with(modifiers) {
            return false;
        }
        let Some(window) = self.window_at(eng.scene(), at) else {
            return false;
        };
        let clicks = if axis.vertical_v120 == 0 {
            axis.vertical / WHEEL_CLICK
        } else {
            f64::from(axis.vertical_v120) / 120.0
        };
        if self.pointer.zooming.0 != Some(window) {
            self.pointer.zooming = (Some(window), 0.0);
        }
        self.pointer.zooming.1 -= clicks;
        let whole = self.pointer.zooming.1.trunc();
        if whole != 0.0 {
            self.pointer.zooming.1 -= whole;
            self.zoom(eng, window, Some(Adjust::By(whole as f32 * 10.0)), fx);
        }
        true
    }

    fn zooms_with(&self, modifiers: Modifiers) -> bool {
        self.config.zoom_keys().is_some_and(|k| modifiers.has(k))
    }

    fn zoom(
        &mut self,
        eng: &mut dyn Engine,
        window: WindowId,
        change: Option<Adjust>,
        fx: &mut Effects,
    ) {
        // Without a window to name, the command would be for all of them.
        let Some(node) = self.wm.window_to_node.get(&window) else {
            return;
        };
        let command = WmCommand::WithCriteria {
            criteria: Box::new(WindowCriteria {
                con_id: Some(node.raw()),
                ..WindowCriteria::default()
            }),
            same_match: false,
            inner: Box::new(WmCommand::SetWindowZoom(change)),
        };
        let events = self.wm.apply(command);
        self.handle_wm_events(eng, events, fx);
    }
}
