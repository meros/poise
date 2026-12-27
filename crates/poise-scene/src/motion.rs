//! How a node gets to a new place: at once, held by a finger, or on a spring.
//!
//! The scene measures how fast something moves while it is held ([`Transition::Follow`]), and a
//! spring that comes next starts with that velocity, so a flick keeps its speed. Whoever asks for
//! a transition never handles a velocity.

use std::collections::{BTreeMap, VecDeque};

use poise_math::{Mat4, Point, Spring, SpringConfig, SpringUnit};

use crate::graph::{SceneGraph, SceneNodeId};

/// Only samples this young count for the velocity when something is let go.
const SAMPLE_WINDOW_MS: u64 = 100;
/// Held still this long before it was let go: it has no velocity.
const REST_MS: u64 = 50;

/// How a node gets to a new value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Transition {
    /// There at once, with no velocity.
    Jump,
    /// There at once, held by a finger or the pointer. The scene measures the velocity.
    Follow,
    /// On a spring. It starts with the velocity of what was followed until now, or else with
    /// that of the spring that runs already.
    Spring(SpringConfig),
}

/// The last positions of something that is held, to know how fast it went when let go.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VelocityTracker<const N: usize> {
    samples: VecDeque<(u64, [f64; N])>,
}

impl<const N: usize> VelocityTracker<N> {
    /// Where it is at `now_ms`.
    pub fn record(&mut self, now_ms: u64, value: [f64; N]) {
        match self.samples.back() {
            // The clock went back: what came before says nothing.
            Some(&(t, _)) if now_ms < t => self.samples.clear(),
            Some(&(t, _)) if now_ms == t => {
                self.samples.pop_back();
            }
            _ => {}
        }
        self.samples.push_back((now_ms, value));
        while self
            .samples
            .front()
            .is_some_and(|&(t, _)| t + SAMPLE_WINDOW_MS < now_ms)
        {
            self.samples.pop_front();
        }
    }

    /// Units per second at `now_ms`: from the oldest to the newest sample of the last
    /// [`SAMPLE_WINDOW_MS`], and nothing when it was held still for [`REST_MS`] or more.
    #[must_use]
    pub fn velocity(&self, now_ms: u64) -> [f64; N] {
        let (Some(&(t1, last)), Some(&(t0, first))) = (self.samples.back(), self.samples.front())
        else {
            return [0.0; N];
        };
        if t1 == t0 || now_ms.saturating_sub(t1) >= REST_MS {
            return [0.0; N];
        }
        let ms = (t1 - t0) as f64;
        std::array::from_fn(|i| (last[i] - first[i]) * 1000.0 / ms)
    }
}

/// How a node is shown compared with where it is: moved, scaled around a point, faded.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NodeView {
    pub offset: Point,
    pub scale: f32,
    pub opacity: f32,
}

impl NodeView {
    pub const REST: Self = Self {
        offset: Point::ZERO,
        scale: 1.0,
        opacity: 1.0,
    };

    fn to_array(self) -> [f64; 4] {
        [
            f64::from(self.offset.x),
            f64::from(self.offset.y),
            f64::from(self.scale),
            f64::from(self.opacity),
        ]
    }

    fn from_array(v: [f64; 4]) -> Self {
        Self {
            offset: Point::new(v[0] as f32, v[1] as f32),
            scale: v[2] as f32,
            opacity: (v[3] as f32).clamp(0.0, 1.0),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct ViewMotion {
    /// Offset x and y, scale, opacity.
    springs: [Spring; 4],
    pivot: Point,
    held: Option<VelocityTracker<4>>,
}

impl ViewMotion {
    /// The offset is within a quarter of a physical pixel of its target and slow, on outputs of
    /// `rest_scale`, and the scale has come to rest. An offset counts as drawn at the scale it
    /// rests at, so a zoomed-in view needs to come nearer.
    fn offset_may_rest(&self, rest_scale: f64) -> bool {
        let [x, y, scale, _] = &self.springs;
        if scale.value != scale.target || scale.velocity != 0.0 {
            return false;
        }
        let px = rest_scale * scale.target.abs().max(1.0);
        let distance = crate::graph::REST_PHYSICAL_PX / px;
        let speed = crate::graph::REST_PHYSICAL_PX_PER_S / px;
        [x, y]
            .iter()
            .all(|s| (s.value - s.target).abs() <= distance && s.velocity.abs() <= speed)
    }

    fn view(&self) -> NodeView {
        NodeView::from_array(self.springs.map(|s| s.value))
    }

    fn transform(&self) -> Mat4 {
        let view = self.view();
        Mat4::translation(view.offset.x, view.offset.y, 0.0)
            * Mat4::scale_around(view.scale, view.scale, self.pivot)
    }

    fn is_settled(&self) -> bool {
        self.springs.iter().all(Spring::is_settled)
    }
}

/// What the scene keeps about motion beside its nodes.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Motions {
    views: BTreeMap<SceneNodeId, ViewMotion>,
}

impl Motions {
    pub(crate) fn forget(&mut self, id: SceneNodeId) {
        self.views.remove(&id);
    }

    pub(crate) fn is_animating(&self) -> bool {
        self.views.values().any(|v| !v.is_settled())
    }
}

/// Spring settings for the channels of a view: offsets in pixels, scale and opacity normalized.
fn view_configs(config: SpringConfig) -> [SpringConfig; 4] {
    let normalized = config.with_unit(SpringUnit::Normalized);
    [config, config, normalized, normalized]
}

impl SceneGraph {
    /// Show node `id` moved by `view.offset`, scaled by `view.scale` around `pivot` and faded to
    /// `view.opacity`, in the way `transition` says. This takes over the node's transform and
    /// opacity.
    pub fn move_view(
        &mut self,
        id: SceneNodeId,
        view: NodeView,
        pivot: Point,
        transition: Transition,
        now_ms: u64,
    ) {
        if self.get(id).is_none() {
            return;
        }
        let target = view.to_array();
        let motion = self.motion.views.entry(id).or_insert_with(|| ViewMotion {
            springs: target.map(|v| Spring::new(v, SpringConfig::default())),
            pivot,
            held: None,
        });
        motion.pivot = pivot;
        match transition {
            Transition::Jump | Transition::Follow => {
                for (spring, value) in motion.springs.iter_mut().zip(target) {
                    spring.snap_to(value);
                }
                if transition == Transition::Follow {
                    motion
                        .held
                        .get_or_insert_with(VelocityTracker::default)
                        .record(now_ms, target);
                } else {
                    motion.held = None;
                }
            }
            Transition::Spring(config) => {
                let velocity = motion.held.take().map(|track| track.velocity(now_ms));
                let configs = view_configs(config);
                for (i, spring) in motion.springs.iter_mut().enumerate() {
                    spring.config = configs[i];
                    spring.set_target(target[i]);
                    if let Some(v) = velocity {
                        spring.velocity = v[i];
                    }
                }
            }
        }
        let (transform, opacity) = (motion.transform(), motion.view().opacity);
        self.show_view(id, transform, opacity);
    }

    /// [`Self::move_view`] for what the pointer carries: the offset follows it, and scale and
    /// opacity get there in the way `rest` says.
    pub fn carry_view(
        &mut self,
        id: SceneNodeId,
        view: NodeView,
        pivot: Point,
        rest: Transition,
        now_ms: u64,
    ) {
        if self.get(id).is_none() {
            return;
        }
        let target = view.to_array();
        let motion = self.motion.views.entry(id).or_insert_with(|| ViewMotion {
            springs: NodeView::REST
                .to_array()
                .map(|v| Spring::new(v, SpringConfig::default())),
            pivot,
            held: None,
        });
        motion.pivot = pivot;
        for (i, spring) in motion.springs.iter_mut().enumerate() {
            match rest {
                Transition::Spring(config) if i >= 2 => {
                    spring.config = view_configs(config)[i];
                    spring.set_target(target[i]);
                }
                _ => spring.snap_to(target[i]),
            }
        }
        let shown = motion.springs.map(|s| s.value);
        motion
            .held
            .get_or_insert_with(VelocityTracker::default)
            .record(now_ms, shown);
        let (transform, opacity) = (motion.transform(), motion.view().opacity);
        self.show_view(id, transform, opacity);
    }

    /// Draw `id` moved by `by` from where its view has it, and go on from there to the same
    /// target: for a node whose own place changed at once, and that must not be seen to jump.
    pub fn shift_view(&mut self, id: SceneNodeId, by: Point) {
        let Some(motion) = self.motion.views.get_mut(&id) else {
            return;
        };
        motion.springs[0].value += f64::from(by.x);
        motion.springs[1].value += f64::from(by.y);
        let (transform, opacity) = (motion.transform(), motion.view().opacity);
        self.show_view(id, transform, opacity);
    }

    /// How far the view of `id` is moved from where it goes.
    #[must_use]
    pub fn view_behind(&self, id: SceneNodeId) -> Option<Point> {
        let [x, y, ..] = &self.motion.views.get(&id)?.springs;
        let behind = |s: &Spring| (s.value - s.target) as f32;
        Some(Point::new(behind(x), behind(y)))
    }

    /// Show `id` as `other` is shown now, moved by `by`, and as fast: given the same transition
    /// from here on, the two move as one.
    pub fn join_view(&mut self, id: SceneNodeId, other: SceneNodeId, by: Point, pivot: Point) {
        let Some(mut motion) = self.motion.views.get(&other).cloned() else {
            return;
        };
        for (spring, by) in motion.springs.iter_mut().zip([by.x, by.y]) {
            spring.value += f64::from(by);
            spring.target += f64::from(by);
        }
        motion.pivot = pivot;
        motion.held = None;
        let (transform, opacity) = (motion.transform(), motion.view().opacity);
        self.motion.views.insert(id, motion);
        self.show_view(id, transform, opacity);
    }

    /// Put `id`, which is shown by a view, under `parent`, drawn as it is now: from there it goes
    /// on to the view it is given next.
    pub fn reparent_view(&mut self, id: SceneNodeId, parent: SceneNodeId) {
        let drawn = self.world_transform(id);
        self.reparent(id, parent);
        let below = self.world_transform(parent);
        let (Some(drawn), Some(below)) = (drawn, below) else {
            return;
        };
        let (Some(back), Some(motion)) = (below.inverse(), self.motion.views.get_mut(&id)) else {
            return;
        };
        let pivot = motion.pivot;
        let at = back.transform_point_2d(drawn.transform_point_2d(pivot));
        let scale = drawn.approx_2d_scale().0 / below.approx_2d_scale().0;
        let now = [at.x - pivot.x, at.y - pivot.y, scale];
        for (spring, value) in motion.springs.iter_mut().zip(now) {
            spring.value = f64::from(value);
        }
        let (transform, opacity) = (motion.transform(), motion.view().opacity);
        self.show_view(id, transform, opacity);
    }

    /// The point that the view of `id` scales around, if it was given one.
    #[must_use]
    pub fn view_pivot(&self, id: SceneNodeId) -> Option<Point> {
        self.motion.views.get(&id).map(|motion| motion.pivot)
    }

    fn show_view(&mut self, id: SceneNodeId, transform: Mat4, opacity: f32) {
        let unchanged = self.get(id).is_none_or(|n| {
            n.transform.approx_eq(transform, 1e-6)
                && n.opacity == opacity
                && n.anim_opacity.is_none()
        });
        if !unchanged && let Some(node) = self.get_mut(id) {
            node.transform = transform;
            node.opacity = opacity;
            node.anim_opacity = None;
        }
    }

    /// The view that `move_view` shows on `id` now, if it was given one.
    #[must_use]
    pub fn node_view(&self, id: SceneNodeId) -> Option<NodeView> {
        self.motion.views.get(&id).map(ViewMotion::view)
    }

    /// Whether the view of `id` has come to rest, or it was never given one.
    #[must_use]
    pub fn node_view_settled(&self, id: SceneNodeId) -> bool {
        self.motion
            .views
            .get(&id)
            .is_none_or(ViewMotion::is_settled)
    }

    /// Advance the springs of views by `dt_secs`. Returns whether any still runs.
    pub(crate) fn step_views(&mut self, dt_secs: f64) -> bool {
        let rest_scale = self.rest_scale;
        let mut running = false;
        let mut shown = Vec::new();
        for (&id, motion) in &mut self.motion.views {
            if motion.is_settled() {
                continue;
            }
            let mut still = false;
            for spring in &mut motion.springs {
                still |= spring.step(dt_secs);
            }
            // The offset rests within a share of a physical pixel, as node places do
            // ([`crate::graph::REST_PHYSICAL_PX`]), but only once the scale rests: while a view
            // zooms, its offset moves with it as one motion. Scale and opacity keep their rest.
            if still && motion.offset_may_rest(rest_scale) {
                for spring in &mut motion.springs[..2] {
                    spring.snap_to(spring.target);
                }
                still = motion.springs.iter().any(|s| !s.is_settled());
            }
            running |= still;
            shown.push((id, motion.transform(), motion.view().opacity));
        }
        for (id, transform, opacity) in shown {
            self.show_view(id, transform, opacity);
        }
        running
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::SceneNodeKind;
    use poise_math::{LinearRgba, Rect};

    const SPRING: SpringConfig = SpringConfig {
        stiffness: 400.0,
        damping: 40.0,
        epsilon: 0.05,
    };

    fn scene() -> (SceneGraph, SceneNodeId) {
        let mut scene = SceneGraph::new();
        let kind = SceneNodeKind::SolidRect {
            color: LinearRgba::BLACK,
        };
        let id = scene.add_node(scene.root, kind, Rect::new(0.0, 0.0, 100.0, 100.0));
        (scene, id)
    }

    fn view_at(x: f32, scale: f32) -> NodeView {
        NodeView {
            offset: Point::new(x, 0.0),
            scale,
            opacity: 1.0,
        }
    }

    /// A view that slides 1500 px (a workspace) rests once its offset is within a quarter pixel
    /// and slow, many frames before its spring would on its own, and exactly at its target.
    #[test]
    fn a_sliding_view_rests_within_a_quarter_pixel() {
        let (mut scene, id) = scene();
        let config = SpringConfig::snappy();
        scene.move_view(id, view_at(0.0, 1.0), Point::ZERO, Transition::Jump, 0);
        scene.move_view(
            id,
            view_at(1500.0, 1.0),
            Point::ZERO,
            Transition::Spring(config),
            0,
        );
        let mut frames = 0;
        while scene.step_views(1.0 / 60.0) {
            frames += 1;
            assert!(frames < 600);
        }
        let mut plain = Spring::new(0.0, config);
        plain.set_target(1500.0);
        let mut plain_frames = 0;
        while plain.step(1.0 / 60.0) {
            plain_frames += 1;
        }
        assert!(
            frames + 8 <= plain_frames,
            "{frames} against {plain_frames}"
        );
        assert_eq!(scene.node_view(id).unwrap().offset.x, 1500.0);
    }

    /// While a view still zooms, its offset is not snapped even when near and slow: the two
    /// are one motion, and the picture would jump.
    #[test]
    fn a_zooming_view_keeps_its_offset_moving() {
        let (mut scene, id) = scene();
        let config = SpringConfig::snappy();
        scene.move_view(id, view_at(0.0, 1.0), Point::ZERO, Transition::Jump, 0);
        scene.move_view(
            id,
            view_at(0.1, 0.5),
            Point::ZERO,
            Transition::Spring(config),
            0,
        );
        assert!(scene.step_views(1.0 / 600.0));
        let view = scene.node_view(id).unwrap();
        assert!(view.scale > 0.5, "still zooming: {}", view.scale);
        assert_ne!(
            view.offset.x, 0.1,
            "the offset did not snap while the scale moved"
        );
    }

    #[test]
    fn a_tracker_takes_the_later_place_and_starts_again_when_the_clock_goes_back() {
        let mut track = VelocityTracker::<1>::default();
        track.record(0, [0.0]);
        track.record(10, [5.0]);
        track.record(10, [20.0]);
        assert_eq!(track.velocity(10), [2000.0]);
        assert_eq!(track.velocity(10 + REST_MS), [0.0], "held still");
        track.record(5, [0.0]);
        assert_eq!(track.velocity(5), [0.0]);
    }

    #[test]
    fn a_view_that_is_swiped_settles_from_its_speed() {
        let (mut scene, id) = scene();
        let pivot = Point::new(50.0, 50.0);
        for t in (0..=80).step_by(20) {
            let view = NodeView {
                offset: Point::new(-(t as f32) * 2.0, 0.0),
                scale: 1.0 - t as f32 / 320.0,
                opacity: 1.0,
            };
            scene.move_view(id, view, pivot, Transition::Follow, t);
        }
        let node = scene.get(id).expect("node");
        assert_eq!(
            node.transform.transform_point_2d(pivot),
            Point::new(-110.0, 50.0)
        );

        scene.move_view(id, NodeView::REST, pivot, Transition::Spring(SPRING), 90);
        let springs = scene.motion.views[&id].springs;
        // 2 px and 1/320 of the scale per ms.
        assert_eq!(springs[0].velocity, -2000.0);
        assert_eq!(springs[2].velocity, -3.125);
        assert_eq!(springs[3].velocity, 0.0);
        assert!(scene.has_active_animations());

        let mut expected = springs[0];
        expected.step(0.01);
        scene.tick_f64(0.01);
        let view = scene.node_view(id).expect("view");
        assert_eq!(view.offset.x, expected.value as f32);
        for _ in 0..200 {
            scene.tick_f64(0.016);
        }
        assert_eq!(scene.node_view(id), Some(NodeView::REST));
        assert!(
            scene
                .get(id)
                .expect("node")
                .transform
                .approx_eq(Mat4::IDENTITY, 1e-6)
        );
        assert!(!scene.has_active_animations());

        scene.remove_node(id);
        assert!(scene.node_view(id).is_none());
    }
}
