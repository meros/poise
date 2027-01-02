//! `zwp_keyboard_shortcuts_inhibit_manager_v1`. Who has them when is Poise's to say: `keyboard_messages.rs`
//! of the harness.

use fussy::client::{A, RawClient};
use poise_types::SurfaceId;
use poise_wayland::{ClientEvent, InputEvent};

use crate::support::{Desk, orders};

const MANAGER: &str = "zwp_keyboard_shortcuts_inhibit_manager_v1";

fn ask(app: &mut RawClient, surface: u32) -> u32 {
    let (manager, seat) = (app.global(MANAGER), app.global("wl_seat"));
    let args = vec![A::O(surface), A::O(seat)];
    app.call(manager, "inhibit_shortcuts", args)
}

fn wanted(desk: &mut Desk) -> SurfaceId {
    match desk.heard().as_slice() {
        [ClientEvent::Input(InputEvent::ShortcutsWanted(surface))] => *surface,
        other => panic!("{other:?}"),
    }
}

fn given_back(surface: SurfaceId) -> ClientEvent {
    InputEvent::ShortcutsGivenBack(surface).into()
}

#[test]
fn one_surface_has_them_and_hears_each_change_once() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let surfaces = [app.surface(), app.surface()];
    let [one, other] = surfaces.map(|surface| {
        let object = ask(&mut app, surface);
        desk.roundtrip(&mut app);
        (object, wanted(&mut desk))
    });
    let mut told = |desk: &mut Desk, to| {
        desk.host.clients.give_shortcuts(to);
        desk.host.clients.give_shortcuts(to);
        desk.roundtrip(&mut app);
        let events = std::mem::take(&mut app.events);
        let all = events
            .iter()
            .filter(|e| [one.0, other.0].contains(&e.object));
        all.map(|e| (e.object, e.name.clone())).collect::<Vec<_>>()
    };
    let (active, inactive) = ("active".to_owned(), "inactive".to_owned());
    assert_eq!(told(&mut desk, None), []);
    assert_eq!(told(&mut desk, Some(one.1)), [(one.0, active.clone())]);
    assert_eq!(desk.host.clients.asks_for_shortcuts(one.1), Some(true));
    let both = [(one.0, inactive.clone()), (other.0, active)];
    assert_eq!(told(&mut desk, Some(other.1)), both);
    assert_eq!(desk.host.clients.asks_for_shortcuts(one.1), Some(false));
    assert_eq!(told(&mut desk, None), [(other.0, inactive)]);

    app.call(one.0, "destroy", vec![]);
    desk.roundtrip(&mut app);
    assert_eq!(desk.heard(), [given_back(one.1)]);
    assert_eq!(desk.host.clients.asks_for_shortcuts(one.1), None);
    // Once more is no mistake now, but it is for the one that has one.
    ask(&mut app, surfaces[0]);
    desk.roundtrip(&mut app);
    assert_eq!(wanted(&mut desk), one.1);
    ask(&mut app, surfaces[1]);
    desk.refuses(&mut app, MANAGER);
}

#[test]
fn the_objects_go_in_any_order() {
    let mut desk = Desk::new();
    for order in orders() {
        let mut app = desk.app();
        let surface = app.surface();
        let object = ask(&mut app, surface);
        let manager = app.global(MANAGER);
        desk.roundtrip(&mut app);
        let id = wanted(&mut desk);
        desk.host.clients.give_shortcuts(Some(id));
        for at in order {
            app.call([manager, surface, object][at], "destroy", vec![]);
            desk.roundtrip(&mut app);
        }
        assert_eq!(desk.heard(), [given_back(id)]);
        desk.crash(app);
        desk.is_as_new();
    }
}

#[test]
fn nothing_is_kept_of_an_app_that_crashes() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let surface = app.surface();
    ask(&mut app, surface);
    desk.roundtrip(&mut app);
    let id = wanted(&mut desk);
    desk.crash(app);
    assert_eq!(desk.heard(), [given_back(id)]);
    desk.is_as_new();
}
