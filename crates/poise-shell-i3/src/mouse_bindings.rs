//! `bindsym` and `bindcode` for mouse buttons and the wheel. As in sway, a binding comes before
//! all else that a press on the desktop means, its command is about the window under the pointer,
//! and the focus stays where it is.

use std::collections::BTreeSet;

use poise_config::InputAction;
use poise_config::bindings::{
    MouseBinding, MouseRegion, SCROLL_DOWN, SCROLL_LEFT, SCROLL_RIGHT, SCROLL_UP, mouse_button_name,
};
use poise_desktop::{Part, window_of_frame};
use poise_input::{SceneHit, hit_test_scene};
use poise_math::Point;
use poise_scene::SceneGraph;
use poise_shell::{Axis, Effects, Engine, Modifiers};
use poise_wm::{NodeId, WindowCriteria, WmCommand};

use crate::ShellI3;
use crate::bindings::mouse_trigger;
use crate::pointer::BTN_LEFT;
use crate::pointer_events::WHEEL_CLICK;

/// What the bindings have to know of the mouse.
#[derive(Debug, Default)]
pub(crate) struct Mouse {
    /// A binding is for one button alone.
    down: BTreeSet<u32>,
    /// The button whose press was for a binding, until it comes up.
    taken: Option<u32>,
    /// The way that the wheel turns, and the part of a click that has run nothing yet.
    wheel: (u32, f64),
}

impl ShellI3 {
    /// The button went down. Before anything else looks at it, also when nothing is bound to it.
    pub(crate) fn mouse_down(&mut self, button: u32) {
        self.mouse.down.insert(button);
        self.mouse.taken = None;
    }

    /// The lock keeps the releases for itself.
    pub(crate) fn forget_mouse(&mut self) {
        self.mouse = Mouse::default();
    }

    /// Run what is bound to the press of `button` at `at`. Returns whether the press is for a
    /// binding, which is also so when that waits for the release.
    pub(crate) fn press_bound(
        &mut self,
        eng: &mut dyn Engine,
        button: u32,
        at: Point,
        modifiers: Modifiers,
        fx: &mut Effects,
    ) -> bool {
        if self.config.mouse_bindings.is_empty() || self.mouse.down.len() != 1 {
            return false;
        }
        let on = self.region_at(eng.scene(), at, button);
        let press = self.mouse_binding(on, button, modifiers, false);
        if press.is_none() && self.mouse_binding(on, button, modifiers, true).is_none() {
            return false;
        }
        self.mouse.taken = Some(button);
        if let Some(binding) = press {
            self.run_mouse_binding(eng, binding, at, fx);
        }
        true
    }

    /// `button` came up: run its `--release` binding if the press was for a binding too.
    pub(crate) fn release_bound(
        &mut self,
        eng: &mut dyn Engine,
        button: u32,
        at: Point,
        modifiers: Modifiers,
        fx: &mut Effects,
    ) {
        self.mouse.down.remove(&button);
        if self.mouse.taken.take_if(|taken| *taken == button).is_none()
            || !self.mouse.down.is_empty()
            || !self.stage.on_desktop()
        {
            return;
        }
        let on = self.region_at(eng.scene(), at, button);
        if let Some(binding) = self.mouse_binding(on, button, modifiers, true) {
            self.run_mouse_binding(eng, binding, at, fx);
        }
    }

    /// The wheel turned: `button4` to `button7`, once for each click of it. A touchpad has no
    /// clicks and counts as far as one of them goes. Returns whether something is bound to it.
    pub(crate) fn wheel_bound(
        &mut self,
        eng: &mut dyn Engine,
        axis: Axis,
        at: Point,
        modifiers: Modifiers,
        fx: &mut Effects,
    ) -> bool {
        if self.config.mouse_bindings.is_empty() || !self.mouse.down.is_empty() {
            return false;
        }
        let (turned, back, on) = if axis.vertical.abs() >= axis.horizontal.abs() {
            (axis.vertical, SCROLL_UP, SCROLL_DOWN)
        } else {
            (axis.horizontal, SCROLL_LEFT, SCROLL_RIGHT)
        };
        // The fingers went up. The app that they scrolled has to know.
        if turned == 0.0 {
            self.mouse.wheel = (0, 0.0);
            return false;
        }
        let button = if turned < 0.0 { back } else { on };
        let region = self.region_at(eng.scene(), at, button);
        let bound: Vec<MouseBinding> = [false, true]
            .into_iter()
            .filter_map(|release| self.mouse_binding(region, button, modifiers, release))
            .collect();
        if bound.is_empty() {
            return false;
        }
        if self.mouse.wheel.0 != button {
            self.mouse.wheel = (button, 0.0);
        }
        self.mouse.wheel.1 += turned.abs() / WHEEL_CLICK;
        while self.mouse.wheel.1 >= 1.0 {
            self.mouse.wheel.1 -= 1.0;
            for binding in &bound {
                self.run_mouse_binding(eng, binding.clone(), at, fx);
            }
        }
        true
    }

    /// What of a window is at `at`; all of it on an empty place, and `None` where no binding works:
    /// on a panel, and for the left button on a button in a title bar.
    fn region_at(&self, scene: &SceneGraph, at: Point, button: u32) -> Option<MouseRegion> {
        let only = |title, border, contents| {
            Some(MouseRegion {
                title,
                border,
                contents,
            })
        };
        if crate::mode::on_panel(scene, at) {
            return None;
        }
        if let Some(on) = self.look.part_at(scene, at) {
            return match on.part {
                Part::Edge(_) => only(false, true, false),
                Part::Close | Part::Minimise | Part::Maximise | Part::Menu
                    if button == BTN_LEFT =>
                {
                    None
                }
                _ => only(true, false, false),
            };
        }
        match hit_test_scene(scene, at) {
            Some(SceneHit::Surface(hit)) if hit.window_id.is_some() => only(false, false, true),
            Some(SceneHit::Shell { tag, .. }) => {
                window_of_frame(tag).and_then(|_| only(false, true, false))
            }
            // Nothing, or a wallpaper.
            None | Some(SceneHit::Surface(_)) => only(true, true, true),
        }
    }

    /// The last binding in the config that fits, as in sway.
    fn mouse_binding(
        &self,
        on: Option<MouseRegion>,
        button: u32,
        modifiers: Modifiers,
        on_release: bool,
    ) -> Option<MouseBinding> {
        let on = on?;
        let empty = on.title && on.border && on.contents;
        let fits = |b: &&MouseBinding| {
            let works = if empty {
                b.on == on
            } else {
                on.title && b.on.title || on.border && b.on.border || on.contents && b.on.contents
            };
            works
                && b.button == button
                && b.modifiers == modifiers
                && b.on_release == on_release
                && b.mode == self.wm.active_binding_mode
        };
        self.config.mouse_bindings.iter().rev().find(fits).cloned()
    }

    fn run_mouse_binding(
        &mut self,
        eng: &mut dyn Engine,
        binding: MouseBinding,
        at: Point,
        fx: &mut Effects,
    ) {
        let window = self.window_at(eng.scene(), at);
        let node = window.and_then(|w| self.wm.window_to_node.get(&w).copied());
        let action = match node {
            Some(node) => about(node, binding.action),
            None => binding.action,
        };
        let name = mouse_button_name(binding.button).map(str::to_owned);
        self.wm.active_binding_trigger = Some(mouse_trigger(binding.modifiers, name));
        self.execute_input_action(eng, action, fx);
        self.wm.active_binding_trigger = None;
    }
}

/// `action` with its commands about the window `node`, except those that name their own.
fn about(node: NodeId, action: InputAction) -> InputAction {
    let about_it = |command| match command {
        WmCommand::WithCriteria { .. } => command,
        command => WmCommand::WithCriteria {
            criteria: Box::new(WindowCriteria {
                con_id: Some(node.raw()),
                ..WindowCriteria::default()
            }),
            same_match: false,
            inner: Box::new(command),
        },
    };
    match action {
        InputAction::Wm(command) => InputAction::Wm(about_it(command)),
        InputAction::WmSequence {
            commands,
            raw_command,
        } => InputAction::WmSequence {
            commands: commands.into_iter().map(about_it).collect(),
            raw_command,
        },
        other => other,
    }
}
