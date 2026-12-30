//! How a node gets to a new place: at once, held by a finger, or on a spring.
//!
//! Everything that moves is a goal and the rest of the way to it, a [`Motion`] that runs to zero:
//! a formula of the scene's time ([`SceneGraph::begin`]). [`SceneGraph::advance`] writes what the
//! formulas say into the nodes. What is left when nothing moves is the goals.
//!
//! The scene measures how fast something moves while it is held ([`Transition::Follow`]), and a
//! spring that comes next starts with that velocity, so a flick keeps its speed. Whoever asks for
//! a transition never handles a velocity.

use std::collections::{BTreeMap, VecDeque};

use poise_math::{Mat4, Motion, Point, Rect, SpringConfig};

use crate::frame::Frame;
use crate::graph::{SceneGraph, SceneNodeId};

/// How near its goal, in physical pixels, a place comes to rest. Its speed must be low as well
/// ([`Motion::rests`]): 6 pixels per second.
const REST_PHYSICAL_PX: f64 = 0.25;
/// The same for a scale: a quarter of a pixel, 2500 pixels away.
const REST_SCALE: f64 = 1e-4;
const REST_OPACITY: f64 = 5e-4;
/// Over this time, in seconds, the speed of what is drawn through something else that moves is
/// measured.
const MOMENT: f64 = 1e-4;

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
    /// The same for something that may still be on its way: it goes along with the finger at once,
    /// and the rest of that way runs out meanwhile, so that it does not jump into the hand.
    Take,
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

    /// As a [`Camera`] and an opacity, scaled around `pivot`.
    fn to_values(self, pivot: Point) -> [f64; 4] {
        let scale = f64::from(self.scale);
        let at = |offset: f32, pivot: f32| f64::from(offset) + f64::from(pivot) * (1.0 - scale);
        [
            at(self.offset.x, pivot.x),
            at(self.offset.y, pivot.y),
            scale,
            f64::from(self.opacity),
        ]
    }

    fn from_values([x, y, scale, opacity]: [f64; 4], pivot: Point) -> Self {
        let offset = |at: f64, pivot: f32| (at - f64::from(pivot) * (1.0 - scale)) as f32;
        Self {
            offset: Point::new(offset(x, pivot.x), offset(y, pivot.y)),
            scale: scale as f32,
            opacity: (opacity as f32).clamp(0.0, 1.0),
        }
    }
}

/// How what is under a node is seen from outside it: scaled around zero, then moved.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Camera {
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) scale: f64,
}

impl Camera {
    const NONE: Self = Self {
        x: 0.0,
        y: 0.0,
        scale: 1.0,
    };

    fn of(m: Mat4) -> Self {
        let at = m.transform_point_2d(Point::ZERO);
        Self {
            x: f64::from(at.x),
            y: f64::from(at.y),
            scale: f64::from(m.approx_2d_scale().0),
        }
    }

    /// `inner` seen through this one.
    fn over(self, inner: Self) -> Self {
        Self {
            x: self.x + self.scale * inner.x,
            y: self.y + self.scale * inner.y,
            scale: self.scale * inner.scale,
        }
    }

    fn inverse(self) -> Self {
        let scale = 1.0 / self.scale.max(1e-6);
        Self {
            x: -self.x * scale,
            y: -self.y * scale,
            scale,
        }
    }
}

/// Values that a [`Camera`] can show: what they are seen from outside of it.
pub(crate) trait Seen: Copy {
    fn seen(self, by: Camera) -> Self;
}

impl Seen for [f64; 4] {
    fn seen(self, by: Camera) -> Self {
        let [x, y, scale, opacity] = self;
        let c = by.over(Camera { x, y, scale });
        [c.x, c.y, c.scale, opacity]
    }
}

/// `N` values that belong together, and the rest of the way to them.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Moving<const N: usize> {
    pub(crate) goal: [f64; N],
    /// Runs to zero. `None`: at the goal.
    pub(crate) left: Option<Motion<N>>,
    pub(crate) held: Option<VelocityTracker<N>>,
}

/// When goals are set: the time on the scene's clock, and that of a finger's sample.
#[derive(Debug, Clone, Copy)]
pub(crate) struct When {
    pub(crate) start: f64,
    pub(crate) sample_ms: u64,
}

impl<const N: usize> Moving<N> {
    pub(crate) const fn resting(goal: [f64; N]) -> Self {
        Self {
            goal,
            left: None,
            held: None,
        }
    }

    pub(crate) fn at(&self, t: f64) -> [f64; N] {
        let left = self.left.map(|m| m.at(t).0);
        std::array::from_fn(|i| self.goal[i] + left.map_or(0.0, |l| l[i]))
    }

    /// Go to `goal`. Told the same goal again, it goes on as it does.
    /// Returns whether anything changed.
    pub(crate) fn aim(&mut self, goal: [f64; N], how: Transition, when: When) -> bool {
        let same = (0..N).all(|i| (goal[i] - self.goal[i]).abs() < 1e-9);
        match how {
            Transition::Jump | Transition::Follow | Transition::Take => {
                let changed = !same || self.left.is_some();
                self.goal = goal;
                self.left.take_if(|_| how != Transition::Take);
                let held = self.held.take().filter(|_| how != Transition::Jump);
                if how != Transition::Jump {
                    let held = self.held.insert(held.unwrap_or_default());
                    held.record(when.sample_ms, goal);
                }
                changed
            }
            Transition::Spring(spring) => {
                let thrown = self.held.take().map(|h| h.velocity(when.sample_ms));
                if same && thrown.is_none_or(|v| v == [0.0; N]) {
                    return false;
                }
                let still = Motion {
                    from: [0.0; N],
                    speed: [0.0; N],
                    since: when.start,
                    to: [0.0; N],
                    spring,
                };
                let mut before = self.left.unwrap_or(still);
                before.from = std::array::from_fn(|i| before.from[i] + self.goal[i] - goal[i]);
                before.to = std::array::from_fn(|i| self.goal[i] - goal[i]);
                let mut next = before.go(when.start, [0.0; N], spring);
                if let Some(thrown) = thrown {
                    // A finger's speed is what the user gave it, all of it.
                    let (_, speed) = before.at(when.start);
                    next.speed = std::array::from_fn(|i| speed[i] + thrown[i]);
                }
                self.goal = goal;
                self.left = Some(next);
                true
            }
        }
    }

    /// Let go of a motion that is over at `t`. Returns whether it goes on.
    pub(crate) fn runs(&mut self, t: f64, near: [f64; N]) -> bool {
        self.left.take_if(|m| m.rests(t, near));
        self.left.is_some()
    }

    /// The same as seen from elsewhere, drawn where it is and as fast, and on its way to the same
    /// goal. `view` is what it is seen through there, at a time, and `goal` where it goes at a
    /// time, if that moves.
    fn seen_through(
        &mut self,
        view: impl Fn(f64) -> Camera,
        goal: impl Fn(f64) -> Option<[f64; N]>,
        start: f64,
    ) where
        [f64; N]: Seen,
    {
        let goal = |t: f64| goal(t).unwrap_or(self.goal);
        let drawn = |t: f64| {
            let (goal, left) = (goal(t), self.left.map(|m| m.at(t).0));
            let at: [f64; N] = std::array::from_fn(|i| goal[i] + left.map_or(0.0, |l| l[i]));
            at.seen(view(t))
        };
        let (now, soon) = (drawn(start), drawn(start + MOMENT));
        let goal = goal(start).seen(view(start));
        let from: [f64; N] = std::array::from_fn(|i| now[i] - goal[i]);
        let speed: [f64; N] = std::array::from_fn(|i| (soon[i] - now[i]) / MOMENT);
        let spring = self.left.map(|m| m.spring).unwrap_or_default();
        let moves = self.left.is_some() || speed.iter().any(|v| v.abs() > 1e-3);
        self.goal = goal;
        self.left = moves.then_some(Motion {
            from,
            speed,
            since: start,
            to: [0.0; N],
            spring,
        });
    }
}

/// A node shown by [`SceneGraph::move_view`].
#[derive(Debug, Clone, PartialEq)]
struct View {
    values: Moving<4>,
    /// The offset counts from here. It only says how the view is told, not how it moves.
    pivot: Point,
    /// Its goal is to be seen as what is under this node.
    through: Option<SceneNodeId>,
}

/// The scene's clock, and all that moves by it.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Motions {
    /// In seconds: the time that is drawn.
    pub(crate) time: f64,
    /// When what is set now began: when the last frame was drawn, or the time of the cause.
    pub(crate) start: f64,
    /// When the last sample of a finger or the pointer was made, on a clock of its own.
    sampled_ms: Option<u64>,
    /// Node rects on their way. One at rest is only in its node.
    rects: BTreeMap<SceneNodeId, Moving<4>>,
    fades: BTreeMap<SceneNodeId, Moving<1>>,
    views: BTreeMap<SceneNodeId, View>,
    /// Boxed: each is taken out and put back in every frame that moves it.
    pub(crate) frames: BTreeMap<SceneNodeId, Box<Frame>>,
}

impl Motions {
    pub(crate) fn forget(&mut self, id: SceneNodeId, parent: Option<SceneNodeId>) {
        self.rects.remove(&id);
        self.fades.remove(&id);
        self.views.remove(&id);
        self.frames.remove(&id);
        if let Some(frame) = parent.and_then(|p| self.frames.get_mut(&p)) {
            frame.parts.retain(|(part, _)| *part != id);
        }
    }

    fn is_animating(&self) -> bool {
        !self.rects.is_empty()
            || !self.fades.is_empty()
            || self.views.values().any(|v| v.values.left.is_some())
            || self.frames.values().any(|f| f.shape.left.is_some())
    }
}

/// How near its goal a view comes to rest, where a place does within `px`.
const fn near_view(px: f64) -> [f64; 4] {
    [px, px, REST_SCALE, REST_OPACITY]
}

fn values_of(r: Rect) -> [f64; 4] {
    [r.x, r.y, r.w, r.h].map(f64::from)
}

fn rect_of([x, y, w, h]: [f64; 4]) -> Rect {
    Rect::new(x as f32, y as f32, w as f32, h as f32)
}

impl SceneGraph {
    /// Move the scene's clock on by `dt_secs`, before anything is told where to go. What is set
    /// until [`Self::advance`] began when the last frame was drawn, so the next one shows it on
    /// its way.
    pub fn begin(&mut self, dt_secs: f64) {
        let m = &mut self.motion;
        m.start = m.start.max(m.time);
        if dt_secs.is_finite() && dt_secs > 0.0 {
            m.time += dt_secs;
        }
    }

    /// What is set now was caused `secs` after the frame drawn last, and begins then.
    pub fn begins_after(&mut self, secs: f64) {
        self.motion.start = self.motion.start.max(self.motion.time + secs.max(0.0));
    }

    /// When the last sample of what a finger or the pointer holds was made, or now when there is
    /// no new one: its speed is of the user's time, not of the frames. Without this it counts by
    /// the time that a move is told with.
    pub fn sampled_at(&mut self, ms: u64) {
        self.motion.sampled_ms = Some(ms);
    }

    /// The scene's clock, in milliseconds: the time of the frame that comes, or that of the cause
    /// of what is set between two frames ([`Self::begins_after`]).
    #[must_use]
    pub fn now_ms(&self) -> u64 {
        (self.now() * 1000.0) as u64
    }

    const fn now(&self) -> f64 {
        self.motion.time.max(self.motion.start)
    }

    /// Whether what is set now was caused after the frame drawn last, and before the next one.
    #[must_use]
    pub fn is_between_frames(&self) -> bool {
        self.motion.start > self.motion.time
    }

    pub(crate) fn when(&self, now_ms: u64) -> When {
        When {
            start: self.motion.start,
            sample_ms: self.motion.sampled_ms.unwrap_or(now_ms),
        }
    }

    /// How near a goal is near enough, in logical pixels.
    pub(crate) fn near(&self) -> f64 {
        REST_PHYSICAL_PX / self.rest_scale
    }

    /// Whether anything in the scene is on its way.
    #[must_use]
    pub fn has_active_animations(&self) -> bool {
        self.motion.is_animating()
    }

    /// Draw what moves as it is at the scene's time. Returns whether anything still moves.
    pub fn advance(&mut self) -> bool {
        let (t, px) = (self.motion.time, self.near());
        self.advance_rects(t, px);

        let mut fades = std::mem::take(&mut self.motion.fades);
        fades.retain(|&id, fade| {
            let runs = fade.runs(t, [REST_OPACITY]);
            let opacity = (fade.at(t)[0] as f32).clamp(0.0, 1.0);
            if self.get(id).is_some_and(|n| n.opacity != opacity)
                && let Some(n) = self.get_mut(id)
            {
                n.opacity = opacity;
            }
            runs
        });
        self.motion.fades = fades;

        let mut views = std::mem::take(&mut self.motion.views);
        for (&id, view) in &mut views {
            if view.values.left.is_some() {
                view.values.runs(t, near_view(px));
            } else if view.through.is_none() {
                continue;
            }
            self.show_view(id, view.values.at(t));
        }
        self.motion.views = views;
        // What flies to a place under a node that moves, now that all of those are known.
        let flying = |v: &View| v.through.is_some();
        let flies: Vec<SceneNodeId> = (self.motion.views.iter())
            .filter_map(|(&id, v)| flying(v).then_some(id))
            .collect();
        for id in flies {
            self.aim_through(id, t);
        }

        self.advance_frames(t, px);
        self.motion.start = t;
        self.has_active_animations()
    }

    /// [`Self::begin`] and [`Self::advance`] in one, for what was told where to go before.
    /// Returns `true` if anything still moves.
    pub fn tick(&mut self, dt_secs: f32) -> bool {
        self.tick_f64(f64::from(dt_secs))
    }

    /// [`Self::tick`] with a finer step.
    pub fn tick_f64(&mut self, dt_secs: f64) -> bool {
        self.begin(dt_secs);
        self.advance()
    }

    fn advance_rects(&mut self, t: f64, px: f64) {
        if self.motion.rects.is_empty() {
            return;
        }
        let mut rects = std::mem::take(&mut self.motion.rects);
        rects.retain(|&id, rect| {
            let runs = rect.runs(t, [px; 4]);
            self.write_rect(id, rect_of(rect.at(t)));
            runs
        });
        self.motion.rects = rects;
    }

    /// Write the rect of `id`, with the cut that was equal to it.
    pub(crate) fn write_rect(&mut self, id: SceneNodeId, next: Rect) {
        let Some(prev) = self.get(id).map(|n| n.local_rect).filter(|r| *r != next) else {
            return;
        };
        let mut cut = false;
        if let Some(n) = self.get_mut(id) {
            n.local_rect = next;
            if n.clip_rect == Some(prev) {
                n.clip_rect = Some(next);
                cut = true;
            }
        }
        if cut {
            // What it cuts comes into sight or goes.
            self.structure_changed();
        }
    }

    /// Let the rect of `id` glide to `target`, from where it is and as fast as it goes.
    pub fn animate_rect_to(&mut self, id: SceneNodeId, target: Rect, spring: SpringConfig) {
        let Some(at) = self.get(id).map(|n| n.local_rect) else {
            return;
        };
        let when = self.when(0);
        let rects = &mut self.motion.rects;
        if !rects.contains_key(&id) && at.approx_eq(target, 0.01) {
            return;
        }
        let rect = (rects.entry(id)).or_insert_with(|| Moving::resting(values_of(at)));
        rect.aim(values_of(target), Transition::Spring(spring), when);
    }

    /// Put `id` at `rect` at once, whatever it was on its way to.
    pub fn place_rect(&mut self, id: SceneNodeId, rect: Rect) {
        self.motion.rects.remove(&id);
        if self.get(id).is_some_and(|n| n.local_rect != rect)
            && let Some(n) = self.get_mut(id)
        {
            n.local_rect = rect;
        }
    }

    /// Move the rect of `id` and of all below it by `by`, and where they are on their way to.
    pub fn shift_rects(&mut self, id: SceneNodeId, by: Point) {
        let shifted = |r: Rect| Rect::new(r.x + by.x, r.y + by.y, r.w, r.h);
        let Some(node) = self.get(id) else { return };
        let (rect, children) = (shifted(node.local_rect), node.children.clone());
        self.write_rect(id, rect);
        if let Some(moving) = self.motion.rects.get_mut(&id) {
            moving.goal[0] += f64::from(by.x);
            moving.goal[1] += f64::from(by.y);
        }
        for child in children {
            self.shift_rects(child, by);
        }
    }

    /// Whether the rect of `id` is on its way.
    #[must_use]
    pub fn rect_moves(&self, id: SceneNodeId) -> bool {
        self.motion.rects.contains_key(&id)
    }

    /// Let `id` fade from the opacity it has to `opacity`.
    pub fn fade_node(&mut self, id: SceneNodeId, opacity: f32, spring: SpringConfig) {
        let Some(now) = self.get(id).map(|n| f64::from(n.opacity)) else {
            return;
        };
        let when = self.when(0);
        let fade = (self.motion.fades.entry(id)).or_insert_with(|| Moving::resting([now]));
        fade.aim([f64::from(opacity)], Transition::Spring(spring), when);
    }

    /// Whether `id` still fades ([`Self::fade_node`]).
    #[must_use]
    pub fn node_fades(&self, id: SceneNodeId) -> bool {
        self.motion.fades.contains_key(&id)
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
        let goal = view.to_values(pivot);
        let (when, t) = (self.when(now_ms), self.motion.time);
        let shown = (self.motion.views.entry(id)).or_insert_with(|| View {
            values: Moving::resting(goal),
            pivot,
            through: None,
        });
        shown.pivot = pivot;
        shown.through = None;
        shown.values.aim(goal, transition, when);
        let values = shown.values.at(t);
        self.show_view(id, values);
    }

    /// Let `id` fly to where what is under `through` is seen, on `how`, wherever that goes
    /// meanwhile.
    pub fn move_view_through(&mut self, id: SceneNodeId, through: SceneNodeId, how: Transition) {
        let when = self.when(0);
        let goal = [0.0, 0.0, 1.0, 1.0].seen(self.camera(through, when.start));
        if let Some(view) = self.motion.views.get_mut(&id) {
            if view.through != Some(through) {
                view.values.aim(goal, how, when);
                view.through = Some(through);
            }
            self.aim_through(id, self.motion.time);
        }
    }

    /// The node whose place `id` flies to.
    #[must_use]
    pub fn flies_to(&self, id: SceneNodeId) -> Option<SceneNodeId> {
        self.motion.views.get(&id).and_then(|v| v.through)
    }

    fn aim_through(&mut self, id: SceneNodeId, t: f64) {
        let through = self.motion.views.get(&id).and_then(|v| v.through);
        let Some(camera) = through.map(|node| self.camera(node, t)) else {
            return;
        };
        if let Some(view) = self.motion.views.get_mut(&id) {
            view.values.goal = [0.0, 0.0, 1.0, view.values.goal[3]].seen(camera);
            let values = view.values.at(t);
            self.show_view(id, values);
        }
    }

    /// Draw `id` moved by `by` from where its view has it, and go on from there to the same
    /// target: for a node whose own place changed at once, and that must not be seen to jump.
    pub fn shift_view(&mut self, id: SceneNodeId, by: Point, how: Transition) {
        let (when, t) = (self.when(0), self.motion.time);
        let Some(view) = self.motion.views.get_mut(&id) else {
            return;
        };
        let goal = view.values.goal;
        let by = [f64::from(by.x), f64::from(by.y), 0.0, 0.0];
        for (at, by) in view.values.goal.iter_mut().zip(by) {
            *at += by;
        }
        view.values.aim(goal, how, when);
        let values = view.values.at(t);
        self.show_view(id, values);
    }

    /// Put `id`, which is shown by a view, under `parent`, drawn where it is and as fast.
    pub fn reparent_view(&mut self, id: SceneNodeId, parent: SceneNodeId) {
        let Some(mut view) = self.motion.views.remove(&id) else {
            return;
        };
        let start = self.motion.start;
        let (through, opacity) = (view.through, view.values.goal[3]);
        let goal = |t| Some([0.0, 0.0, 1.0, opacity].seen(self.camera(through?, t)));
        (view.values).seen_through(|t| self.camera_between(id, parent, t), goal, start);
        view.through = None;
        self.reparent(id, parent);
        let values = view.values.at(self.motion.time);
        self.motion.views.insert(id, view);
        self.show_view(id, values);
    }

    /// Put the frame of `id` under `parent`, drawn where it is and as fast.
    pub fn reparent_frame(&mut self, id: SceneNodeId, parent: SceneNodeId) {
        let Some(mut frame) = self.motion.frames.remove(&id) else {
            return;
        };
        let start = self.motion.start;
        let through = frame.through;
        let goal = |t| through.map(|(node, place)| place.seen(self.camera(node, t)));
        (frame.shape).seen_through(|t| self.camera_between(id, parent, t), goal, start);
        frame.through = None;
        self.reparent(id, parent);
        self.motion.frames.insert(id, frame);
        self.show_frame(id);
    }

    /// How what is beside `id` is seen from under `parent`.
    fn camera_between(&self, id: SceneNodeId, parent: SceneNodeId, t: f64) -> Camera {
        let above = self.get(id).and_then(|n| n.parent).unwrap_or(self.root);
        (self.camera(parent, t).inverse()).over(self.camera(above, t))
    }

    /// How what is under `id` is seen on screen at `t`.
    pub(crate) fn camera(&self, id: SceneNodeId, t: f64) -> Camera {
        let mut seen = Camera::NONE;
        let mut cur = Some(id);
        while let Some(node) = cur.and_then(|id| self.get(id)) {
            let own = self.motion.views.get(&node.id).map_or_else(
                || Camera::of(node.transform),
                |v| {
                    let [x, y, scale, _] = v.values.at(t);
                    Camera { x, y, scale }
                },
            );
            seen = own.over(seen);
            cur = node.parent;
        }
        seen
    }

    /// The point that the view of `id` scales around, if it was given one.
    #[must_use]
    pub fn view_pivot(&self, id: SceneNodeId) -> Option<Point> {
        self.motion.views.get(&id).map(|motion| motion.pivot)
    }

    fn show_view(&mut self, id: SceneNodeId, [x, y, scale, opacity]: [f64; 4]) {
        let transform = Mat4::translation(x as f32, y as f32, 0.0)
            * Mat4::scale_around(scale as f32, scale as f32, Point::ZERO);
        let opacity = (opacity as f32).clamp(0.0, 1.0);
        let unchanged = self
            .get(id)
            .is_none_or(|n| n.transform.approx_eq(transform, 1e-6) && n.opacity == opacity);
        if !unchanged && let Some(node) = self.get_mut(id) {
            node.transform = transform;
            node.opacity = opacity;
        }
    }

    /// The view that `move_view` shows on `id` at the time of [`Self::now_ms`], if it was given one.
    #[must_use]
    pub fn node_view(&self, id: SceneNodeId) -> Option<NodeView> {
        let view = self.motion.views.get(&id)?;
        let values = view.values.at(self.now());
        Some(NodeView::from_values(values, view.pivot))
    }

    /// The motion of the view of `id`, unless it was over when what is set now was caused.
    fn view_motion(&self, id: SceneNodeId) -> Option<Motion<4>> {
        let left = self.motion.views.get(&id)?.values.left;
        left.filter(|left| !left.rests(self.motion.start, near_view(self.near())))
    }

    /// Whether the view of `id` has come to rest, or it was never given one.
    #[must_use]
    pub fn node_view_settled(&self, id: SceneNodeId) -> bool {
        self.view_motion(id).is_none()
    }

    /// The spring that the view of `id` is on its way on.
    #[must_use]
    pub fn view_spring(&self, id: SceneNodeId) -> Option<SpringConfig> {
        Some(self.view_motion(id)?.spring)
    }

    /// Whether fingers or the pointer had the view of `id` when it was told last
    /// ([`Transition::Follow`], [`Transition::Take`]).
    #[must_use]
    pub fn view_held(&self, id: SceneNodeId) -> bool {
        (self.motion.views.get(&id)).is_some_and(|v| v.values.held.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::SceneNodeKind;
    use poise_math::{LinearRgba, Rect, Spring};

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
        while scene.tick_f64(1.0 / 60.0) {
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
        assert!(scene.tick_f64(1.0 / 600.0));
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
        // 2 px and 1/320 of the scale per ms: what a spring thrown so has done after 10 ms.
        let thrown = |value: f64, target: f64, velocity: f64| {
            let config = SPRING;
            let spring = Spring {
                value,
                target,
                velocity,
                config,
            };
            spring.evaluate(0.01).0 as f32
        };
        assert!(scene.has_active_animations());
        scene.tick_f64(0.01);
        let view = scene.node_view(id).expect("view");
        assert!((view.offset.x - thrown(-160.0, 0.0, -2000.0)).abs() < 1e-3);
        assert!((view.scale - thrown(0.75, 1.0, -3.125)).abs() < 1e-6);
        assert_eq!(view.opacity, 1.0);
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

    /// Another pivot says the same view in other numbers: nothing is seen to jump.
    /// Fingers that take what is still on its way have it where it is, and it goes along with them.
    #[test]
    fn what_is_taken_on_its_way_does_not_jump() {
        let (mut scene, id) = scene();
        let pivot = Point::ZERO;
        scene.move_view(id, view_at(0.0, 1.0), pivot, Transition::Jump, 0);
        let spring = Transition::Spring(SPRING);
        scene.move_view(id, view_at(100.0, 1.0), pivot, spring, 0);
        scene.tick(0.03);
        let x = |scene: &SceneGraph| scene.node_view(id).expect("a view").offset.x;
        let before = x(&scene);
        assert!(before > 5.0 && before < 95.0);
        scene.move_view(id, view_at(110.0, 1.0), pivot, Transition::Take, 30);
        assert!((x(&scene) - before - 10.0).abs() < 0.01);
        for _ in 0..60 {
            scene.tick(0.02);
        }
        assert!((x(&scene) - 110.0).abs() < 0.3);
        assert!(scene.view_held(id));
    }

    #[test]
    fn a_view_keeps_its_place_when_its_pivot_changes() {
        let (mut scene, id) = scene();
        let how = Transition::Spring(SPRING);
        let (one, two) = (Point::new(0.0, 0.0), Point::new(900.0, 400.0));
        scene.move_view(id, view_at(0.0, 1.0), one, Transition::Jump, 0);
        scene.move_view(id, view_at(300.0, 0.4), one, how, 0);
        scene.tick_f64(0.08);
        let at = |scene: &SceneGraph| {
            let m = scene.get(id).expect("node").transform;
            m.transform_point_2d(Point::new(50.0, 50.0))
        };
        let before = at(&scene);
        scene.move_view(id, view_at(300.0, 0.4), two, how, 0);
        assert!(before.distance_to(at(&scene)) < 1e-3);
        scene.tick_f64(1e-5);
        assert!(before.distance_to(at(&scene)) < 0.1);
    }

    /// What is set after a time that is known begins then, and not when the last frame was drawn.
    #[test]
    fn a_goal_begins_at_the_time_of_its_cause() {
        let to = Rect::new(500.0, 0.0, 100.0, 100.0);
        let at = |cause: f64, frame: f64| {
            let (mut scene, id) = scene();
            scene.tick_f64(1.0);
            scene.begins_after(cause);
            scene.animate_rect_to(id, to, SPRING);
            scene.tick_f64(frame);
            scene.get(id).expect("node").local_rect.x
        };
        assert_eq!(at(0.010, 0.030), at(0.0, 0.020));
        assert_eq!(at(0.010, 0.005), 0.0);
    }

    /// Whoever asks between two frames gets the time of the cause, and what moves as it is then.
    #[test]
    fn between_two_frames_it_is_the_time_of_the_cause() {
        let (mut scene, id) = scene();
        let how = Transition::Spring(SPRING);
        scene.move_view(id, NodeView::REST, Point::ZERO, Transition::Jump, 0);
        scene.tick_f64(1.0);
        scene.move_view(id, view_at(300.0, 0.4), Point::ZERO, how, 0);
        let mut later = scene.clone();
        scene.begins_after(0.040);
        assert!(scene.is_between_frames());
        later.tick_f64(0.040);
        assert!(!later.is_between_frames());
        assert_eq!(scene.now_ms(), later.now_ms());
        let x = |s: &SceneGraph| s.node_view(id).expect("a view").offset.x;
        assert!((1.0..299.0).contains(&x(&scene)) && (x(&scene) - x(&later)).abs() < 1e-3);
        scene.tick_f64(0.050);
        assert!(!scene.is_between_frames());
        assert_eq!(scene.now_ms(), 1050);
        assert!(!scene.node_view_settled(id));
        scene.begins_after(2.0);
        assert!(scene.node_view_settled(id), "it was there long before");
    }
}
