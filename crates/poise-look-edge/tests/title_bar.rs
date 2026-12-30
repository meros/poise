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
use poise_scene::{Hold, SceneGraph, SceneNodeId, SceneNodeKind};
use poise_shell::DecorationWish;
use poise_testkit::world_of;
use poise_types::{TitleAlign, TitleBars, WindowId};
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
        Self::of(
            decoration,
            ReconcilerConfig {
                animate_layout,
                ..ReconcilerConfig::default()
            },
        )
    }

    fn of(decoration: DecorationWish, config: ReconcilerConfig) -> Self {
        let mut look = SceneReconciler::new(ReconcilerConfig {
            corner_radius: 14.0,
            border_width: BORDER,
            ..config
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
            put_away: &BTreeMap::new(),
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
            put_away: &BTreeMap::new(),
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

/// What is on a bar, as drawn: how far the middle of each piece is from the bar's lower edge and
/// from the edge of the window that it goes by, its size, and how much of it shows.
#[derive(Debug, Clone, PartialEq)]
struct Piece {
    hold: Hold,
    text: bool,
    up: f32,
    along: f32,
    size: (f32, f32),
    opacity: f32,
}

impl Piece {
    fn near(&self, other: &Self) -> bool {
        let near = |a: f32, b: f32| (a - b).abs() < 0.02;
        self.hold == other.hold
            && self.text == other.text
            && near(self.up, other.up)
            && near(self.along, other.along)
            && near(self.size.0, other.size.0)
            && near(self.size.1, other.size.1)
    }
}

impl Fixture {
    fn run(&mut self, line: &str) {
        for result in self.wm.run_commands(line).1 {
            result.expect(line);
        }
    }

    /// The pieces on the bar of the window, and that nothing of them is drawn outside of the bar.
    fn pieces(&self) -> Vec<Piece> {
        let group = self.look.group_node_for_window(self.window).expect("drawn");
        let frame = self.scene.frame(group).expect("a place");
        let content = self.look.node_for_window(self.window).expect("drawn");
        let content = self.scene.world_bounds(content).expect("on screen");
        let px = (frame.title_pixel() * frame.scale) as f32;
        let bar = Rect::new(
            content.x,
            content.y - frame.title().1 * px,
            content.w,
            frame.title().1 * px,
        );
        let holds = [Hold::TitleLeft, Hold::TitleMiddle, Hold::TitleRight];
        let mut pieces: Vec<(SceneNodeId, Piece)> = Vec::new();
        for n in self.scene.collect_paint_order().iter() {
            let part = self.scene.part_of(group, n.id);
            let Some(hold) = part.map(|p| p.hold).filter(|h| holds.contains(h)) else {
                continue;
            };
            let r = n.world_bounds;
            let shown = n.clip_rect.map_or(Some(r), |c| c.intersection(r));
            if let Some(shown) = shown {
                assert!(
                    shown.y > bar.y - 0.01 && shown.bottom() < bar.bottom() + 0.01,
                    "{shown:?} is outside of the bar {bar:?}"
                );
            }
            let text = matches!(n.kind, SceneNodeKind::TextLabel { .. });
            // The box of the title goes on to the buttons.
            let (from, x, w) = match hold {
                Hold::TitleLeft => (bar.x, r.x, 0.0),
                Hold::TitleMiddle => (bar.center().x, r.x, 0.0),
                _ if text => (bar.right(), r.x, 0.0),
                _ => (bar.right(), r.center().x, r.w),
            };
            let piece = Piece {
                hold,
                text,
                up: (bar.bottom() - r.center().y) / px,
                along: (x - from) / px,
                size: (w / px, r.h / px),
                opacity: n.opacity,
            };
            pieces.push((n.id, piece));
        }
        pieces.sort_by_key(|(id, _)| *id);
        pieces.into_iter().map(|(_, piece)| piece).collect()
    }

    fn high(&self) -> f32 {
        let group = self.look.group_node_for_window(self.window).expect("drawn");
        self.scene.frame(group).expect("a place").title().1
    }

    /// How much shows of what is around the window.
    fn around(&self) -> f64 {
        let group = self.look.group_node_for_window(self.window).expect("drawn");
        self.scene.frame(group).expect("a place").parts
    }
}

/// The title and the buttons are one strip with the bar. It slides out from under the upper edge
/// of the window and back behind it: every piece stays as far from the lower edge of the bar and
/// from its side, is as large and as strong as at rest, and what is above the bar is cut off.
#[test]
fn what_is_on_the_bar_slides_with_its_lower_edge() {
    for align in [TitleAlign::Left, TitleAlign::Center, TitleAlign::Right] {
        let mut config = ReconcilerConfig::default();
        config.edge.title_align = Some(align);
        let mut f = Fixture::of(DecorationWish::Server, config);
        let mut now = 0;
        let mut go = |f: &mut Fixture, frames: usize, rest: &[Piece], what: &str| {
            let mut between = 0;
            for _ in 0..frames {
                f.frame(now);
                now += 16;
                let high = f.high();
                let pieces = f.pieces();
                // Out of fullscreen, nothing around the window shows yet in the first frame.
                if rest.is_empty() || high < 0.02 || f.around() < 0.1 {
                    continue;
                }
                between += usize::from(high > 1.0 && high < BAR - 1.0);
                assert_eq!(pieces.len(), rest.len(), "{align:?} {what}: at {high}");
                for (piece, rest) in pieces.iter().zip(rest) {
                    assert!(
                        piece.near(rest),
                        "{align:?} {what}: at {high}, {piece:?} and at rest {rest:?}"
                    );
                    // What goes to fullscreen fades with all that is around the window.
                    if !what.contains("fullscreen") {
                        assert_eq!(piece.opacity, rest.opacity, "{align:?} {what}: {piece:?}");
                    }
                }
            }
            between
        };
        go(&mut f, 90, &[], "at first");
        let rest = f.pieces();
        // A title, and two buttons: two pills, one square and two lines.
        assert_eq!(rest.len(), 6, "{rest:?}");
        for line in [
            "border pixel",
            "border normal",
            "border none",
            "border normal 2",
            "floating disable",
            "floating enable",
            "fullscreen enable",
            "fullscreen disable",
            // Into a group, where its title is on a tab, and out of it.
            "floating disable, layout tabbed",
            "floating enable",
        ] {
            f.run(line);
            assert!(go(&mut f, 90, &rest, line) > 3, "{align:?} {line}");
        }
        // Turned round on the way, more than once.
        for (line, frames) in [
            ("border pixel", 5),
            ("border normal", 3),
            ("border pixel", 6),
            ("floating disable", 2),
            ("border normal", 4),
            ("floating enable", 90),
        ] {
            f.run(line);
            go(&mut f, frames, &rest, line);
        }
        assert_eq!(f.high(), BAR);
        let end = f.pieces();
        assert!(end.iter().zip(&rest).all(|(a, b)| a.near(b)), "{end:?}");

        // A maximised one has another sign on its button, also on its way out of there.
        f.run("poise_maximize enable");
        go(&mut f, 90, &[], "maximise");
        let full = f.pieces();
        assert_eq!(full.len(), 8, "{full:?}");
        f.run("fullscreen enable");
        assert!(go(&mut f, 90, &full, "maximised to fullscreen") > 3);
    }
}

/// A button that the pointer was on when its bar goes stays in its place too, and its pill: on any
/// window, on a dialog, which has no button to maximise, and on a bar as high as sway makes it.
#[test]
fn a_lit_button_goes_with_the_bar() {
    for (dialog, padded) in [(false, false), (true, false), (false, true)] {
        let mut config = ReconcilerConfig::default();
        if padded {
            config.titles = Some(TitleBars {
                padding_v: 11.0,
                ..TitleBars::default()
            });
            config.edge.title_padding = true;
        }
        let mut f = Fixture::of(DecorationWish::Server, config);
        if dialog {
            let desktop = f.desktop();
            let below = desktop
                .placements()
                .map(|p| p.window)
                .find(|w| *w != f.window);
            f.wm.set_transient_for(f.window, below);
        }
        f.look.set_hovered_button(Some((f.window, Part::Close)));
        let mut now = 0;
        for _ in 0..90 {
            f.frame(now);
            now += 16;
        }
        let (lit, whole) = (f.pieces(), f.high());
        assert_eq!(lit.len(), if dialog { 4 } else { 6 }, "{lit:?}");
        assert_eq!(padded, whole != BAR, "{whole}");
        f.run("floating disable");
        let mut frames = 0;
        for _ in 0..6 {
            f.frame(now);
            now += 16;
            let pieces = f.pieces();
            assert_eq!(pieces.len(), lit.len(), "at {}", f.high());
            for (piece, lit) in pieces.iter().zip(&lit) {
                assert!(piece.near(lit), "{piece:?} {lit:?}");
            }
            frames += usize::from(f.high() < whole - 1.0);
        }
        assert!(frames > 2);
    }
}
