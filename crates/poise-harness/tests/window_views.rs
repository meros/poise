//! Tier 3: a client shows a window inside its own surface with `poise_window_view_v1`, and Poise
//! draws it there: where, how much of it and how round the client says, at the pace of the window,
//! and in no shared picture when the window is private.
//!
//! `VIEW_FRAMES=<dir>` keeps the pictures as PNG.

use std::time::Duration;

use poise_config::{PoiseConfig, WallpaperConfig, XwaylandMode};
use poise_harness::common::{find_app, flat_config, lock, run, two_scale_desk, unlock};
use poise_harness::hosted::HostedDesk;
use poise_harness::taker::Taker;
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use poise_render::RgbaFrame;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    Anchor, KeyboardInteractivity,
};

const W: u32 = 640;
const H: u32 = 400;
const PANEL: u32 = 0xFF80_8080;
const RED: u32 = 0xFFE0_1818;
const GREEN: u32 = 0xFF20_A030;
const WHITE: u32 = 0xFFFF_FFFF;
/// Long enough for several frames at 60 Hz.
const A_WHILE: Duration = Duration::from_millis(250);

fn config() -> PoiseConfig {
    PoiseConfig {
        xwayland: XwaylandMode::Disable,
        wallpaper: WallpaperConfig {
            path: Some("#2828e6".into()),
            mode: "solid_color".to_string(),
        },
        ..flat_config()
    }
}

fn desk() -> HeadlessCompositor {
    HeadlessCompositor::start_with_gles(W, H, config(), true)
}

/// A picture of `w` x `h` whose left half is red and whose right half is green.
fn halves(w: u32, h: u32) -> Vec<u8> {
    let px = |argb: u32| {
        let [a, r, g, b] = argb.to_be_bytes();
        [r, g, b, a]
    };
    (0..h)
        .flat_map(|_| (0..w).flat_map(|x| px(if x < w / 2 { RED } else { GREEN })))
        .collect()
}

/// A window red at the left and green at the right, on a workspace that does not show, and its
/// identifier.
fn hidden_window(comp: &HeadlessCompositor) -> (WaylandTestClient, String) {
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("video", "video");
    app.pump_until(|s| s.configure_count > 0);
    app.commit_rgba_shm_buffer(W, H, &halves(W, H));
    app.pump(Duration::from_millis(40));
    let tree = comp.get_tree();
    let node = find_app(&tree, "video").expect("the window");
    let id = node.foreign_toplevel_identifier.clone().expect("its name");
    run(comp, "move container to workspace 2");
    app.pump(Duration::from_millis(40));
    (app, id)
}

fn panel(socket: &std::path::Path, w: u32, h: u32) -> WaylandTestClient {
    let mut panel = WaylandTestClient::connect(socket);
    panel.open_layer_surface_configured(
        Layer::Top,
        "panel",
        Anchor::Top | Anchor::Left,
        (0, 0, 0, 0),
        (w, h),
        0,
        KeyboardInteractivity::None,
        None,
    );
    panel.commit_solid_shm_buffer(PANEL);
    panel
}

fn shot(comp: &HeadlessCompositor, name: &str) -> RgbaFrame {
    comp.tick_ms(16.0);
    let frame = comp.capture();
    keep(name, &frame);
    frame
}

fn keep(name: &str, frame: &RgbaFrame) {
    if let Some(dir) = std::env::var_os("VIEW_FRAMES") {
        let test = std::thread::current().name().unwrap_or("t").to_string();
        let file = format!("{}-{name}.png", test.replace("::", "-"));
        let path = std::path::Path::new(&dir).join(file);
        frame.save_png(path).expect("save");
    }
}

fn near(px: [u8; 4], argb: u32) -> bool {
    let [_, r, g, b] = argb.to_be_bytes();
    px.iter().zip([r, g, b]).all(|(a, b)| a.abs_diff(b) < 12)
}

#[track_caller]
fn at(frame: &RgbaFrame, x: u32, y: u32, argb: u32) {
    let px = frame.pixel(x, y);
    assert!(near(px, argb), "at {x},{y}: {px:?}, want {argb:08X}");
}

#[test]
fn a_hidden_window_shows_where_the_client_says() {
    let comp = desk();
    let (mut app, id) = hidden_window(&comp);
    let mut panel = panel(&comp.wayland_socket, 320, 200);
    let view = panel.add_view(&id, [20.0, 10.0, 160.0, 100.0]);
    panel.queue.roundtrip(&mut panel.state).unwrap();
    let before = shot(&comp, "before");
    at(&before, 60, 60, PANEL);

    // It comes with the commit of the panel, and the panel draws nothing for it.
    panel.commit_surface();
    let frame = shot(&comp, "shown");
    for (x, y, argb) in [
        (18, 60, PANEL),
        (22, 12, RED),
        (22, 107, RED),
        (97, 60, RED),
        (103, 60, GREEN),
        (177, 12, GREEN),
        (177, 107, GREEN),
        (182, 60, PANEL),
        (100, 8, PANEL),
        (100, 112, PANEL),
    ] {
        at(&frame, x, y, argb);
    }

    // A new picture of the window, and nobody but the window did anything.
    app.commit_solid_shm_buffer(WHITE);
    at(&shot(&comp, "live"), 60, 60, WHITE);

    // Somewhere else, then gone.
    view.set_destination(200.0, 100.0, 64.0, 40.0);
    panel.commit_surface();
    let frame = shot(&comp, "moved");
    at(&frame, 60, 60, PANEL);
    at(&frame, 230, 120, WHITE);
    view.destroy();
    panel.queue.roundtrip(&mut panel.state).unwrap();
    at(&shot(&comp, "not yet"), 230, 120, WHITE);
    panel.commit_surface();
    at(&shot(&comp, "gone"), 230, 120, PANEL);
}

#[test]
fn a_part_of_a_window_with_a_radius_for_each_corner() {
    let comp = desk();
    let (_app, id) = hidden_window(&comp);
    let mut panel = panel(&comp.wayland_socket, 320, 200);
    let view = panel.add_view(&id, [20.0, 20.0, 100.0, 100.0]);
    // Red at the left fifth, green in the rest.
    view.set_source(300.0, 50.0, 100.0, 100.0);
    view.set_corner_radii(30.0, 0.0, 12.0, 0.0);
    panel.commit_surface();
    let frame = shot(&comp, "part");
    at(&frame, 21, 21, PANEL);
    at(&frame, 27, 27, PANEL);
    at(&frame, 32, 32, RED);
    at(&frame, 118, 21, GREEN);
    at(&frame, 118, 118, PANEL);
    at(&frame, 113, 113, GREEN);
    at(&frame, 21, 118, RED);
    at(&frame, 37, 70, RED);
    at(&frame, 43, 70, GREEN);
}

#[test]
fn a_view_covers_its_place_and_is_never_stretched() {
    let comp = desk();
    let (_app, id) = hidden_window(&comp);
    let mut panel = panel(&comp.wayland_socket, 320, 200);
    // 640 x 400 into a square: scaled by a quarter, the last 60 px at the right are cut.
    panel.add_view(&id, [0.0, 0.0, 100.0, 100.0]);
    // Cut by the edge of the panel, and nothing beside it.
    panel.add_view(&id, [240.0, 150.0, 160.0, 100.0]);
    panel.commit_surface();
    let frame = shot(&comp, "cover");
    at(&frame, 77, 50, RED);
    at(&frame, 83, 50, GREEN);
    at(&frame, 103, 50, PANEL);
    at(&frame, 317, 180, RED);
    at(&frame, 324, 180, 0xFF28_28E6);
    at(&frame, 300, 205, 0xFF28_28E6);
}

#[test]
fn subsurfaces_show_in_their_place() {
    let comp = desk();
    let (mut app, id) = hidden_window(&comp);
    app.attach_child_subsurface(160, 100, 80, 80);
    let mut panel = panel(&comp.wayland_socket, 320, 200);
    panel.add_view(&id, [0.0, 0.0, 160.0, 100.0]);
    panel.commit_surface();
    let frame = shot(&comp, "part");
    at(&frame, 37, 35, RED);
    at(&frame, 43, 28, WHITE);
    at(&frame, 57, 42, WHITE);
    at(&frame, 63, 35, RED);
}

#[test]
fn a_view_fades_and_hides_with_its_surface() {
    let comp = desk();
    let (_app, id) = hidden_window(&comp);
    let mut panel = panel(&comp.wayland_socket, 320, 200);
    panel.add_view(&id, [0.0, 0.0, 160.0, 100.0]);
    panel.commit_surface();
    let full = shot(&comp, "full").pixel(40, 50);
    panel.set_alpha_multiplier(0.5);
    panel.commit_surface();
    let half = shot(&comp, "half").pixel(40, 50);
    assert!(half[0] < full[0] - 10 && half[2] > full[2] + 10, "{half:?}");
    panel.set_alpha_multiplier(1.0);
    panel.hide_layer_surface();
    at(&shot(&comp, "hidden"), 40, 50, 0xFF28_28E6);
}

/// Lines one pixel wide are an even grey when the window is small, and not a pattern of their own.
#[test]
fn a_small_view_does_not_shimmer() {
    let comp = desk();
    let (mut app, id) = hidden_window(&comp);
    let lines: Vec<u8> = (0..W * H)
        .flat_map(|i| {
            if (i % W) % 3 == 0 {
                [255; 4]
            } else {
                [0, 0, 0, 255]
            }
        })
        .collect();
    app.commit_rgba_shm_buffer(W, H, &lines);
    let mut panel = panel(&comp.wayland_socket, 320, 200);
    panel.add_view(&id, [10.0, 10.0, 96.0, 60.0]);
    panel.commit_surface();
    let frame = shot(&comp, "lines");
    let row: Vec<u8> = (14..102).map(|x| frame.pixel(x, 40)[0]).collect();
    let (min, max) = (row.iter().min().unwrap(), row.iter().max().unwrap());
    assert!(max - min < 30, "{row:?}");
    assert!(*min > 60, "{row:?}");
}

#[test]
fn a_private_window_is_covered_in_a_share_and_the_panel_is_not() {
    let comp = desk();
    let (_app, id) = hidden_window(&comp);
    run(&comp, "[app_id=video] poise_private on");
    let mut panel = panel(&comp.wayland_socket, 320, 200);
    let view = panel.add_view(&id, [0.0, 0.0, 160.0, 100.0]);
    view.set_corner_radii(20.0, 20.0, 20.0, 20.0);
    panel.commit_surface();
    at(&shot(&comp, "own"), 40, 50, RED);
    let mut portal = Taker::portal(&comp.wayland_socket);
    let shared = portal.take("screen");
    keep("shared", &shared);
    at(&shared, 40, 50, 0xFF3B_3B40);
    at(&shared, 120, 50, 0xFF3B_3B40);
    at(&shared, 1, 1, PANEL);
    at(&shared, 200, 50, PANEL);
    // A screenshot shows it, but not when the window is kept out of those too.
    let mut shot_of = Taker::start(&comp.wayland_socket);
    at(&shot_of.take("screen"), 40, 50, RED);
    run(&comp, "[app_id=video] poise_private always");
    let mut shot_of = Taker::start(&comp.wayland_socket);
    at(&shot_of.take("screen"), 40, 50, 0xFF3B_3B40);
    at(&shot(&comp, "always"), 40, 50, RED);
}

#[test]
fn nothing_of_a_view_shows_under_the_lock() {
    let comp = HeadlessCompositor::start_with_gles(W, H, config(), false);
    let (mut app, id) = hidden_window(&comp);
    let mut panel = panel(&comp.wayland_socket, 320, 200);
    panel.add_view(&id, [0.0, 0.0, 160.0, 100.0]);
    panel.commit_surface();
    let mut shot_of = Taker::start(&comp.wayland_socket);
    at(&shot_of.take("screen"), 40, 50, RED);
    let mut locker = lock(&comp);
    let locked = shot_of.take("screen");
    let red = locked.data.chunks_exact(4).filter(|p| p[0] > 60);
    assert_eq!(red.count(), 0);
    // The window is not on the screen any more, so it does not draw either.
    app.pump(A_WHILE);
    let frames = app.state.frames_done;
    app.request_frame();
    assert_eq!(app.frames_after(A_WHILE), frames, "drew under the lock");
    unlock(&mut locker);
    assert_eq!(app.wait_for_frames(frames + 1), frames + 1);
    let mut shot_of = Taker::start(&comp.wayland_socket);
    at(&shot_of.take("screen"), 40, 50, RED);
}

#[test]
fn a_closed_window_leaves_its_view() {
    let comp = desk();
    let (app, id) = hidden_window(&comp);
    let mut panel = panel(&comp.wayland_socket, 320, 200);
    panel.add_view(&id, [0.0, 0.0, 160.0, 100.0]);
    // An unknown name is no error.
    panel.add_view("poise-nothing-1", [0.0, 100.0, 160.0, 100.0]);
    panel.commit_surface();
    at(&shot(&comp, "open"), 40, 50, RED);
    drop(app);
    for _ in 0..100 {
        if find_app(&comp.get_tree(), "video").is_none() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    comp.tick_ms(1000.0);
    at(&shot(&comp, "closed"), 40, 50, PANEL);
}

/// The old picture fades out over the new one, both at their own shape.
#[test]
fn a_window_that_changes_size_cross_fades() {
    let mut config = config();
    config.appearance.animate_layout = true;
    let comp = HeadlessCompositor::start_with_gles(W, H, config, true);
    let (mut app, id) = hidden_window(&comp);
    let mut panel = panel(&comp.wayland_socket, 320, 200);
    panel.add_view(&id, [0.0, 0.0, 160.0, 100.0]);
    panel.commit_surface();
    comp.tick_ms(1000.0);
    at(&shot(&comp, "old"), 40, 50, RED);

    // Half as wide: covering 160 px, its red half is 80 px wide, as before, and white is new.
    let mut new = halves(W / 2, H);
    new.chunks_exact_mut(4)
        .enumerate()
        .filter(|(i, _)| (*i as u32) % (W / 2) < 40)
        .for_each(|(_, px)| px.copy_from_slice(&[255; 4]));
    app.commit_rgba_shm_buffer(W / 2, H, &new);
    let mid = shot(&comp, "mid");
    let px = mid.pixel(10, 50);
    assert!(
        px[1] > 0x18 + 5 && px[1] < 250,
        "not between red and white: {px:?}"
    );
    at(&mid, 40, 50, RED);
    comp.tick_ms(1000.0);
    let end = shot(&comp, "end");
    at(&end, 10, 50, WHITE);
    at(&end, 40, 50, RED);
    at(&end, 120, 50, GREEN);
}

#[test]
fn a_window_draws_while_a_view_shows_it_and_not_for_a_hidden_one() {
    let comp = HeadlessCompositor::start_with_gles(W, H, config(), false);
    let (mut app, id) = hidden_window(&comp);
    let frames = app.state.frames_done;
    app.request_frame();
    assert_eq!(app.frames_after(A_WHILE), frames, "drew for nobody");

    let mut panel = panel(&comp.wayland_socket, 320, 200);
    panel.add_view(&id, [0.0, 0.0, 160.0, 100.0]);
    panel.commit_surface();
    // A new picture for every frame, and a frame for every picture.
    for i in 1..=30 {
        assert_eq!(app.wait_for_frames(frames + i), frames + i);
        app.draw(if i % 2 == 0 { RED } else { GREEN });
    }

    panel.hide_layer_surface();
    app.pump(A_WHILE);
    let frames = app.state.frames_done;
    app.request_frame();
    assert_eq!(app.frames_after(A_WHILE), frames, "drew for a hidden panel");
}

/// A panel on each output of a desk with two scales shows the same window.
#[test]
fn views_on_two_outputs_of_different_scales() {
    let comp = two_scale_desk();
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("video", "video");
    app.pump_until(|s| s.configure_count > 0);
    app.commit_solid_shm_buffer(RED);
    app.pump(Duration::from_millis(40));
    let tree = comp.get_tree();
    let node = find_app(&tree, "video").expect("the window");
    let id = node.foreign_toplevel_identifier.clone().expect("its name");
    run(&comp, "move container to workspace 7");
    let mut panels = Vec::new();
    for output in ["HEADLESS-1", "DP-1"] {
        run(&comp, &format!("focus output {output}"));
        let mut panel = panel(&comp.wayland_socket, 200, 100);
        panel.add_view(&id, [10.0, 10.0, 80.0, 60.0]);
        panel.commit_surface();
        panels.push(panel);
    }
    let frames = app.state.frames_done;
    app.request_frame();
    assert!(app.wait_for_frames(frames + 1) > frames);
}

#[test]
fn a_view_of_another_clients_mistakes() {
    let comp = desk();
    type Mistake = fn(&poise_harness::window_view_client::poise_window_view_v1::PoiseWindowViewV1);
    let mistakes: [Mistake; 4] = [
        |v| v.set_destination(0.0, 0.0, 0.0, 10.0),
        |v| v.set_source(0.0, 0.0, -1.0, 10.0),
        |v| v.set_corner_radii(0.0, -1.0, 0.0, 0.0),
        |v| v.set_destination(0.0, 0.0, 10.0, -5.0),
    ];
    for mistake in mistakes {
        let mut panel = panel(&comp.wayland_socket, 100, 100);
        let view = panel.add_view("x", [0.0, 0.0, 10.0, 10.0]);
        mistake(&view);
        assert!(panel.queue.roundtrip(&mut panel.state).is_err());
    }
    // Poise goes on, and a view may outlive its surface.
    let mut panel = panel(&comp.wayland_socket, 100, 100);
    let view = panel.add_view("x", [0.0, 0.0, 10.0, 10.0]);
    panel.commit_surface();
    panel.destroy_layer_surface();
    view.set_destination(1.0, 1.0, 5.0, 5.0);
    view.destroy();
    panel.queue.roundtrip(&mut panel.state).expect("no error");
}

#[test]
fn a_view_survives_a_live_switch() {
    let desk = HostedDesk::start_with(&["--probation", "0"], &["--gles"]);
    let mut app = WaylandTestClient::connect(&desk.wayland_socket);
    app.open_toplevel("video", "video");
    app.pump_until(|s| s.configure_count > 0);
    app.commit_solid_shm_buffer(RED);
    app.pump(Duration::from_millis(80));
    let names = desk.identifiers();
    let id = names.keys().next().expect("the window").clone();
    let _ = desk.command("move container to workspace 2");
    let mut panel = panel(&desk.wayland_socket, 320, 200);
    panel.add_view(&id, [0.0, 0.0, 160.0, 100.0]);
    panel.commit_surface();
    let shows = |frame: Option<RgbaFrame>| frame.is_some_and(|f| near(f.pixel(40, 50), RED));
    let wait = |app: &mut WaylandTestClient, panel: &mut WaylandTestClient, what: &str| {
        for _ in 0..50 {
            app.pump(Duration::from_millis(20));
            panel.pump(Duration::from_millis(20));
            if shows(desk.picture()) {
                return;
            }
        }
        panic!("{what}: no window in the panel");
    };
    wait(&mut app, &mut panel, "before");
    desk.kill_and_wait();
    wait(&mut app, &mut panel, "after");
}
