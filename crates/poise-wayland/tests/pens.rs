//! `zwp_tablet_manager_v2` and `wp_cursor_shape_manager_v1`.

use cursor_icon::CursorIcon;
use fussy::client::{A, RawClient};
use poise_types::SurfaceId;
use poise_types::input::{Device, DeviceType, PenAxes, PenKind, PenTool};
use poise_wayland::{CursorLook, CursorOf, CursorWish, PenId, PenPart, TabletId};
use proptest::prelude::*;

use crate::support::Desk;

const LEFT: TabletId = TabletId(1);
const RIGHT: TabletId = TabletId(2);
const TIP: PenPart = PenPart::Tip;
const SIDE: PenPart = PenPart::Button(0x14b);

pub fn tablet(name: &str) -> Device {
    Device {
        name: name.into(),
        vendor: 1,
        product: 3,
        types: vec![DeviceType::TabletTool],
        builtin: false,
        size_mm: None,
        configurable: false,
    }
}

pub fn tool(serial: u64) -> PenTool {
    PenTool {
        kind: PenKind::Pen,
        serial,
        wacom_id: 0,
        pressure: true,
        distance: false,
        tilt: false,
        rotation: false,
        slider: false,
        wheel: false,
    }
}

const fn pen(tablet: TabletId, tool: PenTool) -> PenId {
    PenId { tablet, tool }
}

const HERE: (f64, f64) = (10.0, 20.0);

/// An app that knows pens, with a surface.
pub struct App {
    pub c: RawClient,
    pub id: SurfaceId,
    seat: u32,
    pens: u32,
}

impl App {
    pub fn new(desk: &mut Desk) -> Self {
        let mut c = desk.app();
        let seat = c.global("wl_seat");
        let manager = c.global("zwp_tablet_manager_v2");
        let pens = c.call(manager, "get_tablet_seat", vec![A::O(seat)]);
        let (_, id) = named(desk, &mut c);
        Self { c, id, seat, pens }
    }

    fn added(&self, what: &str) -> Vec<u32> {
        self.c.of(self.pens, what).map(|e| e.word(0)).collect()
    }

    /// What its pens did since the last time.
    fn told(&mut self, desk: &mut Desk) -> Vec<String> {
        desk.roundtrip(&mut self.c);
        let all = std::mem::take(&mut self.c.events);
        let pens = all.iter().filter(|e| {
            let about = [
                "type",
                "hardware_serial",
                "hardware_id_wacom",
                "capability",
                "done",
            ];
            e.interface == "zwp_tablet_tool_v2" && !about.contains(&&*e.name)
        });
        pens.map(|e| match &*e.name {
            "button" => format!("button {}", e.word(2)),
            "pressure" => format!("pressure {}", e.word(0)),
            name => name.to_owned(),
        })
        .collect()
    }
}

/// A new surface of `app`, and its number.
fn named(desk: &mut Desk, app: &mut RawClient) -> (u32, SurfaceId) {
    let surface = app.surface();
    // So that it gets a number.
    let inhibitors = app.global("zwp_idle_inhibit_manager_v1");
    let inhibitor = app.call(inhibitors, "create_inhibitor", vec![A::O(surface)]);
    app.call(inhibitor, "destroy", vec![]);
    desk.roundtrip(app);
    desk.heard();
    let newest = desk.host.clients.surfaces.ids().last();
    (surface, newest.expect("a surface"))
}

fn go(desk: &mut Desk, pen: PenId, to: SurfaceId) -> bool {
    desk.host
        .clients
        .move_pen(pen, to, HERE, &PenAxes::default(), 5)
}

fn press(desk: &mut Desk, pen: PenId, part: PenPart, down: bool) -> bool {
    desk.host.clients.press_pen(pen, part, down, 5).is_some()
}

#[test]
fn a_tablet_that_is_unplugged_is_silent_and_the_same_when_it_is_back() {
    let mut desk = Desk::new();
    desk.host.clients.add_tablet(LEFT, &tablet("left"));
    let mut app = App::new(&mut desk);
    let here = pen(LEFT, tool(0));
    assert!(go(&mut desk, here, app.id));
    press(&mut desk, here, SIDE, true);
    press(&mut desk, here, TIP, true);
    desk.roundtrip(&mut app.c);
    assert_eq!(app.added("tool_added").len(), 1);
    app.told(&mut desk);

    desk.host.clients.pen_leaves(here, 6);
    let ends = [
        "pressure 0",
        "up",
        "frame",
        "button 0",
        "frame",
        "proximity_out",
        "frame",
    ];
    assert_eq!(app.told(&mut desk), ends);
    assert!(!press(&mut desk, here, TIP, false));

    desk.host.clients.add_tablet(LEFT, &tablet("left"));
    assert!(go(&mut desk, here, app.id));
    desk.roundtrip(&mut app.c);
    assert_eq!(app.added("tablet_added").len(), 0);
    assert_eq!(app.added("tool_added").len(), 0);
    assert_eq!(app.told(&mut desk), ["proximity_in", "motion", "frame"]);
}

#[test]
fn a_pen_with_a_number_is_the_same_on_each_tablet() {
    let mut desk = Desk::new();
    desk.host.clients.add_tablet(LEFT, &tablet("left"));
    desk.host.clients.add_tablet(RIGHT, &tablet("right"));
    let mut app = App::new(&mut desk);
    let id = app.id;
    for serial in [0, 7] {
        for on in [LEFT, RIGHT] {
            let pen = pen(on, tool(serial));
            assert!(go(&mut desk, pen, id));
            assert!(desk.host.clients.pen_leaves(pen, 5));
            assert!(!desk.host.clients.pen_leaves(pen, 5), "once");
        }
    }
    let [left, right] = [LEFT, RIGHT].map(|on| pen(on, tool(7)));
    assert!(go(&mut desk, right, id));
    assert!(!desk.host.clients.pen_leaves(left, 5), "it is on the other");
    assert_eq!(desk.host.clients.pen_is_over(right), Some(id));
    desk.roundtrip(&mut app.c);
    let tools = app.added("tool_added").len();
    assert_eq!(tools, 3, "two without a number, and one with");
}

#[test]
fn an_app_without_pens_or_that_gave_one_back_gets_none() {
    let mut desk = Desk::new();
    desk.host.clients.add_tablet(LEFT, &tablet("left"));
    let here = pen(LEFT, tool(0));
    let mut mouse = desk.app();
    let (_, window) = named(&mut desk, &mut mouse);
    assert!(!desk.host.clients.takes_pen(here, window));
    assert!(!go(&mut desk, here, window));

    let mut app = App::new(&mut desk);
    let id = app.id;
    assert!(desk.host.clients.takes_pen(here, id));
    assert!(go(&mut desk, here, id));
    desk.roundtrip(&mut app.c);
    let object = app.added("tool_added")[0];
    app.c.call(object, "destroy", vec![]);
    desk.roundtrip(&mut app.c);
    assert_eq!(desk.host.clients.pen_is_over(here), None);
    assert!(!desk.host.clients.takes_pen(here, id));
    assert!(!go(&mut desk, here, id));
    // It asks again while the pen is there.
    let manager = app.c.global("zwp_tablet_manager_v2");
    app.pens = app.c.call(manager, "get_tablet_seat", vec![A::O(app.seat)]);
    app.told(&mut desk);
    assert!(go(&mut desk, here, id));
    assert_eq!(app.told(&mut desk), ["proximity_in", "motion", "frame"]);
}

#[test]
fn what_an_app_says_of_the_cursor_counts_while_it_has_the_pen() {
    let mut desk = Desk::new();
    desk.host.clients.add_tablet(LEFT, &tablet("left"));
    let here = pen(LEFT, tool(0));
    let mut app = App::new(&mut desk);
    let id = app.id;
    go(&mut desk, here, id);
    desk.roundtrip(&mut app.c);
    let tool = app.added("tool_added")[0];
    let shapes = app.c.global("wp_cursor_shape_manager_v1");
    let of_pen = app.c.call(shapes, "get_tablet_tool_v2", vec![A::O(tool)]);
    let pointer = app.c.call(app.seat, "get_pointer", vec![]);
    let of_pointer = app.c.call(shapes, "get_pointer", vec![A::O(pointer)]);
    let picture = app.c.surface();
    let say = |app: &mut App| {
        // `text`, and one that nobody knows.
        for shape in [9, 999] {
            app.c.call(of_pen, "set_shape", vec![A::U(3), A::U(shape)]);
        }
        let hidden = vec![A::U(3), A::O(0), A::I(0), A::I(0)];
        app.c.call(tool, "set_cursor", hidden);
        for x in [4, 5] {
            let own = vec![A::U(3), A::O(picture), A::I(x), A::I(6)];
            app.c.call(tool, "set_cursor", own);
        }
        app.c.call(of_pointer, "set_shape", vec![A::U(8), A::U(1)]);
    };
    say(&mut app);
    desk.roundtrip(&mut app.c);
    let surface = desk.host.clients.surfaces.ids().last().expect("a surface");
    let pens = |look| {
        let of = CursorOf::Pen;
        CursorWish { of, look }.into()
    };
    let own = |x| CursorLook::Surface {
        surface,
        hotspot: (x, 6),
    };
    let app_id = desk.last_app();
    let pointers = || {
        let of = CursorOf::Pointer {
            app: app_id.clone(),
            serial: 8,
        };
        let look = CursorLook::Named(CursorIcon::Default);
        CursorWish { of, look }.into()
    };
    let wishes = [
        pens(CursorLook::Named(CursorIcon::Text)),
        pens(CursorLook::Hidden),
        pens(own(4)),
        pens(own(5)),
        pointers(),
    ];
    assert_eq!(desk.heard(), wishes);

    desk.host.clients.pen_leaves(here, 6);
    say(&mut app);
    desk.roundtrip(&mut app.c);
    assert_eq!(desk.heard(), [pointers()], "the pen is somewhere else");

    // A window is no cursor.
    go(&mut desk, here, id);
    let shell = app.c.global("xdg_wm_base");
    let (surface, _) = named(&mut desk, &mut app.c);
    let xdg = app.c.call(shell, "get_xdg_surface", vec![A::O(surface)]);
    app.c.call(xdg, "get_toplevel", vec![]);
    let window = vec![A::U(3), A::O(surface), A::I(0), A::I(0)];
    app.c.call(tool, "set_cursor", window);
    desk.refuses(&mut app.c, "zwp_tablet_tool_v2");
}

#[test]
fn nothing_is_kept_of_an_app_that_dies_under_the_pen() {
    let mut desk = Desk::new();
    desk.host.clients.add_tablet(LEFT, &tablet("left"));
    let here = pen(LEFT, tool(0));
    let app = App::new(&mut desk);
    go(&mut desk, here, app.id);
    press(&mut desk, here, TIP, true);
    press(&mut desk, here, SIDE, true);
    desk.crash(app.c);
    desk.heard();
    let before = desk.state();
    assert_eq!(desk.host.clients.pen_is_over(here), None);
    // What it held is no business of the next.
    let mut next = App::new(&mut desk);
    let id = next.id;
    assert!(go(&mut desk, here, id));
    assert!(!press(&mut desk, here, TIP, false));
    assert!(!press(&mut desk, here, SIDE, false));
    assert_eq!(next.told(&mut desk), ["proximity_in", "motion", "frame"]);
    desk.crash(next.c);
    desk.heard();
    assert_eq!(desk.state(), before);
}

#[derive(Debug, Clone, Copy)]
enum Act {
    Go(usize),
    Leave,
    Press(PenPart, bool),
    /// The app destroys its tool, and asks for pens anew.
    Ask(usize),
    Replug,
}

fn act() -> impl Strategy<Value = (usize, Act)> {
    let part = prop_oneof![Just(TIP), Just(SIDE)];
    let what = prop_oneof![
        4 => (0..3_usize).prop_map(Act::Go),
        1 => Just(Act::Leave),
        4 => (part, any::<bool>()).prop_map(|(part, down)| Act::Press(part, down)),
        1 => (0..2_usize).prop_map(Act::Ask),
        1 => Just(Act::Replug),
    ];
    (0..2_usize, what)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(60))]

    /// Two pens, two apps with three surfaces, in any order: each object of each app is told of a pen that
    /// comes near, does things and goes away with nothing held.
    #[test]
    fn each_app_hears_a_story_that_makes_sense(acts in prop::collection::vec(act(), 0..40)) {
        let mut desk = Desk::new();
        desk.host.clients.add_tablet(LEFT, &tablet("left"));
        let pens = [0, 9].map(|serial| pen(LEFT, tool(serial)));
        let mut apps = [App::new(&mut desk), App::new(&mut desk)];
        let other = named(&mut desk, &mut apps[0].c).1;
        let surfaces = [apps[0].id, apps[1].id, other];
        for (which, act) in acts {
            let pen = pens[which];
            match act {
                Act::Go(to) => {
                    let took = desk.host.clients.takes_pen(pen, surfaces[to]);
                    prop_assert_eq!(go(&mut desk, pen, surfaces[to]), took);
                }
                Act::Leave => {
                    desk.host.clients.pen_leaves(pen, 5);
                }
                Act::Press(part, down) => {
                    press(&mut desk, pen, part, down);
                }
                Act::Ask(app) => {
                    let app = &mut apps[app];
                    desk.roundtrip(&mut app.c);
                    let manager = app.c.global("zwp_tablet_manager_v2");
                    app.c.call(app.pens, "destroy", vec![]);
                    app.pens = app.c.call(manager, "get_tablet_seat", vec![A::O(app.seat)]);
                    desk.roundtrip(&mut app.c);
                }
                Act::Replug => {
                    for pen in pens {
desk.host.clients.pen_leaves(pen, 5);
}
                    desk.host.clients.add_tablet(LEFT, &tablet("left"));
                }
            }
        }
        for pen in pens {
desk.host.clients.pen_leaves(pen, 5);
}
        for app in &mut apps {
            desk.roundtrip(&mut app.c);
            let mut near = std::collections::BTreeMap::new();
            for e in app.c.events.iter().filter(|e| e.interface == "zwp_tablet_tool_v2") {
                let held: Option<&mut Vec<u32>> = near.get_mut(&e.object);
                match &*e.name {
                    "proximity_in" => {
                        prop_assert!(held.is_none(), "near twice");
                        near.insert(e.object, Vec::new());
                    }
                    "proximity_out" => prop_assert_eq!(near.remove(&e.object), Some(vec![])),
                    "down" => held.expect("near").push(0),
                    "up" => {
                        let held = held.expect("near");
                        prop_assert!(held.contains(&0), "up without down");
                        held.retain(|b| *b != 0);
                    }
                    "button" if e.word(2) == 1 => held.expect("near").push(e.word(1)),
                    "button" => {
                        let held = held.expect("near");
                        prop_assert!(held.contains(&e.word(1)), "a button let go that was not down");
                        held.retain(|b| *b != e.word(1));
                    }
                    "motion" => prop_assert!(held.is_some(), "a motion before it is near"),
                    _ => {}
                }
            }
            prop_assert!(near.is_empty(), "near for ever");
        }
    }
}
