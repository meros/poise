//! The i3 shell behind contract 1 (`trait Shell`, step 8): the engine holds it as a
//! `Box<dyn Shell>` and calls it through the trait.

use std::any::Any;

use poise_math::Rect;
use poise_scene::{SceneGraph, SceneNodeId, SceneOverride};
use poise_shell::{
    Drawn, Effects, Engine, EngineConfig, Event, Frame, Handled, Plan, Shell, World,
};
use poise_types::WindowId;

use crate::ShellI3;

impl Shell for ShellI3 {
    fn engine_config(&self) -> &EngineConfig {
        &self.engine
    }

    fn start(&mut self, _eng: &mut dyn Engine, _fx: &mut Effects) {}

    fn event(&mut self, _eng: &mut dyn Engine, _ev: &Event, _fx: &mut Effects) -> Handled {
        Handled::No
    }

    fn plan(&mut self, world: &World, now_ms: u64) -> &Plan {
        self.current_plan(world, now_ms)
    }

    fn draw(&mut self, frame: &Frame<'_>, scene: &mut SceneGraph) -> bool {
        self.draw_desktop(frame.world, frame.held, scene, frame.now_ms)
    }

    fn overrides(&self, frame: &Frame<'_>) -> Vec<SceneOverride> {
        let output = self
            .wm
            .focused_output
            .or_else(|| frame.world.outputs().next().map(|(id, _)| id))
            .and_then(|id| self.wm.outputs.get(&id))
            .map_or(Rect::new(0.0, 0.0, 1280.0, 720.0), |o| o.rect);
        self.mode_stack
            .scene_overrides(&self.wm, frame.surfaces, output)
    }

    fn drawn(&self, scene: &SceneGraph, now_ms: u64) -> Drawn {
        Drawn {
            settling: self.look.is_settling(),
            // A workspace swipe draws until the look has its spaces at rest.
            animating: self.look.has_running_effects(now_ms) || self.swipe_active(),
            surface_facts: self.look.surface_facts(scene),
        }
    }

    fn anchor(&self, window: WindowId) -> Option<SceneNodeId> {
        self.look.anchor_node(window)
    }

    fn retained_buffers(&self) -> Vec<u64> {
        self.look.retained_buffer_ids()
    }

    fn snapshot(&self) -> Vec<u8> {
        Vec::new()
    }

    fn restore(&mut self, _eng: &mut dyn Engine, _bytes: &[u8], _fx: &mut Effects) {}

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}
