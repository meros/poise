//! Where a window is, as one thing: its outer edge, its scale, the room between the edge and the
//! content, the ring and the corners. All of it is given in the sizes that are drawn, moves on
//! one spring from one moment on, and is written into the window's group and into the nodes in it
//! ([`Part`]) from one formula, so nothing of a window is ever ahead of the rest of it.
//!
//! What is under the group is laid out at the window's own scale: a size there is the drawn size
//! divided by the scale of that moment. So a window that is zoomed while its place stands still
//! keeps its edge, ring and corners on screen in every frame, and its content is never stretched.

use poise_math::{Mat4, Motion, Point, Rect, SpringConfig, Squircle};

use crate::graph::{SceneGraph, SceneNodeId, SceneNodeKind};
use crate::motion::{Camera, Moving, Seen, Transition};

/// The geometry of a window, in drawn pixels of what its group is under.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Geometry {
    /// `x`, `y`, `w` and `h` of the outer edge.
    pub outer: [f64; 4],
    /// How large a pixel of the client is drawn.
    pub scale: f64,
    /// Between the outer edge and the content, at the left, top, right and bottom. A title takes
    /// its height at the top.
    pub inset: [f64; 4],
    /// How wide the ring is, and how much of that is outside of the outer edge.
    pub ring: f64,
    pub ring_out: f64,
    /// Of the outer corners.
    pub radius: f64,
    /// How large a pixel of its title is drawn: what is zoomed has a title as large as the others.
    pub pixel: f64,
    /// How much shows of what is around a window, as its shadow: none on a fullscreen one.
    pub parts: f64,
}

const N: usize = 14;

impl Geometry {
    /// The edges `outer` and `content`, both laid out at the window's own scale, drawn moved by
    /// `offset` and `scale`d around `pivot`; without a ring, and with sharp corners.
    #[must_use]
    pub fn new(outer: Rect, content: Rect, scale: f32, offset: Point, pivot: Point) -> Self {
        let s = f64::from(scale.max(1e-3));
        let at = |x: f32, by: f32, around: f32| {
            let around = f64::from(around);
            around + f64::from(by) + (f64::from(x) - around) * s
        };
        let gap = |a: f32, b: f32| (f64::from(a) - f64::from(b)) * s;
        let end = |at: f32, long: f32| f64::from(at) + f64::from(long);
        let after = |at: f32, long: f32, of: f32, by: f32| (end(of, by) - end(at, long)) * s;
        Self {
            outer: [
                at(outer.x, offset.x, pivot.x),
                at(outer.y, offset.y, pivot.y),
                f64::from(outer.w) * s,
                f64::from(outer.h) * s,
            ],
            scale: s,
            inset: [
                gap(content.x, outer.x),
                gap(content.y, outer.y),
                after(content.x, content.w, outer.x, outer.w),
                after(content.y, content.h, outer.y, outer.h),
            ],
            ring: 0.0,
            ring_out: 0.0,
            radius: 0.0,
            pixel: s,
            parts: 1.0,
        }
    }

    /// The outer edge as it is drawn.
    #[must_use]
    pub fn rect(&self) -> Rect {
        let [x, y, w, h] = self.outer.map(|v| v as f32);
        Rect::new(x, y, w, h)
    }

    /// Whether it has a ring that can be seen.
    #[must_use]
    pub fn has_ring(&self) -> bool {
        self.ring > 0.01
    }

    fn values(&self) -> [f64; N] {
        let ([x, y, w, h], [l, t, r, b]) = (self.outer, self.inset);
        let g = self;
        [
            x, y, w, h, g.scale, l, t, r, b, g.ring, g.ring_out, g.radius, g.pixel, g.parts,
        ]
    }

    fn of(
        [
            x,
            y,
            w,
            h,
            scale,
            l,
            t,
            r,
            b,
            ring,
            ring_out,
            radius,
            pixel,
            parts,
        ]: [f64; N],
    ) -> Self {
        Self {
            outer: [x, y, w, h],
            scale,
            inset: [l, t, r, b],
            ring,
            ring_out,
            radius,
            pixel,
            parts,
        }
    }

    /// The edges that a part goes by, laid out at the window's own scale: left, top, right and
    /// bottom.
    fn edges(&self, hold: Hold) -> [f64; 4] {
        let ([x, y, w, h], s) = (self.outer, self.scale.max(1e-6));
        // The group is scaled around the middle of the window.
        let (mx, my) = (x + w * 0.5, y + h * 0.5);
        let (hw, hh) = (w * 0.5 / s, h * 0.5 / s);
        let [l, t, r, b] = self.inset.map(|i| i / s);
        let (ring, out) = (self.ring / s, self.ring_out / s);
        let around = |by: f64| [mx - hw - by, my - hh - by, mx + hw + by, my + hh + by];
        let outer = around(0.0);
        let inner = [outer[0] + l, outer[1] + t, outer[2] - r, outer[3] - b];
        // The title is between them.
        let top = (outer[1] + ring - out).min(inner[1]);
        match hold {
            Hold::Outer => outer,
            Hold::Ring => around(out),
            Hold::Inner => inner,
            Hold::Inside => [inner[0], top, inner[2], inner[3]],
            Hold::Title => [inner[0], top, inner[2], inner[1]],
            Hold::TitleLine => [inner[0], inner[1], inner[2], inner[1]],
            Hold::TitleLeft => [inner[0], inner[1], inner[0], inner[1]],
            Hold::TitleMiddle => [mx, inner[1], mx, inner[1]],
            Hold::TitleRight => [inner[2], inner[1], inner[2], inner[1]],
            Hold::TopMiddle => [mx, outer[1], mx, outer[1]],
            Hold::BottomRight => [outer[2], outer[3], outer[2], outer[3]],
        }
    }

    /// The length of a pixel of the title, laid out at the window's own scale.
    #[must_use]
    pub fn title_pixel(&self) -> f64 {
        self.pixel / self.scale.max(1e-6)
    }

    /// The width and height of the title, in its own pixels.
    #[must_use]
    pub fn title(&self) -> (f32, f32) {
        let [l, t, r, b] = self.edges(Hold::Title);
        let px = self.title_pixel().max(1e-6);
        (((r - l) / px) as f32, ((b - t) / px) as f32)
    }

    /// How far the round shape of a window goes on past the top and the bottom of a part of it:
    /// the title and the content are cut out of one shape.
    fn past(&self, hold: Hold) -> [f32; 2] {
        let long = |hold| {
            let [_, t, _, b] = self.edges(hold);
            let long = (b - t) as f32;
            if long > 0.01 { long } else { 0.0 }
        };
        match hold {
            Hold::Inner => [long(Hold::Title), 0.0],
            Hold::Title => [0.0, long(Hold::Inner)],
            _ => [0.0; 2],
        }
    }

    /// The radius of a corner, laid out at the window's own scale. A sharp one has none, and what
    /// is around it neither.
    fn corner(&self, corner: Corner) -> f64 {
        let s = self.scale.max(1e-6);
        let (outer, inner) = (self.radius, self.radius - self.ring + self.ring_out);
        let (of, by) = match corner {
            Corner::Own => return 0.0,
            Corner::Outer(by) => (outer, f64::from(by)),
            Corner::Ring(by) => (outer, self.ring_out / s + f64::from(by)),
            Corner::Inner(by) => (inner, f64::from(by)),
        };
        if of / s > 0.01 { of / s + by } else { 0.0 }
    }
}

impl Seen for [f64; N] {
    fn seen(self, by: Camera) -> Self {
        let g = Geometry::of(self);
        let ([x, y, w, h], s) = (g.outer, by.scale);
        let outer = [by.x + s * x, by.y + s * y, s * w, s * h];
        Geometry {
            outer,
            scale: s * g.scale,
            inset: g.inset.map(|i| i * s),
            ring: g.ring * s,
            ring_out: g.ring_out * s,
            radius: g.radius * s,
            pixel: g.pixel * s,
            parts: g.parts,
        }
        .values()
    }
}

/// Which edges of a window a node in it goes by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hold {
    /// The outer edge.
    Outer,
    /// The outside of the ring.
    Ring,
    /// The content.
    Inner,
    /// The content and the title above it, inside of the ring.
    Inside,
    /// The title alone.
    Title,
    /// Where the title and the content meet, a line.
    TitleLine,
    /// The lower edge of the title at its left, in its middle and at its right, points: what is on
    /// the title goes by it, and slides with that edge while the title gets its height.
    TitleLeft,
    TitleMiddle,
    TitleRight,
    /// The middle of the upper edge, a point.
    TopMiddle,
    /// The lower right corner, a point.
    BottomRight,
}

impl Hold {
    /// What goes by it is measured in the pixels of the title.
    const fn is_title(self) -> bool {
        use Hold::{Title, TitleLeft, TitleLine, TitleMiddle, TitleRight};
        matches!(
            self,
            Title | TitleLine | TitleLeft | TitleMiddle | TitleRight
        )
    }
}

/// Which corners of a window the corners of a node follow, and how much rounder they are.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Corner {
    /// Those it was given.
    Own,
    Outer(f32),
    Ring(f32),
    Inner(f32),
}

/// How a node in a window follows it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Part {
    pub hold: Hold,
    /// How far its left, top, right and bottom are from those edges.
    pub by: [f32; 4],
    pub corner: Corner,
    /// How far it is turned around its middle.
    pub turn: f32,
    /// It is the ring: an outline as wide as that.
    pub ring: bool,
}

impl Part {
    #[must_use]
    pub const fn new(hold: Hold, corner: Corner) -> Self {
        Self {
            hold,
            by: [0.0; 4],
            corner,
            turn: 0.0,
            ring: false,
        }
    }

    /// Larger by `by` on all sides.
    #[must_use]
    pub const fn wider(mut self, by: f32) -> Self {
        self.by = [-by, -by, by, by];
        self
    }
}

/// What a [`Part`] is now.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PartShape {
    pub rect: Rect,
    pub clip: Option<Squircle>,
    pub transform: Mat4,
    /// The width of the ring, laid out at the window's own scale.
    pub line: Option<f32>,
}

/// What the scene keeps of a window's geometry.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Frame {
    pub(crate) shape: Moving<N>,
    pub(crate) parts: Vec<(SceneNodeId, Part)>,
    /// Its place is under this node, and it is on its way there.
    pub(crate) through: Option<(SceneNodeId, [f64; N])>,
    /// The exponent of its corners.
    corner: f32,
    /// How large it is drawn while it opens or closes, and how far from its place.
    pop: (f32, Point),
    /// The part that takes its input where the window goes, not where it is, and that place.
    hits: Option<(SceneNodeId, Geometry)>,
}

impl Frame {
    /// How near its goal each value comes to rest, where a place does within `px`.
    fn near(&self, px: f64) -> [f64; N] {
        let mut near = [px; N];
        let [_, _, w, h, scale, ..] = self.shape.goal;
        near[4] = px * scale / w.max(h).max(1.0);
        near[N - 2] = near[4];
        near[N - 1] = 2e-3;
        near
    }

    fn part(&self, g: &Geometry, part: Part) -> PartShape {
        let edges = g.edges(part.hold);
        let px = if part.hold.is_title() {
            g.title_pixel()
        } else {
            1.0
        };
        let [l, t, r, b]: [f64; 4] = std::array::from_fn(|i| edges[i] + f64::from(part.by[i]) * px);
        let radius = g.corner(part.corner) as f32;
        let rect = Rect::new(
            l as f32,
            t as f32,
            (r - l).max(0.0) as f32,
            (b - t).max(0.0) as f32,
        );
        let transform = if part.turn == 0.0 {
            Mat4::IDENTITY
        } else {
            let c = rect.center();
            Mat4::translation(c.x, c.y, 0.0)
                * Mat4::rotation_z(part.turn)
                * Mat4::translation(-c.x, -c.y, 0.0)
        };
        PartShape {
            rect,
            clip: (radius > 0.0)
                .then(|| Squircle::new(radius, self.corner).going_on(g.past(part.hold))),
            transform,
            line: part.ring.then(|| (g.ring / g.scale.max(1e-6)) as f32),
        }
    }
}

impl SceneGraph {
    /// Let the window in group `id` go to `to`. With `through`, `to` is a place under that node
    /// and the window flies there above everything: it arrives also while the node moves. `corner`
    /// is the exponent of its corners.
    pub fn move_frame(
        &mut self,
        id: SceneNodeId,
        to: Geometry,
        through: Option<SceneNodeId>,
        corner: f32,
        how: Transition,
    ) {
        if self.get(id).is_none() {
            return;
        }
        let when = self.when(0);
        let place = to.values();
        let seen = |scene: &Self, place: [f64; N]| {
            through.map_or(place, |t| place.seen(scene.camera(t, when.start)))
        };
        let goal = seen(self, place);
        let known = self.motion.frames.contains_key(&id);
        let before = (self.motion.frames.get(&id).and_then(|f| f.through))
            .filter(|(node, _)| Some(*node) == through)
            .map(|(_, place)| seen(self, place));
        let frame = self.motion.frames.entry(id).or_insert_with(|| {
            Box::new(Frame {
                shape: Moving::resting(goal),
                parts: Vec::new(),
                through: None,
                corner,
                pop: (1.0, Point::ZERO),
                hits: None,
            })
        });
        if let Some(before) = before {
            frame.shape.goal = before;
        }
        frame.through = through.map(|node| (node, place));
        let changed = frame.shape.aim(goal, how, when) || frame.corner != corner || !known;
        frame.corner = corner;
        if changed {
            self.show_frame(id);
        }
    }

    /// Let the pointer carry the window in group `id`: `to` is where it is now, held at `grip` on
    /// screen. The place follows the pointer, and the size gets there in the way `how` says.
    pub fn carry_frame(
        &mut self,
        id: SceneNodeId,
        to: Geometry,
        grip: Point,
        corner: f32,
        how: Transition,
        now_ms: u64,
    ) {
        let when = self.when(now_ms);
        let goal = to.values();
        if !self.motion.frames.contains_key(&id) {
            self.move_frame(id, to, None, corner, Transition::Jump);
        }
        let Some(frame) = self.motion.frames.get_mut(&id) else {
            return;
        };
        let shape = &mut frame.shape;
        // The place is there at once, so only the size is left.
        shape.goal[..2].copy_from_slice(&goal[..2]);
        let held = shape.held.take().unwrap_or_default();
        shape.aim(goal, how, when);
        if let Some(left) = &mut shape.left {
            // What is under the pointer stays there while the rest of the window shrinks to it.
            for (i, grip) in [grip.x, grip.y].into_iter().enumerate() {
                let part = (f64::from(grip) - goal[i]) / goal[i + 2].max(1.0);
                left.from[i] = -part * left.from[i + 2];
                left.speed[i] = -part * left.speed[i + 2];
            }
        }
        let at = std::array::from_fn(|i| if i < 2 { goal[i] } else { 0.0 });
        shape.held.insert(held).record(when.sample_ms, at);
        frame.through = None;
        self.show_frame(id);
    }

    /// Say how the node `part` follows the window in group `id`, and get what it is now.
    pub fn set_part(&mut self, id: SceneNodeId, part: SceneNodeId, how: Part) -> Option<PartShape> {
        let t = self.motion.time;
        let frame = self.motion.frames.get_mut(&id)?;
        match frame.parts.iter_mut().find(|(node, _)| *node == part) {
            Some((_, known)) => *known = how,
            None => frame.parts.push((part, how)),
        }
        Some(frame.part(&Geometry::of(frame.shape.at(t)), how))
    }

    /// How the node `part` follows the window in group `id`.
    #[must_use]
    pub fn part_of(&self, id: SceneNodeId, part: SceneNodeId) -> Option<Part> {
        let parts = &self.motion.frames.get(&id)?.parts;
        parts.iter().find(|(node, _)| *node == part).map(|p| p.1)
    }

    /// Draw the window in group `id` at `scale` of its size, around its middle, while it opens or
    /// closes.
    pub fn pop_frame(&mut self, id: SceneNodeId, scale: f32) {
        self.fly_frame(id, scale, Point::ZERO);
    }

    /// [`Self::pop_frame`], and `by` from its place, on the way to or from somewhere else.
    pub fn fly_frame(&mut self, id: SceneNodeId, scale: f32, by: Point) {
        if let Some(frame) = self.motion.frames.get_mut(&id)
            && frame.pop != (scale, by)
        {
            frame.pop = (scale, by);
            self.show_frame(id);
        }
    }

    /// Let the node `part` of the window in group `id` take its input where the window is once it
    /// is at `place`, or where it is drawn.
    pub fn hit_frame_at(&mut self, id: SceneNodeId, part: SceneNodeId, place: Option<Geometry>) {
        let hits = place.map(|place| (part, place));
        if let Some(frame) = self.motion.frames.get_mut(&id)
            && frame.hits != hits
        {
            frame.hits = hits;
            if hits.is_none() {
                self.set_hit_place(part, None);
            } else {
                self.show_frame(id);
            }
        }
    }

    /// The geometry of the window in group `id` as it is drawn now.
    #[must_use]
    pub fn frame(&self, id: SceneNodeId) -> Option<Geometry> {
        let frame = self.motion.frames.get(&id)?;
        Some(Geometry::of(frame.shape.at(self.motion.time)))
    }

    /// Where the window in group `id` goes.
    #[must_use]
    pub fn frame_goal(&self, id: SceneNodeId) -> Option<Geometry> {
        let frame = self.motion.frames.get(&id)?;
        Some(Geometry::of(frame.shape.goal))
    }

    /// The node whose place the window in group `id` flies to.
    #[must_use]
    pub fn frame_through(&self, id: SceneNodeId) -> Option<SceneNodeId> {
        self.motion.frames.get(&id)?.through.map(|(node, _)| node)
    }

    /// The motion of the window in group `id`, unless it was over when what is set now was caused:
    /// maybe no frame has shown it in its place yet.
    fn frame_motion(&self, id: SceneNodeId) -> Option<Motion<N>> {
        let frame = self.motion.frames.get(&id)?;
        let (start, near) = (self.motion.start, frame.near(self.near()));
        frame.shape.left.filter(|left| !left.rests(start, near))
    }

    /// Whether the window in group `id` is on its way.
    #[must_use]
    pub fn frame_moves(&self, id: SceneNodeId) -> bool {
        self.frame_motion(id).is_some()
    }

    /// The spring that the window in group `id` is on its way on.
    #[must_use]
    pub fn frame_spring(&self, id: SceneNodeId) -> Option<SpringConfig> {
        Some(self.frame_motion(id)?.spring)
    }

    pub(crate) fn advance_frames(&mut self, t: f64, px: f64) {
        let mut moved = Vec::new();
        for (&id, frame) in &mut self.motion.frames {
            if frame.shape.left.is_none() && frame.through.is_none() {
                continue;
            }
            frame.shape.runs(t, frame.near(px));
            moved.push(id);
        }
        for id in moved {
            self.show_frame(id);
        }
    }

    /// Write the window in group `id` into its nodes, as it is at the scene's time.
    pub(crate) fn show_frame(&mut self, id: SceneNodeId) {
        let t = self.motion.time;
        let Some(mut frame) = self.motion.frames.remove(&id) else {
            return;
        };
        if let Some((through, place)) = frame.through {
            frame.shape.goal = place.seen(self.camera(through, t));
        }
        let now = Geometry::of(frame.shape.at(t));
        let whole = frame.part(&now, Part::new(Hold::Outer, Corner::Outer(0.0)));
        let (pop, by) = frame.pop;
        let scale = now.scale as f32 * pop;
        let transform = if by != Point::ZERO {
            Mat4::translation(by.x, by.y, 0.0)
                * Mat4::scale_around(scale, scale, whole.rect.center())
        } else if (scale - 1.0).abs() > 1e-6 {
            Mat4::scale_around(scale, scale, whole.rect.center())
        } else {
            Mat4::IDENTITY
        };
        self.write_part(id, whole, true, transform);
        for &(node, part) in &frame.parts {
            let own = part.corner == Corner::Own;
            let shape = frame.part(&now, part);
            self.write_part(node, shape, !own, shape.transform);
        }
        if let Some((node, place)) = frame.hits {
            // Said in the coordinates that the group has now: it is scaled around its middle.
            let seen = |(through, _)| place.values().seen(self.camera(through, t));
            let goal = frame.through.map_or(place, |f| Geometry::of(seen(f)));
            let ([x, y, w, h], [l, t, r, b]) = (goal.outer, goal.inset);
            let [cx, cy, cw, ch] = now.outer;
            let (cx, cy) = (cx + cw * 0.5, cy + ch * 0.5);
            let at = |v: f64, around: f64| (around + (v - around) / now.scale.max(1e-6)) as f32;
            let (left, top) = (at(x + l, cx), at(y + t, cy));
            let (right, bottom) = (at(x + w - r, cx), at(y + h - b, cy));
            let place = Rect::new(left, top, right - left, bottom - top);
            self.set_hit_place(node, Some(place));
        }
        self.motion.frames.insert(id, frame);
    }

    fn write_part(&mut self, id: SceneNodeId, shape: PartShape, shaped: bool, transform: Mat4) {
        let Some(node) = self.get(id) else { return };
        let line = shape.line.filter(|line| {
            matches!(node.kind, SceneNodeKind::HaloOutline { thickness, .. } if thickness != *line)
        });
        let same = node.local_rect == shape.rect
            && (!shaped || node.clip == shape.clip)
            && line.is_none()
            && node.transform == transform;
        if same {
            return;
        }
        if let Some(n) = self.get_mut(id) {
            // The cut that was equal to it stays so.
            if n.clip_rect == Some(n.local_rect) {
                n.clip_rect = Some(shape.rect);
            }
            n.local_rect = shape.rect;
            if shaped {
                n.clip = shape.clip;
            }
            n.transform = transform;
            if let (Some(line), SceneNodeKind::HaloOutline { thickness, .. }) = (line, &mut n.kind)
            {
                *thickness = line;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use poise_math::LinearRgba;

    const HOW: Transition = Transition::Spring(SpringConfig {
        stiffness: 420.0,
        damping: 40.987_803_063_838_39,
        epsilon: 0.05,
    });

    struct Window {
        scene: SceneGraph,
        group: SceneNodeId,
        content: SceneNodeId,
        ring: SceneNodeId,
    }

    /// A window with a border of 4 and corners of 12 on screen, at `zoom` in `place`.
    fn at(place: Rect, zoom: f32) -> Geometry {
        let outer = place.scaled(1.0 / zoom);
        let content = outer.inset(4.0 / zoom);
        Geometry {
            ring: 4.0,
            radius: 12.0,
            ..Geometry::new(outer, content, zoom, Point::ZERO, outer.center())
        }
    }

    impl Window {
        fn new(to: Geometry) -> Self {
            let mut scene = SceneGraph::new();
            let kind = SceneNodeKind::Group {
                offscreen_required: false,
            };
            let group = scene.add_node(scene.root, kind.clone(), Rect::ZERO);
            let content = scene.add_node(group, kind, Rect::ZERO);
            let ring = SceneNodeKind::HaloOutline {
                color: LinearRgba::BLACK,
                thickness: 0.0,
                rim_highlight: 0.0,
                heavy: None,
            };
            let ring = scene.add_node(group, ring, Rect::ZERO);
            scene.move_frame(group, to, None, 2.0, Transition::Jump);
            let mut part = Part::new(Hold::Inner, Corner::Inner(0.0));
            scene.set_part(group, content, part);
            part = Part::new(Hold::Ring, Corner::Ring(0.0));
            part.ring = true;
            scene.set_part(group, ring, part);
            scene.show_frame(group);
            Self {
                scene,
                group,
                content,
                ring,
            }
        }

        /// The outer edge, the content, and the width of the ring and its corner, as drawn.
        fn drawn(&self) -> (Rect, Rect, f32, f32) {
            let ring = self.scene.get(self.ring).expect("ring");
            let scale = self.scene.frame(self.group).expect("frame").scale as f32;
            let SceneNodeKind::HaloOutline { thickness, .. } = ring.kind else {
                panic!("a ring");
            };
            (
                self.scene.world_bounds(self.group).expect("group"),
                self.scene.world_bounds(self.content).expect("content"),
                thickness * scale,
                ring.clip.map_or(0.0, |clip| clip.radius) * scale,
            )
        }
    }

    /// The wheel zooms a window in and out, faster than it gets there: its edge, border and
    /// corners stand still on screen, and its content has the size that fits its scale.
    #[test]
    fn a_zoom_in_its_place_moves_nothing_but_the_scale() {
        let place = Rect::new(100.0, 50.0, 1000.0, 700.0);
        let mut w = Window::new(at(place, 1.0));
        let content = place.inset(4.0);
        for zoom in [0.8, 0.5, 0.25, 0.6, 1.0, 1.7, 3.0, 2.0, 1.0] {
            w.scene.move_frame(w.group, at(place, zoom), None, 2.0, HOW);
            for _ in 0..3 {
                w.scene.tick_f64(1.0 / 60.0);
                let (outer, inner, ring, corner) = w.drawn();
                assert!(outer.approx_eq(place, 0.01), "{zoom}: {outer:?}");
                assert!(inner.approx_eq(content, 0.01), "{zoom}: {inner:?}");
                assert!((ring - 4.0).abs() < 1e-3 && (corner - 12.0).abs() < 1e-3);
                let laid_out = w.scene.get(w.content).expect("content").local_rect;
                let scale = w.scene.frame(w.group).expect("frame").scale as f32;
                assert!(
                    (laid_out.w * scale - content.w).abs() < 0.01,
                    "{laid_out:?}"
                );
            }
        }
        while w.scene.tick_f64(1.0 / 60.0) {}
        assert_eq!(w.scene.get(w.group).expect("group").local_rect, place);
        assert_eq!(
            w.scene.get(w.group).expect("group").transform,
            Mat4::IDENTITY
        );
    }

    /// The point that the pointer took hold of stays under it while the window shrinks.
    #[test]
    fn a_carried_window_shrinks_to_the_pointer() {
        let place = Rect::new(100.0, 50.0, 1000.0, 700.0);
        let mut w = Window::new(at(place, 1.0));
        let grip = Point::new(900.0, 80.0);
        for step in 0..40 {
            let by = Point::new(step as f32 * 13.0, step as f32 * 7.0);
            let to = Geometry {
                radius: 5.0,
                ..Geometry::new(place, place.inset(4.0), 0.4, by, grip)
            };
            let now = Point::new(grip.x + by.x, grip.y + by.y);
            w.scene
                .carry_frame(w.group, to, now, 2.0, HOW, 16 * step as u64);
            w.scene.tick_f64(0.016);
            let (outer, ..) = w.drawn();
            let u = (now.x - outer.x) / outer.w;
            let v = (now.y - outer.y) / outer.h;
            assert!((u - 0.8).abs() < 1e-3 && (v - 30.0 / 700.0).abs() < 1e-3);
        }
        // Let go, it goes on as fast as it was carried.
        let before = w.drawn().0;
        w.scene.move_frame(w.group, at(place, 1.0), None, 2.0, HOW);
        w.scene.tick_f64(0.001);
        let (dx, dy) = (w.drawn().0.x - before.x, w.drawn().0.y - before.y);
        assert!(dx > 0.4 && dy > 0.2, "{dx} {dy}");
    }

    /// It flies into a picture that itself moves, and is in its place once its own way is over.
    #[test]
    fn a_window_arrives_in_a_place_that_moves() {
        let place = Rect::new(100.0, 50.0, 1000.0, 700.0);
        let mut w = Window::new(at(place, 1.0));
        let space = SceneNodeKind::Group {
            offscreen_required: false,
        };
        let space = w.scene.add_node(w.scene.root, space, Rect::ZERO);
        let view = |x: f32| crate::NodeView {
            offset: Point::new(x, 0.0),
            scale: 0.3,
            opacity: 1.0,
        };
        w.scene
            .move_view(space, view(0.0), Point::ZERO, Transition::Jump, 0);
        let goal = at(Rect::new(500.0, 500.0, 800.0, 600.0), 1.0);
        for i in 0..60 {
            let x = i as f32 * 30.0;
            w.scene
                .move_view(space, view(x), Point::ZERO, Transition::Follow, 0);
            w.scene.move_frame(w.group, goal, Some(space), 2.0, HOW);
            w.scene.tick_f64(1.0 / 60.0);
        }
        assert!(!w.scene.frame_moves(w.group), "it is there");
        let before = w.drawn();
        assert!(
            before
                .0
                .approx_eq(Rect::new(1920.0, 150.0, 240.0, 180.0), 0.01)
        );
        w.scene.reparent_frame(w.group, space);
        assert!(
            w.scene
                .world_bounds(w.group)
                .unwrap()
                .approx_eq(before.0, 0.01)
        );
        assert!(!w.scene.frame_moves(w.group));
    }

    /// Taken out of a flight to a picture that itself moves, it goes on as fast as it was seen to.
    #[test]
    fn a_window_that_leaves_its_flight_keeps_its_speed() {
        let place = Rect::new(100.0, 50.0, 1000.0, 700.0);
        let mut w = Window::new(at(place, 1.0));
        let space = SceneNodeKind::Group {
            offscreen_required: false,
        };
        let space = w.scene.add_node(w.scene.root, space, Rect::ZERO);
        let view = |x: f32| crate::NodeView {
            offset: Point::new(x, 0.0),
            scale: 0.3,
            opacity: 1.0,
        };
        let scene = &mut w.scene;
        scene.move_view(space, view(0.0), Point::ZERO, Transition::Jump, 0);
        scene.move_view(space, view(3000.0), Point::ZERO, HOW, 0);
        let goal = at(Rect::new(500.0, 500.0, 800.0, 600.0), 1.0);
        scene.move_frame(w.group, goal, Some(space), 2.0, HOW);
        for _ in 0..5 {
            scene.tick_f64(1.0 / 60.0);
        }
        let x = |scene: &SceneGraph| scene.frame(w.group).expect("frame").outer[0];
        let start = x(scene);
        scene.tick_f64(1e-3);
        let speed = x(scene) - start;
        assert!(speed > 5.0, "{speed}");
        let start = x(scene);
        scene.reparent_frame(w.group, scene.root);
        assert!((x(scene) - start).abs() < 1e-6);
        scene.tick_f64(1e-3);
        let next = x(scene) - start;
        assert!((next / speed - 1.0).abs() < 0.05, "{speed} and then {next}");
    }

    /// To fullscreen, turned round on the way: the ring, the corners and what is around the window
    /// have come as far as its edge in every frame.
    #[test]
    fn the_ring_and_corners_go_as_far_as_the_edge() {
        let (small, all) = (
            Rect::new(300.0, 100.0, 400.0, 300.0),
            Rect::new(0.0, 0.0, 1600.0, 900.0),
        );
        let normal = at(small, 1.0);
        let full = Geometry {
            parts: 0.0,
            ..Geometry::new(all, all, 1.0, Point::ZERO, all.center())
        };
        let mut w = Window::new(normal);
        for (goal, frames) in [(full, 5), (normal, 3), (full, 4), (normal, 90)] {
            w.scene.move_frame(w.group, goal, None, 2.0, HOW);
            for _ in 0..frames {
                w.scene.tick_f64(1.0 / 60.0);
                let now = w.scene.frame(w.group).expect("frame");
                let shown = 1.0 - (now.outer[2] - 400.0) / 1200.0;
                let near = |a: f64, b: f64| assert!((a - b).abs() < 1e-6, "{now:?}");
                near(now.parts, shown);
                near(now.ring, 4.0 * shown);
                near(now.radius, 12.0 * shown);
                near(now.outer[0], 300.0 * shown);
                let (_, _, ring, corner) = w.drawn();
                assert!((f64::from(ring) - now.ring).abs() < 1e-3);
                assert!((f64::from(corner) - now.radius).abs() < 1e-2);
            }
        }
        assert_eq!(w.scene.frame(w.group), Some(normal));
    }

    /// The title is what the content leaves above it inside of the ring, and is as high on screen
    /// at any zoom.
    #[test]
    fn the_title_is_a_part_of_the_place() {
        let outer = Rect::new(100.0, 50.0, 400.0, 240.0);
        for zoom in [0.5, 1.0, 2.0] {
            let laid_out = outer.scaled(1.0 / zoom);
            let mut content = laid_out.inset(2.0 / zoom);
            let mut g = Geometry {
                ring: 2.0,
                pixel: 1.0,
                ..Geometry::new(laid_out, content, zoom, Point::ZERO, laid_out.center())
            };
            assert_eq!(g.title(), (396.0, 0.0));
            content.y += 32.0 / zoom;
            content.h -= 32.0 / zoom;
            g.inset = Geometry::new(laid_out, content, zoom, Point::ZERO, Point::ZERO).inset;
            assert_eq!(g.title(), (396.0, 32.0));
            assert_eq!(g.past(Hold::Inner), [32.0 / zoom, 0.0]);
            assert_eq!(g.past(Hold::Outer), [0.0; 2]);

            // What goes by its lower edge is as far from that on screen, also while it is lower.
            let low = Geometry {
                inset: [2.0, 12.0, 2.0, 2.0],
                ..g
            };
            for g in [g, low] {
                let edges = g.edges(Hold::TitleRight);
                let end = [outer.right() - 2.0, outer.y + g.inset[1] as f32];
                for (i, middle) in [outer.center().x, outer.center().y].into_iter().enumerate() {
                    let drawn = middle + (edges[i] as f32 - middle) * zoom;
                    assert!((drawn - end[i]).abs() < 1e-3, "{zoom}: {edges:?}");
                }
            }
        }
    }
}
