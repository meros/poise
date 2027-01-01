//! `wp_content_type_v1`. What holds for all that an app says of a surface: `said.rs`.

use fussy::client::A;
use poise_wayland::ContentType;

use crate::support::Desk;

#[test]
fn a_kind_that_is_newer_changes_nothing() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let manager = app.global("wp_content_type_manager_v1");
    let surface = app.surface();
    let object = app.call(manager, "get_surface_content_type", vec![A::O(surface)]);
    for (word, content) in [
        (1, ContentType::Photo),
        (2, ContentType::Video),
        (3, ContentType::Game),
        (0x7fff_fff0, ContentType::Game),
        (0, ContentType::Unknown),
    ] {
        app.call(object, "set_content_type", vec![A::U(word)]);
        app.call(surface, "commit", vec![]);
        desk.roundtrip(&mut app);
        let said = desk.host.clients.said(desk.only_surface(), |s| s.content);
        assert_eq!(said, Some(content), "{word}");
    }
}
