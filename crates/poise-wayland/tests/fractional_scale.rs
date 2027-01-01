//! `wp_fractional_scale_v1`. Which scale is right is Poise's to say: `per_output_scale.rs` of the
//! harness.

use fussy::client::{A, RawClient};
use poise_types::SurfaceId;
use poise_wayland::{ClientEvent, SurfaceEvent};

use crate::support::{Desk, orders};

const TAKEN: &str = "wp_fractional_scale_manager_v1 error 0";

/// An object for `surface`, and the surface's number as the host hears it.
fn ask(desk: &mut Desk, app: &mut RawClient, surface: u32) -> (u32, SurfaceId) {
    let manager = app.global("wp_fractional_scale_manager_v1");
    let object = app.call(manager, "get_fractional_scale", vec![A::O(surface)]);
    desk.roundtrip(app);
    match desk.heard()[..] {
        [ClientEvent::Surface(SurfaceEvent::ScaleAsked { surface })] => (object, surface),
        ref other => panic!("{other:?}"),
    }
}

/// All that `object` was told.
fn told(app: &RawClient, object: u32) -> Vec<u32> {
    let all = app.of(object, "preferred_scale");
    all.map(|e| e.word(0)).collect()
}

#[test]
fn each_new_scale_is_told_once() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let surface = app.surface();
    let (object, id) = ask(&mut desk, &mut app, surface);
    assert_eq!(told(&app, object), [0; 0], "nobody said one yet");
    // The last is the same in steps of 1/120.
    for scale in [1.0, 1.5, 1.5, 1.25, 1.2501] {
        desk.host.clients.set_scale(id, scale);
    }
    desk.roundtrip(&mut app);
    assert_eq!(told(&app, object), [120, 180, 150]);
}

#[test]
fn who_asks_late_hears_what_was_said_last() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let (one, other) = (app.surface(), app.surface());
    let (object, id) = ask(&mut desk, &mut app, one);
    desk.host.clients.set_scale(id, 2.0);
    app.call(object, "destroy", vec![]);
    desk.roundtrip(&mut app);
    desk.host.clients.set_scale(id, 1.5);
    let (again, same) = ask(&mut desk, &mut app, one);
    assert_eq!((told(&app, again), same), (vec![180], id));
    let (object, _) = ask(&mut desk, &mut app, other);
    assert_eq!(told(&app, object), [0; 0], "a surface has its own");
}

#[test]
fn a_surface_has_one_at_a_time() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let surface = app.surface();
    ask(&mut desk, &mut app, surface);
    let manager = app.global("wp_fractional_scale_manager_v1");
    app.call(manager, "get_fractional_scale", vec![A::O(surface)]);
    desk.refuses(&mut app, TAKEN);
    assert_eq!(desk.heard(), []);
    desk.is_as_new();
}

/// The rule for all commands: for a surface that is gone they do nothing.
#[test]
fn a_surface_that_is_gone_has_no_scale() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let surface = app.surface();
    let (object, id) = ask(&mut desk, &mut app, surface);
    app.call(surface, "destroy", vec![]);
    desk.roundtrip(&mut app);
    let next = app.surface();
    let (other, _) = ask(&mut desk, &mut app, next);
    desk.host.clients.set_scale(id, 2.0);
    desk.roundtrip(&mut app);
    assert_eq!(told(&app, object), [0; 0]);
    assert_eq!(told(&app, other), [0; 0], "it went to another surface");
    app.call(next, "destroy", vec![]);
    desk.roundtrip(&mut app);
    desk.host.clients.set_scale(id, 3.0);
    desk.is_as_new();
}

#[test]
fn the_objects_go_in_any_order() {
    let mut desk = Desk::new();
    for order in orders() {
        let mut app = desk.app();
        let surface = app.surface();
        let (object, id) = ask(&mut desk, &mut app, surface);
        let manager = app.global("wp_fractional_scale_manager_v1");
        for at in order {
            app.call([manager, surface, object][at], "destroy", vec![]);
            desk.roundtrip(&mut app);
            desk.host.clients.set_scale(id, at as f64 + 1.0);
        }
        desk.roundtrip(&mut app);
        desk.is_as_new();
    }
    let mut app = desk.app();
    let surface = app.surface();
    let (_, id) = ask(&mut desk, &mut app, surface);
    desk.crash(app);
    desk.host.clients.set_scale(id, 2.0);
    desk.is_as_new();
}
