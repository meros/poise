//! Tier 3: the keyboard reaches the focused window again after whatever held it: the lock screen,
//! and a layer surface that takes the keyboard while it fades in or out (swaypplet's Helm).

use std::time::Duration;

use poise_harness::{ClientState, HeadlessCompositor, RecordedKeyboardEvent, WaylandTestClient};
use serde_json::Value;
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

fn dump(comp: &HeadlessCompositor) -> Value {
    serde_json::from_str(&comp.run_command("poise_debug_dump")).expect("debug dump json")
}

fn lock(comp: &HeadlessCompositor) -> WaylandTestClient {
    let mut locker = WaylandTestClient::connect(&comp.wayland_socket);
    let qh = locker.queue.handle();
    let state = &mut locker.state;
    let lock = state.session_lock_mgr.as_ref().unwrap().lock(&qh, ());
    let surface = state.compositor.as_ref().unwrap().create_surface(&qh, ());
    let lock_surface = lock.get_lock_surface(&surface, state.output.as_ref().unwrap(), &qh, ());
    state.surface = Some(surface);
    state.session_lock = Some(lock);
    state.lock_surface = Some(lock_surface);
    assert!(
        locker.pump_until(|s| s.session_locked_event && s.pending_lock_configure.is_some()),
        "session must lock"
    );
    let (serial, _, _) = locker.state.pending_lock_configure.take().unwrap();
    locker
        .state
        .lock_surface
        .as_ref()
        .unwrap()
        .ack_configure(serial);
    locker.commit_solid_shm_buffer(0xFF10_1014);
    locker
}

fn unlock(locker: &mut WaylandTestClient) {
    locker
        .state
        .session_lock
        .take()
        .unwrap()
        .unlock_and_destroy();
    locker.pump(Duration::from_millis(60));
}

fn entered(state: &ClientState) -> bool {
    state
        .keyboard_events
        .contains(&RecordedKeyboardEvent::Enter)
}

/// A full-screen overlay that takes the keyboard (`exclusive`), as swaypplet's Helm does.
fn open_helm(comp: &HeadlessCompositor) -> WaylandTestClient {
    let mut helm = WaylandTestClient::connect(&comp.wayland_socket);
    let all = zwlr_layer_surface_v1::Anchor::Top
        | zwlr_layer_surface_v1::Anchor::Bottom
        | zwlr_layer_surface_v1::Anchor::Left
        | zwlr_layer_surface_v1::Anchor::Right;
    helm.open_layer_surface_configured(
        zwlr_layer_shell_v1::Layer::Overlay,
        "swaypplet",
        all,
        (0, 0, 0, 0),
        (0, 0),
        -1,
        zwlr_layer_surface_v1::KeyboardInteractivity::Exclusive,
        None,
    );
    helm
}

/// Wait for a frame callback the client asked for.
fn frame_comes(client: &mut WaylandTestClient) -> bool {
    let before = client.state.frames_done;
    client.request_frame();
    client.pump_until(|s| s.frames_done > before)
}

/// The owner's first login: a Helm that opened at alpha 0 never got the frame callback that
/// starts its fade, so it stayed mapped, invisible and click-through, with the keyboard.
#[test]
fn a_surface_that_maps_transparent_still_gets_frame_callbacks() {
    let comp = HeadlessCompositor::start(640, 360);
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("app", "app");
    assert!(app.pump_until(entered), "the window has the keyboard");

    let mut helm = open_helm(&comp);
    helm.set_alpha_multiplier(0.0);
    helm.commit_solid_shm_buffer(0x8032_302F);
    assert!(
        frame_comes(&mut helm),
        "a surface at alpha 0 must get frame callbacks, or a fade from 0 never starts"
    );
    // Some way into the fade, and out again to zero: still on a frame callback each.
    helm.set_alpha_multiplier(0.4);
    assert!(frame_comes(&mut helm));
    helm.set_alpha_multiplier(0.0);
    assert!(frame_comes(&mut helm));

    // The fade out over, the client unmaps it, and the window has the keyboard again.
    app.clear_input_events();
    helm.destroy_layer_surface();
    assert!(
        app.pump_until(entered),
        "the keyboard goes back to the window"
    );
}

/// A surface on a workspace that does not show gets none: transparency is the client's own,
/// Poise's hiding is not.
#[test]
fn a_transparent_window_on_a_hidden_workspace_gets_no_frame_callbacks() {
    let comp = HeadlessCompositor::start(640, 360);
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("app", "app");
    app.set_alpha_multiplier(0.0);
    app.commit_surface();
    assert!(frame_comes(&mut app));

    comp.run_command("workspace 2");
    app.pump(Duration::from_millis(100));
    let before = app.state.frames_done;
    app.request_frame();
    app.pump(Duration::from_millis(300));
    assert_eq!(
        app.state.frames_done, before,
        "hidden, so no frame callback"
    );
    comp.run_command("workspace 1");
    assert!(app.pump_until(|s| s.frames_done > before));
}

#[test]
fn keyboard_and_frames_come_back_after_unlock() {
    let comp = HeadlessCompositor::start(640, 360);
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("app", "app");
    assert!(app.pump_until(entered));
    let focus = dump(&comp)["keyboard_focus"].clone();
    assert_eq!(focus["kind"], "window", "{focus}");
    assert!(dump(&comp)["keyboard_grab"].is_null());

    let mut locker = lock(&comp);
    app.pump(Duration::from_millis(60));
    assert_eq!(dump(&comp)["keyboard_focus"]["kind"], "lock");
    app.clear_input_events();
    unlock(&mut locker);
    assert!(app.pump_until(entered), "the window has the keyboard again");
    assert!(frame_comes(&mut app), "and is drawn again");
    assert_eq!(dump(&comp)["keyboard_focus"]["kind"], "window");

    // A window that opens after the unlock gets both too.
    let mut late = WaylandTestClient::connect(&comp.wayland_socket);
    late.open_toplevel("late", "late");
    assert!(late.pump_until(entered));
    assert!(frame_comes(&mut late));
}

/// Windows on another workspace are drawn when it shows after an unlock.
#[test]
fn windows_on_other_workspaces_show_after_unlock() {
    let comp = HeadlessCompositor::start(640, 360);
    let mut one = WaylandTestClient::connect(&comp.wayland_socket);
    one.open_toplevel("one", "one");
    comp.run_command("workspace 2");
    let mut two = WaylandTestClient::connect(&comp.wayland_socket);
    two.open_toplevel("two", "two");
    assert!(frame_comes(&mut two));

    let mut locker = lock(&comp);
    unlock(&mut locker);
    for ws in ["1", "2", "1"] {
        let client = if ws == "1" { &mut one } else { &mut two };
        comp.run_command(&format!("workspace {ws}"));
        client.clear_input_events();
        assert!(frame_comes(client), "workspace {ws}: its window is drawn");
        let focus = dump(&comp)["keyboard_focus"].clone();
        assert_eq!(focus["kind"], "window", "workspace {ws}: {focus}");
    }
}

/// An exclusive overlay that unmaps (a null buffer, as GTK's hide commits) after a lock and
/// unlock gives the keyboard back to the window.
#[test]
fn an_overlay_that_unmaps_after_unlock_gives_the_keyboard_back() {
    let comp = HeadlessCompositor::start(640, 360);
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("app", "app");
    assert!(app.pump_until(entered));
    let mut helm = open_helm(&comp);
    assert!(
        app.pump_until(|s| s.keyboard_events.contains(&RecordedKeyboardEvent::Leave)),
        "an exclusive overlay takes the keyboard"
    );
    assert_eq!(dump(&comp)["keyboard_focus"]["namespace"], "swaypplet");

    let mut locker = lock(&comp);
    unlock(&mut locker);
    assert_eq!(dump(&comp)["keyboard_focus"]["namespace"], "swaypplet");
    app.clear_input_events();
    let surface = helm.state.surface.clone().expect("helm surface");
    surface.attach(None, 0, 0);
    helm.commit_surface();
    assert!(app.pump_until(entered), "the unmap gives the keyboard back");
    assert_eq!(dump(&comp)["keyboard_focus"]["kind"], "window");
}
