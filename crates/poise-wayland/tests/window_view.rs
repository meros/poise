//! `poise_window_view_v1`.

use fussy::client::{A, RawClient};
use poise_math::Rect;
use poise_wayland::WindowView;

use crate::support::{Desk, orders};

const MANAGER: &str = "poise_window_view_manager_v1";
const VIEW: &str = "poise_window_view_v1";

fn view(app: &mut RawClient, manager: u32, surface: u32, window: &str) -> u32 {
    app.call(manager, "get_view", vec![A::O(surface), A::S(window)])
}

fn numbers(all: [f64; 4]) -> Vec<A<'static>> {
    all.map(A::F).into()
}

/// The views of the one surface, as of its last commit.
#[track_caller]
fn views(desk: &Desk) -> Vec<WindowView> {
    let surface = desk.only_surface();
    let views = desk.host.clients.said(surface, |said| said.views.clone());
    views.expect("the app said something")
}

fn names(desk: &Desk) -> Vec<String> {
    let all = views(desk);
    all.iter().map(|v| v.window.to_string()).collect()
}

#[test]
fn a_view_counts_from_the_commit_on() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let manager = app.global(MANAGER);
    let surface = app.surface();
    let commit = |desk: &mut Desk, app: &mut RawClient| {
        app.call(surface, "commit", vec![]);
        desk.roundtrip(app);
    };
    let below = view(&mut app, manager, surface, "below");
    let above = view(&mut app, manager, surface, "above");
    desk.roundtrip(&mut app);
    assert!(views(&desk).is_empty());
    commit(&mut desk, &mut app);
    let [first, second] = &views(&desk)[..] else {
        panic!("two views");
    };
    assert_ne!(first.id, second.id);
    let id = first.id;
    let new = WindowView {
        id,
        window: "below".into(),
        destination: None,
        source: None,
        radii: [0.0; 4],
    };
    assert_eq!(*first, new);

    app.call(below, "set_destination", numbers([-5.0, 6.5, 7.0, 8.0]));
    app.call(below, "set_source", numbers([1.0, 2.0, 3.0, 4.0]));
    app.call(below, "set_corner_radii", numbers([0.0, 1.0, 2.5, 3.0]));
    desk.roundtrip(&mut app);
    assert_eq!(views(&desk)[0], new);
    commit(&mut desk, &mut app);
    let whole = WindowView {
        destination: Some(Rect::new(-5.0, 6.5, 7.0, 8.0)),
        radii: [0.0, 1.0, 2.5, 3.0],
        ..new
    };
    let part = WindowView {
        source: Some(Rect::new(1.0, 2.0, 3.0, 4.0)),
        ..whole.clone()
    };
    assert_eq!(views(&desk)[0], part);
    app.call(below, "set_source", numbers([-1.0; 4]));
    commit(&mut desk, &mut app);
    assert_eq!(views(&desk)[0], whole);

    app.call(below, "destroy", vec![]);
    desk.roundtrip(&mut app);
    assert_eq!(names(&desk), ["below", "above"]);
    commit(&mut desk, &mut app);
    assert_eq!(names(&desk), ["above"]);
    app.call(above, "destroy", vec![]);
    commit(&mut desk, &mut app);
    assert!(views(&desk).is_empty());
}

#[test]
fn what_a_view_refuses() {
    let mut desk = Desk::new();
    let all = [
        ("set_destination", [0.0, 0.0, 0.0, 5.0], true),
        ("set_destination", [0.0, 0.0, 5.0, 0.0], true),
        ("set_destination", [-1.0; 4], true),
        ("set_source", [0.0, 0.0, 5.0, 0.0], true),
        ("set_source", [0.0, 0.0, -1.0, -1.0], true),
        ("set_source", [-1.0; 4], false),
        ("set_corner_radii", [0.0, 0.0, 0.0, -0.5], true),
        ("set_corner_radii", [0.0; 4], false),
    ];
    for (request, values, wrong) in all {
        let mut app = desk.app();
        let manager = app.global(MANAGER);
        let surface = app.surface();
        let object = view(&mut app, manager, surface, "one");
        app.call(object, request, numbers(values));
        if wrong {
            desk.refuses(&mut app, &format!("{VIEW} error 0"));
        } else {
            desk.roundtrip(&mut app);
        }
    }
}

#[test]
fn the_objects_go_in_any_order() {
    let start = |desk: &mut Desk| {
        let mut app = desk.app();
        let manager = app.global(MANAGER);
        let surface = app.surface();
        let object = view(&mut app, manager, surface, "one");
        app.call(surface, "commit", vec![]);
        desk.roundtrip(&mut app);
        (app, [manager, surface, object])
    };
    for order in orders() {
        let mut desk = Desk::new();
        let (mut app, objects) = start(&mut desk);
        for (i, at) in order.into_iter().enumerate() {
            app.call(objects[at], "destroy", vec![]);
            desk.roundtrip(&mut app);
            if !order[..=i].contains(&2) {
                // Also without its surface this is no error.
                app.call(objects[2], "set_source", numbers([-1.0; 4]));
                desk.roundtrip(&mut app);
            }
        }
        desk.is_as_new();
    }
    let mut desk = Desk::new();
    let (app, _) = start(&mut desk);
    desk.crash(app);
    desk.is_as_new();
}
