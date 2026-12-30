//! A workspace that goes to another output, as the look draws it frame by frame
//! (`src/passage.rs`): it travels whole, what it covers sinks, what it leaves rises, and all three
//! are one motion. And a switch of workspace on one output, which is the same without the traveller.

use std::collections::BTreeSet;

use poise_look_edge::{ReconcilerConfig, Surroundings};
use poise_math::Rect;
use poise_scene::{ResolvedNode, SceneGraph};
use poise_testkit::{LookRig, world_of};
use poise_types::WindowId;
use poise_wm::WmState;

const LEFT: Rect = Rect::new(0.0, 0.0, 1000.0, 600.0);
const RIGHT: Rect = Rect::new(1000.0, 0.0, 1600.0, 900.0);

struct Desk {
    wm: WmState,
    fx: LookRig,
    scene: SceneGraph,
    held: BTreeSet<WindowId>,
    now: u64,
}

/// What is drawn of a window: its place on the screens after all cuts, and how opaque it is.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Drawn {
    rect: Rect,
    opacity: f32,
    /// Its place in the order of painting.
    at: usize,
}

impl Desk {
    /// Workspace 1 (`under`) and 2 (`moved`, shown) on the left, 3 (`covered`) on the right.
    fn new(engine: Option<&str>) -> (Self, [Vec<WindowId>; 3]) {
        let mut wm = WmState::new();
        wm.add_output("L", LEFT, 1.0);
        wm.add_output("R", RIGHT, 1.0);
        let mut desk = Self {
            wm,
            fx: LookRig::new(ReconcilerConfig::default()),
            scene: SceneGraph::new(),
            held: BTreeSet::new(),
            now: 0,
        };
        desk.run("focus output R");
        desk.run("workspace 3");
        let covered = desk.open(&["c1", "c2"]);
        desk.run("focus output L");
        desk.run("workspace 1");
        let under = desk.open(&["u1"]);
        desk.run("workspace 2");
        if let Some(engine) = engine {
            desk.run(&format!("poise_engine {engine}"));
        }
        let moved = desk.open(&["m1", "m2", "m3"]);
        desk.rest();
        (desk, [under, moved, covered])
    }

    fn run(&mut self, command: &str) {
        for result in self.wm.run_commands(command).1 {
            assert!(result.is_ok(), "{command}: {result:?}");
        }
    }

    fn open(&mut self, names: &[&str]) -> Vec<WindowId> {
        let mut windows = Vec::new();
        for name in names {
            windows.push(self.wm.open_window(*name, "foot").0);
        }
        windows
    }

    /// One frame of the backend: the look, then the springs.
    fn frame(&mut self) {
        self.now += 16;
        let styles = self.fx.presence.styles(&self.wm);
        let outputs = self.wm.outputs.keys().copied();
        let metrics = self.fx.look.output_metrics(outputs);
        let (desktop, builds) = self
            .fx
            .cache
            .desktop_with_builds(&self.wm, metrics, &styles);
        let around = Surroundings {
            held: &self.held,
            layer_effects: &self.wm.layer_effects,
            put_away: &self.wm.put_away_marks,
        };
        let world = world_of(&self.wm);
        self.fx.look.reconcile_if_changed(
            builds,
            desktop,
            &world,
            &around,
            &mut self.scene,
            self.now,
        );
        self.scene.tick(1.0 / 60.0);
        self.scene.commit_damage_diff();
    }

    fn rest(&mut self) {
        for _ in 0..200 {
            self.frame();
        }
        assert!(!self.scene.has_active_animations());
    }

    /// `None`: nothing of it is on a screen.
    fn drawn(&self, window: WindowId) -> Option<Drawn> {
        let order = self.scene.collect_paint_order();
        let of = |n: &ResolvedNode| n.window_id() == Some(window);
        let at = order.iter().position(of)?;
        let node = &order[at];
        let screens = LEFT.union(RIGHT);
        let cut = node.clip_rect.unwrap_or(screens);
        let rect = node.world_bounds.intersection(cut)?;
        let opacity = node.opacity;
        (opacity > 0.0 && rect.w > 0.5).then_some(Drawn { rect, opacity, at })
    }

    /// Where `window` takes input, when that is not where it is drawn.
    fn input_at(&self, window: WindowId) -> Option<Rect> {
        let node = self.fx.node_for_window(window).expect("a node");
        self.scene.hit_place(node).map(|(_, place)| place)
    }
}

/// How far `now` is from `from` to `to`, by the left edge.
fn share(from: Rect, to: Rect, now: Rect) -> f32 {
    (now.x - from.x) / (to.x - from.x)
}

#[test]
fn the_three_parts_are_one_motion() {
    let (mut desk, [under, moved, covered]) = Desk::new(None);
    let before: Vec<Rect> = moved.iter().map(|w| desk.drawn(*w).unwrap().rect).collect();
    let rest = desk.drawn(covered[0]).unwrap().rect;
    assert!(desk.drawn(under[0]).is_none());

    desk.run("move workspace to output R");
    let mut film = Vec::new();
    for _ in 0..200 {
        desk.frame();
        let all = |of: &[WindowId]| of.iter().map(|w| desk.drawn(*w)).collect::<Vec<_>>();
        film.push((all(&under), all(&moved), all(&covered)));
    }
    let after: Vec<Rect> = moved.iter().map(|w| desk.drawn(*w).unwrap().rect).collect();
    assert!(after.iter().all(|r| RIGHT.intersection(*r) == Some(*r)));

    let mut last = 0.0;
    let mut seen_midway = false;
    for (i, (rises, travels, sinks)) in film.iter().enumerate() {
        // One sheet: every window has come equally far.
        let shares: Vec<f32> = (0..3)
            .map(|w| share(before[w], after[w], travels[w].unwrap().rect))
            .collect();
        let t = shares[0];
        assert!(
            shares.iter().all(|s| (s - t).abs() < 0.01),
            "frame {i}: {shares:?}"
        );
        assert!(t >= last - 1e-3, "frame {i}: back from {last} to {t}");
        last = t;
        // The others have come as far.
        let up = rises[0].map_or(0.0, |d| d.opacity);
        let down = sinks[0].map_or(0.0, |d| d.opacity);
        assert!((up - t).abs() < 0.03, "frame {i}: rises {up} of {t}");
        assert!(
            (down - (1.0 - t)).abs() < 0.03,
            "frame {i}: sinks {down} of {t}"
        );
        if t > 0.3 && t < 0.7 {
            seen_midway = true;
            let (up, down) = (rises[0].unwrap(), sinks[0].unwrap());
            assert!(LEFT.intersection(up.rect) == Some(up.rect));
            assert!(RIGHT.intersection(down.rect) == Some(down.rect));
            assert!(down.rect.w < rest.w && down.rect.w > rest.w * 0.9);
            for window in travels.iter().flatten() {
                assert!(window.at > up.at && window.at > down.at, "frame {i}");
            }
        }
    }
    assert!(seen_midway && last > 0.999, "{last}");
    // At rest nothing is left of it.
    let (rises, _, sinks) = film.last().unwrap();
    assert_eq!(rises[0].unwrap().opacity, 1.0);
    assert!(sinks.iter().all(Option::is_none));
    assert!(
        desk.wm
            .workspaces
            .keys()
            .all(|ws| { desk.fx.space_group((*ws).into()).is_none() })
    );
}

#[test]
fn nothing_starts_before_the_clients_are_ready() {
    let (mut desk, [under, moved, covered]) = Desk::new(None);
    let before =
        [moved[0], moved[2], covered[0]].map(|w| desk.drawn(w).map(|d| (d.rect, d.opacity)));
    desk.run("move workspace to output R");
    desk.held.insert(moved[1]);
    for _ in 0..8 {
        desk.frame();
        let now =
            [moved[0], moved[2], covered[0]].map(|w| desk.drawn(w).map(|d| (d.rect, d.opacity)));
        assert_eq!(now, before);
        assert!(desk.drawn(under[0]).is_none());
    }
    desk.held.clear();
    desk.frame();
    assert!(desk.drawn(moved[0]).unwrap().rect.x > before[0].unwrap().0.x);
    assert!(desk.drawn(covered[0]).unwrap().opacity < 1.0);
    assert!(desk.drawn(under[0]).unwrap().opacity > 0.0);
}

#[test]
fn turned_round_midway_it_goes_back_from_where_it_is() {
    let (mut desk, [under, moved, covered]) = Desk::new(None);
    let home = desk.drawn(moved[0]).unwrap().rect;
    desk.run("move workspace to output R");
    for _ in 0..6 {
        desk.frame();
    }
    let see = |desk: &Desk| {
        let of = |w| desk.drawn(w).map_or(0.0, |d: Drawn| d.opacity);
        (
            desk.drawn(moved[0]).unwrap().rect.x,
            of(under[0]),
            of(covered[0]),
        )
    };
    let mut last = see(&desk);
    desk.run("move workspace to output L");
    for i in 0..200 {
        desk.frame();
        let now = see(&desk);
        assert!(
            (now.0 - last.0).abs() < 260.0,
            "frame {i}: {last:?} to {now:?}"
        );
        assert!(
            (now.1 - last.1).abs() < 0.2,
            "frame {i}: {last:?} to {now:?}"
        );
        assert!(
            (now.2 - last.2).abs() < 0.2,
            "frame {i}: {last:?} to {now:?}"
        );
        last = now;
    }
    assert!((last.0 - home.x).abs() < 0.5);
    assert_eq!((last.1, last.2), (0.0, 1.0));
}

#[test]
fn a_strip_travels_with_what_cuts_it() {
    let (mut desk, [_, moved, _]) = Desk::new(Some("scrolling"));
    let on = |desk: &Desk| -> Vec<Rect> {
        let drawn = moved.iter().filter_map(|w| desk.drawn(*w));
        drawn.map(|d| d.rect).collect()
    };
    let bounds = |rects: &[Rect]| rects.iter().copied().reduce(Rect::union).unwrap();
    let start = bounds(&on(&desk));
    assert!(LEFT.intersection(start) == Some(start));
    desk.run("move workspace to output R");
    let mut last = start;
    let mut between = 0;
    for i in 0..200 {
        desk.frame();
        let now = bounds(&on(&desk));
        // Never wider than an output, and never a part of it ahead on the other one.
        assert!(now.w <= RIGHT.w + 1.0, "frame {i}: {now:?}");
        assert!(now.x >= last.x - 1.0, "frame {i}: {last:?} to {now:?}");
        assert!(
            now.right() - last.right() < 420.0,
            "frame {i}: {last:?} to {now:?}"
        );
        between += usize::from(now.x < 990.0 && now.right() > 1010.0);
        last = now;
    }
    assert!(between >= 3, "it is seen on its way: {between}");
    assert!(RIGHT.intersection(last) == Some(last), "{last:?}");
}

/// Both stay around the middle of their screen: neither comes from a side.
#[test]
fn a_switch_fades_one_out_and_the_other_in() {
    let (mut desk, [under, moved, covered]) = Desk::new(None);
    let home = desk.drawn(moved[0]).unwrap().rect;
    let (mut out, mut into) = (1.0, 0.0);
    desk.run("workspace 1");
    let mut film = Vec::new();
    for i in 0..60 {
        desk.frame();
        let (up, down) = (desk.drawn(under[0]), desk.drawn(moved[0]));
        let (up_now, down_now) = (
            up.map_or(0.0, |d| d.opacity),
            down.map_or(0.0, |d| d.opacity),
        );
        assert!(
            up_now >= into && up_now - into < 0.25,
            "frame {i}: {film:?}"
        );
        assert!(
            down_now <= out && out - down_now < 0.25,
            "frame {i}: {film:?}"
        );
        // As much as the one is there, the other is not.
        assert!(
            (up_now + down_now - 1.0).abs() < 0.02,
            "frame {i}: {film:?}"
        );
        if let Some(up) = up {
            assert!((up.rect.center().x - LEFT.center().x).abs() < 1.0, "{up:?}");
            assert!(up.rect.w >= LEFT.w * 0.9, "{up:?}");
        }
        if let Some(down) = down {
            assert!(home.expand(1.0).contains(down.rect.center()), "{down:?}");
            assert!(
                down.rect.w <= home.w && down.rect.w > home.w * 0.93,
                "{down:?}"
            );
        }
        assert_eq!(
            desk.drawn(covered[0]).unwrap().opacity,
            1.0,
            "another screen"
        );
        (into, out) = (up_now, down_now);
        film.push((into, out));
    }
    assert!((into, out) == (1.0, 0.0), "{film:?}");
    assert!(
        (film[2].0 > 0.05) && film[14].0 > 0.9,
        "at once, and quick: {film:?}"
    );
    desk.rest();
    let spaces = desk.wm.workspaces.keys();
    let mut groups = spaces.filter_map(|ws| desk.fx.space_group((*ws).into()));
    assert!(groups.next().is_none(), "at rest nothing is left of it");
}

#[test]
fn a_switch_on_the_way_goes_on_from_there() {
    let (mut desk, [under, moved, _]) = Desk::new(None);
    desk.run("workspace 4");
    let third = desk.open(&["t"]);
    desk.rest();
    let see = |desk: &Desk| {
        [under[0], moved[0], third[0]].map(|w| desk.drawn(w).map_or(0.0, |d| d.opacity))
    };
    let mut last = see(&desk);
    assert_eq!(last, [0.0, 0.0, 1.0]);
    for (to, frames) in [("1", 5), ("2", 4), ("1", 5), ("4", 3), ("2", 90)] {
        desk.run(&format!("workspace {to}"));
        for i in 0..frames {
            desk.frame();
            let now = see(&desk);
            for (was, is) in last.iter().zip(now) {
                assert!((was - is).abs() < 0.25, "to {to}, {i}: {last:?} to {now:?}");
            }
            last = now;
        }
    }
    assert_eq!(last, [0.0, 1.0, 0.0]);
}

#[test]
fn to_and_from_an_empty_workspace() {
    let (mut desk, [_, moved, _]) = Desk::new(None);
    for (to, range) in [("9", 0.1..0.95), ("2", 0.05..0.9)] {
        desk.run(&format!("workspace {to}"));
        for _ in 0..4 {
            desk.frame();
        }
        let midway = desk.drawn(moved[0]).unwrap().opacity;
        assert!(range.contains(&midway), "to {to}: {midway}");
        desk.rest();
    }
    assert_eq!(desk.drawn(moved[0]).unwrap().opacity, 1.0);
}

#[test]
fn what_is_sticky_stands_still_in_a_switch() {
    let (mut desk, _) = Desk::new(None);
    let pip = desk.open(&["pip"])[0];
    desk.run("floating enable, sticky enable");
    desk.rest();
    let before = desk.drawn(pip).map(|d| (d.rect, d.opacity));
    desk.run("workspace 1");
    for i in 0..60 {
        desk.frame();
        let now = desk.drawn(pip).map(|d| (d.rect, d.opacity));
        assert_eq!(now, before, "frame {i}");
    }
}

/// The new workspace, or the old one, goes to another place while things move there.
#[test]
fn a_switch_while_a_workspace_arrives() {
    let (mut desk, [under, moved, covered]) = Desk::new(None);
    desk.run("move workspace to output R");
    for _ in 0..4 {
        desk.frame();
    }
    let before = desk.drawn(covered[0]).unwrap().opacity;
    assert!(before < 1.0);
    desk.run("workspace 3");
    desk.frame();
    let now = desk.drawn(covered[0]).unwrap().opacity;
    assert!((now - before).abs() < 0.25, "{before} {now}");
    desk.rest();
    assert_eq!(desk.drawn(covered[0]).unwrap().opacity, 1.0);
    assert!(desk.drawn(moved[0]).is_none());
    assert_eq!(desk.drawn(under[0]).unwrap().opacity, 1.0);
}

#[test]
fn without_motion_it_is_a_cut() {
    let (mut desk, [under, moved, covered]) = Desk::new(None);
    desk.fx.look.config.animate_layout = false;
    desk.run("move workspace to output R");
    desk.frame();
    assert_eq!(desk.drawn(under[0]).unwrap().opacity, 1.0);
    assert!(desk.drawn(covered[0]).is_none());
    assert!(desk.drawn(moved[0]).unwrap().rect.x >= RIGHT.x);
    assert!(!desk.scene.has_active_animations());
}

#[test]
fn a_switch_without_motion_is_a_cut() {
    let (mut desk, [under, moved, _]) = Desk::new(None);
    desk.fx.look.config.animate_layout = false;
    desk.run("workspace 1");
    desk.frame();
    assert_eq!(desk.drawn(under[0]).unwrap().opacity, 1.0);
    assert!(desk.drawn(moved[0]).is_none());
    assert!(!desk.scene.has_active_animations());
}

#[test]
fn input_is_where_the_workspace_goes() {
    let (mut desk, [under, moved, covered]) = Desk::new(None);
    desk.run("move workspace to output R");
    desk.frame();
    for window in &moved {
        let place = desk.input_at(*window).expect("on its way");
        assert!(RIGHT.intersection(place) == Some(place), "{place:?}");
    }
    assert_eq!(desk.input_at(covered[0]), Some(Rect::ZERO));
    assert_eq!(desk.input_at(under[0]), None);
    desk.rest();
    for window in moved.iter().chain(&under).chain(&covered) {
        assert_eq!(desk.input_at(*window), None);
    }
}
