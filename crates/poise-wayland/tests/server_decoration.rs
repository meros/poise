//! `org_kde_kwin_server_decoration_manager`, and that it agrees with `zxdg_decoration_manager_v1`.

use fussy::client::{A, RawClient};
use poise_wayland::{ClientEvent, TitleBar, TitleBarWish, ToplevelAct, ToplevelEvent};

use crate::support::Desk;
use crate::windows::{Window, window};

const NONE: u32 = 0;
const APP: u32 = 1;
const HOST: u32 = 2;

fn create(app: &mut RawClient, surface: u32) -> u32 {
    let manager = app.global("org_kde_kwin_server_decoration_manager");
    app.call(manager, "create", vec![A::O(surface)])
}

fn ask(app: &mut RawClient, object: u32, mode: u32) {
    app.call(object, "request_mode", vec![A::U(mode)]);
}

fn modes(app: &RawClient, object: u32) -> Vec<u32> {
    app.of(object, "mode").map(|e| e.word(0)).collect()
}

fn asked(w: &Window, wish: TitleBarWish) -> ClientEvent {
    let act = ToplevelAct::TitleBar(wish);
    ToplevelEvent::Did { surface: w.id, act }.into()
}

/// Decide as Poise does: only an app that wants its own bar has one.
fn decide(desk: &mut Desk) {
    for event in desk.heard() {
        if let ClientEvent::Toplevel(ToplevelEvent::Did {
            surface,
            act: ToplevelAct::TitleBar(wish),
        }) = event
        {
            let by = match wish {
                TitleBarWish::Drawn(by) => by,
                TitleBarWish::Open => TitleBar::Host,
            };
            let clients = &mut desk.host.clients;
            clients.plan_toplevel(surface, |s| s.title_bar = Some(by));
            clients.tell_title_bar(surface, by);
        }
    }
}

#[test]
fn a_window_asks_and_hears_each_time() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let manager = app.global("org_kde_kwin_server_decoration_manager");
    desk.roundtrip(&mut app);
    let default = app.of(manager, "default_mode").next().unwrap();
    assert_eq!(default.word(0), HOST);

    let w = window(&mut desk, &mut app);
    let bar = create(&mut app, w.surface);
    desk.roundtrip(&mut app);
    assert_eq!(desk.heard(), [asked(&w, TitleBarWish::Open)]);
    desk.host.clients.tell_title_bar(w.id, TitleBar::Host);
    let drawn = TitleBarWish::Drawn;
    let all = [
        (APP, drawn(TitleBar::App), TitleBar::App),
        (APP, drawn(TitleBar::App), TitleBar::App),
        (HOST, drawn(TitleBar::Host), TitleBar::Host),
        (NONE, drawn(TitleBar::App), TitleBar::App),
        // Of a protocol that is to come.
        (7, TitleBarWish::Open, TitleBar::Host),
    ];
    for (mode, wish, by) in all {
        ask(&mut app, bar, mode);
        desk.roundtrip(&mut app);
        assert_eq!(desk.heard(), [asked(&w, wish)]);
        desk.host.clients.tell_title_bar(w.id, by);
        // That is no news.
        desk.host.clients.tell_title_bar(w.id, by);
    }
    desk.roundtrip(&mut app);
    assert_eq!(modes(&app, bar), [HOST, APP, APP, HOST, NONE, HOST]);

    app.call(bar, "release", vec![]);
    desk.roundtrip(&mut app);
    desk.host.clients.tell_title_bar(w.id, TitleBar::App);
    desk.roundtrip(&mut app);
    assert_eq!(desk.heard(), []);
    assert_eq!(desk.host.clients.title_bar_wish(w.id), None);
}

/// GTK may ask before the surface is a window, and hides a window by taking that away.
#[test]
fn what_an_app_said_before_it_had_a_window_counts() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let surface = app.surface();
    let bar = create(&mut app, surface);
    ask(&mut app, bar, APP);
    desk.roundtrip(&mut app);
    assert_eq!(desk.heard(), []);
    assert_eq!(modes(&app, bar), [HOST, APP]);
    let id = desk.only_surface();
    let wish = Some(TitleBarWish::Drawn(TitleBar::App));
    assert_eq!(desk.host.clients.title_bar_wish(id), wish);

    let shell = app.global("xdg_wm_base");
    for _ in 0..2 {
        let xdg = app.call(shell, "get_xdg_surface", vec![A::O(surface)]);
        let role = app.call(xdg, "get_toplevel", vec![]);
        desk.roundtrip(&mut app);
        assert_eq!(desk.host.clients.title_bar_wish(id), wish);
        app.call(role, "destroy", vec![]);
        app.call(xdg, "destroy", vec![]);
        desk.roundtrip(&mut app);
    }
}

/// For each thing that an app can say, both protocols give the same answer. An app that has both
/// hears the same of both.
#[test]
fn both_protocols_agree() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    for wish in [None, Some(APP), Some(HOST)] {
        let [one, two] = [(); 2].map(|()| window(&mut desk, &mut app));
        let kde = create(&mut app, one.surface);
        let manager = app.global("zxdg_decoration_manager_v1");
        let xdg = |app: &mut RawClient, w: &Window| {
            app.call(manager, "get_toplevel_decoration", vec![A::O(w.object)])
        };
        let bar = xdg(&mut app, &two);
        if let Some(mode) = wish {
            ask(&mut app, kde, mode);
            app.call(bar, "set_mode", vec![A::U(mode)]);
        }
        desk.roundtrip(&mut app);
        decide(&mut desk);
        desk.host.clients.configure_toplevel(two.id);
        desk.roundtrip(&mut app);
        let configured = app.of(bar, "configure").last().unwrap().word(0);
        assert_eq!(modes(&app, kde).last(), Some(&configured), "{wish:?}");

        // Its library answers the configure.
        desk.roundtrip(&mut app);
        desk.heard();

        // The second one asks the other way as well: that alone changes nothing.
        let late = create(&mut app, two.surface);
        desk.roundtrip(&mut app);
        assert_eq!(desk.heard(), []);
        assert_eq!(modes(&app, late), [configured]);
        // What it says with one of them, it hears with both.
        app.call(bar, "set_mode", vec![A::U(3 - configured)]);
        desk.roundtrip(&mut app);
        decide(&mut desk);
        desk.roundtrip(&mut app);
        assert_eq!(modes(&app, late), [configured, 3 - configured]);
        for w in [one, two] {
            app.call(w.object, "destroy", vec![]);
            app.call(w.xdg, "destroy", vec![]);
            app.call(w.surface, "destroy", vec![]);
        }
        desk.roundtrip(&mut app);
        desk.heard();
    }
}

#[test]
fn the_objects_go_in_any_order() {
    for surface_first in [true, false] {
        let mut desk = Desk::new();
        let mut app = desk.app();
        let surface = app.surface();
        let bars = [(); 2].map(|()| create(&mut app, surface));
        desk.roundtrip(&mut app);
        app.call(bars[0], "release", vec![]);
        if surface_first {
            app.call(surface, "destroy", vec![]);
        }
        ask(&mut app, bars[1], APP);
        app.call(bars[1], "release", vec![]);
        if !surface_first {
            app.call(surface, "destroy", vec![]);
        }
        desk.roundtrip(&mut app);
        assert_eq!(desk.heard(), []);
        desk.crash(app);
        desk.is_as_new();
    }
}
