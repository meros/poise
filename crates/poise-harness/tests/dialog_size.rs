//! A dialog opens as large as its app draws it, on a workspace with tiles too (#367).

use poise_harness::HeadlessCompositor;
use poise_harness::raw_client::{A, RawClient};

#[test]
fn a_dialog_opens_in_its_own_size() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut app = RawClient::connect(&comp.wayland_socket);
    let window = app.window("main");
    let shell = app.global("xdg_wm_base");
    let surface = app.surface();
    let xdg = app.call(shell, "get_xdg_surface", vec![A::O(surface)]);
    let dialog = app.call(xdg, "get_toplevel", vec![]);
    app.call(dialog, "set_parent", vec![A::O(window.role)]);
    app.call(surface, "commit", vec![]);
    app.expect(xdg, "configure");
    let asked = |c: &RawClient| {
        let last = c.of(dialog, "configure").last();
        last.map(|e| (e.word(0), e.word(1)))
    };
    assert_eq!(asked(&app), Some((0, 0)), "the app chooses");
    app.draw(surface, 320, 160, 0xff33_66aa);
    let kept = app.wait(|c| asked(c) == Some((320, 160)));
    assert!(kept, "asked for {:?}", asked(&app));
}
