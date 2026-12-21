//! Tier 3: a dropdown of a layer surface opens, above the Overlay layer it belongs to, at the
//! place its positioner gives, at output scales 1, 1.5 and 2.
//!
//! The client is shaped like swaypplet's Helm settings (GTK4 with gtk4-layer-shell): an
//! exclusive-keyboard Overlay layer surface. A `GtkDropDown` opens a `GtkPopover`, which is an
//! `xdg_popup` made with a null parent (`xdg_surface.get_popup(None)`) and then given the layer
//! surface as parent with `zwlr_layer_surface_v1.get_popup`, grabbed on the button press that
//! opened it. Poise ignored `get_popup`, so the popup had no parent and was never shown.

use poise_harness::{HeadlessCompositor, WaylandTestClient, wait};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols::xdg::shell::client::{xdg_popup::XdgPopup, xdg_positioner};
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

const HELM: (u32, u32) = (600, 400);
/// The dropdown button, in layer-surface coordinates.
const BUTTON: (i32, i32, i32, i32) = (300, 100, 280, 40);
const MENU: (i32, i32) = (280, 200);

fn run(comp: &HeadlessCompositor, command: &str) {
    let reply = comp.run_command(command);
    assert!(!reply.contains("\"success\":false"), "{command}: {reply}");
}

fn desk(scale: f64) -> HeadlessCompositor {
    let comp = HeadlessCompositor::start(2560, 1440);
    run(&comp, &format!("output HEADLESS-1 scale {scale}"));
    wait::wait_for("the output to get its scale", || {
        comp.get_outputs()
            .iter()
            .any(|o| (f64::from(o.scale) - scale).abs() < 1e-3)
    });
    comp
}

fn open_helm(comp: &HeadlessCompositor) -> WaylandTestClient {
    let mut helm = WaylandTestClient::connect(&comp.wayland_socket);
    helm.open_layer_surface_configured(
        zwlr_layer_shell_v1::Layer::Overlay,
        "swaypplet",
        zwlr_layer_surface_v1::Anchor::Top | zwlr_layer_surface_v1::Anchor::Right,
        (40, 40, 0, 0),
        HELM,
        0,
        zwlr_layer_surface_v1::KeyboardInteractivity::Exclusive,
        None,
    );
    helm.pump(std::time::Duration::from_millis(80));
    helm
}

/// Where the pointer finds `surface`'s local (0, 0), in global logical coordinates.
fn surface_origin_at(
    comp: &HeadlessCompositor,
    client: &mut WaylandTestClient,
    surface: &WlSurface,
    global: (f64, f64),
) -> (f64, f64) {
    run(comp, "poise_motion_abs 1 1");
    client.pump(std::time::Duration::from_millis(20));
    client.state.pointer_enters.clear();
    run(comp, &format!("poise_motion_abs {} {}", global.0, global.1));
    assert!(
        client.pump_until(|s| s.pointer_enters.iter().any(|(s, ..)| s == surface)),
        "the pointer at {global:?} must be over the surface; enters: {:?}",
        client.state.pointer_enters
    );
    let (_, x, y) = client
        .state
        .pointer_enters
        .iter()
        .rev()
        .find(|(s, ..)| s == surface)
        .unwrap()
        .clone();
    (global.0 - x, global.1 - y)
}

/// Click the dropdown button and open its menu the way GTK4 with gtk4-layer-shell does.
fn open_dropdown(
    comp: &HeadlessCompositor,
    helm: &mut WaylandTestClient,
    helm_origin: (f64, f64),
    scale: i32,
) -> (WlSurface, XdgPopup) {
    let (bx, by, bw, bh) = BUTTON;
    run(
        comp,
        &format!(
            "poise_click {} {}",
            helm_origin.0 + f64::from(bx + bw / 2),
            helm_origin.1 + f64::from(by + bh / 2)
        ),
    );
    assert!(helm.pump_until(|s| s.last_button_press_serial.is_some()));
    let serial = helm.state.last_button_press_serial.unwrap();

    let qh = helm.queue.handle();
    let wm_base = helm.state.wm_base.clone().unwrap();
    let positioner = wm_base.create_positioner(&qh, ());
    positioner.set_size(MENU.0, MENU.1);
    positioner.set_anchor_rect(bx, by, bw, bh);
    positioner.set_anchor(xdg_positioner::Anchor::BottomLeft);
    positioner.set_gravity(xdg_positioner::Gravity::BottomRight);
    positioner.set_constraint_adjustment(
        xdg_positioner::ConstraintAdjustment::SlideX | xdg_positioner::ConstraintAdjustment::FlipY,
    );
    let surface = helm
        .state
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let xdg = wm_base.get_xdg_surface(&surface, &qh, ());
    let popup = xdg.get_popup(None, &positioner, &qh, ());
    helm.state.layer_surface.as_ref().unwrap().get_popup(&popup);
    popup.grab(helm.state.seat.as_ref().unwrap(), serial);
    surface.commit();
    assert!(
        helm.pump_until(|s| s.popup_configures.iter().any(|(p, _)| p == &popup)),
        "the popup must be configured"
    );
    let (_, _, w, h) = configured(helm, &popup);
    helm.commit_framed_buffer(&surface, &xdg, (w, h), 0, scale, 0xFF20_40C0);
    helm.pump(std::time::Duration::from_millis(60));
    (surface, popup)
}

fn configured(client: &WaylandTestClient, popup: &XdgPopup) -> (i32, i32, i32, i32) {
    client
        .state
        .popup_configures
        .iter()
        .rev()
        .find(|(p, _)| p == popup)
        .unwrap()
        .1
}

fn check(scale: f64) {
    let comp = desk(scale);
    let mut helm = open_helm(&comp);
    let layer = helm.state.surface.clone().unwrap();
    let out_w = 2560.0 / scale;
    // Anchored top-right with a 40 px margin.
    let probe = (out_w - 40.0 - f64::from(HELM.0) + 20.0, 60.0);
    let helm_origin = surface_origin_at(&comp, &mut helm, &layer, probe);

    let buffer_scale = scale.ceil() as i32;
    let (menu, popup) = open_dropdown(&comp, &mut helm, helm_origin, buffer_scale);
    let (x, y, w, h) = configured(&helm, &popup);
    let (bx, by, _, bh) = BUTTON;
    assert_eq!(
        (x, y, w, h),
        (bx, by + bh, MENU.0, MENU.1),
        "the menu fits below the button, so the positioner places it there"
    );
    assert!(
        helm.state.popup_dones.is_empty(),
        "the grabbed popup must stay open"
    );

    // Inside both the menu and the Helm: the menu, above the Overlay layer, gets the pointer.
    let probe = (
        helm_origin.0 + f64::from(x + 40),
        helm_origin.1 + f64::from(y + 40),
    );
    let menu_origin = surface_origin_at(&comp, &mut helm, &menu, probe);
    let want = (helm_origin.0 + f64::from(x), helm_origin.1 + f64::from(y));
    assert!(
        (menu_origin.0 - want.0).abs() < 1.0 && (menu_origin.1 - want.1).abs() < 1.0,
        "the menu is at {menu_origin:?}, the positioner puts it at {want:?} \
         (Helm at {helm_origin:?}, scale {scale})"
    );

    // A click on a menu item keeps the menu (the client closes it); a click outside dismisses it.
    run(&comp, &format!("poise_click {} {}", probe.0, probe.1));
    helm.pump(std::time::Duration::from_millis(40));
    assert!(
        helm.state.popup_dones.is_empty(),
        "a click in the menu keeps it"
    );
    run(&comp, "poise_click 20 700");
    assert!(
        helm.pump_until(|s| s.popup_dones.contains(&popup)),
        "a click outside the grabbed menu dismisses it"
    );
}

#[test]
fn helm_dropdown_opens_above_the_overlay_at_scale_1() {
    check(1.0);
}

#[test]
fn helm_dropdown_opens_above_the_overlay_at_scale_1_5() {
    check(1.5);
}

#[test]
fn helm_dropdown_opens_above_the_overlay_at_scale_2() {
    check(2.0);
}
