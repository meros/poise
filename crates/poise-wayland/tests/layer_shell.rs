//! `zwlr_layer_shell_v1`.

use fussy::client::{A, RawClient};
use poise_types::{
    LayerAnchor, LayerExclusiveZone, LayerKeyboardInteractivity, LayerMargins, LayerPlane,
    OutputId, SurfaceId,
};
use poise_wayland::{ClientEvent, LayerEvent, LayerWish};

use crate::support::{Desk, orders, screen};

/// An app with a panel: its surface, the panel, and the number of the surface.
struct Panel {
    surface: u32,
    object: u32,
    id: SurfaceId,
}

fn ask(app: &mut RawClient, surface: u32, output: u32, layer: u32) -> u32 {
    let shell = app.global("zwlr_layer_shell_v1");
    let args = vec![A::O(surface), A::O(output), A::U(layer), A::S("bar")];
    app.call(shell, "get_layer_surface", args)
}

fn panel(desk: &mut Desk, app: &mut RawClient) -> Panel {
    let surface = app.surface();
    let object = ask(app, surface, 0, 2);
    desk.roundtrip(app);
    let id = match &desk.heard()[..] {
        [ClientEvent::Layer(LayerEvent::Opened { surface, .. })] => *surface,
        other => panic!("heard {other:?}"),
    };
    Panel {
        surface,
        object,
        id,
    }
}

impl Panel {
    fn commit(&self, desk: &mut Desk, app: &mut RawClient) -> Vec<SurfaceId> {
        app.call(self.surface, "commit", vec![]);
        desk.roundtrip(app);
        std::mem::take(&mut desk.host.new_wishes)
    }

    /// The host gives it a size. Returns those that the app was told since it was asked last.
    fn resize(&self, desk: &mut Desk, app: &mut RawClient, size: (u32, u32)) -> Vec<(u32, u32)> {
        desk.host.clients.resize_layer(self.id, size);
        desk.roundtrip(app);
        let told = app.of(self.object, "configure");
        let told = told.map(|e| (e.word(1), e.word(2))).collect();
        app.events.retain(|e| e.object != self.object);
        told
    }

    fn wish(&self, desk: &Desk) -> LayerWish {
        desk.host.clients.layer_wish(self.id).expect("a panel")
    }
}

#[test]
fn what_it_wants_counts_from_the_commit_on() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let p = panel(&mut desk, &mut app);
    let first = LayerWish {
        layer: LayerPlane::Top,
        ..LayerWish::default()
    };
    assert_eq!(p.wish(&desk), first);
    for (request, args) in [
        ("set_size", vec![A::U(0), A::U(30)]),
        ("set_anchor", vec![A::U(1 | 4 | 8)]),
        ("set_exclusive_zone", vec![A::I(30)]),
        ("set_margin", vec![A::I(1), A::I(-2), A::I(3), A::I(4)]),
        ("set_keyboard_interactivity", vec![A::U(2)]),
        ("set_layer", vec![A::U(3)]),
    ] {
        app.call(p.object, request, args);
    }
    desk.roundtrip(&mut app);
    assert_eq!(p.wish(&desk), first, "no commit yet");
    assert_eq!(p.commit(&mut desk, &mut app), [p.id]);
    let wish = LayerWish {
        size: (0, 30),
        anchor: LayerAnchor::TOP
            .union(LayerAnchor::LEFT)
            .union(LayerAnchor::RIGHT),
        margins: LayerMargins {
            top: 1.0,
            right: -2.0,
            bottom: 3.0,
            left: 4.0,
        },
        exclusive_zone: LayerExclusiveZone::Exclusive(30.0),
        keyboard_interactivity: LayerKeyboardInteractivity::OnDemand,
        layer: LayerPlane::Overlay,
    };
    assert_eq!(p.wish(&desk), wish);
    for (zone, meant) in [
        (0, LayerExclusiveZone::Neutral),
        (-1, LayerExclusiveZone::DontCare),
    ] {
        app.call(p.object, "set_exclusive_zone", vec![A::I(zone)]);
        p.commit(&mut desk, &mut app);
        assert_eq!(p.wish(&desk).exclusive_zone, meant);
    }
}

/// A clock that draws each second is not a reason to lay out the screen anew.
#[test]
fn a_commit_that_changes_no_wish_is_not_told() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let p = panel(&mut desk, &mut app);
    assert_eq!(p.commit(&mut desk, &mut app), [p.id]);
    assert_eq!(p.commit(&mut desk, &mut app), [p.id], "it waits for a size");
    p.resize(&mut desk, &mut app, (100, 30));
    assert_eq!(p.commit(&mut desk, &mut app), []);
    app.call(p.object, "set_size", vec![A::U(100), A::U(40)]);
    assert_eq!(p.commit(&mut desk, &mut app), [p.id]);
}

#[test]
fn a_size_is_told_once_and_not_before_the_first_commit() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let p = panel(&mut desk, &mut app);
    // Another panel came, and everything is laid out anew.
    assert_eq!(p.resize(&mut desk, &mut app, (1, 1)), []);
    p.commit(&mut desk, &mut app);
    assert_eq!(p.resize(&mut desk, &mut app, (100, 30)), [(100, 30)]);
    assert_eq!(p.resize(&mut desk, &mut app, (100, 30)), []);
    assert_eq!(p.resize(&mut desk, &mut app, (80, 30)), [(80, 30)]);
    assert_eq!(p.resize(&mut desk, &mut app, (100, 30)), [(100, 30)]);
}

/// Some apps answer late, twice, or what nobody said. All of it is let through.
#[test]
fn any_answer_will_do() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    app.polite = false;
    let p = panel(&mut desk, &mut app);
    p.commit(&mut desk, &mut app);
    desk.host.clients.resize_layer(p.id, (100, 30));
    desk.host.clients.resize_layer(p.id, (80, 30));
    desk.roundtrip(&mut app);
    let told = app.of(p.object, "configure");
    let serials: Vec<u32> = told.map(|e| e.word(0)).collect();
    for serial in [serials[1], serials[0], serials[1], 0, 4_000_000_000] {
        app.call(p.object, "ack_configure", vec![A::U(serial)]);
        assert_eq!(p.commit(&mut desk, &mut app), []);
    }
}

#[test]
fn the_screen_that_it_names() {
    let mut desk = Desk::new();
    desk.screens(&[screen(1), screen(2)]);
    let mut app = desk.app();
    let (name, version) = app.globals["wl_output"][1];
    let second = app.bind("wl_output", name, version);
    let surface = app.surface();
    ask(&mut app, surface, second, 0);
    desk.roundtrip(&mut app);
    let opened = LayerEvent::Opened {
        surface: desk.only_surface(),
        screen: Some(OutputId(2)),
        layer: LayerPlane::Background,
        namespace: "bar".into(),
    };
    assert_eq!(desk.heard(), [opened.into()]);
    // The app does not know yet that it is gone.
    desk.screens(&[screen(1)]);
    let surface = app.surface();
    ask(&mut app, surface, second, 0);
    desk.roundtrip(&mut app);
    let heard = desk.heard();
    let none = |e: &ClientEvent| {
        matches!(
            e,
            ClientEvent::Layer(LayerEvent::Opened { screen: None, .. })
        )
    };
    assert!(heard.iter().all(none) && heard.len() == 1, "{heard:?}");
}

/// Its screen is gone: it hears so, and what it says after that harms nobody.
#[test]
fn one_that_was_closed_goes_on() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let p = panel(&mut desk, &mut app);
    p.commit(&mut desk, &mut app);
    desk.host.clients.close_layer(p.id);
    desk.roundtrip(&mut app);
    assert_eq!(app.count(p.object, "closed"), 1);
    app.call(p.object, "set_size", vec![A::U(5), A::U(5)]);
    p.commit(&mut desk, &mut app);
    app.call(p.object, "destroy", vec![]);
    desk.roundtrip(&mut app);
    let closed = LayerEvent::Closed { surface: p.id };
    assert_eq!(desk.heard(), [closed.into()]);
}

#[test]
fn a_surface_that_is_a_panel_again_starts_anew() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let p = panel(&mut desk, &mut app);
    app.call(p.object, "set_size", vec![A::U(5), A::U(5)]);
    p.commit(&mut desk, &mut app);
    p.resize(&mut desk, &mut app, (5, 5));
    app.call(p.object, "set_size", vec![A::U(9), A::U(9)]);
    app.call(p.object, "destroy", vec![]);
    let object = ask(&mut app, p.surface, 0, 1);
    desk.roundtrip(&mut app);
    let again = Panel { object, ..p };
    let new = LayerWish {
        layer: LayerPlane::Bottom,
        ..LayerWish::default()
    };
    assert_eq!(again.wish(&desk), new);
    assert_eq!(again.commit(&mut desk, &mut app), [again.id]);
    assert_eq!(again.wish(&desk), new);
    assert_eq!(again.resize(&mut desk, &mut app, (5, 5)), [(5, 5)]);
}

#[test]
fn mistakes() {
    type Mistake = fn(&mut RawClient, u32, u32);
    let all: [(&str, Mistake); 6] = [
        ("zwlr_layer_shell_v1 error 1", |app, _, _| {
            let surface = app.surface();
            ask(app, surface, 0, 9);
        }),
        ("zwlr_layer_shell_v1 error 0", |app, surface, _| {
            ask(app, surface, 0, 2);
        }),
        ("zwlr_layer_surface_v1 error 1", |app, _, panel| {
            app.call(panel, "set_layer", vec![A::U(9)]);
        }),
        ("zwlr_layer_surface_v1 error 2", |app, _, panel| {
            app.call(panel, "set_anchor", vec![A::U(16)]);
        }),
        ("zwlr_layer_surface_v1 error 3", |app, _, panel| {
            app.call(panel, "set_keyboard_interactivity", vec![A::U(3)]);
        }),
        ("zwlr_layer_surface_v1 error 3", |app, _, panel| {
            app.call(panel, "set_keyboard_interactivity", vec![A::U(u32::MAX)]);
        }),
    ];
    let mut desk = Desk::new();
    for (error, mistake) in all {
        let mut app = desk.app();
        let p = panel(&mut desk, &mut app);
        mistake(&mut app, p.surface, p.object);
        desk.refuses(&mut app, error);
        let closed = LayerEvent::Closed { surface: p.id };
        assert_eq!(desk.heard(), [closed.into()], "{error}");
        desk.is_as_new();
    }
}

#[test]
fn the_objects_go_in_any_order() {
    let mut desk = Desk::new();
    for order in orders() {
        let mut app = desk.app();
        let p = panel(&mut desk, &mut app);
        let shell = app.global("zwlr_layer_shell_v1");
        for at in order {
            app.call([shell, p.surface, p.object][at], "destroy", vec![]);
            desk.roundtrip(&mut app);
            if app.live().contains_key(&p.object) {
                app.call(p.object, "set_size", vec![A::U(5), A::U(5)]);
                app.call(p.object, "set_layer", vec![A::U(3)]);
                desk.roundtrip(&mut app);
            }
        }
        let closed = LayerEvent::Closed { surface: p.id };
        assert_eq!(desk.heard(), [closed.into()], "{order:?}");
        desk.is_as_new();
    }
    let mut app = desk.app();
    let p = panel(&mut desk, &mut app);
    desk.crash(app);
    let closed = LayerEvent::Closed { surface: p.id };
    assert_eq!(desk.heard(), [closed.into()]);
    desk.is_as_new();
}
