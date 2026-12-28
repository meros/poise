//! Tier 3: a window that grows before its client has drawn the new size shows the last pixels of
//! the old picture over the rest, not what is behind it. A client that answers with a size of its
//! own is left as it is.

use poise_harness::HeadlessCompositor;
use poise_harness::common::{flat_config, run};
use poise_harness::raw_client::{A, RawClient};

const COLOR: [u8; 3] = [0x33, 0x66, 0xaa];
const ARGB: u32 = 0xff33_66aa;

/// Whether the window's colour shows at `(x, y)` of the window.
fn shows(comp: &HeadlessCompositor, x: u32, y: u32) -> bool {
    let [r, g, b, _] = comp.capture().pixel(100 + x, 50 + y);
    let off = |i: usize, c: u8| c.abs_diff(COLOR[i]) <= 3;
    off(0, r) && off(1, g) && off(2, b)
}

/// The window is drawn by its own surface, or by a subsurface that covers it (as in browsers).
fn grows(in_subsurface: bool) {
    let mut config = flat_config();
    config.xwayland = poise_config::XwaylandMode::Disable;
    let comp = HeadlessCompositor::start_with_gles(800, 600, config, true);
    let mut app = RawClient::connect(&comp.wayland_socket);
    let window = app.window("app");
    run(
        &comp,
        "floating enable, resize set 200 100, move position 100 50",
    );
    app.roundtrip();
    if in_subsurface {
        let compositor = app.global("wl_subcompositor");
        let child = app.surface();
        let args = vec![A::O(child), A::O(window.surface)];
        app.call(compositor, "get_subsurface", args);
        app.draw(child, 200, 100, ARGB);
    }
    let root = if in_subsurface { 0 } else { ARGB };
    app.draw(window.surface, 200, 100, root);
    app.roundtrip();
    comp.tick_ms(16.0);
    comp.tick_ms(500.0);
    assert!(shows(&comp, 190, 90));
    assert!(!shows(&comp, 390, 290), "it is still small");

    // It acks the size, but does not draw it: also long after the pointer or key let go.
    // It grows round its middle.
    run(&comp, "resize set 400 300, move position 100 50");
    app.roundtrip();
    // A command waits a moment for the client before anything grows (`settle_hold_ms`).
    comp.tick_ms(60.0);
    for ms in [16.0, 16.0, 200.0, 1000.0] {
        comp.tick_ms(ms);
        for (x, y) in [(190, 90), (390, 90), (190, 290), (390, 290)] {
            assert!(shows(&comp, x, y), "a hole at ({x}, {y})");
        }
        assert!(!shows(&comp, 410, 90) && !shows(&comp, 190, 310), "past it");
    }

    // It answers with the size it wants.
    app.draw(window.surface, 200, 100, root);
    app.roundtrip();
    comp.tick_ms(16.0);
    comp.tick_ms(500.0);
    assert!(shows(&comp, 190, 90));
    assert!(!shows(&comp, 390, 290), "it wants to be small");
}

#[test]
fn a_window_repeats_its_last_pixels_until_its_client_has_drawn() {
    grows(false);
}

#[test]
fn a_subsurface_that_draws_the_window_does_so_too() {
    grows(true);
}
