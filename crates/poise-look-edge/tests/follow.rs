//! Laws 8 and 10 of `docs/internals/LAYOUT_ENGINE.md` on random desktops: what is drawn never jumps,
//! goes straight to its goal from rest, and is a function of what was told and when, whatever
//! the frames were.

use std::collections::{BTreeMap, BTreeSet};

use poise_desktop::{Desktop, Item, Look, Motion, Panels};
use poise_look_edge::{ReconcilerConfig, Surroundings};
use poise_math::Rect;
use poise_scene::{BufferHandle, SceneGraph, SceneNodeId, SceneNodeKind};
use poise_shell::Edges;
use poise_testkit::{LookRig, world_of};
use poise_types::OutputTransform;
use poise_types::WindowId;
use poise_wm::WmState;
use proptest::prelude::*;

/// Sway commands, and what is no command: `@...`. `%` is a window that the test picks, that many
/// times out of all steps as it is here.
const STEPS: &[&str] = &[
    "@open",
    "@close",
    "@hold",
    "@hold",
    "@let-go",
    "@let-go",
    "@zoom",
    "@zoom",
    "@zoom",
    "[title=%] focus",
    "[title=%] focus",
    "[title=%] floating toggle",
    "[title=%] fullscreen toggle",
    "[title=%] move container to workspace 1",
    "[title=%] move container to workspace 2",
    "[title=%] move container to workspace 3",
    "move left",
    "move right",
    "move up",
    "move down",
    "move container to output right",
    "move workspace to output right",
    "focus output right",
    "workspace 1",
    "workspace 2",
    "workspace 3",
    "layout tabbed",
    "layout stacking",
    "layout toggle split",
    "splitv",
    "resize grow width 40 px",
    "resize shrink height 30 px",
    "move scratchpad",
    "scratchpad show",
    "poise_layout stack_zoom toggle",
    "poise_layout stack_zoom -10",
    "poise_engine master-stack",
    "poise_engine dwindle",
    "poise_engine scrolling",
    "poise_engine manual-tree",
];

/// The steps that lay out a workspace anew.
const LAYOUTS: &[&str] = &[
    "poise_engine master-stack",
    "poise_engine dwindle",
    "poise_engine scrolling",
    "poise_engine manual-tree",
    "layout toggle split",
];

/// The place, the size and the scroll each rest within a quarter of a pixel of their goals.
const REST: f32 = 0.8;

const LEFT: Rect = Rect::new(0.0, 0.0, 1000.0, 600.0);
const RIGHT: Rect = Rect::new(1000.0, 0.0, 1600.0, 900.0);

/// Something that happens: what, to which window, how many 60ths of a second after what came
/// before, and a number for what needs one.
type Step = (usize, usize, u32, f32);

fn steps(n: usize) -> impl Strategy<Value = Vec<Step>> {
    prop::collection::vec((0..STEPS.len(), 0..8_usize, 0..30_u32, 0.25..3.0_f32), 1..n)
}

/// `PROPTEST_CASES` asks for a longer run.
fn cases(usual: u32) -> u32 {
    let wanted = std::env::var("PROPTEST_CASES").ok();
    wanted.and_then(|n| n.parse().ok()).unwrap_or(usual)
}

struct Desk {
    wm: WmState,
    fx: LookRig,
    scene: SceneGraph,
    held: BTreeSet<WindowId>,
    windows: Vec<WindowId>,
    names: BTreeMap<WindowId, String>,
    opened: u64,
    /// What the look was told last.
    desktop: Desktop,
}

/// Where a window is drawn on screen, and how large its content.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Drawn {
    rect: Rect,
    scale: f32,
    parent: SceneNodeId,
}

impl Desk {
    fn new() -> Self {
        let mut wm = WmState::new();
        wm.add_output("L", LEFT, 1.0);
        wm.add_output("R", RIGHT, 1.0);
        let mut desk = Self {
            wm,
            fx: LookRig::new(ReconcilerConfig::default()),
            scene: SceneGraph::new(),
            held: BTreeSet::new(),
            windows: Vec::new(),
            names: BTreeMap::new(),
            opened: 0,
            desktop: Desktop::default(),
        };
        desk.wm.run_commands("focus output R; workspace 3");
        desk.open();
        desk.open();
        desk.wm.run_commands("focus output L; workspace 1");
        for _ in 0..4 {
            desk.open();
        }
        desk.rest();
        desk
    }

    fn open(&mut self) {
        let name = format!("w{}", self.opened);
        let window = self.wm.open_window(&name, "app").0;
        self.opened += 1;
        self.names.insert(window, name);
        self.windows.push(window);
        self.look();
        self.commit(window);
        self.look();
    }

    /// The client of `window` draws.
    fn commit(&mut self, window: WindowId) {
        let Some(surface) = self.fx.surface_for_window(window) else {
            return;
        };
        let size = self.wm.window_rect(window).unwrap_or(LEFT);
        let buffer = BufferHandle {
            id: self.opened * 100 + window.raw(),
            width: size.w as u32,
            height: size.h as u32,
            opaque: true,
            generation: 1,
            turn: OutputTransform::Normal,
        };
        (self.scene.surfaces).commit_buffer(surface, Some(buffer), vec![]);
    }

    fn step(&mut self, (what, pick, _, number): Step) {
        // Every third layout waits for its clients.
        if !STEPS[what].starts_with('@') && number > 2.1 {
            self.held = self.windows.iter().copied().collect();
        }
        let picked = (!self.windows.is_empty()).then(|| self.windows[pick % self.windows.len()]);
        match (STEPS[what], picked) {
            ("@open", _) => self.open(),
            ("@close", Some(window)) => {
                self.windows.retain(|w| *w != window);
                self.held.remove(&window);
                self.wm.close_window(window);
            }
            ("@hold", _) => self.held = self.windows.iter().copied().collect(),
            ("@let-go", _) => self.held.clear(),
            ("@zoom", Some(window)) => {
                let percent = number * 100.0;
                let command = format!(
                    "[title=^{}$] poise_window_zoom {percent}",
                    self.names[&window]
                );
                let (_, done) = self.wm.run_commands(&command);
                assert!(done.iter().all(Result::is_ok), "{command}: {done:?}");
            }
            (command, Some(window)) => {
                let command = command.replace('%', &format!("^{}$", self.names[&window]));
                self.wm.run_commands(&command);
            }
            _ => {}
        }
        self.look();
    }

    /// One pass of the look.
    fn look(&mut self) {
        let styles = self.fx.presence.styles(&self.wm);
        let outputs = self.wm.outputs.keys().copied();
        let metrics = self.fx.look.output_metrics(outputs);
        let desktop = self.fx.cache.desktop(&self.wm, metrics, &styles);
        self.desktop.clone_from(desktop);
        let around = Surroundings {
            held: &self.held,
            layer_effects: &self.wm.layer_effects,
            put_away: &self.wm.put_away_marks,
        };
        let (world, now) = (world_of(&self.wm), self.scene.now_ms());
        (self.fx.look).reconcile(&self.desktop, &world, &around, &mut self.scene, now);
    }

    /// A frame of the backend, `secs` after the last one.
    fn frame(&mut self, secs: f64) {
        self.scene.begin(secs);
        self.look();
        self.scene.advance();
        self.scene.commit_damage_diff();
    }

    fn rest(&mut self) {
        for _ in 0..400 {
            self.frame(1.0 / 60.0);
            if !self.scene.has_active_animations() && !self.fx.has_running_effects() {
                return;
            }
        }
        panic!("it never comes to rest");
    }

    /// The windows that show, where they are drawn.
    fn drawn(&self) -> BTreeMap<WindowId, Drawn> {
        let mut drawn = BTreeMap::new();
        for &window in &self.windows {
            let Some(group) = self.fx.group_node_for_window(window) else {
                continue;
            };
            let node = self.scene.get(group).expect("a node");
            let parent = node.parent.expect("a parent");
            let seen = self.scene.world_bounds(group).is_some() && self.shows(group);
            let (Some(frame), true) = (self.scene.frame(group), seen) else {
                continue;
            };
            let above = self.scene.world_transform(parent).expect("a transform");
            drawn.insert(
                window,
                Drawn {
                    rect: above.transform_rect_aabb(frame.rect()),
                    scale: above.approx_2d_scale().0 * frame.scale as f32,
                    parent,
                },
            );
        }
        drawn
    }

    fn shows(&self, node: SceneNodeId) -> bool {
        let mut at = Some(node);
        while let Some(node) = at.and_then(|id| self.scene.get(id)) {
            if !node.visible || node.opacity <= 0.0 {
                return false;
            }
            at = node.parent;
        }
        true
    }

    /// Windows whose place changes at once: that is what they were told.
    fn jumps(&self, before: &Desktop) -> BTreeSet<WindowId> {
        let at_once = |m: Motion| matches!(m, Motion::Jump | Motion::Follow);
        let windows = self.desktop.placements().filter(|p| {
            let was = before.placement(p.window);
            let moved = was.is_none_or(|b| b.outer != p.outer);
            let space = p.space.and_then(|s| self.desktop.space(s));
            let space_was = p.space.and_then(|s| before.space(s));
            let scrolled = match (space, space_was) {
                (Some(now), Some(was)) => now.view != was.view && at_once(now.view.motion),
                _ => false,
            };
            moved && at_once(p.motion) || scrolled
        });
        windows.map(|p| p.window).collect()
    }
}

fn edges(r: Rect) -> [f32; 4] {
    [r.x, r.y, r.right(), r.bottom()]
}

/// What was drawn in `before` is where it was, except `told`.
fn same(
    before: &BTreeMap<WindowId, Drawn>,
    after: &BTreeMap<WindowId, Drawn>,
    told: &BTreeSet<WindowId>,
    within: f32,
    what: &str,
) -> Result<(), TestCaseError> {
    for (window, a) in before {
        let Some(b) = after.get(window).filter(|_| !told.contains(window)) else {
            continue;
        };
        prop_assert!(
            a.rect.approx_eq(b.rect, within) && (a.scale - b.scale).abs() < 0.01,
            "{what}: {window:?} jumps from {a:?} to {b:?}"
        );
    }
    Ok(())
}

#[test]
fn a_scrolled_strip_waits_where_it_is_for_another_layout() {
    let mut desk = Desk::new();
    desk.wm.run_commands("poise_engine scrolling");
    desk.look();
    desk.rest();
    let before = desk.drawn();
    assert!(before.values().any(|d| d.rect.x < 0.0), "{before:?}");
    desk.held = desk.windows.iter().copied().collect();
    desk.wm.run_commands("poise_engine master-stack");
    for _ in 0..20 {
        desk.frame(1.0 / 60.0);
        same(&before, &desk.drawn(), &BTreeSet::new(), 0.6, "held").expect("it stands");
    }
    desk.held.clear();
    desk.rest();
    assert!(desk.drawn().values().all(|d| d.rect.x > -1.0));
}

fn goes_straight(script: Vec<Step>) -> Result<(), TestCaseError> {
    let mut desk = Desk::new();
    for step in script {
        let what = STEPS[step.0];
        desk.held.clear();
        desk.look();
        desk.rest();
        desk.step(step);
        let mut path = vec![desk.drawn()];
        for _ in 0..70 {
            desk.frame(1.0 / 60.0);
            path.push(desk.drawn());
        }
        let (first, last) = (&path[0], &path[path.len() - 1]);
        for (window, from) in first {
            let Some(to) = last.get(window) else { continue };
            let way: Vec<Drawn> = path.iter().filter_map(|p| p.get(window).copied()).collect();
            let own = way.iter().all(|d| d.parent == from.parent) && way.len() == path.len();
            let still = (to.scale / from.scale - 1.0).abs() < 1e-3;
            if !own || !still {
                continue;
            }
            for edge in 0..4 {
                let (a, b) = (edges(from.rect)[edge], edges(to.rect)[edge]);
                for pair in way.windows(2) {
                    let step = edges(pair[1].rect)[edge] - edges(pair[0].rect)[edge];
                    prop_assert!(
                        step * (b - a).signum() > -REST,
                        "{what}: edge {edge} of {window:?} turns back by {step} from {a} to {b}"
                    );
                }
            }
        }
    }
    Ok(())
}

fn other_frames(script: &[Step], uneven: &[f64]) -> Result<(), TestCaseError> {
    let slices = |n: usize| vec![1.0 / n as f64; n];
    let all: f64 = uneven.iter().sum();
    let uneven: Vec<f64> = uneven.iter().map(|u| u / all).collect();
    // One 20th of a second in so many frames.
    let ways = [slices(3), slices(6), slices(12), uneven, slices(1)];
    let mut told: Vec<Vec<BTreeMap<WindowId, Drawn>>> = Vec::new();
    for way in ways {
        let mut desk = Desk::new();
        let mut seen = Vec::new();
        for step in script {
            // It happens between two frames, and the next one shows it on its way.
            let mut waits = Some(f64::from(step.3) / 3.0 * 0.05);
            for _ in 0..=step.2 / 6 {
                let mut now = 0.0;
                for part in &way {
                    let secs = part * 0.05;
                    if let Some(at) = waits.take_if(|at| *at <= now + secs + 1e-9) {
                        desk.scene.begins_after(at - now);
                        desk.step(*step);
                    }
                    desk.frame(secs);
                    now += secs;
                }
                seen.push(desk.drawn());
            }
        }
        told.push(seen);
    }
    for way in &told[1..] {
        for (a, b) in told[0].iter().zip(way) {
            same(a, b, &BTreeSet::new(), 1.0, "other frames")?;
        }
    }
    Ok(())
}

/// Steps by what they are in [`STEPS`].
fn script(steps: &[(&str, usize, u32, f32)]) -> Vec<Step> {
    let named = |&(what, pick, wait, number): &(&str, usize, u32, f32)| {
        let index = STEPS.iter().position(|s| *s == what);
        (index.expect("a step"), pick, wait, number)
    };
    steps.iter().map(named).collect()
}

/// The strip scrolls as fast as the window grows.
#[test]
fn a_resize_key_moves_a_zoomed_window_with_its_strip() {
    let script = script(&[
        ("poise_engine scrolling", 0, 0, 0.25),
        ("@zoom", 5, 0, 0.25),
        ("resize grow width 40 px", 0, 0, 0.25),
    ]);
    goes_straight(script).expect("straight");
}

/// Something fullscreen covers a window that waits for its client. The window becomes fullscreen
/// itself, and its workspace leaves the screen: it goes along in every frame.
#[test]
fn a_covered_window_leaves_with_its_workspace_at_any_frame_rate() {
    let script = script(&[
        ("[title=%] fullscreen toggle", 2, 0, 0.25),
        ("move right", 0, 0, 0.25),
        ("@hold", 0, 0, 0.25),
        ("workspace 2", 0, 0, 0.25),
        ("[title=%] fullscreen toggle", 6, 0, 0.25),
    ]);
    other_frames(&script, &[0.05; 4]).expect("the same");
}

/// A window comes from a workspace that has just faded out: it was not seen there any more, also
/// when the last frame still had a trace of it.
#[test]
fn a_window_from_a_workspace_that_faded_out_does_not_come_from_there() {
    let script = script(&[
        ("workspace 2", 0, 18, 0.25),
        ("@hold", 0, 0, 0.25),
        ("@hold", 0, 0, 0.25),
        ("[title=%] move container to workspace 1", 0, 12, 0.25),
        ("[title=%] move container to workspace 2", 2, 0, 2.358_659_5),
    ]);
    other_frames(&script, &[0.05; 4]).expect("the same");
}

/// A window on its way to fullscreen waits for no client. One that has just arrived does, also
/// when no frame has shown it there yet.
#[test]
fn a_window_that_arrived_fullscreen_waits_for_its_client_at_any_frame_rate() {
    let script = script(&[
        ("[title=%] fullscreen toggle", 2, 24, 0.25),
        ("@hold", 0, 24, 0.25),
        ("move container to output right", 0, 0, 2.700_988_8),
    ]);
    other_frames(&script, &[0.05; 4]).expect("the same");
}

/// A resize key takes over the spring that a window still moves on, but not one that has done its
/// work, also when no frame has shown the end of it yet.
#[test]
fn a_resize_key_after_a_move_is_as_fast_at_any_frame_rate() {
    let script = script(&[
        ("move workspace to output right", 0, 18, 0.25),
        ("resize grow width 40 px", 0, 12, 1.924_146_9),
        ("@let-go", 0, 12, 0.25),
        ("resize grow width 40 px", 0, 0, 0.782_247_3),
    ]);
    other_frames(&script, &[0.05; 4]).expect("the same");
}

/// A window that something fullscreen covers is in its place at once. It does not go on gliding
/// there when it has to wait before a frame has shown it covered.
#[test]
fn a_window_covered_on_its_way_is_in_its_place_at_any_frame_rate() {
    let script = script(&[
        ("move left", 0, 0, 0.25),
        ("[title=%] fullscreen toggle", 3, 12, 2.061_154_6),
        ("[title=%] focus", 2, 0, 2.304_33),
    ]);
    other_frames(&script, &[0.05; 4]).expect("the same");
}

/// What shows when a workspace has left the screen grows into sight, also while its own windows
/// wait for their clients. It neither stays small and unseen nor is there at once.
#[test]
fn a_workspace_comes_into_sight_while_its_windows_wait() {
    let mut desk = Desk::new();
    let shows = desk.windows[2];
    desk.wm.run_commands("workspace 2");
    desk.open();
    desk.rest();
    let travels = desk.windows[desk.windows.len() - 1];
    desk.held = desk.windows.iter().copied().collect();
    desk.wm.run_commands("move workspace to output right");
    for _ in 0..10 {
        desk.frame(1.0 / 60.0);
    }
    // Only what went away has answered.
    desk.held.remove(&travels);
    let mut grows = Vec::new();
    for _ in 0..60 {
        desk.frame(1.0 / 60.0);
        grows.extend(desk.drawn().get(&shows).map(|d| d.scale));
    }
    let between = grows.iter().filter(|s| (0.945..0.995).contains(*s)).count();
    assert!(between > 4 && grows.ends_with(&[1.0]), "{grows:?}");
}

/// The same, as the random test found it: a window leaves such a workspace at its full size.
#[test]
fn a_window_leaves_a_workspace_that_has_come_into_sight_at_any_frame_rate() {
    let script = script(&[
        ("workspace 2", 0, 0, 0.25),
        ("[title=%] move container to workspace 2", 0, 6, 0.25),
        ("move workspace to output right", 0, 12, 2.574_188_2),
        ("move left", 0, 18, 0.25),
        ("[title=%] move container to workspace 2", 2, 0, 0.25),
    ]);
    other_frames(&script, &[0.05; 4]).expect("the same");
}

/// A strip waits for its clients, whether or not its workspace has just arrived on another output.
#[test]
fn a_strip_waits_after_a_move_to_another_output_at_any_frame_rate() {
    let script = script(&[
        ("move workspace to output right", 0, 60, 0.25),
        ("poise_engine scrolling", 0, 0, 2.4),
    ]);
    other_frames(&script, &[0.05; 4]).expect("the same");
}

/// What floats waits for the tiles only while their workspace goes to another output. That is over
/// when the last cross-fade is, also when no frame has shown its end yet.
#[test]
fn a_move_to_another_output_is_over_at_any_frame_rate() {
    // How far it goes in the frame after a key that comes `key` ms after the move.
    let goes_left = |key: u32, frame: f64| {
        let mut desk = Desk::new();
        desk.wm.run_commands("floating toggle");
        desk.look();
        desk.rest();
        let floats = (desk.desktop.placements())
            .find(|p| p.plan.states.tiled == Edges::NONE)
            .map(|p| p.window)
            .expect("it floats");
        desk.wm.run_commands("move workspace to output right");
        desk.look();
        let run = |desk: &mut Desk, ms: f64| {
            for _ in 0..(ms / frame).round() as u32 {
                desk.frame(frame / 1000.0);
            }
        };
        let key = f64::from(key);
        let last = (key / frame).floor() * frame;
        run(&mut desk, last);
        desk.scene.begins_after((key - last) / 1000.0);
        desk.held = desk.windows.iter().copied().collect();
        desk.held.remove(&floats);
        let before = desk.drawn()[&floats].rect.x;
        desk.wm.run_commands("move left 200 px");
        desk.look();
        run(&mut desk, (key / 50.0).ceil() * 50.0 + 50.0 - last);
        before - desk.drawn()[&floats].rect.x
    };
    for key in (505..700).step_by(10) {
        let (smooth, slow) = (goes_left(key, 50.0 / 12.0), goes_left(key, 50.0));
        assert!(
            (smooth - slow).abs() < 1.0,
            "{key} ms: {smooth} and {slow} px"
        );
    }
}

/// The windows of a workspace wait for their clients while it goes to another output or comes into
/// sight. Its strip is not scrolled away with them meanwhile.
#[test]
fn a_strip_waits_for_its_clients_also_while_its_workspace_moves() {
    for (from, to) in [
        ("workspace 1", "move workspace to output right"),
        ("workspace 2", "workspace 1"),
    ] {
        for frames in [1, 6, 12, 24] {
            let mut desk = Desk::new();
            desk.wm.run_commands(from);
            desk.look();
            desk.rest();
            desk.wm.run_commands(to);
            for _ in 0..frames {
                desk.frame(1.0 / 60.0);
            }
            let laid_out: Vec<_> = (desk.desktop.placements())
                .filter(|p| desk.desktop.is_visible(&Item::Window((*p).clone())))
                .map(|p| (p.window, p.outer))
                .collect();
            desk.held = desk.windows.iter().copied().collect();
            desk.wm.run_commands("poise_engine scrolling");
            for _ in 0..90 {
                desk.frame(1.0 / 60.0);
            }
            let drawn = desk.drawn();
            for (window, place) in laid_out {
                let now = drawn.get(&window).map(|d| d.rect);
                assert!(
                    now.is_some_and(|r| r.approx_eq(place, 1.0)),
                    "{to}, {frames} frames: {window:?} waits at {now:?}, not {place:?}"
                );
            }
            desk.held.clear();
            desk.look();
            desk.rest();
        }
    }
}

/// From here on `window` covers `screen` in every frame, while the clients wait and after that.
fn covers(desk: &mut Desk, window: WindowId, screen: Rect, what: &str) {
    for frame in 0..80 {
        if frame == 40 {
            desk.held.clear();
        }
        desk.frame(1.0 / 60.0);
        let now = desk.drawn().get(&window).map(|d| d.rect);
        assert!(
            now.is_some_and(|r| r.approx_eq(screen, 1.0)),
            "{what}, frame {frame}: {now:?}"
        );
    }
}

/// A strip on the left screen that is scrolled to its last window, at rest.
fn scrolled_strip() -> (Desk, WindowId) {
    let mut desk = Desk::new();
    desk.wm.run_commands("poise_engine scrolling");
    desk.look();
    desk.rest();
    let last = desk.windows[desk.windows.len() - 1];
    assert!(desk.desktop.placement(last).expect("placed").outer.x >= LEFT.w);
    (desk, last)
}

/// A strip waits for its clients where it is scrolled to. A window of it that becomes fullscreen
/// does not wait: it goes straight to its screen, covers it, and stays there when the strip moves.
#[test]
fn a_fullscreen_window_covers_its_screen_while_its_strip_waits() {
    for layout in ["nop", "poise_engine master-stack", "poise_engine dwindle"] {
        for pause in [0, 5, 60] {
            let (mut desk, last) = scrolled_strip();
            desk.held = desk.windows.iter().copied().collect();
            desk.wm.run_commands("fullscreen enable");
            let what = format!("{layout} after {pause} frames");
            let left = *desk.wm.outputs.keys().next().expect("an output");
            let mut from = desk.drawn()[&last].rect;
            for frame in 0..60 {
                if frame == pause {
                    desk.wm.run_commands(layout);
                }
                desk.frame(1.0 / 60.0);
                let panels = desk.fx.look.panels(left);
                assert!(
                    matches!(panels, None | Some(Panels::Under { z: 0.., .. })),
                    "{what}: {panels:?}"
                );
                let now = desk.drawn()[&last].rect;
                assert!(
                    now.x < from.x + REST && now.right() > LEFT.w - 1.0,
                    "{what}: {now:?}"
                );
                from = now;
            }
            desk.wm.run_commands(layout);
            covers(&mut desk, last, LEFT, &what);
        }
    }
    // As the random test found it: the strip was still on its way.
    let mut desk = Desk::new();
    for step in script(&[
        ("poise_engine scrolling", 0, 0, 0.25),
        ("[title=%] focus", 2, 0, 2.956),
        ("[title=%] fullscreen toggle", 2, 0, 0.25),
        ("poise_engine master-stack", 0, 0, 0.25),
    ]) {
        desk.step(step);
    }
    desk.held = desk.windows.iter().copied().collect();
    for _ in 0..60 {
        desk.frame(1.0 / 60.0);
    }
    let window = desk.windows[2];
    covers(&mut desk, window, LEFT, "on its way");
}

/// A window that leaves fullscreen while the strip waits goes to its place on screen at once, and
/// stays there when the strip scrolls.
#[test]
fn a_window_leaves_fullscreen_to_its_place_while_its_strip_waits() {
    for layout in ["nop", "poise_engine master-stack", "poise_engine dwindle"] {
        let (mut desk, last) = scrolled_strip();
        desk.wm.run_commands("fullscreen enable");
        desk.look();
        desk.rest();
        desk.held = desk.windows.iter().copied().collect();
        desk.wm.run_commands("fullscreen disable");
        desk.wm.run_commands(layout);
        for _ in 0..60 {
            desk.frame(1.0 / 60.0);
        }
        let p = desk.desktop.placement(last).expect("placed");
        let space = p.space.and_then(|s| desk.desktop.space(s)).expect("shown");
        let place = p.outer.translate(space.view.offset.x, space.view.offset.y);
        assert!(!p.in_fullscreen && place.right() <= LEFT.right() + 1.0);
        covers(&mut desk, last, place, layout);
    }
}

/// The workspace goes to another screen with a window that is fullscreen, or gets there.
#[test]
fn a_fullscreen_window_waits_whole_for_its_way_to_another_screen() {
    for on_its_way in [false, true] {
        let (mut desk, last) = scrolled_strip();
        if on_its_way {
            desk.held = desk.windows.iter().copied().collect();
        }
        desk.wm.run_commands("fullscreen enable");
        for _ in 0..60 {
            desk.frame(1.0 / 60.0);
        }
        desk.held = desk.windows.iter().copied().collect();
        desk.wm.run_commands("move workspace to output right");
        for frame in 0..40 {
            desk.frame(1.0 / 60.0);
            let now = desk.drawn()[&last].rect;
            assert!(now.approx_eq(LEFT, 1.0), "{on_its_way}, {frame}: {now:?}");
        }
        desk.held.clear();
        desk.look();
        desk.rest();
        covers(&mut desk, last, RIGHT, "arrived");
    }
}

/// A group has no titles in a strip. In a layout that shows them they are on the screen with the
/// fullscreen group, also while the strip waits.
#[test]
fn the_titles_of_a_fullscreen_group_are_on_its_screen_while_its_strip_waits() {
    let (mut desk, _) = scrolled_strip();
    desk.wm
        .run_commands("poise_engine manual-tree; splitv; layout tabbed");
    desk.open();
    desk.wm.run_commands("poise_engine scrolling");
    desk.look();
    desk.rest();
    desk.held = desk.windows.iter().copied().collect();
    desk.wm.run_commands("focus parent; fullscreen enable");
    desk.wm.run_commands("poise_engine manual-tree");
    for frame in 0..100 {
        if frame == 60 {
            desk.held.clear();
        }
        desk.frame(1.0 / 60.0);
        let order = desk.scene.collect_paint_order();
        let titles = order
            .iter()
            .filter(|n| matches!(n.kind, SceneNodeKind::TabSlot { .. }));
        let titles: Vec<Rect> = titles.map(|n| n.world_bounds).collect();
        let on_screen = |r: &Rect| r.x > -1.0 && r.right() < LEFT.right() + 1.0;
        assert!(
            titles.len() == 2 && titles.iter().all(on_screen),
            "frame {frame}: {titles:?}"
        );
    }
}

/// A dialog, or the window it belongs to, is fullscreen while the layout below changes.
#[test]
fn a_fullscreen_dialog_or_its_parent_stands_while_the_strip_waits() {
    for dialog_is_full in [false, true] {
        for all_wait in [false, true] {
            let (mut desk, parent) = scrolled_strip();
            desk.open();
            let dialog = desk.windows[desk.windows.len() - 1];
            desk.wm.set_transient_for(dialog, Some(parent));
            desk.look();
            desk.rest();
            let full = if dialog_is_full { dialog } else { parent };
            let wait = |desk: &mut Desk| {
                desk.held = desk.windows.iter().copied().collect();
                if !all_wait {
                    desk.held.remove(&dialog);
                }
            };
            wait(&mut desk);
            let title = desk.names[&full].clone();
            desk.wm
                .run_commands(&format!("[title=^{title}$] fullscreen enable"));
            desk.look();
            desk.wm.run_commands("poise_engine master-stack");
            for _ in 0..60 {
                desk.frame(1.0 / 60.0);
            }
            let what = format!("dialog {dialog_is_full}, all {all_wait}");
            covers(&mut desk, full, LEFT, &what);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(cases(48)))]

    /// No pass of the look moves anything: only time does, and the user's hand.
    #[test]
    fn nothing_jumps(script in steps(14)) {
        let mut desk = Desk::new();
        for step in script {
            let (before, was) = (desk.drawn(), desk.desktop.clone());
            desk.step(step);
            let told = desk.jumps(&was);
            same(&before, &desk.drawn(), &told, 0.6, STEPS[step.0])?;
            for _ in 0..step.2 {
                desk.scene.tick_f64(1.0 / 60.0);
                let before = desk.drawn();
                desk.look();
                same(&before, &desk.drawn(), &BTreeSet::new(), 0.6, "a frame")?;
            }
        }
        desk.held.clear();
        desk.look();
        desk.rest();
    }

    /// While the clients wait, another layout changes nothing: what is drawn goes on as if it had
    /// not been told. Only a window that leaves fullscreen does not wait, and goes to its new place.
    #[test]
    fn a_layout_that_waits_moves_nothing(
        script in steps(8),
        layout in prop::sample::select(LAYOUTS),
    ) {
        let (mut told, mut not_told) = (Desk::new(), Desk::new());
        for desk in [&mut told, &mut not_told] {
            for step in &script {
                desk.step(*step);
                for _ in 0..step.2 {
                    desk.frame(1.0 / 60.0);
                }
            }
            desk.held = desk.windows.iter().copied().collect();
            desk.look();
        }
        told.wm.run_commands(layout);
        let mut left = BTreeSet::new();
        for _ in 0..40 {
            told.frame(1.0 / 60.0);
            not_told.frame(1.0 / 60.0);
            let windows = told.desktop.placements();
            let leaves = windows.filter(|p| !p.in_fullscreen && !told.fx.look.is_held(p.window));
            left.extend(leaves.map(|p| p.window));
            same(&not_told.drawn(), &told.drawn(), &left, 0.6, layout)?;
        }
    }

    /// From rest, every edge of a window that stays under its node goes straight to its goal.
    #[test]
    fn every_edge_goes_straight_from_rest(script in steps(6)) {
        goes_straight(script)?;
    }

    /// The same script twice is the same scene, node by node.
    #[test]
    fn a_script_twice_is_one_picture(script in steps(12)) {
        let (mut a, mut b) = (Desk::new(), Desk::new());
        for step in script {
            for desk in [&mut a, &mut b] {
                desk.step(step);
                for _ in 0..step.2 {
                    desk.frame(1.0 / 60.0);
                }
            }
            prop_assert_eq!(
                format!("{:?}", a.scene.collect_paint_order()),
                format!("{:?}", b.scene.collect_paint_order())
            );
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(cases(16)))]

    /// The same at the same times is drawn at the same places by 60, 120 and 240 Hz and by uneven
    /// frames, while none of them takes over 50 ms.
    #[test]
    fn frames_do_not_matter(
        script in steps(10),
        uneven in prop::collection::vec(0.05..1.0_f64, 4..9),
    ) {
        other_frames(&script, &uneven)?;
    }
}
