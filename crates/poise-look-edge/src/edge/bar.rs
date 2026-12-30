//! The title bar of a floating window, and the strip around a floating window that resizes it.
//!
//! The bar is a part of the window's geometry ([`Hold::Title`]): its height comes, goes and glides
//! with the window. The title and the buttons go by its lower edge, and are cut off above it: they
//! and the bar are one strip that slides out from under the upper edge of the window, and back.
//! What is on it is measured in the pixels of the title, so a window that is shown zoomed has a
//! bar as high as the others.

use poise_desktop::{FrameKind, Part, PartKind, PartSet, Placement, ResizeEdge, frame_tag};
use poise_math::{LinearRgba, Point, Rect};
use poise_scene::{Corner, HitTag, Hold, SceneGraph, SceneNodeId, SceneNodeKind, TextFont};
use poise_shell::Edges;
use poise_types::{TabStyle, TitleAlign, TitleClass};

use super::brush::{Brush, Draw, How, Place, wider};
use super::fade::Fade;
use super::palette::{Palette, fill};
use super::strips::PILL_PAD;
use super::{PILL_RADIUS, STATE_MS, STRIP_INSET, bar_height};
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
    /// The parts `has` of a bar `w` wide and `h` high, in its pixels. The drawing and the hits
    /// both ask this.
    fn of(has: PartSet, (w, h): (f32, f32)) -> Self {
        let count =
            [PartKind::Maximise, PartKind::Close].map(|p| f32::from(u8::from(has.contains(p))));
        let count = count[0] + count[1];
        // A narrow window keeps room to be taken by.
        let button = BUTTON_W.max(h).min(w * 0.6 / count.max(1.0));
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

    fn at(&self, x: f32) -> Part {
        let on = |r: Option<Rect>| r.is_some_and(|r| x >= r.x && x < r.right());
        if on(self.close) {
            Part::Close
        } else if on(self.maximise) {
            Part::Maximise
        } else {
            Part::Title
        }
    }
}

/// The edge or corner of a window that is at `p`, which is on the strip around it. `px` is the
/// length of a pixel of its title.
fn edge_at(p: Point, (w, h): (f32, f32), px: f32) -> ResizeEdge {
    let near = |at: f32, len: f32| {
        let zone = (GRIP_CORNER * px).min(len / 3.0);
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
    /// The group that the title and the buttons are in. It is cut to the bar.
    strip: Option<SceneNodeId>,
    text: Option<SceneNodeId>,
    maximise: Button,
    close: Button,
    has: PartSet,
    /// What is drawn on it. One that goes keeps what it had until it is gone.
    drawn: Option<Drawn>,
    /// The height it goes to, in its pixels, and how long such a pixel is.
    high: f32,
    px: f32,
    /// It is not as wide or as high as where it goes, so what is on it is not in its place yet.
    glides: bool,
}

/// What a bar shows beside its title.
#[derive(Debug, Clone, Copy)]
struct Drawn {
    parts: PartSet,
    maximised: bool,
    /// How far a title in the middle is moved to be on whole pixels where the bar goes. It is the
    /// same on the way there, so that the title does not tremble while the width changes.
    nudge: f32,
}

impl Bar {
    /// As `EdgeWindow::changes`.
    pub(super) fn changes(&self) -> bool {
        self.glides || !self.maximise.fill.done() || !self.close.fill.done()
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
    ) -> Option<Part> {
        let r = scene.get(node)?.local_rect;
        if self.back == Some(node) {
            Some(Parts::of(self.has, (r.w / self.px, self.high)).at(local.x / self.px))
        } else if self.grip == Some(node) && self.has.contains(PartKind::Edge) {
            Some(Part::Edge(edge_at(local, (r.w, r.h), self.px)))
        } else {
            None
        }
    }

    /// All that is drawn of it. The title and the buttons are in the last one.
    pub(super) fn nodes(&self) -> impl Iterator<Item = SceneNodeId> {
        [self.back, self.line, self.strip].into_iter().flatten()
    }

    fn remove_bar(&mut self, scene: &mut SceneGraph) {
        self.drawn = None;
        for slot in [&mut self.back, &mut self.line, &mut self.text] {
            remove_aux_node(scene, slot);
        }
        for button in [&mut self.maximise, &mut self.close] {
            button.remove(scene);
        }
        remove_aux_node(scene, &mut self.strip);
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
        let Some(frame) = scene.frame(at.group) else {
            return;
        };
        let px = frame.title_pixel() as f32;
        bar.has = p.frame.parts;
        bar.high = bar_height(&self.config);
        bar.px = px;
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
                GRIP * px
            } else {
                0.0
            };
            let grip = Draw::solid(none, wider(reach), -2).put(
                scene,
                at.group,
                &mut bar.grip,
                at.visible,
                How::With(Hold::Outer),
            );
            set_tag(scene, grip, tag);
        } else {
            remove_aux_node(scene, &mut bar.grip);
        }

        // One that goes is drawn until the content has its room.
        let (w, drawn) = frame.title();
        let has = bar.has.contains(PartKind::Title) || bar.back.is_some();
        // A tile has a title too, but on a tab: only these have it on a bar.
        let barred = matches!(
            p.frame.kind,
            FrameKind::Floating | FrameKind::Dialog | FrameKind::Maximised
        );
        let stays = bar.drawn.is_none() || barred;
        let mut on_it = bar.drawn.filter(|_| !barred).unwrap_or(Drawn {
            parts: bar.has,
            maximised: p.frame.kind == FrameKind::Maximised,
            nudge: 0.0,
        });
        let goal = scene.frame_goal(at.group).unwrap_or(frame);
        bar.glides =
            has && (goal.title(), goal.title_pixel()) != (frame.title(), frame.title_pixel());
        // One that comes is there from the first frame that has room for it.
        if !has || drawn.max(goal.title().1) < 0.01 || at.parts <= 0.001 {
            bar.remove_bar(scene);
            return;
        }
        let high = bar.high;
        let palette = self.palette();
        let inks = self.bar_inks(p, &palette);
        let mut under = Under {
            scene,
            window: at.group,
            group: at.group,
            visible: at.visible,
            opacity: at.parts,
        };
        let back = Draw::solid(inks.back, wider(0.0), 1).corner(Corner::Inner(0.0));
        let id = under.put(back, &mut bar.back, Hold::Title);
        set_tag(under.scene, id, tag);
        let cut = Rect::new(0.0, -1.0, 0.0, 1.0);
        let (line, strength) = inks.line;
        let line = Draw::solid(line, cut, 1).opacity(strength);
        under.put(line, &mut bar.line, Hold::TitleLine);

        // What is on it goes with its lower edge, as large as it is at rest, and is cut off above
        // the bar. From that edge at the left, in the middle and at the right.
        under.group = under.strip(&mut bar.strip, bar.glides || drawn < high - 0.01);
        let from = |x: f32, r: Rect| r.translate(-x, -high);
        let parts = Parts::of(on_it.parts, (w, high));

        // The title stands in the middle of the window, unless the buttons are in its way.
        let weight = if p.in_focus || p.urgent { 600 } else { 400 };
        let font = TextFont::default().with_weight(weight);
        let room = room_of(parts.title);
        let width = (brush.text_width(&p.frame.label, &font, brush.text_px) + 1.0).min(room.w);
        let align = self.config.edge.title_align.unwrap_or(TitleAlign::Center);
        let (x, hold, at) = match align {
            TitleAlign::Left => (room.x, Hold::TitleLeft, 0.0),
            TitleAlign::Center => {
                let x = |w: f32, room: Rect| {
                    let x = (w - width) * 0.5;
                    x.min(room.right() - width).max(room.x)
                };
                if stays {
                    let w = goal.title().0;
                    let there = x(w, room_of(Parts::of(on_it.parts, (w, high)).title));
                    on_it.nudge = there.floor() - there;
                }
                (x(w, room) + on_it.nudge, Hold::TitleMiddle, w * 0.5)
            }
            TitleAlign::Right => (room.right() - width, Hold::TitleRight, w),
        };
        bar.drawn = Some(on_it);
        let label = Rect::new(x, 0.0, (room.right() - x).max(0.0), high);
        let words = Brush {
            text_px: brush.text_px * px,
            title: brush.title.clone(),
            ..*brush
        };
        let text = (words.label(
            &p.frame.label,
            inks.text.to_linear(),
            weight,
            from(at, label),
            2,
        ))
        .naming(Some(p.window));
        if label.w >= 8.0 {
            under.put(text, &mut bar.text, hold);
        } else {
            remove_aux_node(under.scene, &mut bar.text);
        }

        for (part, at, button) in [
            (Part::Maximise, parts.maximise, &mut bar.maximise),
            (Part::Close, parts.close, &mut bar.close),
        ] {
            let Some(at) = at else {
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
            let pill = at.inset(STRIP_INSET);
            let radius = PILL_RADIUS.min(pill.h * 0.5).min(pill.w * 0.5) * px;
            let shade = fill(
                ink,
                if closes { 0.18 } else { palette.tone.active } * on,
                inks.seen,
            );
            let pill = Draw::solid(shade, from(w, pill), 1).round(radius);
            under.put(pill, &mut button.pill, Hold::TitleRight);
            let pen = Pen {
                ink: ink.to_linear(),
                px,
                center: at.center(),
                from: Point::new(w, high),
            };
            let signs = if closes {
                pen.cross()
            } else if on_it.maximised {
                pen.two_squares()
            } else {
                pen.square()
            };
            for (draw, slot) in signs.into_iter().zip(&mut button.sign) {
                match draw {
                    Some(draw) => {
                        under.put(draw, slot, Hold::TitleRight);
                    }
                    None => remove_aux_node(under.scene, slot),
                }
            }
        }
    }
}

/// The room for the text of a title.
fn room_of(title: Rect) -> Rect {
    let pad = (PILL_PAD + STRIP_INSET).min(title.w * 0.2);
    let w = (title.w - 2.0 * pad).max(0.0);
    Rect::new(title.x + pad, title.y, w, title.h)
}

/// Where the pieces of a bar go.
struct Under<'a> {
    scene: &'a mut SceneGraph,
    window: SceneNodeId,
    /// The group in the window that they are put in.
    group: SceneNodeId,
    visible: bool,
    opacity: f32,
}

impl Under<'_> {
    fn put(&mut self, draw: Draw, slot: &mut Option<SceneNodeId>, hold: Hold) -> SceneNodeId {
        let (group, how) = (self.group, How::Within(self.window, hold));
        draw.faded(self.opacity)
            .put(self.scene, group, slot, self.visible, how)
    }

    /// The group for what is on the bar, `cut` to the bar while that has not its height. At rest
    /// nothing sticks out, and a window that is dragged has one thing less to move.
    fn strip(&mut self, slot: &mut Option<SceneNodeId>, cut: bool) -> SceneNodeId {
        let kind = SceneNodeKind::Group {
            offscreen_required: false,
        };
        let how = How::With(Hold::Title);
        let id =
            Draw::new(kind, wider(0.0), 2).put(self.scene, self.window, slot, self.visible, how);
        let cut = self.scene.get(id).and_then(|n| cut.then_some(n.local_rect));
        if self.scene.get(id).is_some_and(|n| n.clip_rect != cut)
            && let Some(n) = self.scene.get_mut(id)
        {
            n.clip_rect = cut;
        }
        id
    }
}

fn set_tag(scene: &mut SceneGraph, id: SceneNodeId, tag: HitTag) {
    if scene.get(id).is_some_and(|n| n.hit != tag)
        && let Some(n) = scene.get_mut(id)
    {
        n.hit = tag;
    }
}

/// What draws the sign on a button.
struct Pen {
    ink: LinearRgba,
    /// The length of a pixel of the title: lines are as thick on any window.
    px: f32,
    /// The middle of the sign, on the bar.
    center: Point,
    /// What its places are counted from.
    from: Point,
}

type Sign = [Option<Draw>; 3];

impl Pen {
    /// The place of a square of `side`, moved from the middle, on whole pixels: those of the end
    /// of the bar, which has no whole place itself while the window glides.
    fn square_at(&self, side: f32, (dx, dy): (f32, f32)) -> Rect {
        let c = self.center;
        let (x, y) = (c.x - side * 0.5 + dx, c.y - side * 0.5 + dy);
        let whole = |at: f32, from: f32| from + (at - from + 0.5).floor();
        let (x, y) = (whole(x, self.from.x), whole(y, self.from.y));
        Rect::new(x, y, side, side)
    }

    fn at(&self, r: Rect) -> Rect {
        r.translate(-self.from.x, -self.from.y)
    }

    fn outline(&self, r: Rect) -> Option<Draw> {
        Some(Draw::outline(self.ink, self.px, self.at(r), 2).round(1.5 * self.px))
    }

    fn square(&self) -> Sign {
        [self.outline(self.square_at(SIGN, (0.0, 0.0))), None, None]
    }

    /// The window at its own size, before the one that filled the screen.
    fn two_squares(&self) -> Sign {
        let r = self.square_at(SIGN - 2.0, (-1.0, 1.0));
        let top = Rect::new(r.x + 2.0, r.y - 2.0, r.w, 1.0);
        let right = Rect::new(top.right() - 1.0, top.y, 1.0, r.h);
        let line = |r| Some(Draw::solid(self.ink, self.at(r), 2));
        [self.outline(r), line(top), line(right)]
    }

    fn cross(&self) -> Sign {
        // Slanted lines look thinner than straight ones.
        let (long, thick, c) = (SIGN * 1.35, 1.3, self.center);
        let rect = Rect::new(c.x - long * 0.5, c.y - thick * 0.5, long, thick);
        let line = Draw::solid(self.ink, self.at(rect), 2).round(thick * 0.5 * self.px);
        let turned = std::f32::consts::FRAC_PI_4;
        [
            Some(line.clone().turned(turned)),
            Some(line.turned(-turned)),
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
        for (w, h) in [(800.0, 32.0), (300.0, 24.0), (1600.0, 40.0)] {
            let parts = Parts::of(ALL, (w, h));
            for button in [parts.maximise, parts.close] {
                let button = button.expect("both buttons");
                assert!(button.w >= BUTTON_W && button.h == h);
            }
            assert_eq!(parts.close.map(Rect::right), Some(w));
        }
        let narrow = Parts::of(ALL, (60.0, 32.0));
        assert!(narrow.title.w >= 23.9);
        // Every point is one part, and the drawing has the same rects.
        for x in 0..60 {
            let rect = match narrow.at(x as f32) {
                Part::Close => narrow.close.expect("close"),
                Part::Maximise => narrow.maximise.expect("maximise"),
                _ => narrow.title,
            };
            assert!(rect.contains(Point::new(x as f32, 10.0)), "{rect:?} at {x}");
        }
    }

    #[test]
    fn a_dialog_has_no_maximise_button() {
        let has = PartSet::EMPTY.with(PartKind::Title).with(PartKind::Close);
        let parts = Parts::of(has, (400.0, 32.0));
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
}
