//! Windows: `xdg_wm_base`, `xdg_surface` and `xdg_toplevel`, with who draws the title bar
//! (`zxdg_decoration_manager_v1`) and dialogs (`xdg_wm_dialog_v1`).

use fussy::client::{A, RawClient};
use poise_types::{OutputId, SurfaceId};
use poise_wayland::{
    ClientEvent, Place, Sides, TitleBar, TitleBarWish, ToplevelAct as Act, ToplevelEvent,
    ToplevelWish,
};

use crate::support::{Desk, orders, screen};

/// An app with a window that shows nothing yet.
pub struct Window {
    pub surface: u32,
    pub xdg: u32,
    pub object: u32,
    pub id: SurfaceId,
}

pub fn xdg_surface(app: &mut RawClient, surface: u32) -> u32 {
    let shell = app.global("xdg_wm_base");
    app.call(shell, "get_xdg_surface", vec![A::O(surface)])
}

pub fn window(desk: &mut Desk, app: &mut RawClient) -> Window {
    let surface = app.surface();
    window_on(desk, app, surface)
}

fn window_on(desk: &mut Desk, app: &mut RawClient, surface: u32) -> Window {
    let xdg = xdg_surface(app, surface);
    let object = app.call(xdg, "get_toplevel", vec![]);
    desk.roundtrip(app);
    let id = match &desk.heard()[..] {
        [ClientEvent::Toplevel(ToplevelEvent::Opened { surface })] => *surface,
        other => panic!("heard {other:?}"),
    };
    Window {
        surface,
        xdg,
        object,
        id,
    }
}

impl Window {
    pub fn commit(&self, desk: &mut Desk, app: &mut RawClient) {
        app.call(self.surface, "commit", vec![]);
        desk.roundtrip(app);
    }

    /// What is planned goes out. Returns everything that the app is told of this, in order.
    fn tell(&self, desk: &mut Desk, app: &mut RawClient) -> Vec<String> {
        desk.host.clients.configure_toplevel(self.id);
        self.told(desk, app)
    }

    fn told(&self, desk: &mut Desk, app: &mut RawClient) -> Vec<String> {
        desk.roundtrip(app);
        let told = app.events.iter().filter_map(|e| {
            let what = match &*e.name {
                "configure_bounds" => format!("bounds {}x{}", e.int(0), e.int(1)),
                "wm_capabilities" => format!("can {:?}", e.list(0)),
                "configure" if e.object == self.object => {
                    format!("{}x{} {:?}", e.int(0), e.int(1), e.list(2))
                }
                "configure" if e.object == self.xdg => "done".into(),
                "configure" => format!("title bar {}", e.word(0)),
                _ => return None,
            };
            Some(what)
        });
        let told = told.collect();
        app.events.clear();
        told
    }

    fn did(&self, act: Act) -> ClientEvent {
        let surface = self.id;
        ToplevelEvent::Did { surface, act }.into()
    }

    fn closed(&self) -> ClientEvent {
        ToplevelEvent::Closed { surface: self.id }.into()
    }

    fn wish(&self, desk: &Desk) -> ToplevelWish {
        desk.host.clients.toplevel_wish(self.id).expect("a window")
    }
}

#[test]
fn sizes_and_geometry_count_from_the_commit_on_and_names_at_once() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let w = window(&mut desk, &mut app);
    assert_eq!(w.wish(&desk), ToplevelWish::default());
    app.call(w.object, "set_title", vec![A::S("Letter")]);
    app.call(w.object, "set_app_id", vec![A::S("writer")]);
    app.call(w.object, "set_min_size", vec![A::I(10), A::I(20)]);
    app.call(w.object, "set_max_size", vec![A::I(300), A::I(0)]);
    let geometry = [5, -6, 70, 80];
    app.call(w.xdg, "set_window_geometry", geometry.map(A::I).into());
    desk.roundtrip(&mut app);
    let named = ToplevelWish {
        title: Some("Letter".into()),
        app_id: Some("writer".into()),
        ..ToplevelWish::default()
    };
    assert_eq!(w.wish(&desk), named);
    w.commit(&mut desk, &mut app);
    let place = Place {
        x: 5,
        y: -6,
        w: 70,
        h: 80,
    };
    let all = ToplevelWish {
        min_size: (10, 20),
        max_size: (300, 0),
        geometry: Some(place),
        ..named
    };
    assert_eq!(w.wish(&desk), all);
    assert_eq!(desk.host.clients.window_geometry(w.id), Some(place));
    // The same title again is no news.
    app.call(w.object, "set_title", vec![A::S("Letter")]);
    desk.roundtrip(&mut app);
    assert_eq!(desk.heard(), [w.did(Act::Title)]);
}

#[test]
fn what_it_asks_for() {
    let mut desk = Desk::new();
    desk.screens(&[screen(1), screen(2)]);
    let mut app = desk.app();
    let (name, version) = app.globals["wl_output"][1];
    let second = app.bind("wl_output", name, version);
    let seat = app.global("wl_seat");
    let w = window(&mut desk, &mut app);
    let full = |on, screen| Act::Fullscreen { on, screen };
    let sides = |left, right, top, bottom| {
        Act::Resize(Sides {
            left,
            right,
            top,
            bottom,
        })
    };
    let drag = |edge| vec![A::O(seat), A::U(1), A::U(edge)];
    let all = [
        ("set_fullscreen", vec![A::O(0)], full(true, None)),
        (
            "set_fullscreen",
            vec![A::O(second)],
            full(true, Some(OutputId(2))),
        ),
        ("unset_fullscreen", vec![], full(false, None)),
        ("set_maximized", vec![], Act::Maximise(true)),
        ("unset_maximized", vec![], Act::Maximise(false)),
        ("set_minimized", vec![], Act::Minimise),
        ("move", vec![A::O(seat), A::U(1)], Act::Move),
        ("resize", drag(1), sides(false, false, true, false)),
        ("resize", drag(2), sides(false, false, false, true)),
        ("resize", drag(4), sides(true, false, false, false)),
        ("resize", drag(5), sides(true, false, true, false)),
        ("resize", drag(6), sides(true, false, false, true)),
        ("resize", drag(8), sides(false, true, false, false)),
        ("resize", drag(9), sides(false, true, true, false)),
        ("resize", drag(10), sides(false, true, false, true)),
    ];
    for (request, args, act) in all {
        app.call(w.object, request, args);
        desk.roundtrip(&mut app);
        assert_eq!(desk.heard(), [w.did(act)], "{request}");
    }
    // No edge, and one that nobody knows.
    for edge in [0, 3, 77] {
        app.call(w.object, "resize", drag(edge));
        desk.roundtrip(&mut app);
        assert_eq!(desk.heard(), [], "{edge}");
    }
}

#[test]
fn what_it_is_told() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let w = window(&mut desk, &mut app);
    w.commit(&mut desk, &mut app);
    assert!(!desk.host.clients.toplevel_started(w.id));
    assert!(desk.host.clients.toplevel_has_news(w.id));
    assert!(desk.host.clients.plan_toplevel(w.id, |s| {
        s.size = Some((300, 200));
        s.can_maximise = true;
    }));
    assert_eq!(
        w.tell(&mut desk, &mut app),
        ["bounds 0x0", "can [3, 2]", "300x200 []", "done"]
    );
    assert!(desk.host.clients.toplevel_started(w.id));
    // Nothing else is planned, so nothing goes out.
    assert!(!desk.host.clients.plan_toplevel(w.id, |s| {
        s.size = Some((300, 200));
    }));
    assert!(!desk.host.clients.toplevel_has_news(w.id));
    assert_eq!(desk.host.clients.tell_toplevel(w.id), None);
    // Asked for, it does.
    assert_eq!(w.tell(&mut desk, &mut app), ["300x200 []", "done"]);
    desk.host.clients.plan_toplevel(w.id, |s| {
        s.size = None;
        s.fullscreen = true;
        s.maximised = true;
        s.tiled = Sides {
            left: true,
            right: true,
            top: true,
            bottom: true,
        };
        s.activated = true;
        s.resizing = true;
        s.suspended = true;
        s.can_minimise = true;
    });
    assert!(desk.host.clients.tell_toplevel(w.id).is_some());
    let states = [2, 1, 5, 6, 7, 8, 4, 3, 9];
    assert_eq!(
        w.told(&mut desk, &mut app),
        [
            "can [3, 2, 4]".into(),
            format!("0x0 {states:?}"),
            "done".into()
        ]
    );
    desk.host.clients.close_toplevel(w.id);
    desk.roundtrip(&mut app);
    assert_eq!(app.count(w.object, "close"), 1);
}

/// What an old app has no word for is not told, and is no reason to tell it anything.
#[test]
fn an_old_app_is_told_what_it_knows() {
    let tiled = Sides {
        left: true,
        ..Sides::default()
    };
    for (version, news, told) in [
        (1, false, vec![]),
        (2, true, vec!["1x1 [5]", "done"]),
        (4, true, vec!["1x1 [5]", "done"]),
        (5, true, vec!["can [3, 2]", "1x1 [5]", "done"]),
        (6, true, vec!["can [3, 2]", "1x1 [5, 9]", "done"]),
    ] {
        let mut desk = Desk::new();
        let mut app = desk.app();
        let (name, _) = app.globals["xdg_wm_base"][0];
        let shell = app.bind("xdg_wm_base", name, version);
        let surface = app.surface();
        let xdg = app.call(shell, "get_xdg_surface", vec![A::O(surface)]);
        let object = app.call(xdg, "get_toplevel", vec![]);
        desk.roundtrip(&mut app);
        let id = desk.only_surface();
        let w = Window {
            surface,
            xdg,
            object,
            id,
        };
        let clients = &mut desk.host.clients;
        clients.plan_toplevel(id, |s| s.size = Some((1, 1)));
        w.tell(&mut desk, &mut app);
        let clients = &mut desk.host.clients;
        let planned = clients.plan_toplevel(id, |s| {
            s.tiled = tiled;
            s.suspended = true;
            s.can_maximise = true;
        });
        assert_eq!(planned, news, "{version}");
        clients.tell_toplevel(id);
        assert_eq!(w.told(&mut desk, &mut app), told, "{version}");
    }
}

/// The app answers with a serial, and its next commit is the picture for it.
#[test]
fn its_answers() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    app.polite = false;
    let w = window(&mut desk, &mut app);
    w.commit(&mut desk, &mut app);
    assert_eq!(desk.host.clients.answers(w.id), None);
    let mut serials = Vec::new();
    for width in [100, 200, 300] {
        let clients = &mut desk.host.clients;
        clients.plan_toplevel(w.id, |s| s.size = Some((width, 50)));
        serials.push(clients.configure_toplevel(w.id).unwrap());
    }
    desk.roundtrip(&mut app);
    desk.heard();
    let state = |desk: &mut Desk| {
        let answers = desk.host.clients.answers(w.id).unwrap();
        let taken = desk.host.clients.take_answered(w.id);
        (answers.latest.0, answers.answered.0, answers.all, taken)
    };
    w.commit(&mut desk, &mut app);
    assert_eq!(state(&mut desk), (300, 0, false, None));
    // It skips the first.
    app.call(w.xdg, "ack_configure", vec![A::U(serials[1].raw())]);
    desk.roundtrip(&mut app);
    assert_eq!(desk.heard(), [w.did(Act::Answered(serials[1]))]);
    assert_eq!(state(&mut desk), (300, 0, false, None), "no picture yet");
    w.commit(&mut desk, &mut app);
    assert_eq!(state(&mut desk), (300, 200, false, Some(serials[1])));
    w.commit(&mut desk, &mut app);
    assert_eq!(state(&mut desk), (300, 200, false, None), "told once");
    app.call(w.xdg, "ack_configure", vec![A::U(serials[2].raw())]);
    w.commit(&mut desk, &mut app);
    assert_eq!(state(&mut desk), (300, 300, true, Some(serials[2])));
    app.call(w.xdg, "ack_configure", vec![A::U(serials[2].raw())]);
    desk.refuses(&mut app, "xdg_wm_base error 4");
}

/// A window that hides begins anew, as a new one does.
#[test]
fn one_that_hides_has_a_first_configure_again() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let w = window(&mut desk, &mut app);
    let first = ["bounds 0x0", "can [3]", "0x0 []", "done"];
    assert_eq!(w.tell(&mut desk, &mut app), first);
    w.commit(&mut desk, &mut app);
    desk.host.clients.restart(w.id);
    assert!(!desk.host.clients.toplevel_started(w.id));
    assert!(desk.host.clients.toplevel_has_news(w.id));
    assert_eq!(w.tell(&mut desk, &mut app), first);
}

#[test]
fn a_surface_that_is_a_window_again_starts_anew() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let w = window(&mut desk, &mut app);
    app.call(w.object, "set_title", vec![A::S("old")]);
    app.call(w.object, "set_min_size", vec![A::I(1), A::I(1)]);
    w.tell(&mut desk, &mut app);
    w.commit(&mut desk, &mut app);
    app.call(w.object, "set_min_size", vec![A::I(2), A::I(2)]);
    app.call(w.object, "destroy", vec![]);
    app.call(w.xdg, "destroy", vec![]);
    desk.roundtrip(&mut app);
    desk.heard();
    assert_eq!(desk.host.clients.toplevel_wish(w.id), None);
    let again = window_on(&mut desk, &mut app, w.surface);
    assert_eq!(again.id, w.id);
    assert!(!desk.host.clients.toplevel_started(w.id));
    again.commit(&mut desk, &mut app);
    assert_eq!(again.wish(&desk), ToplevelWish::default());
}

/// Two objects for one surface: the first is the window, whatever becomes of the other.
#[test]
fn a_surface_is_one_window() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let w = window(&mut desk, &mut app);
    let other = app.call(w.xdg, "get_toplevel", vec![]);
    app.call(other, "set_title", vec![A::S("other")]);
    app.call(other, "destroy", vec![]);
    desk.roundtrip(&mut app);
    assert_eq!(desk.heard(), []);
    assert_eq!(w.wish(&desk), ToplevelWish::default());
}

#[test]
fn the_window_that_it_belongs_to() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let [a, b, c] = std::array::from_fn(|_| window(&mut desk, &mut app));
    for (child, parent) in [(&b, &a), (&c, &b)] {
        for _ in 0..2 {
            app.call(child.object, "set_parent", vec![A::O(parent.object)]);
        }
        desk.roundtrip(&mut app);
        assert_eq!(desk.heard(), [child.did(Act::Parent)], "told once");
        assert_eq!(child.wish(&desk).parent, Some(parent.id));
    }
    app.call(b.object, "set_parent", vec![A::O(0)]);
    desk.roundtrip(&mut app);
    assert_eq!(desk.heard(), [b.did(Act::Parent)]);
    assert_eq!(b.wish(&desk).parent, None);
    // Now this is no circle.
    app.call(a.object, "set_parent", vec![A::O(c.object)]);
    desk.roundtrip(&mut app);
    assert_eq!(a.wish(&desk).parent, Some(c.id));
    app.call(c.object, "set_parent", vec![A::O(a.object)]);
    desk.refuses(&mut app, "xdg_toplevel error 1");
}

#[test]
fn a_parent_that_is_gone_is_none() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let [a, b] = std::array::from_fn(|_| window(&mut desk, &mut app));
    app.call(b.object, "set_parent", vec![A::O(a.object)]);
    for object in [a.object, a.xdg, a.surface] {
        app.call(object, "destroy", vec![]);
    }
    desk.roundtrip(&mut app);
    assert_eq!(b.wish(&desk).parent, None);
}

#[test]
fn whether_an_app_is_still_there() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    app.polite = false;
    let [a, b] = std::array::from_fn(|_| window(&mut desk, &mut app));
    assert!(desk.host.clients.ping(a.id));
    assert!(!desk.host.clients.ping(b.id), "it has yet to answer");
    desk.roundtrip(&mut app);
    let shell = app.events.iter().find(|e| e.name == "ping");
    let shell = shell.map(|e| (e.object, e.word(0))).expect("a ping");
    app.call(shell.0, "pong", vec![A::U(shell.1 + 1)]);
    desk.roundtrip(&mut app);
    assert_eq!(desk.heard(), [], "that is another one");
    for _ in 0..2 {
        app.call(shell.0, "pong", vec![A::U(shell.1)]);
    }
    desk.roundtrip(&mut app);
    let heard = desk.heard();
    let [ClientEvent::Toplevel(ToplevelEvent::Ponged { client })] = &heard[..] else {
        panic!("heard {heard:?}");
    };
    assert!(!desk.host.clients.can_pong(client));
    assert!(desk.host.clients.ping(b.id));
    assert!(desk.host.clients.can_pong(client));
}

fn decoration(app: &mut RawClient, w: &Window) -> u32 {
    let manager = app.global("zxdg_decoration_manager_v1");
    app.call(manager, "get_toplevel_decoration", vec![A::O(w.object)])
}

#[test]
fn who_draws_the_title_bar() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let w = window(&mut desk, &mut app);
    let bar = decoration(&mut app, &w);
    app.call(bar, "set_mode", vec![A::U(1)]);
    app.call(bar, "set_mode", vec![A::U(2)]);
    app.call(bar, "unset_mode", vec![]);
    desk.roundtrip(&mut app);
    let heard = [
        TitleBarWish::Open,
        TitleBarWish::Drawn(TitleBar::App),
        TitleBarWish::Drawn(TitleBar::Host),
        TitleBarWish::Open,
    ];
    assert_eq!(desk.heard(), heard.map(|wish| w.did(Act::TitleBar(wish))));
    let plan = |desk: &mut Desk, by| {
        let clients = &mut desk.host.clients;
        clients.plan_toplevel(w.id, |s| s.title_bar = Some(by))
    };
    assert!(plan(&mut desk, TitleBar::Host));
    let first = ["title bar 2", "bounds 0x0", "can [3]", "0x0 []", "done"];
    assert_eq!(w.tell(&mut desk, &mut app), first);
    // It knows.
    assert_eq!(w.tell(&mut desk, &mut app), ["0x0 []", "done"]);
    assert!(plan(&mut desk, TitleBar::App));
    assert_eq!(
        w.tell(&mut desk, &mut app),
        ["title bar 1", "0x0 []", "done"]
    );
    desk.host.clients.restart(w.id);
    assert_eq!(w.tell(&mut desk, &mut app)[0], "title bar 1");
    // After the first is gone, there can be another.
    app.call(bar, "destroy", vec![]);
    decoration(&mut app, &w);
    desk.roundtrip(&mut app);
    decoration(&mut app, &w);
    desk.refuses(&mut app, "zxdg_decoration_manager_v1 error 1");
}

fn dialog(app: &mut RawClient, w: &Window) -> u32 {
    let shell = app.global("xdg_wm_dialog_v1");
    app.call(shell, "get_xdg_dialog", vec![A::O(w.object)])
}

#[test]
fn a_dialog_that_its_parent_waits_for() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let w = window(&mut desk, &mut app);
    let d = dialog(&mut app, &w);
    desk.roundtrip(&mut app);
    assert_eq!(desk.heard(), []);
    for (request, modal) in [("set_modal", true), ("unset_modal", false)] {
        app.call(d, request, vec![]);
        app.call(d, request, vec![]);
        desk.roundtrip(&mut app);
        assert_eq!(desk.heard(), [w.did(Act::Modal(modal))]);
    }
    app.call(d, "set_modal", vec![]);
    app.call(d, "destroy", vec![]);
    desk.roundtrip(&mut app);
    let heard = [true, false].map(|modal| w.did(Act::Modal(modal)));
    assert_eq!(desk.heard(), heard);
    dialog(&mut app, &w);
    dialog(&mut app, &w);
    desk.refuses(&mut app, "xdg_wm_dialog_v1 error 0");
}

#[test]
fn mistakes() {
    type Mistake = fn(&mut RawClient, &Window);
    let all: [(&str, Mistake); 11] = [
        ("xdg_wm_base error 1", |app, _| {
            let shell = app.global("xdg_wm_base");
            app.call(shell, "destroy", vec![]);
        }),
        ("xdg_wm_base error 0", |app, w| {
            app.call(w.xdg, "destroy", vec![]);
        }),
        ("xdg_wm_base error 0", |app, w| {
            let shell = app.global("xdg_wm_base");
            let rules = app.call(shell, "create_positioner", vec![]);
            app.call(w.xdg, "get_popup", vec![A::O(0), A::O(rules)]);
        }),
        ("xdg_wm_base error 4", |app, w| {
            app.call(w.xdg, "ack_configure", vec![A::U(0)]);
        }),
        ("xdg_surface error 5", |app, w| {
            let args = [0, 0, 0, 1].map(A::I).into();
            app.call(w.xdg, "set_window_geometry", args);
        }),
        ("xdg_surface error 5", |app, w| {
            let args = [0, 0, 1, -1].map(A::I).into();
            app.call(w.xdg, "set_window_geometry", args);
        }),
        ("xdg_surface error 1", |app, _| {
            let surface = app.surface();
            let xdg = xdg_surface(app, surface);
            app.call(xdg, "set_window_geometry", [0, 0, 1, 1].map(A::I).into());
        }),
        ("xdg_surface error 1", |app, _| {
            let surface = app.surface();
            let xdg = xdg_surface(app, surface);
            app.call(xdg, "ack_configure", vec![A::U(1)]);
        }),
        ("xdg_toplevel error 2", |app, w| {
            app.call(w.object, "set_min_size", vec![A::I(-1), A::I(0)]);
        }),
        ("xdg_toplevel error 2", |app, w| {
            app.call(w.object, "set_max_size", vec![A::I(0), A::I(-1)]);
        }),
        ("xdg_toplevel error 1", |app, w| {
            app.call(w.object, "set_parent", vec![A::O(w.object)]);
        }),
    ];
    let mut desk = Desk::new();
    for (at, (error, mistake)) in all.into_iter().enumerate() {
        let mut app = desk.app();
        let w = window(&mut desk, &mut app);
        mistake(&mut app, &w);
        desk.refuses(&mut app, error);
        assert_eq!(desk.heard(), [w.closed()], "{at}: {error}");
        desk.is_as_new();
    }
}

/// Apps that take things away in a wrong order are common, and live.
#[test]
fn the_objects_go_in_any_order() {
    let mut desk = Desk::new();
    for order in orders() {
        let mut app = desk.app();
        let w = window(&mut desk, &mut app);
        let bar = decoration(&mut app, &w);
        let d = dialog(&mut app, &w);
        app.call(d, "set_modal", vec![]);
        desk.roundtrip(&mut app);
        desk.heard();
        for at in order {
            // An `xdg_surface` before its window is a mistake, which has its own test.
            match at {
                0 => {
                    app.call(w.object, "destroy", vec![]);
                    app.call(w.xdg, "destroy", vec![]);
                }
                1 => {
                    app.call(w.surface, "destroy", vec![]);
                }
                _ => {
                    app.call(bar, "destroy", vec![]);
                    app.call(d, "destroy", vec![]);
                }
            }
            desk.roundtrip(&mut app);
            let live = app.live();
            if live.contains_key(&w.object) {
                app.call(w.object, "set_title", vec![A::S("late")]);
                app.call(w.object, "set_min_size", vec![A::I(1), A::I(1)]);
            }
            if live.contains_key(&bar) {
                app.call(bar, "set_mode", vec![A::U(1)]);
                app.call(d, "unset_modal", vec![]);
                app.call(d, "set_modal", vec![]);
            }
            desk.roundtrip(&mut app);
        }
        let heard = desk.heard();
        let closed = heard.iter().filter(|e| **e == w.closed()).count();
        assert_eq!(closed, 1, "{order:?}: {heard:?}");
        desk.crash(app);
        desk.is_as_new();
    }
    let mut app = desk.app();
    let w = window(&mut desk, &mut app);
    let other = window(&mut desk, &mut app);
    app.call(other.object, "set_parent", vec![A::O(w.object)]);
    desk.roundtrip(&mut app);
    desk.heard();
    desk.host.clients.ping(w.id);
    desk.crash(app);
    let heard = desk.heard();
    assert!(heard.len() == 2 && heard.contains(&w.closed()), "{heard:?}");
    desk.is_as_new();
}

/// A surface that is gone becomes no window and no menu: the app is refused, and the host goes on.
#[test]
fn a_surface_that_is_gone_becomes_no_window() {
    let mut desk = Desk::new();
    for what in ["get_toplevel", "get_popup"] {
        let mut app = desk.app();
        let shell = app.global("xdg_wm_base");
        let rules = app.call(shell, "create_positioner", vec![]);
        let surface = app.surface();
        let xdg = xdg_surface(&mut app, surface);
        app.call(surface, "destroy", vec![]);
        let args = match what {
            "get_popup" => vec![A::O(0), A::O(rules)],
            _ => vec![],
        };
        app.call(xdg, what, args);
        desk.refuses(&mut app, "xdg_wm_base error 0");
        desk.crash(app);
        assert_eq!(desk.heard(), []);
        desk.is_as_new();
    }
}
