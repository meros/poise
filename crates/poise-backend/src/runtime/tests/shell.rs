//! A shell with one key, one window and a way to another console, for the tests of the loop.

use std::any::Any;

use poise_math::{Point, Rect, Size};
use poise_scene::{SceneGraph, SceneNodeId};
use poise_shell::config::EngineConfig;
use poise_shell::{
    Decoration, Drawn, Effect, Effects, Engine, Event, Frame, Handled, Modifiers, Plan, Request,
    Shell, SizeRule, WindowPlan, WindowStates, World,
};
use poise_types::WindowId;

#[derive(Default)]
pub(super) struct TestShell {
    config: EngineConfig,
    /// The key that is not for apps.
    pub takes: Option<(Modifiers, &'static str)>,
    pub window: Option<(WindowId, Rect)>,
    /// Where the pointer holds the window, from its corner.
    held_at: Option<Point>,
    plan: Plan,
}

impl Shell for TestShell {
    fn engine_config(&self) -> &EngineConfig {
        &self.config
    }

    fn start(&mut self, _: &mut dyn Engine, _: &mut Effects) {}

    fn event(&mut self, eng: &mut dyn Engine, event: &Event, fx: &mut Effects) -> Handled {
        match (event, &mut self.window) {
            (
                Event::Key {
                    readings, pressed, ..
                },
                _,
            ) => {
                if readings.matches(Modifiers::CTRL_ALT, "f2") {
                    if *pressed {
                        fx.push(Effect::SwitchVt(2));
                    }
                    return Handled::Yes;
                }
                if self
                    .takes
                    .is_some_and(|(held, key)| readings.matches(held, key))
                {
                    return Handled::Yes;
                }
            }
            (
                Event::Request {
                    request: Request::Move,
                    ..
                },
                Some((_, rect)),
            ) => {
                let at = eng.world().seat().pointer;
                self.held_at = Some(Point::new(at.x - rect.x, at.y - rect.y));
                fx.push(Effect::CapturePointer);
            }
            (Event::PointerMotion { at, .. }, Some((_, rect))) => {
                if let Some(held) = self.held_at {
                    (rect.x, rect.y) = (at.x - held.x, at.y - held.y);
                    fx.push(Effect::Redraw);
                    return Handled::Yes;
                }
            }
            (Event::PointerButton { pressed: false, .. }, _) if self.held_at.take().is_some() => {
                fx.push(Effect::ReleasePointer);
                return Handled::Yes;
            }
            _ => {}
        }
        Handled::No
    }

    fn plan(&mut self, _: &World, _: u64) -> &Plan {
        self.plan.windows.clear();
        if let Some((window, frame)) = self.window {
            let plan = WindowPlan {
                size: SizeRule::Exact(Size::new(frame.w, frame.h)),
                output: None,
                states: WindowStates::default(),
                decoration: Decoration::Server,
                live: true,
                serial: 0,
                frame,
                shown_scale: 1.0,
                private: Default::default(),
                keeps_awake: false,
            };
            self.plan.windows.insert(window, plan);
        }
        self.plan.dragging = self.held_at.is_some();
        &self.plan
    }

    fn draw(&mut self, _: &Frame<'_>, _: &mut SceneGraph) -> bool {
        false
    }

    fn drawn(&self, _: &SceneGraph, _: u64) -> Drawn {
        Drawn::default()
    }

    fn anchor(&self, _: WindowId) -> Option<SceneNodeId> {
        None
    }

    fn snapshot(&self) -> Vec<u8> {
        Vec::new()
    }

    fn restore(&mut self, _: &mut dyn Engine, _: &[u8], _: &mut Effects) {}

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}
