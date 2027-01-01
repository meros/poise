//! Drag and drop, and drags that take a window along.

use std::os::unix::net::UnixStream;

use fussy::client::{A, RawClient};
use poise_types::SurfaceId;
use poise_wayland::{ClientEvent, DragEvent, DragPlace};

use crate::support::Desk;
use crate::windows::window;

const TEXT: &str = "text/plain";
const COPY: u32 = 1;
const MOVE: u32 = 2;

struct App {
    c: RawClient,
    manager: u32,
    device: u32,
    surface: u32,
    id: SurfaceId,
}

impl App {
    fn new(desk: &mut Desk, version: u32) -> Self {
        let mut c = desk.app();
        let (name, _) = c.globals["wl_data_device_manager"][0];
        let manager = c.bind("wl_data_device_manager", name, version);
        let seat = c.global("wl_seat");
        let device = c.call(manager, "get_data_device", vec![A::O(seat)]);
        let (surface, id) = surface(desk, &mut c);
        Self {
            c,
            manager,
            device,
            surface,
            id,
        }
    }

    fn source(&mut self, actions: u32) -> u32 {
        let source = self.c.call(self.manager, "create_data_source", vec![]);
        self.c.call(source, "offer", vec![A::S(TEXT)]);
        if actions != 0 {
            self.c.call(source, "set_actions", vec![A::U(actions)]);
        }
        source
    }

    fn ask(&mut self, desk: &mut Desk, source: u32, icon: u32) -> bool {
        let args = vec![A::O(source), A::O(self.surface), A::O(icon), A::U(7)];
        self.c.call(self.device, "start_drag", args);
        desk.try_roundtrip(&mut self.c)
    }

    /// It asks for a drag of `source`, which begins.
    fn drag(&mut self, desk: &mut Desk, source: u32) {
        desk.heard();
        assert!(self.ask(desk, source, 0));
        assert_eq!(asked(desk), None);
        desk.host.clients.begin_drag();
    }

    /// The names of what it was told of `object` since the last time.
    fn hears(&mut self, desk: &mut Desk, object: u32) -> Vec<String> {
        desk.roundtrip(&mut self.c);
        let mut told = Vec::new();
        self.c.events.retain(|e| {
            if e.object == object {
                told.push(e.name.to_string());
            }
            e.object != object
        });
        told
    }

    /// The offer that came with the last `enter`.
    fn offer(&mut self, desk: &mut Desk) -> u32 {
        desk.roundtrip(&mut self.c);
        self.c
            .of(self.device, "enter")
            .last()
            .expect("an enter")
            .word(4)
    }

    /// It would take what is over it.
    fn takes(&mut self, desk: &mut Desk, actions: u32, best: u32) -> u32 {
        let offer = self.offer(desk);
        self.c.call(offer, "accept", vec![A::U(1), A::S(TEXT)]);
        self.c
            .call(offer, "set_actions", vec![A::U(actions), A::U(best)]);
        desk.roundtrip(&mut self.c);
        offer
    }
}

fn surface(desk: &mut Desk, c: &mut RawClient) -> (u32, SurfaceId) {
    let before: Vec<_> = desk.host.clients.surfaces.ids().collect();
    let surface = c.surface();
    // So that it has a number.
    let base = c.global("xdg_wm_base");
    let role = c.call(base, "get_xdg_surface", vec![A::O(surface)]);
    desk.roundtrip(c);
    c.call(role, "destroy", vec![]);
    let mut all = desk.host.clients.surfaces.ids();
    let id = all.find(|id| !before.contains(id)).expect("a surface");
    (surface, id)
}

fn asked(desk: &mut Desk) -> Option<SurfaceId> {
    match &desk.heard()[..] {
        [ClientEvent::Drag(DragEvent::Asked { serial: 7, icon })] => *icon,
        other => panic!("heard {other:?}"),
    }
}

fn to(desk: &mut Desk, at: (f64, f64), over: Option<SurfaceId>) {
    let over = over.map(|surface| (surface, (100.0, 0.0)));
    desk.host.clients.drag_to(DragPlace { at, over }, 5);
}

/// A drag of text that can be copied and moved, over another app.
fn over(desk: &mut Desk, versions: (u32, u32)) -> (App, u32, App) {
    let (mut from, mut target) = (App::new(desk, versions.0), App::new(desk, versions.1));
    let source = from.source(if versions.0 >= 3 { COPY | MOVE } else { 0 });
    from.drag(desk, source);
    to(desk, (110.0, 20.0), Some(target.id));
    desk.roundtrip(&mut target.c);
    (from, source, target)
}

#[test]
fn a_drop_is_read_and_finished() {
    let mut desk = Desk::new();
    let (mut from, source, mut target) = over(&mut desk, (3, 3));
    let enter = target.c.expect(target.device, "enter");
    assert_eq!((enter.fixed(2), enter.fixed(3)), (10.0, 20.0));
    assert_eq!(enter.word(1), target.surface);
    let offer = target.takes(&mut desk, COPY | MOVE, MOVE);
    assert_eq!(from.hears(&mut desk, source), ["target", "action"]);
    assert_eq!(
        target.hears(&mut desk, offer),
        ["offer", "source_actions", "action"]
    );
    to(&mut desk, (120.0, 20.0), Some(target.id));
    desk.host.clients.drop_drag();
    assert!(!desk.host.clients.drag_runs());
    assert_eq!(
        target.hears(&mut desk, target.device),
        ["data_offer", "enter", "motion", "drop", "leave"]
    );
    assert_eq!(from.hears(&mut desk, source), ["dnd_drop_performed"]);
    let (_, write) = UnixStream::pair().unwrap();
    let args = vec![A::S(TEXT), A::Fd(write.into())];
    target.c.call(offer, "receive", args);
    target.c.call(offer, "finish", vec![]);
    target.c.call(offer, "destroy", vec![]);
    desk.roundtrip(&mut target.c);
    assert_eq!(from.hears(&mut desk, source), ["send", "dnd_finished"]);
    desk.crash(from.c);
    desk.crash(target.c);
    desk.is_as_new();
}

/// The source always hears an end, also if nobody took the drop, or who did is gone.
#[test]
fn each_drop_ends() {
    for (what, heard) in [
        ("nothing is below", &["cancelled"][..]),
        ("not taken", &["cancelled"]),
        ("the offer goes", &["dnd_drop_performed", "cancelled"]),
        ("the app goes", &["dnd_drop_performed", "cancelled"]),
        ("the app goes before", &["cancelled"]),
    ] {
        let mut desk = Desk::new();
        let (mut from, source, mut target) = over(&mut desk, (3, 3));
        let mut offer = 0;
        match what {
            "nothing is below" => to(&mut desk, (0.0, 0.0), None),
            "not taken" => {}
            _ => offer = target.takes(&mut desk, COPY, COPY),
        }
        from.hears(&mut desk, source);
        if what == "the app goes before" {
            desk.crash(target.c);
            desk.host.clients.drop_drag();
        } else {
            desk.host.clients.drop_drag();
            if what == "the app goes" {
                desk.crash(target.c);
            } else if what == "the offer goes" {
                target.c.call(offer, "destroy", vec![]);
                desk.roundtrip(&mut target.c);
            }
        }
        assert_eq!(from.hears(&mut desk, source), heard, "{what}");
    }
}

/// Apps with an old protocol cannot say what they do: it is a copy. And none hears what it does not
/// know.
#[test]
fn old_apps_drag_and_take_drops() {
    for source_version in 1..=3 {
        for target_version in 1..=3 {
            let mut desk = Desk::new();
            let versions = (source_version, target_version);
            let (mut from, source, mut target) = over(&mut desk, versions);
            let offer = target.offer(&mut desk);
            target.c.call(offer, "accept", vec![A::U(1), A::S(TEXT)]);
            if target_version >= 3 {
                target
                    .c
                    .call(offer, "set_actions", vec![A::U(COPY), A::U(COPY)]);
            }
            desk.roundtrip(&mut target.c);
            desk.host.clients.drop_drag();
            if target_version >= 3 {
                target.c.call(offer, "finish", vec![]);
            }
            target.c.call(offer, "destroy", vec![]);
            assert!(
                target
                    .hears(&mut desk, target.device)
                    .contains(&"drop".into())
            );
            let mut heard = vec!["target"];
            if source_version >= 3 {
                if target_version >= 3 {
                    heard.push("action");
                }
                heard.extend(["dnd_drop_performed", "dnd_finished"]);
            }
            assert_eq!(from.hears(&mut desk, source), heard, "{versions:?}");
        }
    }
}

/// What an app says of an offer that the drag left changes nothing.
#[test]
fn an_offer_from_before_says_nothing_more() {
    let mut desk = Desk::new();
    let (mut from, source, mut target) = over(&mut desk, (3, 3));
    let old = target.offer(&mut desk);
    to(&mut desk, (0.0, 0.0), None);
    to(&mut desk, (110.0, 20.0), Some(target.id));
    let new = target.takes(&mut desk, COPY, COPY);
    assert_ne!(old, new);
    from.hears(&mut desk, source);
    target.c.call(old, "accept", vec![A::U(1), A::S("")]);
    target
        .c
        .call(old, "set_actions", vec![A::U(MOVE), A::U(MOVE)]);
    target.c.call(old, "destroy", vec![]);
    desk.roundtrip(&mut target.c);
    assert_eq!(from.hears(&mut desk, source), Vec::<String>::new());
    desk.host.clients.drop_drag();
    assert_eq!(from.hears(&mut desk, source), ["dnd_drop_performed"]);
}

/// Without a source only the app itself hears of its drag.
#[test]
fn a_drag_of_nothing_stays_in_its_app() {
    let mut desk = Desk::new();
    let (mut from, mut other) = (App::new(&mut desk, 3), App::new(&mut desk, 3));
    from.drag(&mut desk, 0);
    to(&mut desk, (110.0, 20.0), Some(other.id));
    to(&mut desk, (110.0, 20.0), Some(from.id));
    assert_eq!(from.offer(&mut desk), 0);
    to(&mut desk, (0.0, 0.0), None);
    desk.host.clients.drop_drag();
    assert_eq!(from.hears(&mut desk, from.device), ["enter", "leave"]);
    assert_eq!(other.hears(&mut desk, other.device), Vec::<String>::new());
}

#[test]
fn a_drag_can_be_refused_and_given_up() {
    let mut desk = Desk::new();
    let mut app = App::new(&mut desk, 3);
    let source = app.source(COPY);
    assert!(app.ask(&mut desk, source, 0));
    desk.host.clients.refuse_drag();
    assert!(!desk.host.clients.drag_runs());
    assert_eq!(app.hears(&mut desk, source), ["cancelled"]);

    let (mut from, source, mut target) = over(&mut desk, (3, 3));
    target.takes(&mut desk, COPY, COPY);
    from.hears(&mut desk, source);
    desk.host.clients.cancel_drag();
    assert_eq!(from.hears(&mut desk, source), ["cancelled"]);
    assert_eq!(
        target.hears(&mut desk, target.device).last().unwrap(),
        "leave"
    );
}

/// The host ends the drag then, and hears just once of it.
#[test]
fn a_source_can_go_in_the_middle() {
    for dies in [false, true] {
        let mut desk = Desk::new();
        let (mut from, source, mut target) = over(&mut desk, (3, 3));
        if dies {
            desk.crash(from.c);
        } else {
            from.c.call(source, "destroy", vec![]);
            desk.roundtrip(&mut from.c);
        }
        let gone = ClientEvent::Drag(DragEvent::SourceGone);
        let heard = desk.heard();
        assert_eq!(heard.iter().filter(|e| **e == gone).count(), 1, "{heard:?}");
        desk.host.clients.cancel_drag();
        assert!(!desk.host.clients.drag_runs());
        assert_eq!(
            target.hears(&mut desk, target.device).last().unwrap(),
            "leave"
        );
    }
}

#[test]
fn an_icon_is_a_surface_with_nothing_else_to_do() {
    let mut desk = Desk::new();
    let mut app = App::new(&mut desk, 3);
    let icon = app.c.surface();
    assert!(app.ask(&mut desk, 0, icon));
    assert!(asked(&mut desk).is_some());
    desk.host.clients.refuse_drag();
    let window = window(&mut desk, &mut app.c);
    app.ask(&mut desk, 0, window.surface);
    assert!(app.c.error.unwrap().starts_with("wl_data_device error 0"));
}

/// An app with a source that is for a drag with a window.
fn with_window(desk: &mut Desk) -> (App, u32, u32) {
    let mut app = App::new(desk, 3);
    let source = app.source(MOVE);
    let manager = app.c.global("xdg_toplevel_drag_manager_v1");
    let drag = app
        .c
        .call(manager, "get_xdg_toplevel_drag", vec![A::O(source)]);
    desk.roundtrip(&mut app.c);
    (app, source, drag)
}

/// A toplevel that shows nothing yet. Returns its object and its surface.
fn toplevel(desk: &mut Desk, app: &mut App) -> (u32, SurfaceId) {
    desk.heard();
    let window = window(desk, &mut app.c);
    (window.object, window.id)
}

fn attach(desk: &mut Desk, app: &mut App, drag: u32, toplevel: u32) -> bool {
    let args = vec![A::O(toplevel), A::I(3), A::I(4)];
    app.c.call(drag, "attach", args);
    desk.try_roundtrip(&mut app.c)
}

#[test]
fn a_window_goes_with_its_drag() {
    let mut desk = Desk::new();
    let (mut app, source, drag) = with_window(&mut desk);
    let (first, _) = toplevel(&mut desk, &mut app);
    let (second, id) = toplevel(&mut desk, &mut app);
    assert!(attach(&mut desk, &mut app, drag, first));
    assert!(
        attach(&mut desk, &mut app, drag, second),
        "neither is a window yet"
    );
    assert_eq!(
        desk.host.clients.dragged_window(),
        None,
        "nothing is dragged"
    );
    app.drag(&mut desk, source);
    assert!(desk.host.clients.drag_can_carry());
    assert_eq!(desk.host.clients.dragged_window(), Some((id, (3, 4))));
    desk.host.clients.detach_from_drag(id);
    assert_eq!(desk.host.clients.dragged_window(), None);
    assert!(attach(&mut desk, &mut app, drag, second));
    desk.host.clients.dragged_window_shows(id);
    desk.host.clients.drop_drag();
    // Nothing took it, and still it was let go and not given up.
    assert_eq!(
        app.hears(&mut desk, source),
        ["dnd_drop_performed", "cancelled"]
    );
    assert!(!desk.host.clients.drag_can_carry());
    desk.heard();
    assert!(attach(&mut desk, &mut app, drag, first), "after the end");
    assert_eq!(desk.heard(), []);
    app.c.call(drag, "destroy", vec![]);
    desk.roundtrip(&mut app.c);
}

/// What a browser takes for the place of its tab is the last that it heard.
#[test]
fn an_app_hears_where_a_drag_with_a_window_went() {
    let mut desk = Desk::new();
    let (mut app, source, _) = with_window(&mut desk);
    app.drag(&mut desk, source);
    to(&mut desk, (110.0, 20.0), Some(app.id));
    to(&mut desk, (900.0, 400.0), None);
    desk.roundtrip(&mut app.c);
    let last = app.c.expect(app.device, "motion");
    assert_eq!((last.fixed(1), last.fixed(2)), (800.0, 400.0));
    assert_eq!(app.c.count(app.device, "leave"), 1);
}

#[test]
fn mistakes_with_a_drag_of_a_window_are_told() {
    const USED: &str = "xdg_toplevel_drag_manager_v1 error 0";
    // A source for it is copied, used twice, or was copied before.
    let mut desk = Desk::new();
    let (mut app, source, _) = with_window(&mut desk);
    app.c
        .call(app.device, "set_selection", vec![A::O(source), A::U(1)]);
    desk.refuses(&mut app.c, USED);
    for copied in [false, true] {
        let mut app = App::new(&mut desk, 3);
        let source = app.source(MOVE);
        let manager = app.c.global("xdg_toplevel_drag_manager_v1");
        if copied {
            app.c
                .call(app.device, "set_selection", vec![A::O(source), A::U(1)]);
        } else {
            app.c
                .call(manager, "get_xdg_toplevel_drag", vec![A::O(source)]);
        }
        app.c
            .call(manager, "get_xdg_toplevel_drag", vec![A::O(source)]);
        desk.refuses(&mut app.c, USED);
    }
    // A second window.
    let (mut app, source, drag) = with_window(&mut desk);
    let (one, id) = toplevel(&mut desk, &mut app);
    assert!(attach(&mut desk, &mut app, drag, one));
    desk.host.clients.dragged_window_shows(id);
    attach(&mut desk, &mut app, drag, one);
    assert!(
        app.c
            .error
            .as_deref()
            .unwrap()
            .starts_with("xdg_toplevel_drag_v1 error 0"),
        "{source}"
    );
    // It is taken away while it runs.
    let (mut app, source, drag) = with_window(&mut desk);
    app.drag(&mut desk, source);
    app.c.call(drag, "destroy", vec![]);
    desk.refuses(&mut app.c, "xdg_toplevel_drag_v1 error 1");
}
