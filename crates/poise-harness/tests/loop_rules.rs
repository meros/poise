//! The loop (docs/internals/ENGINE_AND_SHELL.md, "The loop"): what changes nothing in the world draws
//! nothing and rebuilds nothing, and what does change is still drawn.
//!
//! The counters are process-wide (`poise_backend::counters`), so the tests here take turns.

use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use poise_backend::counters::{FRAMES, PAINT_ORDERS, SCENE_SYNCS};
use poise_harness::input_client::InputTestClient;
use poise_harness::{HeadlessCompositor, WaylandTestClient};

static SERIAL: Mutex<()> = Mutex::new(());

fn counts() -> (u64, u64) {
    (
        FRAMES.load(Ordering::Relaxed),
        SCENE_SYNCS.load(Ordering::Relaxed),
    )
}

/// A compositor with one mapped window that has come to rest.
fn one_window() -> (HeadlessCompositor, WaylandTestClient) {
    let comp = HeadlessCompositor::start(1280, 720);
    let mut client = WaylandTestClient::connect(&comp.wayland_socket);
    client.open_toplevel("loop", "loop-rules");
    client.wait_for_size((1280, 720));
    client.commit_solid_shm_buffer(0xFF20_4080);
    rest(&mut client);
    (comp, client)
}

/// Pump until a whole pause passes without a frame or a scene rebuild.
fn rest(client: &mut WaylandTestClient) {
    let mut before = counts();
    for _ in 0..50 {
        client.pump(Duration::from_millis(150));
        let now = counts();
        if now == before {
            return;
        }
        before = now;
    }
    panic!("the compositor does not come to rest");
}

#[test]
fn a_commit_that_only_asks_for_a_frame_draws_nothing_and_is_answered() {
    let _turn = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (_comp, mut client) = one_window();
    let (frames, syncs) = counts();
    for n in 1..=20 {
        client.request_frame();
        assert_eq!(
            client.wait_for_frames(n),
            n,
            "frame callback {n} was not answered"
        );
    }
    let (frames_after, syncs_after) = counts();
    assert_eq!(
        frames_after - frames,
        0,
        "a commit without a buffer has nothing to draw"
    );
    assert_eq!(
        syncs_after - syncs,
        0,
        "a commit without a buffer rebuilds no scene"
    );
}

#[test]
fn a_new_buffer_of_the_same_size_is_drawn_without_a_scene_rebuild() {
    let _turn = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (_comp, mut client) = one_window();
    let (frames, syncs) = counts();
    for (n, argb) in [0xFF30_6090_u32, 0xFF40_70A0, 0xFF50_80B0]
        .into_iter()
        .enumerate()
    {
        client.commit_solid_shm_buffer_damaged(argb, (10, 10, 20, 20));
        rest(&mut client);
        let (frames_now, _) = counts();
        assert!(
            frames_now - frames > n as u64,
            "damaged buffer {n} was not drawn"
        );
    }
    let (_, syncs_after) = counts();
    assert_eq!(
        syncs_after - syncs,
        0,
        "a buffer of the same size changes nothing in the world"
    );
}

#[test]
fn a_new_buffer_makes_the_paint_order_once() {
    let _turn = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (_comp, mut client) = one_window();
    let orders = PAINT_ORDERS.load(Ordering::Relaxed);
    for argb in [0xFF30_6090_u32, 0xFF40_70A0, 0xFF50_80B0] {
        client.commit_solid_shm_buffer_damaged(argb, (10, 10, 20, 20));
        rest(&mut client);
    }
    assert_eq!(
        PAINT_ORDERS.load(Ordering::Relaxed) - orders,
        3,
        "the commit makes it, and the frame draws with that one"
    );
}

#[test]
fn a_new_buffer_of_another_size_is_drawn() {
    let _turn = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (_comp, mut client) = one_window();
    let (frames, _) = counts();
    client.commit_rgba_shm_buffer(64, 32, &[0x80; 64 * 32 * 4]);
    rest(&mut client);
    let (frames_after, _) = counts();
    // It takes the full pass (the shape of the content changed), but the look reads nothing of
    // the buffer's size, so whether it rebuilds is its own business.
    assert!(frames_after > frames, "a buffer of another size is drawn");
}

#[test]
fn pointer_motion_over_a_window_rebuilds_nothing() {
    let _turn = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (comp, mut client) = one_window();
    // The first motion enters the window; what is measured is motion inside it.
    let _ = comp.run_command("poise_motion_abs 100 100");
    rest(&mut client);
    let (frames, syncs) = counts();
    for step in 0..40 {
        let x = 120 + step * 7;
        let _ = comp.run_command(&format!("poise_motion_abs {x} 300"));
    }
    rest(&mut client);
    let (frames_after, syncs_after) = counts();
    assert_eq!(syncs_after - syncs, 0, "plain motion rebuilds no scene");
    assert_eq!(frames_after - frames, 0, "plain motion draws nothing");
    assert!(
        client
            .state
            .pointer_events
            .iter()
            .filter(|e| matches!(e, poise_harness::RecordedPointerEvent::Motion { .. }))
            .count()
            >= 40,
        "the client still gets every motion"
    );
}

#[test]
fn a_window_on_a_hidden_workspace_damages_nothing_and_gets_no_frame_callbacks() {
    let _turn = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (comp, mut client) = one_window();
    let _ = comp.run_command("workspace 2");
    let mut shown = WaylandTestClient::connect(&comp.wayland_socket);
    shown.open_toplevel("shown", "loop-rules");
    shown.wait_for_size((1280, 720));
    shown.commit_solid_shm_buffer(0xFF80_4020);
    rest(&mut client);
    shown.pump(Duration::from_millis(50));

    let (frames, syncs) = counts();
    client.commit_solid_shm_buffer(0xFF10_1010);
    client.request_frame();
    rest(&mut client);
    let (frames_after, syncs_after) = counts();
    assert_eq!(frames_after - frames, 0, "nothing of it is on screen");
    assert_eq!(syncs_after - syncs, 0, "nothing in the world changed");
    assert_eq!(
        client.frames_after(Duration::from_millis(300)),
        0,
        "frame callbacks go only to windows that are drawn"
    );

    // Shown again: drawn, and its callback is answered, which need not wait for the frame.
    let _ = comp.run_command("workspace 1");
    assert_eq!(client.wait_for_frames(1), 1);
    rest(&mut client);
    let (frames_shown, _) = counts();
    assert!(frames_shown > frames_after, "the switch is drawn");
}

#[test]
fn a_change_of_focus_still_redraws() {
    let _turn = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut config = poise_config::PoiseConfig::default();
    config.layout.inner_gap = 0.0;
    config.layout.outer_gap = 0.0;
    config.appearance.border_width = 2.0;
    config.appearance.animate_layout = false;
    config.xwayland = poise_config::XwaylandMode::Disable;
    let comp = HeadlessCompositor::start_with_config(1280, 720, config);
    let mut client = WaylandTestClient::connect(&comp.wayland_socket);
    client.open_toplevel("first", "loop-rules");
    client.pump(Duration::from_millis(100));
    client.commit_solid_shm_buffer(0xFF20_4080);
    rest(&mut client);
    let mut second = WaylandTestClient::connect(&comp.wayland_socket);
    second.open_toplevel("second", "loop-rules");
    second.pump(Duration::from_millis(100));
    second.commit_solid_shm_buffer(0xFF60_6060);
    client.pump(Duration::from_millis(50));
    client.commit_solid_shm_buffer(0xFF20_4080);
    second.pump(Duration::from_millis(50));
    rest(&mut client);
    let (frames, syncs) = counts();
    let _ = comp.run_command("focus left");
    rest(&mut client);
    let (frames_after, syncs_after) = counts();
    assert!(syncs_after > syncs, "a focus change is a new desktop");
    assert!(frames_after > frames, "and it is drawn");
}

#[test]
fn a_panel_that_draws_a_new_frame_keeps_its_place_without_a_rebuild() {
    use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::Anchor;

    let _turn = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (comp, mut client) = one_window();
    let mut bar = WaylandTestClient::connect(&comp.wayland_socket);
    bar.open_layer_surface_anchored(
        "loop-bar",
        Anchor::Top | Anchor::Left | Anchor::Right,
        0,
        40,
        40,
    );
    client.wait_for_size((1280, 680));
    client.commit_solid_shm_buffer(0xFF20_4080);
    bar.pump(Duration::from_millis(50));
    rest(&mut client);
    let configures = client.state.configure_count;

    let (frames, syncs) = counts();
    for argb in [0xFF11_2233_u32, 0xFF22_3344, 0xFF33_4455] {
        bar.commit_solid_shm_buffer(argb);
        rest(&mut client);
    }
    let (frames_after, syncs_after) = counts();
    assert!(
        frames_after - frames >= 3,
        "each frame of the panel is drawn"
    );
    assert_eq!(syncs_after - syncs, 0, "the panel's place did not change");
    assert_eq!(
        client.state.configure_count, configures,
        "the window under it is not configured again"
    );
}

#[test]
fn a_window_that_fades_in_is_drawn_to_the_end_without_help() {
    /// Much longer than the pause [`rest`] waits for, so a loop that stops early is caught.
    const FADE: Duration = Duration::from_secs(1);
    let _turn = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut config = poise_config::PoiseConfig::default();
    config.appearance.animate_layout = true;
    config.appearance.animation_duration_ms = FADE.as_secs_f32() * 1000.0;
    // As a config file sets it: the look has a time of its own.
    config.appearance.explicit.animation_duration_ms = true;
    config.xwayland = poise_config::XwaylandMode::Disable;
    let comp = HeadlessCompositor::start_with_config(1280, 720, config);
    let mut client = WaylandTestClient::connect(&comp.wayland_socket);
    let (frames, _) = counts();
    let opened = Instant::now();
    // This commits the window's first buffer, which starts the fade, and nothing after it: no
    // more buffers, no frame callbacks, no input. The open animation is timed by the look, not a
    // scene spring, and its first frame is at opacity 0, so it damages nothing; the loop must
    // keep drawing it anyway. How many frames that takes is up to the machine: the fade follows
    // the clock, so a busy one draws fewer.
    client.open_toplevel("fade", "loop-rules");
    rest(&mut client);
    let rested = opened.elapsed();
    let (frames_after, _) = counts();
    assert!(frames_after > frames, "the fade is drawn");
    assert!(
        rested >= FADE,
        "the loop came to rest {rested:?} after the window opened, before the fade was over"
    );
    // A fade that stopped short would jump to its end in this pass, and that would be drawn.
    let _ = comp.run_command("poise_tick 0");
    rest(&mut client);
    assert_eq!(
        counts().0,
        frames_after,
        "the last frame the loop drew by itself shows the window at the end of its fade"
    );
}

#[test]
fn motions_while_a_window_fades_in_draw_no_frames_of_their_own() {
    /// Long enough that every motion below lands inside the fade.
    const FADE: Duration = Duration::from_secs(3);
    const MOTIONS: u64 = 60;
    let _turn = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut config = poise_config::PoiseConfig::default();
    config.appearance.animate_layout = true;
    config.appearance.animation_duration_ms = FADE.as_secs_f32() * 1000.0;
    config.appearance.explicit.animation_duration_ms = true;
    config.xwayland = poise_config::XwaylandMode::Disable;
    let comp = HeadlessCompositor::start_with_config(1280, 720, config);
    // As the bench's mouse does: virtual pointer motion, each in a dispatch of its own. (A
    // `poise_motion_abs` command is a shell call, which runs a pass of its own.)
    let mut client = InputTestClient::connect(&comp.wayland_socket);
    client.bind_pointer();
    client.create_virtual_pointer();
    client.virtual_pointer_motion_absolute(100, 100, 1280, 720);
    client.open_toplevel("fade");
    client.pump_for(Duration::from_millis(100));

    // The fade is drawn at the frame rate, and each frame looks again under the pointer. A
    // motion that ran a pass of its own moved the look to its time, which damaged the screen:
    // a 1000 Hz mouse drew a frame for each event.
    let (frames, _) = counts();
    let started = Instant::now();
    for step in 0..MOTIONS {
        let x = 120 + step as u32 * 7;
        client.virtual_pointer_motion_absolute(x, 300, 1280, 720);
    }
    let took = started.elapsed();
    let frames = counts().0 - frames;
    assert!(
        took < FADE,
        "the motions took {took:?}, longer than the fade"
    );
    // One frame per 16.7 ms tick, and one more for a tick that was due as the motions began.
    let ticks = (took.as_secs_f64() * 60.0).ceil() as u64 + 1;
    assert!(
        frames <= ticks,
        "{MOTIONS} motions in {took:?} drew {frames} frames, more than the {ticks} ticks"
    );
    assert!(
        ticks < MOTIONS,
        "the motions took {took:?}, too slow to share frames, so this proves nothing"
    );
}

#[test]
fn a_focus_key_is_drawn_before_the_clock_moves() {
    let _turn = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let config = poise_config::PoiseConfig {
        xwayland: poise_config::XwaylandMode::Disable,
        ..poise_config::PoiseConfig::default()
    };
    // The clock stands still unless the test moves it: whatever is drawn after the key was
    // drawn in the pass the key ran, and not in a later one.
    let comp = HeadlessCompositor::start_with_manual_clock(1280, 720, config);
    let mut first = WaylandTestClient::connect(&comp.wayland_socket);
    first.open_toplevel("first", "loop-rules");
    first.pump(Duration::from_millis(100));
    first.commit_solid_shm_buffer(0xFF20_4080);
    let mut second = WaylandTestClient::connect(&comp.wayland_socket);
    second.open_toplevel("second", "loop-rules");
    second.pump(Duration::from_millis(100));
    second.commit_solid_shm_buffer(0xFF60_6060);
    first.pump(Duration::from_millis(50));
    first.commit_solid_shm_buffer(0xFF20_4080);
    second.pump(Duration::from_millis(50));
    // Every open and move to its end.
    comp.tick_ms(2000.0);
    rest(&mut first);

    let (frames, _) = counts();
    let _ = comp.run_command("focus left");
    rest(&mut first);
    let (frames_after, _) = counts();
    assert!(
        frames_after > frames,
        "the ring that moves with the focus shows a first step at once"
    );
}

#[test]
fn an_open_overview_draws_nothing_by_itself() {
    let _turn = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let config = poise_config::PoiseConfig {
        xwayland: poise_config::XwaylandMode::Disable,
        ..poise_config::PoiseConfig::default()
    };
    let comp = HeadlessCompositor::start_with_config(1280, 720, config);
    let mut client = WaylandTestClient::connect(&comp.wayland_socket);
    client.open_toplevel("loop", "loop-rules");
    client.commit_solid_shm_buffer(0xFF20_4080);
    // One that is put away stands in a row there.
    let mut away = WaylandTestClient::connect(&comp.wayland_socket);
    away.open_toplevel("away", "away");
    away.commit_solid_shm_buffer(0xFF80_4020);
    let _ = comp.run_command("[title=away] move scratchpad");
    let _ = comp.run_command("workspace 2");
    rest(&mut client);
    let (frames, _) = counts();
    let _ = comp.run_command("poise_overview open");
    rest(&mut client);
    let open = counts();
    assert!(open.0 > frames, "it is drawn as it opens");
    let state: serde_json::Value = serde_json::from_str(&comp.inspect("overview")).expect("json");
    let row = state["put_away"]["places"].as_array().map(Vec::len);
    assert_eq!(row, Some(1), "{state}");
    let open = counts();
    client.pump(Duration::from_secs(1));
    assert_eq!(counts(), open, "an open overview at rest draws nothing");
    let _ = comp.run_command("poise_overview close");
    rest(&mut client);
}
