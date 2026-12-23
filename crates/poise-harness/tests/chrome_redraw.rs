//! Tier 3: a small change Chrome commits is redrawn where it is on screen, on outputs at scale 2
//! and 1.5.
//!
//! Chrome draws a see-through shadow margin around its window and declares the real window with
//! `xdg_surface.set_window_geometry`, so Poise samples only part of the buffer. Text selection
//! and caret blinks then commit a few damaged pixels. Poise mapped that buffer damage onto the
//! screen as if the whole buffer were shown, which put it beside the change: the part that
//! changed was never redrawn and the old pixels stuck.
//!
//! The scene damage Poise redraws is what `zwlr_screencopy_frame_v1.copy_with_damage` reports,
//! so the test reads it there.

use std::io::Write;
use std::os::fd::AsFd;
use std::time::Duration;

use poise_config::PoiseConfig;
use poise_harness::capture::CaptureClient;
use poise_harness::{HeadlessCompositor, WaylandTestClient, wait};
use wayland_client::protocol::wl_shm;
use wayland_client::protocol::wl_surface::WlSurface;

/// Chrome's shadow margin, in logical pixels.
const MARGIN: i32 = 10;

fn flat_config() -> PoiseConfig {
    let mut config = PoiseConfig::default();
    config.appearance.look = poise_config::LookKind::Fx;
    config.layout.inner_gap = 0.0;
    config.layout.outer_gap = 0.0;
    config.appearance.border_width = 0.0;
    config.appearance.corner_radius = 0.0;
    config.appearance.animate_layout = false;
    config
}

fn desk(scale: &str) -> HeadlessCompositor {
    let comp = HeadlessCompositor::start_with_gles(1280, 720, flat_config(), true);
    let reply = comp.run_command(&format!("output HEADLESS-1 scale {scale}"));
    assert!(reply.contains("\"success\":true"), "{reply}");
    let want: f64 = scale.parse().unwrap();
    wait::wait_for("the output to take its scale", || {
        comp.get_outputs()
            .iter()
            .any(|o| (f64::from(o.scale) - want).abs() < 0.01)
    });
    comp
}

/// How a commit names what changed.
#[derive(Clone, Copy)]
enum Damage {
    /// `wl_surface.damage_buffer`, in buffer pixels.
    Buffer(i32, i32, i32, i32),
    /// `wl_surface.damage`, in surface-local logical coordinates.
    Surface(i32, i32, i32, i32),
}

/// Commit to `surface` a fresh `(bw, bh)` buffer of one colour with only `damage` damaged.
fn commit(
    client: &mut WaylandTestClient,
    surface: &WlSurface,
    (bw, bh): (i32, i32),
    argb: u32,
    damage: Damage,
) {
    let stride = bw * 4;
    let mut file = tempfile::NamedTempFile::new().expect("shm tempfile");
    let row: Vec<u8> = (0..bw).flat_map(|_| argb.to_ne_bytes()).collect();
    for _ in 0..bh {
        file.write_all(&row).expect("write shm");
    }
    file.flush().expect("flush shm");
    let qh = client.queue.handle();
    let shm = client.state.shm.as_ref().expect("wl_shm");
    let pool = shm.create_pool(file.as_file().as_fd(), stride * bh, &qh, ());
    let buffer = pool.create_buffer(0, bw, bh, stride, wl_shm::Format::Argb8888, &qh, ());
    surface.attach(Some(&buffer), 0, 0);
    match damage {
        Damage::Buffer(x, y, w, h) => surface.damage_buffer(x, y, w, h),
        Damage::Surface(x, y, w, h) => surface.damage(x, y, w, h),
    }
    surface.commit();
    pool.destroy();
    let _ = client.queue.roundtrip(&mut client.state);
    // The shm file only has to live until the compositor has read the buffer.
    client.pump(Duration::from_millis(60));
    drop(file);
}

/// Open a Chrome-like window filling the output: a buffer with a `MARGIN` shadow around the
/// window geometry, drawn at integer `buffer_scale`, or, when `fractional` is `Some(s)`, at
/// physical size with `buffer_scale` 1 and a `wp_viewport` destination of the logical size, as
/// Chrome does with `wp_fractional_scale_v1`. Returns the buffer size.
fn open_chrome(
    comp: &HeadlessCompositor,
    buffer_scale: i32,
    fractional: Option<f64>,
) -> (WaylandTestClient, (i32, i32)) {
    let mut chrome = WaylandTestClient::connect(&comp.wayland_socket);
    chrome.open_toplevel("chrome", "chrome");
    chrome.pump(Duration::from_millis(100));
    let (w, h) = chrome.state.last_configure_size.expect("configured");
    let (lw, lh) = (w + 2 * MARGIN, h + 2 * MARGIN);
    let size = match fractional {
        Some(s) => {
            let size = (
                (f64::from(lw) * s).ceil() as i32,
                (f64::from(lh) * s).ceil() as i32,
            );
            let qh = chrome.queue.handle();
            let vp = chrome
                .state
                .viewporter
                .as_ref()
                .expect("wp_viewporter")
                .get_viewport(chrome.state.surface.as_ref().unwrap(), &qh, ());
            vp.set_destination(lw, lh);
            chrome.state.viewport = Some(vp);
            size
        }
        None => (lw * buffer_scale, lh * buffer_scale),
    };
    let surface = chrome.state.surface.clone().unwrap();
    let xdg = chrome.state.xdg_surface.clone().unwrap();
    if let Some(serial) = chrome.state.pending_configure_serial.take() {
        xdg.ack_configure(serial);
    }
    xdg.set_window_geometry(MARGIN, MARGIN, w, h);
    surface.set_buffer_scale(buffer_scale);
    commit(
        &mut chrome,
        &surface,
        size,
        0xFFFF_FFFF,
        Damage::Buffer(0, 0, size.0, size.1),
    );
    (chrome, size)
}

/// Run `change` once to settle what is still pending from mapping the window, then arm
/// `copy_with_damage`, run `change` again, and return the damage the compositor reports for it,
/// in output pixels.
fn damage_of(cap: &mut CaptureClient, mut change: impl FnMut()) -> Vec<(i32, i32, i32, i32)> {
    change();
    cap.capture_wlr(None).expect("settling capture");
    let frame = cap.wlr_request(false, None);
    let (_, w, h, _) = cap.state.events.wlr_buffer.unwrap();
    let target = cap.create_shm_target(w, h, wl_shm::Format::Xrgb8888);
    frame.copy_with_damage(&target.buffer);
    assert!(
        !cap.holds_within(Duration::from_millis(200), |e| e.ready || e.failed),
        "copy_with_damage must wait for a change"
    );
    change();
    assert!(
        cap.wait_until(|e| e.ready || e.failed),
        "copy_with_damage must complete after the commit"
    );
    assert!(cap.state.events.ready, "frame failed");
    let damage = cap.state.events.damage.clone();
    frame.destroy();
    damage
}

/// Every output pixel of `want` lies inside one of the `damage` rects.
fn assert_covers(damage: &[(i32, i32, i32, i32)], want: (i32, i32, i32, i32), what: &str) {
    let (x0, y0, w, h) = want;
    let missed: Vec<(i32, i32)> = (y0..y0 + h)
        .flat_map(|y| (x0..x0 + w).map(move |x| (x, y)))
        .filter(|&(x, y)| {
            !damage
                .iter()
                .any(|&(dx, dy, dw, dh)| (dx..dx + dw).contains(&x) && (dy..dy + dh).contains(&y))
        })
        .collect();
    assert!(
        missed.is_empty(),
        "{what}: the change at {want:?} (output pixels) is not redrawn at {} pixels, first {:?}; \
         damage {damage:?}",
        missed.len(),
        missed.first()
    );
}

/// A selection highlight 40×20 logical pixels at (30, 30) in the window.
const CHANGE: (i32, i32, i32, i32) = (30, 30, 40, 20);

#[test]
fn window_damage_is_redrawn_where_it_is_at_scale_2() {
    let comp = desk("2");
    let (mut chrome, size) = open_chrome(&comp, 2, None);
    let surface = chrome.state.surface.clone().unwrap();
    let mut cap = CaptureClient::connect(&comp.wayland_socket);
    let (x, y, w, h) = CHANGE;
    let damage = damage_of(&mut cap, || {
        commit(
            &mut chrome,
            &surface,
            size,
            0xFF30_60C0,
            Damage::Buffer((x + MARGIN) * 2, (y + MARGIN) * 2, w * 2, h * 2),
        );
    });
    assert_covers(
        &damage,
        (x * 2, y * 2, w * 2, h * 2),
        "damage_buffer at scale 2",
    );
}

#[test]
fn window_damage_is_redrawn_where_it_is_at_fractional_scale_1_5() {
    let comp = desk("1.5");
    let (mut chrome, size) = open_chrome(&comp, 1, Some(1.5));
    let surface = chrome.state.surface.clone().unwrap();
    let mut cap = CaptureClient::connect(&comp.wayland_socket);
    let (x, y, w, h) = CHANGE;
    let damage = damage_of(&mut cap, || {
        commit(
            &mut chrome,
            &surface,
            size,
            0xFF30_60C0,
            Damage::Surface(x + MARGIN, y + MARGIN, w, h),
        );
    });
    assert_covers(
        &damage,
        (x * 3 / 2, y * 3 / 2, w * 3 / 2, h * 3 / 2),
        "wl_surface.damage at scale 1.5 with a viewport",
    );
}

/// Chrome's omnibox dropdown and other UI: a desynchronized `wl_subsurface` with its own viewport,
/// damaged with `wl_surface.damage`.
#[test]
fn desync_subsurface_damage_is_redrawn_where_it_is_at_fractional_scale_1_5() {
    let comp = desk("1.5");
    let (mut chrome, _) = open_chrome(&comp, 1, Some(1.5));
    let parent = chrome.state.surface.clone().unwrap();
    let qh = chrome.queue.handle();
    let child = chrome
        .state
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let sub = chrome
        .state
        .subcompositor
        .as_ref()
        .unwrap()
        .get_subsurface(&child, &parent, &qh, ());
    // Surface-local, so inside the shadow margin: (190, 90) in the window.
    sub.set_position(200, 100);
    sub.set_desync();
    let vp = chrome
        .state
        .viewporter
        .as_ref()
        .unwrap()
        .get_viewport(&child, &qh, ());
    vp.set_destination(100, 60);
    commit(
        &mut chrome,
        &child,
        (150, 90),
        0xFFFF_FFFF,
        Damage::Buffer(0, 0, 150, 90),
    );
    parent.commit();
    chrome.pump(Duration::from_millis(100));

    let mut cap = CaptureClient::connect(&comp.wayland_socket);
    let damage = damage_of(&mut cap, || {
        commit(
            &mut chrome,
            &child,
            (150, 90),
            0xFF30_60C0,
            Damage::Surface(10, 10, 30, 20),
        );
    });
    // (190 + 10, 90 + 10) logical in the window, which fills the output.
    assert_covers(
        &damage,
        (300, 150, 45, 30),
        "desync subsurface wl_surface.damage at scale 1.5",
    );
    drop(sub);
}
