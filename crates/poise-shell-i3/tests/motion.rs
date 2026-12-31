//! The laws of motion of `docs/internals/LAYOUT_ENGINE.md` with the overview and the swipe, which the
//! shell adds to what the window manager says: only time moves what is drawn, and the hand.

use std::collections::{BTreeMap, BTreeSet};

use poise_config::{Follow, InputAction, PoiseConfig};
use poise_math::Rect;
use poise_scene::{BufferHandle, ResolvedNode, SceneGraph, SceneNodeKind};
use poise_shell_i3::ShellI3;
use poise_testkit::world_of;
use poise_types::OutputTransform;
use poise_types::WindowId;
use proptest::prelude::*;

const FRAME: f64 = 1.0 / 60.0;

struct Rig {
    shell: ShellI3,
    scene: SceneGraph,
    now: f64,
    held: BTreeSet<WindowId>,
    windows: Vec<WindowId>,
}

impl Rig {
    /// Two windows on workspace 3 of the right screen, four on workspace 1 of the left one.
    fn new() -> Self {
        let config = PoiseConfig::from_sway_config("gaps inner 10\n");
        let mut shell = ShellI3::new(config, None, true);
        let left = Rect::new(0.0, 0.0, 1000.0, 600.0);
        let right = Rect::new(1000.0, 0.0, 1600.0, 900.0);
        shell.wm.add_output("L", left, 1.0);
        shell.wm.add_output("R", right, 1.0);
        let mut rig = Self {
            shell,
            scene: SceneGraph::new(),
            now: 0.0,
            held: BTreeSet::new(),
            windows: Vec::new(),
        };
        rig.shell.wm.run_commands("focus output R; workspace 3");
        rig.open();
        rig.open();
        rig.shell.wm.run_commands("focus output L; workspace 1");
        for _ in 0..4 {
            rig.open();
        }
        rig.rest();
        rig
    }

    fn open(&mut self) {
        let name = format!("w{}", self.windows.len());
        let window = self.shell.wm.open_window(&name, "app").0;
        let surface = self.scene.surfaces.create_surface();
        self.shell.look.bind_surface(window, surface);
        self.windows.push(window);
        let buffer = BufferHandle {
            id: window.raw(),
            width: 300,
            height: 300,
            opaque: true,
            generation: 1,
            turn: OutputTransform::Normal,
        };
        (self.scene.surfaces).commit_buffer(surface, Some(buffer), vec![]);
        self.pass(0.0);
    }

    fn ms(&self) -> u32 {
        (self.now * 1000.0) as u32
    }

    /// A pass of the look, `secs` after the last one. One without time is what happens between
    /// two frames.
    fn pass(&mut self, secs: f64) {
        self.now += secs;
        let ms = u64::from(self.ms());
        self.scene.begin(secs);
        self.scene.sampled_at(ms);
        let world = world_of(&self.shell.wm);
        (self.shell).draw_desktop(&world, &self.held, &mut self.scene, ms);
        if secs > 0.0 {
            self.scene.advance();
        }
        self.scene.commit_damage_diff();
    }

    fn frames(&mut self, n: u32) {
        for _ in 0..n {
            self.pass(FRAME);
        }
    }

    fn rest(&mut self) {
        for _ in 0..600 {
            self.pass(FRAME);
            let moves = self.scene.has_active_animations()
                || self.shell.look.has_running_effects()
                || self.shell.look.is_settling()
                || self.shell.stage.is_settling();
            if !moves {
                return;
            }
        }
        panic!("it never comes to rest");
    }

    fn run(&mut self, commands: &str) {
        self.shell.wm.run_commands(commands);
        self.pass(0.0);
    }

    fn overview(&mut self) {
        assert!(self.shell.stage.run(&InputAction::ToggleOverview));
    }

    /// Three fingers go `frames` frames by `dx` each, and let go.
    fn swipe(&mut self, dx: f32, frames: u32) {
        let (t, what) = (self.ms(), Follow::Workspace);
        if self.shell.stage.can_follow(what) != Some(true)
            || !(self.shell.stage).take_fingers(what, (dx, 0.0), t, &self.shell.wm)
        {
            return;
        }
        for _ in 0..frames {
            self.pass(FRAME);
            let t = self.ms();
            self.shell.stage.follow((dx, 0.0), t);
        }
        self.pass(FRAME);
        let t = self.ms();
        if let Some(to) = self.shell.stage.release(false, t) {
            self.shell.wm.run_commands(&format!("workspace {to}"));
        }
        self.pass(0.0);
    }

    /// The windows that are drawn, where they are on screen.
    fn drawn(&self) -> BTreeMap<WindowId, Rect> {
        let shown = self.scene.collect_paint_order();
        let look = self.shell.edge().expect("the edge look");
        let place = |w: &WindowId| {
            let (group, content) = (look.group_node_for_window(*w)?, look.node_for_window(*w)?);
            let shows = shown.iter().any(|n| n.id == content && n.opacity > 0.01);
            Some((*w, self.scene.world_bounds(group).filter(|_| shows)?))
        };
        self.windows.iter().filter_map(place).collect()
    }
}

/// The furthest that an edge of a window drawn in both went.
fn moved(a: &BTreeMap<WindowId, Rect>, b: &BTreeMap<WindowId, Rect>) -> f32 {
    let edges = |r: &Rect| [r.x, r.y, r.right(), r.bottom()];
    let far = |(w, a): (&WindowId, &Rect)| {
        let b = b.get(w)?;
        let by = edges(a).into_iter().zip(edges(b));
        Some(by.map(|(a, b)| (a - b).abs()).fold(0.0, f32::max))
    };
    a.iter().filter_map(far).fold(0.0, f32::max)
}

/// Fingers let go of the only workspace while the clients of its layout are slow: it glides back.
#[test]
fn a_swipe_that_goes_back_glides_while_a_layout_waits() {
    let mut rig = Rig::new();
    rig.held = rig.windows.iter().copied().collect();
    rig.run("layout toggle split");
    rig.swipe(35.0, 12);
    let first = rig.windows[2];
    let from = rig.drawn()[&first].x;
    assert!(from > 60.0, "{from}");
    rig.frames(1);
    let next = rig.drawn()[&first].x;
    assert!(next < from + 1.0 && next > from * 0.7, "{from} to {next}");
    rig.frames(30);
    let there = rig.drawn()[&first].x;
    assert!(there < 11.0, "{there}");
}

/// A resize key pressed while the strip scrolls a long way does not end the scroll in one frame.
#[test]
fn a_resize_key_does_not_hurry_a_strip_that_scrolls() {
    let mut rig = Rig::new();
    rig.run("poise_engine scrolling; [title=^w2$] focus");
    rig.rest();
    rig.run("[title=^w5$] focus");
    rig.frames(1);
    let step = |rig: &mut Rig| {
        let before = rig.drawn();
        rig.frames(1);
        moved(&before, &rig.drawn())
    };
    let usual = step(&mut rig);
    assert!(usual > 20.0, "{usual}");
    rig.run("resize grow width 40 px");
    let next = step(&mut rig);
    assert!(next < usual * 1.5 + 45.0, "{usual} and then {next}");
}

/// Nor does it end the way of a window that something else moved.
#[test]
fn a_resize_key_does_not_hurry_a_window_that_flies() {
    let mut rig = Rig::new();
    rig.run("[title=^w2$] move container to workspace 3");
    let far = |rig: &mut Rig| {
        let before = rig.drawn();
        rig.frames(1);
        moved(&before, &rig.drawn())
    };
    let usual = far(&mut rig).max(far(&mut rig));
    assert!(usual > 50.0, "{usual}");
    rig.run("[title=^w2$] resize grow width 40 px");
    let next = far(&mut rig);
    assert!(next < usual * 1.5 + 45.0, "{usual} and then {next}");
    // At rest it keeps up with the key.
    rig.rest();
    let before = rig.drawn();
    rig.run("[title=^w2$] resize grow width 40 px");
    rig.frames(2);
    assert!(moved(&before, &rig.drawn()) > 38.0);
}

/// Windows with their titles fly to another picture, and that goes to the other screen meanwhile.
#[test]
fn a_picture_that_changes_screen_takes_nothing_along_that_flies_to_it() {
    let mut rig = Rig::new();
    rig.run("workspace 2");
    rig.open();
    rig.run("workspace 1; splitv; layout tabbed");
    rig.open();
    rig.rest();
    rig.overview();
    rig.rest();
    rig.run("focus parent; move container to workspace 2");
    rig.frames(4);
    let (before, all) = (rig.drawn(), rig.scene.collect_paint_order());
    rig.run("workspace 2; move workspace to output right");
    let by = moved(&before, &rig.drawn());
    assert!(by < 0.6, "{by}");
    let after = rig.scene.collect_paint_order();
    let slots = all.iter().filter_map(|a| {
        let b = after.iter().find(|b| b.id == a.id)?;
        let slot = matches!(a.kind, SceneNodeKind::TabSlot { .. });
        slot.then_some((a.world_bounds, b.world_bounds))
    });
    let slots: Vec<_> = slots.collect();
    assert_eq!(slots.len(), 2);
    for (a, b) in slots {
        assert!(a.approx_eq(b, 0.6), "{a:?} to {b:?}");
    }
    rig.rest();
}

/// What one that goes to another output pushed out of sight shows again before it was gone.
#[test]
fn a_workspace_that_comes_back_halfway_goes_back_from_there() {
    let mut rig = Rig::new();
    rig.swipe(35.0, 2);
    rig.run("move workspace to output right");
    rig.frames(4);
    let before = rig.drawn();
    let was = before[&rig.windows[0]];
    assert!(was.x > 1012.0, "it goes away: {was:?}");
    rig.run("workspace 3");
    let by = moved(&before, &rig.drawn());
    assert!(by < 0.6, "{by}");
    rig.rest();
    assert_eq!(rig.drawn()[&rig.windows[0]].x, 1010.0);
}

/// The overview leaves an output that shows something fullscreen without the focus, at once. The
/// window that covers it, or stops to, goes there from where it is drawn.
#[test]
fn a_window_in_the_overview_goes_fullscreen_from_its_place() {
    let mut rig = Rig::new();
    rig.overview();
    rig.rest();
    let window = rig.windows[1];
    for _ in 0..2 {
        let before = rig.drawn()[&window];
        rig.run("[title=^w1$] fullscreen toggle");
        let now = rig.drawn()[&window];
        assert!(before.approx_eq(now, 0.6), "{before:?} to {now:?}");
        rig.rest();
        assert!(!rig.drawn()[&window].approx_eq(before, 10.0));
    }
}

/// A pass that draws everything anew changes nothing of what is at rest.
fn is_whole(rig: &mut Rig) -> Result<(), String> {
    rig.rest();
    rig.frames(2);
    let rest = rig.scene.collect_paint_order();
    rig.shell.look.invalidate();
    rig.pass(0.0);
    let anew = rig.scene.collect_paint_order();
    if rest.len() != anew.len() {
        return Err(format!("{} nodes, not {}", rest.len(), anew.len()));
    }
    let text = |n: &ResolvedNode| format!("{n:?}");
    let other = (rest.iter().zip(anew.iter())).find(|(a, b)| text(a) != text(b));
    other.map_or(Ok(()), |(a, b)| Err(format!("{a:?} is {b:?}")))
}

/// What is around a window goes with it to fullscreen and back all the way, also when that began
/// on a workspace that did not show.
#[test]
fn a_window_that_shows_on_its_way_to_fullscreen_gets_there_whole() {
    for toggles in 1..3 {
        let mut rig = Rig::new();
        rig.run("[title=^w3$] move container to workspace 2");
        for _ in 0..toggles {
            rig.rest();
            rig.run("[title=^w3$] fullscreen toggle");
        }
        rig.frames(5);
        rig.overview();
        rig.pass(0.0);
        is_whole(&mut rig).expect("whole");
    }
}

/// A border that goes takes the rims of its window along, also when something else comes between.
#[test]
fn a_border_that_goes_leaves_nothing() {
    let mut rig = Rig::new();
    for border in ["none", "normal"] {
        rig.run(&format!("[title=^w3$] border {border}"));
        rig.run("resize grow width 40 px");
        is_whole(&mut rig).expect("whole");
    }
}

/// In an overview that turns back and forth, tabs become a split again and one of its windows
/// goes to another workspace.
#[test]
fn a_window_leaves_former_tabs_in_the_overview_from_where_it_is() {
    let mut rig = Rig::new();
    rig.overview();
    rig.pass(0.0);
    rig.run("layout tabbed");
    for _ in 0..3 {
        rig.overview();
        rig.pass(0.0);
    }
    rig.run("layout toggle split");
    rig.frames(1);
    let before = rig.drawn();
    rig.run("[title=^w2$] move container to workspace 2");
    let now = rig.drawn();
    let by = moved(&before, &now);
    assert!(by < 0.6, "{by}: {before:?} to {now:?}");
}

/// Without fullscreen: the overview leaves an output that has it out, and all of that output jumps
/// back to its place. `follow.rs` of the look has fullscreen without the overview.
const STEPS: &[&str] = &[
    "@overview",
    "@overview",
    "@overview",
    "@swipe",
    "@swipe",
    "@hold",
    "@let-go",
    "[title=%] focus",
    "[title=%] floating toggle",
    "[title=%] move container to workspace 1",
    "[title=%] move container to workspace 2",
    "[title=%] move container to workspace 3",
    "move container to output right",
    "move workspace to output right",
    "move workspace to output left",
    "focus output right",
    "workspace 1",
    "workspace 2",
    "workspace 3",
    "layout tabbed",
    "layout toggle split",
    "resize grow width 40 px",
    "poise_engine scrolling",
    "poise_engine master-stack",
];

proptest! {
    #![proptest_config(ProptestConfig::with_cases(
        std::env::var("PROPTEST_CASES").ok().and_then(|n| n.parse().ok()).unwrap_or(48)
    ))]

    /// Whatever happens between two frames moves nothing that is drawn, and all comes to rest.
    #[test]
    fn nothing_jumps(script in prop::collection::vec((0..STEPS.len(), 0..6_usize, 0..14_u32), 1..14)) {
        let mut rig = Rig::new();
        let mut log = String::new();
        for (what, pick, frames) in script {
            log += &format!("{} {pick} {frames}; ", STEPS[what]);
            let before = rig.drawn();
            match STEPS[what] {
                "@overview" => rig.overview(),
                "@swipe" => {
                    rig.swipe(if pick % 2 == 0 { 35.0 } else { -35.0 }, frames + 2);
                    // The swipe keeps to the workspaces that it began with, also when one of
                    // them goes to another output before it has settled.
                    rig.frames(60);
                    continue;
                }
                "@hold" => rig.held = rig.windows.iter().copied().collect(),
                "@let-go" => rig.held.clear(),
                command => {
                    rig.shell.wm.run_commands(&command.replace('%', &format!("^w{pick}$")));
                }
            }
            rig.pass(0.0);
            let by = moved(&before, &rig.drawn());
            prop_assert!(by < 0.6, "a window moves by {by} at the end of: {log}");
            rig.frames(frames);
        }
        rig.held.clear();
        rig.rest();
    }

    /// What is at rest is drawn as if it had never been anywhere else.
    #[test]
    fn rest_is_the_whole_picture(script in prop::collection::vec((0..STEPS.len() + 12, 0..6_usize, 0..12_u32), 1..8)) {
        let mut rig = Rig::new();
        let mut log = String::new();
        for (what, pick, frames) in script {
            let what = match STEPS.get(what) {
                Some(what) => what,
                None if what % 3 == 0 => "[title=%] border toggle",
                None => "[title=%] fullscreen toggle",
            };
            log += &format!("{what} {pick} {frames}; ");
            match what {
                "@overview" => rig.overview(),
                "@swipe" => rig.swipe(35.0, frames),
                "@hold" | "@let-go" => {}
                command => {
                    rig.shell.wm.run_commands(&command.replace('%', &format!("^w{pick}$")));
                }
            }
            rig.pass(0.0);
            rig.frames(frames);
        }
        if let Err(what) = is_whole(&mut rig) {
            prop_assert!(false, "{what} at the end of: {log}");
        }
    }
}
