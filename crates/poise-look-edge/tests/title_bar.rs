//! The title bar of floating windows: where its parts are at any zoom, what it takes the corners
//! from, and that its title is that of the window.

use std::collections::{BTreeMap, BTreeSet};

use poise_desktop::{
    Desktop, FrameKind, Item, ItemKey, Part, PartKind, ResizeEdge, Surroundings, View,
    window_of_frame,
};
use poise_input::SceneHit;
use poise_look_edge::{ReconcilerConfig, SceneReconciler};
use poise_math::{Point, Rect};
use poise_scene::{SceneGraph, SceneNodeKind};
use poise_shell::DecorationWish;
use poise_testkit::world_of;
use poise_types::WindowId;
use poise_wm::desktop::DesktopCache;
use poise_wm::{OpenWindowOptions, WmState};

const BAR: f32 = 32.0;
const BORDER: f32 = 2.0;

struct Fixture {
    wm: WmState,
    look: SceneReconciler,
    scene: SceneGraph,
    cache: DesktopCache,
    window: WindowId,
}

impl Fixture {
    /// A tile, and a floating window over it at (300, 200), 400 by 240 with its frame.
    fn new(decoration: DecorationWish) -> Self {
        Self::with(decoration, false)
    }

    fn with(decoration: DecorationWish, animate_layout: bool) -> Self {
        let mut look = SceneReconciler::new(ReconcilerConfig {
            corner_radius: 14.0,
            animate_layout,
            border_width: BORDER,
            ..ReconcilerConfig::default()
        });
        let mut wm = WmState::new();
        wm.add_output("O", Rect::new(0.0, 0.0, 1200.0, 800.0), 1.0);
        let metrics = look.output_metrics(wm.outputs.keys().copied());
        wm.take_look_metrics(metrics.values().next().expect("one output"));
        wm.open_window("below", "below");
        let window = wm.fresh_window_id();
        let options = OpenWindowOptions {
            decoration,
            ..OpenWindowOptions::default()
        };
        wm.open_window_with_options(window, "Title", "app", options);
        for line in [
            "floating enable",
            "resize set 400 240",
            "move absolute position 300 200",
        ] {
            for result in wm.run_commands(line).1 {
                result.expect(line);
            }
        }
        Self {
            wm,
            look,
            scene: SceneGraph::new(),
            cache: DesktopCache::default(),
            window,
        }
    }

    fn desktop(&mut self) -> Desktop {
        let metrics = self.look.output_metrics(self.wm.outputs.keys().copied());
        self.cache
            .desktop(&self.wm, metrics, &BTreeMap::new())
            .clone()
    }

    fn draw(&mut self, desktop: &Desktop) {
        let around = Surroundings {
            held: &BTreeSet::new(),
            layer_effects: &BTreeMap::new(),
        };
        let world = world_of(&self.wm);
        self.look
            .reconcile(desktop, &world, &around, &mut self.scene, 0);
    }

    /// As the engine does it: a pass only where the look says that there is something to draw.
    fn frame(&mut self, now_ms: u64) {
        let desktop = self.desktop();
        let around = Surroundings {
            held: &BTreeSet::new(),
            layer_effects: &BTreeMap::new(),
        };
        let world = world_of(&self.wm);
        let builds = self.cache.builds();
        self.look
            .reconcile_if_changed(builds, &desktop, &world, &around, &mut self.scene, now_ms);
        self.scene.tick_f64(0.016);
    }

    /// Show the floating window `zoom` times as large with the same place on the screen, as the
    /// zoom of a window does. Returns that place.
    fn draw_zoomed(&mut self, zoom: f32) -> Rect {
        let metrics = self.look.metrics_of(None).clone();
        let mut desktop = self.desktop();
        let mut on_screen = Rect::ZERO;
        for item in &mut desktop.items {
            let Item::Window(p) = item else { continue };
            if p.window != self.window {
                continue;
            }
            on_screen = p.outer;
            let center = p.outer.center();
            let (w, h) = (p.outer.w / zoom, p.outer.h / zoom);
            p.outer = Rect::new(center.x - w / 2.0, center.y - h / 2.0, w, h);
            p.zoom = zoom;
            p.view = Some(View {
                scale: zoom,
                ..View::REST
            });
            p.content = metrics.content_rect(p.frame.kind, &p.frame.style, p.outer, zoom);
        }
        self.draw(&desktop);
        on_screen
    }

    fn part(&self, x: f32, y: f32) -> Option<Part> {
        let at = self.look.part_at(&self.scene, Point::new(x, y))?;
        assert_eq!(at.item, ItemKey::Window(self.window));
        Some(at.part)
    }

    fn frame_of(&self, x: f32, y: f32) -> Option<WindowId> {
        match poise_input::hit_test_scene(&self.scene, Point::new(x, y))? {
            SceneHit::Shell { tag, .. } => window_of_frame(tag),
            SceneHit::Surface(_) => None,
        }
    }
}

#[test]
fn the_bar_is_as_high_on_screen_at_any_zoom_and_so_are_its_buttons() {
    for zoom in [0.25, 0.5, 1.0, 1.5, 3.0] {
        let mut f = Fixture::new(DecorationWish::Server);
        let r = f.draw_zoomed(zoom);
        assert_eq!((r.w, r.h), (400.0, 240.0));
        let content = f.look.node_for_window(f.window).expect("drawn");
        let content = f.scene.world_bounds(content).expect("on screen");
        assert!(
            (content.y - r.y - BORDER - BAR).abs() < 0.01,
            "zoom {zoom}: the content starts at {}",
            content.y - r.y
        );

        // Just inside of each end of every part.
        let (top, bottom) = (r.y + BORDER + 0.5, r.y + BORDER + BAR - 0.5);
        let right = r.right() - BORDER;
        for y in [top + 12.0, bottom] {
            for (x, part) in [
                (r.x + BORDER + 12.0, Part::Title),
                (r.center().x, Part::Title),
                (right - 2.0 * BAR - 0.5, Part::Title),
                (right - 2.0 * BAR + 0.5, Part::Maximise),
                (right - BAR - 0.5, Part::Maximise),
                (right - BAR + 0.5, Part::Close),
                (right - 0.5, Part::Close),
            ] {
                assert_eq!(f.part(x, y), Some(part), "zoom {zoom}: {x}, {y}");
            }
        }
        assert_eq!(f.part(r.center().x, bottom + 1.0), None, "the content");
        // The strip around the window is as wide on screen.
        let middle = r.center().y;
        assert_eq!(
            f.part(r.right() + 5.5, middle),
            Some(Part::Edge(ResizeEdge::Right))
        );
        assert_eq!(f.part(r.right() + 6.5, middle), None);
        assert_eq!(
            f.part(r.x - 3.0, r.y - 3.0),
            Some(Part::Edge(ResizeEdge::TopLeft))
        );
        assert_eq!(
            f.frame_of(r.right() - 1.0, middle),
            Some(f.window),
            "its border"
        );
    }
}

#[test]
fn an_app_with_its_own_bar_has_edges_and_all_its_corners() {
    let mut f = Fixture::new(DecorationWish::Client);
    let r = f.draw_zoomed(1.0);
    assert_eq!((r.w, r.h), (400.0, 240.0));
    assert_eq!(f.part(r.center().x, r.y + 10.0), None);
    assert_eq!(
        f.part(r.center().x, r.y - 2.0),
        Some(Part::Edge(ResizeEdge::Top))
    );
    let content = f.look.node_for_window(f.window).expect("drawn");
    let clip = f.scene.get(content).and_then(|n| n.clip).expect("round");
    assert_eq!(clip.past, [0.0; 2]);
}

#[test]
fn bar_and_content_share_the_corners_of_the_window() {
    let mut f = Fixture::new(DecorationWish::Server);
    let desktop = f.desktop();
    f.draw(&desktop);
    let content = f.look.node_for_window(f.window).expect("drawn");
    let below = f.scene.get(content).and_then(|n| n.clip).expect("round");
    let r = f.scene.get(content).expect("content").local_rect;
    let hit = poise_input::hit_test_scene(&f.scene, Point::new(r.center().x, r.y - 10.0));
    let Some(SceneHit::Shell { node_id, .. }) = hit else {
        panic!("no bar: {hit:?}")
    };
    let bar = f.scene.get(node_id).expect("the bar");
    let above = bar.clip.expect("round");
    // Concentric with the border around them.
    assert_eq!((above.radius, below.radius), (12.0, 12.0));
    assert_eq!(
        (above.past, below.past),
        ([0.0, 24.0], [24.0, 0.0]),
        "two pieces of one shape"
    );
    assert_eq!(bar.local_rect.bottom(), r.y, "nothing between the two");
    assert_eq!((bar.local_rect.x, bar.local_rect.w), (r.x, r.w));
}

/// So that the title of a window that is kept out of screen sharing is, too.
#[test]
fn the_title_names_its_window() {
    let mut f = Fixture::new(DecorationWish::Server);
    let desktop = f.desktop();
    f.draw(&desktop);
    let titles: Vec<_> = (f.scene.nodes.values())
        .filter_map(|n| match &n.kind {
            SceneNodeKind::TextLabel { text, names, .. } => Some((text.as_str(), *names)),
            _ => None,
        })
        .collect();
    assert_eq!(titles, [("Title", Some(f.window))]);
}

#[test]
fn the_bar_goes_with_its_frame_and_leaves_nothing() {
    let mut f = Fixture::new(DecorationWish::Server);
    let desktop = f.desktop();
    f.draw(&desktop);
    let r = desktop.placement(f.window).expect("placed").content;
    let title = (r.center().x, r.y - 10.0);
    assert_eq!(f.part(title.0, title.1), Some(Part::Title));
    let mut wm = f.wm.clone();
    for (line, bar, kind) in [
        ("border pixel", false, FrameKind::Plain),
        ("border normal", true, FrameKind::Floating),
        ("fullscreen enable", false, FrameKind::Fullscreen),
        ("fullscreen disable", true, FrameKind::Floating),
        ("poise_maximize enable", true, FrameKind::Maximised),
    ] {
        for result in f.wm.run_commands(line).1 {
            result.expect(line);
        }
        let desktop = f.desktop();
        f.draw(&desktop);
        let p = desktop.placement(f.window).expect("placed");
        assert_eq!(p.frame.kind, kind, "{line}");
        assert_eq!(p.frame.parts.contains(PartKind::Title), bar, "{line}");
        let part = f.part(p.outer.center().x, p.outer.y + 12.0);
        assert_eq!(part, bar.then_some(Part::Title), "{line}");
    }
    // Maximised, it has no edges, and nothing falls through its border.
    let p = f.desktop().placement(f.window).expect("placed").clone();
    let y = p.outer.center().y;
    assert_eq!(f.part(p.outer.x + 1.0, y), None);
    assert_eq!(f.frame_of(p.outer.x + 1.0, y), Some(f.window));

    // A tile has none.
    std::mem::swap(&mut f.wm, &mut wm);
    for result in f.wm.run_commands("floating disable").1 {
        result.expect("floating disable");
    }
    let desktop = f.desktop();
    f.draw(&desktop);
    let p = desktop.placement(f.window).expect("placed");
    assert_eq!(p.frame.kind, FrameKind::Normal);
    assert_eq!(f.part(p.outer.center().x, p.outer.y + 1.0), None);
}

/// The bar is a part of the window's place: it comes and goes on the same way as the window, with
/// the content right below it in every frame.
#[test]
fn the_bar_glides_with_its_window() {
    let mut f = Fixture::with(DecorationWish::Server, true);
    let mut now = 0;
    let mut settle = |f: &mut Fixture| {
        let mut seen = Vec::new();
        for _ in 0..90 {
            f.frame(now);
            now += 16;
            let group = f.look.group_node_for_window(f.window).expect("drawn");
            let frame = f.scene.frame(group).expect("a place");
            let content = f.look.node_for_window(f.window).expect("drawn");
            let content = f.scene.world_bounds(content).expect("on screen");
            let (_, high) = frame.title();
            seen.push(high);
            let titles = (f.scene.nodes.iter()).filter(|(_, n)| {
                n.visible && n.hit == poise_scene::HitTag::Shell(poise_desktop::frame_tag(f.window))
            });
            for (id, n) in titles {
                let part = f.scene.part_of(group, *id).expect("it follows the window");
                if part.hold == poise_scene::Hold::Title {
                    let bar = f.scene.world_bounds(*id).expect("on screen");
                    assert!(
                        (bar.bottom() - content.y).abs() < 0.01,
                        "{bar:?} {content:?}"
                    );
                    assert!((bar.h - high).abs() < 0.01 && bar.x == content.x);
                    let round = frame.radius - frame.ring > 0.1;
                    let below = n.clip.is_some_and(|c| c.past[1] > 0.0);
                    assert_eq!(round, below, "cut out of the shape of the window");
                }
            }
        }
        seen
    };
    assert!(settle(&mut f).iter().all(|h| (h - BAR).abs() < 0.01));
    for (line, to) in [
        ("floating disable", 0.0),
        ("floating enable", BAR),
        ("poise_maximize enable", BAR),
        ("fullscreen enable", 0.0),
        ("fullscreen disable", BAR),
        ("border pixel", 0.0),
        ("border normal", BAR),
    ] {
        let from = *settle(&mut f).last().expect("frames");
        for result in f.wm.run_commands(line).1 {
            result.expect(line);
        }
        let seen = settle(&mut f);
        let words = (f.scene.nodes.values())
            .filter(|n| n.visible && matches!(n.kind, SceneNodeKind::TextLabel { .. }));
        let words: Vec<f32> = words.map(|n| n.opacity).collect();
        let whole: &[f32] = if to > 0.0 { &[1.0] } else { &[] };
        assert_eq!(words, whole, "{line}: the title, and nothing left of it");
        assert!((seen[89] - to).abs() < 0.01, "{line}: {seen:?}");
        if from != to {
            let between = |h: &&f32| **h > 1.0 && **h < BAR - 1.0;
            assert!(seen.iter().filter(between).count() > 3, "{line}: {seen:?}");
        }
        assert!(
            seen.iter().all(|h| *h > -0.01 && *h < BAR + 1.0),
            "{line}: {seen:?}"
        );
    }
}
