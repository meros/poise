//! `zwp_idle_inhibit_manager_v1`. Which of them count is Poise's to say: `idle_inhibit.rs` of the
//! harness.

use fussy::client::{A, RawClient};
use poise_types::SurfaceId;
use poise_wayland::{ClientEvent, SurfaceEvent};

use crate::support::{Desk, orders};

const CHANGED: ClientEvent = ClientEvent::Surface(SurfaceEvent::InhibitorsChanged);

fn inhibit(app: &mut RawClient, surface: u32) -> u32 {
    let manager = app.global("zwp_idle_inhibit_manager_v1");
    app.call(manager, "create_inhibitor", vec![A::O(surface)])
}

fn awake(desk: &Desk) -> Vec<SurfaceId> {
    let mut all: Vec<_> = desk.host.clients.idle_inhibitors().collect();
    all.sort_unstable();
    all
}

#[test]
fn a_surface_with_two_stays_until_both_are_gone() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let (one, other) = (app.surface(), app.surface());
    let first = inhibit(&mut app, one);
    desk.roundtrip(&mut app);
    assert_eq!(desk.heard(), [CHANGED]);
    let id = desk.only_surface();
    let second = inhibit(&mut app, one);
    let third = inhibit(&mut app, other);
    desk.roundtrip(&mut app);
    assert_eq!(desk.heard(), [CHANGED, CHANGED]);
    let all = awake(&desk);
    assert_eq!((all.len(), all[0], all[1]), (3, id, id));
    for (object, left) in [(first, 2), (third, 1), (second, 0)] {
        app.call(object, "destroy", vec![]);
        desk.roundtrip(&mut app);
        assert_eq!(desk.heard(), [CHANGED]);
        assert_eq!(awake(&desk).len(), left);
    }
}

#[test]
fn the_objects_go_in_any_order() {
    let mut desk = Desk::new();
    for order in orders() {
        let mut app = desk.app();
        let surface = app.surface();
        let object = inhibit(&mut app, surface);
        let manager = app.global("zwp_idle_inhibit_manager_v1");
        desk.roundtrip(&mut app);
        desk.heard();
        let mut left = [true; 3];
        for at in order {
            app.call([manager, surface, object][at], "destroy", vec![]);
            desk.roundtrip(&mut app);
            left[at] = false;
            // It is over with the surface, or with the inhibitor.
            assert_eq!(awake(&desk).len(), usize::from(left[1] && left[2]));
        }
        assert_eq!(desk.heard(), [CHANGED]);
        desk.is_as_new();
    }
}

#[test]
fn an_app_that_crashes_keeps_nothing_awake() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let surface = app.surface();
    inhibit(&mut app, surface);
    desk.roundtrip(&mut app);
    desk.heard();
    desk.crash(app);
    assert_eq!(awake(&desk), []);
    assert_eq!(desk.heard(), [CHANGED]);
    desk.is_as_new();
}
