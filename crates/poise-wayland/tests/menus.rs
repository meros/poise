//! Menus: `xdg_popup` and `xdg_positioner`. Where one goes is tested with the positioner itself.

use fussy::client::{A, RawClient};
use poise_types::SurfaceId;
use poise_wayland::{ClientEvent, LayerEvent, Place, PopupEvent};

use crate::support::{Desk, orders};
use crate::windows::{Window, window, xdg_surface};

struct Menu {
    surface: u32,
    xdg: u32,
    object: u32,
    id: SurfaceId,
}

/// Rules for a menu of this size under the point (10, 20).
fn rules(app: &mut RawClient, size: (i32, i32), reactive: bool) -> u32 {
    let shell = app.global("xdg_wm_base");
    let rules = app.call(shell, "create_positioner", vec![]);
    app.call(rules, "set_size", vec![A::I(size.0), A::I(size.1)]);
    let anchor = [10, 20, 0, 0].map(A::I).into();
    app.call(rules, "set_anchor_rect", anchor);
    app.call(rules, "set_gravity", vec![A::U(8)]);
    if reactive {
        app.call(rules, "set_reactive", vec![]);
    }
    rules
}

fn menu(desk: &mut Desk, app: &mut RawClient, parent: Option<u32>, reactive: bool) -> Menu {
    let rules = rules(app, (30, 40), reactive);
    let surface = app.surface();
    let xdg = xdg_surface(app, surface);
    let args = vec![A::O(parent.unwrap_or(0)), A::O(rules)];
    let object = app.call(xdg, "get_popup", args);
    app.call(rules, "destroy", vec![]);
    desk.roundtrip(app);
    let id = match &desk.heard()[..] {
        [ClientEvent::Popup(PopupEvent::Opened { surface, .. })] => *surface,
        other => panic!("heard {other:?}"),
    };
    Menu {
        surface,
        xdg,
        object,
        id,
    }
}

impl Menu {
    fn told(&self, desk: &mut Desk, app: &mut RawClient) -> Vec<String> {
        desk.roundtrip(app);
        let told = app.events.iter().filter_map(|e| match &*e.name {
            "configure" if e.object == self.object => {
                let n = |i| e.int(i);
                Some(format!("{}x{} at {},{}", n(2), n(3), n(0), n(1)))
            }
            "configure" => Some("done".into()),
            "repositioned" => Some(format!("moved {}", e.word(0))),
            _ => None,
        });
        let told = told.collect();
        app.events.clear();
        told
    }

    fn commit(&self, desk: &mut Desk, app: &mut RawClient) {
        app.call(self.surface, "commit", vec![]);
        desk.roundtrip(app);
    }

    fn closed(&self) -> ClientEvent {
        PopupEvent::Closed { surface: self.id }.into()
    }
}

const fn place(x: i32, y: i32, w: i32, h: i32) -> Place {
    Place { x, y, w, h }
}

fn desk_with_window() -> (Desk, RawClient, Window) {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let w = window(&mut desk, &mut app);
    (desk, app, w)
}

#[test]
fn it_opens_where_its_rules_say() {
    let (mut desk, mut app, w) = desk_with_window();
    let rules = rules(&mut app, (30, 40), false);
    let surface = app.surface();
    let xdg = xdg_surface(&mut app, surface);
    app.call(xdg, "get_popup", vec![A::O(w.xdg), A::O(rules)]);
    desk.roundtrip(&mut app);
    let heard = desk.heard();
    let [
        ClientEvent::Popup(PopupEvent::Opened {
            surface,
            parent,
            rules,
        }),
    ] = heard[..]
    else {
        panic!("heard {heard:?}");
    };
    assert_eq!(parent, Some(w.id));
    assert_eq!(rules.place(), place(10, 20, 30, 40));
    let clients = &desk.host.clients;
    assert_eq!(clients.popup_rules(surface), Some(rules));
    assert_eq!(clients.popup_place(surface), Some(rules.place()));
    assert_eq!(clients.popup_place(w.id), None);
}

/// One that is not reactive hears of its place once. Nothing else would be understood.
#[test]
fn a_still_menu_is_told_its_place_once() {
    let (mut desk, mut app, w) = desk_with_window();
    let m = menu(&mut desk, &mut app, Some(w.xdg), false);
    m.commit(&mut desk, &mut app);
    desk.host.clients.place_popup(m.id, place(1, 2, 3, 4));
    assert!(desk.host.clients.configure_popup(m.id));
    assert_eq!(m.told(&mut desk, &mut app), ["3x4 at 1,2", "done"]);
    m.commit(&mut desk, &mut app);
    desk.host.clients.place_popup(m.id, place(5, 6, 3, 4));
    assert!(!desk.host.clients.configure_popup(m.id));
    assert_eq!(m.told(&mut desk, &mut app), [""; 0]);
    // After it was hidden, it has a first one again.
    desk.host.clients.restart(m.id);
    assert!(desk.host.clients.configure_popup(m.id));
    assert_eq!(m.told(&mut desk, &mut app), ["3x4 at 5,6", "done"]);
}

#[test]
fn a_menu_can_ask_to_be_moved_with_its_window() {
    let (mut desk, mut app, w) = desk_with_window();
    let m = menu(&mut desk, &mut app, Some(w.xdg), true);
    m.commit(&mut desk, &mut app);
    assert!(desk.host.clients.configure_popup(m.id));
    m.told(&mut desk, &mut app);
    // It has read its rules, and its picture is for them only after the next commit.
    assert!(!desk.host.clients.configure_popup(m.id));
    m.commit(&mut desk, &mut app);
    desk.host.clients.place_popup(m.id, place(1, 2, 30, 40));
    assert!(desk.host.clients.configure_popup(m.id));
    assert_eq!(m.told(&mut desk, &mut app), ["30x40 at 1,2", "done"]);
}

#[test]
fn a_menu_moves_itself() {
    let (mut desk, mut app, w) = desk_with_window();
    let m = menu(&mut desk, &mut app, Some(w.xdg), false);
    m.commit(&mut desk, &mut app);
    desk.host.clients.configure_popup(m.id);
    m.commit(&mut desk, &mut app);
    m.told(&mut desk, &mut app);
    let other = rules(&mut app, (50, 60), false);
    app.call(m.object, "reposition", vec![A::O(other), A::U(7)]);
    desk.roundtrip(&mut app);
    let heard = desk.heard();
    let [
        ClientEvent::Popup(PopupEvent::Moved {
            surface,
            rules,
            token: 7,
        }),
    ] = heard[..]
    else {
        panic!("heard {heard:?}");
    };
    assert_eq!((surface, rules.size), (m.id, (50, 60)));
    assert_eq!(desk.host.clients.popup_rules(m.id), Some(rules));
    desk.host.clients.place_popup(m.id, rules.place());
    desk.host.clients.answer_moved_popup(m.id, 7);
    let told = ["moved 7", "50x60 at 10,20", "done"];
    assert_eq!(m.told(&mut desk, &mut app), told);
}

#[test]
fn it_takes_the_input_and_is_done() {
    let (mut desk, mut app, w) = desk_with_window();
    let m = menu(&mut desk, &mut app, Some(w.xdg), false);
    let seat = app.global("wl_seat");
    app.call(m.object, "grab", vec![A::O(seat), A::U(1)]);
    desk.roundtrip(&mut app);
    let grabbed = PopupEvent::Grabbed { surface: m.id };
    assert_eq!(desk.heard(), [grabbed.into()]);
    desk.host.clients.dismiss_popup(m.id);
    desk.roundtrip(&mut app);
    assert_eq!(app.count(m.object, "popup_done"), 1);
    assert_eq!(desk.heard(), [], "it is there until the app destroys it");
}

#[test]
fn a_panel_takes_a_menu_that_has_no_parent() {
    let (mut desk, mut app, w) = desk_with_window();
    let surface = app.surface();
    let shell = app.global("zwlr_layer_shell_v1");
    let args = vec![A::O(surface), A::O(0), A::U(2), A::S("bar")];
    let panel = app.call(shell, "get_layer_surface", args);
    desk.roundtrip(&mut app);
    let heard = desk.heard();
    let [ClientEvent::Layer(LayerEvent::Opened { surface, .. })] = &heard[..] else {
        panic!("heard {heard:?}");
    };
    let parent = *surface;
    let free = menu(&mut desk, &mut app, None, false);
    let taken = menu(&mut desk, &mut app, Some(w.xdg), false);
    // The second time it has a parent.
    for menu in [&free, &taken, &free] {
        app.call(panel, "get_popup", vec![A::O(menu.object)]);
    }
    desk.roundtrip(&mut app);
    let popup = free.id;
    assert_eq!(desk.heard(), [LayerEvent::Popup { parent, popup }.into()]);
}

/// A surface is one menu, and a second object for it does nothing.
#[test]
fn a_surface_is_one_menu() {
    let (mut desk, mut app, w) = desk_with_window();
    let m = menu(&mut desk, &mut app, Some(w.xdg), false);
    let rules = rules(&mut app, (1, 1), false);
    let other = app.call(m.xdg, "get_popup", vec![A::O(w.xdg), A::O(rules)]);
    app.call(other, "reposition", vec![A::O(rules), A::U(1)]);
    app.call(other, "destroy", vec![]);
    desk.roundtrip(&mut app);
    assert_eq!(desk.heard(), []);
}

/// The sums of a positioner do not overflow.
#[test]
fn numbers_without_end() {
    let (mut desk, mut app, w) = desk_with_window();
    for far in [i32::MAX, i32::MIN] {
        let rules = rules(&mut app, (i32::MAX, i32::MAX), true);
        let anchor = [far, far, i32::MAX, i32::MAX].map(A::I).into();
        app.call(rules, "set_anchor_rect", anchor);
        app.call(rules, "set_offset", vec![A::I(far), A::I(far)]);
        app.call(rules, "set_anchor", vec![A::U(8)]);
        app.call(rules, "set_constraint_adjustment", vec![A::U(63)]);
        app.call(rules, "set_parent_size", vec![A::I(far), A::I(far)]);
        let surface = app.surface();
        let xdg = xdg_surface(&mut app, surface);
        app.call(xdg, "get_popup", vec![A::O(w.xdg), A::O(rules)]);
        desk.roundtrip(&mut app);
        let heard = desk.heard();
        let [ClientEvent::Popup(PopupEvent::Opened { rules, .. })] = heard[..] else {
            panic!("heard {heard:?}");
        };
        let _ = rules.place();
    }
}

#[test]
fn mistakes() {
    type Mistake = fn(&mut RawClient, &Menu);
    let all: [(&str, Mistake); 6] = [
        ("xdg_wm_base error 0", |app, m| {
            app.call(m.xdg, "destroy", vec![]);
        }),
        ("xdg_wm_base error 0", |app, m| {
            app.call(m.xdg, "get_toplevel", vec![]);
        }),
        ("xdg_wm_base error 4", |app, m| {
            app.call(m.xdg, "ack_configure", vec![A::U(3)]);
        }),
        ("xdg_positioner error 0", |app, _| {
            rules(app, (0, 1), false);
        }),
        ("xdg_positioner error 0", |app, _| {
            rules(app, (1, -1), false);
        }),
        ("xdg_positioner error 0", |app, _| {
            let rules = rules(app, (1, 1), false);
            let anchor = [0, 0, -1, 0].map(A::I).into();
            app.call(rules, "set_anchor_rect", anchor);
        }),
    ];
    let mut desk = Desk::new();
    for (error, mistake) in all {
        let mut app = desk.app();
        let m = menu(&mut desk, &mut app, None, false);
        mistake(&mut app, &m);
        desk.refuses(&mut app, error);
        assert_eq!(desk.heard(), [m.closed()], "{error}");
        desk.is_as_new();
    }
}

#[test]
fn the_objects_go_in_any_order() {
    let mut desk = Desk::new();
    for order in orders() {
        let mut app = desk.app();
        let w = window(&mut desk, &mut app);
        let m = menu(&mut desk, &mut app, Some(w.xdg), true);
        for at in order {
            let objects: &[u32] = match at {
                0 => &[m.object, m.xdg],
                1 => &[m.surface],
                _ => &[w.object, w.xdg, w.surface],
            };
            for object in objects {
                app.call(*object, "destroy", vec![]);
            }
            desk.roundtrip(&mut app);
            if app.live().contains_key(&m.object) {
                let other = rules(&mut app, (1, 1), false);
                app.call(m.object, "reposition", vec![A::O(other), A::U(1)]);
                app.call(other, "destroy", vec![]);
                desk.roundtrip(&mut app);
            }
        }
        let heard = desk.heard();
        let closed = heard.iter().filter(|e| **e == m.closed()).count();
        assert_eq!(closed, 1, "{order:?}: {heard:?}");
        desk.crash(app);
        desk.is_as_new();
    }
}
