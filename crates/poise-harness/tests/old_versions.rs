//! Apps that use an old version of a protocol: they hear only what that version has. An event that
//! it does not have ends the app, in `libwayland` itself.

use poise_harness::HeadlessCompositor;
use poise_harness::raw_client::{A, RawClient};

/// `RawClient` stops at an event that the version of its object does not have.
#[test]
fn the_oldest_screens_with_a_logical_size() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut app = RawClient::connect(&comp.wayland_socket);
    let (name, _) = app.globals["wl_output"][0];
    let output = app.bind("wl_output", name, 1);
    let manager = app.global("zxdg_output_manager_v1");
    let xdg = app.call(manager, "get_xdg_output", vec![A::O(output)]);
    app.expect(xdg, "logical_size");
    app.roundtrip();
    assert_eq!(app.count(output, "done"), 0);
}
