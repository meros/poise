//! Tier 1: a window that a drag of its app carries (xdg-toplevel-drag). It opens in the hand, takes
//! no place before it lands, and then it is like any tile that the pointer let go.

use poise_desktop::PreviewKind;
use poise_math::{Point, Rect};
use poise_shell::{Event, OutputInfo, Request, WindowInfo, World};
use poise_wm::desktop::DesktopCache;
use poise_wm::{ALL_LAYOUTS, ContainerKind, WindowId, WmCommand, WmState};

struct Desk {
    world: World,
    wm: WmState,
}

impl Desk {
    /// Two outputs of 1000x500 side by side, after `commands`, with a window for each name.
    fn new(commands: &str, names: &[&str]) -> Self {
        let mut world = World::new();
        let mut wm = WmState::new();
        for (i, name) in ["A", "B"].into_iter().enumerate() {
            let rect = Rect::new(1000.0 * i as f32, 0.0, 1000.0, 500.0);
            let output = world.add_output(OutputInfo {
                name: name.into(),
                rect,
                usable: rect,
                scale: 1.0,
                refresh_mhz: 60_000,
                make: String::new(),
                model: String::new(),
                serial: String::new(),
            });
            wm.event(&world, &Event::OutputAdded { output });
        }
        let mut desk = Self { world, wm };
        desk.run("focus output A");
        desk.run(commands);
        for name in names {
            desk.open(name, None);
        }
        desk
    }

    fn run(&mut self, commands: &str) {
        let (_, results) = self.wm.run_commands(commands);
        assert!(results.iter().all(Result::is_ok), "{commands}: {results:?}");
    }

    fn open(&mut self, name: &str, carried: Option<(i32, i32)>) -> WindowId {
        let window = self.world.open_window(WindowInfo {
            title: name.into(),
            app_id: name.into(),
            size: (400, 200),
            carried,
            ..WindowInfo::default()
        });
        self.wm.event(&self.world, &Event::WindowOpened { window });
        self.check();
        window
    }

    /// A tab is dragged out: a new window in the hand of the pointer at `at`.
    fn drag_out(&mut self, at: Point) -> WindowId {
        self.wm.pointer = Some(at);
        let tab = self.open("tab", Some((40, 20)));
        assert!(
            self.wm
                .begin_app_drag(tab, Point::new(40.0, 20.0), at, None)
        );
        tab
    }

    fn check(&self) {
        self.wm.check_invariants().expect("the tree is whole");
    }

    fn drop(&mut self) {
        self.wm.end_tiled_drag();
        self.check();
    }

    fn rect(&self, window: WindowId) -> Rect {
        self.wm.containers[&self.wm.window_to_node[&window]].rect
    }

    /// The titles tiled on what output `index` shows, in order, and those that float there.
    fn on(&self, index: usize) -> (Vec<String>, Vec<String>) {
        let output = self.wm.outputs.values().nth(index).expect("output");
        let ws = &self.wm.workspaces[&output.active_workspace];
        let mut tiled = Vec::new();
        let mut left = vec![ws.root];
        while let Some(id) = left.pop() {
            match &self.wm.containers[&id].kind {
                ContainerKind::Leaf(meta) => tiled.push(meta.title.clone()),
                ContainerKind::Branch { children, .. } => left.extend(children.iter().rev()),
            }
        }
        let title = |id| self.wm.containers[id].as_leaf().map(|m| m.title.clone());
        (tiled, ws.floating.iter().filter_map(title).collect())
    }

    fn tiled(&self, index: usize) -> Vec<String> {
        let (tiled, floating) = self.on(index);
        assert_eq!(floating, [""; 0], "nothing floats");
        tiled
    }
}

const MIDDLE: Point = Point { x: 500.0, y: 250.0 };

#[test]
fn it_takes_no_place_and_no_focus_while_it_is_in_the_hand() {
    let mut desk = Desk::new("", &["a", "b"]);
    let before: Vec<_> = desk.wm.window_to_node.keys().copied().collect();
    let rects: Vec<_> = before.iter().map(|w| desk.rect(*w)).collect();
    let focused = desk.wm.focused_window();
    let tab = desk.drag_out(MIDDLE);
    for x in [10.0, 300.0, 700.0, 1500.0] {
        desk.wm.carry_tile(Point::new(x, 250.0));
        assert_eq!(desk.wm.tiled_drag().map(|d| d.window()), Some(tab));
        assert_eq!(
            before.iter().map(|w| desk.rect(*w)).collect::<Vec<_>>(),
            rects
        );
        assert_eq!(desk.wm.focused_window(), focused);
    }
    let content = desk.wm.containers[&desk.wm.window_to_node[&tab]].floating_rect;
    assert_eq!((content.w, content.h), (400.0, 200.0), "as its app made it");
}

#[test]
fn it_lands_where_the_preview_says_with_the_focus() {
    for (x, order) in [
        (20.0, ["tab", "a", "b"]),
        (980.0, ["a", "b", "tab"]),
        (510.0, ["a", "tab", "b"]),
    ] {
        let mut desk = Desk::new("", &["a", "b"]);
        let tab = desk.drag_out(MIDDLE);
        desk.wm.carry_tile(Point::new(x, 250.0));
        let previews = DesktopCache::default()
            .desktop(&desk.wm, &Default::default(), &Default::default())
            .previews
            .clone();
        let shown = previews.iter().find(|p| p.kind == PreviewKind::Drop);
        let shown = shown.expect("a place").rect;
        assert_eq!(previews.len(), 1, "it left no place behind");
        desk.drop();
        assert_eq!(desk.tiled(0), order);
        assert_eq!(desk.rect(tab), shown);
        assert_eq!(desk.wm.focused_window(), Some(tab));
    }
}

#[test]
fn every_layout_takes_it() {
    for layout in ALL_LAYOUTS {
        let mut desk = Desk::new("", &["a", "b", "c"]);
        desk.wm.apply(WmCommand::SetWorkspaceEngine(layout));
        desk.check();
        for x in [5.0, 250.0, 500.0, 750.0, 995.0] {
            let tab = desk.drag_out(MIDDLE);
            desk.wm.carry_tile(Point::new(x, 200.0));
            desk.drop();
            assert!(desk.wm.is_draggable_tile(tab), "{layout:?} at {x}");
            assert_eq!(desk.on(0).0.len(), 4, "{layout:?} at {x}");
            desk.wm.close_window(tab);
            desk.check();
        }
    }
}

#[test]
fn it_lands_on_an_empty_workspace_and_on_another_output() {
    let mut desk = Desk::new("", &["a"]);
    let tab = desk.drag_out(MIDDLE);
    desk.wm.carry_tile(Point::new(1500.0, 250.0));
    desk.drop();
    assert_eq!(
        (desk.tiled(0), desk.tiled(1)),
        (vec!["a".into()], vec!["tab".into()])
    );
    assert_eq!(desk.wm.focused_window(), Some(tab));
}

#[test]
fn without_a_target_and_given_up_it_is_a_tile() {
    // Beyond the outputs is no target.
    let mut desk = Desk::new("", &["a"]);
    let tab = desk.drag_out(MIDDLE);
    desk.wm.carry_tile(Point::new(500.0, 900.0));
    assert!(desk.wm.tiled_drag().expect("carried").landing().is_none());
    desk.drop();
    assert_eq!(desk.tiled(0), ["a", "tab"]);
    assert_eq!(desk.wm.focused_window(), Some(tab));

    let mut desk = Desk::new("", &["a"]);
    let focused = desk.wm.focused_window();
    desk.drag_out(MIDDLE);
    desk.wm.cancel_tiled_drag();
    desk.check();
    assert_eq!(desk.tiled(0), ["a", "tab"]);
    assert_eq!(desk.wm.focused_window(), focused);
}

#[test]
fn it_can_close_in_the_hand() {
    let mut desk = Desk::new("", &["a", "b"]);
    let tab = desk.drag_out(MIDDLE);
    desk.wm.close_window(tab);
    desk.check();
    assert!(desk.wm.tiled_drag().is_none());
    assert_eq!(desk.tiled(0), ["a", "b"]);
}

#[test]
fn the_next_poise_finds_it_as_a_tile() {
    let mut desk = Desk::new("", &["a"]);
    let tab = desk.drag_out(MIDDLE);
    let session = desk.wm.session();
    assert!(desk.wm.tiled_drag().is_some(), "to read it changes nothing");
    let kept = &session.containers[&desk.wm.window_to_node[&tab]];
    assert!(!kept.floating && kept.parent.is_some());
    assert!(desk.wm.containers[&desk.wm.window_to_node[&tab]].floating);
}

#[test]
fn a_rule_that_lets_it_float_counts() {
    let mut desk = Desk::new("for_window [title=\"^tab$\"] floating enable", &["a"]);
    desk.wm.pointer = Some(MIDDLE);
    let tab = desk.open("tab", Some((40, 20)));
    assert!(!desk.wm.begin_app_drag(tab, Point::ZERO, MIDDLE, None));
    assert!(desk.wm.floats_for_itself(tab));
    assert!(desk.wm.begin_floating_drag(tab).is_some());
}

#[test]
fn it_stays_a_floating_window_on_a_floating_desktop() {
    let mut desk = Desk::new("poise_engine floating", &["a"]);
    desk.wm.pointer = Some(MIDDLE);
    let tab = desk.open("tab", Some((40, 20)));
    assert!(desk.wm.floats_for_itself(tab));
    assert!(desk.wm.tiled_drag().is_none());
}

#[test]
fn a_window_that_is_a_tile_already_is_carried_as_any_tile() {
    let mut desk = Desk::new("", &["a", "b"]);
    let a = desk.world.windows().next().expect("a").0;
    let place = desk.rect(a);
    assert!(
        desk.wm
            .begin_app_drag(a, Point::new(40.0, 20.0), Point::new(60.0, 30.0), None)
    );
    assert_eq!(desk.rect(a), place, "its place stays empty until it lands");
    desk.wm.carry_tile(Point::new(980.0, 250.0));
    desk.drop();
    assert_eq!(desk.tiled(0), ["b", "a"]);
}

#[test]
fn the_requests_are_the_shells() {
    let mut desk = Desk::new("", &["a"]);
    let a = desk.world.windows().next().expect("a").0;
    let carry = Request::Carry { held: Point::ZERO };
    for request in [carry, Request::CarryEnd { dropped: true }] {
        let event = Event::Request { window: a, request };
        assert_eq!(desk.wm.event(&desk.world, &event), []);
    }
}
