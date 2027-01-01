//! `zwlr_foreign_toplevel_management_v1`.

use fussy::client::{A, RawClient};
use poise_types::{OutputId, WindowId};
use poise_wayland::{ClientEvent, ShellEvent, ShownWindow, WindowWish};

use crate::support::{Desk, orders, screen};

const MANAGER: &str = "zwlr_foreign_toplevel_manager_v1";

fn window(title: &str) -> ShownWindow {
    ShownWindow {
        title: title.into(),
        app_id: "app".into(),
        ..ShownWindow::default()
    }
}

/// The handles that `bar` heard of, the oldest first.
fn handles(app: &RawClient, bar: u32) -> Vec<u32> {
    app.of(bar, "toplevel").map(|e| e.word(0)).collect()
}

/// What `handle` heard since the last time, by name.
fn heard(app: &mut RawClient, handle: u32) -> Vec<String> {
    let all = app.events.iter().filter(|e| e.object == handle);
    let names = all.map(|e| e.name.clone()).collect();
    app.events.retain(|e| e.object != handle);
    names
}

#[test]
fn a_bar_hears_what_is_different_and_nothing_else() {
    let mut desk = Desk::new();
    desk.screens(&[screen(1), screen(2)]);
    desk.host.clients.show_in_bars(WindowId(7), window("first"));
    desk.host
        .clients
        .show_in_bars(WindowId(3), window("second"));
    let mut app = desk.app();
    let bar = app.global(MANAGER);
    for at in [0, 1] {
        let name = app.globals["wl_output"][at].0;
        app.bind("wl_output", name, 4);
    }
    desk.roundtrip(&mut app);
    let [one, other] = handles(&app, bar)[..] else {
        panic!("two windows");
    };
    // In the order in which they came, whatever their numbers.
    let title = app.of(one, "title").next().unwrap().text(0);
    assert_eq!(title, "first");
    assert_eq!(heard(&mut app, one), ["title", "app_id", "state", "done"]);
    heard(&mut app, other);

    let mut now = window("first");
    let mut tell = |desk: &mut Desk, app: &mut RawClient, change: fn(&mut ShownWindow)| {
        change(&mut now);
        desk.host.clients.show_in_bars(WindowId(7), now.clone());
        desk.roundtrip(app);
        heard(app, one)
    };
    assert!(tell(&mut desk, &mut app, |_| ()).is_empty());
    let told = tell(&mut desk, &mut app, |w| w.title = "new".into());
    assert_eq!(told, ["title", "done"]);
    let told = tell(&mut desk, &mut app, |w| w.app_id = "new".into());
    assert_eq!(told, ["app_id", "done"]);
    let told = tell(&mut desk, &mut app, |w| w.activated = true);
    assert_eq!(told, ["state", "done"]);
    let told = tell(&mut desk, &mut app, |w| w.screen = Some(OutputId(1)));
    assert_eq!(told, ["output_enter", "done"]);
    let told = tell(&mut desk, &mut app, |w| w.screen = Some(OutputId(2)));
    assert_eq!(told, ["output_leave", "output_enter", "done"]);
    // The app still has the object of a screen that is gone.
    desk.screens(&[screen(1)]);
    let told = tell(&mut desk, &mut app, |w| w.screen = None);
    assert_eq!(told, ["output_leave", "done"]);

    desk.host.clients.hide_from_bars(WindowId(7));
    desk.host.clients.hide_from_bars(WindowId(7));
    desk.roundtrip(&mut app);
    assert_eq!(heard(&mut app, one), ["closed"]);
    assert!(heard(&mut app, other).is_empty());
}

#[test]
fn each_state_is_said_by_its_word() {
    type Set = fn(&mut ShownWindow);
    let states: [(Set, u32); 4] = [
        (|w| w.maximized = true, 0),
        (|w| w.minimized = true, 1),
        (|w| w.activated = true, 2),
        (|w| w.fullscreen = true, 3),
    ];
    for (set, word) in states {
        let mut desk = Desk::new();
        let mut now = window("one");
        set(&mut now);
        desk.host.clients.show_in_bars(WindowId(1), now);
        let mut app = desk.app();
        let bar = app.global(MANAGER);
        desk.roundtrip(&mut app);
        let handle = handles(&app, bar)[0];
        let told = app.of(handle, "state").next().unwrap();
        assert_eq!(told.bytes(0), word.to_ne_bytes());
    }
}

#[test]
fn a_bar_asks_and_the_host_hears_it() {
    let mut desk = Desk::new();
    desk.host.clients.show_in_bars(WindowId(1), window("one"));
    let mut app = desk.app();
    let bar = app.global(MANAGER);
    let seat = app.global("wl_seat");
    let surface = app.surface();
    desk.roundtrip(&mut app);
    let handle = handles(&app, bar)[0];
    let all: [(&str, Vec<A>, Option<WindowWish>); 9] = [
        ("activate", vec![A::O(seat)], Some(WindowWish::Activate)),
        ("close", vec![], Some(WindowWish::Close)),
        (
            "set_fullscreen",
            vec![A::O(0)],
            Some(WindowWish::Fullscreen(true)),
        ),
        (
            "unset_fullscreen",
            vec![],
            Some(WindowWish::Fullscreen(false)),
        ),
        ("set_minimized", vec![], Some(WindowWish::Minimize(true))),
        ("unset_minimized", vec![], Some(WindowWish::Minimize(false))),
        ("set_maximized", vec![], Some(WindowWish::Maximize(true))),
        ("unset_maximized", vec![], Some(WindowWish::Maximize(false))),
        (
            "set_rectangle",
            vec![A::O(surface), A::I(0), A::I(0), A::I(9), A::I(9)],
            None,
        ),
    ];
    for (request, args, wish) in all {
        app.call(handle, request, args);
        desk.roundtrip(&mut app);
        let window = WindowId(1);
        let wished = wish.map(|wish| ClientEvent::Shell(ShellEvent::WindowWished { window, wish }));
        assert_eq!(desk.heard(), Vec::from_iter(wished), "{request}");
    }
    // It may not know yet that the window is gone.
    desk.host.clients.hide_from_bars(WindowId(1));
    app.call(handle, "close", vec![]);
    app.call(handle, "destroy", vec![]);
    desk.roundtrip(&mut app);
    assert_eq!(desk.heard(), []);
}

#[test]
fn who_stopped_hears_of_no_new_window() {
    let mut desk = Desk::new();
    desk.host.clients.show_in_bars(WindowId(1), window("one"));
    let mut app = desk.app();
    let bar = app.global(MANAGER);
    app.call(bar, "stop", vec![]);
    desk.roundtrip(&mut app);
    assert_eq!(app.count(bar, "finished"), 1);
    desk.host.clients.show_in_bars(WindowId(2), window("two"));
    desk.host.clients.show_in_bars(WindowId(1), window("new"));
    desk.roundtrip(&mut app);
    let [handle] = handles(&app, bar)[..] else {
        panic!("one window");
    };
    // Of those that it has it still does.
    assert_eq!(app.count(handle, "title"), 2);
}

#[test]
fn the_objects_go_in_any_order() {
    let start = || {
        let mut desk = Desk::new();
        desk.screens(&[screen(1)]);
        let mut shown = window("one");
        shown.screen = Some(OutputId(1));
        desk.host.clients.show_in_bars(WindowId(1), shown);
        let mut app = desk.app();
        let bar = app.global(MANAGER);
        let output = app.global("wl_output");
        desk.roundtrip(&mut app);
        let handle = handles(&app, bar)[0];
        (desk, app, [bar, output, handle])
    };
    for order in orders() {
        let (mut desk, mut app, objects) = start();
        for at in order {
            let request = ["stop", "release", "destroy"][at];
            app.call(objects[at], request, vec![]);
            desk.roundtrip(&mut app);
            desk.host
                .clients
                .show_in_bars(WindowId(1), window(&format!("without {at}")));
            desk.roundtrip(&mut app);
        }
        desk.host.clients.hide_from_bars(WindowId(1));
        desk.screens(&[]);
        desk.roundtrip(&mut app);
    }
    let (mut desk, app, _) = start();
    desk.crash(app);
    desk.host.clients.show_in_bars(WindowId(1), window("new"));
    desk.host.clients.hide_from_bars(WindowId(1));
}
