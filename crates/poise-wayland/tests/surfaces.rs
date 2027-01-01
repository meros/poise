//! Numbers of surfaces, and an app that does not read.

use fussy::client::A;
use poise_types::SurfaceId;
use poise_wayland::{ClientEvent, ShellEvent};

use crate::support::Desk;

/// The number of the surface that was last named to the host.
fn named(desk: &mut Desk) -> SurfaceId {
    match desk.heard().pop() {
        Some(ClientEvent::Shell(ShellEvent::Activate { surface, .. })) => surface,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_surface_keeps_its_number_and_nobody_gets_it_again() {
    let mut desk = Desk::new();
    let mut seen = Vec::new();
    for _ in 0..3 {
        let mut app = desk.app();
        let manager = app.global("xdg_activation_v1");
        for _ in 0..3 {
            let surface = app.surface();
            let ask = || vec![A::S("word"), A::O(surface)];
            app.call(manager, "activate", ask());
            desk.roundtrip(&mut app);
            let id = named(&mut desk);
            app.call(manager, "activate", ask());
            desk.roundtrip(&mut app);
            assert_eq!(named(&mut desk), id);
            assert!(!seen.contains(&id), "{id} was another surface");
            assert!(desk.host.clients.surfaces.object(id).is_some());
            app.call(surface, "destroy", vec![]);
            desk.roundtrip(&mut app);
            assert!(desk.host.clients.surfaces.object(id).is_none());
            seen.push(id);
        }
        desk.crash(app);
    }
    desk.is_as_new();
}

/// The same is tested of Poise itself, in `client_disconnect.rs` of the harness.
#[test]
fn an_app_that_reads_late_is_kept() {
    const TOKENS: usize = 20_000;
    let mut desk = Desk::new();
    let mut app = desk.app();
    let manager = app.global("xdg_activation_v1");
    let mut last = 0;
    for _ in 0..TOKENS {
        last = app.call(manager, "get_activation_token", vec![]);
        app.call(last, "commit", vec![]);
        app.flush();
        desk.serve();
    }
    assert_eq!(app.count(last, "done"), 0, "it has read");
    desk.roundtrip(&mut app);
    assert_eq!(app.count(last, "done"), 1);
    assert_eq!(desk.heard().len(), TOKENS);
}
