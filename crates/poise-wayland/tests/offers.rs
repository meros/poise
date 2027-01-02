//! What the host offers: no more than it says, and each protocol without the others.

use std::collections::BTreeMap;

use fussy::client::{A, RawClient};
use poise_wayland::{ClientEvent, DragEvent, DragPlace, LockEvent, Offer, SurfaceEvent};
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use wayland_server::backend::protocol::{AllowNull, ArgumentType, Interface};

use crate::support::{Desk, head, screen};
use crate::windows::window;

/// What the host of these tests offers of its own.
const OF_THE_HOST: [&str; 4] = ["wl_compositor", "wl_output", "wl_shm", "wl_subcompositor"];

fn name(offer: Offer) -> &'static str {
    poise_wayland::globals()[Offer::ALL.iter().position(|o| *o == offer).unwrap()].name
}

#[test]
fn an_ordinary_window_needs_no_more_than_the_shell() {
    let mut desk = Desk::offering(&[Offer::XdgWmBase]);
    desk.screens(&[screen(1)]);
    let mut app = desk.app();
    let seen: Vec<_> = app.globals.keys().map(String::as_str).collect();
    let mut expected = OF_THE_HOST.to_vec();
    expected.push("xdg_wm_base");
    assert_eq!(seen, expected);

    let w = window(&mut desk, &mut app);
    w.commit(&mut desk, &mut app);
    desk.host.clients.configure_toplevel(w.id);
    desk.roundtrip(&mut app);
    app.draw(w.surface, 100, 50, 0xffff_ffff);
    // What the host says to all finds nobody, and harms nobody.
    desk.host.clients.set_heads(vec![head(1)]);
    desk.screens(&[screen(2)]);
    desk.roundtrip(&mut app);
    app.call(w.object, "destroy", vec![]);
    app.call(w.xdg, "destroy", vec![]);
    app.call(w.surface, "destroy", vec![]);
    desk.roundtrip(&mut app);
    assert_eq!(app.error, None);
}

/// The order in which apps see them does not hang on that of the list, and none comes twice.
#[test]
fn apps_see_the_offers_by_name() {
    let mut twice = Offer::ALL.to_vec();
    twice.extend(Offer::ALL.iter().rev());
    let mut desk = Desk::offering(&twice);
    let app = desk.app();
    let all = app.globals.iter().flat_map(|(name, all)| {
        let ours = !OF_THE_HOST.contains(&name.as_str());
        all.iter().filter(move |_| ours).map(move |g| (g.0, name))
    });
    let seen: BTreeMap<u32, &String> = all.collect();
    let seen: Vec<_> = seen.into_values().collect();
    let mut sorted: Vec<_> = Offer::ALL.iter().map(|o| name(*o)).collect();
    sorted.sort_unstable();
    assert_eq!(seen, sorted);
}

/// Every interface that an app can reach, by its name.
type Known = BTreeMap<&'static str, &'static Interface>;

fn known() -> Known {
    let mut known = Known::new();
    let mut todo = poise_wayland::globals();
    while let Some(i) = todo.pop() {
        if known.insert(i.name, i).is_none() {
            let all = i.requests.iter().chain(i.events);
            todo.extend(all.filter_map(|m| m.child_interface));
        }
    }
    known
}

/// Numbers that pick one request and what is in it.
type Pick = [u32; 8];

/// Say something that is well formed, and may make no sense.
fn say(app: &mut RawClient, known: &Known, pick: Pick) {
    let live = app.live();
    let of = |name: &str| -> Vec<u32> {
        let ids = live.iter().filter(|(_, (i, _))| i.name == name);
        ids.map(|(id, _)| *id).collect()
    };
    let at = |list: &[u32], n: u32| list[n as usize % list.len()];
    let speak = live.iter().filter(|(_, (i, _))| {
        // The seat of these tests makes pointers and nothing else.
        known.contains_key(&*i.name) && !["wl_seat", "wl_pointer"].contains(&&*i.name)
    });
    let speak: Vec<u32> = speak.map(|(id, _)| *id).collect();
    let object = at(&speak, pick[0]);
    let (interface, version) = &live[&object];
    let interface = known[&*interface.name];
    let may: Vec<_> = interface
        .requests
        .iter()
        .filter(|m| m.since <= *version)
        .collect();
    if may.is_empty() {
        return;
    }
    let request = may[pick[1] as usize % may.len()];
    let mut takes = request.arg_interfaces.iter();
    let mut args = Vec::new();
    for (n, arg) in request.signature.iter().enumerate() {
        let pick = pick[2 + n % 6].wrapping_add(n as u32);
        args.push(match arg {
            ArgumentType::NewId => continue,
            ArgumentType::Int | ArgumentType::Uint | ArgumentType::Fixed => {
                const WORDS: [i32; 12] = [0, 1, 2, 3, 4, 8, 100, 1000, -1, 256, i32::MIN, i32::MAX];
                A::I(WORDS[pick as usize % WORDS.len()])
            }
            ArgumentType::Str(_) => A::S(["", "text/plain", "a"][pick as usize % 3]),
            ArgumentType::Array => A::Bytes(vec![0xff; pick as usize % 9]),
            ArgumentType::Fd => {
                let file = tempfile::tempfile().unwrap();
                file.set_len(u64::from(pick % 3) * 12).unwrap();
                A::Fd(file.into())
            }
            ArgumentType::Object(none) => {
                let there = of(takes.next().unwrap().name);
                let none = matches!(none, AllowNull::Yes);
                if there.is_empty() || none && pick % 4 == 0 {
                    if !none {
                        return;
                    }
                    A::O(0)
                } else {
                    A::O(at(&there, pick))
                }
            }
        });
    }
    app.call(object, request.name, args);
}

/// An app that has everything that is offered bound, two surfaces and a window.
fn busy_app(desk: &mut Desk) -> RawClient {
    let mut app = desk.app();
    app.strict = false;
    for global in app.globals.clone().into_keys() {
        app.global(&global);
    }
    if app.globals.contains_key("wl_seat") {
        let seat = app.global("wl_seat");
        app.call(seat, "get_pointer", vec![]);
    }
    app.surface();
    app.surface();
    window(desk, &mut app);
    app
}

/// What a host does when it is asked.
fn answer(desk: &mut Desk) {
    for event in desk.heard() {
        let clients = &mut desk.host.clients;
        match event {
            ClientEvent::Surface(SurfaceEvent::ColorsAsked { image, .. }) => {
                clients.prefer_colors(image, screen(1).colors);
            }
            ClientEvent::Lock(LockEvent::Asked { .. }) => clients.screens_covered(),
            ClientEvent::Drag(DragEvent::Asked { icon: Some(_), .. }) => clients.refuse_drag(),
            ClientEvent::Drag(DragEvent::Asked { .. }) => {
                let at = (10.0, 10.0);
                let over = clients
                    .surfaces
                    .ids()
                    .next()
                    .map(|surface| (surface, (0.0, 0.0)));
                clients.begin_drag();
                clients.drag_to(DragPlace { at, over }, 1);
                clients.drop_drag();
            }
            _ => {}
        }
    }
}

/// Apps say anything to a host that offers `offer` and windows. Each hears an answer or an error, and
/// nothing is kept of it when it is gone.
fn anything_goes(offer: Offer, known: &Known) {
    let config = Config {
        cases: 12,
        failure_persistence: None,
        ..Config::default()
    };
    let picks = prop::collection::vec(any::<Pick>(), 1..60);
    let run = TestRunner::new(config).run(&picks, |picks| {
        let mut desk = Desk::offering(&[offer, Offer::XdgWmBase]);
        desk.seat();
        desk.screens(&[screen(1), screen(2)]);
        desk.host.clients.set_heads(vec![head(1)]);
        let before = desk.state();
        let mut app = busy_app(&mut desk);
        for pick in picks {
            say(&mut app, known, pick);
            let goes_on = desk.try_roundtrip(&mut app);
            answer(&mut desk);
            if !goes_on {
                assert!(app.error.is_some(), "disconnected without a word");
                desk.crash(app);
                desk.heard();
                app = busy_app(&mut desk);
            }
        }
        desk.crash(app);
        // A session stays locked when its lock is gone.
        if offer != Offer::ExtSessionLockManagerV1 {
            assert_eq!(desk.state(), before);
        }
        Ok(())
    });
    if let Err(why) = run {
        panic!("{offer:?}: {why}");
    }
}

/// One of four parts of the offers, so that they run beside each other.
fn part(n: usize) {
    let known = known();
    for offer in Offer::ALL.iter().skip(n).step_by(4) {
        anything_goes(*offer, &known);
    }
}

#[test]
fn each_alone_takes_anything_1() {
    part(0);
}

#[test]
fn each_alone_takes_anything_2() {
    part(1);
}

#[test]
fn each_alone_takes_anything_3() {
    part(2);
}

#[test]
fn each_alone_takes_anything_4() {
    part(3);
}
