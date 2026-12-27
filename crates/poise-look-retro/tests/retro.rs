//! The retro look on two WMs: the i3 WM, and a small test WM with minimise, maximise and a system
//! menu. Golden frames from the offscreen renderer, and every part back from a pixel to its `Hit`.
//!
//! `POISE_UPDATE_GOLDENS=1 cargo nextest run -p poise-look-retro` writes the goldens anew.

#[path = "../../poise-render/tests/support/mirror.rs"]
mod mirror;
mod support;

use std::collections::BTreeMap;
use std::path::PathBuf;

use mirror::Mirror;
use poise_desktop::{
    Desktop, Item, ItemKey, Modifiers, Part, PartPointer, PointerAction, ResizeEdge, Shown,
};
use poise_look_retro::{OutputInfo, RetroLook, Target};
use poise_math::{Point, Rect};
use poise_render::{DrawOp, PassKind, RenderGraph, RgbaFrame};
use poise_scene::{BufferHandle, SceneGraph, SurfaceId};
use poise_types::{OutputId, WindowId};
use poise_wm::desktop::DesktopCache;
use poise_wm::{OpenWindowOptions, WmState};

use support::test_wm::{State, TestWm};

const W: u32 = 640;
const H: u32 = 360;
const OUTPUT: Rect = Rect::new(0.0, 0.0, W as f32, H as f32);
const CHANNEL_TOL: u8 = 2;
const MAX_DIFF_RATIO: f32 = 0.002;

fn golden_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("goldens")
        .join(format!("{name}.png"))
}

fn look() -> RetroLook {
    RetroLook::default().with_measure(Box::new(poise_render::font::measure_text_width_in))
}

/// A client that draws a white page with a few lines of "text".
fn page(w: u32, h: u32, ink: [u8; 3]) -> Vec<u8> {
    let mut buf = vec![255u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let row = y / 14;
            let in_line =
                (4..8).contains(&(y % 14)) && x >= 6 && x < 6 + (row * 53 + 90) % w.max(1);
            if in_line && y > 8 {
                let off = ((y * w + x) * 4) as usize;
                buf[off..off + 3].copy_from_slice(&ink);
            }
        }
    }
    buf
}

/// The engine's part of the test: surfaces for windows, and buffers the size of their content.
struct Engine {
    gpu: Mirror,
    scene: SceneGraph,
    surfaces: BTreeMap<WindowId, SurfaceId>,
    buffers: BTreeMap<WindowId, (u32, u32)>,
    next_buffer: u64,
}

impl Engine {
    fn new() -> Self {
        Self {
            gpu: Mirror::new_software_sized(W, H).expect("llvmpipe EGL"),
            scene: SceneGraph::new(),
            surfaces: BTreeMap::new(),
            buffers: BTreeMap::new(),
            next_buffer: 1,
        }
    }

    /// Gives every window that is drawn a surface with a buffer the size of its content.
    fn commit(&mut self, desktop: &Desktop) {
        for p in desktop.placements() {
            if p.shown != Shown::Normal {
                continue;
            }
            let sid = *self
                .surfaces
                .entry(p.window)
                .or_insert_with(|| self.scene.surfaces.create_surface());
            let size = (p.content.w.round() as u32, p.content.h.round() as u32);
            if size.0 == 0 || size.1 == 0 || self.buffers.get(&p.window) == Some(&size) {
                continue;
            }
            let ink = match p.window.0 % 3 {
                0 => [0, 0, 0x80],
                1 => [0x80, 0, 0],
                _ => [0, 0x60, 0],
            };
            let id = self.next_buffer;
            self.next_buffer += 1;
            self.gpu
                .import_rgba(id, size.0, size.1, &page(size.0, size.1, ink))
                .expect("upload");
            self.scene.surfaces.commit_buffer(
                sid,
                Some(BufferHandle {
                    id,
                    width: size.0,
                    height: size.1,
                    opaque: true,
                    generation: id,
                }),
                vec![],
            );
            self.buffers.insert(p.window, size);
        }
    }

    fn draw(
        &mut self,
        look: &mut RetroLook,
        desktop: &Desktop,
        outputs: &[OutputInfo],
        menu: Option<&poise_look_retro::SystemMenu>,
    ) -> u64 {
        self.commit(desktop);
        let surfaces = self.surfaces.clone();
        let surface = move |w: WindowId| surfaces.get(&w).copied();
        let input = poise_look_retro::Input {
            desktop,
            outputs,
            surface: &surface,
            menu,
            shell_menu: false,
        };
        look.scene(&input, &mut self.scene)
    }

    fn render(&mut self) -> (RgbaFrame, usize) {
        let graph = RenderGraph::compile(&self.scene, OUTPUT, vec![OUTPUT]);
        let texts = graph
            .passes
            .iter()
            .filter_map(|p| match &p.kind {
                PassKind::MainComposite { ops } => Some(ops),
                _ => None,
            })
            .flatten()
            .filter(|op| matches!(op, DrawOp::Text { .. }))
            .count();
        let (frame, _) = self.gpu.render_graph(&graph).expect("render");
        (frame, texts)
    }
}

fn outputs(id: OutputId) -> Vec<OutputInfo> {
    vec![OutputInfo {
        id,
        rect: OUTPUT,
        scale: 1.0,
    }]
}

fn part_at(look: &RetroLook, scene: &SceneGraph, x: f32, y: f32) -> Option<(ItemKey, Part)> {
    match look.hit_at(scene, Point::new(x, y)) {
        Some(Target::Part { item, part, .. }) => Some((item, part)),
        _ => None,
    }
}

fn pointer(action: PointerAction) -> PartPointer {
    PartPointer {
        action,
        button: 0x110,
        modifiers: Modifiers::default(),
        position: Point::ZERO,
        rect: Rect::ZERO,
    }
}

/// Positions inside each part of a framed, floating window, from the metrics of the look.
struct FramePoints {
    menu: Point,
    title: Point,
    minimise: Point,
    maximise: Point,
    client: Point,
    edges: Vec<(ResizeEdge, Point)>,
    notch: Point,
}

fn frame_points(outer: Rect, content: Rect) -> FramePoints {
    let caption_y = content.y - 19.0 + 9.0;
    let (x, y, w, h) = (outer.x, outer.y, outer.w, outer.h);
    let k = 22.0;
    FramePoints {
        menu: Point::new(content.x + 9.0, caption_y),
        title: Point::new(content.center().x, caption_y),
        minimise: Point::new(content.right() - 18.0 - 1.0 - 9.0, caption_y),
        maximise: Point::new(content.right() - 9.0, caption_y),
        client: content.center(),
        edges: vec![
            (ResizeEdge::TopLeft, Point::new(x + 1.0, y + 1.0)),
            (ResizeEdge::TopLeft, Point::new(x + k - 2.0, y + 2.0)),
            (ResizeEdge::TopLeft, Point::new(x + 2.0, y + k - 2.0)),
            (ResizeEdge::Top, Point::new(x + w * 0.5, y + 1.0)),
            (ResizeEdge::TopRight, Point::new(x + w - 2.0, y + 2.0)),
            (ResizeEdge::Left, Point::new(x + 1.0, y + h * 0.5)),
            (ResizeEdge::Right, Point::new(x + w - 1.0, y + h * 0.5)),
            (ResizeEdge::BottomLeft, Point::new(x + 2.0, y + h - 2.0)),
            (ResizeEdge::Bottom, Point::new(x + w * 0.5, y + h - 2.0)),
            (
                ResizeEdge::BottomRight,
                Point::new(x + w - 2.0, y + h - 2.0),
            ),
            (
                ResizeEdge::BottomRight,
                Point::new(x + w - 2.0, y + h - k + 2.0),
            ),
        ],
        notch: Point::new(x + k - 1.0, y + 2.0),
    }
}

fn floating_desktop() -> (TestWm, WindowId, WindowId, WindowId, WindowId) {
    let mut wm = TestWm::new(OutputId(1), OUTPUT);
    let clock = wm.open("Clock", Rect::new(380.0, 40.0, 220.0, 150.0));
    let calc = wm.open("Calculator", Rect::new(420.0, 200.0, 180.0, 100.0));
    let notes = wm.open("Notes - readme", Rect::new(40.0, 30.0, 330.0, 220.0));
    let files = wm.open("Files", Rect::new(200.0, 120.0, 260.0, 160.0));
    wm.minimise(calc);
    wm.minimise(files);
    wm.raise(notes);
    (wm, clock, calc, notes, files)
}

#[test]
fn golden_floating_with_icons_and_system_menu() {
    let mut look = look();
    let (mut wm, clock, _calc, notes, _files) = floating_desktop();
    wm.open_menu(notes);
    wm.highlighted = Some(3);
    let metrics = look.metrics(1.0);
    let desktop = wm.desktop(&metrics);
    let mut engine = Engine::new();
    let outs = outputs(wm.output);
    engine.draw(&mut look, &desktop, &outs, wm.system_menu().as_ref());
    let (frame, texts) = engine.render();
    // Two titles, two icon labels, and the menu's seven entries and two shortcuts.
    assert_eq!(texts, 2 + 2 + 7 + 2);
    frame
        .assert_matches_golden(golden_path("retro_floating"), CHANNEL_TOL, MAX_DIFF_RATIO)
        .expect("floating golden");

    let clock_p = desktop.placement(clock).unwrap();
    let notes_p = desktop.placement(notes).unwrap();
    let at = |p: Point| frame.pixel(p.x as u32, p.y as u32);
    let near = |a: [u8; 4], b: [u8; 3]| (0..3).all(|i| a[i].abs_diff(b[i]) <= 8);
    let navy = [0, 0, 0x80];
    let white = [255, 255, 255];
    // Activated is blue, the other white; from `plan.states.activated`.
    let notes_pts = frame_points(notes_p.outer, notes_p.content);
    let clock_pts = frame_points(clock_p.outer, clock_p.content);
    assert!(near(
        at(Point::new(notes_pts.title.x + 120.0, notes_pts.title.y)),
        navy
    ));
    assert!(near(
        at(Point::new(
            clock_pts.title.x - 60.0,
            clock_pts.title.y - 7.0
        )),
        white
    ));
    // The notch is a line through the border; next to it is the grey face. Axis-aligned rects are
    // drawn with exact coverage, so a one-pixel line on whole pixels is black.
    assert!(
        at(notes_pts.notch)[..3].iter().all(|c| *c <= 8),
        "{:?}",
        at(notes_pts.notch)
    );
    let face = at(Point::new(notes_pts.notch.x - 2.0, notes_pts.notch.y));
    assert!(near(face, [0xc0, 0xc0, 0xc0]));
}

#[test]
fn golden_maximised() {
    let mut look = look();
    let (mut wm, _clock, _calc, notes, _files) = floating_desktop();
    wm.toggle_maximise(notes);
    let desktop = wm.desktop(&look.metrics(1.0));
    let p = desktop.placement(notes).unwrap();
    // No side borders: the content is as wide as the output.
    assert_eq!((p.content.x, p.content.w), (0.0, OUTPUT.w));
    let mut engine = Engine::new();
    engine.draw(&mut look, &desktop, &outputs(wm.output), None);
    let (frame, _) = engine.render();
    frame
        .assert_matches_golden(golden_path("retro_maximised"), CHANNEL_TOL, MAX_DIFF_RATIO)
        .expect("maximised golden");
}

#[test]
fn every_part_of_the_test_wm_maps_back_to_its_hit() {
    let mut look = look();
    let (mut wm, clock, calc, notes, files) = floating_desktop();
    let metrics = look.metrics(1.0);
    let mut engine = Engine::new();
    let outs = outputs(wm.output);
    let desktop = wm.desktop(&metrics);
    engine.draw(&mut look, &desktop, &outs, None);
    let scene = &engine.scene;

    let p = desktop.placement(notes).unwrap();
    let pts = frame_points(p.outer, p.content);
    let item = ItemKey::Window(notes);
    for (point, part) in [
        (pts.menu, Part::Menu),
        (pts.title, Part::Title),
        (pts.minimise, Part::Minimise),
        (pts.maximise, Part::Maximise),
        (pts.notch, Part::Edge(ResizeEdge::TopLeft)),
    ] {
        assert_eq!(
            part_at(&look, scene, point.x, point.y),
            Some((item, part)),
            "{part:?} at {point:?}"
        );
    }
    for (edge, point) in &pts.edges {
        assert_eq!(
            part_at(&look, scene, point.x, point.y),
            Some((item, Part::Edge(*edge))),
            "{edge:?} at {point:?}"
        );
    }
    assert_eq!(look.hit_at(scene, pts.client), Some(Target::Client(notes)));
    // The title over the clock's title bar belongs to Notes where they overlap, the clock's
    // elsewhere.
    let c = desktop.placement(clock).unwrap();
    let cp = frame_points(c.outer, c.content);
    assert_eq!(
        part_at(&look, scene, cp.maximise.x, cp.maximise.y),
        Some((ItemKey::Window(clock), Part::Maximise))
    );
    // Icons.
    for w in [calc, files] {
        let icon = desktop.placement(w).unwrap().outer;
        let centre = Point::new(icon.center().x, icon.y + 18.0);
        assert_eq!(
            part_at(&look, scene, centre.x, centre.y),
            Some((ItemKey::Window(w), Part::Icon))
        );
        let label = Point::new(icon.center().x, icon.bottom() - 6.0);
        assert_eq!(
            part_at(&look, scene, label.x, label.y),
            Some((ItemKey::Window(w), Part::Icon))
        );
    }
    assert_eq!(
        look.hit_at(scene, Point::new(620.0, 10.0)),
        Some(Target::Desktop(wm.output))
    );

    // The hit carries where the part was drawn.
    let target = look.hit_at(scene, pts.maximise).unwrap();
    let hit = target.hit(pointer(PointerAction::Release)).unwrap();
    assert_eq!(hit.pointer.rect.w, 18.0);
    let _ = &mut wm;
}

/// Pressing parts through the look drives the test WM: the minimised and maximised paths.
#[test]
fn the_test_wm_minimises_restores_maximises_and_closes_through_hits() {
    let mut look = look();
    let (mut wm, _clock, _calc, notes, _files) = floating_desktop();
    let metrics = look.metrics(1.0);
    let mut engine = Engine::new();
    let outs = outputs(wm.output);

    let press =
        |wm: &mut TestWm, look: &RetroLook, scene: &SceneGraph, at: Point, action| match look
            .hit_at(scene, at)
        {
            Some(target) => {
                let hit = target.hit(pointer(action)).expect("a part");
                wm.hit(hit.item, hit.part, action);
            }
            None => panic!("nothing at {at:?}"),
        };
    let redraw = |wm: &TestWm, look: &mut RetroLook, engine: &mut Engine| {
        let desktop = wm.desktop(&metrics);
        engine.draw(look, &desktop, &outs, wm.system_menu().as_ref());
        desktop
    };

    // The system menu opens from its box, and its entries are hit by index.
    let desktop = redraw(&wm, &mut look, &mut engine);
    let p = desktop.placement(notes).unwrap().clone();
    let pts = frame_points(p.outer, p.content);
    press(
        &mut wm,
        &look,
        &engine.scene,
        pts.menu,
        PointerAction::Press,
    );
    assert_eq!(wm.menu, Some(notes));
    redraw(&wm, &mut look, &mut engine);
    let first = Point::new(p.outer.x + 30.0, p.content.y + 1.0 + 9.0);
    assert_eq!(
        look.hit_at(&engine.scene, first),
        Some(Target::MenuEntry(0))
    );
    // Restore, Move, Size, Minimize, Maximize, separator, Close.
    let close = Point::new(p.outer.x + 30.0, p.content.y + 1.0 + 5.0 * 18.0 + 8.0 + 9.0);
    assert_eq!(
        look.hit_at(&engine.scene, close),
        Some(Target::MenuEntry(6))
    );
    let separator = Point::new(p.outer.x + 30.0, p.content.y + 1.0 + 5.0 * 18.0 + 4.0);
    assert_eq!(look.hit_at(&engine.scene, separator), Some(Target::Menu));
    let minimise = Point::new(p.outer.x + 30.0, p.content.y + 1.0 + 3.0 * 18.0 + 9.0);
    let Some(Target::MenuEntry(i)) = look.hit_at(&engine.scene, minimise) else {
        panic!("no entry");
    };
    wm.choose(i);
    assert_eq!(wm.state(notes), Some(State::Minimised));

    // Its icon is where the WM put it; a double click restores it.
    let desktop = redraw(&wm, &mut look, &mut engine);
    let icon = desktop.placement(notes).unwrap().outer;
    assert_eq!(icon.size(), metrics.minimised);
    let on_icon = Point::new(icon.center().x, icon.y + 18.0);
    press(
        &mut wm,
        &look,
        &engine.scene,
        on_icon,
        PointerAction::DoubleClick,
    );
    assert_eq!(wm.state(notes), Some(State::Normal));

    // Maximise: no border any more, the box is in the corner, and the button restores.
    redraw(&wm, &mut look, &mut engine);
    press(
        &mut wm,
        &look,
        &engine.scene,
        pts.maximise,
        PointerAction::Release,
    );
    assert_eq!(wm.state(notes), Some(State::Maximised));
    let desktop = redraw(&wm, &mut look, &mut engine);
    let m = desktop.placement(notes).unwrap();
    assert!(!m.frame.parts.contains(poise_desktop::PartKind::Edge));
    assert_eq!(
        part_at(&look, &engine.scene, 2.0, 2.0),
        Some((ItemKey::Window(notes), Part::Menu))
    );
    let restore = Point::new(OUTPUT.w - 9.0, 9.0);
    assert_eq!(
        part_at(&look, &engine.scene, restore.x, restore.y),
        Some((ItemKey::Window(notes), Part::Maximise))
    );
    press(
        &mut wm,
        &look,
        &engine.scene,
        restore,
        PointerAction::Release,
    );
    assert_eq!(wm.state(notes), Some(State::Normal));

    // A double click on the box closes.
    redraw(&wm, &mut look, &mut engine);
    press(
        &mut wm,
        &look,
        &engine.scene,
        pts.menu,
        PointerAction::DoubleClick,
    );
    assert_eq!(wm.state(notes), None);
    let desktop = redraw(&wm, &mut look, &mut engine);
    assert!(desktop.placement(notes).is_none());
    assert_ne!(
        part_at(&look, &engine.scene, pts.menu.x, pts.menu.y).map(|(i, _)| i),
        Some(ItemKey::Window(notes))
    );
}

#[test]
fn an_unchanged_desktop_writes_nothing() {
    let mut look = look();
    let (wm, ..) = floating_desktop();
    let desktop = wm.desktop(&look.metrics(1.0));
    let mut engine = Engine::new();
    let outs = outputs(wm.output);
    assert!(engine.draw(&mut look, &desktop, &outs, None) > 0);
    assert_eq!(engine.draw(&mut look, &desktop, &outs, None), 0);
}

#[test]
fn metrics_are_whole_physical_pixels() {
    let look = look();
    for scale in [1.0_f32, 1.25, 1.5, 2.0, 3.0] {
        let m = look.metrics(scale);
        for frame in m.frames.values() {
            for v in [frame.border, frame.inner.top] {
                let px = v * scale;
                assert!((px - px.round()).abs() < 1e-3, "{v} at {scale}");
            }
        }
        let slot = m.groups.values().next().unwrap().per_slot * scale;
        assert!((slot - slot.round()).abs() < 1e-3);
    }
}

/// `Space.view.offset` moves what is drawn, and `Space.clip` cuts it: a scrolling WM uses both.
#[test]
fn space_offset_and_clip_are_honoured() {
    let mut look = look();
    let (wm, clock, ..) = floating_desktop();
    let metrics = look.metrics(1.0);
    let mut desktop = wm.desktop(&metrics);
    let mut engine = Engine::new();
    let outs = outputs(wm.output);
    let c = desktop.placement(clock).unwrap().clone();
    let pts = frame_points(c.outer, c.content);

    desktop.spaces[0].view.offset = Point::new(-100.0, 0.0);
    engine.draw(&mut look, &desktop, &outs, None);
    let moved = Point::new(pts.maximise.x - 100.0, pts.maximise.y);
    assert_eq!(
        part_at(&look, &engine.scene, moved.x, moved.y),
        Some((ItemKey::Window(clock), Part::Maximise))
    );

    // Cut at x = 500: the clock's right border and buttons are gone, its left part stays.
    desktop.spaces[0].view.offset = Point::ZERO;
    desktop.spaces[0].clip = Rect::new(0.0, 0.0, 500.0, 360.0);
    engine.draw(&mut look, &desktop, &outs, None);
    assert_eq!(
        look.hit_at(&engine.scene, pts.maximise),
        Some(Target::Desktop(wm.output))
    );
    assert_eq!(
        part_at(&look, &engine.scene, c.outer.x + 1.0, c.outer.y + 60.0),
        Some((ItemKey::Window(clock), Part::Edge(ResizeEdge::Left)))
    );
}

/// `Desktop.previews` (M3a): an outline with no fill, black outside and white inside, above the
/// items of its space. It takes no clicks.
#[test]
fn previews_are_outlines_that_take_no_clicks() {
    let mut look = look();
    let (wm, clock, ..) = floating_desktop();
    let mut desktop = wm.desktop(&look.metrics(1.0));
    let c = desktop.placement(clock).unwrap().clone();
    // Where the clock would snap: across its content, so the inside shows what is under it.
    let r = Rect::new(c.content.x + 10.0, c.content.y + 10.0, 120.0, 80.0);
    desktop.previews.push(poise_desktop::Preview {
        space: desktop.spaces.first().map(|s| s.id),
        rect: r,
        kind: poise_desktop::PreviewKind::Snap,
    });
    let mut engine = Engine::new();
    engine.draw(&mut look, &desktop, &outputs(wm.output), None);
    let (frame, _) = engine.render();
    let at = |x: f32, y: f32| frame.pixel(x as u32, y as u32);
    let mid_y = r.y + r.h / 2.0;
    assert!(
        at(r.x, mid_y)[..3].iter().all(|v| *v <= 8),
        "outer line {:?}",
        at(r.x, mid_y)
    );
    assert!(
        at(r.x + 1.0, mid_y)[..3].iter().all(|v| *v >= 240),
        "inner line {:?}",
        at(r.x + 1.0, mid_y)
    );
    assert!(at(r.right() - 1.0, mid_y)[..3].iter().all(|v| *v <= 8));
    assert!(at(r.x + 30.0, r.y)[..3].iter().all(|v| *v <= 8));
    // No fill: inside, the clock's page shows (white, with its lines of "text" further in).
    assert!(at(r.x + 4.0, r.y + 4.0)[..3].iter().all(|v| *v >= 240));
    // A press on the outline reaches the clock under it.
    assert_eq!(
        look.hit_at(&engine.scene, Point::new(r.x + 0.5, mid_y)),
        Some(Target::Client(clock))
    );
    // Gone when the desktop has none.
    desktop.previews.clear();
    engine.draw(&mut look, &desktop, &outputs(wm.output), None);
    let (frame, _) = engine.render();
    assert!(
        frame.pixel(r.x as u32, mid_y as u32)[..3]
            .iter()
            .all(|v| *v >= 240)
    );
}

/// The overview: the wallpaper as at rest, every name on a plate, also one as short as `1`, and a
/// line around a workspace without windows. It is not cut by the renderer's rule for a desktop's
/// background.
#[test]
fn the_overview_is_on_the_wallpaper() {
    use poise_desktop::{Overview, PictureLabel, SearchField, View};

    let mut look = look();
    let wm = TestWm::new(OutputId(1), OUTPUT);
    let mut desktop = wm.desktop(&look.metrics(1.0));
    let space = &mut desktop.spaces[0];
    space.view.scale = 0.5;
    space.picture = Some(OUTPUT);
    let space = space.id;
    desktop.overviews = vec![Overview {
        output: wm.output,
        rect: OUTPUT,
        view: View::REST,
        enter_from: View::REST,
        labels: vec![PictureLabel {
            space: Some(space),
            rect: Rect::new(160.0, 280.0, 320.0, 40.0),
            key: None,
            name: "1".to_string(),
            note: String::new(),
            note_names: None,
            current: true,
        }],
        new_place: None,
        outlines: vec![(space, Rect::new(160.0, 90.0, 320.0, 180.0))],
        mark: None,
        mark_stays: false,
        search: Some(SearchField {
            rect: Rect::new(200.0, 6.0, 240.0, 28.0),
            text: "le".to_string(),
            note: "1 window".to_string(),
        }),
    }];
    let mut engine = Engine::new();
    let wallpaper = [40, 90, 160];
    engine
        .gpu
        .set_wallpaper(&poise_types::Wallpaper::Color(wallpaper));
    engine.draw(&mut look, &desktop, &outputs(wm.output), None);
    let (frame, texts) = engine.render();
    let near = |x: u32, y: u32, color: [u8; 3]| {
        let at = frame.pixel(x, y);
        assert!(
            at[..3].iter().zip(color).all(|(a, b)| a.abs_diff(b) <= 3),
            "{at:?} at {x}, {y} is not {color:?}"
        );
    };
    for (x, y) in [(320, 180), (2, 2), (100, 180), (320, 60), (637, 357)] {
        near(x, y, wallpaper);
    }
    // The line around the workspace: white in black.
    let across: Vec<_> = (154..166)
        .map(|x| frame.pixel(x, 180)[..3].to_vec())
        .collect();
    for color in [[0; 3], [255; 3]] {
        assert!(across.iter().any(|at| at[..] == color), "{across:?}");
    }
    // The field with what was typed: white, in a black line.
    near(320, 20, [255; 3]);
    near(200, 20, [0; 3]);
    assert_eq!(texts, 3, "the name, what was typed and what that finds");
}

/// The i3 WM, unchanged, with the retro look: tiles, a tabbed group and a floating window.
fn i3_desktop(look: &RetroLook) -> (WmState, Desktop, OutputId) {
    let mut wm = WmState::new();
    let (output, _) = wm.add_output("HEADLESS-1", OUTPUT, 1.0);
    wm.set_gaps(0.0, 0.0);
    let metrics = look.metrics(1.0);
    // As the shell does: the height comes from the look.
    wm.tab_bar_height = metrics.groups.values().next().unwrap().per_slot;
    let (editor, _) = wm.open_window("Editor - letter", "editor");
    let _ = wm.open_window("Terminal", "terminal");
    let _ = wm.run_commands("splitv");
    let _ = wm.open_window("Cards", "cards");
    let _ = wm.run_commands("layout tabbed");
    let _ = wm.open_window("Drawing", "drawing");
    let clock = wm.fresh_window_id();
    let _ = wm.open_window_with_options(
        clock,
        "Clock",
        "clock",
        OpenWindowOptions {
            floating: Some(true),
            ..OpenWindowOptions::default()
        },
    );
    let _ = editor;
    // Poise draws the title bars of all of them.
    for window in wm.window_to_node.keys().copied().collect::<Vec<_>>() {
        wm.set_window_decoration(window, poise_shell::DecorationWish::Server);
    }
    let metrics_map = BTreeMap::from([(output, metrics)]);
    let desktop = DesktopCache::default()
        .desktop(&wm, &metrics_map, &BTreeMap::new())
        .clone();
    (wm, desktop, output)
}

#[test]
fn golden_i3_with_the_31_look() {
    let mut look = look();
    let (_wm, desktop, output) = i3_desktop(&look);
    let mut engine = Engine::new();
    engine.draw(&mut look, &desktop, &outputs(output), None);
    let (frame, _) = engine.render();
    frame
        .assert_matches_golden(golden_path("retro_i3"), CHANNEL_TOL, MAX_DIFF_RATIO)
        .expect("i3 golden");
}

#[test]
fn every_part_of_the_i3_desktop_maps_back_to_its_hit() {
    let mut look = look();
    let (_wm, desktop, output) = i3_desktop(&look);
    let mut engine = Engine::new();
    engine.draw(&mut look, &desktop, &outputs(output), None);
    let scene = &engine.scene;
    let mut checked = BTreeMap::<&str, usize>::new();

    for (index, item) in desktop.items.iter().enumerate() {
        if !desktop.is_visible(item) {
            continue;
        }
        // What lies above, such as the floating window, gets the press there.
        let covered = |at: Point| {
            desktop.items[index + 1..].iter().any(|above| {
                desktop.is_visible(above)
                    && match above {
                        Item::Window(a) => a.outer.contains(at),
                        Item::Group(g) => g.slots.iter().any(|s| s.rect.contains(at)),
                    }
            })
        };
        let mut expect = |what: &'static str, at: Point, target: Target| {
            if covered(at) {
                return;
            }
            let got = look.hit_at(scene, at);
            let same = match (got, target) {
                (
                    Some(Target::Part { item, part, .. }),
                    Target::Part {
                        item: i, part: p, ..
                    },
                ) => item == i && part == p,
                (got, want) => got == Some(want),
            };
            assert!(same, "{what} at {at:?}: got {got:?}, want {target:?}");
            *checked.entry(what).or_default() += 1;
        };
        let part = |item: ItemKey, part: Part| Target::Part {
            item,
            part,
            rect: Rect::ZERO,
        };
        match item {
            Item::Window(p) => {
                let key = ItemKey::Window(p.window);
                let pts = frame_points(p.outer, p.content);
                // The title of a window in a group is on its tab.
                if p.frame.parts.contains(poise_desktop::PartKind::Title) {
                    // i3 has no menu and closes from the same box.
                    expect("close", pts.menu, part(key, Part::Close));
                    expect("title", pts.title, part(key, Part::Title));
                    // Only what floats is maximised: else the title reaches to the corner.
                    let end = if p.frame.parts.contains(poise_desktop::PartKind::Maximise) {
                        Part::Maximise
                    } else {
                        Part::Title
                    };
                    expect("title end", pts.maximise, part(key, end));
                }
                expect("client", pts.client, Target::Client(p.window));
                if p.frame.parts.contains(poise_desktop::PartKind::Edge) {
                    for (edge, at) in &pts.edges {
                        expect("edge", *at, part(key, Part::Edge(*edge)));
                    }
                } else {
                    // A tile's border means nothing to i3.
                    let left = Point::new(p.outer.x + 1.0, p.outer.center().y);
                    expect("tile border", left, Target::Decoration(key));
                }
            }
            Item::Group(g) => {
                for slot in &g.slots {
                    let key = ItemKey::Group(g.id);
                    expect("slot", slot.rect.center(), part(key, Part::Slot(slot.item)));
                }
            }
        }
    }
    assert_eq!(checked.get("slot"), Some(&3), "{checked:?}");
    assert_eq!(checked.get("edge"), Some(&11), "{checked:?}");
    for what in ["close", "title", "title end", "client", "tile border"] {
        assert!(checked.contains_key(what), "{what}: {checked:?}");
    }
}
