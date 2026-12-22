//! Tier 3: opening a second window on a workspace never draws the new window's border or focus
//! ring over the old window, which still shows its old size (dogfood #2).
//!
//! One window fills the workspace. A second one opens and takes the right half. Until the new
//! client has committed a buffer, the old window keeps its old rect (a toplevel that never maps
//! never takes space), and the new window's ring may only appear once the old window has shrunk
//! out of the new window's rect. Every captured frame in between is checked:
//! the new window's ring must never sit on top of the old window's content.

use std::time::{Duration, Instant};

use poise_config::PoiseConfig;
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use poise_math::Oklch;
use poise_render::RgbaFrame;
use tempfile::TempDir;

const RED: u32 = 0xFFD0_3020;
const GREEN: u32 = 0xFF20_C040;
const W: u32 = 1280;
const H: u32 = 720;
const BORDER: f32 = 6.0;
/// The new window's rect once both tile: the right half.
const NEW_X: u32 = W / 2;

fn focused_ring() -> Oklch {
    Oklch::new(0.80, 0.16, 300.0, 1.0)
}

fn compositor() -> HeadlessCompositor {
    let mut config = PoiseConfig {
        xwayland: poise_config::XwaylandMode::Disable,
        ..PoiseConfig::default()
    };
    config.layout.inner_gap = 0.0;
    config.layout.outer_gap = 0.0;
    config.appearance.border_width = BORDER;
    config.appearance.corner_radius = 0.0;
    config.appearance.focused_border = focused_ring();
    config.appearance.shadow.enabled = false;
    config.appearance.blur.enabled = false;
    HeadlessCompositor::start_with_gles(W, H, config, true)
}

fn close(px: [u8; 4], want: [u8; 3], tol: u8) -> bool {
    px[..3]
        .iter()
        .zip(want)
        .all(|(&got, want)| got.abs_diff(want) <= tol)
}

fn argb_rgb(argb: u32) -> [u8; 3] {
    [(argb >> 16) as u8, (argb >> 8) as u8, argb as u8]
}

fn ring_rgb() -> [u8; 3] {
    let s = focused_ring().to_linear_rgba().to_srgba();
    let q = |c: f32| (c.clamp(0.0, 1.0) * 255.0).round() as u8;
    [q(s.r), q(s.g), q(s.b)]
}

/// What one frame shows on the middle row inside the new window's final rect.
struct Look {
    /// The new window's left ring edge is drawn at its final place.
    ring: bool,
    /// The old window's content still covers part of the new window's rect.
    old_inside: bool,
    /// The new window's content is drawn.
    new_inside: bool,
}

fn look(frame: &RgbaFrame) -> Look {
    let y = H / 2;
    let ring = ring_rgb();
    let edge = NEW_X + (BORDER as u32) / 2;
    let interior = (NEW_X + 2 * BORDER as u32 + 4)..(W - 2 * BORDER as u32 - 4);
    Look {
        ring: close(frame.pixel(edge, y), ring, 40),
        old_inside: interior
            .clone()
            .step_by(4)
            .any(|x| close(frame.pixel(x, y), argb_rgb(RED), 24)),
        new_inside: interior
            .step_by(4)
            .any(|x| close(frame.pixel(x, y), argb_rgb(GREEN), 24)),
    }
}

fn settle(comp: &HeadlessCompositor) {
    for _ in 0..90 {
        comp.tick_ms(16.0);
    }
}

/// Open the first window, full size, and let it settle.
fn first(comp: &HeadlessCompositor) -> WaylandTestClient {
    let mut old = WaylandTestClient::connect(&comp.wayland_socket);
    old.open_toplevel("old", "old");
    old.commit_solid_shm_buffer(RED);
    old.pump(Duration::from_millis(40));
    settle(comp);
    old
}

/// Create the second toplevel and wait for its first configure without committing a buffer.
fn second_without_buffer(comp: &HeadlessCompositor) -> WaylandTestClient {
    let mut new = WaylandTestClient::connect(&comp.wayland_socket);
    let qh = new.queue.handle();
    let surface = new
        .state
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_surface(&qh, ());
    let xdg = new
        .state
        .wm_base
        .as_ref()
        .expect("xdg_wm_base")
        .get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg.get_toplevel(&qh, ());
    toplevel.set_title("new".into());
    toplevel.set_app_id("new".into());
    surface.commit();
    new.state.surface = Some(surface);
    new.state.xdg_surface = Some(xdg);
    new.state.toplevel = Some(toplevel);
    new.wait_for_configure();
    new
}

/// Capture frames every 16 ms of springs for `wall` (and at least `min_frames` frames), and fail
/// on any frame where the new window's ring overlaps the old window's content. Calls `between`
/// after each frame. Returns the last frame's look.
fn watch(
    comp: &HeadlessCompositor,
    dir: &TempDir,
    label: &str,
    wall: Duration,
    min_frames: usize,
    mut between: impl FnMut(usize),
) -> Look {
    let start = Instant::now();
    let mut i = 0;
    let mut last;
    loop {
        let (frame, _) = comp.capture_png(dir.path().join(format!("{label}-{i:03}.png")));
        last = look(&frame);
        assert!(
            !(last.ring && last.old_inside),
            "{label}: frame {i} ({} ms) draws the new window's ring at its final rect while the \
             old window's content still covers it",
            start.elapsed().as_millis()
        );
        between(i);
        i += 1;
        if i >= min_frames && start.elapsed() >= wall {
            break;
        }
        comp.tick_ms(16.0);
    }
    last
}

/// After the run: the layout applied, and the new window shows with its ring.
fn assert_applied(comp: &HeadlessCompositor, dir: &TempDir, label: &str, want_content: bool) {
    settle(comp);
    let (frame, _) = comp.capture_png(dir.path().join(format!("{label}-settled.png")));
    let l = look(&frame);
    assert!(l.ring, "{label}: the new window's ring shows once settled");
    assert!(
        !l.old_inside,
        "{label}: the old window shrank out of the new window's rect"
    );
    if want_content {
        assert!(l.new_inside, "{label}: the new window's content shows");
    }
}

#[test]
fn a_new_window_that_commits_at_once_never_rings_over_the_old_one() {
    let comp = compositor();
    let dir = TempDir::new().unwrap();
    let mut old = first(&comp);
    let mut new = second_without_buffer(&comp);
    new.commit_solid_shm_buffer(GREEN);
    let _ = watch(&comp, &dir, "fast", Duration::from_millis(300), 24, |_| {
        old.pump(Duration::from_millis(1))
    });
    // The old client acks its new size and commits it.
    old.commit_solid_shm_buffer(RED);
    let _ = watch(&comp, &dir, "fast-acked", Duration::ZERO, 12, |_| {});
    assert_applied(&comp, &dir, "fast", true);
}

#[test]
fn a_new_window_that_commits_late_never_rings_over_the_old_one() {
    let comp = compositor();
    let dir = TempDir::new().unwrap();
    let mut old = first(&comp);
    let mut new = second_without_buffer(&comp);
    let _ = watch(&comp, &dir, "slow", Duration::from_millis(120), 6, |_| {
        old.pump(Duration::from_millis(1))
    });
    new.commit_solid_shm_buffer(GREEN);
    let _ = watch(&comp, &dir, "slow-committed", Duration::ZERO, 24, |_| {});
    assert_applied(&comp, &dir, "slow", true);
}

#[test]
fn a_new_window_that_never_commits_never_takes_space() {
    let comp = compositor();
    let dir = TempDir::new().unwrap();
    let mut old = first(&comp);
    let _new = second_without_buffer(&comp);
    // Well past the settle timeout: a toplevel that never maps is not in the layout (as in sway).
    let _ = watch(&comp, &dir, "dead", Duration::from_millis(500), 24, |_| {
        old.pump(Duration::from_millis(1))
    });
    settle(&comp);
    let (frame, _) = comp.capture_png(dir.path().join("dead-settled.png"));
    let l = look(&frame);
    assert!(!l.ring, "dead: no ring for a window that never mapped");
    assert!(
        l.old_inside,
        "dead: the old window keeps the whole workspace"
    );
}
