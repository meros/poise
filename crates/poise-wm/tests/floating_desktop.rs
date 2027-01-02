//! A workspace where windows open floating (`poise_engine floating`), and windows that are
//! maximised.

use std::collections::BTreeMap;

use poise_desktop::{FrameKind, FrameMetrics, Insets, LookMetrics, PartKind};
use poise_math::{Point, Rect};
use poise_shell::{DecorationWish, Edges, Event, OutputInfo, Request, WindowInfo, World};
use poise_types::Border;
use poise_wm::desktop::DesktopCache;
use poise_wm::{Beyond, Direction, FloatReason, Over, WindowId, WmCommand, WmState, WorkspaceId};

const BORDER: f32 = 2.0;
const BAR: f32 = 30.0;
/// What the panels leave of the first output.
const WORK: Rect = Rect::new(0.0, 40.0, 1600.0, 860.0);

struct Desk {
    world: World,
    wm: WmState,
}

impl Desk {
    /// Two outputs beside each other, and a look with title bars on what floats.
    fn new() -> Self {
        let mut desk = Self {
            world: World::new(),
            wm: WmState::new(),
        };
        for (name, x) in [("A", 0.0), ("B", 1600.0)] {
            let rect = Rect::new(x, 0.0, 1600.0, 900.0);
            let mut usable = rect;
            if name == "A" {
                usable = WORK;
            }
            let id = desk.world.add_output(OutputInfo {
                name: name.into(),
                make: "Poise".into(),
                model: "Virtual".into(),
                serial: String::new(),
                rect,
                usable,
                scale: 1.0,
                refresh_mhz: 60_000,
            });
            for event in [
                Event::OutputAdded { output: id },
                Event::OutputChanged { output: id },
            ] {
                desk.wm.event(&desk.world, &event);
            }
        }
        desk.wm.border_width = BORDER;
        let mut look = LookMetrics::default();
        for (kind, top) in [(FrameKind::Normal, 0.0), (FrameKind::Floating, BAR)] {
            let inner = Insets {
                top,
                ..Insets::default()
            };
            let frame = FrameMetrics {
                border: BORDER,
                inner,
            };
            look.frames.insert(kind, frame);
        }
        desk.wm.take_look_metrics(&look);
        desk.run("focus output A");
        desk
    }

    fn run(&mut self, commands: &str) {
        let (_, results) = self.wm.run_commands(commands);
        assert!(results.iter().all(Result::is_ok), "{commands}: {results:?}");
    }

    /// A change that can be undone.
    fn step(&mut self, commands: &str) {
        let parsed = poise_wm::parse_sway_commands(commands).expect("commands");
        self.wm.apply_transaction(commands, parsed);
    }

    fn open(&mut self, info: WindowInfo) -> WindowId {
        let window = self.world.open_window(info);
        self.wm.event(&self.world, &Event::WindowOpened { window });
        window
    }

    /// An app with a window of 500 x 300 that leaves its title bar to Poise.
    fn app(&mut self, title: &str) -> WindowId {
        self.open(app(title))
    }

    fn floats(&self, window: WindowId) -> bool {
        let node = self.wm.window_to_node[&window];
        self.wm.is_floating(node)
    }

    fn outer(&self, window: WindowId) -> Rect {
        self.wm.window_rect(window).expect("placed")
    }

    /// Where its client draws.
    fn content(&self, window: WindowId) -> Rect {
        let node = self.wm.window_to_node[&window];
        let outer = self.outer(window);
        let bar = self.wm.title_bar_height(node);
        let r = outer.inset(self.wm.effective_border_width(node));
        Rect::new(r.x, r.y + bar, r.w, r.h - bar)
    }

    fn workspace(&self, name: &str) -> WorkspaceId {
        self.wm.find_workspace_by_name(name).expect("there")
    }

    fn focused(&self) -> Option<WindowId> {
        self.wm.focused_window()
    }
}

fn app(title: &str) -> WindowInfo {
    WindowInfo {
        title: title.into(),
        app_id: title.into(),
        decoration: DecorationWish::Server,
        size: (500, 300),
        ..WindowInfo::default()
    }
}

#[test]
fn windows_open_floating_in_their_own_size_one_beside_the_other() {
    let mut desk = Desk::new();
    let tile = desk.app("tile");
    desk.run("poise_engine floating");
    assert!(!desk.floats(tile), "what is there stays");
    let windows: Vec<WindowId> = (0..40).map(|i| desk.app(&format!("w{i}"))).collect();
    let mut corners = Vec::new();
    for &window in &windows {
        assert!(desk.floats(window));
        let content = desk.content(window);
        assert_eq!((content.w, content.h), (500.0, 300.0));
        let outer = desk.outer(window);
        assert_eq!(outer.intersection(WORK), Some(outer), "{window} is in view");
        corners.push(outer.origin());
    }
    for (i, a) in corners.iter().enumerate() {
        for b in &corners[i + 1..] {
            assert!((a.x - b.x).abs() >= 16.0 || (a.y - b.y).abs() >= 16.0);
        }
    }
    assert_eq!(desk.focused(), windows.last().copied());
}

#[test]
fn a_window_with_its_own_bar_does_not_open_over_one_of_the_same_size() {
    let mut desk = Desk::new();
    desk.run("poise_engine floating");
    let ours = desk.app("ours");
    let own_bar = desk.open(WindowInfo {
        decoration: DecorationWish::Client,
        ..app("own bar")
    });
    let (a, b) = (desk.outer(ours), desk.outer(own_bar));
    assert!(
        (b.x - a.x).abs() >= 32.0 || (b.y - a.y).abs() >= 32.0,
        "{a:?} {b:?}"
    );
}

#[test]
fn a_window_larger_than_the_screen_fits_and_one_that_says_no_size_gets_one() {
    let mut desk = Desk::new();
    desk.run("poise_engine floating");
    let large = desk.open(WindowInfo {
        size: (5000, 5000),
        ..app("large")
    });
    assert_eq!(desk.outer(large), WORK);
    let vague = desk.open(WindowInfo {
        size: (0, 0),
        ..app("vague")
    });
    let outer = desk.outer(vague);
    assert!(outer.w >= 400.0 && outer.h >= 400.0 && outer.intersection(WORK) == Some(outer));
}

#[test]
fn a_dialog_is_over_its_parent() {
    let mut desk = Desk::new();
    desk.run("poise_engine floating");
    let parent = desk.app("parent");
    desk.run("move position 1000 px 100 px");
    let dialog = desk.open(WindowInfo {
        size: (200, 100),
        parent: Some(parent),
        has_parent: true,
        ..app("dialog")
    });
    let (over, at) = (desk.outer(parent).center(), desk.outer(dialog).center());
    assert!((over.x - at.x).abs() < 1.0 && (over.y - at.y).abs() < 1.0);
    let node = desk.wm.window_to_node[&dialog];
    assert_eq!(desk.wm.containers[&node].float_reason, FloatReason::Asked);
}

#[test]
fn a_float_of_the_desktop_is_a_tile_elsewhere_and_a_float_again_when_it_is_back() {
    let mut desk = Desk::new();
    desk.run("workspace desk, poise_engine floating");
    let free = desk.app("free");
    let own = desk.content(free);
    let asked = desk.app("asked");
    desk.run("[title=asked] floating enable");
    desk.run("[title=free] move container to workspace tiles");
    desk.run("[title=asked] move container to workspace tiles");
    assert!(!desk.floats(free));
    assert!(desk.floats(asked), "it floats wherever it goes");
    desk.run("[title=free] move container to workspace desk");
    assert!(desk.floats(free));
    assert_eq!(desk.content(free).size(), own.size());
    // And a tile that comes here floats.
    desk.run("workspace tiles");
    let tile = desk.app("tile");
    assert!(!desk.floats(tile));
    desk.run("move container to workspace desk");
    assert!(desk.floats(tile));
}

#[test]
fn the_scratchpad_keeps_what_it_has_floating() {
    let mut desk = Desk::new();
    desk.run("workspace desk, poise_engine floating");
    let free = desk.app("free");
    desk.run("move scratchpad, workspace tiles, scratchpad show");
    assert!(desk.floats(free));
    assert_eq!(
        desk.wm.window_workspace(free),
        Some(desk.workspace("tiles"))
    );
}

#[test]
fn another_engine_tiles_the_windows_of_the_desktop_and_leaves_the_others() {
    let mut desk = Desk::new();
    desk.run("poise_engine floating");
    let a = desk.app("a");
    let b = desk.app("b");
    desk.run("[title=b] floating disable; [title=b] floating enable");
    desk.run("poise_engine manual");
    assert!(!desk.floats(a));
    assert!(desk.floats(b), "the user floated it");
    let c = desk.app("c");
    assert!(!desk.floats(c));
}

#[test]
fn a_drag_to_another_screen_tiles_what_only_floats_for_the_desktop() {
    let mut desk = Desk::new();
    desk.run("poise_engine floating");
    let window = desk.app("a");
    let from = desk.wm.begin_floating_drag(window).expect("it floats");
    desk.wm
        .update_floating_drag(window, from.translate(1600.0, 0.0));
    assert!(desk.floats(window), "while it is held");
    desk.wm.end_floating_drag(window);
    assert!(!desk.floats(window));
    assert_eq!(desk.outer(window), Rect::new(1600.0, 0.0, 1600.0, 900.0));
}

#[test]
fn undo_and_a_session_bring_the_desktop_back() {
    let mut desk = Desk::new();
    desk.run("poise_engine floating");
    let a = desk.app("a");
    let before = desk.outer(a);
    desk.step("poise_engine dwindle");
    assert!(!desk.floats(a));
    // Undone or not, the app still wants a title bar.
    desk.wm.undo().expect("a step");
    let node = desk.wm.window_to_node[&a];
    let meta = desk.wm.containers[&node].as_leaf().expect("a window");
    assert_eq!(meta.decoration, DecorationWish::Server);
    assert!(desk.floats(a));
    assert_eq!(desk.outer(a), before);
    desk.step("poise_maximize");
    assert_eq!(desk.outer(a), WORK);
    let json = serde_json::to_string(&desk.wm.session()).expect("a session");
    let mut again = desk.wm.clone();
    again
        .restore_session(serde_json::from_str(&json).expect("reads"))
        .expect("fits");
    // The app says it again when it is back.
    again.set_window_decoration(a, DecorationWish::Server);
    assert_eq!(again.window_rect(a), Some(WORK));
    again.run_commands("poise_maximize");
    assert_eq!(again.window_rect(a), Some(before));
    desk.wm.undo().expect("a step");
    assert_eq!(desk.outer(a), before);
}

#[test]
fn focus_goes_by_where_windows_are_and_then_to_the_next_screen() {
    let mut desk = Desk::new();
    desk.run("focus output B, poise_engine floating");
    let far = desk.app("far");
    desk.run("move position 900 px 100 px");
    let near = desk.app("near");
    desk.run("move position 100 px 300 px");
    desk.run("focus output A");
    let tile = desk.app("tile");
    desk.run("poise_engine floating");
    let left = desk.app("left");
    desk.run("move position 0 px 100 px");
    let right = desk.app("right");
    desk.run("move position 1080 px 100 px");
    desk.run("focus left");
    assert_eq!(desk.focused(), Some(tile), "the tile is between them");
    desk.run("focus left");
    assert_eq!(desk.focused(), Some(left));
    desk.run("focus left");
    assert_eq!(desk.focused(), Some(left), "nothing is further left");
    desk.run("focus right, focus right");
    assert_eq!(desk.focused(), Some(right));
    desk.run("focus right");
    assert_eq!(desk.focused(), Some(near), "nearest to that screen");
    desk.run("focus right");
    assert_eq!(desk.focused(), Some(far));
}

#[test]
fn a_maximised_window_fills_the_work_area_and_comes_back() {
    let mut desk = Desk::new();
    let a = desk.app("a");
    let (_, results) = desk.wm.run_commands("poise_maximize");
    assert!(results[0].is_err(), "a tile is not maximised");
    desk.run("floating enable, resize set 600 px 400 px, move position 200 px 200 px");
    let own = desk.outer(a);
    desk.run("poise_maximize enable, poise_maximize enable");
    assert_eq!(desk.outer(a), WORK);
    // The panels change, and fullscreen comes and goes.
    let output = desk.wm.focused_output.expect("one");
    let usable = Rect::new(0.0, 0.0, 1600.0, 850.0);
    desk.world.update_output(output, |o| o.usable = usable);
    desk.wm.event(&desk.world, &Event::OutputChanged { output });
    assert_eq!(desk.outer(a), usable);
    desk.run("fullscreen");
    assert_eq!(desk.outer(a), Rect::new(0.0, 0.0, 1600.0, 900.0));
    desk.run("fullscreen");
    assert_eq!(desk.outer(a), usable);
    desk.run("poise_maximize");
    // With the panels its place moved, and not its size.
    assert_eq!((desk.outer(a).w, desk.outer(a).h), (own.w, own.h));
    // To move or resize it is to have it as it is.
    desk.run("poise_maximize, resize set 700 px 500 px, poise_maximize disable");
    assert_eq!(
        (desk.outer(a).w, desk.outer(a).h),
        (700.0, 500.0),
        "it has the new size"
    );
}

const MAXIMISE: Request = Request::Maximise { before_open: false };

fn ask(desk: &mut Desk, window: WindowId, request: Request) {
    let event = Event::Request { window, request };
    desk.wm.event(&desk.world, &event);
}

#[test]
fn an_app_maximises_its_floating_window_on_every_workspace() {
    let mut desk = Desk::new();
    let a = desk.app("a");
    let tiled = desk.outer(a);
    ask(&mut desk, a, MAXIMISE);
    assert_eq!(desk.outer(a), tiled, "a tile keeps its place");
    for float in ["floating enable", "poise_engine floating"] {
        desk.run(float);
        let own = desk.outer(a);
        ask(&mut desk, a, MAXIMISE);
        assert_eq!(desk.outer(a), WORK, "{float}");
        ask(&mut desk, a, Request::Unmaximise);
        assert_eq!(desk.outer(a), own, "{float}");
    }
}

/// The app drew it as large as it was told, which is not the size that it goes back to.
#[test]
fn a_floating_window_that_opens_maximised_has_a_smaller_size_to_go_back_to() {
    let early = Request::Maximise { before_open: true };
    let mut desk = Desk::new();
    let tile = desk.app("tile");
    let place = desk.outer(tile);
    ask(&mut desk, tile, early);
    assert_eq!(desk.outer(tile), place);

    desk.run("floating enable, resize set 1600 px 860 px, move position 0 40");
    ask(&mut desk, tile, early);
    assert_eq!(desk.outer(tile), WORK);
    ask(&mut desk, tile, Request::Unmaximise);
    let own = desk.outer(tile);
    assert!(own.w < WORK.w * 0.9 && own.h < WORK.h * 0.9, "{own:?}");
}

#[test]
fn a_floating_window_is_minimised_into_the_scratchpad() {
    let mut desk = Desk::new();
    let a = desk.app("a");
    let b = desk.app("b");
    let hidden = |desk: &Desk, w| desk.wm.is_scratchpad_hidden(desk.wm.window_to_node[&w]);
    ask(&mut desk, b, Request::Minimise);
    assert!(!hidden(&desk, b), "a tile stays");
    desk.run("floating enable");
    let own = desk.outer(b);
    desk.run("fullscreen enable");
    ask(&mut desk, b, Request::Minimise);
    assert!(!hidden(&desk, b), "what is fullscreen stays");
    desk.run("fullscreen disable");

    for back in ["the taskbar", "the scratchpad"] {
        ask(&mut desk, b, Request::Minimise);
        assert!(hidden(&desk, b), "{back}");
        assert_eq!(desk.wm.focused_window(), Some(a), "{back}");
        // Asked again, or to be maximised, it stays away.
        ask(&mut desk, b, Request::Minimise);
        ask(&mut desk, b, MAXIMISE);
        assert!(hidden(&desk, b), "{back}");
        if back == "the taskbar" {
            ask(&mut desk, b, Request::Unminimise);
        } else {
            desk.run("scratchpad show");
        }
        assert_eq!(desk.wm.focused_window(), Some(b), "{back}");
        assert_eq!(desk.outer(b), own, "{back}");
    }

    // One that shows is not asked to come back.
    desk.run("focus mode_toggle");
    ask(&mut desk, b, Request::Unminimise);
    assert_eq!(desk.wm.focused_window(), Some(a));

    ask(&mut desk, b, MAXIMISE);
    ask(&mut desk, b, Request::Minimise);
    ask(&mut desk, b, Request::Unminimise);
    assert_eq!(desk.outer(b), WORK, "it comes back maximised");
}

#[test]
fn a_maximised_window_that_is_dragged_has_its_own_size_under_the_pointer() {
    let mut desk = Desk::new();
    desk.run("poise_engine floating");
    let a = desk.app("a");
    let own = desk.outer(a);
    desk.run("poise_maximize");
    let at = Point::new(1200.0, 50.0);
    desk.wm.pointer = Some(at);
    let from = desk.wm.begin_floating_drag(a).expect("it floats");
    assert_eq!(from, WORK);
    let to = Point::new(1200.0, 90.0);
    desk.wm.pointer = Some(to);
    desk.wm.update_floating_drag(a, from.translate(0.0, 40.0));
    let held = desk.outer(a);
    assert_eq!((held.w, held.h), (own.w, own.h));
    assert!(held.contains(to), "{held:?}");
    // Given up, it is maximised as it was.
    desk.wm.cancel_floating_drag(a);
    assert_eq!(desk.outer(a), WORK);
    desk.run("poise_maximize");
    assert_eq!(desk.outer(a), own);
}

/// The picture follows from the facts: whatever way a window goes, it has the size of its place.
#[test]
fn the_way_to_a_state_does_not_matter() {
    let steps = ["floating toggle", "poise_maximize", "fullscreen", "border"];
    let mut seen = std::collections::BTreeMap::new();
    for order in 0..256_usize {
        let mut desk = Desk::new();
        desk.run("poise_engine floating");
        let a = desk.app("a");
        let own = desk.content(a);
        let mut borders = [Border::Pixel, Border::None, Border::Normal].iter().cycle();
        for i in 0..4 {
            let step = steps[(order >> (2 * i)) % 4];
            if step == "border" {
                let word = borders.next().expect("endless").as_str();
                desk.run(&format!("border {word}"));
            } else {
                let _ = desk.wm.run_commands(step);
            }
        }
        let node = desk.wm.window_to_node[&a];
        let c = &desk.wm.containers[&node];
        let rule = c.as_leaf().expect("a window").border;
        let facts = (
            c.floating,
            c.maximised,
            c.fullscreen.is_fullscreen(),
            rule.map(Border::as_str),
        );
        let now = (desk.outer(a), desk.wm.effective_border_width(node));
        // A tile that floats again is where the tile was, a step in: only the way back differs.
        if c.floating && !c.maximised && !facts.2 {
            continue;
        }
        let first = *seen.entry(facts).or_insert(now);
        assert_eq!(first, now, "{facts:?}");
        // And back.
        let _ = desk
            .wm
            .run_commands("fullscreen disable, poise_maximize disable");
        if desk.floats(a) && !tiled_once(order) {
            assert_eq!(desk.content(a), own, "{order:08b}");
        }
    }
}

/// Whether the order of steps makes the window a tile at some time.
fn tiled_once(order: usize) -> bool {
    (0..4).any(|i| (order >> (2 * i)) % 4 == 0)
}

#[test]
fn a_snapped_window_that_was_given_back_still_knows_its_own_size() {
    let mut desk = Desk::new();
    desk.run("poise_engine floating, floating_snap on");
    let window = desk.app("a");
    let own = desk.outer(window).size();
    let mut pull = |to: Point, let_go: bool| {
        let start = desk.wm.begin_floating_drag(window).expect("floats");
        let grab = start.center();
        desk.wm.pointer = Some(to);
        let _ =
            (desk.wm).update_floating_drag(window, start.translate(to.x - grab.x, to.y - grab.y));
        if let_go {
            desk.wm.end_floating_drag(window);
        } else {
            desk.wm.cancel_floating_drag(window);
        }
        desk.outer(window).size()
    };
    let half = pull(Point::new(2.0, 450.0), true);
    assert_ne!(half, own);
    assert_eq!(pull(Point::new(700.0, 450.0), false), half);
    assert_eq!(pull(Point::new(700.0, 450.0), true), own);
}

/// Where a window is put is where it stays, also above the screen.
#[test]
fn a_window_that_reaches_over_the_top_does_not_creep_down() {
    let mut desk = Desk::new();
    desk.run("poise_engine floating");
    let window = desk.app("a");
    for y in [-300, -200, -35, -20, 0, 20, 39, 40, 41, 100] {
        desk.run(&format!("move absolute position 100 {y}"));
        let put = desk.outer(window);
        for _ in 0..3 {
            desk.run("resize grow right 10 px");
            desk.run("resize shrink right 10 px");
            assert_eq!(desk.outer(window), put, "put at {y}");
            let start = desk.wm.begin_floating_drag(window).expect("floats");
            desk.wm.pointer = Some(Point::new(200.0, 200.0));
            let _ = (desk.wm).update_floating_drag(window, start.translate(5.0, 0.0));
            let _ = desk.wm.update_floating_drag(window, start);
            desk.wm.end_floating_drag(window);
            assert_eq!(desk.outer(window), put, "dragged at {y}");
        }
    }
}

#[test]
fn a_maximised_window_has_no_edge_to_pull_whoever_draws_its_bar() {
    for decoration in [DecorationWish::Server, DecorationWish::Client] {
        let mut desk = Desk::new();
        desk.run("poise_engine floating");
        let window = desk.open(WindowInfo {
            decoration,
            ..app("a")
        });
        let edge = |desk: &Desk| {
            let mut cache = DesktopCache::default();
            let desktop = cache.desktop(&desk.wm, &BTreeMap::new(), &BTreeMap::new());
            let p = desktop.placement(window).expect("shown");
            p.frame.parts.contains(PartKind::Edge)
        };
        assert!(edge(&desk));
        desk.run("poise_maximize");
        assert!(!edge(&desk), "{decoration:?}");
    }
}

/// Until the title bars, `floating_rect` was the place with its border.
#[test]
fn sessions_have_the_place_that_older_builds_read_and_write() {
    let mut desk = Desk::new();
    desk.run("poise_engine floating");
    let window = desk.app("a");
    let place = desk.outer(window);
    let json = serde_json::to_value(desk.wm.session()).expect("json");
    let node = desk.wm.window_to_node[&window].raw().to_string();
    let written = &json["containers"][&node]["floating_rect"];
    let old: Rect = serde_json::from_value(written.clone()).expect("a rect");
    let shown = Rect::new(place.x, place.y + BAR, place.w, place.h - BAR);
    assert_eq!(old, shown, "with the border, without the bar");
    let session = serde_json::from_value(json).expect("a session");
    desk.wm.restore_session(session).expect("restored");
    desk.wm
        .set_window_decoration(window, DecorationWish::Server);
    let _ = desk.wm.return_window(window, "a".into(), "a".into(), None);
    assert_eq!(desk.outer(window), place);
}

/// The floating windows of workspace `name` from the back to the front, as IPC and a look have them.
fn stack(desk: &Desk, name: &str) -> Vec<WindowId> {
    let wm = &desk.wm;
    let order = &wm.workspaces[&desk.workspace(name)].floating;
    let window = |n| wm.containers[n].as_leaf().map(|m| m.window);
    let told: Vec<WindowId> = order.iter().filter_map(window).collect();
    let mut cache = DesktopCache::default();
    let desktop = cache.desktop(wm, &BTreeMap::new(), &BTreeMap::new());
    let drawn: Vec<WindowId> = (desktop.placements().map(|p| p.window))
        .filter(|w| told.contains(w))
        .collect();
    assert_eq!(told, drawn);
    told
}

/// The pointer takes `window` along by (`x`, 0) and lets it go.
fn drag(desk: &mut Desk, window: WindowId, x: f32) {
    let from = desk.wm.begin_floating_drag(window).expect("it floats");
    desk.wm.update_floating_drag(window, from.translate(x, 0.0));
    desk.wm.end_floating_drag(window);
}

#[test]
fn what_is_dragged_stays_in_front() {
    let mut desk = Desk::new();
    desk.run("workspace 1, poise_engine floating");
    let (a, b, c) = (desk.app("a"), desk.app("b"), desk.app("c"));
    assert_eq!(stack(&desk, "1"), [a, b, c]);
    desk.wm.begin_floating_drag(a).expect("it floats");
    assert_eq!(stack(&desk, "1"), [b, c, a], "from the start on");
    desk.wm.end_floating_drag(a);
    assert_eq!(stack(&desk, "1"), [b, c, a]);
    drag(&mut desk, b, 20.0);
    assert_eq!(stack(&desk, "1"), [c, a, b]);
    // Given up, it has its place back and is in front.
    let was = desk.outer(c);
    desk.wm.begin_floating_drag(c).expect("it floats");
    desk.wm.update_floating_drag(c, was.translate(50.0, 0.0));
    desk.wm.cancel_floating_drag(c);
    assert_eq!(desk.outer(c), was);
    assert_eq!(stack(&desk, "1"), [a, b, c]);
}

#[test]
fn what_is_dragged_to_another_screen_and_back_is_in_front_there() {
    let mut desk = Desk::new();
    desk.run("focus output B, workspace 2, poise_engine floating");
    let there = desk.app("there");
    desk.run("focus output A, workspace 1, poise_engine floating");
    let (a, b) = (desk.app("a"), desk.app("b"));
    drag(&mut desk, a, 1600.0);
    assert_eq!(stack(&desk, "2"), [there, a]);
    // Escape on the other screen: in front where it came from.
    drag(&mut desk, a, -1600.0);
    drag(&mut desk, b, 1.0);
    let from = desk.wm.begin_floating_drag(a).expect("it floats");
    desk.wm.update_floating_drag(a, from.translate(1600.0, 0.0));
    desk.wm.cancel_floating_drag(a);
    assert_eq!(stack(&desk, "1"), [b, a]);
    assert_eq!(stack(&desk, "2"), [there]);
}

#[test]
fn sticky_windows_and_those_of_the_scratchpad_come_to_the_front_too() {
    for how in ["sticky enable", "move scratchpad, scratchpad show"] {
        let mut desk = Desk::new();
        desk.run("workspace 1, poise_engine floating");
        let a = desk.app("a");
        desk.run(how);
        let b = desk.app("b");
        assert_eq!(stack(&desk, "1"), [a, b], "{how}");
        drag(&mut desk, a, 20.0);
        assert_eq!(stack(&desk, "1"), [b, a], "{how}");
    }
}

/// A parent goes over its dialog, as with a click and as in sway. Above a fullscreen window its
/// dialogs have an order too.
#[test]
fn dialogs_are_in_the_order_they_were_dragged_in() {
    let dialog = |parent| WindowInfo {
        size: (200, 100),
        parent: Some(parent),
        has_parent: true,
        ..app("dialog")
    };
    let mut desk = Desk::new();
    desk.run("workspace 1, poise_engine floating");
    let parent = desk.app("parent");
    let first = desk.open(dialog(parent));
    drag(&mut desk, parent, 20.0);
    assert_eq!(stack(&desk, "1"), [first, parent]);
    drag(&mut desk, first, 20.0);
    assert_eq!(stack(&desk, "1"), [parent, first]);

    let mut desk = Desk::new();
    desk.run("workspace 1");
    let parent = desk.app("parent");
    desk.run("fullscreen");
    let (first, second) = (desk.open(dialog(parent)), desk.open(dialog(parent)));
    assert!(desk.wm.is_window_fullscreen(parent));
    drag(&mut desk, first, 20.0);
    assert!(desk.wm.is_window_fullscreen(parent));
    assert_eq!(stack(&desk, "1"), [second, first]);
}

/// Where the workspaces are shown as pictures too.
#[test]
fn what_is_dropped_in_a_picture_is_in_front() {
    let mut desk = Desk::new();
    desk.run("workspace 1, poise_engine floating");
    let (a, b) = (desk.app("a"), desk.app("b"));
    let at = desk.outer(a).center();
    let over = |at| Over::Workspace(desk.workspace("1"), at);
    let (from, to) = (over(at), over(at.offset(20.0, 0.0)));
    assert!(desk.wm.begin_picture_drag(a, at, from));
    desk.wm.carry_picture(at.offset(20.0, 0.0), to);
    desk.wm.end_tiled_drag();
    assert_eq!(stack(&desk, "1"), [b, a]);
}

/// A screen of tiles with the tile `a` of 800 x 900 at its right, and a floating desktop `desk` with
/// `there` on the next screen. Returns `a` and the area of the desktop.
fn beside_a_desktop(there: &str) -> (Desk, WindowId, Rect) {
    let mut desk = Desk::new();
    desk.run("focus output B, workspace desk");
    if there == "a tile" {
        desk.app("tile");
    }
    desk.run("poise_engine floating");
    if there == "a float" {
        desk.app("float");
    }
    desk.run("focus output A");
    desk.app("left");
    let a = desk.app("a");
    let area = desk.wm.workspace_area(desk.workspace("desk"));
    (desk, a, area)
}

const ON_A_DESKTOP: [&str; 3] = ["nothing", "a tile", "a float"];

/// The owner's case: with the pointer it floated, with the keyboard it did not.
#[test]
fn a_tile_moved_by_key_to_a_floating_desktop_floats_at_the_side_it_comes_in() {
    for there in ON_A_DESKTOP {
        let (mut desk, a, area) = beside_a_desktop(there);
        let height = desk.outer(a).center().y;
        desk.step("move right");
        assert!(desk.floats(a), "{there}");
        assert_eq!(desk.wm.window_workspace(a), Some(desk.workspace("desk")));
        assert_eq!(desk.focused(), Some(a), "{there}");
        let outer = desk.outer(a);
        assert_eq!(outer.x, area.x, "{there}");
        // That screen has no panel.
        let same_height = (height - 40.0) / 860.0 * 900.0;
        assert!((outer.center().y - same_height).abs() < 1.0, "{outer:?}");
        assert_eq!(outer.intersection(area), Some(outer), "in sight");
        desk.wm.undo().expect("one step");
        assert!(!desk.floats(a));
        assert_ne!(desk.wm.window_workspace(a), Some(desk.workspace("desk")));
    }
}

#[test]
fn every_way_to_a_floating_desktop_makes_a_tile_float() {
    type Way = fn(&mut Desk, WindowId);
    let ways: [(&str, Way); 7] = [
        ("key", |desk, _| desk.run("move right")),
        ("name", |desk, _| {
            desk.run("move container to workspace desk")
        }),
        ("output", |desk, _| desk.run("move container to output B")),
        ("in the overview", |desk, _| {
            let beyond = Beyond::Workspace(desk.workspace("desk"));
            let (direction, px) = (Direction::Right, 10.0);
            desk.wm.apply(WmCommand::MoveDirectionBy {
                direction,
                px,
                beyond,
            });
        }),
        ("the edge, by pointer", |desk, a| {
            drop_at(desk, a, Point::new(1605.0, 450.0))
        }),
        ("the middle, by pointer", |desk, a| {
            drop_at(desk, a, Point::new(2400.0, 450.0))
        }),
        ("the side, by pointer", |desk, a| {
            drop_at(desk, a, Point::new(1900.0, 450.0))
        }),
    ];
    for there in ON_A_DESKTOP {
        for (name, go) in ways {
            let (mut desk, a, area) = beside_a_desktop(there);
            go(&mut desk, a);
            let there_now = desk.wm.window_workspace(a);
            assert_eq!(
                there_now,
                Some(desk.workspace("desk")),
                "{name}, with {there}"
            );
            assert!(desk.floats(a), "{name}, with {there}");
            let outer = desk.outer(a);
            assert_eq!(
                outer.intersection(area),
                Some(outer),
                "{name}, with {there}"
            );
            desk.wm.check_invariants().expect("a sound tree");
        }
    }
}

/// Pick the tile `a` up in its middle and let it go at `to`.
fn drop_at(desk: &mut Desk, a: WindowId, to: Point) {
    let from = desk.outer(a).center();
    assert!(desk.wm.begin_tiled_drag(a, from));
    desk.wm.carry_tile(to);
    desk.wm.end_tiled_drag();
}

#[test]
fn a_tile_dropped_on_a_floating_desktop_is_under_the_pointer_where_the_preview_was() {
    for there in ON_A_DESKTOP {
        let (mut desk, a, _) = beside_a_desktop(there);
        let to = Point::new(2300.0, 430.0);
        let from = desk.outer(a).center();
        assert!(desk.wm.begin_tiled_drag(a, from));
        desk.wm.carry_tile(to);
        let (_, landing) = *desk
            .wm
            .tiled_drag()
            .and_then(|d| d.landing())
            .expect("a place");
        desk.wm.end_tiled_drag();
        let outer = desk.outer(a);
        assert_eq!(outer, landing.rect, "{there}");
        let at = outer.center();
        assert!(
            (at.x - to.x).abs() < 1.0 && (at.y - to.y).abs() < 1.0,
            "{outer:?}"
        );
        assert_eq!(desk.focused(), Some(a));
    }
}

/// The way back: among tiles it gets the spot that a tile would get there.
#[test]
fn a_float_of_the_desktop_dropped_among_tiles_is_where_the_pointer_is() {
    for (x, at) in [(1605.0, 0), (3195.0, 2)] {
        let mut desk = Desk::new();
        desk.run("focus output B");
        let tiles = [desk.app("one"), desk.app("two")];
        desk.run("focus output A, poise_engine floating");
        let a = desk.app("a");
        let start = desk.wm.begin_floating_drag(a).expect("it floats");
        desk.wm.pointer = Some(Point::new(x, 450.0));
        let corner = Point::new(x - start.w / 2.0, 450.0 - 20.0);
        let over = Rect::from_origin_size(
            corner.offset(if at == 0 { 0.0 } else { -200.0 }, 0.0),
            start.size(),
        );
        desk.wm.update_floating_drag(a, over);
        desk.wm.end_floating_drag(a);
        assert!(!desk.floats(a));
        let mut order = vec![(desk.outer(a).x, a)];
        order.extend(tiles.iter().map(|w| (desk.outer(*w).x, *w)));
        order.sort_by(|a, b| a.0.total_cmp(&b.0));
        assert_eq!(order.iter().position(|o| o.1 == a), Some(at), "{order:?}");
        desk.wm.check_invariants().expect("a sound tree");
    }
}

/// Another window opens while the pointer has this one over a screen of tiles.
#[test]
fn a_float_that_is_held_over_tiles_stays_in_the_hand_when_something_changes() {
    let mut desk = Desk::new();
    desk.run("poise_engine floating");
    let a = desk.app("a");
    let start = desk.wm.begin_floating_drag(a).expect("it floats");
    desk.wm
        .update_floating_drag(a, start.translate(1600.0, 0.0));
    desk.app("b");
    assert!(desk.floats(a), "it is held");
    assert!(desk.wm.is_floating_drag_of(a));
    desk.wm.end_floating_drag(a);
    assert!(!desk.floats(a));
}

/// The titles of the tiles on the screen, from the back to the front.
fn painted(desk: &Desk) -> Vec<String> {
    let mut cache = DesktopCache::default();
    let desktop = cache.desktop(&desk.wm, &BTreeMap::new(), &BTreeMap::new());
    let title = |p: &poise_desktop::Placement| p.frame.label.clone();
    let tiled = |p: &&poise_desktop::Placement| p.plan.states.tiled == Edges::ALL;
    desktop.placements().filter(tiled).map(title).collect()
}

/// It is still in front on its way, so it has to be in front of the tiles for a look to draw it so.
#[test]
fn what_comes_down_among_the_tiles_is_in_front_of_them_whatever_brings_it_down() {
    type Down = fn(&mut Desk);
    let ways: [(&str, &str, Down); 7] = [
        ("toggle", "", |desk| desk.step("[title=a] floating toggle")),
        ("undo", "floating disable", |desk| {
            desk.step("[title=a] floating enable");
            desk.wm.undo().expect("a step");
        }),
        ("end of the desktop", "", |desk| {
            desk.run("[title=a] floating disable, poise_engine floating");
            desk.run("workspace other");
            let window = desk.wm.window_to_node.keys().copied().next().expect("a");
            desk.wm.apply(WmCommand::FocusWindow(window));
            desk.run("move container to workspace other, workspace other");
            desk.run("move container to workspace 1, workspace 1, poise_engine manual");
        }),
        ("another workspace", "", |desk| {
            desk.run("workspace other, poise_engine floating, workspace 1");
            desk.run("[title=a] floating disable");
            desk.run("[title=a] move container to workspace other");
            desk.run("[title=a] move container to workspace 1");
        }),
        ("swap", "", |desk| {
            desk.run("[title=c] mark m; [title=a] focus; swap container with mark m");
        }),
        ("a strip", "", |desk| {
            desk.run("poise_engine scrolling; [title=a] floating disable");
        }),
        ("tabs", "", |desk| {
            desk.run("[title=c] focus; splitv; [title=a] floating disable");
        }),
    ];
    for (name, before, down) in ways {
        let mut desk = Desk::new();
        desk.run("workspace 1");
        for title in ["a", "b", "c"] {
            desk.app(title);
        }
        desk.run("[title=a] floating enable");
        if !before.is_empty() {
            desk.run(&format!("[title=a] {before}"));
        }
        desk.run("[title=c] focus");
        down(&mut desk);
        let order = painted(&desk);
        assert_eq!(
            order.last().map(String::as_str),
            Some("a"),
            "{name}: {order:?}"
        );
    }
}

/// Another window moves before it is in its place: that one passes over both, and this one is in front of
/// the rest as before.
#[test]
fn what_came_down_stays_in_front_when_another_window_moves() {
    let mut desk = Desk::new();
    for title in ["a", "b", "c"] {
        desk.app(title);
    }
    desk.run("[title=a] floating enable; [title=a] floating disable");
    desk.run("[title=b] focus; move right");
    assert_eq!(painted(&desk), ["c", "a", "b"]);
    desk.app("d");
    assert_eq!(painted(&desk), ["c", "d", "a", "b"]);
    // Several at once come down in the order they had.
    desk.run("[title=b] floating enable; [title=c] floating enable; [title=a] floating enable");
    desk.run("[title=b] focus; [title=c] focus; [title=a] focus");
    desk.step("[title=\"^[abc]$\"] floating disable");
    assert_eq!(painted(&desk)[0], "d");
}
