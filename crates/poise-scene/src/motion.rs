//! How a node gets to a new place: at once, held by a finger, or on a spring.
//!
//! The scene measures how fast something moves while it is held ([`Transition::Follow`]), and a
//! spring that comes next starts with that velocity, so a flick keeps its speed. Whoever asks for
//! a transition never handles a velocity.

use std::collections::{BTreeMap, VecDeque};

use poise_math::{Mat4, Point, Rect, Spring, SpringConfig, SpringRect, SpringUnit};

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
    held_rects: BTreeMap<SceneNodeId, VelocityTracker<4>>,
    views: BTreeMap<SceneNodeId, ViewMotion>,
}

impl Motions {
    pub(crate) fn forget(&mut self, id: SceneNodeId) {
        self.held_rects.remove(&id);
        self.views.remove(&id);
    }

    pub(crate) fn is_animating(&self) -> bool {
        self.views.values().any(|v| !v.is_settled())
    }
}

fn rect_array(r: Rect) -> [f64; 4] {
    [r.x, r.y, r.w, r.h].map(f64::from)
}

/// Spring settings for the channels of a view: offsets in pixels, scale and opacity normalized.
fn view_configs(config: SpringConfig) -> [SpringConfig; 4] {
    let normalized = config.with_unit(SpringUnit::Normalized);
    [config, config, normalized, normalized]
}

impl SceneGraph {
    /// Move node `id` to `target` in the way `transition` says.
    pub fn move_rect(
        &mut self,
        id: SceneNodeId,
        target: Rect,
        transition: Transition,
        now_ms: u64,
    ) {
        let Some(node) = self.get(id) else {
            return;
        };
        let (current, running) = (node.local_rect, node.anim_rect);
        let held = match transition {
            Transition::Follow => {
                self.motion
                    .held_rects
                    .entry(id)
                    .or_default()
                    .record(now_ms, rect_array(target));
                None
            }
            Transition::Jump => {
                self.motion.held_rects.remove(&id);
                None
            }
            Transition::Spring(_) => self.motion.held_rects.remove(&id),
        };
        let Transition::Spring(config) = transition else {
            if current != target || running.is_some() {
                let node = self.get_mut(id).expect("checked");
                node.local_rect = target;
                node.anim_rect = None;
            }
            return;
        };
        let velocity = held.map(|track| track.velocity(now_ms));
        let mut spring = match (running, velocity) {
            (Some(spring), None) => spring,
            _ => SpringRect::new(current, config),
        };
        if let Some(v) = velocity {
            [
                spring.x.velocity,
                spring.y.velocity,
                spring.w.velocity,
                spring.h.velocity,
            ] = v;
        }
        spring.set_config(config);
        spring.set_target(target);
        let unchanged = running == Some(spring) || (running.is_none() && spring.is_settled());
        if !unchanged {
            self.get_mut(id).expect("checked").anim_rect = Some(spring);
        }
    }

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
    use poise_math::LinearRgba;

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

    fn at(x: f32) -> Rect {
        Rect::new(x, 0.0, 100.0, 100.0)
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

    /// Dragged 16 px every 16 ms: 1000 px per second.
    fn drag(scene: &mut SceneGraph, id: SceneNodeId, until_ms: u64) {
        for t in (0..=until_ms).step_by(16) {
            scene.move_rect(id, at(t as f32), Transition::Follow, t);
        }
    }

    #[test]
    fn a_flick_keeps_its_speed() {
        let (mut scene, id) = scene();
        drag(&mut scene, id, 160);
        let node = scene.get(id).expect("node");
        assert_eq!(node.local_rect, at(160.0));
        assert!(node.anim_rect.is_none(), "what is held does not lag");

        scene.move_rect(id, at(400.0), Transition::Spring(SPRING), 170);
        let spring = scene.get(id).and_then(|n| n.anim_rect).expect("spring");
        assert_eq!(spring.x.value, 160.0);
        // From 64 px at 64 ms to 160 px at 160 ms: the last 100 ms.
        assert_eq!(spring.x.velocity, 1000.0);
        assert_eq!((spring.y.velocity, spring.w.velocity), (0.0, 0.0));

        // It goes on as that spring says, to the millisecond.
        let mut expected = spring.x;
        expected.step(0.016);
        scene.tick_f64(0.016);
        assert_eq!(
            scene.get(id).expect("node").local_rect.x,
            expected.value as f32
        );
    }

    #[test]
    fn what_was_held_still_settles_without_speed() {
        let (mut scene, id) = scene();
        drag(&mut scene, id, 160);
        scene.move_rect(id, at(400.0), Transition::Spring(SPRING), 160 + REST_MS);
        let spring = scene.get(id).and_then(|n| n.anim_rect).expect("spring");
        assert_eq!(spring.x.velocity, 0.0);

        // Held twice at the same time: the later place counts.
        let mut track = VelocityTracker::<1>::default();
        track.record(0, [0.0]);
        track.record(10, [5.0]);
        track.record(10, [20.0]);
        assert_eq!(track.velocity(10), [2000.0]);
        // A clock that goes back starts again.
        track.record(5, [0.0]);
        assert_eq!(track.velocity(5), [0.0]);
    }

    #[test]
    fn a_jump_forgets_the_speed_and_a_new_target_keeps_the_running_one() {
        let (mut scene, id) = scene();
        drag(&mut scene, id, 160);
        scene.move_rect(id, at(500.0), Transition::Jump, 170);
        scene.move_rect(id, at(0.0), Transition::Spring(SPRING), 171);
        let spring = scene.get(id).and_then(|n| n.anim_rect).expect("spring");
        assert_eq!((spring.x.value, spring.x.velocity), (500.0, 0.0));

        scene.tick_f64(0.05);
        let running = scene.get(id).and_then(|n| n.anim_rect).expect("spring").x;
        assert!(running.velocity < 0.0);
        scene.move_rect(id, at(300.0), Transition::Spring(SPRING), 230);
        let spring = scene.get(id).and_then(|n| n.anim_rect).expect("spring").x;
        assert_eq!(
            (spring.value, spring.velocity),
            (running.value, running.velocity)
        );
        assert_eq!(spring.target, 300.0);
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
