//! Tier 3: no window's content is ever drawn at another size than its client drew it for, in any
//! look, while windows open, close, move and change layout (the owner's firmest look rule).
//!
//! `resize_no_stretch.rs` measures single changes closely. This file covers what "sometimes" can
//! hide in: clients that behave like real ones, and changes that come while others still run.
//!
//! The clients here differ from the plain test client in the two ways that matter:
//! - they are at the output's scale through `wp_viewporter`, as every client at 1.5 is, so a
//!   buffer says nothing about its size without the viewport it was committed with;
//! - they answer a configure with one commit that holds the ack, the new viewport and the new
//!   buffer, some frames late, so a layout change that waits for several windows has some that
//!   already answered.
//!
//! Every client draws a checkerboard of `CELL` logical px cells, and the captured frame is at the
//! logical size of the output, whatever its scale. In every frame each run of alternating
//! cells, along rows and along columns, must have cells of `CELL` px. The window that opens or
//! closes may zoom (the owner allows it): it draws in green, which the check leaves out.

use poise_config::PoiseConfig;
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use poise_render::RgbaFrame;

const W: u32 = 960;
const H: u32 = 600;
/// Whole buffer pixels at every scale used here.
const CELL: usize = 8;

/// The size a client draws for the size it was asked for.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Fit {
    Exact,
    /// Whole character cells, as a terminal.
    Cells,
    /// Never smaller than this.
    AtLeast(i32, i32),
}

struct Client {
    client: WaylandTestClient,
    app_id: String,
    fit: Fit,
    /// Frames between a configure and the commit that answers it; `None` never answers.
    lag: Option<usize>,
    scale: f64,
    /// Its zoom while it opens or closes is allowed.
    exempt: bool,
    waited: usize,
    asked: Option<(i32, i32)>,
    generation: u32,
}

impl Client {
    fn open(comp: &HeadlessCompositor, app_id: &str, scale: f64, fit: Fit, lag: usize) -> Self {
        let mut client = WaylandTestClient::connect(&comp.wayland_socket);
        client.open_toplevel(app_id, app_id);
        let mut c = Self {
            client,
            app_id: app_id.into(),
            fit,
            lag: Some(lag),
            scale,
            exempt: true,
            waited: 0,
            asked: None,
            generation: 0,
        };
        c.draw();
        c
    }

    fn draw(&mut self) {
        let asked = self.client.state.last_configure_size.unwrap_or((128, 128));
        self.asked = Some(asked);
        let (w, h) = (asked.0.max(1), asked.1.max(1));
        let (w, h) = match self.fit {
            Fit::Exact => (w, h),
            Fit::Cells => ((w / 9 * 9).max(9), (h / 19 * 19).max(19)),
            Fit::AtLeast(mw, mh) => (w.max(mw), h.max(mh)),
        };
        let px = |v: i32| ((f64::from(v) * self.scale).round() as usize).max(1);
        let (bw, bh) = (px(w), px(h));
        let light: [u8; 4] = match (self.exempt, self.generation % 2) {
            (true, _) => [0, 255, 0, 255],
            (_, 0) => [255, 255, 255, 255],
            _ => [255, 60, 60, 255],
        };
        let cell = (CELL as f64 * self.scale) as usize;
        let row = |first_light: usize| -> Vec<u8> {
            (0..bw)
                .flat_map(|x| {
                    if (x / cell + first_light) % 2 == 0 {
                        light
                    } else {
                        [0, 0, 0, 255]
                    }
                })
                .collect()
        };
        let rows = [row(0), row(1)];
        let mut rgba = Vec::with_capacity(bw * bh * 4);
        for y in 0..bh {
            rgba.extend_from_slice(&rows[(y / cell) % 2]);
        }
        // The last pixels, which repeat where the picture does not reach, are no cells.
        for (i, px) in rgba.chunks_exact_mut(4).enumerate() {
            if i % bw == bw - 1 || i / bw == bh - 1 {
                px.copy_from_slice(&[0, 0, 255, 255]);
            }
        }
        self.client.stage_viewport_destination((w, h));
        self.client
            .commit_rgba_shm_buffer(bw as u32, bh as u32, &rgba);
        self.generation += 1;
        self.waited = 0;
    }

    fn step(&mut self) {
        self.client.listen();
        let Some(lag) = self.lag else { return };
        if self.client.state.pending_configure_serial.is_some()
            || self.client.state.last_configure_size != self.asked
        {
            self.waited += 1;
            if self.waited > lag {
                self.draw();
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Cell {
    Dark,
    Light,
    Other,
}

fn cell([r, g, b, _]: [u8; 4]) -> Cell {
    if r < 40 && g < 40 && b < 40 {
        Cell::Dark
    } else if r > 200 && g.abs_diff(b) < 25 && g > 30 {
        Cell::Light
    } else {
        Cell::Other
    }
}

/// Check one row or column; returns how many cells it measured.
fn check_line(line: &[Cell], what: &dyn Fn(usize) -> String) -> usize {
    // Runs of one class: (class, start, length).
    let mut runs: Vec<(Cell, usize, usize)> = Vec::new();
    for (i, &c) in line.iter().enumerate() {
        match runs.last_mut() {
            Some((last, _, len)) if *last == c => *len += 1,
            _ => runs.push((c, i, 1)),
        }
    }
    let mut measured = 0;
    // A checkerboard is a sequence of runs without an `Other`; its outer cells are cut off.
    for board in runs.split(|r| r.0 == Cell::Other) {
        if board.len() < 8 {
            continue;
        }
        let inner = &board[2..board.len() - 2];
        let odd = |r: &(Cell, usize, usize)| r.2.abs_diff(CELL) > 1;
        // Where one of the two contents of a cross-fade ends, a cell or two are cut. A stretched
        // content has wrong cells all over, or whole cells that do not add up.
        let wrong = inner.iter().filter(|r| odd(r)).count();
        assert!(
            wrong * 4 <= inner.len(),
            "{}: {wrong} of {} cells are not {CELL} px, one is {:?}: the content is stretched",
            what(inner[0].1),
            inner.len(),
            inner.iter().find(|r| odd(r)),
        );
        for part in inner.split(odd).filter(|part| part.len() >= 3) {
            let px: usize = part.iter().map(|r| r.2).sum();
            assert!(
                px.abs_diff(part.len() * CELL) <= 2,
                "{}: {} cells of {CELL} px take {px} px: the content is stretched",
                what(part[0].1),
                part.len(),
            );
        }
        measured += inner.len();
    }
    measured
}

fn check(frame: &RgbaFrame, what: &str) -> usize {
    let mut measured = 0;
    for y in (3..frame.height).step_by(13) {
        let line: Vec<Cell> = (0..frame.width).map(|x| cell(frame.pixel(x, y))).collect();
        measured += check_line(&line, &|x| format!("{what} at ({x}, {y}) along the row"));
    }
    for x in (3..frame.width).step_by(13) {
        let line: Vec<Cell> = (0..frame.height).map(|y| cell(frame.pixel(x, y))).collect();
        measured += check_line(&line, &|y| format!("{what} at ({x}, {y}) down the column"));
    }
    measured
}

/// The mean size of the green cells along the rows and down the columns: the window that zooms
/// zooms the same both ways, or it is stretched. `None` when too little of it shows.
fn green_cells(frame: &RgbaFrame) -> Option<(f64, f64)> {
    let green = |[r, g, b, _]: [u8; 4]| g > 150 && r < 90 && b < 90;
    let dark = |[r, g, b, _]: [u8; 4]| r < 40 && g < 40 && b < 40;
    let mean = |lines: Vec<Vec<[u8; 4]>>| {
        let (mut px, mut cells) = (0, 0);
        for line in lines {
            // Where each green run starts, while nothing but black lies between them.
            let mut starts: Vec<usize> = Vec::new();
            let mut whole = false;
            for (i, &p) in line.iter().enumerate() {
                let first = i > 0 && !green(line[i - 1]);
                if green(p) && first {
                    if whole && let Some(&last) = starts.last() {
                        px += i - last;
                        cells += 2;
                    }
                    starts.push(i);
                    whole = true;
                }
                // The smoothed pixels between two cells are neither.
                let mixed = p[0] < 90 && p[2] < 90;
                whole &= green(p) || dark(p) || mixed;
            }
        }
        (cells > 200).then(|| px as f64 / f64::from(cells))
    };
    let (w, h) = (frame.width, frame.height);
    let row = |y| (0..w).map(|x| frame.pixel(x, y)).collect();
    let column = |x| (0..h).map(|y| frame.pixel(x, y)).collect();
    let rows = mean((2..h).step_by(5).map(row).collect())?;
    let columns = mean((2..w).step_by(5).map(column).collect())?;
    Some((rows, columns))
}

struct Desk {
    comp: HeadlessCompositor,
    scale: f64,
    clients: Vec<Client>,
    name: String,
    frame: usize,
    /// The one green window is dragged: it may zoom, the same both ways.
    dragged: bool,
    /// Frames in which its cells were measured.
    zoomed: usize,
}

/// Longer than every animation and settle time together.
const WHOLE: usize = 36;

impl Desk {
    fn new(scale: f64, decorated: bool) -> Self {
        let mut config = PoiseConfig {
            xwayland: poise_config::XwaylandMode::Disable,
            ..PoiseConfig::default()
        };
        config.layout.inner_gap = 8.0;
        config.layout.outer_gap = 12.0;
        if !decorated {
            config.appearance.corner_radius = 0.0;
            config.appearance.explicit.corner_radius = true;
        }
        config.appearance.shadow.enabled = false;
        config.appearance.blur.enabled = false;
        let comp = HeadlessCompositor::start_with_gles(W, H, config, true);
        let mut desk = Self {
            comp,
            scale,
            clients: Vec::new(),
            name: format!("at {scale}"),
            frame: 0,
            dragged: false,
            zoomed: 0,
        };
        desk.ok(&format!("poise_set_scale {scale}"));
        desk
    }

    fn ok(&mut self, cmd: &str) {
        let reply = self.comp.run_command(cmd);
        assert!(reply.contains("\"success\": true"), "{cmd}: {reply}");
    }

    /// Draw and check `frames` frames, 16 ms apart.
    fn run(&mut self, what: &str, frames: usize) -> usize {
        let mut measured = 0;
        for i in 0..frames {
            for c in &mut self.clients {
                c.step();
            }
            self.comp.tick_ms(16.0);
            // The first frames each, where what waits is let go; then every second.
            if i >= 10 && i % 2 == 1 {
                continue;
            }
            let frame = self.comp.capture();
            if let Some(dir) = std::env::var_os("NO_STRETCH_FRAMES") {
                let dir = std::path::PathBuf::from(dir)
                    .join(std::thread::current().name().unwrap_or("t"));
                std::fs::create_dir_all(&dir).unwrap();
                frame
                    .save_png(dir.join(format!("{:04}-{what}-{i:03}.png", self.frame)))
                    .unwrap();
            }
            self.frame += 1;
            if self.dragged
                && let Some((across, down)) = green_cells(&frame)
            {
                assert!(
                    (across / down - 1.0).abs() < 0.05,
                    "{}: {what}, frame {i}: cells of {across:.2} by {down:.2} px: stretched",
                    self.name,
                );
                self.zoomed += 1;
            }
            measured += check(&frame, &format!("{}: {what}, frame {i}", self.name));
        }
        measured
    }

    fn open(&mut self, app_id: &str, fit: Fit, lag: usize) {
        let c = Client::open(&self.comp, app_id, self.scale, fit, lag);
        self.clients.push(c);
    }

    fn close(&mut self, app_id: &str) {
        let i = self
            .clients
            .iter()
            .position(|c| c.app_id == app_id)
            .unwrap();
        drop(self.clients.remove(i));
    }

    /// Every window has opened: from here on none of them may zoom.
    fn all_measured(&mut self) {
        self.run("opened", WHOLE);
        for c in &mut self.clients {
            c.exempt = false;
            c.draw();
        }
        self.run("measured", 3);
    }

    /// Run `cmd` and check the whole animation; something must have been measured.
    fn change(&mut self, cmd: &str) {
        self.ok(cmd);
        let measured = self.run(cmd, WHOLE);
        assert!(measured > 3000, "{}: {cmd}: {measured} cells", self.name);
    }

    /// Three tiles whose clients answer 1, 3 and 6 frames late, one of them a terminal.
    fn three(scale: f64, decorated: bool) -> Self {
        let mut d = Self::new(scale, decorated);
        d.open("a", Fit::Exact, 1);
        d.run("open a", 4);
        d.open("b", Fit::Cells, 3);
        d.run("open b", 4);
        d.open("c", Fit::Exact, 6);
        d.all_measured();
        d
    }
}

/// Opens and closes with one to four tiles, nested splits, tabs and a floating window, each
/// watched to its end.
fn opens_and_closes(scale: f64) {
    let mut d = Desk::new(scale, false);
    d.open("a", Fit::Exact, 1);
    d.all_measured();
    d.open("b", Fit::Cells, 4);
    d.run("the 2nd tile opens", WHOLE);
    d.all_measured();
    d.open("c", Fit::Exact, 2);
    d.run("the 3rd tile opens", WHOLE);
    d.all_measured();
    d.ok("[app_id=b] focus, splitv");
    d.open("n", Fit::Exact, 3);
    d.run("a tile opens in a nested split", WHOLE);
    d.all_measured();
    d.close("n");
    d.run("the nested tile closes", WHOLE);
    d.close("a");
    d.run("the 1st of 3 tiles closes", WHOLE);
    d.ok("[app_id=b] focus, layout tabbed");
    d.run("tabs", WHOLE);
    d.open("t", Fit::Exact, 2);
    d.run("a tab opens", WHOLE);
    d.close("t");
    d.run("a tab closes", WHOLE);
    d.close("c");
    d.run("the last but one closes", WHOLE);
}

/// Changes that come while the last one still runs.
fn interrupted(scale: f64) {
    let mut d = Desk::three(scale, false);
    for gap in [1, 3, 7, 12] {
        d.open("x", Fit::Exact, 2);
        d.run("x opens", gap);
        d.open("y", Fit::Cells, 5);
        d.run("y opens while x does", gap);
        d.close("x");
        d.run("x closes while y opens", gap);
        d.ok("[app_id=a] focus, move right");
        d.run("a moves meanwhile", gap);
        d.ok("layout toggle split");
        d.run("the split turns meanwhile", gap);
        d.close("y");
        d.run("y closes", WHOLE);
    }
}

/// Keyboard moves in the tree: swaps, into a split and out of it.
fn moves(scale: f64) {
    let mut d = Desk::three(scale, false);
    d.ok("[app_id=b] focus");
    for cmd in [
        "move right",
        "move left",
        "splitv",
        "[app_id=a] focus, move right",
        "move down",
        "move up",
        "move left",
        "[app_id=c] focus, move down",
    ] {
        d.change(cmd);
    }
}

fn layouts(scale: f64) {
    let mut d = Desk::three(scale, false);
    d.ok("[app_id=b] focus");
    for cmd in [
        "layout toggle split",
        "layout toggle split",
        "layout tabbed",
        "layout stacking",
        "layout splitv",
        "layout splith",
        "resize grow width 60 px",
    ] {
        d.change(cmd);
    }
}

/// Out of the tiles and back: floating, fullscreen, another workspace.
fn floating_and_workspaces(scale: f64) {
    let mut d = Desk::three(scale, false);
    d.ok("[app_id=c] focus");
    for cmd in [
        "floating enable",
        "resize set 320 200",
        "move right 80 px",
        "floating disable",
        "fullscreen enable",
        "fullscreen disable",
        "move container to workspace 2",
        "[app_id=c] move container to workspace 1",
    ] {
        d.change(cmd);
    }
}

/// Clients that answer after the settle limit, never, or with a size of their own.
fn odd_clients(scale: f64) {
    let mut d = Desk::three(scale, false);
    d.clients[0].lag = Some(20);
    d.clients[1].lag = None;
    d.clients[2].fit = Fit::AtLeast(400, 300);
    for cmd in [
        "[app_id=a] focus, move right",
        "layout toggle split",
        "[app_id=c] focus, move left",
        "layout toggle split",
    ] {
        d.change(cmd);
    }
    d.open("x", Fit::Exact, 1);
    d.run("x opens beside clients that hang", WHOLE);
    d.close("x");
    d.run("x closes beside clients that hang", WHOLE);
    // The client that hung wakes up in the middle of the next change.
    d.ok("[app_id=b] focus, move left");
    d.run("the hung client's window moves", 5);
    d.clients[1].lag = Some(0);
    d.run("the client that hung answers", WHOLE);
}

/// Real title bars, rounded corners, and the look's own ring.
fn decorated(scale: f64) {
    let mut d = Desk::three(scale, true);
    d.ok("[app_id=b] focus");
    d.change("border normal 2");
    d.change("move right");
    d.change("layout tabbed");
    d.change("layout splitv");
    d.change("layout toggle split");
    d.open("x", Fit::Exact, 2);
    d.run("x opens", WHOLE);
    d.close("x");
    d.run("x closes", WHOLE);
}

/// To an output of another scale and back, the first output watched.
fn across_outputs(scale: f64) {
    let mut d = Desk::three(scale, false);
    d.ok("poise_add_virtual_output TEST-2 960 600");
    d.ok(&format!(
        "output TEST-2 scale {}",
        if scale == 1.5 { 2.0 } else { 1.5 }
    ));
    d.change("[app_id=b] focus, move container to output TEST-2");
    d.ok("[app_id=b] focus, move container to output HEADLESS-1");
    d.run("back from the other output", WHOLE);
}

/// A tile dragged with the mouse: small while it is carried, and never stretched, also from the
/// drop until its client has drawn the new size. The other windows are at their size throughout.
fn dragged_tiles(scale: f64) {
    let mut d = Desk::three(scale, false);
    // In parts of the output.
    let points = [
        // The last tile over the centre of the first, over the lower part of the middle one, and
        // to the left edge of everything.
        ((0.83, 0.5), (0.17, 0.5)),
        ((0.17, 0.5), (0.5, 0.9)),
        ((0.5, 0.73), (0.015, 0.5)),
    ];
    for (from, to) in points {
        let at = |d: &mut Desk, (x, y): (f64, f64)| {
            let (x, y) = (x * f64::from(W) / scale, y * f64::from(H) / scale);
            d.comp.run_command(&format!("poise_motion_abs {x} {y}"));
        };
        at(&mut d, from);
        for c in &mut d.clients {
            c.exempt = c.app_id == "c";
            c.draw();
        }
        d.run("before the drag", 3);
        d.dragged = true;
        d.comp.run_command("poise_key 125 1");
        d.comp.run_command("poise_button 272 1");
        d.comp.run_command("poise_key 125 0");
        d.zoomed = 0;
        for i in 1..=12 {
            let t = f64::from(i) / 12.0;
            let p = (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t);
            at(&mut d, p);
            d.run("carried", 1);
        }
        d.run("held", 20);
        d.comp.run_command("poise_button 272 0");
        d.run("dropped", WHOLE);
        assert!(d.zoomed > 30, "{}: {} frames show it", d.name, d.zoomed);
    }
}

macro_rules! tests {
    ($($test:ident = $what:ident($scale:literal);)+) => {$(
        #[test]
        fn $test() {
            $what($scale);
        }
    )+};
}

tests! {
    opens_and_closes_at_1 = opens_and_closes(1.0);
    opens_and_closes_at_1_5 = opens_and_closes(1.5);
    interrupted_at_1_5 = interrupted(1.5);
    moves_at_1_5 = moves(1.5);
    moves_at_2 = moves(2.0);
    layouts_at_1_5 = layouts(1.5);
    floating_and_workspaces_at_1_5 = floating_and_workspaces(1.5);
    odd_clients_at_1_5 = odd_clients(1.5);
    decorated_at_1_5 = decorated(1.5);
    across_outputs_at_1_5 = across_outputs(1.5);
    across_outputs_at_2 = across_outputs(2.0);
    dragged_tiles_at_1 = dragged_tiles(1.0);
    dragged_tiles_at_1_5 = dragged_tiles(1.5);
}
