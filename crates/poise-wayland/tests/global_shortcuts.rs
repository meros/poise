//! `poise_global_shortcuts_v1`.

use fussy::client::{A, RawClient};
use poise_types::{ShortcutId, ShortcutNews, ShortcutSession, ShortcutState};
use poise_wayland::{ClientEvent, ShellEvent};

use crate::support::{Desk, orders};

const MANAGER: &str = "poise_global_shortcuts_manager_v1";
const SESSION: &str = "poise_global_shortcuts_session_v1";

fn session(app: &mut RawClient) -> u32 {
    let manager = app.global(MANAGER);
    app.call(manager, "create_session", vec![A::S("chat")])
}

fn add(app: &mut RawClient, session: u32, name: &str) -> u32 {
    let what = [name, "What it does", "F9"].map(A::S);
    app.call(session, "add_shortcut", what.into())
}

/// The session that the host was asked for, and its shortcuts with their names.
#[track_caller]
fn asked(desk: &mut Desk) -> (ShortcutSession, Vec<(ShortcutId, String)>) {
    match &desk.heard()[..] {
        [
            ClientEvent::Shell(ShellEvent::ShortcutsAsked {
                session,
                app,
                shortcuts,
            }),
        ] => {
            assert_eq!(app, "chat");
            let all = shortcuts.iter().map(|s| (s.id, s.name.clone()));
            (*session, all.collect())
        }
        other => panic!("{other:?}"),
    }
}

/// What `object` heard, by name.
fn told(app: &RawClient, object: u32) -> Vec<&str> {
    let all = app.events.iter().filter(|e| e.object == object);
    all.map(|e| e.name.as_str()).collect()
}

#[test]
fn a_session_from_the_first_question_to_the_last_answer() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let object = session(&mut app);
    let talk = add(&mut app, object, "talk");
    let mute = add(&mut app, object, "mute");
    desk.roundtrip(&mut app);
    assert_eq!(desk.heard(), [], "nothing is asked before it is bound");
    app.call(object, "bind", vec![]);
    desk.roundtrip(&mut app);
    let (session, shortcuts) = asked(&mut desk);
    let [(first, _), (second, _)] = shortcuts[..] else {
        panic!("{shortcuts:?}");
    };
    assert_eq!(shortcuts[0].1, "talk");
    assert_eq!(shortcuts[1].1, "mute");

    let states = [
        (ShortcutState::Active, 0),
        (ShortcutState::NoKeys, 1),
        (ShortcutState::Taken, 2),
    ];
    for (state, word) in states {
        let news = ShortcutNews::Keys {
            shortcut: second,
            text: "F9".into(),
            state,
        };
        desk.host.clients.tell_shortcuts(news, 0);
        desk.roundtrip(&mut app);
        let last = app.of(mute, "keys").last().unwrap();
        assert_eq!((last.text(0), last.word(1)), ("F9".into(), word));
    }
    let clients = &mut desk.host.clients;
    clients.tell_shortcuts(ShortcutNews::Allowed(session), 0);
    // The protocol's clock starts again after 49 days.
    clients.tell_shortcuts(ShortcutNews::Pressed(first), (1 << 32) + 7);
    clients.tell_shortcuts(ShortcutNews::Released(first), (1 << 32) + 9);
    clients.tell_shortcuts(ShortcutNews::Closed(session), 0);
    desk.roundtrip(&mut app);
    assert_eq!(told(&app, talk), ["pressed", "released"]);
    assert_eq!(app.of(talk, "pressed").next().unwrap().word(0), 7);
    assert_eq!(app.of(talk, "released").next().unwrap().word(0), 9);
    assert_eq!(told(&app, object), ["allowed", "closed"]);

    // The host has said itself that it is over.
    app.call(object, "destroy", vec![]);
    desk.roundtrip(&mut app);
    assert_eq!(desk.heard(), []);
}

#[test]
fn what_a_session_refuses() {
    let error = |n: u32| format!("{SESSION} error {n}");
    let (bound, twice, many) = (error(0), error(1), error(2));
    let mut desk = Desk::new();
    let start = |desk: &mut Desk| {
        let mut app = desk.app();
        let object = session(&mut app);
        (app, object)
    };

    let (mut app, object) = start(&mut desk);
    add(&mut app, object, "talk");
    add(&mut app, object, "talk");
    desk.refuses(&mut app, &twice);

    let (mut app, object) = start(&mut desk);
    for n in 0..64 {
        add(&mut app, object, &n.to_string());
    }
    desk.roundtrip(&mut app);
    // That it is one too many goes before that the name is there.
    add(&mut app, object, "1");
    desk.refuses(&mut app, &many);
    assert_eq!(desk.heard(), [], "nobody was asked");

    for closed in [false, true] {
        for late in ["bind", "add_shortcut"] {
            let (mut app, object) = start(&mut desk);
            app.call(object, "bind", vec![]);
            desk.roundtrip(&mut app);
            let (session, _) = asked(&mut desk);
            if closed {
                let closed = ShortcutNews::Closed(session);
                desk.host.clients.tell_shortcuts(closed, 0);
            }
            match late {
                "bind" => app.call(object, late, vec![]),
                _ => add(&mut app, object, "late"),
            };
            desk.refuses(&mut app, &bound);
            let gone = ClientEvent::Shell(ShellEvent::ShortcutsGone { session });
            let told = (!closed).then_some(gone);
            assert_eq!(desk.heard(), Vec::from_iter(told));
        }
    }
    desk.is_as_new();
}

#[test]
fn the_objects_go_in_any_order() {
    let start = |desk: &mut Desk| {
        let mut app = desk.app();
        let manager = app.global(MANAGER);
        let object = app.call(manager, "create_session", vec![A::S("chat")]);
        let talk = add(&mut app, object, "talk");
        app.call(object, "bind", vec![]);
        desk.roundtrip(&mut app);
        let (session, shortcuts) = asked(desk);
        (app, [manager, object, talk], session, shortcuts[0].0)
    };
    let mut desk = Desk::new();
    for order in orders() {
        let (mut app, objects, session, shortcut) = start(&mut desk);
        for at in order {
            app.call(objects[at], "destroy", vec![]);
            desk.roundtrip(&mut app);
            let gone = ClientEvent::Shell(ShellEvent::ShortcutsGone { session });
            let told = (at == 1).then_some(gone);
            assert_eq!(desk.heard(), Vec::from_iter(told));
            // The host can be late.
            let clients = &mut desk.host.clients;
            clients.tell_shortcuts(ShortcutNews::Pressed(shortcut), 0);
            clients.tell_shortcuts(ShortcutNews::Allowed(session), 0);
            desk.roundtrip(&mut app);
        }
        desk.is_as_new();
    }
    let (app, _, session, _) = start(&mut desk);
    desk.crash(app);
    let gone = ClientEvent::Shell(ShellEvent::ShortcutsGone { session });
    assert_eq!(desk.heard(), [gone]);
    desk.is_as_new();
}
