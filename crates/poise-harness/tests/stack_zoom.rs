//! Tier 3: zoomed windows as their apps and the pointer see them: the stack of a master-stack
//! workspace, and any window by the wheel.

use std::time::Duration;

use poise_harness::common::{find_app, flat_config, run};
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use wayland_protocols::xdg::shell::client::xdg_positioner;

/// One screen of 1000 x 600 with two windows and no borders: "a" is the master.
fn desk() -> (HeadlessCompositor, WaylandTestClient, WaylandTestClient) {
    let comp = HeadlessCompositor::start_with_config(1000, 600, flat_config());
    run(&comp, "poise_engine master-stack");
    run(&comp, "poise_layout master_ratio 60");
    let a = open(&comp, "a", (1000, 600));
    let b = open(&comp, "b", (400, 600));
    (comp, a, b)
}

fn open(comp: &HeadlessCompositor, name: &str, size: (i32, i32)) -> WaylandTestClient {
    let mut client = WaylandTestClient::connect(&comp.wayland_socket);
    client.open_toplevel(name, name);
    draw_at(&mut client, size);
    client
}

fn draw_at(client: &mut WaylandTestClient, size: (i32, i32)) {
    assert_eq!(client.wait_for_size(size), size);
    client.commit_solid_shm_buffer(0xFF20_40D0);
    client.pump(Duration::from_millis(60));
}

/// Where in the window `client` the pointer at `at` of the screen is.
fn pointer_in(
    comp: &HeadlessCompositor,
    client: &mut WaylandTestClient,
    at: (i32, i32),
) -> (f64, f64) {
    // From the other column, so that it enters.
    let away = if at.0 < 600 { 999 } else { 1 };
    run(comp, &format!("poise_motion_abs {away} 1"));
    client.pump(Duration::from_millis(20));
    client.state.pointer_enters.clear();
    run(comp, &format!("poise_motion_abs {} {}", at.0, at.1));
    let surface = client.state.surface.clone();
    assert!(client.pump_until(|s| !s.pointer_enters.is_empty()));
    let (on, x, y) = client
        .state
        .pointer_enters
        .last()
        .cloned()
        .expect("entered");
    assert_eq!(Some(on), surface);
    (x, y)
}

#[test]
fn an_app_in_the_stack_shows_twice_as_much_in_its_place() {
    let (comp, mut a, mut b) = desk();
    run(&comp, "poise_layout stack_zoom toggle");
    draw_at(&mut b, (800, 1200));
    a.pump(Duration::from_millis(60));
    assert_eq!(a.state.last_configure_size, Some((600, 600)));
    // It is drawn where it was, and the pointer reaches the right part of it.
    let near = |(x, y): (f64, f64), to: (f64, f64)| {
        assert!(
            (x - to.0).abs() < 1.5 && (y - to.1).abs() < 1.5,
            "{x} {y}, not {to:?}"
        );
    };
    near(pointer_in(&comp, &mut b, (610, 10)), (20.0, 20.0));
    near(pointer_in(&comp, &mut b, (990, 590)), (780.0, 1180.0));
    // Programs for sway are told its place on the screen.
    let tree = comp.get_tree();
    let node = find_app(&tree, "b").expect("b");
    assert_eq!(
        (node.rect.x, node.rect.width, node.rect.height),
        (600, 400, 600)
    );
    assert_eq!(
        (node.window_rect.width, node.window_rect.height),
        (400, 600)
    );

    run(&comp, "[app_id=b] focus; poise_layout promote");
    draw_at(&mut b, (600, 600));
    draw_at(&mut a, (800, 1200));
    near(pointer_in(&comp, &mut b, (10, 10)), (10.0, 10.0));
    near(pointer_in(&comp, &mut a, (610, 10)), (20.0, 20.0));
    run(&comp, "poise_layout stack_zoom off");
    draw_at(&mut a, (400, 600));
}

/// Its first size is the zoomed one already, so that it draws once.
#[test]
fn a_new_window_opens_zoomed_out() {
    let (comp, _a, mut b) = desk();
    run(&comp, "poise_layout stack_zoom on");
    draw_at(&mut b, (800, 1200));
    let mut c = WaylandTestClient::connect(&comp.wayland_socket);
    c.open_toplevel("c", "c");
    c.pump(Duration::from_millis(60));
    assert_eq!(c.state.last_configure_size, Some((800, 600)));
}

/// The window is larger than the screen has room for from its corner, but it is drawn on it: a
/// menu that fits there is not pushed away from where the user clicked.
#[test]
fn a_menu_opens_where_the_app_puts_it() {
    let (comp, _a, mut b) = desk();
    run(&comp, "poise_layout stack_zoom on");
    draw_at(&mut b, (800, 1200));
    // At this point of the window, a menu of this size: how far it is moved to fit.
    let mut open_menu = |at: (i32, i32), size: (i32, i32)| {
        let qh = b.queue.handle();
        let wm_base = b.state.wm_base.clone().expect("xdg_wm_base");
        let positioner = wm_base.create_positioner(&qh, ());
        positioner.set_size(size.0, size.1);
        positioner.set_anchor_rect(at.0, at.1, 1, 1);
        positioner.set_anchor(xdg_positioner::Anchor::TopLeft);
        positioner.set_gravity(xdg_positioner::Gravity::BottomRight);
        positioner.set_constraint_adjustment(
            xdg_positioner::ConstraintAdjustment::SlideX
                | xdg_positioner::ConstraintAdjustment::SlideY,
        );
        let compositor = b.state.compositor.clone().expect("wl_compositor");
        let surface = compositor.create_surface(&qh, ());
        let xdg = wm_base.get_xdg_surface(&surface, &qh, ());
        let popup = xdg.get_popup(b.state.xdg_surface.as_ref(), &positioner, &qh, ());
        surface.commit();
        assert!(b.pump_until(|s| s.popup_configures.iter().any(|(p, _)| *p == popup)));
        let (_, (x, y, ..)) = b
            .state
            .popup_configures
            .last()
            .cloned()
            .expect("configured");
        (x - at.0, y - at.1)
    };
    assert_eq!(open_menu((500, 900), (300, 300)), (0, 0), "just fits");
    assert_eq!(
        open_menu((600, 1000), (300, 300)),
        (-100, -100),
        "the screen ends"
    );
}

/// Super, Ctrl and the wheel zoom the window below the pointer, wherever the focus is, and the
/// middle button takes it back. No app hears of any of it.
#[test]
fn the_wheel_zooms_any_window_and_a_middle_click_takes_it_back() {
    use poise_harness::input_client::InputTestClient;
    const MIDDLE: u32 = 0x112;

    let comp = HeadlessCompositor::start_with_config(1000, 600, flat_config());
    let mut a = open(&comp, "a", (1000, 600));
    let mut b = open(&comp, "b", (500, 600));
    draw_at(&mut a, (500, 600));
    let mut mouse = InputTestClient::connect(&comp.wayland_socket);
    mouse.bind_pointer();
    mouse.create_virtual_pointer();
    mouse.virtual_pointer_motion_absolute(100, 300, 1000, 600);
    comp.tick_ms(100.0);
    run(&comp, "[app_id=b] focus");
    let keys = |down: u32| {
        run(&comp, &format!("poise_key 125 {down}"));
        run(&comp, &format!("poise_key 29 {down}"));
    };

    keys(1);
    mouse.virtual_pointer_scroll(15.0 * 2.0);
    draw_at(&mut a, (625, 750));
    // Only half a click each: together one.
    mouse.virtual_pointer_scroll(7.5);
    mouse.virtual_pointer_scroll(7.5);
    draw_at(&mut a, (714, 857));
    mouse.virtual_pointer_button(MIDDLE, true);
    mouse.virtual_pointer_button(MIDDLE, false);
    draw_at(&mut a, (500, 600));
    // Larger, with less room for the app.
    mouse.virtual_pointer_scroll(-150.0);
    draw_at(&mut a, (250, 300));
    keys(0);
    b.pump(Duration::from_millis(60));
    assert_eq!(b.state.last_configure_size, Some((500, 600)));
    let (x, y) = pointer_in(&comp, &mut a, (100, 300));
    assert!((x - 50.0).abs() < 1.5 && (y - 150.0).abs() < 1.5, "{x} {y}");

    run(&comp, "[app_id=a] fullscreen enable");
    draw_at(&mut a, (500, 300));
    run(&comp, "[app_id=a] poise_window_zoom reset");
    draw_at(&mut a, (1000, 600));
}

/// Whole pixels of the app do not divide the screen evenly at every zoom: it covers it all the
/// same, to the last row and column.
#[test]
fn a_zoomed_fullscreen_window_leaves_no_gap_at_the_screen_edges() {
    let comp = HeadlessCompositor::start_with_gles(1000, 600, flat_config(), true);
    let mut a = open(&comp, "a", (1000, 600));
    for zoom in [30, 70, 90, 110, 130, 170, 300] {
        run(&comp, "fullscreen enable");
        run(&comp, &format!("poise_window_zoom {zoom}"));
        for _ in 0..3 {
            a.pump(Duration::from_millis(30));
            a.commit_solid_shm_buffer(0xFFFF_FFFF);
        }
        a.pump(Duration::from_millis(60));
        comp.tick_ms(100.0);
        let frame = comp.capture();
        for (x, y) in [
            (0, 0),
            (999, 0),
            (0, 599),
            (999, 599),
            (500, 599),
            (999, 300),
        ] {
            let [r, g, b, _] = frame.pixel(x, y);
            assert!(
                r > 250 && g > 250 && b > 250,
                "{zoom} %: {r} {g} {b} at {x} {y}, the app has {:?}",
                a.state.last_configure_size
            );
        }
    }
}
