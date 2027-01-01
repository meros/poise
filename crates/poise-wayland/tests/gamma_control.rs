//! `zwlr_gamma_control_manager_v1`.

use std::io::Write;
use std::os::fd::OwnedFd;

use fussy::client::{A, RawClient};
use poise_types::OutputId;
use poise_wayland::ScreenEvent;

use crate::support::{Desk, head, orders, screen};

/// A desk with a screen that has ramps of 4 entries.
fn desk() -> Desk {
    let mut desk = Desk::new();
    desk.screens(&[screen(1)]);
    desk.host.clients.set_heads(vec![head(1)]);
    desk
}

fn control(app: &mut RawClient) -> u32 {
    let name = app.globals["wl_output"][0].0;
    let screen = app.bind("wl_output", name, 4);
    let manager = app.global("zwlr_gamma_control_manager_v1");
    app.call(manager, "get_gamma_control", vec![A::O(screen)])
}

fn set(app: &mut RawClient, control: u32, entries: &[u16]) {
    let mut file = tempfile::tempfile().unwrap();
    for entry in entries {
        file.write_all(&entry.to_ne_bytes()).unwrap();
    }
    app.call(control, "set_gamma", vec![A::Fd(file.into())]);
}

fn gamma(table: Option<&[u16]>) -> poise_wayland::ClientEvent {
    let (screen, table) = (OutputId(1), table.map(Vec::from));
    ScreenEvent::Gamma { screen, table }.into()
}

const TABLE: [u16; 12] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 65_535];

#[test]
fn one_app_sets_the_ramps_until_it_goes() {
    let mut desk = desk();
    let (mut app, mut other) = (desk.app(), desk.app());
    let first = control(&mut app);
    desk.roundtrip(&mut app);
    let size = app.events.iter().find(|e| e.object == first).unwrap();
    assert_eq!((&*size.name, size.word(0)), ("gamma_size", 4));
    set(&mut app, first, &TABLE);
    desk.roundtrip(&mut app);
    assert_eq!(desk.heard(), [gamma(Some(&TABLE))]);

    // A second one fails, and its table counts for nothing.
    let second = control(&mut other);
    set(&mut other, second, &TABLE);
    desk.roundtrip(&mut other);
    assert_eq!(other.count(second, "failed"), 1);
    other.call(second, "destroy", vec![]);
    desk.roundtrip(&mut other);
    assert_eq!(desk.heard(), []);

    app.call(first, "destroy", vec![]);
    desk.roundtrip(&mut app);
    assert_eq!(desk.heard(), [gamma(None)]);
    let third = control(&mut other);
    desk.roundtrip(&mut other);
    assert_eq!(other.count(third, "gamma_size"), 1);
    desk.crash(other);
    assert_eq!(desk.heard(), [gamma(None)]);
}

#[test]
fn a_table_has_just_the_right_length() {
    let mut desk = desk();
    for length in [0, 11] {
        let mut app = desk.app();
        let control = control(&mut app);
        set(&mut app, control, &TABLE[..length]);
        desk.refuses(&mut app, "zwlr_gamma_control_v1 error 1");
    }
    // What is no file at all.
    let mut app = desk.app();
    let object = control(&mut app);
    let (pipe, _other) = std::io::pipe().unwrap();
    app.call(object, "set_gamma", vec![A::Fd(OwnedFd::from(pipe))]);
    desk.refuses(&mut app, "zwlr_gamma_control_v1 error 1");
    assert_eq!(desk.heard(), [gamma(None), gamma(None), gamma(None)]);
}

#[test]
fn it_fails_where_there_is_nothing_to_set() {
    let mut desk = desk();
    let mut no_ramps = head(1);
    no_ramps.gamma_size = 0;
    desk.host.clients.set_heads(vec![no_ramps]);
    let mut app = desk.app();
    let object = control(&mut app);
    desk.roundtrip(&mut app);
    assert_eq!(app.count(object, "failed"), 1);
}

#[test]
fn who_failed_does_nothing_more() {
    for unplug in [false, true] {
        let mut desk = desk();
        let mut app = desk.app();
        let object = control(&mut app);
        desk.roundtrip(&mut app);
        assert!(desk.host.clients.has_gamma_control(OutputId(1)));
        if unplug {
            desk.screens(&[]);
        } else {
            desk.host.clients.gamma_failed(OutputId(1));
        }
        assert!(!desk.host.clients.has_gamma_control(OutputId(1)));
        desk.roundtrip(&mut app);
        assert_eq!(app.count(object, "failed"), 1);
        set(&mut app, object, &TABLE);
        app.call(object, "destroy", vec![]);
        desk.roundtrip(&mut app);
        assert_eq!(desk.heard(), [], "unplugged: {unplug}");
    }
}

#[test]
fn the_objects_go_in_any_order() {
    for order in orders() {
        let mut desk = desk();
        let mut app = desk.app();
        let object = control(&mut app);
        let manager = app.global("zwlr_gamma_control_manager_v1");
        desk.roundtrip(&mut app);
        for what in order {
            match what {
                0 => drop(app.call(object, "destroy", vec![])),
                1 => drop(app.call(manager, "destroy", vec![])),
                _ => desk.screens(&[]),
            }
            desk.roundtrip(&mut app);
        }
        let unplugged_first =
            order.iter().position(|o| *o == 2) < order.iter().position(|o| *o == 0);
        assert_eq!(
            desk.heard().len(),
            usize::from(!unplugged_first),
            "{order:?}"
        );
    }
}
