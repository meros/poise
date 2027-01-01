//! `ext_foreign_toplevel_list_v1`.

use fussy::client::RawClient;
use poise_types::WindowId;

use crate::support::Desk;

const LIST: &str = "ext_foreign_toplevel_list_v1";

/// What was said of each window in turn: `title=One`, `done`.
fn told(app: &RawClient, list: u32) -> Vec<String> {
    let handles: Vec<u32> = app.of(list, "toplevel").map(|e| e.word(0)).collect();
    let of_windows = app.events.iter().filter(|e| handles.contains(&e.object));
    let said = of_windows.map(|e| match &*e.name {
        name @ ("identifier" | "title" | "app_id") => format!("{name}={}", e.text(0)),
        name => name.to_string(),
    });
    said.collect()
}

#[test]
fn a_panel_hears_of_every_window_from_first_to_last() {
    let mut desk = Desk::new();
    let clients = &mut desk.host.clients;
    clients.list_window(WindowId(1), "w-1".into(), "One", "a");
    let mut app = desk.app();
    let list = app.global(LIST);
    desk.roundtrip(&mut app);
    let first = ["identifier=w-1", "title=One", "app_id=a", "done"];
    assert_eq!(told(&app, list), first);

    let clients = &mut desk.host.clients;
    clients.list_window(WindowId(2), "w-2".into(), "Two", "b");
    assert!(!clients.name_window(WindowId(1), Some("One"), None));
    assert!(clients.name_window(WindowId(1), Some("Uno"), Some("a")));
    assert!(clients.name_window(WindowId(1), None, Some("c")));
    assert!(!clients.name_window(WindowId(9), Some("None"), None));
    clients.unlist_window(WindowId(1));
    clients.unlist_window(WindowId(1));
    desk.roundtrip(&mut app);
    let then = [
        "identifier=w-2",
        "title=Two",
        "app_id=b",
        "done",
        "title=Uno",
        "done",
        "app_id=c",
        "done",
        "closed",
    ];
    assert_eq!(told(&app, list)[4..], then);
    assert!(desk.heard().is_empty());
}

#[test]
fn a_list_that_stops_hears_of_no_new_window() {
    let mut desk = Desk::new();
    let clients = &mut desk.host.clients;
    clients.list_window(WindowId(1), "w-1".into(), "One", "a");
    let mut app = desk.app();
    let list = app.global(LIST);
    app.call(list, "stop", vec![]);
    app.call(list, "stop", vec![]);
    desk.roundtrip(&mut app);
    assert_eq!(app.count(list, "finished"), 1);
    let clients = &mut desk.host.clients;
    clients.list_window(WindowId(2), "w-2".into(), "Two", "b");
    clients.name_window(WindowId(1), Some("Uno"), None);
    desk.roundtrip(&mut app);
    assert_eq!(app.count(list, "toplevel"), 1);
    // It still hears of those that it knows.
    assert!(told(&app, list).contains(&"title=Uno".to_owned()));
}

#[test]
fn nothing_is_left_of_a_panel_that_is_gone() {
    let mut desk = Desk::new();
    let open = |desk: &mut Desk| {
        let clients = &mut desk.host.clients;
        clients.list_window(WindowId(1), "w-1".into(), "One", "a");
    };
    open(&mut desk);
    let mut app = desk.app();
    let list = app.global(LIST);
    desk.roundtrip(&mut app);
    let handle = app.of(list, "toplevel").next().expect("a window").word(0);
    app.call(handle, "destroy", vec![]);
    app.call(list, "destroy", vec![]);
    desk.roundtrip(&mut app);
    desk.host
        .clients
        .name_window(WindowId(1), Some("One"), None);
    app.bind(LIST, app.globals[LIST][0].0, 1);
    desk.roundtrip(&mut app);
    desk.crash(app);
    desk.host.clients.unlist_window(WindowId(1));
    desk.is_as_new();

    // A handle that outlives its window.
    open(&mut desk);
    let mut app = desk.app();
    let list = app.global(LIST);
    desk.roundtrip(&mut app);
    let handle = app.of(list, "toplevel").next().expect("a window").word(0);
    desk.host.clients.unlist_window(WindowId(1));
    app.call(handle, "destroy", vec![]);
    desk.roundtrip(&mut app);
}
