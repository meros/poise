//! Tier 1: a tile that the pointer carries, from the press to the drop: where each point of the
//! screen puts it, that the preview tells the truth, and that nothing changes before the drop.
//! Trees are written as in `tree_commands.rs`.

use std::collections::BTreeMap;

use poise_desktop::{Desktop, LookMetrics, Motion, Placement, PreviewKind};
use poise_math::{Point, Rect};
use poise_wm::desktop::DesktopCache;
use poise_wm::{
    ALL_LAYOUTS, ContainerKind, Drop, LayoutEngineKind, LayoutMode, NodeId, Over, Spot, WindowId,
    WmCommand, WmEvent, WmSnapshot, WmState, WorkspaceId,
};
use proptest::prelude::*;

struct Desk {
    wm: WmState,
    cache: DesktopCache,
}

impl Desk {
    /// Two outputs of 1000x500, side by side, the second at scale 1.5, and `script`: commands
    /// separated by `;`, where `open <name>` opens a window.
    fn build(script: &str) -> Self {
        let mut wm = WmState::new();
        for (i, scale) in [1.0, 1.5].into_iter().enumerate() {
            let rect = Rect::new(1000.0 * i as f32, 0.0, 1000.0, 500.0);
            wm.add_output(format!("O{i}"), rect, scale);
        }
        let first = wm.find_output_by_name("O0").expect("output");
        wm.apply(WmCommand::FocusOutput(first));
        wm.tab_bar_height = 20.0;
        let mut desk = Self {
            wm,
            cache: DesktopCache::default(),
        };
        desk.run(script);
        desk
    }

    fn run(&mut self, script: &str) {
        for command in script.split(';').map(str::trim).filter(|c| !c.is_empty()) {
            if let Some(name) = command.strip_prefix("open ") {
                self.wm.open_window(name, name);
            } else {
                let (_, results) = self.wm.run_commands(command);
                assert!(results.iter().all(Result::is_ok), "{command}: {results:?}");
            }
            self.check(command);
        }
    }

    fn check(&self, after: &str) {
        if let Err(error) = self.wm.check_invariants() {
            panic!("after `{after}`: {error}\n{}", self.all());
        }
    }

    fn node(&self, name: &str) -> NodeId {
        let named = |c: &&poise_wm::Container| c.as_leaf().is_some_and(|m| m.title == name);
        let found = self.wm.containers.values().find(named);
        found.unwrap_or_else(|| panic!("no window {name}")).id
    }

    fn window(&self, name: &str) -> WindowId {
        let container = &self.wm.containers[&self.node(name)];
        container.as_leaf().expect("window").window
    }

    fn rect(&self, name: &str) -> Rect {
        self.wm.containers[&self.node(name)].rect
    }

    fn describe(&self, id: NodeId) -> String {
        let c = &self.wm.containers[&id];
        let mut text = match &c.kind {
            ContainerKind::Leaf(meta) => meta.title.clone(),
            ContainerKind::Branch { layout, children } => {
                let letter = match layout {
                    LayoutMode::SplitH => 'H',
                    LayoutMode::SplitV => 'V',
                    LayoutMode::Tabbed => 'T',
                    LayoutMode::Stacked => 'S',
                };
                let inside: Vec<_> = children.iter().map(|n| self.describe(*n)).collect();
                format!("{letter}[{}]", inside.join(" "))
            }
        };
        if self.wm.focused_node == Some(id) {
            text.push('*');
        }
        text
    }

    fn workspace(&self, id: WorkspaceId) -> String {
        let ws = &self.wm.workspaces[&id];
        let mut text = self.describe(ws.root);
        for id in &ws.floating {
            text += &format!(" ~ {}", self.describe(*id));
        }
        text
    }

    fn all(&self) -> String {
        let each = self.wm.workspaces.values();
        let lines: Vec<_> = each
            .map(|ws| format!("{}: {}", ws.name, self.workspace(ws.id)))
            .collect();
        lines.join("\n")
    }

    /// What the workspace on output `index` holds.
    fn on(&self, index: usize) -> String {
        let output = self.wm.outputs.values().nth(index).expect("output");
        self.workspace(output.active_workspace)
    }

    /// Pick `name` up in its middle and carry it to `at`.
    fn carry(&mut self, name: &str, at: Point) {
        let (window, from) = (self.window(name), self.rect(name).center());
        self.wm.pointer = Some(from);
        assert!(self.wm.begin_tiled_drag(window, from), "{name} is a tile");
        self.wm.carry_tile(at);
    }

    /// Carry `name` to `at` and let it go there.
    fn drop(&mut self, name: &str, at: Point) -> Vec<WmEvent> {
        self.carry(name, at);
        let events = self.wm.end_tiled_drag();
        self.check("drop");
        events
    }

    fn desktop(&mut self) -> &Desktop {
        let metrics: BTreeMap<_, _> = (self.wm.outputs.keys())
            .map(|o| (*o, LookMetrics::default()))
            .collect();
        self.cache.desktop(&self.wm, &metrics, &BTreeMap::new())
    }

    fn placement(&mut self, name: &str) -> Placement {
        let window = self.window(name);
        self.desktop().placement(window).expect("placed").clone()
    }

    fn preview(&mut self, kind: PreviewKind) -> Option<Rect> {
        let previews = &self.desktop().previews;
        previews.iter().find(|p| p.kind == kind).map(|p| p.rect)
    }
}

/// The point at `x` and `y` of `rect`, from 0 to 1.
fn part(rect: Rect, x: f32, y: f32) -> Point {
    Point::new(rect.x + rect.w * x, rect.y + rect.h * y)
}

/// Dropping `name` at a part of `onto` on the desk of `script` gives `tree` on the first output.
#[track_caller]
fn gives(script: &str, name: &str, onto: &str, (x, y): (f32, f32), tree: &str) {
    let mut desk = Desk::build(script);
    let at = part(desk.rect(onto), x, y);
    desk.drop(name, at);
    assert_eq!(desk.on(0), tree, "{script}: {name} at {x}, {y} of {onto}");
}

const ROW: &str = "open a; open b; open c";
const CROSS: &str = "open a; open b; splitv; open c"; // H[a V[b c]]
const TABS: &str = "open d; open a; splith; layout tabbed; open b; open c"; // H[d T[a b c]]

#[test]
fn the_centre_of_a_tile_trades_places_as_in_sway() {
    gives(ROW, "a", "c", (0.5, 0.5), "H[c b a*]");
    gives(CROSS, "a", "c", (0.5, 0.5), "H[c V[b a*]]");
}

#[test]
fn trading_places_keeps_the_sizes_of_the_places() {
    let mut desk = Desk::build("open a; open b; resize grow width 20 ppt");
    let (a, b) = (desk.rect("a"), desk.rect("b"));
    desk.drop("a", b.center());
    assert_eq!((desk.rect("a"), desk.rect("b")), (b, a));
}

#[test]
fn an_edge_puts_it_beside_or_splits() {
    // Along the row: before and after.
    gives(ROW, "a", "c", (0.95, 0.5), "H[b c a*]");
    gives(ROW, "a", "c", (0.05, 0.5), "H[b a* c]");
    // Across it: the two share the place.
    gives(ROW, "a", "c", (0.5, 0.18), "H[b V[a* c]]");
    gives(ROW, "a", "c", (0.5, 0.82), "H[b V[c a*]]");
    // The last two of a row turn it, they get no split around one window.
    gives("open a; open b", "a", "b", (0.5, 0.18), "V[a* b]");
}

#[test]
fn the_edge_of_a_container_means_the_container() {
    gives(ROW, "a", "c", (0.5, 0.01), "V[a* H[b c]]");
    gives(ROW, "a", "c", (0.5, 0.99), "V[H[b c] a*]");
    // Also over its own place.
    gives(ROW, "a", "a", (0.5, 0.01), "V[a* H[b c]]");
    // A column in the row: beside the column, not in it.
    gives(CROSS, "c", "b", (0.01, 0.5), "H[a c* V[b]]");
    // Between b and c is no edge of the column.
    gives(
        "open a; open b; splitv; open c; open d",
        "a",
        "b",
        (0.5, 0.99),
        "H[V[b a* c d]]",
    );
}

#[test]
fn tabs_take_it_among_their_titles() {
    // Beside d; the tabs are 500 wide, their titles 167.
    let strip = |x: f32| Point::new(500.0 + x * 500.0, 10.0);
    for (name, x, tree) in [
        ("d", 0.02, "H[T[d* a b c]]"),
        ("d", 0.32, "H[T[a d* b c]]"),
        ("d", 0.98, "H[T[a b c d*]]"),
        // Over the title beside its own it goes past that one, wherever on it.
        ("a", 0.34, "H[d T[b a* c]]"),
        ("a", 0.64, "H[d T[b a* c]]"),
        ("c", 0.64, "H[d T[a c* b]]"),
        ("c", 0.34, "H[d T[a c* b]]"),
    ] {
        let mut desk = Desk::build(TABS);
        desk.drop(name, strip(x));
        assert_eq!(desk.on(0), tree, "{name} at {x}");
    }
    // Its own title is a place to give up.
    let mut desk = Desk::build(TABS);
    desk.carry("a", strip(0.05));
    assert!(desk.wm.tiled_drag().expect("drag").landing().is_none());
}

#[test]
fn the_preview_shows_the_title_among_the_tabs() {
    let mut desk = Desk::build(TABS);
    desk.carry("d", Point::new(501.0, 10.0));
    // Alone on the workspace the tabs get all of it, with a quarter for each title.
    let title = desk.preview(PreviewKind::DropTitle);
    assert_eq!(title, Some(Rect::new(0.0, 0.0, 250.0, 20.0)));
    let window = desk.preview(PreviewKind::Drop);
    assert_eq!(window, Some(Rect::new(0.0, 20.0, 1000.0, 480.0)));
}

#[test]
fn a_tab_comes_out_at_every_side_of_its_window() {
    let tabs = "open a; open b; layout tabbed";
    for (at, tree) in [
        ((0.01, 0.5), "H[b* T[a]]"),
        ((0.99, 0.5), "H[T[a] b*]"),
        ((0.5, 0.01), "V[b* T[a]]"),
        ((0.5, 0.99), "V[T[a] b*]"),
    ] {
        gives(tabs, "b", "b", at, tree);
    }
    // Stacked titles run down.
    let mut desk = Desk::build("open a; open b; layout stacking; open c");
    desk.drop("c", Point::new(500.0, 5.0));
    assert_eq!(desk.on(0), "H[S[c* a b]]");
}

#[test]
fn a_window_goes_into_the_window_of_a_tab() {
    let script = "open d; open a; splith; layout tabbed; open b";
    gives(script, "d", "b", (0.5, 0.5), "H[b T[a d*]]");
    gives(script, "d", "b", (0.5, 0.2), "H[T[a V[d* b]]]");
}

#[test]
fn places_that_change_nothing_are_no_targets() {
    for (script, name, onto, (x, y)) in [
        ("open a", "a", "a", (0.5, 0.01)),
        ("open a", "a", "a", (0.9, 0.5)),
        (ROW, "a", "a", (0.5, 0.5)),
        (ROW, "a", "b", (0.05, 0.5)),
        (ROW, "b", "a", (0.95, 0.5)),
        (CROSS, "a", "b", (0.01, 0.5)),
    ] {
        let mut desk = Desk::build(script);
        let (before, tree) = (WmSnapshot::capture(&desk.wm), desk.all());
        let at = part(desk.rect(onto), x, y);
        let events = desk.drop(name, at);
        let what = format!("{script}: {name} at {x}, {y} of {onto}");
        assert_eq!(events, [], "{what}");
        assert_eq!(desk.all(), tree, "{what}");
        assert!(before.structural_eq(&WmSnapshot::capture(&desk.wm)));
        assert_eq!(desk.wm.history.undo_depth(), 0, "{what}");
    }
}

#[test]
fn another_output_and_an_empty_one() {
    let mut desk = Desk::build("open a; open b");
    let second = Point::new(1500.0, 250.0);
    desk.carry("a", second);
    let landing = desk.wm.tiled_drag().and_then(|d| d.landing().copied());
    let (target, landing) = landing.expect("an empty workspace is a target");
    assert!(matches!(target, Drop::Tile { at: Spot::New, .. }));
    assert_eq!(landing.rect, Rect::new(1000.0, 0.0, 1000.0, 500.0));
    desk.wm.end_tiled_drag();
    assert_eq!((desk.on(0), desk.on(1)), ("H[b]".into(), "H[a*]".into()));

    // The last window of the first one, beside it: it has the focus there.
    desk.drop("b", Point::new(1990.0, 250.0));
    assert_eq!((desk.on(0), desk.on(1)), ("H[]".into(), "H[a b*]".into()));
    // And one step at a time back.
    assert!(desk.wm.undo().is_some());
    assert_eq!((desk.on(0), desk.on(1)), ("H[b]".into(), "H[a*]".into()));
    assert!(desk.wm.undo().is_some());
    assert_eq!((desk.on(0), desk.on(1)), ("H[a b*]".into(), "H[]".into()));
    assert!(desk.wm.undo().is_none());
}

#[test]
fn trading_places_across_outputs() {
    let mut desk = Desk::build("open a; open b; focus output O1; open c; focus output O0");
    let c = desk.rect("c").center();
    desk.drop("a", c);
    assert_eq!((desk.on(0), desk.on(1)), ("H[c b]".into(), "H[a*]".into()));
}

#[test]
fn a_panel_a_fullscreen_window_and_the_outside_are_no_targets() {
    let mut desk = Desk::build("open a; open b; focus output O1; open c; fullscreen enable");
    let o0 = desk.wm.find_output_by_name("O0").expect("output");
    let area = Rect::new(0.0, 30.0, 1000.0, 470.0);
    desk.wm.set_output_usable_area(o0, area);
    let a = desk.window("a");
    for at in [(700.0, 10.0), (1500.0, 250.0), (-5.0, 250.0)] {
        let at = Point::new(at.0, at.1);
        assert_eq!(desk.wm.drop_target(a, at), None, "{at:?}");
    }
    assert!(desk.wm.drop_target(a, Point::new(700.0, 35.0)).is_some());
}

/// The tile has no target there, so it is not dropped behind the fullscreen window. While it is
/// carried it shows above.
#[test]
fn a_tile_over_a_fullscreen_window_is_seen_and_goes_back() {
    let mut desk =
        Desk::build("open a; open b; focus output O1; open c; fullscreen enable; focus output O0");
    let before = (desk.on(0), desk.on(1));
    let a = desk.window("a");
    assert!(desk.wm.begin_tiled_drag(a, desk.rect("a").center()));
    desk.wm.carry_tile(Point::new(1500.0, 250.0));
    let mut cache = poise_wm::desktop::DesktopCache::default();
    let desktop = cache.desktop(&desk.wm, &Default::default(), &Default::default());
    let Some(poise_desktop::Item::Window(top)) = desktop.items.last() else {
        panic!("a window on top")
    };
    assert_eq!(top.window, a);
    assert_eq!(top.shown, poise_desktop::Shown::Normal);
    desk.wm.end_tiled_drag();
    assert!(desk.wm.check_invariants().is_ok());
    assert_eq!((desk.on(0), desk.on(1)), before);
}

#[test]
fn only_tiles_are_carried() {
    let mut desk = Desk::build("open a; open b; floating enable; open c; fullscreen enable");
    for name in ["b", "c"] {
        let (window, at) = (desk.window(name), desk.rect(name).center());
        assert!(!desk.wm.begin_tiled_drag(window, at), "{name}");
    }
    // One that starts to float or gets fullscreen on the way is let go.
    for command in ["floating enable", "fullscreen enable", "move scratchpad"] {
        let mut desk = Desk::build("open a; open b");
        desk.carry("b", Point::new(100.0, 250.0));
        desk.run(command);
        assert!(desk.wm.tiled_drag().is_none(), "{command}");
        assert_eq!(desk.wm.end_tiled_drag(), []);
    }
}

#[test]
fn nothing_is_told_before_the_drop_and_then_each_size_once() {
    let mut desk = Desk::build(ROW);
    let before = WmSnapshot::capture(&desk.wm);
    let (sizes, rev) = (desk.desktop().plan(), desk.wm.layout_rev);
    let place = desk.rect("a");
    desk.carry("a", Point::new(600.0, 100.0));
    for x in 0..90 {
        desk.wm.carry_tile(Point::new(x as f32 * 11.0, 250.0));
        let plan = desk.desktop().plan();
        assert_eq!(plan, sizes, "no window has another size, place or focus");
    }
    assert_eq!(desk.wm.layout_rev, rev);
    assert!(before.structural_eq(&WmSnapshot::capture(&desk.wm)));

    // To the far edge: all three windows keep their size, a is last.
    desk.wm.carry_tile(Point::new(995.0, 250.0));
    let events = desk.wm.end_tiled_drag();
    let configured = |events: &[WmEvent], w| {
        let of =
            |e: &&WmEvent| matches!(e, WmEvent::ConfigureRequested { window, .. } if *window == w);
        events.iter().filter(of).count()
    };
    for name in ["a", "b", "c"] {
        assert_eq!(configured(&events, desk.window(name)), 1, "{name}");
    }
    assert_ne!(desk.rect("a"), place);
    assert_eq!(desk.wm.history.undo_depth(), 1);
}

#[test]
fn the_copy_is_under_the_pointer_and_the_well_stays() {
    let mut desk = Desk::build(ROW);
    desk.wm.focus_wrapping = Default::default();
    let place = desk.rect("b");
    // Picked up off its middle, at a point between pixels.
    let grip = Point::new(place.x + 40.25, 100.5);
    assert!(desk.wm.begin_tiled_drag(desk.window("b"), grip));
    let builds = {
        desk.desktop();
        desk.cache.builds()
    };
    for (x, y) in [(420.0, 90.0), (433.4, 91.6), (450.0, 130.0)] {
        let at = Point::new(x, y);
        desk.wm.carry_tile(at);
        let p = desk.placement("b");
        let (view, held) = (p.view.expect("a view"), p.carried.expect("carried"));
        assert!((held.x - grip.x).abs() < 1e-3 && (held.y - grip.y).abs() < 1e-3);
        // On the pixel that the cursor is drawn at.
        assert_eq!((held.x + view.offset.x).round(), x.round());
        assert_eq!((held.y + view.offset.y).round(), y.round());
        assert_eq!((view.scale, view.motion), (0.55, Motion::Follow));
        assert_eq!(p.outer, place, "the layout keeps its place");
        assert!(p.in_focus && p.lifted && p.plan.live);
        assert_eq!(desk.preview(PreviewKind::Well), Some(place));
        assert_eq!(desk.preview(PreviewKind::Drop), None, "over its own place");
    }
    let moved = desk.cache.moved().expect("steps of one window alone");
    assert_eq!(moved.window, desk.window("b"));
    assert!(moved.since >= builds, "the steps built no desktop anew");
    // The window the user had is still what has the focus.
    let focused = desk.wm.focused_window();
    assert_eq!(focused, Some(desk.window("c")));
    assert!(!desk.placement("c").in_focus, "one ring only");

    desk.wm.cancel_tiled_drag();
    let b = desk.placement("b");
    assert_eq!(b.carried, None);
    let back = b.view.expect("it settles back");
    assert_eq!((back.scale, back.motion), (1.0, Motion::Settle));
    assert!(desk.desktop().previews.is_empty());
}

#[test]
fn it_is_carried_to_another_workspace_and_output() {
    let mut desk = Desk::build("workspace 5; open x; workspace 1; open a; open b");
    desk.carry("a", Point::new(500.0, 250.0));
    desk.run("workspace 5");
    let p = desk.placement("a");
    let shown = desk.wm.active_workspace_id().expect("workspace");
    assert_eq!(p.space, Some(shown.into()), "it is where the user is");
    assert!(p.plan.live);
    assert_eq!(desk.preview(PreviewKind::Well), None, "its place is away");
    let rect = desk.preview(PreviewKind::Drop).expect("over x");
    desk.wm.end_tiled_drag();
    desk.check("drop");
    assert_eq!(desk.rect("a"), rect);
    assert_eq!(desk.on(0), "H[a*]");
    desk.run("workspace 1");
    assert_eq!(desk.on(0), "H[x* b]", "x took its place");

    desk.carry("b", Point::new(1200.0, 250.0));
    let on = desk.wm.outputs.values().nth(1).expect("output");
    let on = on.active_workspace;
    assert_eq!(desk.placement("b").space, Some(on.into()));
}

impl Desk {
    fn named(&self, workspace: &str) -> WorkspaceId {
        let found = self.wm.find_workspace_by_name(workspace);
        found.unwrap_or_else(|| panic!("no workspace {workspace}"))
    }

    /// Carry `name` from the picture of its workspace to `over`, and let it go there.
    fn drop_in_picture(&mut self, name: &str, over: Over) {
        let (window, at) = (self.window(name), self.rect(name).center());
        let from = self.wm.containers[&self.node(name)].workspace;
        let start = Over::Workspace(from, at);
        assert!(self.wm.begin_picture_drag(window, at, start), "{name}");
        self.wm.carry_picture(at, over);
        self.wm.end_tiled_drag();
        self.check("drop");
    }
}

/// Between workspaces that are not shown, by the same rules, and the user stays.
#[test]
fn a_picture_need_not_be_of_a_shown_workspace() {
    let script = "workspace 5; open x; open y; workspace 6; open z; workspace 1; open a; open b";
    let mut desk = Desk::build(script);
    let five = desk.named("5");
    let x = desk.rect("x");
    desk.drop_in_picture("b", Over::Workspace(five, part(x, 0.05, 0.5)));
    assert_eq!(desk.workspace(five), "H[b x y]");
    assert_eq!(desk.on(0), "H[a*]", "the focus stays where the user is");
    desk.drop_in_picture("z", Over::Workspace(five, desk.rect("y").center()));
    assert_eq!(desk.workspace(five), "H[b x z]");
    assert_eq!(desk.on(0), "H[a*]");
    // The last window of what the user sees leaves it empty and shown.
    desk.drop_in_picture("a", Over::Workspace(five, desk.rect("b").center()));
    assert_eq!(desk.workspace(five), "H[a x z]");
    assert_eq!(desk.on(0), "H[b*]");
    // One undo takes one drop back.
    desk.wm.apply(WmCommand::Undo);
    desk.check("undo");
    assert_eq!(desk.on(0), "H[a*]");
}

#[test]
fn a_new_workspace_gets_the_lowest_free_number() {
    let mut desk = Desk::build("workspace 4; open c; workspace 1; open a; open b");
    let outputs: Vec<_> = desk.wm.outputs.keys().copied().collect();
    // 1 and 4 are here, and the second output shows one of its own.
    let free = desk.wm.free_workspace_name(outputs[0]);
    assert!(desk.wm.find_workspace_by_name(&free).is_none());
    let below = (1..free.parse().expect("a number"))
        .all(|n: i32| desk.wm.find_workspace_by_name(&n.to_string()).is_some());
    assert!(below, "{free} is the lowest");
    desk.drop_in_picture("b", Over::NewWorkspace(outputs[1]));
    let new = desk.named(&free);
    assert_eq!(desk.workspace(new), "H[b]");
    assert_eq!(desk.wm.workspaces[&new].output, Some(outputs[1]));
    assert_eq!(desk.on(0), "H[a*]");

    // The user's own name for that number, and none that belongs to another output.
    let next = desk.wm.free_workspace_name(outputs[0]);
    let mail = format!("{next}: mail");
    desk.wm.workspace_bindings = vec![poise_wm::BoundWorkspace {
        name: mail.clone(),
        by_number: false,
    }];
    assert_eq!(desk.wm.free_workspace_name(outputs[0]), mail);
}

#[test]
fn a_floating_window_keeps_its_size_in_a_picture() {
    let mut desk = Desk::build("workspace 5; open x; workspace 1; open a; open f; floating enable");
    let five = desk.named("5");
    let size = desk.rect("f");
    desk.drop_in_picture("f", Over::Workspace(five, Point::new(400.0, 260.0)));
    assert_eq!(desk.workspace(five), "H[x] ~ f");
    let now = desk.rect("f");
    assert_eq!((now.w, now.h), (size.w, size.h));
    let c = now.center();
    assert!(
        (c.x - 400.0).abs() <= 1.0 && (c.y - 260.0).abs() <= 1.0,
        "{now:?}"
    );
    // Nothing goes below something fullscreen, and off the pictures it stays.
    desk.run("workspace 5; focus tiling; fullscreen enable; workspace 1");
    let before = desk.all();
    desk.drop_in_picture("a", Over::Workspace(five, Point::new(100.0, 100.0)));
    desk.drop_in_picture("a", Over::Nothing);
    assert_eq!(desk.all(), before);
}

#[test]
fn windows_that_come_and_go_during_the_drag() {
    // The target goes: another one is there.
    let mut desk = Desk::build(ROW);
    let c = desk.rect("c").center();
    desk.carry("a", c);
    let gone = desk.window("c");
    desk.wm.close_window(gone);
    let (target, _) = *desk.wm.tiled_drag().and_then(|d| d.landing()).expect("b");
    let at = Spot::Instead(desk.window("b"));
    assert!(matches!(target, Drop::Tile { at: spot, .. } if spot == at));
    desk.wm.end_tiled_drag();
    assert_eq!(desk.on(0), "H[b a*]");

    // The carried window goes: nothing is left to drop.
    let mut desk = Desk::build(ROW);
    desk.carry("a", c);
    let gone = desk.window("a");
    desk.wm.close_window(gone);
    assert!(desk.wm.tiled_drag().is_none());
    assert_eq!(desk.wm.end_tiled_drag(), []);
    assert_eq!(desk.on(0), "H[b c*]");
}

#[test]
fn a_master_and_its_stack() {
    let stack = format!("{ROW}; open d; poise_engine master-stack");
    for (name, onto, at, order) in [
        ("d", "a", (0.5, 0.5), "d b c a"),
        ("d", "a", (0.5, 0.05), "d a b c"),
        ("a", "c", (0.5, 0.95), "b c a d"),
        ("d", "c", (0.05, 0.9), "a b c d"),
    ] {
        let mut desk = Desk::build(&stack);
        desk.drop(name, part(desk.rect(onto), at.0, at.1));
        let mut names = ["a", "b", "c", "d"];
        // The master is in the left column alone.
        names.sort_by_key(|n| (desk.rect(n).x as i32, desk.rect(n).y as i32));
        assert_eq!(names.join(" "), order, "{name} at {at:?} of {onto}");
        assert_eq!(desk.wm.focused_window(), Some(desk.window(name)));
        // The layout has that order. The tree is for when it is manual again.
        assert_eq!(desk.on(0).replace('*', ""), "H[a b c d]");
    }
}

/// The columns of the strip on the first output.
fn columns(desk: &Desk) -> Vec<Vec<String>> {
    let output = desk.wm.outputs.values().next().expect("output");
    let ws = &desk.wm.workspaces[&output.active_workspace];
    let title = |w: &WindowId| {
        let node = desk.wm.window_to_node[w];
        desk.describe(node)
    };
    (ws.engine_state.scrolling.columns.iter())
        .map(|c| c.windows.iter().map(title).collect())
        .collect()
}

#[test]
fn a_scrolling_strip() {
    // Half of the output for each column; c has the focus, so b and c are in view.
    let strip = &format!("poise_engine scrolling; {ROW}");
    for (name, x, y, want) in [
        ("c", 20.0, 250.0, vec![vec!["a"], vec!["c*"], vec!["b"]]),
        ("b", 750.0, 250.0, vec![vec!["a"], vec!["c"], vec!["b*"]]),
        ("b", 990.0, 250.0, vec![vec!["a"], vec!["c"], vec!["b*"]]),
        ("c", 250.0, 480.0, vec![vec!["a"], vec!["b", "c*"]]),
        ("c", 250.0, 20.0, vec![vec!["a"], vec!["c*", "b"]]),
    ] {
        let mut desk = Desk::build(strip);
        let at = Point::new(x, y);
        // The pointer is on the screen, the containers are on the strip.
        let on_screen = desk.rect(name).center().offset(-500.0, 0.0);
        assert!(desk.wm.begin_tiled_drag(desk.window(name), on_screen));
        desk.wm.carry_tile(at);
        let shown = desk.preview(PreviewKind::Drop).expect("a target");
        assert!(shown.x > -1.0 && shown.right() < 1001.0, "{shown:?}");
        desk.wm.end_tiled_drag();
        desk.check("drop");
        assert_eq!(columns(&desk), want, "{name} at {x}, {y}");
    }
    // Beside the column it is beside already.
    let desk = Desk::build(strip);
    let target = |x: f32| (desk.wm).drop_target(desk.window("c"), Point::new(x, 250.0));
    assert_eq!(target(490.0), None);

    // To and from a workspace with a tree.
    let mut desk = Desk::build(&format!("{strip}; focus output O1; open x"));
    desk.drop("x", Point::new(520.0, 250.0));
    assert_eq!(
        columns(&desk),
        [vec!["a"], vec!["b"], vec!["x*"], vec!["c"]]
    );
    assert_eq!(desk.on(1), "H[]");
}

/// The workspace is a stack itself, and the focused window goes into a split in it that is not the
/// one in front.
#[test]
fn a_focused_window_moved_into_a_split_of_a_stacked_workspace_is_seen() {
    let script = "open a; focus parent; layout stacking; open b; splitv; focus parent; open c";
    let mut desk = Desk::build(script);
    assert_eq!(desk.on(0), "S[a V[b] c*]");
    let (window, container) = (desk.window("c"), desk.node("b"));
    let side = poise_wm::Direction::Up;
    let to = Drop::Tree { container, side };
    let mut dropped = desk.wm.clone();
    dropped.apply(WmCommand::DropWindow { window, to });
    assert!(dropped.is_window_visible(window));

    desk.run("open d; focus up; move up");
    assert_eq!(desk.on(0), "S[a V[b c*] d]");
    assert!(desk.wm.is_window_visible(window));
}

/// The preview was on an empty workspace of an output that goes.
#[test]
fn an_output_that_goes_takes_the_target_with_it() {
    let mut desk = Desk::build("open a; open b");
    let before = desk.on(0);
    desk.carry("a", Point::new(1500.0, 250.0));
    assert!(desk.preview(PreviewKind::Drop).is_some());
    let second = desk.wm.find_output_by_name("O1").expect("output");
    desk.wm.remove_output(second);
    assert_eq!(desk.preview(PreviewKind::Drop), None);
    desk.wm.end_tiled_drag();
    desk.check("drop");
    assert_eq!(desk.on(0), before);
}

const COMMANDS: [&str; 22] = [
    "splitv",
    "splith",
    "layout tabbed",
    "layout stacking",
    "layout splitv",
    "layout toggle split",
    "focus left",
    "focus right",
    "focus up",
    "focus parent",
    "move left",
    "move up",
    "floating toggle",
    "resize grow width 10 ppt",
    "focus output O0",
    "focus output O1",
    "poise_layout stack_zoom toggle",
    "poise_layout column_width cycle",
    "poise_layout scroll 300",
    "poise_layout consume left",
    "poise_layout preselect up",
    "poise_layout balance",
];

/// A desk that opens windows and runs commands in some order.
fn desks() -> impl Strategy<Value = (Vec<Option<usize>>, LayoutEngineKind, f32)> {
    let step = prop_oneof![
        2 => Just(None),
        3 => (0..COMMANDS.len()).prop_map(Some),
    ];
    let steps = prop::collection::vec(step, 2..24);
    let layout = prop_oneof![
        Just(LayoutEngineKind::ManualTree),
        prop::sample::select(&ALL_LAYOUTS[..]),
    ];
    (steps, layout, prop_oneof![Just(0.0f32), Just(10.0)])
}

fn random_desk((steps, engine, gap): &(Vec<Option<usize>>, LayoutEngineKind, f32)) -> Desk {
    let mut desk = Desk::build("");
    desk.wm.set_gaps(*gap, 0.0);
    desk.wm.apply(WmCommand::SetWorkspaceEngine(*engine));
    for (i, step) in steps.iter().enumerate() {
        match step {
            None => {
                desk.wm.open_window(format!("w{i}"), format!("w{i}"));
            }
            // Some of them have nothing to do, which is an error of theirs.
            Some(command) => {
                let _ = desk.wm.run_commands(COMMANDS[*command]);
            }
        }
        desk.check("a random step");
    }
    desk
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(192))]

    /// Whatever the tree is, each point has one target or none, the preview is where the window
    /// then is, no window is lost, and one undo brings everything back.
    #[test]
    fn a_drop_lands_where_it_says_and_keeps_every_window(
        desk in desks(),
        which in any::<prop::sample::Index>(),
        points in prop::collection::vec((0.0f32..2000.0, 0.0f32..500.0), 8),
    ) {
        let mut desk = random_desk(&desk);
        // Undo gives no strip back to a hand.
        desk.wm.run_commands("poise_layout scroll end");
        let tiles: Vec<WindowId> = (desk.wm.window_to_node.keys().copied())
            .filter(|w| desk.wm.is_draggable_tile(*w))
            .collect();
        prop_assume!(!tiles.is_empty());
        let window = *which.get(&tiles);
        let before = WmSnapshot::capture(&desk.wm);
        let floating: BTreeMap<_, _> = (desk.wm.window_to_node.iter())
            .filter(|(_, n)| desk.wm.is_floating(**n))
            .map(|(w, n)| (*w, desk.wm.containers[n].rect))
            .collect();
        for (x, y) in points {
            let at = Point::new(x, y);
            let mut wm = desk.wm.clone();
            let target = wm.drop_target(window, at);
            prop_assert_eq!(target, wm.drop_target(window, at));
            let Some(target) = target else { continue };
            let landing = wm.drop_landing(window, target);
            prop_assert!(before.structural_eq(&WmSnapshot::capture(&wm)), "looking changes nothing");
            let Some(landing) = landing else {
                return Err(TestCaseError::fail(format!("{target:?} is not possible\n{}", desk.all())));
            };

            let outcome = wm.apply_transaction("drop", vec![WmCommand::DropWindow { window, to: target }]);
            prop_assert!(outcome.failures.is_empty(), "{:?}", outcome.failures);
            prop_assert!(outcome.checkpoint_id.is_some(), "{target:?} changed nothing\n{}", desk.all());
            if let Err(error) = wm.check_invariants() {
                return Err(TestCaseError::fail(format!("{target:?}: {error}\n{}", desk.all())));
            }
            prop_assert!(wm.window_to_node.keys().eq(desk.wm.window_to_node.keys()));
            for (w, rect) in &floating {
                prop_assert_eq!(wm.window_rect(*w), Some(*rect), "a floating window stays");
            }
            prop_assert_eq!(wm.focused_window(), Some(window));
            prop_assert!(wm.is_window_visible(window), "{target:?} hid it\n{}", desk.all());
            let rect = wm.screen_rect(wm.window_to_node[&window]).expect("rect");
            prop_assert!(landing.rect.approx_eq(rect, 0.01));
            prop_assert_eq!(Some(landing.workspace), wm.window_workspace(window));

            prop_assert!(wm.undo().is_some());
            prop_assert!(before.structural_eq(&WmSnapshot::capture(&wm)), "undo brings all back");
        }
    }

    /// Carrying a tile about gives the desktop that a build from scratch gives, step for step (a
    /// debug assertion of `DesktopCache`), and giving it up leaves nothing behind.
    #[test]
    fn carrying_changes_nothing(
        desk in desks(),
        which in any::<prop::sample::Index>(),
        points in prop::collection::vec((-50.0f32..2050.0, -20.0f32..520.0), 1..12),
    ) {
        let mut desk = random_desk(&desk);
        let tiles: Vec<WindowId> = (desk.wm.window_to_node.keys().copied())
            .filter(|w| desk.wm.is_draggable_tile(*w))
            .collect();
        prop_assume!(!tiles.is_empty());
        let window = *which.get(&tiles);
        let before = WmSnapshot::capture(&desk.wm);
        let plan = desk.desktop().plan();
        let start = desk.wm.window_rect(window).expect("rect").center();
        if desk.wm.begin_tiled_drag(window, start) {
            for (x, y) in points {
                desk.wm.carry_tile(Point::new(x, y));
                let carried = desk.desktop().plan();
                for (w, plan) in &plan.windows {
                    let now = &carried.windows[w];
                    prop_assert_eq!(now.size, plan.size);
                    prop_assert_eq!(now.states, plan.states);
                    prop_assert_eq!(now.output, plan.output);
                }
                prop_assert_eq!(carried.focus, plan.focus);
            }
            desk.wm.cancel_tiled_drag();
        }
        prop_assert!(before.structural_eq(&WmSnapshot::capture(&desk.wm)));
    }
}

impl Desk {
    /// Carry `name`, which is put away, to `over`, and let it go there.
    fn drop_from_scratchpad(&mut self, name: &str, over: Option<Over>, at: Point) {
        let window = self.window(name);
        assert!(
            self.wm.begin_put_away_drag(window, (0.5, 0.5), at),
            "{name}"
        );
        match over {
            Some(over) => self.wm.carry_picture(at, over),
            None => self.wm.carry_tile(at),
        }
        self.wm.end_tiled_drag();
        self.check("drop");
    }

    fn put_away(&self) -> Vec<String> {
        self.wm.put_away().map(|id| self.describe(id)).collect()
    }
}

/// From the scratchpad it lands as a tile does, where the preview was, and has left it for good.
#[test]
fn what_was_put_away_lands_as_a_tile() {
    let start = "workspace 5; open x; open y; workspace 1; open a; open b; move scratchpad; open c; \
                 move scratchpad";
    let mut desk = Desk::build(start);
    assert_eq!(
        desk.put_away(),
        ["b", "c"],
        "the first put away comes first"
    );
    let (five, one) = (desk.named("5"), desk.named("1"));

    // To a workspace that is not shown: the user stays where they are.
    let at = part(desk.rect("x"), 0.05, 0.5);
    let b = desk.window("b");
    assert!(desk.wm.begin_put_away_drag(b, (0.5, 0.5), at));
    desk.wm.carry_picture(at, Over::Workspace(five, at));
    let landing = desk.wm.tiled_drag().and_then(|d| d.landing().copied());
    let (_, landing) = landing.expect("it says where it lands");
    desk.wm.end_tiled_drag();
    desk.check("drop");
    assert_eq!(desk.workspace(five), "H[b x y]");
    assert_eq!(desk.rect("b"), landing.rect);
    assert_eq!(desk.on(0), "H[a*]");
    assert_eq!(desk.put_away(), ["c"]);
    assert!(!desk.wm.is_scratchpad_hidden(desk.node("b")));
    // One undo puts it back.
    desk.wm.apply(WmCommand::Undo);
    desk.check("undo");
    assert_eq!(desk.put_away(), ["b", "c"]);
    assert_eq!(desk.workspace(five), "H[x y]");

    // To the one that is shown, also from the desktop when the pictures went meanwhile.
    let at = part(desk.rect("a"), 0.95, 0.5);
    desk.drop_from_scratchpad("c", Some(Over::Workspace(one, at)), at);
    assert_eq!(desk.on(0), "H[a c*]");
    let at = part(desk.rect("a"), 0.05, 0.5);
    desk.drop_from_scratchpad("b", None, at);
    assert_eq!(desk.on(0), "H[b* a c]");
    assert!(desk.put_away().is_empty());
}

/// Beside everything, and back among the others, it stays put away. The empty place makes a workspace.
#[test]
fn what_was_put_away_goes_back_or_to_a_new_workspace() {
    let mut desk = Desk::build("open a; open b; move scratchpad");
    let at = Point::new(500.0, 480.0);
    for over in [Over::Nothing, Over::PutAway] {
        desk.drop_from_scratchpad("b", Some(over), at);
        assert_eq!(desk.put_away(), ["b"], "{over:?}");
        assert_eq!(desk.on(0), "H[a*]");
    }
    let output = desk.wm.find_output_by_name("O0").expect("output");
    desk.drop_from_scratchpad("b", Some(Over::NewWorkspace(output)), at);
    assert!(desk.put_away().is_empty());
    let new = desk.wm.containers[&desk.node("b")].workspace;
    assert_eq!(desk.workspace(new), "H[b]");
    assert_eq!(desk.on(0), "H[a*]");
}

/// Where everything floats it does too, where it was let go, and is out of the scratchpad.
#[test]
fn what_was_put_away_floats_on_a_workspace_that_floats() {
    let mut desk = Desk::build("poise_engine floating; open a; open b; move scratchpad");
    let one = desk.named("1");
    let at = Point::new(400.0, 200.0);
    desk.drop_from_scratchpad("b", Some(Over::Workspace(one, at)), at);
    assert!(desk.put_away().is_empty());
    assert!(desk.wm.containers[&desk.node("b")].floating);
    assert!(desk.rect("b").contains(at));
}

/// A window of a workspace is put away by a drop on those that are.
#[test]
fn a_drop_on_what_is_put_away_puts_a_window_away() {
    let mut desk = Desk::build("open a; open b; open c; move scratchpad");
    desk.drop_in_picture("a", Over::PutAway);
    assert_eq!(desk.put_away(), ["c", "a"]);
    assert_eq!(desk.on(0), "H[b*]");
    desk.wm.apply(WmCommand::Undo);
    desk.check("undo");
    assert_eq!(desk.put_away(), ["c"]);
    assert_eq!(desk.on(0), "H[a b*]");
}
