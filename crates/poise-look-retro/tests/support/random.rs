//! Random desktops: whole pixels, no gaps, and each point hits what stands there.

use std::collections::BTreeMap;

use poise_desktop::{
    Badge, Desktop, FrameKind, Item, ItemKey, Motion, OpensAt, Part, PartKind, Placement,
    ResizeEdge, Side, View,
};
use poise_look_retro::{Input, OutputInfo, RetroLook, Target};
use poise_math::{Point, Rect};
use poise_scene::{BufferHandle, ResolvedNode, SceneGraph, SceneNodeKind, SurfaceId};
use poise_types::{OutputId, WindowId};

use crate::support::test_wm::TestWm;

/// Small and the same on every machine.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        (self.0 >> 33) % sides
    }

    fn between(&mut self, from: f32, to: f32) -> f32 {
        from + (to - from) * self.roll(10_000) as f32 / 10_000.0
    }

    fn one_in(&mut self, n: u64) -> bool {
        self.roll(n) == 0
    }
}

const SCALES: [f32; 8] = [1.0, 1.1, 1.25, 1.5, 1.6, 1.75, 2.0, 3.0];

struct Case {
    desktop: Desktop,
    output: OutputInfo,
}

fn case(dice: &mut Dice, look: &RetroLook) -> Case {
    let scale = SCALES[dice.roll(SCALES.len() as u64) as usize];
    // Beside another screen it can start on half a pixel of its own.
    let origin = Point::new(dice.roll(3000) as f32, dice.roll(900) as f32);
    let output = OutputInfo {
        id: OutputId(1),
        rect: Rect::new(origin.x, origin.y, 900.0, 600.0),
        scale,
    };
    let mut wm = TestWm::new(output.id, output.rect);
    for i in 0..1 + dice.roll(5) {
        let at = Point::new(dice.between(-60.0, 700.0), dice.between(-20.0, 500.0));
        let size = (dice.between(60.0, 420.0), dice.between(50.0, 330.0));
        let title = ["Notes", "A longer title that is cut", "", "Ünï — 2"][dice.roll(4) as usize];
        let w = wm.open(
            &format!("{title}{i}"),
            Rect::new(origin.x + at.x, origin.y + at.y, size.0, size.1),
        );
        if dice.one_in(6) {
            wm.toggle_maximise(w);
        }
        if dice.one_in(6) {
            wm.minimise(w);
        }
    }
    let metrics = look.metrics(scale);
    let mut desktop = wm.desktop(&metrics);
    for item in &mut desktop.items {
        let Item::Window(p) = item else { continue };
        p.urgent = dice.one_in(5);
        p.sticky = dice.one_in(5);
        p.resting_focus = dice.one_in(5);
        if dice.one_in(5) {
            let side = [Side::Left, Side::Right, Side::Top, Side::Bottom][dice.roll(4) as usize];
            p.opens_at = Some(OpensAt { side, serial: 1 });
        }
        if dice.one_in(4) {
            p.frame.style.badge = Some(Badge {
                text: "bot".into(),
                hue: 0.0,
                asks: dice.one_in(2),
            });
        }
        if dice.one_in(4) && p.frame.kind == FrameKind::Normal {
            p.frame.style.border_width = Some(dice.roll(7) as f32);
        }
        if dice.one_in(3) && p.frame.kind == FrameKind::Normal {
            p.frame.kind = [FrameKind::Bare, FrameKind::Plain][dice.roll(2) as usize];
        }
        if dice.one_in(4) {
            p.view = Some(View {
                offset: Point::new(dice.between(-50.0, 50.0), dice.between(-50.0, 50.0)),
                scale: dice.between(0.4, 1.6),
                opacity: 1.0,
                motion: Motion::Jump,
            });
            // Of what it is scaled by, some or all can be the zoom of its place.
            if dice.one_in(2) {
                p.zoom = p.view.map_or(1.0, |v| v.scale) * [1.0, 1.25][dice.roll(2) as usize];
            }
        }
        p.content = metrics.content_rect(p.frame.kind, &p.frame.style, p.outer, p.zoom);
    }
    if dice.one_in(3) {
        desktop.spaces[0].view.offset = Point::new(dice.between(-300.0, 300.0), 0.0);
    }
    Case { desktop, output }
}

/// A scene in which every window has drawn.
#[derive(Default)]
struct Stage {
    scene: SceneGraph,
    surfaces: BTreeMap<WindowId, SurfaceId>,
}

impl Stage {
    fn draw(&mut self, look: &mut RetroLook, case: &Case) -> u64 {
        for p in case.desktop.placements() {
            self.surfaces.entry(p.window).or_insert_with(|| {
                let surface = self.scene.surfaces.create_surface();
                let buffer = BufferHandle {
                    id: p.window.0,
                    width: 64,
                    height: 64,
                    opaque: true,
                    generation: 1,
                };
                self.scene
                    .surfaces
                    .commit_buffer(surface, Some(buffer), vec![]);
                surface
            });
        }
        let surfaces = &self.surfaces;
        let input = Input {
            desktop: &case.desktop,
            outputs: &[case.output],
            surface: &|w| surfaces.get(&w).copied(),
            menu: None,
            shell_menu: false,
        };
        look.scene(&input, &mut self.scene)
    }

    /// What is on the screen, without the names of the nodes.
    fn picture(&self) -> Vec<String> {
        let nodes = self.scene.collect_paint_order();
        let line = |n: &ResolvedNode| {
            let kind = match &n.kind {
                SceneNodeKind::SurfaceInstance { window, .. } => format!("{window:?}"),
                kind => format!("{kind:?}"),
            };
            format!("{:?} {} {:?} {kind}", n.world_bounds, n.opacity, n.hit)
        };
        nodes.iter().map(line).collect()
    }
}

/// Of a point: the topmost window there, from the desktop alone, and what of it is there.
fn expected(case: &Case, look: &RetroLook, at: (i32, i32)) -> Option<Target> {
    let OutputInfo { rect, scale, .. } = case.output;
    let shift = case.desktop.spaces[0].view.offset;
    let shift = ((shift.x * scale).round(), (shift.y * scale).round());
    for item in case.desktop.items.iter().rev() {
        let Item::Window(p) = item else { continue };
        let view = p.view.unwrap_or(View::REST);
        let middle = p.outer.center();
        // The pixel of an edge: left or upper ones belong to the rectangle, the others do not.
        let x = |v: f32| {
            let v = middle.x + (v - middle.x) * view.scale + view.offset.x;
            ((v - rect.x) * scale).round() as i32 + shift.0 as i32
        };
        let y = |v: f32| {
            let v = middle.y + (v - middle.y) * view.scale + view.offset.y;
            ((v - rect.y) * scale).round() as i32 + shift.1 as i32
        };
        let within = |r: Rect| {
            (x(r.x)..x(r.right())).contains(&at.0) && (y(r.y)..y(r.bottom())).contains(&at.1)
        };
        if !within(p.outer) {
            continue;
        }
        let key = ItemKey::Window(p.window);
        let part = |part| {
            Some(Target::Part {
                item: key,
                part,
                rect: Rect::ZERO,
            })
        };
        if p.shown == poise_desktop::Shown::Minimised {
            return part(Part::Icon);
        }
        if within(p.content) {
            return Some(Target::Client(p.window));
        }
        return in_frame(p, look, scale * view.scale / p.zoom, at, (&x, &y))
            .map_or_else(|| Some(Target::Decoration(key)), part);
    }
    None
}

/// The part of a frame at `at`. `None`: nothing that can be pressed.
fn in_frame(
    p: &Placement,
    look: &RetroLook,
    scale: f32,
    at: (i32, i32),
    (x, y): (&dyn Fn(f32) -> i32, &dyn Fn(f32) -> i32),
) -> Option<Part> {
    let (left, right) = (x(p.content.x), x(p.content.right()));
    let (top, bottom) = (y(p.outer.y), y(p.outer.bottom()));
    let border = left - x(p.outer.x);
    let line = (scale.round() as i32).max(1);
    let title = y(p.content.y) - top - border;
    let titled = !matches!(p.frame.kind, FrameKind::Bare | FrameKind::Plain) && title > 0;
    if titled
        && (left..right).contains(&at.0)
        && (top + border..y(p.content.y)).contains(&at.1)
        && title > line
    {
        let side = title - line;
        if at.1 >= top + border + side {
            // The line below the bar.
            return Some(Part::Title);
        }
        let (mut from, mut to) = (left, right);
        if to - from >= 2 * side {
            if at.0 < from + side {
                return Some(Part::Menu);
            }
            from += side + line;
        }
        for part in [Part::Maximise, Part::Minimise] {
            if to - from >= 2 * side {
                if (to - side..to).contains(&at.0) {
                    return Some(part);
                }
                to -= side + line;
            }
        }
        return Some(Part::Title);
    }
    if !p.frame.parts.contains(PartKind::Edge) {
        return None;
    }
    // A corner is as long as a frame and a title bar at this scale.
    let m = look.metrics(scale).frame(FrameKind::Normal);
    let corner = ((m.border + m.inner.top) * scale).round() as i32 - line;
    let k = corner.min((x(p.outer.right()) - x(p.outer.x)) / 2);
    let k = k.min((bottom - top) / 2);
    let (near_left, near_right) = (at.0 < x(p.outer.x) + k, at.0 >= x(p.outer.right()) - k);
    let (near_top, near_bottom) = (at.1 < top + k, at.1 >= bottom - k);
    let above = if titled { top + border } else { y(p.content.y) };
    Some(Part::Edge(
        match (near_left, near_right, near_top, near_bottom) {
            (true, _, true, _) => ResizeEdge::TopLeft,
            (_, true, true, _) => ResizeEdge::TopRight,
            (true, _, _, true) => ResizeEdge::BottomLeft,
            (_, true, _, true) => ResizeEdge::BottomRight,
            (_, _, _, _) if at.1 < above => ResizeEdge::Top,
            (_, _, _, _) if at.1 >= y(p.content.bottom()) => ResizeEdge::Bottom,
            (_, _, _, _) if at.0 < left => ResizeEdge::Left,
            _ => ResizeEdge::Right,
        },
    ))
}

fn same(got: Option<Target>, want: Option<Target>) -> bool {
    match (got, want) {
        (
            Some(Target::Part { item, part, .. }),
            Some(Target::Part {
                item: i, part: p, ..
            }),
        ) => (item, part) == (i, p),
        (got, want) => got == want,
    }
}

#[test]
fn every_piece_is_on_whole_pixels_and_every_point_hits_what_stands_there() {
    for seed in 0..400 {
        let mut dice = Dice(seed * 7919 + 1);
        let mut look = RetroLook::default();
        let case = case(&mut dice, &look);
        let mut stage = Stage::default();
        assert!(stage.draw(&mut look, &case) > 0);
        let OutputInfo { rect, scale, .. } = case.output;
        let nodes = stage.scene.collect_paint_order();
        for node in nodes.iter() {
            let r = node.world_bounds;
            for v in [
                r.x - rect.x,
                r.right() - rect.x,
                r.y - rect.y,
                r.bottom() - rect.y,
            ] {
                let px = v * scale;
                assert!(
                    (px - px.round()).abs() < 0.02,
                    "seed {seed}: {px} at scale {scale}: {node:?}"
                );
            }
        }
        // The first that is painted is the desktop.
        let solid = |n: &&ResolvedNode| matches!(n.kind, SceneNodeKind::SolidRect { .. });
        let ground = nodes.iter().find(solid).expect("a desktop").id;
        for _ in 0..300 {
            let (wide, high) = ((rect.w * scale) as u64, (rect.h * scale) as u64);
            let at = (dice.roll(wide) as i32, dice.roll(high) as i32);
            let point = Point::new(
                rect.x + (at.0 as f32 + 0.5) / scale,
                rect.y + (at.1 as f32 + 0.5) / scale,
            );
            let (got, want) = (look.hit_at(&stage.scene, point), expected(&case, &look, at));
            assert!(
                same(got, want),
                "seed {seed}, scale {scale}, pixel {at:?}: got {got:?}, want {want:?}"
            );
            // No gap: a pixel of a window shows something of it, not the desktop behind it.
            let over = nodes.iter().rev().find(|n| {
                let unseen = matches!(n.kind, SceneNodeKind::SolidRect { color } if color.a == 0.0);
                n.opacity > 0.99
                    && !unseen
                    && n.world_bounds.contains(point)
                    && !matches!(n.kind, SceneNodeKind::Group { .. })
            });
            let desktop = over.is_none_or(|n| n.id == ground);
            let icon = matches!(
                want,
                Some(Target::Part {
                    part: Part::Icon,
                    ..
                })
            );
            assert!(
                icon || desktop == want.is_none(),
                "seed {seed}, pixel {at:?}: {want:?} shows {over:?}"
            );
        }
    }
}

#[test]
fn a_picture_does_not_depend_on_what_was_drawn_before() {
    for seed in 0..60 {
        let mut dice = Dice(seed * 104_729 + 5);
        let mut look = RetroLook::default();
        let (a, b) = (case(&mut dice, &look), case(&mut dice, &look));
        let (mut stage, mut fresh) = (Stage::default(), Stage::default());
        stage.draw(&mut look, &a);
        stage.draw(&mut look, &b);
        stage.draw(&mut look, &a);
        fresh.draw(&mut RetroLook::default(), &a);
        assert_eq!(stage.picture(), fresh.picture(), "seed {seed}");
        assert_eq!(stage.draw(&mut look, &a), 0, "seed {seed}: nothing changed");
    }
}

/// A window that a finger or the pointer moves writes its place, not its pieces.
#[test]
fn a_step_of_a_drag_writes_a_few_nodes() {
    let mut look = RetroLook::default();
    let mut dice = Dice(3);
    let mut case = case(&mut dice, &look);
    case.desktop.spaces[0].view = View::REST;
    let mut stage = Stage::default();
    for item in &mut case.desktop.items {
        if let Item::Window(p) = item {
            p.view = None;
        }
    }
    stage.draw(&mut look, &case);
    let Some(Item::Window(p)) = case.desktop.items.last_mut() else {
        panic!("no window");
    };
    p.outer.x += 8.0 / case.output.scale;
    p.content.x += 8.0 / case.output.scale;
    let writes = stage.draw(&mut look, &case);
    assert!(writes <= 3, "{writes} nodes: item, frame and client");
}
