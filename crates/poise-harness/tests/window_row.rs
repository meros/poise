//! Tier 3: the row of windows used last, while Alt+Tab is held (docs/OVERVIEW.md, the window
//! switcher): when it shows, what is in it and where, how it ends, and what a share shows of it.
//!
//! `ROW_FRAMES=<dir>` keeps the pictures as PNG.

use std::time::Duration;

use poise_config::{PoiseConfig, WallpaperConfig, XwaylandMode};
use poise_harness::common::{flat_config, lock, run, unlock};
use poise_harness::frame;
use poise_harness::hosted::HostedDesk;
use poise_harness::input_client::InputTestClient;
use poise_harness::taker::Taker;
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use poise_render::RgbaFrame;
use serde_json::Value;

const W: u32 = 1600;
const H: u32 = 900;
const ESCAPE: u32 = 1;
const TAB: u32 = 15;
const ENTER: u32 = 28;
const A: u32 = 30;
const SHIFT: u32 = 42;
const ALT: u32 = 56;
const LEFT: u32 = 105;
const RIGHT: u32 = 106;
const BUTTON: u32 = 272;

const COLORS: [u32; 6] = [
    0xFFE0_1818,
    0xFF20_A030,
    0xFF28_28E6,
    0xFFE0_C020,
    0xFF20_C0C0,
    0xFFC0_30C0,
];

const KEYS: &str = "focus_follows_mouse no\n\
    bindsym Mod1+Tab poise_window_switcher next\n\
    bindsym Mod1+Shift+Tab poise_window_switcher prev\n\
    bindsym Mod4+1 workspace number 1\n\
    bindsym Mod4+2 workspace number 2\n";

struct Desk {
    comp: HeadlessCompositor,
    apps: Vec<(String, WaylandTestClient, u32)>,
    /// Time stands still between ticks.
    ticks: bool,
}

fn config(more: &str) -> PoiseConfig {
    let parsed = poise_config::sway::parse_sway_config(&format!("{KEYS}{more}"));
    let flat = flat_config();
    let mut config = PoiseConfig {
        xwayland: XwaylandMode::Disable,
        wallpaper: WallpaperConfig {
            path: Some("#404448".into()),
            mode: "solid_color".to_string(),
        },
        layout: flat.layout,
        ..parsed
    };
    config.appearance.border_width = 0.0;
    config
}

/// A window of the row, as it is shown.
#[derive(Debug, Clone, PartialEq)]
struct Card {
    window: u64,
    rect: [f64; 4],
    title: String,
    /// Only the picked one has them.
    words: Option<String>,
    key: Option<String>,
}

impl Card {
    fn middle(&self) -> (f64, f64) {
        let [x, y, w, h] = self.rect;
        (x + w / 2.0, y + h / 2.0)
    }
}

impl Desk {
    fn on(comp: HeadlessCompositor) -> Self {
        Self {
            comp,
            apps: Vec::new(),
            ticks: true,
        }
    }

    /// Windows `app1` to `app<n>` side by side, each used after the one before it.
    fn new(n: usize) -> Self {
        Self::with(n, "")
    }

    fn with(n: usize, more: &str) -> Self {
        let comp = HeadlessCompositor::start_with_gles(W, H, config(more), true);
        let mut desk = Self::on(comp);
        for i in 1..=n {
            desk.open(&format!("app{i}"));
        }
        desk
    }

    /// A window in a colour of its own, which is used.
    fn open(&mut self, name: &str) {
        let color = COLORS[self.apps.len() % COLORS.len()];
        let mut app = WaylandTestClient::connect(&self.comp.wayland_socket);
        app.open_toplevel(name, name);
        app.pump_until(|s| s.configure_count > 0);
        app.commit_solid_shm_buffer(color);
        app.pump(Duration::from_millis(20));
        self.apps.push((name.to_string(), app, color));
        self.rest();
        self.press(A);
        self.fill();
    }

    /// Every app draws the size it has.
    fn fill(&mut self) {
        for (_, app, color) in &mut self.apps {
            app.pump(Duration::from_millis(5));
            app.commit_solid_shm_buffer(*color);
            app.pump(Duration::from_millis(5));
        }
        if self.ticks {
            self.comp.tick_ms(16.0);
        }
    }

    fn run(&self, command: &str) {
        run(&self.comp, command);
    }

    fn key(&self, code: u32, down: bool) {
        self.run(&format!("poise_key {code} {}", u8::from(down)));
    }

    fn press(&self, code: u32) {
        self.key(code, true);
        self.key(code, false);
    }

    /// Time goes by until nothing moves.
    fn rest(&self) {
        if !self.ticks {
            return;
        }
        for _ in 0..60 {
            self.comp.tick_ms(16.0);
        }
    }

    /// Alt is down, Tab was pressed `times` times, and the row is at rest.
    fn hold(&self, times: usize) {
        self.key(ALT, true);
        for _ in 0..times {
            self.press(TAB);
        }
        self.rest();
    }

    fn look(&self) -> Value {
        serde_json::from_str(&self.comp.inspect("overview")).expect("json")
    }

    fn shows(&self) -> bool {
        let row = &self.look()["window_row"];
        row["shows"] == true && row["leaves"] == false
    }

    /// The pictures from the left.
    fn cards(&self) -> Vec<Card> {
        let look = self.look();
        let Some(cards) = look["window_row"]["cards"].as_array() else {
            return Vec::new();
        };
        let text = |v: &Value| v.as_str().map(str::to_string);
        let card = |c: &Value| Card {
            window: c["window"].as_u64().expect("an id"),
            rect: [0, 1, 2, 3].map(|i| c["rect"][i].as_f64().expect("a number")),
            title: text(&c["title"]).expect("a title"),
            words: text(&c["words"]),
            key: text(&c["key"]),
        };
        cards.iter().map(card).collect()
    }

    fn titles(&self) -> Vec<String> {
        self.cards().into_iter().map(|c| c.title).collect()
    }

    #[track_caller]
    fn picked(&self) -> Card {
        let mut picked = self.cards().into_iter().filter(|c| c.words.is_some());
        let card = picked.next().expect("one is picked");
        assert_eq!(picked.next(), None, "only one is");
        card
    }

    fn here(&self) -> String {
        fn focused(node: &poise_ipc::IpcTreeNode) -> Option<String> {
            if node.focused {
                return Some(node.app_id.clone().unwrap_or_default());
            }
            let below = node.nodes.iter().chain(&node.floating_nodes);
            below.into_iter().find_map(focused)
        }
        focused(&self.comp.get_tree()).unwrap_or_default()
    }

    fn click(&self, (x, y): (f64, f64)) {
        self.run(&format!("poise_motion_abs {x} {y}"));
        self.run(&format!("poise_button {BUTTON} 1"));
        self.run(&format!("poise_button {BUTTON} 0"));
    }

    fn shot(&self, name: &str) -> RgbaFrame {
        let frame = if self.ticks {
            self.comp.capture()
        } else {
            // What the renderer of the screen draws.
            Taker::portal(&self.comp.wayland_socket).take("screen")
        };
        frame::keep("ROW_FRAMES", name, &frame);
        frame
    }

    fn color(&self, name: &str) -> u32 {
        let app = self.apps.iter().find(|(n, ..)| n == name);
        app.expect("an app").2
    }

    /// The picture of each card in sight is that of its window.
    #[track_caller]
    fn check_pictures(&self, name: &str) -> RgbaFrame {
        let frame = self.shot(name);
        for card in self.cards() {
            let (x, y) = card.middle();
            if x > 2.0 && x < f64::from(frame.width) - 2.0 {
                let px = frame.pixel(x as u32, y as u32);
                let want = self.color(&card.title);
                assert!(frame::near(px, want, 11), "{name}: {card:?} is {px:?}");
            }
        }
        frame
    }
}

#[test]
fn it_shows_after_a_moment_and_never_for_a_tap() {
    let desk = Desk::new(3);
    let before = desk.shot("before");
    desk.key(ALT, true);
    desk.press(TAB);
    desk.comp.tick_ms(100.0);
    assert!(desk.look()["window_row"].is_null(), "a tap costs nothing");
    desk.comp.tick_ms(60.0);
    assert!(!desk.shows() && !desk.cards().is_empty(), "it is ready");
    let same = desk.comp.capture().data == before.data;
    assert!(same, "nobody sees it");
    desk.comp.tick_ms(16.0);
    assert!(desk.shows());
    desk.rest();
    desk.check_pictures("held");
    desk.key(ALT, false);
    assert_eq!((desk.here().as_str(), desk.shows()), ("app2", false));
    desk.rest();
    assert!(desk.look()["window_row"].is_null(), "nothing is left");

    // The timer of a tap shows nothing later on, also not in the next hold.
    desk.hold(0);
    desk.press(TAB);
    desk.key(ALT, false);
    desk.comp.tick_ms(100.0);
    desk.key(ALT, true);
    desk.press(TAB);
    desk.comp.tick_ms(100.0);
    assert!(!desk.shows());
    desk.comp.tick_ms(80.0);
    assert!(desk.shows());
}

#[test]
fn a_second_press_shows_it_at_once() {
    let desk = Desk::new(3);
    desk.key(ALT, true);
    desk.press(TAB);
    assert!(!desk.shows());
    desk.press(TAB);
    assert!(desk.shows());
    assert_eq!(desk.picked().title, "app1");
    // The focus stays until the key comes up.
    assert_eq!(desk.here(), "app3");
    desk.key(ALT, false);
    assert_eq!(desk.here(), "app1");
}

#[test]
fn the_picked_one_is_in_the_middle_and_the_largest_and_says_where_it_is() {
    let mut desk = Desk::new(2);
    desk.run("workspace number 2");
    for name in ["app3", "app4", "app5", "app6"] {
        desk.open(name);
    }
    desk.hold(2);
    let picked = desk.picked();
    assert_eq!(picked.title, "app4");
    assert_eq!(picked.words.as_deref(), Some("app4 · 3 of 6"));
    assert_eq!(picked.key.as_deref(), Some("2"));
    assert!((picked.middle().0 - f64::from(W) / 2.0).abs() < 1.0);
    let cards = desk.cards();
    assert_eq!(desk.titles()[..3], ["app6", "app5", "app4"]);
    let area = |c: &Card| c.rect[2] * c.rect[3];
    for card in cards.iter().filter(|c| c.words.is_none()) {
        assert!(area(card) < area(&picked), "{card:?}");
    }
    let apart = |w: &[Card]| w[0].rect[0] + w[0].rect[2] < w[1].rect[0];
    assert!(cards.windows(2).all(apart), "{cards:?}");
    desk.check_pictures("six");
    desk.press(TAB);
    desk.press(TAB);
    desk.rest();
    let picked = desk.picked();
    assert_eq!(picked.words.as_deref(), Some("app2 · 5 of 6"));
    assert_eq!(picked.key.as_deref(), Some("1"));
    // Back to the start.
    desk.key(SHIFT, true);
    for _ in 0..6 {
        desk.press(TAB);
    }
    desk.key(SHIFT, false);
    desk.rest();
    let picked = desk.picked();
    assert_eq!(picked.title, "app6");
    assert_eq!(
        picked.words.as_deref(),
        Some("app6 · you are here · 1 of 6")
    );
}

#[test]
fn one_window_has_no_row_and_two_have_one() {
    let desk = Desk::new(1);
    desk.hold(3);
    assert!(!desk.shows());
    desk.key(ALT, false);
    assert_eq!(desk.here(), "app1");

    let desk = Desk::new(2);
    desk.hold(1);
    assert_eq!(desk.titles(), ["app2", "app1"]);
    desk.check_pictures("two");
}

#[test]
fn from_an_empty_workspace_it_starts_with_the_last_used() {
    let desk = Desk::new(3);
    desk.run("workspace number 2");
    desk.hold(1);
    assert_eq!(desk.picked().title, "app3");
    let words = desk.picked().words;
    assert_eq!(words.as_deref(), Some("app3 · 1 of 3"));
    desk.key(SHIFT, true);
    desk.press(TAB);
    desk.key(SHIFT, false);
    desk.rest();
    assert!(desk.cards().iter().all(|c| c.words.is_none()));
    desk.key(ALT, false);
    assert_eq!(desk.here(), "");
}

#[test]
fn a_window_that_closes_makes_room_and_one_that_opens_ends_nothing() {
    let mut desk = Desk::new(4);
    desk.hold(2);
    assert_eq!(desk.picked().title, "app2");
    // Another one than the picked one, then that one.
    desk.apps.remove(2);
    desk.apps[0].1.pump(Duration::from_millis(60));
    desk.rest();
    assert_eq!(desk.titles(), ["app4", "app2", "app1"]);
    assert_eq!(desk.picked().title, "app2");
    desk.apps.remove(1);
    desk.apps[0].1.pump(Duration::from_millis(60));
    desk.rest();
    assert_eq!(desk.picked().title, "app1");
    desk.fill();
    desk.check_pictures("closed");

    // It takes the focus, as any window that opens does, and the user still goes to theirs.
    let mut app = WaylandTestClient::connect(&desk.comp.wayland_socket);
    app.open_toplevel("app9", "app9");
    app.pump_until(|s| s.configure_count > 0);
    app.commit_solid_shm_buffer(COLORS[4]);
    app.pump(Duration::from_millis(40));
    desk.apps.push(("app9".into(), app, COLORS[4]));
    desk.fill();
    desk.rest();
    assert_eq!(desk.here(), "app9");
    assert_eq!(desk.titles(), ["app9", "app4", "app1"]);
    assert_eq!(desk.picked().title, "app1");
    desk.key(ALT, false);
    assert_eq!(desk.here(), "app1");
}

#[test]
fn a_window_behind_a_tab_plays_only_while_it_shows() {
    let mut desk = Desk::new(2);
    desk.run("layout tabbed");
    desk.rest();
    desk.fill();
    desk.run("[app_id=app2] focus");
    let app = &mut desk.apps[0].1;
    app.pump(Duration::from_millis(30));
    app.request_frame();
    let waits = app.frames_after(Duration::from_millis(60));
    desk.comp.tick_ms(100.0);
    let app = &mut desk.apps[0].1;
    assert_eq!(
        app.frames_after(Duration::from_millis(60)),
        waits,
        "it sleeps"
    );

    desk.hold(1);
    assert!(desk.picked().words.expect("words").contains("behind a tab"));
    desk.comp.tick_ms(16.0);
    let app = &mut desk.apps[0].1;
    assert!(app.wait_for_frames(waits + 1) > waits, "it is awake");
    let white = 0xFFFF_FFFF;
    app.commit_solid_shm_buffer(white);
    app.pump(Duration::from_millis(30));
    desk.comp.tick_ms(16.0);
    let (x, y) = desk.picked().middle();
    let px = desk.shot("tab").pixel(x as u32, y as u32);
    assert!(frame::near(px, white, 6), "live: {px:?}");

    desk.press(ESCAPE);
    desk.key(ALT, false);
    desk.rest();
    let app = &mut desk.apps[0].1;
    app.pump(Duration::from_millis(30));
    app.request_frame();
    let waits = app.frames_after(Duration::from_millis(60));
    desk.comp.tick_ms(100.0);
    let app = &mut desk.apps[0].1;
    assert_eq!(app.frames_after(Duration::from_millis(60)), waits, "again");
}

/// The renderer keeps a small copy of each picture. An app that draws in shared memory keeps its
/// texture, and the copy still follows: while the row shows, and when it opens again.
#[test]
fn a_picture_is_always_the_last_one_that_the_app_drew() {
    let comp = HeadlessCompositor::start_drawing_in_software_with(1280, 720, |config| {
        *config = PoiseConfig {
            xwayland: XwaylandMode::Disable,
            ..poise_config::sway::parse_sway_config(KEYS)
        };
        config.appearance.animate_layout = false;
    });
    let mut desk = Desk {
        comp,
        apps: Vec::new(),
        ticks: false,
    };
    for name in ["app1", "app2"] {
        desk.run(&format!("workspace number {}", &name[3..]));
        desk.open(name);
        std::thread::sleep(Duration::from_millis(500));
    }
    let draw = |desk: &mut Desk, color: u32| {
        let (_, app, was) = &mut desk.apps[0];
        *was = color;
        app.commit_solid_shm_buffer(color);
        app.pump(Duration::from_millis(100));
    };
    for round in 0..3 {
        draw(&mut desk, COLORS[round]);
        desk.run("poise_window_switcher next stay");
        std::thread::sleep(Duration::from_millis(100));
        desk.check_pictures(&format!("copy{round}"));
        draw(&mut desk, COLORS[round + 3]);
        desk.check_pictures(&format!("copy{round}-live"));
        desk.press(ESCAPE);
    }
}

#[test]
fn floating_and_brought_out_windows_are_there_and_put_away_ones_are_not() {
    let mut desk = Desk::new(4);
    desk.run("[app_id=app1] floating enable, resize set 300 200");
    desk.run("[app_id=app2] move scratchpad");
    desk.run("[app_id=app3] move scratchpad");
    desk.run("[app_id=app3] scratchpad show");
    desk.rest();
    desk.fill();
    assert_eq!(desk.here(), "app3");
    desk.press(A);
    desk.hold(2);
    assert_eq!(desk.titles(), ["app3", "app4", "app1"]);
    // No larger than it is.
    assert_eq!(desk.picked().rect[2..], [300.0, 200.0]);
    desk.check_pictures("floating");
}

#[test]
fn only_the_windows_of_the_workspace_when_asked() {
    let more = "bindsym Mod1+a poise_window_switcher next workspace\n";
    let mut desk = Desk::with(2, more);
    desk.run("workspace number 2");
    desk.open("app3");
    desk.open("app4");
    desk.key(ALT, true);
    desk.press(A);
    desk.press(A);
    desk.rest();
    assert_eq!(desk.titles(), ["app4", "app3"]);
    // One that is sent away leaves.
    desk.run("[app_id=app3] move container to workspace number 1");
    assert!(!desk.shows());
    desk.key(ALT, false);
    assert_eq!(desk.here(), "app4");
}

#[test]
fn it_stays_without_a_held_key_when_asked() {
    let more = "bindsym Mod1+a poise_window_switcher next stay\n";
    let desk = Desk::with(4, more);
    let hint = || desk.look()["window_row"]["hint"].clone();
    desk.key(ALT, true);
    desk.press(A);
    assert!(desk.shows(), "at once: nothing here is a tap");
    desk.key(ALT, false);
    desk.rest();
    assert_eq!((desk.shows(), hint()), (true, true.into()));
    assert_eq!(desk.picked().title, "app3");
    desk.shot("stays");
    for (keys, want) in [
        (&[TAB][..], "app2"),
        (&[RIGHT], "app1"),
        (&[RIGHT], "app1"),
        (&[LEFT], "app2"),
    ] {
        keys.iter().for_each(|k| desk.press(*k));
        desk.rest();
        assert_eq!(desk.picked().title, want);
    }
    desk.key(SHIFT, true);
    desk.press(TAB);
    desk.key(SHIFT, false);
    desk.rest();
    assert_eq!(desk.picked().title, "app3");
    // Letters do nothing.
    desk.press(A);
    assert_eq!((desk.here().as_str(), desk.shows()), ("app4", true));
    desk.press(ENTER);
    assert_eq!((desk.here().as_str(), desk.shows()), ("app3", false));

    desk.run("poise_window_switcher next stay");
    assert!(desk.shows());
    desk.press(ESCAPE);
    assert_eq!((desk.here().as_str(), desk.shows()), ("app3", false));
    // Held, those keys do nothing, and nothing says that they do.
    desk.hold(1);
    assert_eq!(hint(), false);
    desk.press(RIGHT);
    desk.press(ENTER);
    assert_eq!((desk.here().as_str(), desk.shows()), ("app3", true));
    assert_eq!(desk.picked().title, "app4");
}

#[test]
fn a_click_on_a_picture_goes_there_and_beside_them_nowhere() {
    let desk = Desk::new(4);
    desk.hold(1);
    let first = desk.cards().into_iter().find(|c| c.title == "app2");
    desk.click(first.expect("in the row").middle());
    assert_eq!((desk.here().as_str(), desk.shows()), ("app2", false));
    desk.key(ALT, false);
    assert_eq!(desk.here(), "app2");
    desk.rest();

    desk.hold(1);
    desk.click((40.0, 860.0));
    assert_eq!((desk.here().as_str(), desk.shows()), ("app2", false));
    desk.key(ALT, false);
    assert_eq!(desk.here(), "app2");
}

/// It is on the screen that has the focus, in the points of that screen, whatever scale the
/// windows are drawn at.
#[test]
fn it_shows_on_the_screen_with_the_focus_at_any_scale() {
    let comp = HeadlessCompositor::start_with_two_outputs_and_gles(1600, 900, config(""));
    let mut desk = Desk::on(comp);
    desk.run("output HEADLESS-1 scale 2 pos 0 0");
    desk.run("output HEADLESS-2 scale 1.25 pos 800 0");
    desk.run("focus output HEADLESS-1");
    desk.open("app1");
    desk.open("app2");
    desk.run("focus output HEADLESS-2");
    desk.open("app3");
    desk.hold(2);
    let picked = desk.picked();
    assert_eq!(picked.title, "app1");
    assert!(picked.words.expect("words").contains("other screen"));
    // 1280 x 720 points, right of the 800 of the other.
    assert!((picked.rect[0] + picked.rect[2] / 2.0 - 1440.0).abs() < 1.0);
    assert!(desk.cards().iter().all(|c| c.rect[0] >= 800.0));
    desk.key(ALT, false);
    desk.rest();
    desk.hold(1);
    assert!((desk.picked().middle().0 - 400.0).abs() < 1.0);
}

#[test]
fn it_shows_over_a_fullscreen_game_which_stays_when_nobody_goes() {
    let mut desk = Desk::new(2);
    desk.run("fullscreen enable");
    desk.rest();
    desk.fill();
    desk.hold(1);
    assert_eq!(desk.titles(), ["app2", "app1"]);
    desk.check_pictures("game");
    desk.press(ESCAPE);
    desk.key(ALT, false);
    desk.rest();
    let frame = desk.shot("game-again");
    assert!(frame::near(frame.pixel(3, 3), desk.color("app2"), 3));
    assert_eq!(desk.here(), "app2");
}

#[test]
fn a_lock_and_a_screen_that_goes_end_it() {
    for words in ["next", "next stay"] {
        let desk = Desk::new(2);
        desk.key(ALT, true);
        desk.run(&format!("poise_window_switcher {words}"));
        desk.rest();
        assert!(desk.shows(), "{words}");
        let mut locker = lock(&desk.comp);
        assert!(desk.look()["window_row"].is_null(), "{words}: at once");
        desk.key(ALT, false);
        unlock(&mut locker);
        assert_eq!((desk.here().as_str(), desk.shows()), ("app2", false));
    }

    let mut desk = Desk::new(2);
    desk.run("poise_add_virtual_output DP-1 1280 720");
    desk.run("focus output DP-1");
    desk.open("app3");
    desk.hold(1);
    assert!(desk.shows());
    desk.run("poise_remove_virtual_output DP-1");
    desk.rest();
    desk.key(ALT, false);
    desk.rest();
    assert!(desk.look()["window_row"].is_null());
}

#[test]
fn a_live_switch_ends_it_and_the_focus_stays() {
    let desk = HostedDesk::start();
    let mut apps = Vec::new();
    for name in ["one", "two"] {
        let mut app = InputTestClient::connect(&desk.wayland_socket);
        app.open_toplevel(name);
        app.roundtrip();
        let _ = desk.command("poise_key 30 1");
        let _ = desk.command("poise_key 30 0");
        apps.push(app);
    }
    let here = || {
        let all = desk.windows();
        all.into_iter().find(|w| w.3).map(|w| w.0)
    };
    let _ = desk.command("poise_window_switcher next stay");
    assert!(desk.ctl(&["switch"]).0);
    for app in &mut apps {
        app.roundtrip();
    }
    assert_eq!(here().as_deref(), Some("two"));
    let _ = desk.command("poise_window_switcher next");
    assert_eq!(here().as_deref(), Some("one"));
}

/// How the pictures lie in the frames after a step.
fn film(desk: &Desk) -> Vec<Vec<u8>> {
    let mut frames = Vec::new();
    for _ in 0..12 {
        desk.comp.tick_ms(16.0);
        frames.push(desk.comp.capture().data);
    }
    frames
}

#[test]
fn a_step_glides_and_with_reduced_motion_it_is_there_at_once() {
    let desk = Desk::new(5);
    desk.hold(1);
    desk.press(TAB);
    let mut frames = film(&desk);
    frames.dedup();
    assert!(frames.len() > 6, "{} pictures", frames.len());

    let desk = Desk::with(5, "poise_reduced_motion on\n");
    desk.key(ALT, true);
    desk.press(TAB);
    desk.comp.tick_ms(171.0);
    // It fades in where it stands: each colour is in one place from the first frame on.
    let mut opening = Vec::new();
    for _ in 0..4 {
        desk.comp.tick_ms(16.0);
        opening.push(desk.comp.capture());
    }
    let (x, y) = desk.picked().middle();
    let [a, b] = [&opening[0], &opening[3]].map(|f| f.pixel(x as u32, y as u32));
    assert_ne!(a, b, "it fades");
    desk.rest();
    desk.press(TAB);
    desk.comp.tick_ms(16.0);
    let first = desk.comp.capture().data;
    desk.rest();
    assert!(first == desk.shot("still").data, "nothing glides");
}

/// The plates follow the look, light or dark, and what a panel sets for them.
#[test]
fn the_plates_have_the_style_of_the_switcher() {
    let desk = Desk::new(3);
    desk.hold(1);
    let below = |frame: &RgbaFrame| {
        let card = desk.picked();
        let (x, y) = (card.middle().0, card.rect[1] + card.rect[3] + 18.0);
        frame.pixel(x as u32 - 20, y as u32)
    };
    let usual = below(&desk.shot("usual"));
    for (style, want) in [
        ("fill #ffffff; text #000000; material none", 0xFFFF_FFFF),
        ("fill #101820; text #ffffff; material none", 0xFF10_1820),
        (
            "fill #d02020; radius 0; font_size 22; material none",
            0xFFD0_2020,
        ),
    ] {
        desk.run(&format!("poise_style label.switcher \"{style}\""));
        desk.rest();
        let name = format!("style-{want:08x}");
        let px = below(&desk.shot(&name));
        assert!(frame::near(px, want, 8), "{style}: {px:?}");
    }
    desk.run("poise_style reset");
    desk.rest();
    assert_eq!(below(&desk.shot("reset")), usual);
}

#[test]
fn a_very_long_title_is_cut_and_covers_no_other_picture() {
    let mut desk = Desk::new(2);
    let long = "A title that goes on and on, ".repeat(30);
    let mut app = WaylandTestClient::connect(&desk.comp.wayland_socket);
    app.open_toplevel(&long, "app3");
    app.pump_until(|s| s.configure_count > 0);
    app.commit_solid_shm_buffer(COLORS[2]);
    app.pump(Duration::from_millis(20));
    desk.apps.push((long.trim().to_string(), app, COLORS[2]));
    desk.fill();
    desk.press(A);
    desk.rest();
    desk.run("[app_id=app1] focus");
    desk.press(A);
    desk.hold(1);
    assert_eq!(desk.picked().title, long.trim());
    desk.check_pictures("long");
    desk.press(TAB);
    desk.rest();
    desk.check_pictures("long-aside");
}

#[test]
fn a_share_covers_the_picture_and_all_that_names_a_private_window() {
    let desk = Desk::new(3);
    desk.run("[app_id=app2] poise_private on");
    desk.hold(1);
    let card = desk.picked();
    assert_eq!(card.title, "app2");
    let own = desk.check_pictures("own");
    let mut portal = Taker::portal(&desk.comp.wayland_socket);
    let shared = portal.take("screen");
    frame::keep("ROW_FRAMES", "shared", &shared);
    let (x, y) = card.middle();
    let px = shared.pixel(x as u32, y as u32);
    assert!(frame::near(px, 0xFF3B_3B40, 11), "covered: {px:?}");
    // Below it the desktop shows, as if there were no plate: one colour, but for the dither.
    let [left, top, w, h] = card.rect;
    let spread = |frame: &RgbaFrame| {
        let of = frame.pixel(left as u32 + 2, (top + h + 8.0) as u32);
        let at = (top + h + 8.0) as u32..(top + h + 80.0) as u32;
        at.flat_map(|y| (left as u32..(left + w) as u32).map(move |x| (x, y)))
            .filter(|(x, y)| {
                let px = frame.pixel(*x, *y);
                (px.iter().zip(of)).any(|(a, b)| a.abs_diff(b) > 3)
            })
            .count()
    };
    assert!(spread(&own) > 1000, "a plate: {}", spread(&own));
    assert_eq!(spread(&shared), 0, "nothing");
}
