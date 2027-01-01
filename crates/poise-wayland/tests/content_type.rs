//! `wp_content_type_v1`.

use fussy::client::{A, RawClient};
use poise_wayland::ContentType;

use crate::support::Desk;

const TAKEN: &str = "wp_content_type_manager_v1 error 0";

fn say(app: &mut RawClient, object: u32, content: u32) {
    app.call(object, "set_content_type", vec![A::U(content)]);
}

#[test]
fn it_counts_from_the_commit_on() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let manager = app.global("wp_content_type_manager_v1");
    let surface = app.surface();
    let object = app.call(manager, "get_surface_content_type", vec![A::O(surface)]);
    desk.roundtrip(&mut app);
    let id = desk.only_surface();
    let mut shown = ContentType::Unknown;
    for (word, content) in [
        (1, ContentType::Photo),
        (2, ContentType::Video),
        (3, ContentType::Game),
        // Newer than this: what was said before stays.
        (0x7fff_fff0, ContentType::Game),
        (0, ContentType::Unknown),
        (2, ContentType::Video),
    ] {
        say(&mut app, object, word);
        desk.roundtrip(&mut app);
        assert_eq!(desk.host.clients.content_type(id), shown, "before: {word}");
        app.call(surface, "commit", vec![]);
        desk.roundtrip(&mut app);
        assert_eq!(desk.host.clients.content_type(id), content, "{word}");
        shown = content;
    }

    app.call(object, "destroy", vec![]);
    desk.roundtrip(&mut app);
    assert_eq!(desk.host.clients.content_type(id), shown);
    app.call(surface, "commit", vec![]);
    desk.roundtrip(&mut app);
    assert_eq!(desk.host.clients.content_type(id), ContentType::Unknown);
}

#[test]
fn a_surface_has_one_at_a_time() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let manager = app.global("wp_content_type_manager_v1");
    let (one, other) = (app.surface(), app.surface());
    let object = app.call(manager, "get_surface_content_type", vec![A::O(one)]);
    app.call(manager, "get_surface_content_type", vec![A::O(other)]);
    app.call(object, "destroy", vec![]);
    app.call(manager, "get_surface_content_type", vec![A::O(one)]);
    desk.roundtrip(&mut app);
    app.call(manager, "get_surface_content_type", vec![A::O(one)]);
    desk.refuses(&mut app, TAKEN);
    desk.is_as_new();
}

#[test]
fn the_objects_go_in_any_order() {
    let mut desk = Desk::new();
    for order in crate::support::orders() {
        let mut app = desk.app();
        let manager = app.global("wp_content_type_manager_v1");
        let surface = app.surface();
        let object = app.call(manager, "get_surface_content_type", vec![A::O(surface)]);
        desk.roundtrip(&mut app);
        let id = desk.only_surface();
        for at in order {
            app.call([manager, surface, object][at], "destroy", vec![]);
            desk.roundtrip(&mut app);
            if at == 1 {
                // For a surface that is gone nothing happens.
                assert_eq!(desk.host.clients.content_type(id), ContentType::Unknown);
            } else if at == 0 && app.live().contains_key(&object) {
                say(&mut app, object, 2);
                desk.roundtrip(&mut app);
            }
        }
        desk.is_as_new();
    }
    let mut app = desk.app();
    let manager = app.global("wp_content_type_manager_v1");
    let surface = app.surface();
    let object = app.call(manager, "get_surface_content_type", vec![A::O(surface)]);
    say(&mut app, object, 2);
    desk.roundtrip(&mut app);
    desk.crash(app);
    desk.is_as_new();
}
