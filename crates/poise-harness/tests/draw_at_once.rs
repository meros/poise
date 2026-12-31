//! A window in sight that gets another size may draw at once: many apps draw only after a frame
//! callback, and would wait for the next refresh to begin.
//!
//! The screen is dark here, so that no frame answers a callback: what comes is not from a refresh.

use std::time::Duration;

use poise_harness::common::{run, still_config};
use poise_harness::{HeadlessCompositor, Told, WaylandTestClient};

const RED: u32 = 0xFFD0_3020;

fn dark_desk() -> (HeadlessCompositor, WaylandTestClient) {
    let comp = HeadlessCompositor::start_with_manual_clock(1280, 720, still_config());
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("app", "app");
    app.commit_solid_shm_buffer(RED);
    app.pump(Duration::from_millis(30));
    comp.tick_ms(100.0);
    run(&comp, "output * power off");
    app.turn();
    app.state.log.clear();
    (comp, app)
}

/// What the app heard of its size and its callbacks, in order.
fn heard(app: &WaylandTestClient) -> Vec<Told> {
    let log = app.state.log.iter().map(|(_, told)| told.clone());
    log.filter(|t| matches!(t, Told::Size(..) | Told::Frame))
        .collect()
}

#[test]
fn a_window_that_waits_for_a_callback_gets_it_with_its_size() {
    let (comp, mut app) = dark_desk();
    app.request_frame();
    app.listen();
    assert_eq!(heard(&app), [], "a dark screen answers nothing");
    run(&comp, "fullscreen enable");
    app.listen();
    assert_eq!(heard(&app), [Told::Size(1280, 720), Told::Frame]);
    // A second one would let it run faster than the screen.
    app.request_frame();
    app.listen();
    app.listen();
    assert_eq!(heard(&app).len(), 2, "one for each change");
}

#[test]
fn a_window_that_asks_for_a_callback_before_it_draws_its_size_gets_it() {
    let (comp, mut app) = dark_desk();
    run(&comp, "fullscreen enable");
    app.listen();
    app.request_frame();
    app.listen();
    assert_eq!(heard(&app), [Told::Size(1280, 720), Told::Frame]);
    app.request_frame();
    app.listen();
    app.listen();
    assert_eq!(heard(&app).len(), 2, "one for each change");
}

#[test]
fn a_window_that_has_drawn_its_size_waits_for_the_screen() {
    let (comp, mut app) = dark_desk();
    run(&comp, "fullscreen enable");
    app.listen();
    app.draw(RED);
    app.listen();
    app.listen();
    let frames = heard(&app).iter().filter(|t| **t == Told::Frame).count();
    assert_eq!(frames, 0, "{:?}", heard(&app));
}
