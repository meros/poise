//! `wp_tearing_control_v1`. What holds for all that an app says of a surface: `said.rs`.

use fussy::client::A;

use crate::support::Desk;

#[test]
fn only_one_hint_lets_a_picture_tear() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let manager = app.global("wp_tearing_control_manager_v1");
    let surface = app.surface();
    let object = app.call(manager, "get_tearing_control", vec![A::O(surface)]);
    // The third is newer than this.
    for (hint, tears) in [(1, true), (0, false), (1, true), (0x7fff_fff0, false)] {
        app.call(object, "set_presentation_hint", vec![A::U(hint)]);
        app.call(surface, "commit", vec![]);
        desk.roundtrip(&mut app);
        let said = desk.host.clients.said(desk.only_surface(), |s| s.tears);
        assert_eq!(said, Some(tears), "{hint}");
    }
}
