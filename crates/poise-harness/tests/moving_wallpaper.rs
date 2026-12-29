//! A video as the wallpaper: a layer surface behind the windows that commits a new picture many
//! times a second. Only what shows of it is drawn again, and one that windows cover is not asked
//! for more pictures.

use std::time::Duration;

use poise_harness::capture::CaptureClient;
use poise_harness::common::{flat_config, run};
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use wayland_client::protocol::wl_shm::Format;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    Anchor, KeyboardInteractivity,
};

const SIZE: (i32, i32) = (1280, 720);

fn desk() -> HeadlessCompositor {
    HeadlessCompositor::start_with_gles(SIZE.0 as u32, SIZE.1 as u32, flat_config(), true)
}

fn video(comp: &HeadlessCompositor) -> WaylandTestClient {
    let mut video = WaylandTestClient::connect(&comp.wayland_socket);
    video.open_layer_surface_configured(
        Layer::Bottom,
        "video",
        Anchor::all(),
        (0, 0, 0, 0),
        (0, 0),
        -1,
        KeyboardInteractivity::None,
        None,
    );
    video.commit_solid_shm_buffer(0xFF20_3040);
    video
}

/// A window that says it is opaque all over.
fn window(comp: &HeadlessCompositor, name: &str) -> WaylandTestClient {
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel(name, name);
    app.pump(Duration::from_millis(50));
    let region = (app.state.compositor.as_ref().unwrap()).create_region(&app.queue.handle(), ());
    region.add(0, 0, SIZE.0, SIZE.1);
    let surface = app.state.surface.as_ref().unwrap();
    surface.set_opaque_region(Some(&region));
    app.commit_solid_shm_buffer(0xFFD0_3020);
    app.pump(Duration::from_millis(50));
    app
}

/// What the screen draws again after `change`, in pixels; none when nothing.
fn redrawn(cap: &mut CaptureClient, change: impl FnOnce()) -> Option<Vec<(i32, i32, i32, i32)>> {
    cap.capture_wlr(None).expect("settling capture");
    let frame = cap.wlr_request(false, None);
    let (_, w, h, _) = cap.state.events.wlr_buffer.unwrap();
    let target = cap.create_shm_target(w, h, Format::Xrgb8888);
    frame.copy_with_damage(&target.buffer);
    let still = Duration::from_millis(200);
    assert!(!cap.holds_within(still, |e| e.ready || e.failed));
    change();
    let drawn = cap.holds_within(Duration::from_millis(600), |e| e.ready || e.failed);
    let damage = drawn.then(|| cap.state.events.damage.clone());
    frame.destroy();
    damage
}

/// The same for the next picture of `video`.
fn next_picture(
    cap: &mut CaptureClient,
    video: &mut WaylandTestClient,
) -> Option<Vec<(i32, i32, i32, i32)>> {
    video.commit_solid_shm_buffer(0xFF40_3020);
    redrawn(cap, || video.commit_solid_shm_buffer(0xFF20_3040))
}

#[test]
fn only_what_shows_of_it_is_drawn_again() {
    let comp = desk();
    let mut video = video(&comp);
    let mut cap = CaptureClient::connect(&comp.wayland_socket);
    let all = next_picture(&mut cap, &mut video).expect("an empty desktop shows it");
    assert_eq!(all, [(0, 0, SIZE.0, SIZE.1)]);

    let mut app = window(&comp, "app");
    // It draws the size that it was told last.
    let draw = |app: &mut WaylandTestClient| {
        app.pump(Duration::from_millis(50));
        app.commit_solid_shm_buffer(0xFFD0_3020);
    };
    run(&comp, "[app_id=app] floating enable");
    run(&comp, "[app_id=app] resize set 640 720");
    run(&comp, "[app_id=app] move position 0 0");
    draw(&mut app);
    let half = next_picture(&mut cap, &mut video).expect("half of it shows");
    let left = half.iter().map(|r| r.0).min().unwrap();
    assert!((600..=640).contains(&left), "{half:?}");

    run(&comp, "[app_id=app] floating disable");
    draw(&mut app);
    assert_eq!(
        next_picture(&mut cap, &mut video),
        None,
        "all of it is covered"
    );
}

#[test]
fn a_covered_one_is_asked_for_no_more_until_it_shows() {
    let comp = desk();
    let mut video = video(&comp);
    video.request_frame();
    assert_eq!(video.wait_for_frames(1), 1, "an empty desktop shows it");

    let app = window(&comp, "app");
    video.request_frame();
    // One frame that was on its way may still come.
    let covered = video.frames_after(Duration::from_millis(300));
    video.request_frame();
    let later = video.frames_after(Duration::from_millis(500));
    assert_eq!(later, covered, "asked for a picture that nobody sees");

    drop(app);
    assert!(
        video.wait_for_frames(covered + 1) > covered,
        "it goes on when it shows again"
    );
}

/// The video went on beneath the window, and none of it was drawn there.
#[test]
fn a_window_that_lets_light_through_from_now_on_is_drawn_with_what_is_behind_it() {
    let comp = desk();
    let mut video = video(&comp);
    let app = window(&comp, "app");
    let mut cap = CaptureClient::connect(&comp.wayland_socket);
    assert_eq!(next_picture(&mut cap, &mut video), None);
    let damage = redrawn(&mut cap, || {
        let surface = app.state.surface.as_ref().unwrap();
        surface.set_opaque_region(None);
        surface.commit();
        app.queue.flush().unwrap();
    });
    assert_eq!(damage, Some(vec![(0, 0, SIZE.0, SIZE.1)]));
}
