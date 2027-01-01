//! Tier 3: Chrome's menus and dropdowns land where the client puts them, on outputs at scale 2 and
//! 1.25, in a tiled window with gaps, borders and a title bar.
//!
//! The client is shaped like Chrome: its window and its menus draw a see-through shadow margin
//! and declare the real window with `xdg_surface.set_window_geometry`. An `xdg_popup` is placed
//! by its positioner relative to the parent's window geometry; the omnibox dropdown, which Chrome
//! draws as a `wl_subsurface`, by `wl_subsurface.set_position` relative to the parent's surface.

use poise_harness::common::{run, surface_origin_at};
use poise_harness::{HeadlessCompositor, WaylandTestClient, wait};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols::xdg::shell::client::{xdg_popup::XdgPopup, xdg_positioner};

/// Shadow margin of the window and of the menu, in logical pixels.
const MARGIN: i32 = 16;
const MENU_MARGIN: i32 = 8;
/// The address bar, in window geometry coordinates.
const ADDRESS_BAR: (i32, i32, i32, i32) = (90, 6, 500, 28);
const MENU: (i32, i32) = (500, 300);

fn desk() -> HeadlessCompositor {
    let comp = HeadlessCompositor::start(2560, 1440);
    run(&comp, "poise_add_virtual_output DP-1 2560 1440");
    run(&comp, "output HEADLESS-1 scale 2 pos 0 0");
    run(&comp, "output DP-1 scale 1.25 pos 1280 0");
    wait::wait_for("the outputs to get their scales", || {
        let scales: Vec<f64> = comp
            .get_outputs()
            .iter()
            .map(|o| f64::from(o.scale))
            .collect();
        scales.contains(&2.0) && scales.contains(&1.25)
    });
    run(&comp, "gaps inner all set 10");
    run(&comp, "gaps outer all set 8");
    comp
}

/// Open a Chrome-like window on the focused output, tiled beside another window.
fn open_chrome(comp: &HeadlessCompositor, scale: i32) -> WaylandTestClient {
    let mut other = WaylandTestClient::connect(&comp.wayland_socket);
    other.open_toplevel("other", "other");
    std::mem::forget(other);
    let mut chrome = WaylandTestClient::connect(&comp.wayland_socket);
    chrome.open_toplevel("chrome", "chrome");
    run(comp, "[app_id=chrome] border normal 3");
    chrome.pump(std::time::Duration::from_millis(100));
    redraw(&mut chrome, scale);
    chrome
}

fn redraw(chrome: &mut WaylandTestClient, scale: i32) {
    let size = chrome.state.last_configure_size.expect("configured");
    let surface = chrome.state.surface.clone().unwrap();
    let xdg = chrome.state.xdg_surface.clone().unwrap();
    chrome.commit_framed_buffer(&surface, &xdg, size, MARGIN, scale, 0xFFFF_FFFF);
}

/// Open a menu below `anchor`, at its left edge, slid or flipped to fit.
fn open_menu(
    chrome: &mut WaylandTestClient,
    scale: i32,
    anchor: (i32, i32, i32, i32),
) -> (WlSurface, XdgPopup) {
    let qh = chrome.queue.handle();
    let wm_base = chrome.state.wm_base.clone().unwrap();
    let positioner = wm_base.create_positioner(&qh, ());
    positioner.set_size(MENU.0, MENU.1);
    let (x, y, w, h) = anchor;
    positioner.set_anchor_rect(x, y, w, h);
    positioner.set_anchor(xdg_positioner::Anchor::BottomLeft);
    positioner.set_gravity(xdg_positioner::Gravity::BottomRight);
    positioner.set_constraint_adjustment(
        xdg_positioner::ConstraintAdjustment::SlideX
            | xdg_positioner::ConstraintAdjustment::FlipY
            | xdg_positioner::ConstraintAdjustment::ResizeY,
    );
    let surface = chrome
        .state
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let xdg = wm_base.get_xdg_surface(&surface, &qh, ());
    let popup = xdg.get_popup(chrome.state.xdg_surface.as_ref(), &positioner, &qh, ());
    surface.commit();
    assert!(chrome.pump_until(|s| s.popup_configures.iter().any(|(p, _)| p == &popup)));
    let (_, (_, _, w, h)) = *chrome
        .state
        .popup_configures
        .iter()
        .rev()
        .find(|(p, _)| p == &popup)
        .unwrap();
    // Chrome's menus draw their own shadow too.
    chrome.commit_framed_buffer(&surface, &xdg, (w, h), MENU_MARGIN, scale, 0xFF20_40C0);
    chrome.pump(std::time::Duration::from_millis(60));
    (surface, popup)
}

fn configured(chrome: &WaylandTestClient, popup: &XdgPopup) -> (i32, i32, i32, i32) {
    chrome
        .state
        .popup_configures
        .iter()
        .rev()
        .find(|(p, _)| p == popup)
        .unwrap()
        .1
}

fn chrome_window_rect(comp: &HeadlessCompositor) -> (f64, f64, f64, f64) {
    fn find(n: &poise_ipc::IpcTreeNode) -> Option<poise_ipc::IpcRect> {
        if n.app_id.as_deref() == Some("chrome") {
            return Some(n.rect);
        }
        n.nodes.iter().chain(&n.floating_nodes).find_map(find)
    }
    let r = find(&comp.get_tree()).expect("chrome in the tree");
    (
        f64::from(r.x),
        f64::from(r.y),
        f64::from(r.width),
        f64::from(r.height),
    )
}

/// A menu below `anchor`, which leaves room for it, lands there.
fn check_menu(comp: &HeadlessCompositor, scale: i32, anchor: (i32, i32, i32, i32)) {
    let mut chrome = open_chrome(comp, scale);
    let parent = chrome.state.surface.clone().unwrap();
    let (rx, ry, rw, rh) = chrome_window_rect(comp);
    // Somewhere well inside the window's content.
    let parent_origin = surface_origin_at(
        comp,
        &mut chrome,
        &parent,
        (rx + rw / 2.0, ry + rh / 2.0 + 20.0),
    );
    let geometry_origin = (
        parent_origin.0 + f64::from(MARGIN),
        parent_origin.1 + f64::from(MARGIN),
    );

    let (menu, popup) = open_menu(&mut chrome, scale, anchor);
    let (x, y, w, h) = configured(&chrome, &popup);
    // Unconstrained: right below the anchor, at its left edge, at the size asked for.
    let (ax, ay, _, ah) = anchor;
    assert_eq!(
        (x, y, w, h),
        (ax, ay + ah, MENU.0, MENU.1),
        "the menu fits below its anchor, so the positioner places it there"
    );

    // On screen, the menu's window geometry is at the parent's window geometry plus (x, y).
    let want_menu_origin = (
        geometry_origin.0 + f64::from(x) - f64::from(MENU_MARGIN),
        geometry_origin.1 + f64::from(y) - f64::from(MENU_MARGIN),
    );
    let probe = (
        geometry_origin.0 + f64::from(x) + 40.0,
        geometry_origin.1 + f64::from(y) + 40.0,
    );
    let menu_origin = surface_origin_at(comp, &mut chrome, &menu, probe);
    assert!(
        (menu_origin.0 - want_menu_origin.0).abs() < 1.0
            && (menu_origin.1 - want_menu_origin.1).abs() < 1.0,
        "the menu's buffer is at {menu_origin:?}, the positioner puts it at {want_menu_origin:?} \
         (parent buffer at {parent_origin:?}, configure {:?})",
        (x, y, w, h)
    );
}

#[test]
fn omnibox_dropdown_follows_the_positioner_at_scale_2() {
    let comp = desk();
    run(&comp, "focus output HEADLESS-1");
    check_menu(&comp, 2, ADDRESS_BAR);
}

#[test]
fn omnibox_dropdown_follows_the_positioner_at_scale_1_25() {
    let comp = desk();
    run(&comp, "focus output DP-1");
    check_menu(&comp, 1, ADDRESS_BAR);
}

/// A menu at a point, as at the pointer: its anchor has no width, no height, or neither.
#[test]
fn a_menu_at_a_point_is_placed_there() {
    for (w, h) in [(0, 0), (0, 20), (20, 0)] {
        let comp = desk();
        run(&comp, "focus output DP-1");
        check_menu(&comp, 1, (90, 60, w, h));
    }
}

/// Chrome draws the omnibox dropdown as a `wl_subsurface` of its window, not as an `xdg_popup`:
/// `set_position(109, 35)` in surface-local coordinates, which include the shadow margin. Poise
/// drew it at the window's surface origin, over the tab strip.
fn check_subsurface_dropdown(comp: &HeadlessCompositor, scale: i32) {
    let mut chrome = open_chrome(comp, scale);
    let parent = chrome.state.surface.clone().unwrap();
    let (rx, ry, rw, rh) = chrome_window_rect(comp);
    let probe = (rx + rw / 2.0, ry + rh - 40.0);
    let parent_origin = surface_origin_at(comp, &mut chrome, &parent, probe);

    let (x, y) = (109, 35);
    chrome.attach_child_subsurface(x, y, 300, 200);
    let dropdown = chrome.state.child_surface.clone().unwrap();
    chrome.pump(std::time::Duration::from_millis(60));
    let want = (
        parent_origin.0 + f64::from(x),
        parent_origin.1 + f64::from(y),
    );
    let origin = surface_origin_at(comp, &mut chrome, &dropdown, (want.0 + 20.0, want.1 + 20.0));
    assert!(
        (origin.0 - want.0).abs() < 1.0 && (origin.1 - want.1).abs() < 1.0,
        "the dropdown is at {origin:?}, set_position puts it at {want:?} \
         (parent buffer at {parent_origin:?})"
    );
}

#[test]
fn subsurface_dropdown_follows_set_position_at_scale_2() {
    let comp = desk();
    run(&comp, "focus output HEADLESS-1");
    check_subsurface_dropdown(&comp, 2);
}

#[test]
fn subsurface_dropdown_follows_set_position_at_scale_1_25() {
    let comp = desk();
    run(&comp, "focus output DP-1");
    check_subsurface_dropdown(&comp, 1);
}

/// Some apps give a window geometry that has nothing of the window in it. Then all of it counts, for
/// the pointer and for menus as for the picture.
#[test]
fn a_window_geometry_outside_of_the_window_is_none() {
    let comp = desk();
    let mut chrome = open_chrome(&comp, 1);
    let parent = chrome.state.surface.clone().unwrap();
    let xdg = chrome.state.xdg_surface.clone().unwrap();
    let (x, y, w, h) = chrome_window_rect(&comp);
    let inside = (x + w / 2.0, y + h / 2.0);
    let (w, h) = chrome.state.last_configure_size.expect("configured");
    chrome.commit_framed_buffer(&parent, &xdg, (w, h), 0, 1, 0xFFFF_FFFF);
    let origin = surface_origin_at(&comp, &mut chrome, &parent, inside);
    for (x, y) in [(5000, 5000), (w, 0), (0, h), (-w, 0), (0, -h)] {
        xdg.set_window_geometry(x, y, w, h);
        parent.commit();
        let now = surface_origin_at(&comp, &mut chrome, &parent, inside);
        assert_eq!(now, origin, "{x}, {y}");
    }
    let (menu, popup) = open_menu(&mut chrome, 1, ADDRESS_BAR);
    let (x, y, ..) = configured(&chrome, &popup);
    let margin = f64::from(MENU_MARGIN);
    let at = (origin.0 + f64::from(x), origin.1 + f64::from(y));
    let probe = (at.0 + 40.0, at.1 + 40.0);
    let found = surface_origin_at(&comp, &mut chrome, &menu, probe);
    assert_eq!(found, (at.0 - margin, at.1 - margin));
}
