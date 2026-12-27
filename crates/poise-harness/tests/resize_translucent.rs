//! Tier 3: a window that is black at 80 % before and after a resize is black at 80 % in every
//! pixel of every frame between, the first and the last included.
//!
//! The desktop is flat colours only: wallpaper, rings and one see-through black for all clients.
//! So every flat spot of every frame must have a colour that the desktop has at rest. The
//! anti-aliased edge of a moving frame is one pixel wide and is no flat spot.
//!
//! And such a window shows the one it moves across.

use poise_config::{PoiseConfig, WallpaperConfig};
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use poise_render::RgbaFrame;
use std::path::PathBuf;

const W: u32 = 640;
const H: u32 = 400;
/// The client commits its new size this many frames after the configure.
const LAG_FRAMES: usize = 3;
const FRAMES: usize = 48;
const TOLERANCE: u8 = 2;
/// Premultiplied black at 80 %.
const BLACK_80: u32 = 0xCC00_0000;

fn compositor(blur: bool) -> HeadlessCompositor {
    let mut config = PoiseConfig {
        xwayland: poise_config::XwaylandMode::Disable,
        wallpaper: WallpaperConfig {
            path: Some("#c8dcff".into()),
            mode: "solid_color".to_string(),
        },
        ..PoiseConfig::default()
    };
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
    config.appearance.blur.enabled = blur;
    config.appearance.blur.noise = 0.0;
    HeadlessCompositor::start_with_gles(W, H, config, true)
}

/// A flat see-through client that draws the size it was given a few frames late. `margin` is a
/// clear border outside its window geometry, as a client with its own shadow has.
struct Terminal {
    client: WaylandTestClient,
    margin: i32,
    /// Premultiplied.
    argb: u32,
    drawn: Option<(i32, i32)>,
    waited: usize,
}

impl Terminal {
    fn open(comp: &HeadlessCompositor, app_id: &str, margin: i32, argb: u32) -> Self {
        let mut client = WaylandTestClient::connect(&comp.wayland_socket);
        client.open_toplevel(app_id, app_id);
        let mut t = Self {
            client,
            margin,
            argb,
            drawn: None,
            waited: 0,
        };
        t.draw();
        t
    }

    fn wanted(&self) -> (i32, i32) {
        let (w, h) = self.client.state.last_configure_size.unwrap_or((128, 128));
        (w.max(1), h.max(1))
    }

    fn draw(&mut self) {
        let (w, h) = self.wanted();
        if self.margin == 0 {
            let [a, r, g, b] = self.argb.to_be_bytes();
            let px = [r, g, b, a];
            self.client
                .commit_rgba_shm_buffer(w as u32, h as u32, &px.repeat((w * h) as usize));
        } else {
            let surface = self.client.state.surface.clone().expect("surface");
            let xdg = self.client.state.xdg_surface.clone().expect("xdg_surface");
            self.client
                .commit_framed_buffer(&surface, &xdg, (w, h), self.margin, 1, self.argb);
        }
        self.drawn = Some((w, h));
        self.waited = 0;
    }

    fn step(&mut self) {
        self.client.turn();
        if self.drawn == Some(self.wanted()) {
            self.waited = 0;
            return;
        }
        self.waited += 1;
        if self.waited > LAG_FRAMES {
            self.draw();
        }
    }
}

fn near(a: [u8; 4], b: [u8; 4]) -> bool {
    a.iter().zip(&b).all(|(a, b)| a.abs_diff(*b) <= TOLERANCE)
}

/// A pixel like its four neighbours.
fn is_flat(frame: &RgbaFrame, x: u32, y: u32) -> bool {
    let c = frame.pixel(x, y);
    [(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)]
        .iter()
        .all(|&(x, y)| near(frame.pixel(x, y), c))
}

/// Every flat spot of `frame`.
fn flat_spots(frame: &RgbaFrame) -> impl Iterator<Item = ((u32, u32), [u8; 4])> + '_ {
    (1..H - 1).flat_map(move |y| {
        (1..W - 1)
            .filter(move |&x| is_flat(frame, x, y))
            .map(move |x| ((x, y), frame.pixel(x, y)))
    })
}

/// Every flat spot of `frame` with a colour that is not in `known`. A frame has few colours, but
/// dithered, so that they change from pixel to pixel: those just found to be known are remembered,
/// each in a slot of its own, and only the others are compared and have their neighbours looked at.
fn strange_spots(frame: &RgbaFrame, known: &[[u8; 4]]) -> Vec<((u32, u32), [u8; 4])> {
    let mut remembered = [0; 256];
    let mut strange = Vec::new();
    for y in 1..H - 1 {
        for x in 1..W - 1 {
            let c = frame.pixel(x, y);
            let number = u32::from_ne_bytes(c);
            let slot = number.wrapping_mul(0x9E37_79B1) as usize >> 24;
            if number != 0 && remembered[slot] == number {
                continue;
            }
            if known.iter().any(|k| near(*k, c)) {
                remembered[slot] = number;
            } else if is_flat(frame, x, y) {
                strange.push(((x, y), c));
            }
        }
    }
    strange
}

struct Film<'a> {
    comp: &'a HeadlessCompositor,
    /// Where to keep the frames as PNGs.
    dir: Option<PathBuf>,
}

impl<'a> Film<'a> {
    /// `TRANSLUCENT_FRAMES=<dir>` keeps the frames for a look.
    fn new(comp: &'a HeadlessCompositor) -> Self {
        let dir = std::env::var_os("TRANSLUCENT_FRAMES").map(|dir| {
            let test = std::thread::current().name().unwrap_or("t").to_string();
            PathBuf::from(dir).join(test)
        });
        Self { comp, dir }
    }

    fn settle(&self, clients: &mut [&mut Terminal]) {
        for _ in 0..90 {
            clients.iter_mut().for_each(|c| c.step());
            self.comp.tick_ms(16.0);
        }
    }

    fn shot(&self, name: &str) -> RgbaFrame {
        let frame = self.comp.capture();
        if let Some(dir) = &self.dir {
            frame.save_png(dir.join(name)).unwrap();
        }
        frame
    }

    /// Run `cmd` on a desktop at rest and check each frame until it is at rest again.
    fn check(&self, label: &str, cmd: &str, clients: &mut [&mut Terminal]) {
        self.check_beside(label, cmd, &(0..0), clients);
    }

    /// [`Self::check`] of everything but `rows`.
    fn check_beside(
        &self,
        label: &str,
        cmd: &str,
        rows: &std::ops::Range<u32>,
        clients: &mut [&mut Terminal],
    ) {
        let before = self.shot(&format!("{label}-before.png"));
        let mut at_rest: Vec<[u8; 4]> = Vec::new();
        for (_, c) in flat_spots(&before) {
            if !at_rest.contains(&c) {
                at_rest.push(c);
            }
        }
        let reply = self.comp.run_command(cmd);
        assert!(reply.contains("\"success\": true"), "{cmd}: {reply}");
        let mut moving = 0;
        let mut wrong = Vec::new();
        let mut last = before.clone();
        for i in 0..FRAMES {
            let frame = self.shot(&format!("{label}-{i:03}.png"));
            moving += usize::from(frame.data != last.data);
            let mut bad = strange_spots(&frame, &at_rest);
            bad.retain(|((_, y), _)| !rows.contains(y));
            if let Some(((x, y), c)) = bad.first() {
                wrong.push(format!(
                    "frame {i}: {} pixels, first {c:?} at ({x}, {y})",
                    bad.len()
                ));
            }
            last = frame;
            clients.iter_mut().for_each(|c| c.step());
            self.comp.tick_ms(16.0);
        }
        assert!(moving > 6, "{label}: only {moving} frames moved");
        assert!(
            wrong.is_empty(),
            "{label}: colours the desktop does not have at rest ({at_rest:?}):\n{}",
            wrong.join("\n")
        );
    }
}

fn run(margin: i32, blur: bool) {
    let comp = compositor(blur);
    let film = Film::new(&comp);
    let mut a = Terminal::open(&comp, "a", margin, BLACK_80);
    film.settle(&mut [&mut a]);
    // Alone on the desktop, so that no two see-through windows cross: one axis grows while the
    // other shrinks.
    comp.run_command("[app_id=a] floating enable, resize set 460 160");
    film.settle(&mut [&mut a]);
    film.check("mixed", "[app_id=a] resize set 260 280", &mut [&mut a]);
    film.settle(&mut [&mut a]);
    comp.run_command("[app_id=a] floating disable");
    let mut b = Terminal::open(&comp, "b", margin, BLACK_80);
    film.settle(&mut [&mut a, &mut b]);
    for (label, cmd) in [
        ("shrink", "gaps inner all set 60"),
        ("grow", "gaps inner all set 20"),
    ] {
        film.check(label, cmd, &mut [&mut a, &mut b]);
        film.settle(&mut [&mut a, &mut b]);
    }
    // Side by side, one grows while the other shrinks. The tag with the size and the mark on the
    // seam have colours of their own: the rows they are in do not count.
    let marked = H / 2 - 60..H / 2 + 60;
    for (label, cmd) in [
        ("first", "[app_id=a] resize grow width 120 px"),
        ("second", "[app_id=a] resize shrink width 160 px"),
    ] {
        film.check_beside(label, cmd, &marked, &mut [&mut a, &mut b]);
        film.settle(&mut [&mut a, &mut b]);
    }
}

#[test]
fn a_see_through_window_keeps_its_alpha_while_it_changes_size() {
    run(0, false);
}

#[test]
fn a_see_through_window_with_its_own_shadow_margin_keeps_its_alpha() {
    run(12, false);
}

#[test]
fn a_see_through_window_over_blur_keeps_its_alpha() {
    run(0, true);
}

/// `Mod+arrow` on a see-through tile with blur: while it passes over its red neighbour, the red
/// shows through it, as it does through a floating window. At rest neither is under the other.
#[test]
fn a_see_through_tile_shows_the_tile_it_moves_across() {
    let comp = compositor(true);
    let film = Film::new(&comp);
    let mut red = Terminal::open(&comp, "red", 0, 0xFFFF_1010);
    let mut black = Terminal::open(&comp, "black", 0, BLACK_80);
    film.settle(&mut [&mut red, &mut black]);
    // Black at 80 % over red: dark, and clearly red. Over the light blue desktop it is bluish.
    let red_through_black = |f: &RgbaFrame| {
        flat_spots(f)
            .filter(|(_, [r, _, b, _])| (25..120).contains(r) && *r > b.saturating_add(20))
            .count()
    };
    assert_eq!(red_through_black(&film.shot("before.png")), 0);
    let reply = comp.run_command("[app_id=black] focus, move left");
    assert!(reply.contains("\"success\": true"), "{reply}");
    let mut seen = Vec::new();
    for i in 0..FRAMES {
        seen.push(red_through_black(&film.shot(&format!("move-{i:03}.png"))));
        red.step();
        black.step();
        comp.tick_ms(16.0);
    }
    assert!(
        seen.iter().any(|&n| n > 10_000),
        "the red tile never shows through the black one: {seen:?}"
    );
    film.settle(&mut [&mut red, &mut black]);
    assert_eq!(red_through_black(&film.shot("after.png")), 0);
}
