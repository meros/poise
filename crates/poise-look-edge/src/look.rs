//! The look "Edge, lift, glass" behind the common [`Look`] interface that the backend holds.

use std::any::Any;
use std::collections::BTreeMap;

use poise_desktop::{
    Desktop, GroupId, ItemKey, Look, LookMetrics, Panels, Part, PartAt, PickMark, Surroundings,
};
use poise_math::Point;
use poise_scene::{SceneGraph, SceneNodeId};
use poise_shell::World;
use poise_types::{OutputId, PartStyle, StyledPart, SurfaceId, WindowId};

use crate::SceneReconciler;

impl Look for SceneReconciler {
    fn style(&self, part: StyledPart) -> PartStyle {
        Self::style(self, part)
    }

    fn mark(&self) -> PickMark {
        self.pick_mark()
    }

    fn output_metrics(
        &mut self,
        scales: &BTreeMap<OutputId, f32>,
    ) -> &BTreeMap<OutputId, LookMetrics> {
        // The same metrics at every scale: borders and titles are logical pixels.
        Self::output_metrics(self, scales.keys().copied())
    }

    fn metrics_of(&self, output: Option<OutputId>) -> &LookMetrics {
        Self::metrics_of(self, output)
    }

    fn draw(
        &mut self,
        desktop: &Desktop,
        world: &World,
        around: &Surroundings<'_>,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) {
        self.reconcile(desktop, world, around, scene, now_ms);
    }

    fn draw_if_changed(
        &mut self,
        desktop_rev: u64,
        desktop: &Desktop,
        world: &World,
        around: &Surroundings<'_>,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) -> bool {
        self.reconcile_if_changed(desktop_rev, desktop, world, around, scene, now_ms)
    }

    fn move_held_window(
        &mut self,
        window: WindowId,
        revs: (u64, u64),
        desktop: &Desktop,
        around: &Surroundings<'_>,
        scene: &mut SceneGraph,
        now_ms: u64,
    ) -> bool {
        Self::move_held_window(self, window, revs, desktop, around, scene, now_ms)
    }

    fn clear(&mut self, scene: &mut SceneGraph) {
        Self::clear(self, scene);
    }

    fn invalidate(&mut self) {
        Self::invalidate(self);
    }

    fn surface_facts(&self, scene: &SceneGraph) -> u64 {
        Self::surface_facts(self, scene)
    }

    fn is_settling(&self) -> bool {
        Self::is_settling(self)
    }

    fn has_running_effects(&self) -> bool {
        Self::has_running_effects(self)
    }

    fn panels(&self, output: OutputId) -> Option<Panels> {
        self.covers.panels(output)
    }

    fn bind_surface(&mut self, window: WindowId, surface: SurfaceId) {
        Self::bind_surface(self, window, surface);
    }

    fn unbind_surface(&mut self, window: WindowId) {
        Self::unbind_surface(self, window);
    }

    fn surface_for_window(&self, window: WindowId) -> Option<SurfaceId> {
        Self::surface_for_window(self, window)
    }

    fn anchor_node(&self, window: WindowId) -> Option<SceneNodeId> {
        self.node_for_window(window)
    }

    fn retained_buffer_ids(&self) -> Vec<u64> {
        Self::retained_buffer_ids(self)
    }

    fn set_hovered_tab(&mut self, hovered: Option<(GroupId, ItemKey)>) -> bool {
        Self::set_hovered_tab(self, hovered)
    }

    fn part_at(&self, scene: &SceneGraph, point: Point) -> Option<PartAt> {
        Self::part_at(self, scene, point)
    }

    fn set_hovered_button(&mut self, hovered: Option<(WindowId, Part)>) -> bool {
        Self::set_hovered_button(self, hovered)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}
