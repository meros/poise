//! `zwlr_output_power_manager_v1`.

use fussy::client::{A, RawClient};
use poise_types::OutputId;
use poise_wayland::{ClientEvent, ScreenEvent};

use crate::support::{Desk, orders, screen};

const OFF: u32 = 0;
const ON: u32 = 1;

/// Controls for the screens in the order of their names.
fn controls(app: &mut RawClient) -> Vec<u32> {
    let manager = app.global("zwlr_output_power_manager_v1");
    let screens = app.globals["wl_output"].clone();
    let ask = |(name, version)| {
        let screen = app.bind("wl_output", name, version);
        app.call(manager, "get_output_power", vec![A::O(screen)])
    };
    screens.into_iter().map(ask).collect()
}

fn set(app: &mut RawClient, control: u32, mode: u32) {
    app.call(control, "set_mode", vec![A::U(mode)]);
}

fn modes(app: &RawClient, control: u32) -> Vec<u32> {
    app.of(control, "mode").map(|e| e.word(0)).collect()
}

fn asked(screen: u64, on: bool) -> ClientEvent {
    let screen = OutputId(screen);
    ScreenEvent::PowerAsked { screen, on }.into()
}

/// The screens 1 and 2, where `dark` is off.
fn light(desk: &mut Desk, dark: Option<u64>) {
    let all = [1, 2].map(|id| {
        let mut screen = screen(id);
        screen.lit = dark != Some(id);
        screen
    });
    desk.screens(&all);
}

#[test]
fn each_app_hears_what_is_so_and_every_change() {
    let mut desk = Desk::new();
    light(&mut desk, Some(2));
    let (mut app, mut other) = (desk.app(), desk.app());
    let (mine, theirs) = (controls(&mut app), controls(&mut other));
    desk.roundtrip(&mut app);
    desk.roundtrip(&mut other);
    assert_eq!(modes(&app, mine[0]), [ON]);
    assert_eq!(modes(&app, mine[1]), [OFF]);

    // To ask is no change yet: that is for the host to say.
    set(&mut app, mine[0], OFF);
    set(&mut app, mine[1], ON);
    set(&mut app, mine[1], ON);
    desk.roundtrip(&mut app);
    let wishes = [asked(1, false), asked(2, true), asked(2, true)];
    assert_eq!(desk.heard(), wishes);
    assert_eq!(modes(&app, mine[0]), [ON]);

    light(&mut desk, Some(1));
    // Something else of it is new.
    let mut moved = screen(2);
    moved.place = (1000, 0);
    let mut dark = screen(1);
    dark.lit = false;
    desk.screens(&[dark, moved]);
    for (app, control) in [(&mut app, &mine), (&mut other, &theirs)] {
        desk.roundtrip(app);
        assert_eq!(modes(app, control[0]), [ON, OFF]);
        assert_eq!(modes(app, control[1]), [OFF, ON]);
    }

    // The other one goes, and this one still hears.
    desk.crash(other);
    light(&mut desk, None);
    desk.roundtrip(&mut app);
    assert_eq!(modes(&app, mine[0]), [ON, OFF, ON]);
    assert_eq!(desk.heard(), []);
}

#[test]
fn a_mode_that_is_none_is_refused() {
    let mut desk = Desk::new();
    light(&mut desk, None);
    let mut app = desk.app();
    let control = controls(&mut app)[0];
    set(&mut app, control, 2);
    desk.refuses(&mut app, "zwlr_output_power_v1 error 1");
    assert_eq!(desk.heard(), []);
}

#[test]
fn a_screen_that_is_gone_has_no_power() {
    let mut desk = Desk::new();
    light(&mut desk, None);
    let mut app = desk.app();
    let all = controls(&mut app);
    desk.roundtrip(&mut app);
    let manager = app.global("zwlr_output_power_manager_v1");
    let name = app.globals["wl_output"][0].0;
    let old = app.bind("wl_output", name, 4);
    desk.roundtrip(&mut app);
    desk.screens(&[screen(2)]);
    // It asks before it knows.
    let late = app.call(manager, "get_output_power", vec![A::O(old)]);
    desk.roundtrip(&mut app);
    for control in [all[0], late] {
        assert_eq!(app.count(control, "failed"), 1);
        set(&mut app, control, OFF);
    }
    assert!(modes(&app, late).is_empty());
    set(&mut app, all[1], OFF);
    desk.roundtrip(&mut app);
    assert_eq!(desk.heard(), [asked(2, false)]);
    for control in [all[0], late] {
        app.call(control, "destroy", vec![]);
    }
    desk.roundtrip(&mut app);
}

#[test]
fn the_objects_go_in_any_order() {
    for order in orders() {
        let mut desk = Desk::new();
        light(&mut desk, None);
        let mut app = desk.app();
        let control = controls(&mut app)[0];
        let manager = app.global("zwlr_output_power_manager_v1");
        desk.roundtrip(&mut app);
        for what in order {
            match what {
                0 => drop(app.call(control, "destroy", vec![])),
                1 => drop(app.call(manager, "destroy", vec![])),
                _ => desk.screens(&[]),
            }
            desk.roundtrip(&mut app);
        }
        assert_eq!(desk.heard(), [], "{order:?}");
        let kept: String = desk.state().split_whitespace().collect();
        assert!(kept.contains("output_powers:Powers({},)"), "{order:?}");
    }
}
