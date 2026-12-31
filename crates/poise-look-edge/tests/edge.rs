//! The look "Edge, lift, glass" (`docs/LOOK_EDGE.md`): which window has a ring, what is lifted,
//! what its titles are, and that nothing is left moving once a change is over.

use poise_look_edge::{EdgeStyle, ReconcilerConfig};
use poise_math::{Point, Rect, Srgba};
use poise_scene::{SceneGraph, SceneNode, SceneNodeKind};
use poise_testkit::LookRig;
use poise_types::OutputTransform;
use poise_types::{TitleBars, TitleColors, WindowId};
use poise_wm::WmState;

const OUTPUT: Rect = Rect {
    x: 0.0,
    y: 0.0,
    w: 1280.0,
    h: 720.0,
};
const RING: Srgba = Srgba::new(0.2, 0.6, 0.4, 1.0);

struct Rig {
    wm: WmState,
    fx: LookRig,
    scene: SceneGraph,
    now: u64,
}

impl Rig {
    fn new(animate_layout: bool) -> Self {
        let focused = TitleColors {
            child_border: RING,
            ..TitleBars::default().focused
        };
        let config = ReconcilerConfig {
            corner_radius: 16.0,
            corner_exponent: 2.0,
            animate_layout,
            titles: Some(TitleBars {
                focused,
                ..TitleBars::default()
            }),
            edge: EdgeStyle {
                shadows: true,
                ..EdgeStyle::default()
            },
            ..ReconcilerConfig::default()
        };
        let mut wm = WmState::new();
        wm.add_output("DP-1", OUTPUT, 1.0);
        wm.set_gaps(4.0, 0.0);
        wm.take_look_metrics(&config.metrics());
        Self {
            wm,
            fx: LookRig::new(config),
            scene: SceneGraph::new(),
            now: 1000,
        }
    }

    fn open(&mut self, name: &str) -> WindowId {
        let window = self.wm.open_window(name, name).0;
        self.draw();
        window
    }

    fn run(&mut self, line: &str) {
        for result in self.wm.run_commands(line).1 {
            result.unwrap_or_else(|e| panic!("{line}: {e:?}"));
        }
        self.draw();
    }

    fn draw(&mut self) {
        self.fx.reconcile(&self.wm, &mut self.scene, self.now);
    }

    /// Draw frames for `ms`.
    fn pass(&mut self, ms: u64) {
        let end = self.now + ms;
        while self.now < end {
            self.now += 16;
            self.scene.tick(0.016);
            self.draw();
        }
    }

    fn still(&self) -> bool {
        !self.fx.has_running_effects() && !self.scene.has_active_animations()
    }

    /// How much of the ring of `window` shows.
    fn ring(&self, window: WindowId) -> f32 {
        let id = self.fx.border_node_for_window(window).expect("drawn");
        let node = self.scene.get(id).expect("in the scene");
        if node.visible { node.opacity } else { 0.0 }
    }

    /// The nodes of `window` that show.
    fn parts(&self, window: WindowId) -> Vec<&SceneNode> {
        let group = self.fx.group_node_for_window(window).expect("drawn");
        let children = &self.scene.get(group).expect("in the scene").children;
        children
            .iter()
            .filter_map(|&id| self.scene.get(id))
            .filter(|n| n.visible && n.opacity > 0.0)
            .collect()
    }

    /// Every node that shows, whatever it is in.
    fn nodes(&self) -> Vec<&SceneNode> {
        let mut found = Vec::new();
        let mut next = vec![self.scene.root];
        while let Some(id) = next.pop() {
            let Some(node) = self.scene.get(id).filter(|n| n.visible) else {
                continue;
            };
            next.extend(node.children.iter().copied());
            found.push(node);
        }
        found
    }

    fn shadows(&self, window: WindowId) -> Vec<f32> {
        let parts = self.parts(window);
        let shadows = parts.iter().filter_map(|n| match n.kind {
            SceneNodeKind::WindowShadow {
                color, blur_radius, ..
            } if color.a > 0.0 => Some(blur_radius),
            _ => None,
        });
        shadows.collect()
    }

    fn texts(&self) -> Vec<String> {
        let texts = self.nodes().into_iter().filter_map(|n| match &n.kind {
            SceneNodeKind::TextLabel { text, .. } => Some(text.clone()),
            _ => None,
        });
        texts.collect()
    }

    fn glass(&self) -> Vec<Rect> {
        let glass = self.nodes().into_iter().filter_map(|n| match n.kind {
            SceneNodeKind::LiquidGlassRect { .. } => Some(n.local_rect),
            _ => None,
        });
        glass.collect()
    }
}

#[test]
fn only_one_of_several_windows_has_a_ring() {
    let mut r = Rig::new(false);
    let a = r.open("a");
    assert_eq!(r.ring(a), 0.0, "a lone window needs no ring");
    let before = r.wm.window_rect(a).expect("placed").h;

    let b = r.open("b");
    assert_eq!((r.ring(a), r.ring(b)), (0.0, 1.0));
    r.run("focus left");
    assert_eq!((r.ring(a), r.ring(b)), (1.0, 0.0));
    let height = r.wm.window_rect(a).expect("placed").h;
    assert_eq!(height, before, "the ring takes no room of its own");

    let id = r.fx.border_node_for_window(a).expect("drawn");
    let SceneNodeKind::HaloOutline {
        color, thickness, ..
    } = r.scene.get(id).expect("in the scene").kind
    else {
        panic!("the ring is a line");
    };
    assert_eq!((color, thickness), (RING.to_linear(), 2.0));

    r.run("fullscreen toggle");
    assert_eq!(r.ring(a), 0.0);
    r.run("fullscreen toggle");
    assert_eq!(r.ring(a), 1.0);
}

#[test]
fn another_output_keeps_a_quiet_ring() {
    let mut r = Rig::new(false);
    let right = Rect {
        x: 1280.0,
        ..OUTPUT
    };
    r.wm.add_output("DP-2", right, 1.0);
    let a = r.open("a");
    r.run("focus output right");
    let b = r.open("b");
    assert_eq!(r.ring(b), 1.0);
    let quiet = r.ring(a);
    assert!(quiet > 0.5 && quiet < 1.0, "{quiet}");
}

#[test]
fn a_selected_container_has_the_ring_and_not_its_windows() {
    let mut r = Rig::new(false);
    let a = r.open("a");
    let b = r.open("b");
    r.run("splitv");
    let c = r.open("c");
    r.run("focus parent");
    assert_eq!([a, b, c].map(|w| r.ring(w)), [0.0; 3]);
    let around =
        r.wm.window_rect(b)
            .expect("placed")
            .union(r.wm.window_rect(c).expect("placed"));
    let ring = r.nodes().into_iter().any(|n| {
        matches!(n.kind, SceneNodeKind::HaloOutline { thickness, .. } if thickness == 2.0)
            && n.local_rect.approx_eq(around.expand(2.0), 0.01)
            && n.visible
            && n.opacity == 1.0
    });
    let lines: Vec<_> = (r.nodes().into_iter())
        .filter(|n| matches!(n.kind, SceneNodeKind::HaloOutline { .. }))
        .map(|n| (n.local_rect, n.opacity))
        .collect();
    assert!(ring, "no ring around {around:?}: {lines:?}");
    r.run("focus child");
    r.pass(1000);
    assert!(r.still());
    assert_eq!(r.ring(c), 1.0);
}

#[test]
fn only_what_is_loose_casts_a_shadow() {
    let mut r = Rig::new(false);
    let a = r.open("a");
    let b = r.open("b");
    assert!(r.shadows(a).is_empty() && r.shadows(b).is_empty());
    r.run("floating toggle");
    assert_eq!(r.shadows(b), [26.0, 3.0]);
    r.run("move scratchpad");
    r.run("scratchpad show");
    assert_eq!(r.shadows(b), [60.0, 6.0]);
}

#[test]
fn a_tile_casts_a_shadow_only_on_the_way_that_the_user_sent_it() {
    let mut r = Rig::new(true);
    let a = r.open("a");
    let b = r.open("b");
    r.pass(1500);
    r.run("move left");
    r.pass(48);
    assert_eq!(r.shadows(b).len(), 2, "it is moved");
    // The layout changes while it is on its way: it is still the user's move.
    let c = r.open("c");
    r.pass(48);
    assert_eq!(r.shadows(b).len(), 2, "still on its way");
    r.pass(1500);
    assert!(r.still() && r.shadows(b).is_empty(), "it arrived");

    // From now on only others move it.
    r.open("d");
    for frame in 0..60 {
        r.pass(16);
        for tile in [a, b, c] {
            assert!(r.shadows(tile).is_empty(), "{tile:?}, frame {frame}");
        }
    }
    // The same tile is moved once more.
    r.run("[app_id=b] focus");
    r.run("move right");
    r.pass(48);
    assert_eq!(r.shadows(b).len(), 2, "moved again");
}

#[test]
fn an_opening_takes_as_many_frames_beside_a_tile_that_was_moved_once() {
    let frames = |moves: &[&str]| {
        let mut r = Rig::new(true);
        r.open("a");
        r.open("b");
        for line in moves {
            r.pass(1500);
            r.run(line);
        }
        r.pass(1500);
        assert!(r.still());
        r.open("c");
        let mut frames = 0;
        while !r.still() {
            r.pass(16);
            frames += 1;
        }
        frames
    };
    // There and back, so that the layout is the same.
    assert_eq!(frames(&["move left", "move right"]), frames(&[]));
}

/// The edges that the shadows of `window` are cast from, less those of the window as it is drawn.
/// 0 is a shadow that fits its window.
fn cast_off(r: &Rig, window: WindowId) -> f32 {
    let group = r.fx.group_node_for_window(window).expect("drawn");
    let at = r.scene.get(group).expect("in the scene").local_rect;
    let casts = r.parts(window).into_iter().filter_map(|n| match n.kind {
        SceneNodeKind::WindowShadow {
            blur_radius,
            offset,
            ..
        } => {
            let cast = n.local_rect.expand(-blur_radius);
            let (x, y) = (cast.x - offset[0], cast.y - offset[1]);
            Some(
                [x - at.x, y - at.y, cast.w - at.w, cast.h - at.h]
                    .into_iter()
                    .fold(0.0, |most: f32, by| most.max(by.abs())),
            )
        }
        _ => None,
    });
    casts.fold(0.0, f32::max)
}

#[test]
fn a_shadow_fits_its_window_while_it_is_put_down() {
    // Let go in the open, and over the left edge, where it takes half of the output.
    for (to, snaps) in [(300.0, false), (0.0, true)] {
        let mut r = Rig::new(true);
        r.open("a");
        let b = r.open("b");
        r.run("floating toggle");
        r.pass(1500);
        r.wm.snap.enabled = snaps;
        r.wm.pointer = Some(Point::new(0.0, 360.0));
        let from = r.wm.begin_floating_drag(b).expect("it floats");
        for step in 1..=20 {
            let x = from.x + (to - from.x) * step as f32 / 20.0;
            r.wm.update_floating_drag(b, Rect { x, ..from });
            r.pass(16);
        }
        r.pass(500);
        assert_eq!(r.shadows(b), [60.0, 6.0], "carried");
        r.wm.end_floating_drag(b);
        assert_eq!(r.wm.snap.snapped.is_some(), snaps);
        let mut reach = 60.0;
        for frame in 0..90 {
            r.pass(16);
            let off = cast_off(&r, b);
            assert!(off < 0.1, "snaps {snaps}, frame {frame}: {off} px off");
            let now = r.shadows(b)[0];
            assert!(now <= reach, "snaps {snaps}, frame {frame}: it grows");
            reach = now;
        }
        assert_eq!(r.shadows(b), [26.0, 3.0]);
        assert!(r.still());
    }
}

#[test]
fn an_urgent_ring_comes_to_rest() {
    let mut r = Rig::new(true);
    let a = r.open("a");
    r.open("b");
    r.pass(1500);
    assert!(r.still(), "nothing moves after the windows opened");

    r.wm.set_urgent(a, true);
    r.draw();
    r.pass(500);
    assert!(!r.still() && r.ring(a) < 0.5, "{}", r.ring(a));
    r.pass(2000);
    assert!(r.still(), "two breaths and no more");
    assert_eq!(r.ring(a), 1.0);
}

#[test]
fn a_ring_fades_and_never_flies() {
    let mut r = Rig::new(true);
    let a = r.open("a");
    let b = r.open("b");
    r.pass(1500);
    r.run("focus left");
    r.pass(64);
    let (new, old) = (r.ring(a), r.ring(b));
    assert!(new > 0.0 && new < 1.0 && old > 0.0 && old < 1.0);
    r.pass(200);
    assert_eq!((r.ring(a), r.ring(b)), (1.0, 0.0));
    assert!(r.still());
}

#[test]
fn a_ring_out_of_sight_does_not_fade() {
    let mut r = Rig::new(true);
    let _a = r.open("a");
    let b = r.open("b");
    r.run("workspace number 2");
    let _c = r.open("c");
    r.run("workspace number 1");
    r.pass(1500);
    assert_eq!(r.ring(b), 1.0);
    // Away from it, once the workspace has gone, the ring of `b` has nothing to show: no frames
    // for it.
    r.run("workspace number 2");
    r.pass(1500);
    assert!(r.still(), "nothing fades that nobody sees");
    // Back: it fades in as before, and comes to rest.
    r.run("workspace number 1");
    r.pass(64);
    let ring = r.ring(b);
    assert!(ring > 0.0 && ring < 1.0, "fades in: {ring}");
    r.pass(1500);
    assert_eq!(r.ring(b), 1.0);
    assert!(r.still());
}

#[test]
fn titles_are_one_piece_of_glass_over_the_window() {
    let mut r = Rig::new(true);
    r.open("one");
    r.run("layout tabbed");
    let two = r.open("two");
    r.pass(1500);
    let glass = r.glass();
    assert_eq!(glass.len(), 1, "{glass:?}");
    assert_eq!(glass[0].h, 32.0);
    let window = r.wm.window_rect(two).expect("placed");
    let gap = window.y - glass[0].bottom();
    assert_eq!(gap, 2.0, "{window:?} {glass:?}");
    let pills = r.nodes().into_iter().filter_map(|n| match n.kind {
        SceneNodeKind::TabSlot { active, color, .. } => Some((active, color.a, n.local_rect.h)),
        _ => None,
    });
    let mut pills: Vec<_> = pills.collect();
    pills.sort_by_key(|p| p.0);
    assert_eq!(pills.len(), 2);
    assert_eq!((pills[0].1, pills[0].2, pills[1].2), (0.0, 24.0, 24.0));
    assert!(pills[1].1 > 0.0);

    r.run("focus left");
    assert_eq!(
        r.fx.closing_animation_count(),
        0,
        "another tab shows in one frame"
    );
    r.pass(200);
    assert!(r.still());
}

#[test]
fn a_resize_key_shows_the_size_for_a_moment() {
    let mut r = Rig::new(true);
    r.open("a");
    r.open("b");
    r.pass(1500);
    assert!(r.texts().is_empty());
    r.run("resize grow width 40 px");
    r.pass(100);
    let texts = r.texts();
    assert!(texts.iter().any(|t| t.contains('×')), "{texts:?}");
    assert!(texts.iter().any(|t| t.ends_with('%')), "{texts:?}");
    r.pass(2000);
    assert!(r.texts().is_empty() && r.glass().is_empty());
    assert!(r.still());
}

/// How much heavier the ring of `window` is at the left, top, right and bottom.
fn heavy(r: &Rig, window: WindowId) -> [f32; 4] {
    let id = r.fx.border_node_for_window(window).expect("drawn");
    match &r.scene.get(id).expect("in the scene").kind {
        SceneNodeKind::HaloOutline { heavy, .. } => heavy.as_ref().map_or([0.0; 4], |h| h.by),
        other => panic!("the ring is a line, not {other:?}"),
    }
}

const NONE: [f32; 4] = [0.0; 4];
const RIGHT: [f32; 4] = [0.0, 0.0, 4.0, 0.0];
const BELOW: [f32; 4] = [0.0, 0.0, 0.0, 4.0];

#[test]
fn a_split_shows_where_the_next_window_opens_for_a_moment() {
    let mut r = Rig::new(true);
    r.open("a");
    let b = r.open("b");
    r.pass(3000);
    assert!(r.still());
    let nodes = r.scene.nodes.len();
    assert_eq!(heavy(&r, b), NONE, "nobody chose a split");

    r.run("splitv");
    r.pass(100);
    let coming = heavy(&r, b);
    assert!(coming[3] > 0.2 && coming[3] < 3.8, "{coming:?}");
    r.pass(900);
    assert!((heavy(&r, b)[3] - 4.0).abs() < 0.1);
    r.pass(1500);
    assert_eq!(heavy(&r, b), NONE);
    assert_eq!(r.scene.nodes.len(), nodes, "it leaves nothing behind");
    assert!(r.still(), "nothing runs once it is gone");

    // The same choice again is an answer again.
    r.run("splitv");
    r.pass(500);
    assert!(heavy(&r, b)[3] > 3.0);
    r.pass(3000);
    // The split is there still, and that alone shows nothing.
    r.run("focus left");
    r.run("focus right");
    r.pass(300);
    assert_eq!(heavy(&r, b), NONE);
}

#[test]
fn the_heavy_side_goes_round_the_corner_and_turns_back_where_it_is() {
    let mut r = Rig::new(true);
    r.open("a");
    let b = r.open("b");
    r.pass(3000);
    r.run("splith");
    r.pass(600);
    assert!(heavy(&r, b)[2] > 3.5);
    let mut last = heavy(&r, b);
    for line in ["splitv", "splith", "splitv"] {
        r.run(line);
        for _ in 0..6 {
            let now = heavy(&r, b);
            for (now, last) in now.into_iter().zip(last) {
                assert!((now - last).abs() < 0.9, "a jump: {last} to {now}");
            }
            last = now;
            r.pass(16);
        }
        let [_, _, right, below] = last;
        assert!(
            right > 0.1 && below > 0.1,
            "on both sides of the corner: {last:?}"
        );
    }
}

#[test]
fn the_heavy_side_goes_when_the_next_window_opens_or_the_focus_moves() {
    for line in [
        None,
        Some("focus left"),
        Some("layout tabbed"),
        Some("floating enable"),
    ] {
        let mut r = Rig::new(true);
        r.open("a");
        let b = r.open("b");
        r.pass(3000);
        r.run("splitv");
        r.pass(500);
        assert!(heavy(&r, b)[3] > 3.0);
        match line {
            Some(line) => r.run(line),
            None => {
                r.open("c");
            }
        }
        r.pass(700);
        assert_eq!(heavy(&r, b), NONE, "{line:?}");
        r.pass(3000);
        assert!(r.still());
    }
}

#[test]
fn a_lone_window_has_a_ring_while_it_shows_where_the_next_one_opens() {
    let mut r = Rig::new(true);
    let a = r.open("a");
    r.pass(1000);
    assert_eq!(r.ring(a), 0.0);
    r.run("layout toggle split");
    r.pass(600);
    assert_eq!(r.ring(a), 1.0);
    assert!(heavy(&r, a)[3] > 3.0);
    r.pass(3000);
    assert_eq!((r.ring(a), heavy(&r, a)), (0.0, NONE));
}

#[test]
fn without_animations_the_heavy_side_is_there_at_once_and_goes_at_once() {
    let mut r = Rig::new(false);
    r.open("a");
    let b = r.open("b");
    r.run("splitv");
    assert_eq!(heavy(&r, b), BELOW);
    r.run("splith");
    assert_eq!(heavy(&r, b), RIGHT);
    r.pass(1500);
    assert_eq!(heavy(&r, b), NONE);
    assert!(r.still());
}

/// Another palette, as when the desktop turns light: every ring gets there, and then nothing runs.
#[test]
fn other_colours_fade_in_and_come_to_rest() {
    const LIGHT_RING: Srgba = Srgba::new(0.1, 0.3, 0.2, 1.0);
    let mut r = Rig::new(true);
    r.open("a");
    let b = r.open("b");
    r.pass(3000);
    assert!(r.still());
    let color = |r: &Rig| {
        let id = r.fx.border_node_for_window(b).expect("drawn");
        match r.scene.get(id).expect("in the scene").kind {
            SceneNodeKind::HaloOutline { color, .. } => color,
            _ => panic!("the ring is a line"),
        }
    };
    let titles = r.fx.config.titles.as_mut().expect("titles");
    titles.focused.child_border = LIGHT_RING;
    r.draw();
    assert!(!r.still());
    r.pass(160);
    assert!(!r.still());
    let half = color(&r);
    assert!(half != RING.to_linear() && half != LIGHT_RING.to_linear());
    r.pass(360);
    assert_eq!(color(&r), LIGHT_RING.to_linear());
    assert!(r.still());
}

#[test]
fn the_look_is_drawn_the_same_when_nothing_changed() {
    let mut r = Rig::new(true);
    r.open("a");
    r.run("layout tabbed");
    r.open("b");
    r.run("splitv");
    r.run("sticky enable");
    r.pass(3000);
    let before = r.scene.collect_paint_order().to_vec();
    r.now += 60_000;
    r.draw();
    assert_eq!(before, r.scene.collect_paint_order().to_vec());
}

/// What a setting changes, and that it leaves the rest alone.
mod settings {
    use poise_scene::{BufferHandle, SceneNodeId};
    use poise_types::{
        CornerShape, MotionTime, NextWindow, ShadowsUnder, TabStyle, TitleClass, Tone,
    };

    use super::*;

    impl Rig {
        /// Another config, as a command or a reload makes it.
        fn set(&mut self, change: impl FnOnce(&mut ReconcilerConfig)) {
            change(&mut self.fx.config);
            self.draw();
        }

        fn edge(&mut self, change: impl FnOnce(&mut poise_types::EdgeSettings)) {
            self.set(|c| change(&mut c.edge.settings));
        }

        /// Every app draws at the size it has now.
        fn commit(&mut self) {
            let windows: Vec<_> = self.wm.window_to_node.keys().copied().collect();
            for window in windows {
                let Some(surface) = self.fx.surface_for_window(window) else {
                    continue;
                };
                let size = self.wm.window_rect(window).expect("placed");
                self.now += 1;
                let buffer = BufferHandle {
                    id: self.now * 1000 + window.raw(),
                    width: size.w as u32 - 4,
                    height: size.h as u32 - 4,
                    opaque: true,
                    generation: 1,
                    turn: OutputTransform::Normal,
                };
                let surfaces = &mut self.scene.surfaces;
                surfaces.commit_buffer(surface, Some(buffer), vec![]);
            }
            self.draw();
        }

        fn node(&self, id: Option<SceneNodeId>) -> &SceneNode {
            self.scene.get(id.expect("drawn")).expect("in the scene")
        }

        fn group(&self, window: WindowId) -> &SceneNode {
            self.node(self.fx.group_node_for_window(window))
        }

        /// Colour of what lies over the content of `window`, and its strength as a config says it.
        fn dim(&self, window: WindowId) -> Option<poise_math::LinearRgba> {
            let strength = |mix: f32| {
                let kept = poise_math::LinearRgba::new(1.0 - mix, 0.0, 0.0, 1.0);
                ((1.0 - kept.to_srgba().r) * 1000.0).round() / 1000.0
            };
            self.parts(window).into_iter().find_map(|n| match n.kind {
                SceneNodeKind::SolidRect { color } => Some(poise_math::LinearRgba {
                    a: strength(n.opacity),
                    ..color
                }),
                _ => None,
            })
        }

        /// The thin lines of `window`.
        fn lines(&self, window: WindowId) -> usize {
            let thin = |n: &&&SceneNode| matches!(n.kind, SceneNodeKind::HaloOutline { thickness, .. } if thickness == 1.0);
            self.parts(window).iter().filter(thin).count()
        }
    }

    #[test]
    fn a_lone_window_can_have_a_ring() {
        let mut r = Rig::new(false);
        let a = r.open("a");
        assert_eq!(r.ring(a), 0.0);
        r.edge(|e| e.lone_ring = true);
        assert_eq!(r.ring(a), 1.0);
        r.edge(|e| e.lone_ring = false);
        assert_eq!(r.ring(a), 0.0);
    }

    #[test]
    fn without_lines_only_the_ring_is_left() {
        let mut r = Rig::new(false);
        let (a, b) = (r.open("a"), r.open("b"));
        assert_eq!((r.lines(a), r.lines(b)), (2, 1));
        r.edge(|e| e.lines = false);
        assert_eq!((r.lines(a), r.lines(b)), (0, 0));
        assert_eq!(r.ring(b), 1.0);
    }

    #[test]
    fn the_tone_can_be_chosen() {
        let mut r = Rig::new(false);
        let a = r.open("a");
        r.open("b");
        let line = |r: &Rig| {
            r.parts(a).iter().find_map(|n| match n.kind {
                SceneNodeKind::HaloOutline { color, .. } => Some(color),
                _ => None,
            })
        };
        let dark = line(&r);
        r.edge(|e| e.tone = Tone::Dark);
        assert_eq!(line(&r), dark, "the colours of the test are dark ones");
        r.edge(|e| e.tone = Tone::Light);
        assert_ne!(line(&r), dark);
    }

    #[test]
    fn tiles_can_have_a_shadow() {
        let mut r = Rig::new(false);
        let (a, b) = (r.open("a"), r.open("b"));
        assert!(r.shadows(a).is_empty());
        r.edge(|e| e.shadows_under = ShadowsUnder::All);
        assert_eq!((r.shadows(a).len(), r.shadows(b).len()), (2, 2));
        r.run("[app_id=a] shadows disable");
        assert!(r.shadows(a).is_empty(), "a window's own setting wins");
        r.set(|c| c.edge.shadows = false);
        assert!(r.shadows(b).is_empty(), "`shadows disable` wins");
    }

    #[test]
    fn solid_tabs_have_the_colours_of_the_config() {
        let mut r = Rig::new(false);
        r.open("a");
        r.open("b");
        r.run("layout tabbed");
        assert_eq!(r.glass().len(), 1);
        let texts = r.texts();
        r.edge(|e| e.tabs = TabStyle::Solid);
        assert!(r.glass().is_empty());
        assert_eq!(r.texts(), texts);
        let fills: Vec<_> = r
            .nodes()
            .into_iter()
            .filter_map(|n| match n.kind {
                SceneNodeKind::TabSlot { color, focused, .. } => Some((focused, color)),
                _ => None,
            })
            .collect();
        let titles = r.fx.config.titles.expect("set");
        for (focused, color) in fills {
            if focused {
                let wanted = titles.colors(TitleClass::Focused).background.to_linear();
                assert_eq!(color, wanted);
            } else {
                assert_eq!(color.a, 0.0, "the bar shows");
            }
        }
        r.edge(|e| e.tabs = TabStyle::Glass);
        assert_eq!(r.glass().len(), 1);
    }

    #[test]
    fn the_mark_for_the_next_window_can_stay_away_or_stay() {
        let mut r = Rig::new(true);
        r.open("a");
        let b = r.open("b");
        r.pass(3000);
        r.edge(|e| e.next_window = NextWindow::Off);
        r.run("splitv");
        r.pass(500);
        assert_eq!(heavy(&r, b), NONE);

        r.edge(|e| e.next_window = NextWindow::Always);
        r.pass(5000);
        assert!((heavy(&r, b)[3] - 4.0).abs() < 0.1);
        assert!(r.still(), "it stays without a frame");
        r.run("focus left");
        r.pass(1500);
        assert_eq!(heavy(&r, b), NONE);
        r.run("focus right");
        r.pass(1500);
        assert!(heavy(&r, b)[3] > 3.9);

        r.edge(|e| e.next_window = NextWindow::For(200.0));
        r.pass(1500);
        assert_eq!(heavy(&r, b), NONE);
        assert!(r.still());
        r.run("splitv");
        r.pass(100);
        r.edge(|e| e.next_window = NextWindow::Off);
        r.pass(1500);
        assert_eq!(heavy(&r, b), NONE);
        assert!(r.still());
    }

    #[test]
    fn windows_without_the_focus_can_be_dimmed() {
        let mut r = Rig::new(true);
        let (a, b) = (r.open("a"), r.open("b"));
        r.pass(3000);
        let nodes = r.scene.nodes.len();
        r.set(|c| c.edge.dim.amount = 0.4);
        r.pass(60);
        let coming = r.dim(a).expect("dimmed").a;
        assert!(coming > 0.0 && coming < 0.4, "{coming}");
        r.pass(300);
        assert_eq!(r.dim(a).map(|c| c.a), Some(0.4));
        assert_eq!(r.dim(b), None);
        assert_eq!(r.scene.nodes.len(), nodes + 1);
        assert!(r.still());

        r.run("focus left");
        r.pass(300);
        assert_eq!((r.dim(a), r.dim(b).map(|c| c.a)), (None, Some(0.4)));
        r.run("[app_id=b] dim_inactive 0.7");
        r.pass(300);
        assert_eq!(r.dim(b).map(|c| c.a), Some(0.7));
        r.wm.set_urgent(b, true);
        r.pass(3000);
        let red = r.dim(b).expect("dimmed");
        assert!(red.r > 0.1 && red.g == 0.0, "{red:?}");
        r.wm.set_urgent(b, false);

        // Halfway to nothing, and at once.
        r.run("[app_id=b] dim_inactive 0");
        r.set(|c| c.edge.settings.animation.ring = Some(MotionTime(0.0)));
        assert_eq!(r.dim(b), None);
        assert_eq!(
            r.scene.nodes.len(),
            nodes,
            "no node for a setting that is off"
        );
    }

    #[test]
    fn a_window_can_be_see_through() {
        let mut r = Rig::new(false);
        let (a, b) = (r.open("a"), r.open("b"));
        r.commit();
        r.run("opacity 0.5");
        let surface = |r: &Rig, w| r.node(r.fx.node_for_window(w)).opacity;
        assert_eq!((surface(&r, a), surface(&r, b)), (1.0, 0.5));
        assert_eq!((r.ring(b), r.group(b).opacity), (0.5, 1.0));
        r.run("opacity plus 0.25");
        assert_eq!(surface(&r, b), 0.75);
        assert!(
            r.wm.run_commands("opacity plus 1").1[0].is_err(),
            "too much"
        );
        r.run("opacity 1");
        assert_eq!((surface(&r, b), r.ring(b)), (1.0, 1.0));
    }

    #[test]
    fn corners_can_differ_by_window() {
        let mut r = Rig::new(false);
        let (a, b) = (r.open("a"), r.open("b"));
        let corner = |r: &Rig, w| r.group(w).clip.map_or(0.0, |c| c.radius);
        r.run("[app_id=b] corner_radius 4");
        assert_eq!((corner(&r, a), corner(&r, b)), (16.0, 4.0));
        r.run("[app_id=b] corner_radius 0");
        assert_eq!(corner(&r, b), 0.0);
        r.set(|c| c.corner_exponent = CornerShape::SQUIRCLE.0);
        assert_eq!(r.group(a).clip.expect("round").exponent, 3.2);
    }

    type Change = Box<dyn Fn(&mut ReconcilerConfig)>;

    /// How an animation is turned off: by itself, or with all of them.
    fn off(kind: &str) -> [Change; 2] {
        let kind = kind.to_owned();
        [
            Box::new(move |c| {
                let set = &mut c.edge.settings.animation;
                *match kind.as_str() {
                    "open" => &mut set.open,
                    "close" => &mut set.close,
                    _ => &mut set.moving,
                } = Some(MotionTime(0.0));
            }),
            // What the shell makes of `animation_duration_ms 0`.
            Box::new(|c| {
                c.animation_duration_ms = 0.0;
                c.animate_layout = false;
            }),
        ]
    }

    #[test]
    fn opening_turned_off_halfway_is_over() {
        for change in off("open") {
            let mut r = Rig::new(true);
            r.open("a");
            let b = r.open("b");
            r.commit();
            r.pass(64);
            assert!(r.group(b).opacity < 1.0, "it opens");
            r.set(change);
            assert_eq!(r.group(b).opacity, 1.0);
            assert_eq!(r.group(b).transform, poise_math::Mat4::IDENTITY);
            // Another one is there at once.
            let c = r.open("c");
            r.commit();
            assert_eq!(r.group(c).opacity, 1.0);
        }
    }

    #[test]
    fn closing_turned_off_halfway_is_over() {
        for change in off("close") {
            let mut r = Rig::new(true);
            r.open("a");
            let b = r.open("b");
            r.commit();
            r.pass(1000);
            let nodes = r.scene.nodes.len();
            r.wm.close_window(b);
            r.draw();
            r.pass(48);
            assert_eq!(r.fx.closing_animation_count(), 1, "it closes");
            r.set(change);
            assert_eq!(r.fx.closing_animation_count(), 0);
            assert!(r.scene.nodes.len() < nodes, "nothing of it is left");
        }
    }

    /// The picture is never stretched meanwhile: the node takes the new size, and the app's old
    /// buffer is drawn in it at its own (`never_stretch.rs`).
    #[test]
    fn moving_turned_off_halfway_is_there() {
        for change in off("move") {
            let mut r = Rig::new(true);
            let a = r.open("a");
            r.open("b");
            r.commit();
            r.pass(1000);
            r.commit();
            r.pass(1000);
            r.run("layout toggle split");
            r.pass(64);
            let goal = r.wm.window_rect(a).expect("placed");
            assert_ne!(r.group(a).local_rect, goal, "it moves");
            r.set(change);
            assert_eq!(r.group(a).local_rect, goal);
            assert!(!r.scene.has_active_animations());
            assert!(!r.fx.has_active_resize_crossfade(a));
            r.pass(3000);
            assert!(r.still());
        }
    }

    #[test]
    fn a_time_for_moving_is_the_time() {
        for ms in [100.0, 400.0] {
            let spring = poise_math::SpringConfig::critically_damped_in(ms);
            let mut s = poise_math::Spring::new(0.0, spring);
            s.set_target(1000.0);
            s.step(ms / 1000.0);
            assert!((1000.0 - s.value_f32()).abs() <= 0.6, "{}", s.value_f32());
            let mut early = poise_math::Spring::new(0.0, spring);
            early.set_target(1000.0);
            early.step(ms / 1000.0 * 0.8);
            assert!((1000.0 - early.value_f32()).abs() > 1.0);
        }
    }
}
