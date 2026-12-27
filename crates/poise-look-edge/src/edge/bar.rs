//! The title bar of a floating window, and the strip around a floating window that resizes it.
//!
//! Everything is measured in `scale`, the length of one pixel of the screen in the window's own
//! coordinates: a window that is shown zoomed has a bar as high as the others.

use poise_desktop::{FrameKind, Part, PartKind, PartSet, Placement, ResizeEdge, frame_tag};
use poise_math::{Corners, LinearRgba, Mat4, Point, Rect, SpringConfig};
use poise_scene::{HitTag, SceneGraph, SceneNodeId, TextFont};
use poise_shell::Edges;
use poise_types::{TabStyle, TitleAlign, TitleClass};

use super::brush::{Brush, Draw, Place};
use super::fade::Fade;
use super::palette::{Palette, fill};
use super::strips::PILL_PAD;
use super::{PILL_RADIUS, STATE_MS, STRIP_INSET};
use crate::SceneReconciler;
use crate::reconciler::remove_aux_node;

/// How wide a button is at least. It is as high as the bar.
const BUTTON_W: f32 = 28.0;
/// Size of the signs on the buttons.
const SIGN: f32 = 9.0;
/// How far outside its border a floating window can be taken by its edge.
const GRIP: f32 = 6.0;
/// How far from a corner an edge resizes both ways.
const GRIP_CORNER: f32 = 18.0;

/// Where the parts of a bar are, from its top-left corner.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Parts {
    title: Rect,
    maximise: Option<Rect>,
    close: Option<Rect>,
}

impl Parts {
    /// The parts `has` of a bar `w` wide and `h` high. The drawing and the hits both ask this.
    fn of(has: PartSet, (w, h): (f32, f32), scale: f32) -> Self {
        let count =
            [PartKind::Maximise, PartKind::Close].map(|p| f32::from(u8::from(has.contains(p))));
        let count = count[0] + count[1];
        // A narrow window keeps room to be taken by.
        let button = (BUTTON_W * scale).max(h).min(w * 0.6 / count.max(1.0));
        let mut right = w;
        let mut take = |part| {
            has.contains(part).then(|| {
                right -= button;
                Rect::new(right, 0.0, button, h)
            })
        };
        let close = take(PartKind::Close);
        let maximise = take(PartKind::Maximise);
        Self {
            title: Rect::new(0.0, 0.0, right, h),
            maximise,
            close,
        }
    }

    fn at(&self, p: Point) -> (Part, Rect) {
        let on = |r: Option<Rect>| r.filter(|r| p.x >= r.x && p.x < r.right());
        match (on(self.close), on(self.maximise)) {
            (Some(r), _) => (Part::Close, r),
            (_, Some(r)) => (Part::Maximise, r),
            _ => (Part::Title, self.title),
        }
    }
}

/// The edge or corner of a window `size` large that is at `p`, which is on the strip around it.
fn edge_at(p: Point, (w, h): (f32, f32), scale: f32) -> ResizeEdge {
    let near = |at: f32, len: f32| {
        let zone = (GRIP_CORNER * scale).min(len / 3.0);
        (at < zone, at > len - zone)
    };
    let ((left, right), (top, bottom)) = (near(p.x, w), near(p.y, h));
    match (left, right, top, bottom) {
        (true, _, true, _) => ResizeEdge::TopLeft,
        (_, true, true, _) => ResizeEdge::TopRight,
        (true, _, _, true) => ResizeEdge::BottomLeft,
        (_, true, _, true) => ResizeEdge::BottomRight,
        _ => {
            // The one it is nearest to.
            let sides = [
                (p.x, ResizeEdge::Left),
                (w - p.x, ResizeEdge::Right),
                (p.y, ResizeEdge::Top),
                (h - p.y, ResizeEdge::Bottom),
            ];
            let nearest = sides.into_iter().min_by(|a, b| a.0.total_cmp(&b.0));
            nearest.map_or(ResizeEdge::Bottom, |(_, edge)| edge)
        }
    }
}

/// A button as drawn: the pill below the pointer, and the lines of its sign.
#[derive(Debug, Clone)]
struct Button {
    fill: Fade<f32>,
    pill: Option<SceneNodeId>,
    sign: [Option<SceneNodeId>; 3],
}

impl Default for Button {
    fn default() -> Self {
        Self {
            fill: Fade::at(0.0, STATE_MS),
            pill: None,
            sign: [None; 3],
        }
    }
}

/// The bar of one window as drawn, and the strip around the window.
#[derive(Debug, Clone, Default)]
pub(super) struct Bar {
    grip: Option<SceneNodeId>,
    back: Option<SceneNodeId>,
    line: Option<SceneNodeId>,
    text: Option<SceneNodeId>,
    maximise: Button,
    close: Button,
    has: PartSet,
    scale: f32,
}

impl Bar {
    pub(super) fn done(&self) -> bool {
        self.maximise.fill.done() && self.close.fill.done()
    }

    /// Head for what the pointer is on.
    pub(super) fn hover(&mut self, on: Option<Part>, ms: f32, animate: bool, now_ms: u64) {
        for (part, button) in [
            (Part::Maximise, &mut self.maximise),
            (Part::Close, &mut self.close),
        ] {
            let to = if on == Some(part) { 1.0 } else { 0.0 };
            button.fill.head_in(to, ms, animate, now_ms);
            button.fill.draw(now_ms);
        }
    }

    /// The part that is `local` in `node`, which is the bar or the strip around the window.
    pub(super) fn part_at(
        &self,
        scene: &SceneGraph,
        node: SceneNodeId,
        local: Point,
    ) -> Option<(Part, Rect)> {
        let rect = scene.get(node)?.local_rect;
        let size = (rect.w, rect.h);
        if self.back == Some(node) {
            Some(Parts::of(self.has, size, self.scale).at(local))
        } else if self.grip == Some(node) && self.has.contains(PartKind::Edge) {
            Some((Part::Edge(edge_at(local, size, self.scale)), rect))
        } else {
            None
        }
    }

    fn remove_bar(&mut self, scene: &mut SceneGraph) {
        for slot in [&mut self.back, &mut self.line, &mut self.text] {
            remove_aux_node(scene, slot);
        }
        for button in [&mut self.maximise, &mut self.close] {
            button.remove(scene);
        }
    }
}

impl Button {
    fn remove(&mut self, scene: &mut SceneGraph) {
        remove_aux_node(scene, &mut self.pill);
        for slot in &mut self.sign {
            remove_aux_node(scene, slot);
        }
    }
}

/// Where the title bar is between `outer` and its `content`, inside of the border, which is as
/// wide at the top as on the left. `None`: there is none.
pub(crate) fn bar_between(outer: Rect, content: Rect) -> Option<Rect> {
    let border = content.x - outer.x;
    let bar = Rect::new(
        content.x,
        outer.y + border,
        content.w,
        content.y - outer.y - border,
    );
    (bar.h > 0.5 && bar.w > 0.0).then_some(bar)
}

/// The colours of one bar.
struct Inks {
    back: LinearRgba,
    /// What `back` is, for a fill over it.
    seen: poise_math::Srgba,
    line: (LinearRgba, f32),
    text: poise_math::Srgba,
    danger: poise_math::Srgba,
}

impl SceneReconciler {
    fn bar_inks(&self, p: &Placement, palette: &Palette) -> Inks {
        let tone = palette.tone;
        let titles = &self.config.titles;
        if self.config.edge.settings.tabs == TabStyle::Solid {
            let titles = titles.unwrap_or_default();
            let colors = titles.colors(if p.urgent {
                TitleClass::Urgent
            } else if p.in_focus {
                TitleClass::Focused
            } else if p.resting_focus {
                TitleClass::FocusedInactive
            } else {
                TitleClass::Unfocused
            });
            return Inks {
                back: colors.background.to_linear(),
                seen: colors.background,
                line: (colors.border.to_linear(), 1.0),
                text: colors.text,
                danger: colors.text,
            };
        }
        let (line, strength) = palette.hairline;
        Inks {
            back: tone.glass.to_linear(),
            seen: tone.glass,
            line: (line, strength * 0.7),
            text: if p.urgent {
                tone.danger
            } else if p.in_focus {
                tone.ink
            } else {
                tone.ink_soft
            },
            danger: tone.danger,
        }
    }

    /// Draw the title bar of `p`, when it has one, and the strip that its edges are taken by.
    pub(super) fn draw_bar(
        &self,
        scene: &mut SceneGraph,
        p: &Placement,
        at: &Place,
        brush: &Brush<'_>,
        bar: &mut Bar,
        now_ms: u64,
    ) {
        let spring = at.animate.then_some(at.spring);
        let scale = at.scale;
        bar.has = p.frame.parts;
        bar.scale = scale;
        // What is covered takes no hits.
        let tag = if at.visible && p.shown != poise_desktop::Shown::Covered {
            HitTag::Shell(frame_tag(p.window))
        } else {
            HitTag::Inert
        };
        let states = &p.plan.states;
        if states.tiled == Edges::NONE && !states.fullscreen {
            // It draws nothing: the pointer finds it below everything else of the window, so that
            // nothing falls through the border.
            let none = LinearRgba::new(0.0, 0.0, 0.0, 0.0);
            let reach = if bar.has.contains(PartKind::Edge) {
                GRIP * scale
            } else {
                0.0
            };
            let grip = Draw::solid(none, at.outer.expand(reach), -2).put(
                scene,
                at.group,
                &mut bar.grip,
                at.visible,
                spring,
            );
            set_tag(scene, grip, tag);
        } else {
            remove_aux_node(scene, &mut bar.grip);
        }

        let Some(rect) = bar_between(at.outer, at.content).filter(|_| at.parts > 0.001) else {
            bar.remove_bar(scene);
            return;
        };
        let palette = self.palette();
        let inks = self.bar_inks(p, &palette);
        let fresh = bar.back.is_none();
        let moves = spring.filter(|_| !fresh);
        let inner = (at.radius - at.border_w).max(0.0);
        let round = (inner > 0.0).then(|| self.config.window_corner(inner).only(Corners::Top));
        let mut under = Under {
            scene,
            group: at.group,
            visible: at.visible,
            opacity: at.parts,
            spring: moves,
        };
        let back = Draw::solid(inks.back, rect, 1).clip(round);
        let id = under.put(back, &mut bar.back);
        set_tag(under.scene, id, tag);
        let cut = Rect::new(rect.x, rect.bottom() - scale, rect.w, scale);
        let (line, strength) = inks.line;
        under.put(Draw::solid(line, cut, 1).opacity(strength), &mut bar.line);

        let parts = Parts::of(bar.has, (rect.w, rect.h), scale);
        let place = |r: Rect| r.translate(rect.x, rect.y);

        // The title stands in the middle of the window, unless the buttons are in its way.
        let weight = if p.in_focus || p.urgent { 600 } else { 400 };
        let font = TextFont::default().with_weight(weight);
        let title = place(parts.title);
        let pad = ((PILL_PAD + STRIP_INSET) * scale).min(title.w * 0.2);
        let room = Rect::new(
            title.x + pad,
            title.y,
            (title.w - 2.0 * pad).max(0.0),
            title.h,
        );
        let width = (brush.text_width(&p.frame.label, &font) + scale).min(room.w);
        let x = match self.config.edge.title_align.unwrap_or(TitleAlign::Center) {
            TitleAlign::Left => room.x,
            TitleAlign::Center => {
                let middle = rect.center().x - width * 0.5;
                middle.min(room.right() - width).max(room.x).floor()
            }
            TitleAlign::Right => room.right() - width,
        };
        let label = Rect::new(x, room.y, (room.right() - x).max(0.0), room.h);
        let text = brush
            .label(&p.frame.label, inks.text.to_linear(), weight, label, 2)
            .naming(Some(p.window));
        if label.w >= 8.0 * scale {
            under.put(text, &mut bar.text);
        } else {
            remove_aux_node(under.scene, &mut bar.text);
        }

        let small = SignSize { scale };
        for (part, at, button) in [
            (Part::Maximise, parts.maximise, &mut bar.maximise),
            (Part::Close, parts.close, &mut bar.close),
        ] {
            let Some(at) = at.map(place) else {
                button.remove(under.scene);
                continue;
            };
            let on = button.fill.now(now_ms);
            let closes = part == Part::Close;
            let ink = if closes {
                poise_math::Srgba::new(
                    super::lerp(inks.text.r, inks.danger.r, on),
                    super::lerp(inks.text.g, inks.danger.g, on),
                    super::lerp(inks.text.b, inks.danger.b, on),
                    1.0,
                )
            } else {
                inks.text
            };
            let pill = at.inset(STRIP_INSET * scale);
            let radius = (PILL_RADIUS * scale).min(pill.h * 0.5).min(pill.w * 0.5);
            let shade = fill(
                ink,
                if closes { 0.18 } else { palette.tone.active } * on,
                inks.seen,
            );
            under.put(Draw::solid(shade, pill, 1).round(radius), &mut button.pill);
            let ink = ink.to_linear();
            let center = at.center();
            let signs = if closes {
                small.cross(ink, center)
            } else if p.frame.kind == FrameKind::Maximised {
                small.two_squares(ink, center)
            } else {
                small.square(ink, center)
            };
            for (draw, slot) in signs.into_iter().zip(&mut button.sign) {
                match draw {
                    Some(draw) => {
                        under.put(draw, slot);
                    }
                    None => remove_aux_node(under.scene, slot),
                }
            }
        }
    }
}

/// Where the pieces of a bar go.
struct Under<'a> {
    scene: &'a mut SceneGraph,
    group: SceneNodeId,
    visible: bool,
    opacity: f32,
    spring: Option<SpringConfig>,
}

impl Under<'_> {
    fn put(&mut self, draw: Draw, slot: &mut Option<SceneNodeId>) -> SceneNodeId {
        draw.faded(self.opacity)
            .put(self.scene, self.group, slot, self.visible, self.spring)
    }
}

fn set_tag(scene: &mut SceneGraph, id: SceneNodeId, tag: HitTag) {
    if scene.get(id).is_some_and(|n| n.hit != tag)
        && let Some(n) = scene.get_mut(id)
    {
        n.hit = tag;
    }
}

/// The signs on the buttons.
struct SignSize {
    scale: f32,
}

impl SignSize {
    /// A square of `side` pixels, moved from `center`, on whole pixels.
    fn outline(&self, ink: LinearRgba, center: Point, side: f32, by: (f32, f32)) -> Draw {
        let s = self.scale;
        let on = |v: f32| (v / s).round() * s;
        let rect = Rect::new(
            on(center.x - side * 0.5 * s + by.0 * s),
            on(center.y - side * 0.5 * s + by.1 * s),
            side * s,
            side * s,
        );
        Draw::outline(ink, s, rect, 2).round(1.5 * s)
    }

    fn square(&self, ink: LinearRgba, center: Point) -> [Option<Draw>; 3] {
        [
            Some(self.outline(ink, center, SIGN, (0.0, 0.0))),
            None,
            None,
        ]
    }

    /// The window at its own size, before the one that filled the screen.
    fn two_squares(&self, ink: LinearRgba, center: Point) -> [Option<Draw>; 3] {
        let side = SIGN - 2.0;
        let front = self.outline(ink, center, side, (-1.0, 1.0));
        let r = front.rect();
        let (t, by) = (self.scale, 2.0 * self.scale);
        let top = Rect::new(r.x + by, r.y - by, r.w, t);
        let right = Rect::new(top.right() - t, top.y, t, r.h);
        [
            Some(front),
            Some(Draw::solid(ink, top, 2)),
            Some(Draw::solid(ink, right, 2)),
        ]
    }

    fn cross(&self, ink: LinearRgba, center: Point) -> [Option<Draw>; 3] {
        // Slanted lines look thinner than straight ones.
        let (long, thick) = (SIGN * 1.35 * self.scale, 1.3 * self.scale);
        let rect = Rect::new(center.x - long * 0.5, center.y - thick * 0.5, long, thick);
        let turned = |angle: f32| {
            let turn = Mat4::translation(center.x, center.y, 0.0)
                .mul_mat4(Mat4::rotation_z(angle))
                .mul_mat4(Mat4::translation(-center.x, -center.y, 0.0));
            Some(Draw::solid(ink, rect, 2).round(thick * 0.5).turned(turn))
        };
        [
            turned(std::f32::consts::FRAC_PI_4),
            turned(-std::f32::consts::FRAC_PI_4),
            None,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: PartSet = PartSet::EMPTY
        .with(PartKind::Title)
        .with(PartKind::Maximise)
        .with(PartKind::Close);

    #[test]
    fn buttons_are_wide_enough_and_leave_room_to_take_the_window_by() {
        for (w, h, scale) in [(800.0, 32.0, 1.0), (300.0, 24.0, 1.0), (1600.0, 64.0, 2.0)] {
            let parts = Parts::of(ALL, (w, h), scale);
            for button in [parts.maximise, parts.close] {
                let button = button.expect("both buttons");
                assert!(button.w >= BUTTON_W * scale && button.h == h);
            }
            assert_eq!(parts.close.map(Rect::right), Some(w));
        }
        let narrow = Parts::of(ALL, (60.0, 32.0), 1.0);
        assert!(narrow.title.w >= 23.9);
        // Every point is one part, and the drawing has the same rects.
        for x in 0..60 {
            let (part, rect) = narrow.at(Point::new(x as f32, 10.0));
            assert!(rect.contains(Point::new(x as f32, 10.0)), "{part:?} at {x}");
        }
    }

    #[test]
    fn a_dialog_has_no_maximise_button() {
        let has = PartSet::EMPTY.with(PartKind::Title).with(PartKind::Close);
        let parts = Parts::of(has, (400.0, 32.0), 1.0);
        assert_eq!(parts.maximise, None);
        assert_eq!(parts.title.w, 368.0);
    }

    #[test]
    fn corners_resize_both_ways_and_sides_one() {
        let at = |x, y| edge_at(Point::new(x, y), (400.0, 300.0), 1.0);
        assert_eq!(at(1.0, 1.0), ResizeEdge::TopLeft);
        assert_eq!(at(395.0, 2.0), ResizeEdge::TopRight);
        assert_eq!(at(2.0, 290.0), ResizeEdge::BottomLeft);
        assert_eq!(at(399.0, 299.0), ResizeEdge::BottomRight);
        assert_eq!(at(200.0, 1.0), ResizeEdge::Top);
        assert_eq!(at(1.0, 150.0), ResizeEdge::Left);
        assert_eq!(at(399.0, 150.0), ResizeEdge::Right);
        assert_eq!(at(200.0, 299.0), ResizeEdge::Bottom);
    }

    #[test]
    fn the_bar_is_what_the_frame_leaves_above_the_content() {
        let outer = Rect::new(10.0, 10.0, 304.0, 236.0);
        let content = Rect::new(12.0, 44.0, 300.0, 200.0);
        assert_eq!(
            bar_between(outer, content),
            Some(Rect::new(12.0, 12.0, 300.0, 32.0))
        );
        assert_eq!(bar_between(outer, outer.inset(2.0)), None);
    }
}
