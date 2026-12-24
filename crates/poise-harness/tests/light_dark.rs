//! `client.*` as commands, as a shell runs them when the desktop turns light or dark: the look
//! draws with them, fades from the old colours to the new, and leaves nothing of the old ones.

use std::time::Duration;

use poise_config::{PoiseConfig, XwaylandMode};
use poise_harness::{HeadlessCompositor, WaylandTestClient};

const W: u32 = 1000;
const H: u32 = 600;

/// What swaypplet sends, in this order.
const DARK: &str = "client.focused #2a4a3a #2a4a3a #ebdbb2 #a0dcac #a0dcac; \
    client.focused_inactive #32302f #32302f #d5c4a1 #7c6f64 #7c6f64; \
    client.unfocused #32302f #32302f #a89984 #504945 #504945; \
    client.urgent #cc241d #cc241d #fbf1c7 #fb4934 #fb4934";
const LIGHT: &str = "client.focused #cfe3d0 #cfe3d0 #282828 #2f5d3a #2f5d3a; \
    client.focused_inactive #ebdbb2 #ebdbb2 #504945 #a89984 #a89984; \
    client.unfocused #ebdbb2 #ebdbb2 #665c54 #d5c4a1 #d5c4a1; \
    client.urgent #cc241d #cc241d #fbf1c7 #9d0006 #9d0006";

fn plain() -> PoiseConfig {
    PoiseConfig {
        xwayland: XwaylandMode::Disable,
        ..PoiseConfig::default()
    }
}

struct Desk {
    comp: HeadlessCompositor,
    apps: Vec<(WaylandTestClient, u32)>,
}

impl Desk {
    /// Tabs beside a tile, and a floating window; one more tile on the second workspace. The
    /// colours are there before the first window, or never.
    fn new(colors: Option<&str>) -> Self {
        let comp = HeadlessCompositor::start_with_gles(W, H, plain(), true);
        let mut desk = Self {
            comp,
            apps: Vec::new(),
        };
        if let Some(colors) = colors {
            desk.run(colors);
        }
        desk.run("workspace 2");
        desk.open("hidden", 0xFF80_8020);
        desk.run("workspace 1");
        desk.open("left", 0xFF20_4080);
        desk.open("right", 0xFF80_2040);
        desk.run("splith; layout tabbed");
        desk.open("tab", 0xFF40_4040);
        desk.open("loose", 0xFF20_8040);
        desk.run("floating enable");
        desk.run("resize set 300 200");
        desk.run("move position 500 300");
        desk
    }

    fn open(&mut self, name: &str, color: u32) {
        let mut app = WaylandTestClient::connect(&self.comp.wayland_socket);
        app.open_toplevel(name, name);
        app.commit_solid_shm_buffer(color);
        self.apps.push((app, color));
        self.settle();
    }

    fn run(&self, commands: &str) {
        let reply = self.comp.run_command(commands);
        assert!(
            reply.contains("\"success\": true") && !reply.contains("false"),
            "{commands}: {reply}"
        );
    }

    /// Every app draws at the size it was told last, and everything arrives.
    fn settle(&mut self) {
        for _ in 0..3 {
            for (app, color) in &mut self.apps {
                app.pump(Duration::from_millis(20));
                app.commit_solid_shm_buffer(*color);
            }
        }
        self.ticks(1600);
    }

    fn ticks(&self, ms: u32) {
        for _ in 0..ms / 16 {
            self.comp.tick_ms(16.0);
        }
    }

    fn picture(&mut self) -> Vec<u8> {
        self.settle();
        self.comp.capture().data
    }
}

/// Lock the session with a drawn lock surface.
fn lock(desk: &Desk) -> WaylandTestClient {
    let mut locker = WaylandTestClient::connect(&desk.comp.wayland_socket);
    let qh = locker.queue.handle();
    let state = &mut locker.state;
    let lock = state.session_lock_mgr.as_ref().unwrap().lock(&qh, ());
    let surface = state.compositor.as_ref().unwrap().create_surface(&qh, ());
    let lock_surface = lock.get_lock_surface(&surface, state.output.as_ref().unwrap(), &qh, ());
    state.surface = Some(surface);
    state.session_lock = Some(lock);
    state.lock_surface = Some(lock_surface);
    locker.pump(Duration::from_millis(60));
    desk.ticks(64);
    assert!(
        locker.pump_until(|s| s.session_locked_event && s.pending_lock_configure.is_some()),
        "session must lock"
    );
    let (serial, _, _) = locker.state.pending_lock_configure.take().unwrap();
    let lock_surface = locker.state.lock_surface.as_ref().unwrap();
    lock_surface.ack_configure(serial);
    locker.commit_solid_shm_buffer(0xFF10_1014);
    locker
}

/// How many pixels differ.
#[track_caller]
fn differ(a: &[u8], b: &[u8]) -> usize {
    assert_eq!(a.len(), b.len());
    let far = |(a, b): (&u8, &u8)| a.abs_diff(*b) > 2;
    a.chunks(4)
        .zip(b.chunks(4))
        .filter(|(a, b)| a.iter().zip(b.iter()).any(far))
        .count()
}

/// The sum of all differences: how far one picture is from another.
fn distance(a: &[u8], b: &[u8]) -> u64 {
    let pairs = a.iter().zip(b);
    pairs.map(|(a, b)| u64::from(a.abs_diff(*b))).sum()
}

#[test]
fn a_switch_fades_both_ways_and_ends_as_if_it_had_always_been_so() {
    let dark = Desk::new(Some(DARK)).picture();
    let light = Desk::new(Some(LIGHT)).picture();
    assert!(differ(&dark, &light) > 1000, "the two modes look the same");

    let mut desk = Desk::new(Some(DARK));
    assert_eq!(differ(&desk.picture(), &dark), 0);
    for (colors, from, to) in [(LIGHT, &dark, &light), (DARK, &light, &dark)] {
        desk.run(colors);
        let all = distance(from, to);
        let mut last = 0;
        for step in 0..6 {
            desk.ticks(80);
            let shot = desk.comp.capture().data;
            let gone = distance(from, &shot);
            // Rounding of two pictures that hardly differ any more.
            assert!(gone + all / 50 >= last, "step {step} goes back");
            if step < 3 {
                assert!(differ(&shot, to) > 0, "there too soon, in step {step}");
                assert!(gone > 0, "nothing moves in step {step}");
            }
            last = gone;
        }
        desk.ticks(64);
        assert_eq!(differ(&desk.comp.capture().data, to), 0, "the end");
    }
}

/// A switch back in the middle turns around where it is, with no jump.
#[test]
fn a_switch_back_on_the_way_turns_around() {
    let mut desk = Desk::new(Some(DARK));
    let dark = desk.picture();
    desk.run(LIGHT);
    desk.ticks(160);
    let half = desk.comp.capture().data;
    desk.run(DARK);
    let turned = desk.comp.capture().data;
    assert!(differ(&half, &dark) > 0);
    assert!(
        distance(&half, &turned) * 10 < distance(&half, &dark),
        "it jumps"
    );
    desk.ticks(640);
    assert_eq!(differ(&desk.comp.capture().data, &dark), 0);
}

/// What was not on the screen during the switch has the new colours when it comes.
#[test]
fn hidden_workspaces_and_new_windows_have_the_new_colours() {
    let there = |colors: &[&str]| {
        let mut desk = Desk::new(Some(colors[0]));
        for colors in &colors[1..] {
            desk.run(colors);
        }
        desk.settle();
        desk.run("workspace 2");
        // Long enough for the workspace, and shorter than another fade of the colours would be.
        desk.ticks(1600);
        let hidden = desk.comp.capture().data;
        desk.open("new", 0xFF50_3010);
        (hidden, desk.picture())
    };
    let (want_hidden, want_new) = there(&[LIGHT]);
    let (hidden, new) = there(&[DARK, LIGHT]);
    assert_eq!(differ(&hidden, &want_hidden), 0, "the other workspace");
    assert_eq!(differ(&new, &want_new), 0, "the new window");
}

/// The sun sets while the screen is locked, or while one window has the whole screen.
#[test]
fn a_switch_behind_a_lock_or_a_fullscreen_window_is_whole_after_it() {
    let want = Desk::new(Some(LIGHT)).picture();
    let mut desk = Desk::new(Some(DARK));
    let mut locker = lock(&desk);
    desk.run(LIGHT);
    desk.ticks(1600);
    let session_lock = locker.state.session_lock.take().expect("locked");
    session_lock.unlock_and_destroy();
    locker.pump(Duration::from_millis(60));
    assert_eq!(differ(&desk.picture(), &want), 0, "after the lock");

    // The way out of fullscreen may round a pixel otherwise: both go it.
    let through_fullscreen = |colors: &[&str]| {
        let mut desk = Desk::new(Some(colors[0]));
        desk.run("fullscreen enable");
        desk.settle();
        for colors in &colors[1..] {
            desk.run(colors);
        }
        desk.ticks(1600);
        desk.run("fullscreen disable");
        desk.picture()
    };
    let (light, turned) = (
        through_fullscreen(&[LIGHT]),
        through_fullscreen(&[DARK, LIGHT]),
    );
    assert_eq!(differ(&turned, &light), 0, "after fullscreen");
}

#[test]
fn colours_that_are_none_give_an_error_and_change_nothing() {
    let mut desk = Desk::new(Some(DARK));
    let before = desk.picture();
    for bad in [
        "client.focused",
        "client.focused #fff",
        "client.focused #112233 #112233 #zzzzzz",
        "client.focused #112233 #112233 #11223é",
        "client.urgent red red red",
        "client.nobody #112233 #112233 #112233",
    ] {
        let reply = desk.comp.run_command(bad);
        assert!(reply.contains("\"success\": false"), "{bad}: {reply}");
    }
    assert_eq!(differ(&desk.picture(), &before), 0);
    // Three are enough, as in sway.
    desk.run("client.unfocused #112233 #112233 #ffffff");
}

/// As sway: a reload goes back to the config, whether or not the file changed.
#[test]
fn a_reload_brings_the_colours_of_the_config_back() {
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("config");
    let write = |color: &str| {
        let line = format!("client.focused {color} {color} #ffffff {color} {color}\n");
        std::fs::write(&path, line).expect("write");
    };
    write("#204060");
    let comp = HeadlessCompositor::start_with_config_file(W, H, path.clone());
    let set = || {
        let dump: serde_json::Value =
            serde_json::from_str(&comp.run_command("poise_debug_dump")).expect("json");
        dump["set_at_runtime"]["title_colors"].clone()
    };
    let none = serde_json::json!([]);
    assert_eq!(set(), none);
    for text in ["#204060", "#604020"] {
        comp.run_command("client.focused #a0dcac #a0dcac #000000 #a0dcac #a0dcac");
        assert_eq!(set()[0][0], "focused", "{}", set());
        write(text);
        comp.run_command("reload");
        assert_eq!(set(), none, "after a reload with {text}");
    }
}
