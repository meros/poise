//! The look "Edge, lift, glass" (`docs/LOOK_EDGE.md`): which window has a ring, what is lifted,
//! what its titles are, and that nothing is left moving once a change is over.

use poise_look_edge::{EdgeStyle, ReconcilerConfig};
use poise_math::{Rect, Srgba};
use poise_scene::{SceneGraph, SceneNode, SceneNodeKind};
use poise_testkit::LookRig;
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
    // Away from it, the ring of `b` has nothing to show: no frames for it.
    r.run("workspace number 2");
    assert!(r.still(), "nothing fades that nobody sees");
    // Back: it fades in as before, and comes to rest.
    r.run("workspace number 1");
    r.pass(64);
    let ring = r.ring(b);
    assert!(ring > 0.0 && ring < 1.0, "fades in: {ring}");
    r.pass(200);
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
