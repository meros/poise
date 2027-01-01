//! `xdg_activation_v1`. What a token is worth is Poise's to say, and tested in `activation.rs` of
//! the harness.

use fussy::client::{A, RawClient};
use poise_wayland::{ClientEvent, Serial, ShellEvent, Token};

use crate::support::Desk;

const TOKEN_IS_USED: &str = "xdg_activation_token_v1 error 0";

fn new_token(app: &mut RawClient) -> u32 {
    let manager = app.global("xdg_activation_v1");
    app.call(manager, "get_activation_token", vec![])
}

/// The one token that was made, and the serial that came with it.
#[track_caller]
fn made(desk: &mut Desk) -> (Token, Option<Serial>) {
    let heard = desk.heard();
    match <[_; 1]>::try_from(heard) {
        Ok([ClientEvent::Shell(ShellEvent::TokenMade { token, serial, .. })]) => (token, serial),
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_app_and_the_host_hear_the_same_word_once() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let (first, second) = (new_token(&mut app), new_token(&mut app));
    desk.roundtrip(&mut app);
    assert_eq!(desk.heard(), [], "nothing is made before the commit");
    let mut words = Vec::new();
    for token in [second, first] {
        app.call(token, "commit", vec![]);
        desk.roundtrip(&mut app);
        let (word, serial) = made(&mut desk);
        assert_eq!(serial, None);
        assert_eq!(app.count(token, "done"), 1);
        assert_eq!(app.expect(token, "done").text(0), word.as_str());
        words.push(word);
    }
    assert_ne!(words[0], words[1]);
}

#[test]
fn what_the_user_did_comes_with_the_token() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let seat = app.global("wl_seat");
    let surface = app.surface();
    // The last one counts, and 0 is none.
    for (serials, expected) in [
        (&[7][..], Serial::new(7)),
        (&[7, 8], Serial::new(8)),
        (&[7, 0], None),
        (&[u32::MAX], Serial::new(u32::MAX)),
    ] {
        let token = new_token(&mut app);
        for serial in serials {
            app.call(token, "set_serial", vec![A::U(*serial), A::O(seat)]);
        }
        app.call(token, "set_app_id", vec![A::S("app")]);
        app.call(token, "set_surface", vec![A::O(surface)]);
        app.call(token, "commit", vec![]);
        desk.roundtrip(&mut app);
        assert_eq!(made(&mut desk).1, expected, "{serials:?}");
    }
}

#[test]
fn an_object_makes_one_token() {
    let mut desk = Desk::new();
    for request in ["set_serial", "set_app_id", "set_surface", "commit"] {
        let mut app = desk.app();
        let seat = app.global("wl_seat");
        let surface = app.surface();
        let token = new_token(&mut app);
        app.call(token, "commit", vec![]);
        let args = match request {
            "set_serial" => vec![A::U(1), A::O(seat)],
            "set_app_id" => vec![A::S("app")],
            "set_surface" => vec![A::O(surface)],
            _ => vec![],
        };
        app.call(token, request, args);
        desk.refuses(&mut app, TOKEN_IS_USED);
        made(&mut desk);
    }
    desk.is_as_new();
}

/// The objects go in each order, before and after the commit.
#[test]
fn nothing_is_left_of_a_token() {
    for (commits, order) in [
        (false, ["token", "manager"]),
        (false, ["manager", "token"]),
        (true, ["token", "manager"]),
        (true, ["manager", "token"]),
    ] {
        let mut desk = Desk::new();
        let mut app = desk.app();
        let manager = app.global("xdg_activation_v1");
        let token = new_token(&mut app);
        if commits {
            app.call(token, "commit", vec![]);
        }
        for which in order {
            let object = if which == "token" { token } else { manager };
            app.call(object, "destroy", vec![]);
            desk.roundtrip(&mut app);
        }
        assert_eq!(desk.heard().len(), usize::from(commits));
        desk.is_as_new();
    }
}

#[test]
fn a_token_can_be_made_without_the_manager() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let manager = app.global("xdg_activation_v1");
    let token = new_token(&mut app);
    app.call(manager, "destroy", vec![]);
    app.call(token, "commit", vec![]);
    desk.roundtrip(&mut app);
    made(&mut desk);
}

#[test]
fn nothing_is_left_of_an_app_that_crashes() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let mut other = desk.app();
    let seat = app.global("wl_seat");
    let half = new_token(&mut app);
    app.call(half, "set_serial", vec![A::U(5), A::O(seat)]);
    desk.roundtrip(&mut app);
    desk.crash(app);
    assert_eq!(desk.heard(), []);
    desk.is_as_new();
    desk.roundtrip(&mut other);
}

/// Used twice, by another app, or made up: the word goes to the host as it is.
#[test]
fn each_request_to_come_forward_is_told() {
    let mut desk = Desk::new();
    let (mut chat, mut browser) = (desk.app(), desk.app());
    let token = new_token(&mut chat);
    chat.call(token, "commit", vec![]);
    desk.roundtrip(&mut chat);
    let word = made(&mut desk).0;
    let manager = browser.global("xdg_activation_v1");
    let (one, two) = (browser.surface(), browser.surface());
    for (word, surface) in [(word.as_str(), one), (word.as_str(), two), ("", one)] {
        browser.call(manager, "activate", vec![A::S(word), A::O(surface)]);
    }
    desk.roundtrip(&mut browser);
    let asked: Vec<_> = (desk.heard().into_iter())
        .map(|event| match event {
            ClientEvent::Shell(ShellEvent::Activate { surface, token }) => (surface, token),
            other => panic!("{other:?}"),
        })
        .collect();
    let [(first, used), (second, again), (third, empty)] = &asked[..] else {
        panic!("{asked:?}");
    };
    assert_eq!([used, again], [&word, &word]);
    assert_eq!(empty.as_str(), "");
    assert_eq!(first, third);
    assert_ne!(first, second);
}

/// A token that is made and used in one go is heard of in that order.
#[test]
fn requests_are_told_in_their_order() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let manager = app.global("xdg_activation_v1");
    let surface = app.surface();
    let token = new_token(&mut app);
    app.call(manager, "activate", vec![A::S("a"), A::O(surface)]);
    app.call(token, "commit", vec![]);
    app.call(manager, "activate", vec![A::S("b"), A::O(surface)]);
    desk.roundtrip(&mut app);
    let heard = desk.heard();
    assert!(
        matches!(
            &heard[..],
            [
                ClientEvent::Shell(ShellEvent::Activate { token: a, .. }),
                ClientEvent::Shell(ShellEvent::TokenMade { .. }),
                ClientEvent::Shell(ShellEvent::Activate { token: b, .. }),
            ] if a.as_str() == "a" && b.as_str() == "b"
        ),
        "{heard:?}"
    );
}
