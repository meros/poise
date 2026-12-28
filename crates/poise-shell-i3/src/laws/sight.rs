//! A workspace has a place on the screen only while something of it can be seen
//! (docs/internals/ENGINE_AND_SHELL.md, "A workspace out of sight has no place"): what is seen never
//! jumps, and what comes into sight starts where the arrangement that shows it says, whatever it
//! was drawn as before.

use std::collections::BTreeMap;

use poise_desktop::{Desktop, Shown, Space, SpaceId};
use poise_look_edge::SceneReconciler;
use poise_scene::NodeView;

use super::*;

/// One frame at 125 Hz.
const FRAME: f32 = 0.008;
/// Less than this of a workspace is not seen.
const SEEN: f32 = 0.02;
/// How far a corner may go in a frame, and how much it may fade. Beside a wide strip a picture
/// comes from a few screens away.
const FAR: f32 = 500.0;
/// How much more or less than in the frame before.
const SHOVE: f32 = 150.0;
const FADES: f32 = 0.25;

/// A workspace as it is on the screen.
#[derive(Debug, Clone, PartialEq)]
struct Look {
    /// The screen's rectangle on it, seen through its view.
    at: Rect,
    opacity: f32,
    /// How much of a side of its windows is on the screen.
    shows: f32,
    windows: Vec<WindowId>,
}

impl Look {
    fn is_seen(&self) -> bool {
        self.opacity > SEEN && self.shows > 1.0
    }

    /// The largest distance between the corners.
    fn off(&self, at: Rect) -> f32 {
        let d = [
            self.at.x - at.x,
            self.at.y - at.y,
            self.at.right() - at.right(),
            self.at.bottom() - at.bottom(),
        ];
        d.into_iter().map(f32::abs).fold(0.0, f32::max)
    }
}

type Looks = BTreeMap<SpaceId, Look>;

impl Rig {
    fn desktop(&mut self) -> Desktop {
        match self.shell.stage.drawn_desktop() {
            Some(desktop) => desktop.clone(),
            None => self.shell.current_desktop(&self.eng.world).clone(),
        }
    }

    fn looks(&mut self) -> Looks {
        let desktop = self.desktop();
        let edge = self.shell.look.as_any().downcast_ref::<SceneReconciler>();
        let edge = edge.expect("the edge look");
        let look = |space: &Space| {
            let group = edge.space_group(space.id);
            let view = group.and_then(|g| self.eng.scene.node_view(g));
            let view = view.unwrap_or(NodeView {
                opacity: if space.view.is_visible() { 1.0 } else { 0.0 },
                ..NodeView::REST
            });
            let at = |r: Rect| {
                let c = space.pivot;
                Rect::new(
                    c.x + view.offset.x + (r.x - c.x) * view.scale,
                    c.y + view.offset.y + (r.y - c.y) * view.scale,
                    r.w * view.scale,
                    r.h * view.scale,
                )
            };
            let on: Vec<_> = (desktop.placements())
                .filter(|p| p.space == Some(space.id) && p.shown == Shown::Normal)
                .collect();
            let shows = (on.iter())
                .filter_map(|p| at(p.outer).intersection(SCREEN))
                .map(|r| r.w.min(r.h))
                .fold(0.0, f32::max);
            let look = Look {
                at: at(SCREEN),
                opacity: view.opacity,
                shows,
                windows: on.iter().map(|p| p.window).collect(),
            };
            (space.id, look)
        };
        desktop.spaces.iter().map(look).collect()
    }

    /// Frames go by, and nothing that is seen jumps in one of them.
    fn frames(&mut self, count: usize) {
        let mut last: BTreeMap<SpaceId, f32> = BTreeMap::new();
        for _ in 0..count {
            let before = self.looks();
            self.frame(FRAME);
            self.check_steady(&before, FAR, FADES);
            let after = self.looks();
            let both = before
                .iter()
                .filter_map(|(id, was)| Some((id, was, after.get(id)?)))
                .filter(|(_, was, is)| was.is_seen() && is.is_seen() && was.windows == is.windows);
            let went: BTreeMap<_, _> = both.map(|(id, was, is)| (*id, was.off(is.at))).collect();
            for (id, went) in &went {
                let shove = last.get(id).map_or(0.0, |last: &f32| (went - last).abs());
                assert!(shove < SHOVE, "{id:?} jumps {shove} in a frame");
            }
            last = went;
        }
    }

    /// `change` happens, and is drawn at once: what was seen is where it was, and what comes into
    /// sight is where the arrangement has it come in.
    fn at_once(&mut self, what: &str, change: impl FnOnce(&mut Self)) {
        let (before, arrangement) = (self.looks(), self.desktop().arrangement);
        change(self);
        self.check_steady(&before, 1.0, 0.02);
        let (after, desktop) = (self.looks(), self.desktop());
        for space in &desktop.spaces {
            let (Some(from), Some(from_view)) = (before.get(&space.id), space.enter_from) else {
                continue;
            };
            // Within one arrangement what is beside the screen has its place there.
            if desktop.arrangement == arrangement {
                continue;
            }
            let camera = from_view.camera(space.pivot);
            let entry = camera.rect_to_screen(SCREEN);
            if !from.is_seen() && !from.windows.is_empty() && space.view.is_visible() {
                let off = after[&space.id].off(entry);
                assert!(
                    off < 1.0,
                    "{what}: {:?} comes in {off} from its place: {:?}, not {entry:?}",
                    space.id,
                    after[&space.id]
                );
            }
        }
    }

    fn check_steady(&mut self, before: &Looks, far: f32, fades: f32) {
        let after = self.looks();
        for (id, was) in before.iter().filter(|(_, l)| l.is_seen()) {
            let Some(is) = after.get(id).filter(|is| is.windows == was.windows) else {
                continue;
            };
            // It left over the edge of the screen, or the end of its fade.
            let gone = !is.is_seen() && (was.shows < far || was.opacity < 2.0 * SEEN);
            assert!(
                was.off(is.at) <= far || gone,
                "{id:?} jumps: {was:?} {is:?}"
            );
            assert!(
                (was.opacity - is.opacity).abs() <= fades || gone,
                "{id:?} pops: {was:?} {is:?}"
            );
        }
    }

    fn tab(&mut self) {
        self.at_once("hold", |r| r.hold_super(true));
        self.at_once("step", |r| r.command(STEP));
    }

    fn tap(&mut self) {
        self.tab();
        self.at_once("let go", |r| r.hold_super(false));
    }

    fn does(&mut self, command: &str) {
        self.at_once(command, |r| r.command(command));
    }

    fn seen(&mut self, workspace: &str) -> Look {
        let id = self.shell.wm.find_workspace_by_name(workspace);
        self.looks()[&id.expect("a workspace").into()].clone()
    }

    /// The left side of the screen's rectangle on it.
    pub(super) fn seen_at(&mut self, workspace: &str) -> f32 {
        self.seen(workspace).at.x
    }

    /// Fingers that went `x` and `y`, and are still down.
    fn swipe(&mut self, x: f32, y: f32) {
        for step in [Step::Fingers(false), Step::Fingers(true), Step::Swipe(x, y)] {
            self.step(&step);
        }
    }
}

/// Workspaces 1 to 4 with a window each, and the user on the first, from the one before it.
fn four() -> Rig {
    let mut rig = Rig::new();
    rig.open();
    for n in 2..=4 {
        rig.command(&format!("workspace {n}"));
        rig.open();
    }
    for n in [3, 2, 1] {
        rig.command(&format!("workspace {n}"));
    }
    rig.rest();
    rig
}

/// Where a workspace is in each of the next frames.
fn path(rig: &mut Rig, workspace: &str) -> Vec<Look> {
    let frames = 0..40;
    frames
        .map(|_| {
            let look = rig.seen(workspace);
            rig.frames(1);
            look
        })
        .collect()
}

fn same_path(a: &[Look], b: &[Look]) {
    for (i, (a, b)) in a.iter().zip(b).enumerate() {
        assert!(
            a.off(b.at) < 1.0 && (a.opacity - b.opacity).abs() < 0.02,
            "frame {i}: {a:?} {b:?}"
        );
    }
}

/// Every way to leave workspaces beside the screen or faded, with some still moving there.
fn leftovers() -> Vec<(&'static str, Rig)> {
    let mut all = Vec::new();
    for early in [8, 20, 60, 120] {
        // The overview closes, and the others lie around the screen.
        let mut rig = four();
        rig.does(TOGGLE);
        rig.rest();
        rig.does(TOGGLE);
        rig.frames(early);
        all.push(("the overview closed", rig));
        // Fingers let go: the neighbour lies beside the screen.
        let mut rig = four();
        rig.swipe(-300.0, 0.0);
        rig.eng.now += 200;
        rig.lift_fingers(true);
        rig.frames(early);
        all.push(("a swipe was turned back", rig));
        // The switcher is given up.
        let mut rig = four();
        rig.tab();
        rig.frames(40);
        rig.at_once("escape", |r| r.key(Modifiers::NONE, "escape"));
        rig.hold_super(false);
        rig.frames(early);
        all.push(("the switcher was given up", rig));
    }
    all
}

/// Super+Tab shows a workspace that was out of sight the same way whatever was there before.
#[test]
fn the_switcher_does_not_know_where_a_workspace_was() {
    let mut fresh = four();
    fresh.tab();
    let want = path(&mut fresh, "2");
    for (what, mut rig) in leftovers() {
        if rig.seen("2").is_seen() {
            continue;
        }
        println!("{what}");
        rig.tab();
        same_path(&path(&mut rig, "2"), &want);
    }
}

/// And so does the overview.
#[test]
fn the_overview_does_not_know_where_a_workspace_was() {
    for ws in ["2", "3", "4"] {
        let mut fresh = four();
        fresh.does(TOGGLE);
        let want = path(&mut fresh, ws);
        for (what, mut rig) in leftovers() {
            if rig.shell.stage.at_rest() || what == "the overview closed" || rig.seen(ws).is_seen()
            {
                continue;
            }
            println!("{what}, {ws}");
            rig.does(TOGGLE);
            same_path(&path(&mut rig, ws), &want);
        }
    }
}

/// A plain switch while the row of the switcher fades: what shows now rises in its place, and what
/// showed sinks in its own.
#[test]
fn a_switch_right_after_the_switcher_is_a_switch() {
    let mut rig = four();
    rig.tap();
    rig.frames(12);
    rig.does("workspace 4");
    let middle = |look: &Look| (look.at.center().x - SCREEN.center().x).abs();
    let from = middle(&rig.seen("2"));
    for _ in 0..60 {
        assert!(middle(&rig.seen("4")) < 1.0, "{:?}", rig.seen("4"));
        assert!(middle(&rig.seen("2")) <= from + 1.0, "{:?}", rig.seen("2"));
        rig.frames(1);
    }
    rig.rest();
    assert_eq!(rig.seen("4").at, SCREEN);
    assert!(!rig.seen("2").is_seen());
}

/// What another key switches to while a swipe settles is not where the fingers left it.
#[test]
fn a_switch_while_a_swipe_settles_is_a_switch() {
    for early in [0, 5, 30, 60] {
        for to in ["2", "4"] {
            let mut rig = four();
            rig.swipe(-300.0, 0.0);
            rig.eng.now += 200;
            rig.lift_fingers(true);
            rig.frames(early);
            let seen = rig.seen(to).is_seen();
            rig.does(&format!("workspace {to}"));
            if !seen {
                let middle = rig.seen(to).at.center().x - SCREEN.center().x;
                assert!(middle.abs() < 1.0, "{early}: {to} is {middle} off");
            }
            rig.frames(60);
            rig.rest();
            assert_eq!(rig.seen(to).at, SCREEN);
        }
    }
}

/// Fingers that take workspaces which still fade or move take them from where they are.
#[test]
fn fingers_take_what_moves_from_where_it_is() {
    for early in [1, 4, 8, 16] {
        for (x, y) in [(-20.0, 0.0), (0.0, -20.0)] {
            let mut rig = four();
            rig.does("workspace 2");
            rig.frames(early);
            let before = rig.looks();
            rig.swipe(x, y);
            rig.check_steady(&before, 40.0, 0.1);
            rig.frames(40);
            rig.lift_fingers(true);
            rig.frames(80);
            rig.rest();
            assert_eq!(rig.seen("2").at, SCREEN);
        }
    }
}

/// Windows that were rearranged out of sight are in their place in the first picture.
#[test]
fn what_changed_out_of_sight_does_not_move_when_it_shows() {
    let sizes = |rig: &Rig| -> Vec<Rect> {
        let edge = rig.shell.look.as_any().downcast_ref::<SceneReconciler>();
        let edge = edge.expect("the edge look");
        let nodes = (rig.eng.surfaces.keys()).filter_map(|w| edge.group_node_for_window(*w));
        nodes
            .filter_map(|n| rig.eng.scene.frame(n).map(|f| f.rect()))
            .collect()
    };
    for show in [TOGGLE, STEP, "workspace 2"] {
        let mut rig = four();
        rig.command("move container to workspace 2");
        rig.rest();
        if show == STEP {
            rig.hold_super(true);
        }
        rig.command(show);
        let first = sizes(&rig);
        rig.frames(60);
        rig.rest();
        for (a, b) in first.iter().zip(sizes(&rig)) {
            assert!(a.approx_eq(b, 1.0), "{show}: {a:?} {b:?}");
        }
    }
}

/// A workspace that fingers hold becomes a strip, which is scrolled a little for its last column:
/// that is no step of the fingers, and the picture glides there.
#[test]
fn a_workspace_that_becomes_a_strip_under_the_fingers_does_not_jump() {
    for x in [53.4, -300.0] {
        let mut rig = four();
        rig.at_once("open", |r| {
            r.open();
        });
        rig.swipe(x, 0.0);
        rig.does("poise_engine scrolling");
        rig.frames(60);
        // A wide one goes to its column at the other end.
        for command in ["focus left", "focus right"] {
            rig.does(command);
            rig.frames(3);
        }
        for _ in 0..4 {
            rig.at_once("open", |r| {
                r.open();
            });
            rig.frames(5);
        }
        rig.at_once("let go", |r| r.lift_fingers(true));
        rig.frames(60);
    }
}

/// One that went to another screen while nobody saw it comes in there, not from where it was.
#[test]
fn a_workspace_that_changed_its_screen_out_of_sight_comes_in_there() {
    let mut rig = four();
    rig.plug_in("B", SCREEN.translate(SCREEN.w, 0.0));
    rig.rest();
    // Workspace 3 lies beside the screen that the overview closes on.
    rig.command(TOGGLE);
    rig.rest();
    rig.command(TOGGLE);
    rig.frame(0.2);
    let run = |rig: &mut Rig, command: &str| {
        let (_, results) = rig.shell.wm.run_commands(command);
        assert!(results.iter().all(Result::is_ok), "{command}");
        rig.frame(0.0);
    };
    for command in ["workspace 3", "move workspace to output B", "workspace 9"] {
        run(&mut rig, command);
    }
    // Beside the second screen now, in the grid that still closes there.
    rig.frame(0.5);
    rig.hold_super(true);
    rig.command(STEP);
    let desktop = rig.desktop();
    let id = rig.shell.wm.find_workspace_by_name("3").expect("it");
    let space = desktop.space(id.into()).expect("its space");
    assert_eq!(space.pivot.x, SCREEN.w * 1.5, "on the other screen");
    let from = space.enter_from.expect("a row").camera(space.pivot);
    let off = rig.seen("3").off(from.rect_to_screen(SCREEN));
    assert!(off < 1.0, "{off} from its place");
}

#[derive(Debug, Clone)]
enum Do {
    Tap,
    Tab,
    Back,
    LetGo,
    Escape,
    Overview,
    Workspace(usize),
    Move,
    Strip,
    Fingers(f32, f32),
    Lift(bool),
    Open,
    Frames(usize),
    Rest,
}

fn doings() -> impl Strategy<Value = Vec<Do>> {
    let one = prop_oneof![
        3 => Just(Do::Tap),
        2 => Just(Do::Tab),
        1 => Just(Do::Back),
        2 => Just(Do::LetGo),
        1 => Just(Do::Escape),
        3 => Just(Do::Overview),
        3 => (1usize..5).prop_map(Do::Workspace),
        1 => Just(Do::Move),
        1 => Just(Do::Strip),
        1 => (-700.0f32..700.0).prop_map(|x| Do::Fingers(x, 0.0)),
        1 => (-300.0f32..300.0).prop_map(|y| Do::Fingers(0.0, y)),
        2 => any::<bool>().prop_map(Do::Lift),
        1 => Just(Do::Open),
        8 => (1usize..30).prop_map(Do::Frames),
        1 => Just(Do::Rest),
    ];
    prop::collection::vec(one, 1..24)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn what_is_seen_never_jumps_and_the_rest_has_no_place(doings in doings()) {
        let mut rig = four();
        for doing in &doings {
            let what = format!("{doing:?}");
            match *doing {
                Do::Tap => rig.tap(),
                Do::Tab => rig.tab(),
                Do::Back => rig.does("poise_workspace_switcher prev"),
                Do::LetGo => rig.at_once(&what, |r| r.hold_super(false)),
                Do::Escape => rig.at_once(&what, |r| r.key(Modifiers::NONE, "escape")),
                Do::Overview => rig.does(TOGGLE),
                Do::Workspace(n) => rig.does(&format!("workspace {n}")),
                Do::Move => rig.does("move container to workspace 2"),
                Do::Strip => rig.does("poise_engine scrolling"),
                // The fingers move what they hold.
                Do::Fingers(x, y) => rig.swipe(x, y),
                Do::Lift(cancelled) => rig.at_once(&what, |r| r.lift_fingers(cancelled)),
                Do::Open => rig.at_once(&what, |r| { r.open(); }),
                Do::Frames(n) => rig.frames(n),
                Do::Rest => rig.rest(),
            }
            rig.check_modes();
        }
        rig.lift_fingers(true);
        rig.at_once("end", |r| r.hold_super(false));
        if !rig.shell.stage.on_desktop() {
            rig.does(TOGGLE);
        }
        rig.frames(30);
        rig.rest();
        prop_assert!(rig.shell.stage.at_rest());
        let shown = rig.shell.wm.active_workspace_id();
        let seen: Vec<_> = rig.looks().into_iter().filter(|(_, l)| l.is_seen()).collect();
        for (id, look) in seen {
            prop_assert_eq!(Some(WorkspaceId::from(id)), shown);
            prop_assert_eq!(look.opacity, 1.0);
        }
    }
}
