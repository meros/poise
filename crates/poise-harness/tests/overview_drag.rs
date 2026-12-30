//! Windows that the pointer takes to another place in the overview: they land where the preview
//! was, on any workspace and screen, and nobody is told before that.

use std::time::Duration;

use poise_config::PoiseConfig;
use poise_harness::common::run;
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use serde_json::Value;

pub const W: f64 = 1280.0;
pub const H: f64 = 720.0;
const ESCAPE: u32 = 1;

pub type Box4 = [f64; 4];

pub fn config() -> PoiseConfig {
    let mut config = PoiseConfig::default();
    config.layout.inner_gap = 0.0;
    config.layout.outer_gap = 0.0;
    // No border, so a drawn rect is the layout rect.
    config.appearance.border_width = 0.0;
    config.xwayland = poise_config::XwaylandMode::Disable;
    config
}

/// A session with windows, and where the pointer is.
pub struct Desk {
    pub comp: HeadlessCompositor,
    clients: Vec<WaylandTestClient>,
}

impl Desk {
    pub fn new(comp: HeadlessCompositor) -> Self {
        Self {
            comp,
            clients: Vec::new(),
        }
    }

    pub fn one_screen() -> Self {
        Self::new(HeadlessCompositor::start_with_manual_clock(
            W as u32,
            H as u32,
            config(),
        ))
    }

    pub fn run(&self, command: &str) {
        run(&self.comp, command);
    }

    pub fn open(&mut self, name: &str) -> u64 {
        let mut client = WaylandTestClient::connect(&self.comp.wayland_socket);
        client.open_toplevel(name, name);
        client.commit_solid_shm_buffer(0xFF80_2020);
        client.pump(Duration::from_millis(30));
        self.comp.tick_ms(400.0);
        self.clients.push(client);
        self.look()["focused"].as_u64().expect("the new window")
    }

    /// Let every client draw what it was told, and the springs come to rest.
    pub fn settle(&mut self) {
        for _ in 0..3 {
            self.draw();
            self.comp.tick_ms(500.0);
        }
    }

    /// Every client draws at the size it was told.
    pub fn draw(&mut self) {
        for c in &mut self.clients {
            c.commit_solid_shm_buffer(0xFF30_6090);
            c.pump(Duration::from_millis(10));
        }
    }

    pub fn overview(&mut self) {
        self.settle();
        self.run("poise_overview open");
        self.settle();
    }

    pub fn look(&self) -> Value {
        serde_json::from_str(&self.comp.inspect("overview")).expect("json")
    }

    pub fn drawn(&self, id: u64) -> Box4 {
        let state = self.look();
        let windows = state["windows"].as_array().unwrap();
        let found = windows.iter().find(|w| w["id"].as_u64() == Some(id));
        rect(&found.unwrap_or_else(|| panic!("window {id} is drawn: {state}"))["drawn"])
    }

    /// The picture of a workspace.
    pub fn picture(&self, name: &str) -> Option<Box4> {
        let state = self.look();
        let all = state["pictures"].as_array().expect("pictures");
        let found = all.iter().find(|p| p["workspace"] == name);
        found.map(|p| rect(&p["rect"]))
    }

    /// The empty last place of a screen.
    pub fn new_place(&self, screen: usize) -> Box4 {
        rect(&self.look()["new_places"][screen]["rect"])
    }

    /// The shape where a drop now puts the window.
    pub fn preview(&self) -> Option<Box4> {
        let state = self.look();
        let all = state["previews"].as_array().expect("previews");
        all.iter().find(|p| p[0] == "Drop").map(|p| rect(&p[1]))
    }

    pub fn point(&self, (x, y): (f64, f64)) {
        self.run(&format!("poise_motion_abs {x} {y}"));
    }

    pub fn button(&self, down: bool) {
        self.run(&format!("poise_button 272 {}", u8::from(down)));
    }

    /// Take `id` by its middle to `to`.
    pub fn carry(&self, id: u64, to: (f64, f64)) {
        self.point(center(self.drawn(id)));
        self.button(true);
        self.point(to);
    }

    pub fn active(&self) -> bool {
        self.look()["active"] == true
    }

    pub fn workspace(&self) -> String {
        self.look()["workspace"].as_str().expect("one").to_string()
    }

    /// The names of the workspaces that are there.
    pub fn workspaces(&self) -> Vec<String> {
        let state = self.look();
        let all = state["pictures"].as_array().expect("pictures");
        let name = |p: &Value| p["workspace"].as_str().unwrap().to_string();
        all.iter().map(name).collect()
    }

    /// Which clients were asked to close.
    pub fn closes(&mut self) -> Vec<bool> {
        self.draw();
        let asked = self.clients.iter().map(|c| c.state.close_requested);
        asked.collect()
    }

    /// How often each client was told a size.
    pub fn told(&mut self) -> Vec<u32> {
        for c in &mut self.clients {
            c.pump(Duration::from_millis(20));
        }
        (self.clients.iter())
            .map(|c| c.state.configure_count as u32)
            .collect()
    }
}

pub fn rect(value: &Value) -> Box4 {
    [0, 1, 2, 3].map(|i| value[i].as_f64().expect("a number"))
}

pub fn center(r: Box4) -> (f64, f64) {
    part(r, 0.5, 0.5)
}

pub fn part(r: Box4, x: f64, y: f64) -> (f64, f64) {
    (r[0] + r[2] * x, r[1] + r[3] * y)
}

#[track_caller]
pub fn same(a: Box4, b: Box4) {
    let near = a.iter().zip(b).all(|(a, b)| (a - b).abs() <= 1.0);
    assert!(near, "{a:?} is not {b:?}");
}

/// In its own picture and to another workspace: the preview is the place, and the user stays.
#[test]
fn a_drop_lands_where_the_preview_was() {
    let mut desk = Desk::one_screen();
    let (a, b) = (desk.open("a"), desk.open("b"));
    desk.run("workspace 2");
    let c = desk.open("c");
    desk.run("workspace 1");
    desk.overview();
    let told = desk.told();
    let small = desk.drawn(a);

    // To the right of b, which goes to the left for it.
    desk.carry(a, part(desk.drawn(b), 0.95, 0.5));
    let place = desk.preview().expect("a place beside b");
    same(place, desk.drawn(b));
    // It is under the pointer, by the point it was taken at, as large as in its picture.
    let carried = desk.drawn(a);
    let at = part(desk.drawn(b), 0.95, 0.5);
    same(
        carried,
        [
            at.0 - small[2] / 2.0,
            at.1 - small[3] / 2.0,
            small[2],
            small[3],
        ],
    );
    desk.settle();
    assert_eq!(desk.told(), told, "nobody is told while it is carried");
    desk.button(false);
    desk.settle();
    same(desk.drawn(a), place);
    assert!(desk.active(), "the overview stays up");

    // To the left of c, on a workspace that is not shown.
    desk.carry(a, part(desk.drawn(c), 0.05, 0.5));
    let place = desk.preview().expect("a place beside c");
    let two = desk.picture("2").expect("its picture");
    assert!(place[0] >= two[0] - 1.0 && place[0] + place[2] <= two[0] + two[2]);
    desk.button(false);
    desk.settle();
    same(desk.drawn(a), place);
    let state = desk.look();
    assert_eq!(state["marked"].as_u64(), Some(a), "Return goes to it");
    assert_eq!(state["focused"].as_u64(), Some(b), "the user stays");
    assert_eq!(desk.workspace(), "1");
}

#[test]
fn a_drop_goes_to_another_screen() {
    let comp = HeadlessCompositor::start_with_two_outputs(W as u32, H as u32, config());
    let mut desk = Desk::new(comp);
    let (a, _) = (desk.open("a"), desk.open("b"));
    desk.run("focus output HEADLESS-2");
    let c = desk.open("c");
    desk.run("focus output HEADLESS-1");
    desk.overview();

    desk.carry(a, part(desk.drawn(c), 0.5, 0.95));
    let place = desk.preview().expect("a place below c");
    assert!(place[0] > W, "{place:?}");
    desk.button(false);
    desk.settle();
    same(desk.drawn(a), place);

    // And onto the empty place there.
    desk.carry(a, center(desk.new_place(1)));
    desk.button(false);
    desk.settle();
    let name = desk.workspaces().last().expect("a new one").clone();
    let picture = desk.picture(&name).expect("its picture");
    assert!(picture[0] > W, "{name} is on the other screen: {picture:?}");
    same(desk.drawn(a), picture);
}

/// The empty last place: the workspace gets the lowest number that is free, by a drop and by a
/// click.
#[test]
fn the_empty_place_makes_a_workspace() {
    let mut desk = Desk::one_screen();
    let (a, _) = (desk.open("a"), desk.open("b"));
    desk.run("workspace 3");
    desk.open("c");
    desk.run("workspace 1");
    desk.overview();
    assert_eq!(desk.workspaces(), ["1", "3"]);
    assert_eq!(desk.look()["new_places"][0]["name"], "2");

    desk.carry(a, center(desk.new_place(0)));
    assert_eq!(desk.preview(), None, "the whole place is marked instead");
    desk.button(false);
    desk.settle();
    assert_eq!(desk.workspaces(), ["1", "2", "3"]);
    same(desk.drawn(a), desk.picture("2").expect("the new one"));
    assert!(desk.active() && desk.workspace() == "1", "the user stays");

    desk.point(center(desk.new_place(0)));
    desk.button(true);
    desk.button(false);
    desk.settle();
    assert!(!desk.active());
    assert_eq!(desk.workspace(), "4");
}

/// From an empty workspace the empty place is that one: a drop goes there, and makes no other.
#[test]
fn a_drop_on_the_empty_workspace_one_is_on_goes_there() {
    let mut desk = Desk::one_screen();
    let (a, _) = (desk.open("a"), desk.open("b"));
    desk.run("workspace 7");
    desk.overview();
    assert_eq!(desk.look()["new_places"][0]["name"], "7");
    desk.carry(a, center(desk.new_place(0)));
    desk.button(false);
    desk.settle();
    assert_eq!(desk.workspaces(), ["1", "7"]);
    same(desk.drawn(a), desk.picture("7").expect("its picture"));
}

#[test]
fn escape_and_a_drop_on_nothing_give_it_back() {
    let mut desk = Desk::one_screen();
    let (a, b) = (desk.open("a"), desk.open("b"));
    desk.overview();
    let before = (desk.drawn(a), desk.drawn(b));
    let told = desk.told();

    desk.carry(a, part(desk.drawn(b), 0.95, 0.5));
    desk.run(&format!("poise_key {ESCAPE} 1"));
    desk.run(&format!("poise_key {ESCAPE} 0"));
    desk.button(false);
    desk.settle();
    assert!(desk.active(), "Escape gave the window back and no more");
    same(desk.drawn(a), before.0);

    desk.carry(a, (W / 2.0, H - 3.0));
    assert_eq!(desk.preview(), None);
    desk.button(false);
    desk.settle();
    assert!(desk.active());
    assert_eq!((desk.drawn(a), desk.drawn(b)), before);
    assert_eq!(desk.told(), told);

    // The overview that closes under it gives it back too.
    desk.carry(a, part(desk.drawn(b), 0.95, 0.5));
    desk.run("poise_overview close");
    desk.button(false);
    desk.settle();
    same(desk.drawn(a), [0.0, 0.0, W / 2.0, H]);
}

/// The place is seen: it is tinted above the window that is there now, and only there. The
/// workspace has a line around it while something is over it.
#[test]
fn the_preview_is_above_the_windows() {
    let mut desk = Desk::new(HeadlessCompositor::start_with_gles(
        W as u32,
        H as u32,
        config(),
        true,
    ));
    let (a, b) = (desk.open("a"), desk.open("b"));
    desk.overview();
    let dir = tempfile::tempdir().expect("a folder");
    let look = |desk: &Desk, (x, y): (f64, f64)| {
        let (frame, _) = desk.comp.capture_png(dir.path().join("frame.png"));
        frame.pixel(x as u32, y as u32)
    };
    let (target, low) = (desk.drawn(b), part(desk.drawn(b), 0.5, 0.95));
    let plain = look(&desk, low);
    let [x, y, w, h] = desk.picture("1").expect("its picture");
    let beside = [(x + w + 8.0, y + h * 0.9), (x + w * 0.9, y + h + 10.0)];
    let wallpaper = beside.map(|at| look(&desk, at));
    let line = |desk: &Desk| [-1.0, 0.0, 1.0].map(|by| look(desk, (x + by, y + h * 0.5)));
    let no_line = line(&desk);
    desk.carry(a, part(target, 0.95, 0.2));
    desk.settle();
    let place = desk.preview().expect("a place");
    assert!(low.0 > place[0] && low.1 < place[1] + place[3]);
    assert!(
        low.1 > desk.drawn(a)[1] + desk.drawn(a)[3],
        "clear of the copy"
    );
    assert_ne!(look(&desk, low), plain);
    assert_eq!(beside.map(|at| look(&desk, at)), wallpaper, "not outside");
    assert_ne!(line(&desk), no_line);
    desk.button(false);
    desk.settle();
    assert_eq!(look(&desk, low), plain, "and gone after the drop");
}

#[test]
fn a_press_without_motion_is_a_click() {
    let mut desk = Desk::one_screen();
    let (a, b) = (desk.open("a"), desk.open("b"));
    desk.overview();
    let at = center(desk.drawn(a));
    desk.point(at);
    desk.button(true);
    desk.point((at.0 + 2.0, at.1));
    assert!(desk.active(), "it may become a drag");
    assert_eq!(desk.look()["focused"].as_u64(), Some(b));
    desk.button(false);
    assert!(!desk.active());
    assert_eq!(desk.look()["focused"].as_u64(), Some(a));
}

/// A floating window goes where its picture is let go, and keeps its size.
#[test]
fn a_floating_window_is_carried_too() {
    let mut desk = Desk::one_screen();
    desk.open("a");
    desk.run("workspace 2");
    desk.open("b");
    desk.run("workspace 1");
    let f = desk.open("f");
    desk.run("floating enable");
    desk.run("resize set 400 300");
    desk.overview();
    let two = desk.picture("2").expect("its picture");
    let to = part(two, 0.6, 0.4);
    desk.carry(f, to);
    let carried = desk.drawn(f);
    desk.button(false);
    desk.settle();
    same(desk.drawn(f), carried);
    desk.run("poise_overview close");
    desk.run("workspace 2");
    desk.settle();
    let r = desk.drawn(f);
    assert!((r[2] - 400.0).abs() < 1.0 && (r[3] - 300.0).abs() < 1.0);
    let (x, y) = center(r);
    assert!(
        (x - 0.6 * W).abs() < 3.0 && (y - 0.4 * H).abs() < 3.0,
        "{r:?}"
    );
}

/// It starts from where it is drawn, and flies to its place with no jump and in one piece.
#[test]
fn it_flies_from_the_hand_to_its_place() {
    let mut desk = Desk::one_screen();
    let (a, _) = (desk.open("a"), desk.open("b"));
    desk.run("workspace 2");
    let c = desk.open("c");
    desk.run("workspace 1");
    desk.overview();
    desk.carry(a, part(desk.drawn(c), 0.05, 0.9));
    let (from, to) = (desk.drawn(a), desk.preview().expect("a place"));
    desk.button(false);
    let mut last = from;
    let way = |r: Box4| (center(r).0 - center(to).0).hypot(center(r).1 - center(to).1);
    let all = way(from);
    for step in 0..60 {
        desk.comp.tick_ms(8.0);
        let now = desk.drawn(a);
        let moved = (center(now).0 - center(last).0).hypot(center(now).1 - center(last).1);
        assert!(moved < all * 0.25 + 2.0, "step {step}: {last:?} to {now:?}");
        last = now;
    }
    desk.settle();
    same(desk.drawn(a), to);
}

/// A strip of `columns` windows of half a screen each on workspace 1, and one window on 2.
fn strip(columns: usize) -> (Desk, Vec<u64>, u64) {
    let mut desk = Desk::one_screen();
    desk.run("poise_engine scrolling");
    let windows = (0..columns).map(|i| desk.open(&format!("w{i}"))).collect();
    desk.run("workspace 2");
    let other = desk.open("other");
    desk.run("workspace 1");
    // The switch comes to rest. Not longer: after 3 s out of sight a window is told so.
    for _ in 0..6 {
        desk.comp.tick_ms(100.0);
    }
    (desk, windows, other)
}

fn within(r: Box4, outer: Box4) -> bool {
    r[0] >= outer[0] - 1.0
        && r[1] >= outer[1] - 1.0
        && r[0] + r[2] <= outer[0] + outer[2] + 1.0
        && r[1] + r[3] <= outer[1] + outer[3] + 1.0
}

/// All of a strip is in its picture, from two screens to ten, and each window can be marked.
#[test]
fn a_strip_is_shown_whole() {
    for columns in [4, 20] {
        let (mut desk, windows, other) = strip(columns);
        let before = desk.drawn(windows[columns - 1]);
        let told = desk.told();
        desk.overview();
        assert_eq!(desk.told(), told, "nobody is told");
        let picture = desk.picture("1").expect("its picture");
        assert!(within(picture, [0.0, 0.0, W, H]), "{picture:?}");
        let want = picture[2] / columns as f64;
        for (i, id) in windows.iter().enumerate() {
            let r = desk.drawn(*id);
            same(
                r,
                [picture[0] + want * i as f64, picture[1], want, picture[3]],
            );
        }
        let state = desk.look();
        let tiles = state["tiles"].as_array().expect("tiles");
        assert_eq!(tiles.len(), columns + 1, "{state}");
        let other = desk.drawn(other);
        assert!(other[3] >= picture[3] - 1.0, "{other:?} {picture:?}");

        // It closes to where it was.
        desk.run("poise_overview close");
        desk.settle();
        same(desk.drawn(windows[columns - 1]), before);
    }
}

/// A click on a window far along the strip goes there, straight: the way back ends where the
/// strip is scrolled to then.
#[test]
fn a_click_goes_to_a_window_far_along_the_strip() {
    let (mut desk, windows, _) = strip(8);
    desk.overview();
    assert_eq!(desk.look()["focused"].as_u64(), windows.last().copied());
    desk.point(center(desk.drawn(windows[0])));
    desk.button(true);
    desk.button(false);
    assert!(!desk.active());
    desk.draw();
    let mut last = desk.drawn(windows[0]);
    for _ in 0..60 {
        desk.comp.tick_ms(16.0);
        let now = desk.drawn(windows[0]);
        assert!(
            (now[0] - last[0]).abs() < W / 4.0 && now[0] > -W / 4.0,
            "it jumps from {last:?} to {now:?}"
        );
        last = now;
    }
    desk.settle();
    same(desk.drawn(windows[0]), [0.0, 0.0, W / 2.0, H]);
    assert_eq!(desk.look()["focused"].as_u64(), Some(windows[0]));
}

/// Along the strip, far from what the screen shows of it, and from another workspace.
#[test]
fn a_drop_on_a_strip_lands_where_the_preview_was() {
    let (mut desk, windows, other) = strip(8);
    desk.overview();
    let picture = desk.picture("1").expect("its picture");
    // The last one to the left of the second.
    desk.carry(windows[7], part(desk.drawn(windows[1]), 0.05, 0.5));
    let place = desk.preview().expect("a place");
    same(place, desk.drawn(windows[1]));
    desk.button(false);
    desk.settle();
    same(desk.drawn(windows[7]), place);
    same(desk.picture("1").expect("as wide as before"), picture);

    // One more at the end: there is no room yet, and the preview is at the edge.
    desk.carry(other, part(desk.drawn(windows[6]), 0.95, 0.5));
    let place = desk.preview().expect("a place");
    assert!(within(place, picture), "{place:?} {picture:?}");
    assert!((place[0] + place[2] - picture[0] - picture[2]).abs() < 1.0);
    // In the hand it gets as large as the windows there.
    desk.settle();
    let held = desk.drawn(other);
    assert!((held[3] - picture[3]).abs() < 1.0, "{held:?} {picture:?}");
    desk.button(false);
    desk.settle();
    let (own, before) = (desk.drawn(other), desk.drawn(windows[6]));
    assert!(
        (own[0] - before[0] - before[2]).abs() < 1.0,
        "{own:?} {before:?}"
    );
    assert!(within(own, desk.picture("1").expect("wider now")));
}

/// What floats above a strip is above the part that the screen shows, also when it is let go
/// further along.
#[test]
fn a_floating_window_stays_on_the_screen_of_a_strip() {
    let (mut desk, windows, _) = strip(8);
    let float = desk.open("float");
    desk.run("floating enable");
    desk.run("resize set 400 300");
    desk.run("move position 100 100");
    desk.settle();
    let (on_screen, under) = (desk.drawn(float), desk.drawn(windows[7]));
    desk.run("poise_overview open");
    desk.settle();
    let picture = desk.picture("1").expect("its picture");
    let scale = picture[3] / H;
    let (small, below) = (desk.drawn(float), desk.drawn(windows[7]));
    assert!(within(small, picture));
    let from = |a: Box4, b: Box4| a[0] - b[0];
    assert!((from(small, below) - from(on_screen, under) * scale).abs() < 1.0);

    desk.carry(float, part(desk.drawn(windows[0]), 0.5, 0.5));
    desk.button(false);
    desk.settle();
    desk.run("poise_overview close");
    desk.settle();
    let r = desk.drawn(float);
    assert!(r[0] + r[2] > 0.0 && r[0] < W, "it can be seen: {r:?}");
}

/// A stack that is zoomed out fills the same places in the pictures, and a tile of it is carried
/// to a strip at the size of the windows there.
#[test]
fn a_zoomed_out_tile_fills_its_place_and_goes_to_a_strip() {
    let (mut desk, strip, _) = strip(8);
    desk.run("workspace 3");
    desk.run("poise_engine master-stack");
    let (master, tile) = (desk.open("master"), desk.open("tile"));
    desk.settle();
    let on_screen = desk.drawn(tile);
    desk.run("poise_layout stack_zoom on");
    desk.settle();
    same(desk.drawn(tile), on_screen);
    desk.overview();
    let picture = desk.picture("3").expect("its picture");
    let scale = picture[3] / H;
    let at = |r: Box4| {
        let (x, y) = (picture[0] + r[0] * scale, picture[1] + r[1] * scale);
        [x, y, r[2] * scale, r[3] * scale]
    };
    same(desk.drawn(tile), at(on_screen));
    same(desk.drawn(master), at([0.0, 0.0, on_screen[0], H]));

    let long = desk.picture("1").expect("its picture");
    desk.carry(tile, part(desk.drawn(strip[1]), 0.05, 0.5));
    desk.settle();
    assert!((desk.drawn(tile)[3] - long[3]).abs() < 1.0);
    let place = desk.preview().expect("a place");
    same(place, desk.drawn(strip[1]));
    desk.button(false);
    desk.settle();
    let (own, next) = (desk.drawn(tile), desk.drawn(strip[1]));
    assert!((own[0] + own[2] - next[0]).abs() < 1.0, "{own:?} {next:?}");
    assert!((own[2] - next[2]).abs() < 1.0, "{own:?} {next:?}");
}

/// The place on a strip on which nothing floats, and the one that the only window of a workspace
/// left, are drawn in their pictures and not as large as the screen, also while they fade out.
#[test]
fn the_preview_on_a_strip_is_drawn_in_its_picture() {
    let mut desk = Desk::new(HeadlessCompositor::start_with_gles(
        W as u32,
        H as u32,
        config(),
        true,
    ));
    desk.run("poise_engine scrolling");
    let windows = ["a", "b", "c"].map(|name| desk.open(name));
    desk.run("workspace 2");
    let other = desk.open("other");
    desk.run("workspace 1");
    desk.overview();
    let dir = tempfile::tempdir().expect("a folder");
    let look = |desk: &Desk, at: &[(f64, f64)]| {
        let (frame, _) = desk.comp.capture_png(dir.path().join("frame.png"));
        let pixel = |&(x, y): &(f64, f64)| frame.pixel(x as u32, y as u32);
        at.iter().map(pixel).collect::<Vec<_>>()
    };
    let corners = [
        (12.0, 12.0),
        (W - 12.0, 12.0),
        (12.0, H - 12.0),
        (W - 12.0, H - 12.0),
        (W - 12.0, H / 2.0),
        (12.0, H / 2.0),
    ];
    let wallpaper = look(&desk, &corners);
    for (id, x) in [(windows[0], 0.95), (other, 0.05)] {
        let target = desk.drawn(windows[2]);
        let low = [part(target, 0.5, 0.95)];
        let plain = look(&desk, &low);
        desk.carry(id, part(target, x, 0.2));
        desk.settle();
        let place = desk.preview().expect("a place");
        assert!(within(place, desk.picture("1").expect("its picture")));
        assert_ne!(look(&desk, &low), plain, "it is seen on the strip");
        assert_eq!(look(&desk, &corners), wallpaper, "not outside");
        desk.run(&format!("poise_key {ESCAPE} 1"));
        desk.run(&format!("poise_key {ESCAPE} 0"));
        desk.button(false);
        for _ in 0..3 {
            desk.comp.tick_ms(16.0);
            assert_eq!(look(&desk, &corners), wallpaper, "nor as it goes away");
        }
        desk.settle();
    }
}

/// Windows come and go below a hand that stands still: the preview is where a motion on the spot
/// would put it, without that motion.
#[test]
fn a_still_hand_is_over_what_is_below_it_now() {
    let mut desk = Desk::one_screen();
    let (a, b) = (desk.open("a"), desk.open("b"));
    desk.overview();
    let hand = part(desk.drawn(b), 0.8, 0.5);
    desk.carry(a, hand);
    desk.settle();
    let mut last = desk.preview();
    for step in ["open", "open", "close", "workspace"] {
        match step {
            "open" => {
                desk.open(step);
            }
            "close" => drop(desk.clients.remove(1)),
            // Another workspace below makes every picture go to another place.
            _ => desk.run("[title=\"open\"] move container to workspace 7"),
        }
        desk.settle();
        let still = desk.preview();
        desk.point(hand);
        desk.settle();
        assert_eq!(still, desk.preview(), "after {step}");
        assert_ne!(still, last, "{step} moved nothing below the hand");
        last = still;
    }
}
