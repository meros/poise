//! Tier 3: opening a second window on a workspace never draws the new window's border or focus
//! ring over the old window, which still shows its old size (dogfood #2).
//!
//! One window fills the workspace. A second one opens and takes the right half. Until the new
//! client has committed a buffer, the old window keeps its old rect (a toplevel that never maps
//! never takes space). From its first buffer on the new window fades and zooms in below the old
//! one, which uncovers it as it shrinks. Every captured frame in between is checked:
//! the new window's ring must never sit on top of the old window's content, and the ring has the
//! scale and the alpha of the window it is around.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use poise_config::PoiseConfig;
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use poise_math::Oklch;
use poise_render::RgbaFrame;
use tempfile::TempDir;

const RED: u32 = 0xFFD0_3020;
const GREEN: u32 = 0xFF20_C040;
const W: u32 = 640;
const H: u32 = 360;
const BORDER: f32 = 6.0;
/// The new window's rect once both tile: the right half.
const NEW_X: u32 = W / 2;

fn focused_ring() -> Oklch {
    Oklch::new(0.80, 0.16, 300.0, 1.0)
}

/// Where the frames go: `OPEN_SETTLE_FRAMES` keeps them for a look, else a temporary folder.
struct Frames {
    path: PathBuf,
    _temp: Option<TempDir>,
}

impl Frames {
    fn path(&self) -> &Path {
        &self.path
    }
}

fn frames_dir() -> Frames {
    if let Ok(dir) = std::env::var("OPEN_SETTLE_FRAMES") {
        let path = PathBuf::from(dir).join(std::thread::current().name().unwrap_or("t"));
        std::fs::create_dir_all(&path).unwrap();
        return Frames { path, _temp: None };
    }
    let temp = TempDir::new().unwrap();
    Frames {
        path: temp.path().to_path_buf(),
        _temp: Some(temp),
    }
}

fn base_config() -> PoiseConfig {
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
    config
}

fn compositor() -> HeadlessCompositor {
    HeadlessCompositor::start_with_gles(W, H, base_config(), true)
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
    dir: &Frames,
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
fn assert_applied(comp: &HeadlessCompositor, dir: &Frames, label: &str, want_content: bool) {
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
    let dir = frames_dir();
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
    let dir = frames_dir();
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
    let dir = frames_dir();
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

/// The open transition as the look draws it (`OpenAnim`): scale and alpha `ms` after it started.
fn open_at(ms: f32) -> (f32, f32) {
    let look = PoiseConfig::default().appearance;
    let t = (ms / look.animation_duration_ms).clamp(0.0, 1.0);
    let eased = 1.0 - (1.0 - t).powi(3);
    (look.open_scale + (1.0 - look.open_scale) * eased, eased)
}

/// How much of `want` shows over `bg` in `px`: 0 is the background alone, 1 is `want` alone.
fn alpha_of(px: [u8; 4], bg: [u8; 4], want: [u8; 3]) -> f32 {
    let (mut on, mut full) = (0.0, 0.0);
    for c in 0..3 {
        let d = f32::from(want[c]) - f32::from(bg[c]);
        on += (f32::from(px[c]) - f32::from(bg[c])) * d;
        full += d * d;
    }
    on / full
}

/// Whether `px` is the old window's red, also in the middle of a cross-fade.
fn is_old(px: [u8; 4]) -> bool {
    px[0] > 90 && u16::from(px[0]) > 2 * u16::from(px[1])
}

/// Where the old window's content ends on the middle row.
fn old_right(frame: &RgbaFrame) -> u32 {
    (0..W)
        .rev()
        .find(|&x| is_old(frame.pixel(x, H / 2)))
        .map_or(0, |x| x + 1)
}

/// The new window fades and zooms in from its first buffer on, below the old window that has not
/// moved yet: what the old window uncovers shows the new one as far into its transition as the
/// time since that buffer, and nothing of it is ever over the old one.
#[test]
fn a_new_window_opens_below_an_old_one_that_answers_late() {
    let comp = compositor();
    let dir = frames_dir();
    let mut old = first(&comp);
    let mut new = second_without_buffer(&comp);
    let (before, _) = comp.capture_png(dir.path().join("before.png"));
    assert_eq!(old_right(&before), W - BORDER as u32);
    new.commit_solid_shm_buffer(GREEN);
    // The first frame that has the buffer starts the transition.
    comp.tick_ms(16.0);

    // A column near the right edge, inside the new window also at its smallest.
    let x = W - 60;
    let mut uncovered_at = None;
    for i in 0..40 {
        let ms = i as f32 * 16.0;
        let (frame, _) = comp.capture_png(dir.path().join(format!("below-{i:03}.png")));
        let edge = old_right(&frame);
        // Never above: the old window is whole up to its own right edge.
        for x in (2 * BORDER as u32..edge).step_by(4) {
            assert!(
                is_old(frame.pixel(x, H / 2)),
                "frame {i}: the new window is drawn over the old one at x={x} of {edge}: {:?}",
                frame.pixel(x, H / 2)
            );
        }
        if edge + 2 * BORDER as u32 + 4 < x {
            uncovered_at.get_or_insert(ms);
            let (_, want) = open_at(ms - 16.0);
            // Green over red, so what the old window's cross-fade leaves does not count.
            let px = frame.pixel(x, H / 2);
            let got = (f32::from(px[1]) - f32::from(px[0])) / f32::from(0xC0u8 - 0x20);
            assert!(
                got > want - 0.1,
                "frame {i}: {ms} ms after its first buffer the new window shows at {got:.2}, \
                 but its transition is at {want:.2}"
            );
        }
        old.pump(Duration::from_millis(1));
        comp.tick_ms(16.0);
    }
    let uncovered_at = uncovered_at.expect("the old window moved away");
    assert!(
        uncovered_at < 240.0,
        "uncovered only after {uncovered_at} ms, when the transition is over"
    );
    assert_applied(&comp, &dir, "below", true);
}

/// The ring is the window's own: in every frame of the open and the close transition it has the
/// content's centre, scale and alpha.
#[test]
fn the_ring_follows_the_window_as_it_opens_and_closes() {
    let comp = compositor();
    let dir = frames_dir();
    // The desktop as it is at rest: the first frames may come before the wallpaper.
    settle(&comp);
    let (empty, _) = comp.capture_png(dir.path().join("empty.png"));
    let mut win = second_without_buffer(&comp);
    win.commit_solid_shm_buffer(GREEN);
    let mut seen = 0;
    for phase in ["open", "close"] {
        if phase == "close" {
            settle(&comp);
            let reply = comp.run_command("[app_id=new] focus");
            assert!(reply.contains("\"success\":true"), "{reply}");
            if let Some(t) = win.state.toplevel.take() {
                t.destroy();
            }
            let _ = win.queue.roundtrip(&mut win.state);
        }
        for i in 0..24 {
            comp.tick_ms(16.0);
            let (frame, _) = comp.capture_png(dir.path().join(format!("{phase}-{i:03}.png")));
            let y = H / 2;
            let bg = |x: u32| empty.pixel(x, y);
            let content = alpha_of(frame.pixel(W / 2, y), bg(W / 2), argb_rgb(GREEN));
            if content < 0.08 {
                continue;
            }
            println!(
                "{phase} {i}: middle {:?} over {:?}, edge {:?}",
                frame.pixel(W / 2, y),
                bg(W / 2),
                (0..40)
                    .step_by(4)
                    .map(|x| frame.pixel(x, y))
                    .collect::<Vec<_>>()
            );
            // The outermost drawn pixel on each side is the ring's.
            let drawn = |x: &u32| alpha_of(frame.pixel(*x, y), bg(*x), ring_rgb()) > content * 0.5;
            let left = (0..W).find(drawn).expect("a left edge");
            let right = (0..W).rev().find(drawn).expect("a right edge");
            let ring = alpha_of(frame.pixel(left + 3, y), bg(left + 3), ring_rgb());
            println!("{phase} {i}: content {content:.3} ring {ring:.3} from {left} to {right}");
            assert!(
                (ring - content).abs() < 0.05,
                "{phase} frame {i}: the ring's alpha is {ring:.3}, the content's {content:.3}"
            );
            // Where the content starts: the first column past the ring that is the window's green.
            let green = |x: &u32| {
                (alpha_of(frame.pixel(*x, y), bg(*x), argb_rgb(GREEN)) - content).abs() < 0.03
                    && frame.pixel(*x, y)[2] < frame.pixel(left + 3, y)[2].max(24)
            };
            let inner = (left..W).find(green).expect("content starts");
            assert!(
                (inner as i32 - left as i32 - BORDER as i32).abs() <= 1,
                "{phase} frame {i}: the content starts {} px inside the ring's edge",
                inner - left
            );
            assert!(
                (left as i32 - (W - 1 - right) as i32).abs() <= 1,
                "{phase} frame {i}: the ring from {left} to {right} is off centre"
            );
            seen += usize::from(content < 0.95);
        }
    }
    assert!(seen >= 8, "only {seen} frames show a transition");
}

/// The new window takes its normal height with no jump: once it is opened and the old window has
/// arrived, no later frame differs. With gaps and shadows as in a common config.
#[test]
fn no_jump_when_the_open_transition_ends() {
    let mut config = base_config();
    config.layout.inner_gap = 4.0;
    config.appearance.border_width = 1.0;
    config.appearance.corner_radius = 14.0;
    config.appearance.shadow.enabled = true;
    config.appearance.shadow.blur_radius = 4.0;
    let comp = HeadlessCompositor::start_with_gles(W, H, config, true);
    let dir = frames_dir();
    let mut old = first(&comp);
    let mut new = second_without_buffer(&comp);
    new.commit_solid_shm_buffer(GREEN);
    let mut frames = Vec::new();
    for i in 0..90 {
        comp.tick_ms(16.0);
        frames.push(
            comp.capture_png(dir.path().join(format!("jump-{i:03}.png")))
                .0,
        );
        old.pump(Duration::from_millis(1));
        if i == 2 {
            old.commit_solid_shm_buffer(RED);
        }
    }
    let diff = |a: &RgbaFrame, b: &RgbaFrame| {
        let mut most = 0;
        for y in (0..H).step_by(3) {
            for x in 0..W {
                let (p, q) = (a.pixel(x, y), b.pixel(x, y));
                most = (0..3).map(|c| p[c].abs_diff(q[c])).fold(most, u8::max);
            }
        }
        most
    };
    let last = frames.last().unwrap();
    let diffs: Vec<u8> = frames.iter().map(|f| diff(f, last)).collect();
    println!("difference to the last frame: {diffs:?}");
    // The frames near the end come closer and closer, and nothing comes back.
    let still = diffs.iter().position(|&d| d <= 24).expect("it settles");
    assert!(
        diffs[still..].iter().all(|&d| d <= 24),
        "a jump after frame {still}: {diffs:?}"
    );
    let steps: Vec<u8> = frames.windows(2).map(|w| diff(&w[0], &w[1])).collect();
    println!("difference to the frame before: {steps:?}");
}
