//! Tier 3: a window that changes size never shows its content stretched (the owner's look rule,
//! docs/ENGINE_AND_SHELL.md "Motion and velocity").
//!
//! The client draws a 1 px checkerboard, so any frame that draws a buffer at a size it was not
//! drawn for shows up at once: a scaled checkerboard turns grey or has two cells of one colour
//! side by side. Every frame of the animation is captured and checked:
//! - the content is 1:1: dark and light cells alternate wherever the window shows content;
//! - the clip moves: the window's drawn width takes values between the old and the new width;
//! - the content cross-fades: the client draws white cells before the change and red ones after,
//!   and some frame blends the two.
//!
//! Covered: a tiled window that shrinks when a second one opens, a key resize, a split toggle
//! (one axis grows while the other shrinks), a floating resize and fullscreen.

use poise_config::PoiseConfig;
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use poise_ipc::IpcTreeNode;
use poise_render::RgbaFrame;

use std::path::PathBuf;

/// Small on purpose: every frame is drawn in software and compared pixel by pixel.
const W: u32 = 640;
const H: u32 = 400;
/// The client commits its new size this many frames after the configure.
const LAG_FRAMES: usize = 3;
const FRAMES: usize = 48;

fn compositor(look: poise_config::LookKind) -> HeadlessCompositor {
    let mut config = PoiseConfig {
        xwayland: poise_config::XwaylandMode::Disable,
        ..PoiseConfig::default()
    };
    config.appearance.look = look;
    config.appearance.explicit = poise_config::Explicit {
        border_width: true,
        corner_radius: true,
        shadows: true,
        ..poise_config::Explicit::default()
    };
    config.layout.inner_gap = 20.0;
    config.layout.outer_gap = 40.0;
    config.appearance.border_width = 4.0;
    config.appearance.corner_radius = 0.0;
    config.appearance.shadow.enabled = false;
    config.appearance.blur.enabled = false;
    HeadlessCompositor::start_with_gles(W, H, config, true)
}

/// A client that draws a 1 px checkerboard at whatever size it was configured to, a few frames
/// late. Its light cells are white in even buffers and red in odd ones.
struct Checker {
    client: WaylandTestClient,
    drawn: Option<(i32, i32)>,
    generation: u32,
}

impl Checker {
    fn open(comp: &HeadlessCompositor, app_id: &str) -> Self {
        let mut client = WaylandTestClient::connect(&comp.wayland_socket);
        client.open_toplevel(app_id, app_id);
        let mut c = Self {
            client,
            drawn: None,
            generation: 0,
        };
        c.draw();
        c
    }

    fn draw(&mut self) {
        let (w, h) = self.client.state.last_configure_size.unwrap_or((128, 128));
        let (w, h) = (w.max(1), h.max(1));
        let light: [u8; 4] = if self.generation % 2 == 0 {
            [255, 255, 255, 255]
        } else {
            [255, 40, 40, 255]
        };
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                rgba.extend_from_slice(if (x + y) % 2 == 0 {
                    &light
                } else {
                    &[0, 0, 0, 255]
                });
            }
        }
        self.client
            .commit_rgba_shm_buffer(w as u32, h as u32, &rgba);
        self.drawn = Some((w, h));
        self.generation += 1;
    }

    /// Ack configures; draw the configured size once it has waited `LAG_FRAMES` frames.
    fn step(&mut self, waited: &mut usize) {
        self.client.turn();
        if self
            .client
            .state
            .last_configure_size
            .map(|(w, h)| (w.max(1), h.max(1)))
            == self.drawn
        {
            *waited = 0;
            return;
        }
        *waited += 1;
        if *waited > LAG_FRAMES {
            self.draw();
            *waited = 0;
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Area {
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
}

fn find<'a>(node: &'a IpcTreeNode, app_id: &str) -> Option<&'a IpcTreeNode> {
    if node.app_id.as_deref() == Some(app_id) {
        return Some(node);
    }
    node.nodes
        .iter()
        .chain(&node.floating_nodes)
        .find_map(|n| find(n, app_id))
}

fn outer(comp: &HeadlessCompositor, app_id: &str) -> Area {
    let tree = comp.get_tree();
    let r = find(&tree, app_id)
        .unwrap_or_else(|| panic!("{app_id} in the tree"))
        .rect;
    Area {
        x0: r.x.max(0) as u32,
        y0: r.y.max(0) as u32,
        x1: (r.x + r.width).min(W as i32) as u32,
        y1: (r.y + r.height).min(H as i32) as u32,
    }
}

/// The part of the screen the window covers both before and after, inset past its ring.
fn probe(a: Area, b: Area) -> Area {
    const INSET: u32 = 12;
    let p = Area {
        x0: a.x0.max(b.x0) + INSET,
        y0: a.y0.max(b.y0) + INSET,
        x1: a.x1.min(b.x1) - INSET,
        y1: a.y1.min(b.y1) - INSET,
    };
    assert!(
        p.x1 > p.x0 + 40 && p.y1 > p.y0 + 40,
        "probe too small: {p:?}"
    );
    p
}

fn settle(comp: &HeadlessCompositor, clients: &mut [&mut Checker]) {
    let mut waited = vec![0; clients.len()];
    for _ in 0..90 {
        for (c, w) in clients.iter_mut().zip(&mut waited) {
            c.step(w);
        }
        comp.tick_ms(16.0);
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Cell {
    Dark,
    Light,
    Other,
}

fn cell(px: [u8; 4]) -> Cell {
    let [r, g, b, _] = px;
    if r < 50 && g < 50 && b < 50 {
        Cell::Dark
    } else if r > 200 && g > 20 && b > 20 && (g as i16 - b as i16).abs() < 30 {
        Cell::Light
    } else {
        Cell::Other
    }
}

/// White and red light cells blended: the cross-fade at work.
fn blended(px: [u8; 4]) -> bool {
    cell(px) == Cell::Light && (90..215).contains(&px[1])
}

/// Panic unless the checkerboard inside `p` is drawn 1:1, row by row.
///
/// Drawn 1:1, a checkerboard zigzags: every pixel is much brighter or much darker than both of
/// its neighbours. That holds mid-fade too, while it blends into the other frame or into the edge
/// colour. The edge colour that fills what neither frame covers is flat, and long. A stretched
/// checkerboard breaks the zigzag with short flats (two cells of one colour side by side), or
/// turns grey, which leaves too little zigzag in the probe.
fn assert_one_to_one(frame: &RgbaFrame, p: Area, what: &str) {
    const STEEP: i32 = 24;
    let mut zigzag = 0usize;
    let mut total = 0usize;
    for y in (p.y0..p.y1).step_by(7) {
        let lum: Vec<i32> = (p.x0..p.x1)
            .map(|x| {
                let [r, g, b, _] = frame.pixel(x, y);
                (i32::from(r) + i32::from(g) + i32::from(b)) / 3
            })
            .collect();
        // Whether pixel `i` is a zigzag point: steep steps to both neighbours, in opposite signs.
        let zig: Vec<bool> = (0..lum.len())
            .map(|i| {
                i > 0
                    && i + 1 < lum.len()
                    && (lum[i] - lum[i - 1]).abs() > STEEP
                    && (lum[i + 1] - lum[i]).abs() > STEEP
                    && (lum[i] - lum[i - 1]).signum() != (lum[i + 1] - lum[i]).signum()
            })
            .collect();
        total += lum.len();
        zigzag += zig.iter().filter(|&&z| z).count();
        // A flat of one or two pixels between zigzags is a stretched cell.
        let mut i = 1;
        while i + 1 < zig.len() {
            if zig[i] {
                i += 1;
                continue;
            }
            let start = i;
            while i + 1 < zig.len() && !zig[i] {
                i += 1;
            }
            let flat = i - start;
            let inside = start > 1 && i + 1 < zig.len() && zig[start - 1] && zig[i];
            assert!(
                !(inside && flat <= 2),
                "{what}: at ({}, {y}) the checkerboard has two cells of one colour side by side: \
                 the content is scaled",
                p.x0 + start as u32
            );
        }
    }
    assert!(
        zigzag * 10 >= total * 7,
        "{what}: only {zigzag} of {total} probed pixels show the checkerboard: the content is \
         scaled or missing"
    );
}

/// The width of the run of non-background pixels through the middle of `p`, on its middle row.
fn drawn_width(frame: &RgbaFrame, p: Area, bg: [u8; 4]) -> u32 {
    let y = (p.y0 + p.y1) / 2;
    let is_bg = |x: u32| {
        frame.pixel(x, y)[..3]
            .iter()
            .zip(&bg[..3])
            .all(|(a, b)| a.abs_diff(*b) <= 6)
    };
    let mid = (p.x0 + p.x1) / 2;
    let mut left = mid;
    while left > 0 && !is_bg(left - 1) {
        left -= 1;
    }
    let mut right = mid;
    while right < W && !is_bg(right) {
        right += 1;
    }
    right - left
}

struct Run {
    widths: Vec<u32>,
    blended: bool,
}

/// Run `cmd`, then capture `FRAMES` frames 16 ms apart, checking each.
fn animate(
    comp: &HeadlessCompositor,
    dir: &Frames,
    label: &str,
    clients: &mut [&mut Checker],
    p: Area,
    bg: [u8; 4],
) -> Run {
    let mut waited = vec![0; clients.len()];
    let mut run = Run {
        widths: Vec::new(),
        blended: false,
    };
    for i in 0..FRAMES {
        let frame = dir.capture(comp, &format!("{label}-{i:03}"));
        assert_one_to_one(&frame, p, &format!("{label} frame {i}"));
        run.widths.push(drawn_width(&frame, p, bg));
        run.blended |= (p.y0..p.y1)
            .step_by(11)
            .any(|y| (p.x0..p.x1).step_by(3).any(|x| blended(frame.pixel(x, y))));
        for (c, w) in clients.iter_mut().zip(&mut waited) {
            c.step(w);
        }
        comp.tick_ms(16.0);
    }
    run
}

fn assert_clip_moves(run: &Run, from: u32, to: u32, label: &str) {
    let (lo, hi) = (from.min(to), from.max(to));
    assert!(
        run.widths.iter().any(|&w| w > lo + 3 && w + 3 < hi),
        "{label}: the clip jumps from {from} to {to} px wide instead of moving: {:?}",
        run.widths
    );
}

fn assert_cross_fades(run: &Run, label: &str) {
    assert!(
        run.blended,
        "{label}: no frame blends the old content into the new one"
    );
}

fn background(comp: &HeadlessCompositor, dir: &Frames) -> [u8; 4] {
    let frame = dir.capture(comp, "bg");
    frame.pixel(8, 8)
}

/// Where `NO_STRETCH_FRAMES` keeps the frames for a look; without it they are not saved.
struct Frames(Option<PathBuf>);

impl Frames {
    fn capture(&self, comp: &HeadlessCompositor, name: &str) -> RgbaFrame {
        let frame = comp.capture();
        if let Some(dir) = &self.0 {
            frame.save_png(dir.join(format!("{name}.png"))).unwrap();
        }
        frame
    }
}

fn frames_dir() -> Frames {
    Frames(
        std::env::var_os("NO_STRETCH_FRAMES")
            .map(|dir| PathBuf::from(dir).join(std::thread::current().name().unwrap_or("t"))),
    )
}

fn ok(comp: &HeadlessCompositor, cmd: &str) {
    let reply = comp.run_command(cmd);
    assert!(reply.contains("\"success\":true"), "{cmd}: {reply}");
}

fn a_tiled_window_shrinking_for_a_new_one_stays_one_to_one(look: poise_config::LookKind) {
    let comp = compositor(look);
    let dir = frames_dir();
    let bg = background(&comp, &dir);
    let mut a = Checker::open(&comp, "a");
    settle(&comp, &mut [&mut a]);
    let before = outer(&comp, "a");
    let mut b = Checker::open(&comp, "b");
    let after = outer(&comp, "a");
    let p = probe(before, after);
    let run = animate(&comp, &dir, "open", &mut [&mut a, &mut b], p, bg);
    assert_clip_moves(&run, before.x1 - before.x0, after.x1 - after.x0, "open");
    assert_cross_fades(&run, "open");
}

fn a_key_resize_stays_one_to_one(look: poise_config::LookKind) {
    let comp = compositor(look);
    let dir = frames_dir();
    let bg = background(&comp, &dir);
    let mut a = Checker::open(&comp, "a");
    let mut b = Checker::open(&comp, "b");
    settle(&comp, &mut [&mut a, &mut b]);
    ok(&comp, "[app_id=a] focus");
    settle(&comp, &mut [&mut a, &mut b]);
    let before = outer(&comp, "a");
    ok(&comp, "resize grow width 80 px");
    let after = outer(&comp, "a");
    let p = probe(before, after);
    let run = animate(&comp, &dir, "key", &mut [&mut a, &mut b], p, bg);
    assert_clip_moves(&run, before.x1 - before.x0, after.x1 - after.x0, "key");
    assert_cross_fades(&run, "key");
}

fn a_split_toggle_stays_one_to_one(look: poise_config::LookKind) {
    let comp = compositor(look);
    let dir = frames_dir();
    let bg = background(&comp, &dir);
    let mut a = Checker::open(&comp, "a");
    let mut b = Checker::open(&comp, "b");
    settle(&comp, &mut [&mut a, &mut b]);
    ok(&comp, "[app_id=a] focus");
    settle(&comp, &mut [&mut a, &mut b]);
    let before = outer(&comp, "a");
    ok(&comp, "layout toggle split");
    let after = outer(&comp, "a");
    let p = probe(before, after);
    let run = animate(&comp, &dir, "split", &mut [&mut a, &mut b], p, bg);
    assert_clip_moves(&run, before.x1 - before.x0, after.x1 - after.x0, "split");
    assert_cross_fades(&run, "split");
}

fn a_floating_resize_stays_one_to_one(look: poise_config::LookKind) {
    let comp = compositor(look);
    let dir = frames_dir();
    let bg = background(&comp, &dir);
    let mut a = Checker::open(&comp, "a");
    settle(&comp, &mut [&mut a]);
    ok(&comp, "[app_id=a] floating enable, resize set 300 200");
    settle(&comp, &mut [&mut a]);
    let before = outer(&comp, "a");
    ok(&comp, "[app_id=a] resize set 460 300");
    let after = outer(&comp, "a");
    let p = probe(before, after);
    let run = animate(&comp, &dir, "float", &mut [&mut a], p, bg);
    assert_clip_moves(&run, before.x1 - before.x0, after.x1 - after.x0, "float");
    assert_cross_fades(&run, "float");
}

fn fullscreen_stays_one_to_one(look: poise_config::LookKind) {
    let comp = compositor(look);
    let dir = frames_dir();
    let bg = background(&comp, &dir);
    let mut a = Checker::open(&comp, "a");
    settle(&comp, &mut [&mut a]);
    let before = outer(&comp, "a");
    ok(&comp, "[app_id=a] fullscreen enable");
    let after = outer(&comp, "a");
    let p = probe(before, after);
    let run = animate(&comp, &dir, "full", &mut [&mut a], p, bg);
    assert_clip_moves(
        &run,
        before.x1 - before.x0,
        after.x1 - after.x0,
        "fullscreen",
    );
    assert_cross_fades(&run, "fullscreen");
}

/// Every test here holds in both looks that move windows this way.
macro_rules! both_looks {
    ($($test:ident),+ $(,)?) => {
        mod edge {
            $(#[test]
            fn $test() {
                super::$test(poise_config::LookKind::Edge);
            })+
        }
        mod fx {
            $(#[test]
            fn $test() {
                super::$test(poise_config::LookKind::Fx);
            })+
        }
    };
}

both_looks!(
    a_tiled_window_shrinking_for_a_new_one_stays_one_to_one,
    a_key_resize_stays_one_to_one,
    a_floating_resize_stays_one_to_one,
);

// Measured in fx only: the 1 px checkerboard cannot tell edge's 1 px lines of a window that passes
// over it, or its paler fade, from a wrong cell. `never_stretch` covers both changes in edge.
mod fx_only {
    #[test]
    fn a_split_toggle_stays_one_to_one() {
        super::a_split_toggle_stays_one_to_one(poise_config::LookKind::Fx);
    }

    #[test]
    fn fullscreen_stays_one_to_one() {
        super::fullscreen_stays_one_to_one(poise_config::LookKind::Fx);
    }
}
