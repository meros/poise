//! Tier 3: the pointer follows the scene under a cursor that does not move (sway's cursor
//! rebase). Poise used to pick pointer focus only on motion: a window that appeared under the
//! cursor got no `wl_pointer.enter`, and one that went away kept pointer focus, until the mouse
//! moved. On a loaded machine that also made `sway_shortcuts::held_input_never_reaches_clients_or_sticks`
//! hang: its moves ran before the frame that showed its new window, and nothing looked again.

use poise_harness::HeadlessCompositor;
use poise_harness::input_client::InputTestClient;

fn ok(comp: &HeadlessCompositor, command: &str) {
    let reply = comp.run_command(command);
    assert!(!reply.contains("\"success\": false"), "{command}: {reply}");
}

/// A client with a pointer, before it maps anything.
fn client(comp: &HeadlessCompositor) -> InputTestClient {
    let mut client = InputTestClient::connect(&comp.wayland_socket);
    client.bind_pointer();
    client
}

#[test]
fn a_window_that_opens_under_a_still_cursor_gets_the_pointer() {
    let comp = HeadlessCompositor::start(1280, 720);
    // On the empty workspace: nothing is under the cursor.
    ok(&comp, "poise_motion_abs 600 300");
    ok(&comp, "poise_motion_abs 640 360");

    let mut win = client(&comp);
    win.open_toplevel("under-the-cursor");
    assert!(
        win.wait_until(|c| c.pointer_inside),
        "the window under the cursor gets wl_pointer.enter without a motion"
    );
}

#[test]
fn switching_workspaces_under_a_still_cursor_moves_the_pointer() {
    let comp = HeadlessCompositor::start(1280, 720);
    ok(&comp, "workspace number 1");
    let mut one = client(&comp);
    one.open_toplevel("one");
    ok(&comp, "poise_motion_abs 600 300");
    ok(&comp, "poise_motion_abs 640 360");
    assert!(one.wait_until(|c| c.pointer_inside));

    ok(&comp, "workspace number 2");
    let mut two = client(&comp);
    two.open_toplevel("two");
    assert!(
        one.wait_until(|c| !c.pointer_inside),
        "the hidden window loses the pointer"
    );
    assert!(
        two.wait_until(|c| c.pointer_inside),
        "the window now under the cursor gets it"
    );

    ok(&comp, "workspace number 1");
    assert!(two.wait_until(|c| !c.pointer_inside));
    assert!(one.wait_until(|c| c.pointer_inside));
}

#[test]
fn a_still_cursor_sends_no_events_while_nothing_moves() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut win = client(&comp);
    win.open_toplevel("still");
    ok(&comp, "poise_motion_abs 600 300");
    ok(&comp, "poise_motion_abs 640 360");
    assert!(win.wait_until(|c| c.pointer_inside));
    win.pump_for(std::time::Duration::from_millis(200));
    let motions = win.state.pointer_motions.len();

    // Frames that change nothing under the cursor send nothing.
    for _ in 0..5 {
        ok(&comp, "poise_tick 16");
    }
    win.pump_for(std::time::Duration::from_millis(200));
    assert_eq!(win.state.pointer_motions.len(), motions);
    assert!(win.state.pointer_inside);
}

/// On an edge that it could drag, Poise looks again when the picture changes, and then rests.
#[test]
fn a_still_cursor_on_an_edge_lets_poise_rest() {
    use poise_backend::counters::SCENE_SYNCS;
    use std::sync::atomic::Ordering::Relaxed;
    let shell_cursor = |comp: &HeadlessCompositor| {
        let input = comp.inspect("input");
        let input: serde_json::Value = serde_json::from_str(&input).expect("JSON");
        input.to_string().contains("Resize")
    };
    let comp = HeadlessCompositor::start(1280, 720);
    let (mut one, mut two) = (client(&comp), client(&comp));
    one.open_toplevel("one");
    two.open_toplevel("two");
    let rests = |one: &mut InputTestClient| {
        assert!(shell_cursor(&comp));
        ok(&comp, "opacity 0.8");
        one.pump_for(std::time::Duration::from_millis(600));
        assert!(shell_cursor(&comp));
        let before = SCENE_SYNCS.load(Relaxed);
        one.pump_for(std::time::Duration::from_millis(300));
        assert_eq!(SCENE_SYNCS.load(Relaxed), before);
    };
    one.pump_for(std::time::Duration::from_millis(400));
    ok(&comp, "poise_motion_abs 600 300");
    ok(&comp, "poise_motion_abs 640 360");
    rests(&mut one);
    ok(&comp, "floating enable, resize set 300 px 200 px");
    ok(&comp, "move absolute position 100 px 100 px");
    one.pump_for(std::time::Duration::from_millis(400));
    ok(&comp, "poise_motion_abs 420 200");
    ok(&comp, "poise_motion_abs 402 200");
    rests(&mut one);
}

/// What made `held_input_never_reaches_clients_or_sticks` flaky once the pointer followed the
/// scene: the window got pointer focus before its client asked for a `wl_pointer`, and smithay
/// never told the new pointer.
#[test]
fn a_pointer_made_over_its_window_gets_enter() {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut win = InputTestClient::connect(&comp.wayland_socket);
    win.open_toplevel("pointer-later");
    ok(&comp, "poise_motion_abs 600 300");
    ok(&comp, "poise_motion_abs 640 360");
    win.roundtrip();

    win.bind_pointer();
    assert!(
        win.wait_until(|c| c.pointer_inside),
        "a wl_pointer made over its window hears that it is there"
    );
    // It is a real focus: motion reaches it.
    let before = win.state.pointer_motions.len();
    ok(&comp, "poise_motion_abs 650 370");
    assert!(win.wait_until(|c| c.pointer_motions.len() > before));
}
