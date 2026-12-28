//! Tier 3: the settle rule (docs/internals/ENGINE_AND_SHELL.md, "The settle rule"). One layout change sends
//! configures to every window it resizes, and applies on screen at once: when the last of them has
//! acked its configure and committed, or after the 50 ms hold (`layout.settle_hold_ms`) for a
//! client that does not. A continuous change (a pointer drag, a resize key, or a change to a window that still
//! owes an answer) applies with the next frame.
//!
//! Two windows tile side by side as master and stack; `master_ratio` resizes both. The test reads where each
//! window is drawn (`inspect("overview")`) and which windows the engine holds, with a manual
//! clock, so the timeout is the test's to pass.

use std::time::Duration;

use poise_config::PoiseConfig;
use poise_harness::input_client::InputTestClient;
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use serde_json::Value;

const W: u32 = 1280;
const H: u32 = 720;
const RED: u32 = 0xFFD0_3020;
const GREEN: u32 = 0xFF20_C040;
const BLUE: u32 = 0xFF20_40D0;

fn compositor() -> HeadlessCompositor {
    compositor_with(poise_config::LookKind::Edge)
}

fn compositor_with(look: poise_config::LookKind) -> HeadlessCompositor {
    let mut config = PoiseConfig {
        xwayland: poise_config::XwaylandMode::Disable,
        ..PoiseConfig::default()
    };
    config.layout.inner_gap = 0.0;
    config.layout.outer_gap = 0.0;
    config.appearance.border_width = 0.0;
    config.appearance.animate_layout = false;
    config.appearance.look = look;
    HeadlessCompositor::start_with_manual_clock(W, H, config)
}

fn inspect(comp: &HeadlessCompositor) -> Value {
    serde_json::from_str(&comp.inspect("overview")).expect("overview json")
}

fn drawn(state: &Value, id: u64) -> Option<[f64; 4]> {
    let w = state["windows"]
        .as_array()?
        .iter()
        .find(|w| w["id"].as_u64() == Some(id))?;
    let r = w["drawn"].as_array()?;
    Some([0, 1, 2, 3].map(|i| r[i].as_f64().unwrap()))
}

fn held(state: &Value) -> Vec<u64> {
    state["settle_held"]
        .as_array()
        .expect("settle_held")
        .iter()
        .map(|v| v.as_u64().unwrap())
        .collect()
}

/// Let the clients' requests reach the compositor and the clock move a little.
fn step(comp: &HeadlessCompositor, ms: f32) {
    comp.tick_ms(ms);
}

/// Answer the last configure: ack it and commit a buffer of its size.
fn answer(client: &mut WaylandTestClient, argb: u32) {
    let _ = client.queue.roundtrip(&mut client.state);
    client.commit_solid_shm_buffer(argb);
}

/// Take the configures the compositor sent, without acking them.
fn receive(client: &mut WaylandTestClient) {
    let _ = client.queue.roundtrip(&mut client.state);
}

/// Open a window that draws, let every layout it causes apply, and return it with its id.
fn open(
    comp: &HeadlessCompositor,
    name: &str,
    argb: u32,
    others: &mut [&mut WaylandTestClient],
) -> (WaylandTestClient, u64) {
    let mut client = WaylandTestClient::connect(&comp.wayland_socket);
    client.open_toplevel(name, name);
    client.commit_solid_shm_buffer(argb);
    client.pump(Duration::from_millis(20));
    for o in others.iter_mut() {
        answer(o, BLUE);
    }
    step(comp, 300.0);
    let state = inspect(comp);
    let id = state["focused"]
        .as_u64()
        .expect("the new window has the focus");
    assert!(held(&state).is_empty(), "settled after open: {state}");
    (client, id)
}

struct Pair {
    comp: HeadlessCompositor,
    a: WaylandTestClient,
    b: WaylandTestClient,
    ida: u64,
    idb: u64,
    before: ([f64; 4], [f64; 4]),
}

/// Makes the left of two windows wider and the right one narrower, as one discrete change.
const WIDER: &str = "poise_layout master_ratio +10";

/// The two windows of the workspace become master and stack, each at the size it has.
fn master_and_stack(comp: &HeadlessCompositor) {
    let reply = comp.run_command("poise_engine master-stack; poise_layout master_ratio 50");
    assert!(!reply.contains("\"success\": false"), "{reply}");
    step(comp, 300.0);
}

/// Two windows side by side, settled; then [`WIDER`], so both get a configure. Nothing has
/// answered yet.
fn pair_resized() -> Pair {
    pair_resized_with(compositor())
}

fn pair_resized_with(comp: HeadlessCompositor) -> Pair {
    let (mut a, ida) = open(&comp, "a", RED, &mut []);
    let (b, idb) = open(&comp, "b", GREEN, &mut [&mut a]);
    master_and_stack(&comp);
    let state = inspect(&comp);
    let before = (drawn(&state, ida).unwrap(), drawn(&state, idb).unwrap());
    assert!((before.0[2] - f64::from(W / 2)).abs() < 20.0, "{state}");
    let reply = comp.run_command(WIDER);
    assert!(!reply.contains("\"success\": false"), "{reply}");
    Pair {
        comp,
        a,
        b,
        ida,
        idb,
        before,
    }
}

impl Pair {
    fn rects(&self) -> ([f64; 4], [f64; 4]) {
        let state = inspect(&self.comp);
        (
            drawn(&state, self.ida).unwrap(),
            drawn(&state, self.idb).unwrap(),
        )
    }

    fn assert_held(&self, why: &str) {
        let state = inspect(&self.comp);
        let mut h = held(&state);
        h.sort_unstable();
        assert_eq!(h, vec![self.ida, self.idb], "{why}: both held: {state}");
        assert_eq!(
            self.rects(),
            self.before,
            "{why}: the old layout is drawn whole"
        );
    }

    fn assert_applied(&self, why: &str) {
        let state = inspect(&self.comp);
        assert!(held(&state).is_empty(), "{why}: nothing held: {state}");
        let (a, b) = self.rects();
        assert!(
            (a[2] - self.before.0[2]).abs() > 50.0 && (b[2] - self.before.1[2]).abs() > 50.0,
            "{why}: both windows took their new widths in one frame: {a:?} {b:?}"
        );
        assert!(
            a[0] + a[2] <= b[0] + 1.0,
            "{why}: side by side: {a:?} {b:?}"
        );
    }
}

#[test]
fn the_layout_applies_when_the_slow_client_commits() {
    let mut p = pair_resized();
    step(&p.comp, 16.0);
    p.assert_held("sent");
    // The right window answers at once; the left one is slow.
    answer(&mut p.b, GREEN);
    step(&p.comp, 16.0);
    p.assert_held("one answered");
    receive(&mut p.a);
    step(&p.comp, 10.0);
    p.assert_held("the slow one has not answered, 42 ms in");
    answer(&mut p.a, RED);
    step(&p.comp, 16.0);
    p.assert_applied("the slow one answered");
}

#[test]
fn a_frozen_client_holds_a_key_binding_for_50_ms_at_most() {
    let mut p = pair_resized();
    answer(&mut p.b, GREEN);
    step(&p.comp, 40.0);
    p.assert_held("40 ms, the left client never answers");
    step(&p.comp, 12.0);
    p.assert_applied("past the 50 ms hold");
}

#[test]
fn a_resize_key_waits_for_no_client() {
    let comp = compositor();
    let (mut a, ida) = open(&comp, "a", RED, &mut []);
    let (_b, idb) = open(&comp, "b", GREEN, &mut [&mut a]);
    let widths = || {
        let state = inspect(&comp);
        assert!(held(&state).is_empty(), "nothing held: {state}");
        [ida, idb].map(|id| drawn(&state, id).unwrap()[2])
    };
    // The first press, with every client at rest; none of them answers.
    let before = widths();
    let reply = comp.run_command("resize grow width 100 px");
    assert!(!reply.contains("\"success\": false"), "{reply}");
    step(&comp, 1.0);
    let after = widths();
    assert!(
        (after[0] - before[0] + 100.0).abs() < 1.0 && (after[1] - before[1] - 100.0).abs() < 1.0,
        "in the next frame: {before:?} -> {after:?}"
    );
}

#[test]
fn a_commit_for_an_old_configure_does_not_answer() {
    let mut p = pair_resized();
    answer(&mut p.b, GREEN);
    // The left client takes the configure but commits a new buffer without acking it: a frame
    // drawn for its old size.
    receive(&mut p.a);
    let serial = p.a.state.pending_configure_serial.take();
    assert!(serial.is_some(), "the left window got a configure");
    p.a.commit_solid_shm_buffer(RED);
    step(&p.comp, 16.0);
    p.assert_held("a commit without the ack");
    // Then it acks and commits: that answers.
    p.a.state.pending_configure_serial = serial;
    answer(&mut p.a, RED);
    step(&p.comp, 16.0);
    p.assert_applied("acked and committed");
}

#[test]
fn a_new_window_shows_when_the_layout_it_maps_into_applies() {
    let comp = compositor();
    let (mut a, ida) = open(&comp, "a", RED, &mut []);
    let full = drawn(&inspect(&comp), ida).unwrap();
    let mut b = WaylandTestClient::connect(&comp.wayland_socket);
    b.open_toplevel("b", "b");
    b.commit_solid_shm_buffer(GREEN);
    b.pump(Duration::from_millis(20));
    step(&comp, 16.0);
    let state = inspect(&comp);
    let idb = state["focused"].as_u64().expect("b mapped");
    let h = held(&state);
    assert!(
        h.contains(&ida) && h.contains(&idb),
        "the old window and the new one wait: {state}"
    );
    assert_eq!(
        drawn(&state, ida).unwrap(),
        full,
        "the old window keeps its size"
    );
    answer(&mut a, RED);
    step(&comp, 16.0);
    let state = inspect(&comp);
    assert!(held(&state).is_empty(), "{state}");
    assert_eq!(drawn(&state, ida).unwrap()[2], f64::from(W / 2), "{state}");
    assert_eq!(drawn(&state, idb).unwrap()[0], f64::from(W / 2), "{state}");
}

/// A transaction in flight never delays a lock: lock surfaces are outside every transaction, and
/// the lock is confirmed while a frozen client still holds the layout behind it.
#[test]
fn a_held_layout_never_delays_the_lock() {
    let mut p = pair_resized();
    answer(&mut p.b, GREEN);
    step(&p.comp, 16.0);
    p.assert_held("the left client never answers");

    let mut locker = WaylandTestClient::connect(&p.comp.wayland_socket);
    let qh = locker.queue.handle();
    let state = &mut locker.state;
    let lock = state.session_lock_mgr.as_ref().unwrap().lock(&qh, ());
    let surface = state.compositor.as_ref().unwrap().create_surface(&qh, ());
    let lock_surface = lock.get_lock_surface(&surface, state.output.as_ref().unwrap(), &qh, ());
    state.surface = Some(surface);
    state.session_lock = Some(lock);
    state.lock_surface = Some(lock_surface);
    assert!(
        locker.pump_until(|s| s.pending_lock_configure.is_some()),
        "the lock surface is configured"
    );
    let (serial, _, _) = locker.state.pending_lock_configure.take().unwrap();
    locker
        .state
        .lock_surface
        .as_ref()
        .unwrap()
        .ack_configure(serial);
    locker.commit_solid_shm_buffer(0xFF10_1014);
    assert!(
        locker.pump_until(|s| s.session_locked_event),
        "the session locks"
    );
    // The clock has not moved past the timeout: the layout is still held behind the lock.
    let state = inspect(&p.comp);
    assert_eq!(held(&state).len(), 2, "still held when locked: {state}");
    step(&p.comp, 250.0);
    assert!(held(&inspect(&p.comp)).is_empty(), "and applies on time");
}

/// The retro look holds the old layout too, and jumps to the new one when it applies.
#[test]
fn the_retro_look_holds_then_jumps() {
    let mut p = pair_resized_with(compositor_with(poise_config::LookKind::Retro));
    answer(&mut p.b, GREEN);
    step(&p.comp, 16.0);
    p.assert_held("retro, the left client has not answered");
    answer(&mut p.a, RED);
    step(&p.comp, 16.0);
    p.assert_applied("retro, both answered");
}

/// A frozen client holds only the change it is part of: a resize on another workspace applies as
/// soon as its own clients answer.
#[test]
fn a_frozen_client_never_holds_another_workspace() {
    let comp = compositor();
    let ok = |cmd: &str| {
        let reply = comp.run_command(cmd);
        assert!(!reply.contains("\"success\": false"), "{cmd}: {reply}");
    };
    ok("workspace 2");
    let (mut c, idc) = open(&comp, "c", RED, &mut []);
    let (mut d, idd) = open(&comp, "d", GREEN, &mut [&mut c]);
    master_and_stack(&comp);
    ok("workspace 1");
    let (mut a, ida) = open(&comp, "a", RED, &mut []);
    let (mut b, _) = open(&comp, "b", GREEN, &mut [&mut a]);
    master_and_stack(&comp);

    // Workspace 1: both resize, and the left client never answers.
    ok(WIDER);
    answer(&mut b, GREEN);
    receive(&mut a);
    step(&comp, 16.0);
    assert!(held(&inspect(&comp)).contains(&ida));

    // Workspace 2: both resize and answer at once.
    ok("workspace 2");
    let state = inspect(&comp);
    let before = (drawn(&state, idc).unwrap(), drawn(&state, idd).unwrap());
    ok(WIDER);
    answer(&mut c, RED);
    answer(&mut d, GREEN);
    step(&comp, 16.0);
    let state = inspect(&comp);
    let h = held(&state);
    assert!(
        !h.contains(&idc) && !h.contains(&idd),
        "workspace 2 applied: {state}"
    );
    assert!(
        h.contains(&ida),
        "workspace 1 still waits for its frozen client: {state}"
    );
    let after = (drawn(&state, idc).unwrap(), drawn(&state, idd).unwrap());
    assert!(
        (after.0[2] - before.0[2]).abs() > 50.0 && (after.1[2] - before.1[2]).abs() > 50.0,
        "{before:?} -> {after:?}"
    );
}

/// A client that let a transaction time out is not waited for again until it has answered its
/// latest configure: a hung app costs one hold, not one per action. Each later action (and each
/// step of a drag beside it) moves as soon as the clients that do answer have answered.
#[test]
fn a_hung_client_costs_one_hold_not_one_per_action() {
    let mut p = pair_resized();
    answer(&mut p.b, GREEN);
    step(&p.comp, 210.0);
    let state = inspect(&p.comp);
    assert!(held(&state).is_empty(), "the first hold timed out: {state}");

    // Drag-like steps: ten resizes, each answered by the right client only.
    for i in 0..10 {
        let before = p.rects();
        let cmd = if i % 2 == 0 {
            "poise_layout master_ratio +2"
        } else {
            "poise_layout master_ratio -1"
        };
        let reply = p.comp.run_command(cmd);
        assert!(!reply.contains("\"success\": false"), "{reply}");
        answer(&mut p.b, GREEN);
        step(&p.comp, 16.0);
        let state = inspect(&p.comp);
        assert!(
            !held(&state).contains(&p.ida),
            "step {i}: the hung client is not waited for again: {state}"
        );
        assert_ne!(p.rects(), before, "step {i}: moved within one frame");
    }
}

/// A client that catches up (acks its latest configure and commits) is waited for again.
#[test]
fn a_client_that_recovers_is_waited_for_again() {
    let mut p = pair_resized();
    answer(&mut p.b, GREEN);
    step(&p.comp, 210.0);
    // A change while it is behind does not wait for it.
    p.comp.run_command("poise_layout master_ratio +2");
    answer(&mut p.b, GREEN);
    step(&p.comp, 16.0);
    assert!(held(&inspect(&p.comp)).is_empty());
    // It recovers: it answers its latest configure.
    answer(&mut p.a, RED);
    step(&p.comp, 16.0);
    // The next change waits for it again.
    p.comp.run_command("poise_layout master_ratio +2");
    answer(&mut p.b, GREEN);
    step(&p.comp, 16.0);
    let state = inspect(&p.comp);
    assert!(held(&state).contains(&p.ida), "waited for again: {state}");
    answer(&mut p.a, RED);
    step(&p.comp, 16.0);
    assert!(held(&inspect(&p.comp)).is_empty());
}

#[test]
fn a_second_press_before_the_client_answered_shows_at_once() {
    let mut p = pair_resized();
    answer(&mut p.b, GREEN);
    step(&p.comp, 52.0);
    p.assert_applied("the first press, past the hold");
    let first = p.rects();
    // The left client still owes its answer: the next press is continuous.
    let reply = p.comp.run_command(WIDER);
    assert!(!reply.contains("\"success\": false"), "{reply}");
    answer(&mut p.b, GREEN);
    step(&p.comp, 1.0);
    let state = inspect(&p.comp);
    assert!(held(&state).is_empty(), "nothing held: {state}");
    assert_ne!(p.rects(), first, "the second press shows in the next frame");
}

#[test]
fn a_pointer_drag_of_a_window_that_never_answers_follows_the_pointer() {
    let comp = compositor();
    let (mut a, ida) = open(&comp, "a", RED, &mut []);
    let reply = comp
        .run_command(r#"[app_id="a"] floating enable, resize set 400 300, move position 300 200"#);
    assert!(!reply.contains("\"success\": false"), "{reply}");
    answer(&mut a, RED);
    step(&comp, 100.0);
    let start = drawn(&inspect(&comp), ida).unwrap();
    let mut ptr = InputTestClient::connect(&comp.wayland_socket);
    ptr.create_virtual_pointer();
    ptr.virtual_pointer_motion_absolute(700, 500, W, H);
    step(&comp, 1.0);
    // The client asks to be resized from its corner, then never answers again.
    let seat = a.state.seat.clone().expect("seat");
    a.state.toplevel.as_ref().expect("toplevel").resize(
        &seat,
        1,
        wayland_protocols::xdg::shell::client::xdg_toplevel::ResizeEdge::BottomRight,
    );
    let _ = a.queue.flush();
    step(&comp, 1.0);
    for i in 1..=3u32 {
        ptr.virtual_pointer_motion_absolute(700 + 20 * i, 500 + 10 * i, W, H);
        step(&comp, 1.0);
        let state = inspect(&comp);
        let now = drawn(&state, ida).unwrap();
        assert!(held(&state).is_empty(), "step {i}: nothing held: {state}");
        let grown = (now[2] - start[2], now[3] - start[3]);
        assert!(
            (grown.0 - f64::from(20 * i)).abs() < 0.5 && (grown.1 - f64::from(10 * i)).abs() < 0.5,
            "step {i}: drawn at the pointer in the next frame, unanswered: {now:?}"
        );
    }
    let state = inspect(&comp);
    assert!(
        state["settle_held"].as_array().is_some_and(Vec::is_empty),
        "{state}"
    );
    ptr.virtual_pointer_button(0x110, false);
}
