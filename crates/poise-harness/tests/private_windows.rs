//! Tier 3: private windows are on the screen and in no shared picture of it
//! (`docs/PRIVATE_WINDOWS.md`).
//!
//! What is private is red here, and nothing else is, so one look for red covers a whole picture.
//! `PRIVATE_FRAMES=<dir>` keeps the pictures as PNG.

use std::time::Duration;

use poise_config::{PoiseConfig, WallpaperConfig, XwaylandMode};
use poise_harness::common::{find_app, flat_config, run};
use poise_harness::frame;
use poise_harness::hosted::HostedDesk;
use poise_harness::input_client::InputTestClient;
use poise_harness::raw_client::{A, RawClient};
use poise_harness::taker::Taker;
use poise_harness::{HeadlessCompositor, WaylandTestClient};
use poise_render::RgbaFrame;

const W: u32 = 640;
const H: u32 = 400;
const RED: u32 = 0xFFE0_1818;
const GREEN: u32 = 0xFF20_A030;

fn config() -> PoiseConfig {
    let mut config = PoiseConfig {
        xwayland: XwaylandMode::Disable,
        wallpaper: WallpaperConfig {
            path: Some("#2828e6".into()),
            mode: "solid_color".to_string(),
        },
        ..flat_config()
    };
    config.appearance.shadow.enabled = false;
    config
}

fn desk() -> HeadlessCompositor {
    HeadlessCompositor::start_with_gles(W, H, config(), true)
}

fn settle(comp: &HeadlessCompositor, apps: &mut [(&mut WaylandTestClient, u32)]) {
    for _ in 0..3 {
        for (app, argb) in apps.iter_mut() {
            app.commit_solid_shm_buffer(*argb);
            app.pump(Duration::from_millis(20));
        }
        comp.tick_ms(1000.0);
    }
}

fn open(comp: &HeadlessCompositor, title: &str, argb: u32) -> WaylandTestClient {
    let mut app = WaylandTestClient::connect(&comp.wayland_socket);
    app.open_toplevel(title, title);
    app.pump_until(|s| s.configure_count > 0);
    settle(comp, &mut [(&mut app, argb)]);
    app
}

/// A red private window at the left and a green one at the right.
fn two(comp: &HeadlessCompositor) -> (WaylandTestClient, WaylandTestClient) {
    let mut secret = open(comp, "secret", RED);
    let mut other = open(comp, "other", GREEN);
    settle(comp, &mut [(&mut secret, RED), (&mut other, GREEN)]);
    run(comp, "[title=secret] poise_private on");
    comp.tick_ms(16.0);
    (secret, other)
}

/// How many pixels of a picture show something red, also through blur or a fade.
fn red(frame: &RgbaFrame) -> usize {
    let is_red = |p: &&[u8]| {
        let most = i32::from(p[1].max(p[2]));
        i32::from(p[0]) > most + 24
    };
    frame.data.chunks_exact(4).filter(is_red).count()
}

fn near(px: [u8; 4], argb: u32) -> bool {
    frame::near(px, argb, 11)
}

fn is_plain(px: [u8; 4]) -> bool {
    near(px, 0xFF3B_3B40)
}

fn keep(name: &str, frame: &RgbaFrame) {
    frame::keep("PRIVATE_FRAMES", name, frame);
}

/// The screen shows red, and the picture that `taker` gets now does not.
fn only_on_the_screen(comp: &HeadlessCompositor, taker: &mut Taker, what: &str) -> RgbaFrame {
    let own = comp.capture();
    keep(&format!("{what}-own"), &own);
    assert!(red(&own) > 100, "{what}: not on the screen");
    let shared = taker.take("screen");
    keep(&format!("{what}-shared"), &shared);
    assert_eq!(red(&shared), 0, "{what}: shared");
    shared
}

#[test]
fn a_share_shows_a_plain_area_and_the_screen_the_window() {
    let comp = desk();
    let _apps = two(&comp);
    let before = comp.capture();

    let mut portal = Taker::portal(&comp.wayland_socket);
    let shared = only_on_the_screen(&comp, &mut portal, "first");
    for (x, y) in [(2, 2), (160, 200), (317, 397)] {
        assert!(is_plain(shared.pixel(x, y)), "{:?}", shared.pixel(x, y));
    }
    assert!(near(shared.pixel(480, 200), GREEN));
    let shared = portal.take("session");
    assert_eq!(red(&shared), 0, "the first of a session");
    assert_eq!(comp.capture().data, before.data, "the screen changed");
}

#[test]
fn a_screenshot_shows_it_and_a_recording_does_not() {
    let comp = desk();
    let (_secret, mut other) = two(&comp);

    let mut shot = Taker::start(&comp.wayland_socket);
    assert!(near(shot.take("screen").pixel(160, 200), RED));
    assert!(is_plain(shot.take("screen").pixel(160, 200)), "a stream");
    let mut recorder = Taker::start(&comp.wayland_socket);
    recorder.ask("change", "");
    // It waits for a change, and nothing says when it has asked.
    for _ in 0..5 {
        other.commit_solid_shm_buffer(GREEN);
        other.pump(Duration::from_millis(50));
    }
    let first = recorder.picture().expect("change");
    assert!(
        is_plain(first.pixel(160, 200)),
        "{:?}",
        first.pixel(160, 200)
    );

    run(&comp, "[title=secret] poise_private always");
    let mut shot = Taker::start(&comp.wayland_socket);
    assert!(is_plain(shot.take("screen").pixel(160, 200)), "always");
    run(&comp, "[title=secret] poise_private off");
    assert!(near(shot.take("screen").pixel(160, 200), RED), "off");
}

#[test]
fn a_share_that_runs_follows_the_command() {
    let comp = desk();
    let _apps = two(&comp);
    let mut portal = Taker::portal(&comp.wayland_socket);
    assert!(is_plain(portal.take("session").pixel(160, 200)));

    // Nothing on the screen changes, and the share gets a new picture all the same.
    for (toggle, private) in [("off", false), ("toggle", true), ("toggle", false)] {
        portal.ask("session", "");
        run(&comp, &format!("[title=secret] poise_private {toggle}"));
        comp.tick_ms(16.0);
        let shared = portal.picture().expect(toggle);
        assert_eq!(is_plain(shared.pixel(160, 200)), private, "{toggle}");
        assert_eq!(red(&shared) == 0, private, "{toggle}");
    }
}

#[test]
fn menus_and_parts_are_covered_too() {
    let comp = desk();
    let _other = open(&comp, "other", GREEN);
    let mut app = RawClient::connect(&comp.wayland_socket);
    let window = app.window("secret");
    run(
        &comp,
        "[title=secret] floating enable, move position 100 100, poise_private on",
    );
    comp.tick_ms(1000.0);
    app.roundtrip();
    app.draw(window.surface, 200, 100, RED);

    let sub = app.global("wl_subcompositor");
    let part = app.surface();
    let args = vec![A::O(part), A::O(window.surface)];
    let role = app.call(sub, "get_subsurface", args);
    app.call(role, "set_position", vec![A::I(150), A::I(60)]);
    app.draw(part, 90, 90, RED);
    app.call(window.surface, "commit", vec![]);
    let menu = app.popup(window.xdg);
    app.draw(menu.surface, 60, 40, RED);
    app.roundtrip();
    comp.tick_ms(1000.0);

    let own = comp.capture();
    let mut portal = Taker::portal(&comp.wayland_socket);
    let shared = only_on_the_screen(&comp, &mut portal, "menu");
    // The menu's place is plain as well, and a part that hangs out of the window is left out.
    let menu = own.data.chunks_exact(4).zip(shared.data.chunks_exact(4));
    let menu = menu.filter(|(own, _)| i32::from(own[0]) > 200).count();
    assert!(
        menu > 200 * 100,
        "the window, its part and its menu: {menu}"
    );
}

#[test]
fn its_title_is_left_out() {
    let mut config = config();
    config.appearance.border_width = 2.0;
    let comp = HeadlessCompositor::start_with_gles(W, H, config, true);
    let (mut secret, mut other) = two(&comp);
    run(&comp, "layout tabbed");
    run(&comp, "[title=secret] focus");
    settle(&comp, &mut [(&mut secret, RED), (&mut other, GREEN)]);
    comp.tick_ms(1000.0);

    // Light pixels in the bar, at the tab of each window: only text is that light.
    let text = |frame: &RgbaFrame, tab: std::ops::Range<u32>| {
        let light = |&(x, y): &(u32, u32)| frame.pixel(x, y)[..3].iter().min() > Some(&140);
        let bar = tab.flat_map(|x| (4..28).map(move |y| (x, y)));
        bar.filter(light).count()
    };
    let own = comp.capture();
    let mut portal = Taker::portal(&comp.wayland_socket);
    let shared = only_on_the_screen(&comp, &mut portal, "title");
    assert!(text(&own, 20..300) > 10, "no title on the screen");
    assert_eq!(text(&shared, 20..300), 0, "the title");
    assert!(text(&shared, 340..620) > 10, "the other title went too");
}

#[test]
fn it_stays_private_while_it_closes() {
    let mut config = config();
    config.appearance.animate_layout = true;
    let comp = HeadlessCompositor::start_with_gles(W, H, config, true);
    let (secret, mut other) = two(&comp);
    let mut portal = Taker::portal(&comp.wayland_socket);
    drop(secret);
    let mut seen = 0;
    for frame in 0..40 {
        other.turn();
        comp.tick_ms(8.0);
        seen += usize::from(red(&comp.capture()) > 100);
        let shared = portal.take("screen");
        assert_eq!(red(&shared), 0, "frame {frame}");
    }
    assert!(seen > 2, "no fade on the screen");
}

#[test]
fn it_stays_private_while_it_opens_slides_and_in_the_overview() {
    let mut config = config();
    config.appearance.animate_layout = true;
    let comp = HeadlessCompositor::start_with_gles(W, H, config, true);
    run(&comp, "for_window [app_id=secret] poise_private on");
    let mut portal = Taker::portal(&comp.wayland_socket);
    let _other = open(&comp, "other", GREEN);

    let mut film = |what: &str, app: &mut WaylandTestClient| {
        let mut seen = 0;
        for frame in 0..24 {
            app.turn();
            comp.tick_ms(16.0);
            let own = comp.capture();
            seen += usize::from(red(&own) > 50);
            let shared = portal.take("screen");
            if frame % 6 == 1 {
                keep(&format!("{what}-{frame}-own"), &own);
                keep(&format!("{what}-{frame}-shared"), &shared);
            }
            assert_eq!(red(&shared), 0, "{what}, frame {frame}");
        }
        seen
    };
    let mut secret = WaylandTestClient::connect(&comp.wayland_socket);
    secret.open_toplevel("secret", "secret");
    secret.commit_solid_shm_buffer(RED);
    assert!(film("open", &mut secret) > 2);
    secret.commit_solid_shm_buffer(RED);
    assert!(film("resize", &mut secret) > 2);
    run(&comp, "workspace 2");
    film("slide", &mut secret);
    run(&comp, "poise_overview open");
    assert!(film("overview", &mut secret) > 2);
    run(&comp, "poise_overview close, workspace 1");
    assert!(film("back", &mut secret) > 2);
    run(&comp, "[app_id=secret] fullscreen enable");
    secret.pump(Duration::from_millis(30));
    secret.commit_solid_shm_buffer(RED);
    assert!(film("fullscreen", &mut secret) > 2);
}

/// Put away, and shown in the row of the overview: covered there, and its plate too.
#[test]
fn it_stays_private_put_away_in_the_overview() {
    let mut config = config();
    config.appearance.animate_layout = true;
    let comp = HeadlessCompositor::start_with_gles(W, H, config, true);
    let (mut secret, mut other) = two(&comp);
    let mut portal = Taker::portal(&comp.wayland_socket);
    run(&comp, "[title=secret] move scratchpad");
    settle(&comp, &mut [(&mut secret, RED), (&mut other, GREEN)]);
    run(&comp, "poise_overview open");
    let mut seen = 0;
    for frame in 0..30 {
        secret.turn();
        comp.tick_ms(16.0);
        seen += usize::from(red(&comp.capture()) > 50);
        assert_eq!(red(&portal.take("screen")), 0, "frame {frame}");
    }
    assert!(seen > 2, "it is in the row");

    // The mark goes to it, and its plate names it.
    run(&comp, "poise_key 108 1");
    run(&comp, "poise_key 108 0");
    comp.tick_ms(1000.0);
    let state: serde_json::Value = serde_json::from_str(&comp.inspect("overview")).expect("json");
    let texts = state["texts"].as_array().expect("texts");
    let title = texts.iter().find(|t| t[0] == "secret").expect("its title");
    let at = [0, 1, 2, 3].map(|i| title[1][i].as_f64().expect("a number") as u32);
    // How far the lightness goes in there: text on its plate goes far.
    let contrast = |frame: &RgbaFrame| {
        let of = |x, y| i32::from(frame.pixel(x, y)[1]);
        let all = (at[0]..at[0] + at[2]).flat_map(|x| (at[1]..at[1] + at[3]).map(move |y| (x, y)));
        let all: Vec<_> = all.map(|(x, y)| of(x, y)).collect();
        all.iter().max().expect("some") - all.iter().min().expect("some")
    };
    let own = comp.capture();
    let shared = only_on_the_screen(&comp, &mut portal, "put-away");
    assert!(contrast(&own) > 60, "no title on the screen");
    assert!(contrast(&shared) < 20, "the title: {}", contrast(&shared));
}

fn type_in(comp: &HeadlessCompositor, keys: &[u32]) {
    for key in keys {
        run(comp, &format!("poise_key {key} 1"));
        run(comp, &format!("poise_key {key} 0"));
    }
}

const BACKSPACE: u32 = 14;

/// What was typed is in no share, also when nothing is private: neither the words nor how long they
/// are, nor how many windows they find.
#[test]
fn what_is_typed_is_left_out() {
    let comp = desk();
    let _apps = [open(&comp, "one", GREEN), open(&comp, "other", GREEN)];
    run(&comp, "poise_overview open");
    comp.tick_ms(1000.0);
    let mut portal = Taker::portal(&comp.wayland_socket);
    // `o`, and then `oo`, which finds nothing.
    type_in(&comp, &[24]);
    comp.tick_ms(1000.0);
    let field = |frame: &RgbaFrame| {
        let all = (140..500).flat_map(|x| (0..36).map(move |y| (x, y)));
        all.filter(|&(x, y)| !near(frame.pixel(x, y), 0xFF28_28E6))
            .count()
    };
    let (own, shared) = (comp.capture(), portal.take("screen"));
    keep("typed-own", &own);
    keep("typed-shared", &shared);
    assert!(field(&own) > 3000, "the field is on the screen");
    assert_eq!(field(&shared), 0, "and not in the share");
    // Somebody who takes a screenshot sees what they typed.
    let mut shot = Taker::start(&comp.wayland_socket);
    assert!(field(&shot.take("screen")) > 3000);
}

/// A share looks the same whether what was typed finds a private window or nothing: on a workspace,
/// behind a tab, and put away.
#[test]
fn a_share_does_not_tell_that_a_private_window_was_found() {
    for place in [
        "nop",
        "layout tabbed",
        "[title=secret] move workspace 2",
        "[title=secret] move scratchpad",
    ] {
        let comp = desk();
        let mut apps = two(&comp);
        run(&comp, place);
        let (secret, other) = &mut apps;
        settle(&comp, &mut [(secret, RED), (other, GREEN)]);
        run(&comp, "poise_overview open");
        let mut portal = Taker::portal(&comp.wayland_socket);
        let name = place.rsplit(' ').next().unwrap_or(place);
        // `x` finds nothing and `se` it; `th` finds the other and `e` both.
        for (what, without, with, found) in [
            ("alone", &[45][..], &[31, 18][..], 1),
            ("both", &[20, 35], &[18], 2),
        ] {
            let mut typed = |keys: &[u32]| {
                type_in(&comp, keys);
                comp.tick_ms(1000.0);
                let state: serde_json::Value =
                    serde_json::from_str(&comp.inspect("overview")).expect("json");
                let tiles = state["tiles"].as_array().map(Vec::len);
                let pictures = (comp.capture(), portal.take("screen"));
                type_in(&comp, &vec![BACKSPACE; keys.len()]);
                (tiles, pictures)
            };
            let (_, (own_without, shared_without)) = typed(without);
            let (tiles, (own, shared)) = typed(with);
            keep(&format!("found-{name}-{what}-own"), &own);
            keep(&format!("found-{name}-{what}-shared"), &shared);
            assert_eq!(tiles, Some(found), "{place}, {what}");
            assert!(own.data != own_without.data, "{place}: the user sees it");
            let (a, b) = (&shared_without.data, &shared.data);
            let differ = a.chunks_exact(4).zip(b.chunks_exact(4));
            let differ = differ.filter(|(a, b)| a != b).count();
            assert_eq!(differ, 0, "{place}, {what}: the share tells");
        }
    }
}

#[test]
fn glass_above_it_shows_the_plain_area() {
    let mut config = config();
    config.appearance.blur.enabled = true;
    let comp = HeadlessCompositor::start_with_gles(W, H, config, true);
    let _apps = two(&comp);
    run(&comp, "layer_effects \"glass\" \"blur enable\"");
    let mut panel = Taker::start(&comp.wayland_socket);
    panel.panel("glass", 0x40FF_FFFF, [40, 40, 200, 200]);
    comp.tick_ms(1000.0);

    let own = comp.capture();
    assert!(!near(own.pixel(140, 140), RED), "nothing above the window");
    let mut portal = Taker::portal(&comp.wayland_socket);
    let shared = only_on_the_screen(&comp, &mut portal, "glass");
    let under = shared.pixel(140, 140);
    assert!(!is_plain(under), "the panel is in the share: {under:?}");
}

#[test]
fn who_may_have_the_window_alone() {
    let comp = desk();
    let (mut secret, _other) = two(&comp);
    let mut portal = Taker::portal(&comp.wayland_socket);
    portal.window("secret").expect_err("a share of it");
    assert!(near(
        portal.window("other").expect("other").pixel(9, 9),
        GREEN
    ));

    // A screenshot of the window, and not its film.
    let mut shot = Taker::start(&comp.wayland_socket);
    assert!(near(shot.window("secret").expect("one").pixel(9, 9), RED));
    shot.ask("window", "secret");
    secret.commit_solid_shm_buffer(RED);
    shot.picture().expect_err("the next");

    run(&comp, "[title=other] poise_private always");
    let mut shot = Taker::start(&comp.wayland_socket);
    shot.window("other").expect_err("always");

    // A share of one window ends when it becomes private.
    let mut portal = Taker::portal(&comp.wayland_socket);
    run(&comp, "[title=other] poise_private off");
    portal.window("other").expect("other");
    portal.ask("window", "other");
    run(&comp, "[title=other] poise_private on");
    comp.tick_ms(16.0);
    portal.picture().expect_err("it became private");
}

/// A switcher shows live pictures of windows on the screen, and the screen is shared.
#[test]
fn a_panel_with_its_picture_is_left_out_until_nothing_is_private() {
    const CARD: [i32; 4] = [400, 100, 120, 80];
    let comp = desk();
    let (mut secret, _other) = two(&comp);
    let mut portal = Taker::portal(&comp.wayland_socket);
    let mut panel = Taker::start(&comp.wayland_socket);
    let yellowish = 0xFFD0_E020;
    let card = |frame: &RgbaFrame| frame.pixel(460, 140);

    panel.panel("switcher", yellowish, CARD);
    comp.tick_ms(1000.0);
    assert!(near(card(&portal.take("screen")), yellowish), "before");

    // It gets as many pictures as it wants, and shows them.
    for _ in 0..3 {
        panel.ask("window", "secret");
        secret.commit_solid_shm_buffer(RED);
        secret.pump(Duration::from_millis(30));
        assert!(near(panel.picture().expect("live").pixel(9, 9), RED));
    }
    panel.panel("switcher", RED, CARD);
    comp.tick_ms(1000.0);
    let shared = only_on_the_screen(&comp, &mut portal, "card");
    assert!(near(comp.capture().pixel(460, 140), RED));
    assert!(near(card(&shared), GREEN), "a hole: {:?}", card(&shared));

    // The user may say that this panel never shows such pictures, or that it does.
    panel.panel("switcher", yellowish, CARD);
    run(&comp, "poise_private_layer switcher off");
    assert!(near(card(&portal.take("screen")), yellowish), "off");
    run(&comp, "poise_private_layer switcher auto");
    assert!(near(card(&portal.take("screen")), GREEN), "auto");

    // The rule ends with the last private window, and not only when it closes.
    run(&comp, "[title=secret] poise_private off");
    assert!(near(card(&portal.take("screen")), yellowish), "after");
    run(&comp, "poise_private_layer switcher on");
    assert!(near(card(&portal.take("screen")), GREEN), "on");
    let mut shot = Taker::start(&comp.wayland_socket);
    assert!(near(card(&shot.take("screen")), yellowish), "a screenshot");
}

/// A bar that has said nothing yet is in every picture of a share, from its first one on.
#[test]
fn a_bar_does_not_flicker_before_it_says_that_it_shows_no_windows() {
    const BAR: [i32; 4] = [0, 0, 640, 30];
    let comp = desk();
    let (mut secret, _other) = two(&comp);
    let mut portal = Taker::portal(&comp.wayland_socket);
    let mut bar = Taker::start(&comp.wayland_socket);
    let white = 0xFFF0_F0F0;
    bar.panel("bar", white, BAR);
    comp.tick_ms(1000.0);

    let mut look = |when: &str| {
        for _ in 0..3 {
            comp.tick_ms(16.0);
            let shared = portal.take("screen");
            assert!(near(shared.pixel(300, 15), white), "{when}: no bar");
            assert_eq!(red(&shared), 0, "{when}");
        }
    };
    look("it said nothing");
    run(&comp, "poise_private_layer bar off");
    look("it said its word");
    // The same program shows live pictures elsewhere.
    for _ in 0..2 {
        bar.ask("window", "secret");
        secret.commit_solid_shm_buffer(RED);
        bar.picture().expect("live");
        look("its program has a picture");
    }
}

/// A bar shows no windows, and a menu of it a small picture of one: its word is for itself.
#[test]
fn a_menu_with_a_picture_is_left_out_and_its_bar_is_not() {
    let comp = desk();
    let _apps = two(&comp);
    let mut portal = Taker::portal(&comp.wayland_socket);
    let mut bar = Taker::start(&comp.wayland_socket);
    let white = 0xFFF0_F0F0;
    bar.panel("bar", white, [0, 0, 640, 30]);
    run(&comp, "poise_private_layer bar off");
    bar.window("secret").expect("live");
    bar.menu(RED, [400, 30, 120, 80]);
    comp.tick_ms(1000.0);
    assert!(near(comp.capture().pixel(460, 70), RED), "no menu");
    let shared = only_on_the_screen(&comp, &mut portal, "menu");
    assert!(near(shared.pixel(300, 15), white), "the bar went too");
    assert!(near(shared.pixel(460, 70), GREEN), "a hole");

    run(&comp, "[title=secret] poise_private off");
    comp.tick_ms(16.0);
    let shared = portal.take("screen");
    assert!(near(shared.pixel(460, 70), RED), "it stays away");
}

#[test]
fn rules_and_undo() {
    let comp = desk();
    let private = |app: &str| {
        let tree = comp.get_tree();
        let node = find_app(&tree, app).unwrap_or_else(|| panic!("no {app}"));
        node.poise_private.clone().unwrap_or_default()
    };
    let _app = open(&comp, "app", RED);
    assert_eq!(private("app"), "");
    // A rule holds for windows that are open: who adds it has the window in front of them.
    run(&comp, "for_window [app_id=app] poise_private always");
    assert_eq!(private("app"), "always");
    run(&comp, "[app_id=app] poise_private off");
    assert_eq!(private("app"), "");
    run(&comp, "[app_id=app] poise_private toggle");
    assert_eq!(private("app"), "on");

    // What was done before it became private is undone, and it stays private.
    let floats = || find_app(&comp.get_tree(), "app").expect("app").node_type == "floating_con";
    run(&comp, "[app_id=app] poise_private off");
    // Only what an agent did can be undone.
    let done = comp
        .ai()
        .run_commands("[app_id=app] floating enable", None, false)
        .expect("float it");
    assert!(done.failures.is_empty(), "{:?}", done.failures);
    assert!(floats());
    run(&comp, "[app_id=app] poise_private on");
    run(&comp, "poise_undo");
    assert!(!floats());
    assert_eq!(private("app"), "on");

    let reply = comp.run_command("poise_private maybe");
    assert!(
        reply.contains("poise_private on|always|off|toggle"),
        "{reply}"
    );
}

#[test]
fn dialogs_and_the_scratchpad() {
    let comp = desk();
    let mut app = InputTestClient::connect(&comp.wayland_socket);
    app.open_toplevel("main");
    app.open_dialog("ask");
    app.roundtrip();
    comp.tick_ms(1000.0);
    let mut portal = Taker::portal(&comp.wayland_socket);
    portal.window("ask").expect("a dialog");
    run(&comp, "[title=main] poise_private on");
    let mut portal = Taker::portal(&comp.wayland_socket);
    portal
        .window("ask")
        .expect_err("a dialog of a private window");

    // No layout changes where a window in the scratchpad becomes private.
    let _other = open(&comp, "other", GREEN);
    run(&comp, "[title=other] move scratchpad");
    portal.window("other").expect("in the scratchpad");
    run(&comp, "[title=other] poise_private on");
    let mut portal = Taker::portal(&comp.wayland_socket);
    portal.window("other").expect_err("private there");
}

#[test]
fn a_reload_brings_rules_to_open_windows() {
    let file = tempfile::NamedTempFile::new().expect("config");
    let write = |lines: &str| std::fs::write(file.path(), lines).expect("config");
    write("xwayland disable\n");
    let comp = HeadlessCompositor::start_with_config_file(W, H, file.path().to_owned());
    let _app = open(&comp, "app", RED);
    let private = || {
        let tree = comp.get_tree();
        let node = find_app(&tree, "app").expect("the window");
        node.poise_private.clone().unwrap_or_default()
    };
    run(&comp, "poise_private_layer clock on");
    write(
        "xwayland disable\nfor_window [app_id=app] poise_private on\n\
         poise_private_layer bar off\n",
    );
    run(&comp, "reload");
    assert_eq!(private(), "on");
    // The config wins over a panel, and what panels said before stays.
    let reply = comp.run_command("poise_private_layer bar on");
    assert!(reply.contains("the config sets it"), "{reply}");
    let dump = comp.inspect("dump");
    let dump: serde_json::Value = serde_json::from_str(&dump).expect("json");
    let layers = &dump["set_at_runtime"]["private_layers"];
    assert_eq!(layers, &serde_json::json!({ "clock": true }));

    // Read again, a rule that ran does not run a second time.
    run(&comp, "[app_id=app] poise_private off");
    run(&comp, "reload");
    assert_eq!(private(), "");
}

#[test]
fn agents_get_no_picture_of_it() {
    let comp = desk();
    let _apps = two(&comp);
    let mut ai = comp.ai();
    let windows = ai.get_desktop().expect("desktop").windows;
    let id = |title: &str| {
        let found = windows.iter().find(|w| w.title == title);
        found.unwrap_or_else(|| panic!("no {title}")).id
    };
    let refused = ai.capture_window(id("secret"), None).expect_err("private");
    assert!(refused.to_string().contains("private"), "{refused}");
    ai.capture_window(id("other"), None).expect("other");
}

#[test]
fn a_live_switch_keeps_it_private() {
    let desk = HostedDesk::start();
    let mut app = RawClient::connect(&desk.wayland_socket);
    let window = app.window("secret");
    app.draw(window.surface, 200, 100, RED);
    app.roundtrip();
    let private = |desk: &HostedDesk| {
        let tree = desk.tree();
        let node = find_app(&tree, "secret").expect("the window");
        node.poise_private.clone().unwrap_or_default()
    };
    let _ = desk.command("[title=secret] poise_private always");
    let _ = desk.command("poise_private_layer bar off");
    assert_eq!(private(&desk), "always");
    std::thread::sleep(Duration::from_millis(50));
    let (ok, reply) = desk.ctl(&["switch"]);
    assert!(ok, "{reply}");
    assert_eq!(private(&desk), "always");
    let dump = desk.inspect("dump");
    let dump: serde_json::Value = serde_json::from_str(&dump).expect("json");
    let layers = &dump["set_at_runtime"]["private_layers"];
    assert_eq!(layers["bar"], false, "the panel's word is lost");
}
