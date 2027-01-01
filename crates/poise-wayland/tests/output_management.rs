//! `zwlr_output_manager_v1`. What Poise makes of a layout is tested in `output_management.rs` of the
//! harness.

use fussy::client::{A, RawClient};
use poise_types::{OutputId, OutputModeInfo, OutputTransform};
use poise_wayland::{Head, HeadWish, LayoutId, LayoutResult, ModeWish, ScreenEvent};

use crate::support::{Desk, head, orders};

const LAYOUT: &str = "zwlr_output_configuration_v1 error";
const HEAD: &str = "zwlr_output_configuration_head_v1 error";

/// A desk with these heads, and an app that sees them.
fn start(heads: &[Head]) -> (Desk, RawClient, u32) {
    let mut desk = Desk::new();
    desk.host.clients.set_heads(heads.to_vec());
    let mut app = desk.app();
    let manager = app.global("zwlr_output_manager_v1");
    desk.roundtrip(&mut app);
    (desk, app, manager)
}

/// What came since the last call: `event(numbers or text)`. An object counts as `_`.
fn heard(desk: &mut Desk, app: &mut RawClient) -> Vec<String> {
    desk.roundtrip(app);
    let all = std::mem::take(&mut app.events);
    let ours = all
        .iter()
        .filter(|e| e.interface.starts_with("zwlr_output"));
    ours.map(|e| {
        let args = match &*e.name {
            "head" | "mode" | "current_mode" => "_".to_owned(),
            "name" | "description" | "make" | "model" | "serial_number" => e.text(0),
            "scale" => format!("{}", f64::from(e.int(0)) / 256.0),
            _ => {
                let all: Vec<_> = (0..e.args.len()).map(|i| e.int(i).to_string()).collect();
                all.join(" ")
            }
        };
        format!("{}({args})", e.name)
    })
    .collect()
}

/// The objects of `interface` that the app has, oldest first.
fn objects(app: &RawClient, interface: &str) -> Vec<u32> {
    let live = app.live();
    let ours = live.iter().filter(|(_, (i, _))| i.name == interface);
    ours.map(|(id, _)| *id).collect()
}

fn mode(width: u32, refresh_mhz: u32, preferred: bool) -> OutputModeInfo {
    OutputModeInfo {
        width,
        height: 500,
        refresh_mhz,
        preferred,
    }
}

#[test]
fn all_is_said_to_who_comes() {
    let mut off = head(2);
    off.screen = None;
    off.modes = vec![];
    let (mut desk, mut app, _) = start(&[head(1), off]);
    let expected = [
        "head(_)",
        "name(S-1)",
        "description(Make Model (S-1))",
        "physical_size(300 200)",
        "mode(_)",
        "size(1000 500)",
        "refresh(60000)",
        "preferred()",
        "mode(_)",
        "size(800 500)",
        "refresh(50000)",
        "make(Make)",
        "model(Model)",
        "serial_number(7)",
        "enabled(1)",
        "current_mode(_)",
        "position(0 0)",
        "transform(0)",
        "scale(1)",
        "adaptive_sync(0)",
        "head(_)",
        "name(S-2)",
        "description(Make Model (S-2))",
        "physical_size(300 200)",
        "make(Make)",
        "model(Model)",
        "serial_number(7)",
        "enabled(0)",
        "adaptive_sync(0)",
        "done(2)",
    ];
    assert_eq!(heard(&mut desk, &mut app), expected);
}

#[test]
fn a_change_is_one_done_with_what_is_different() {
    let (mut desk, mut app, _) = start(&[head(1)]);
    heard(&mut desk, &mut app);
    let mut is = head(1);
    let mut change = |what: fn(&mut Head), expected: &[&str]| {
        what(&mut is);
        desk.host.clients.set_heads(vec![is.clone()]);
        let heard = heard(&mut desk, &mut app);
        let serial = desk.host.clients.heads_serial();
        let done = (!expected.is_empty()).then(|| format!("done({serial})"));
        let expected: Vec<_> = expected
            .iter()
            .map(|e| (*e).to_owned())
            .chain(done)
            .collect();
        assert_eq!(heard, expected, "{is:?}");
    };
    change(|_| (), &[]);
    change(|h| h.state.place = (3, 4), &["position(3 4)"]);
    change(|h| h.state.scale = 1.5, &["scale(1.5)"]);
    change(
        |h| h.state.transform = OutputTransform::Rotate90,
        &["transform(1)"],
    );
    change(|h| h.state.adaptive_sync = true, &["adaptive_sync(1)"]);
    change(|h| h.state.mode = Some(h.modes[1]), &["current_mode(_)"]);
    // One that is not in the list, once.
    let made_up = |h: &mut Head| h.state.mode = Some(mode(700, 1_000, false));
    let new = [
        "mode(_)",
        "size(700 500)",
        "refresh(1000)",
        "current_mode(_)",
    ];
    change(made_up, &new);
    change(|h| h.state.mode = Some(h.modes[0]), &["current_mode(_)"]);
    change(made_up, &["current_mode(_)"]);
    // While it is off, what it would be is not said.
    change(|h| h.screen = None, &["enabled(0)"]);
    let all_again = [
        "enabled(1)",
        "current_mode(_)",
        "position(9 9)",
        "transform(1)",
        "scale(1.5)",
    ];
    change(
        |h| {
            h.screen = Some(OutputId(5));
            h.state.place = (9, 9);
        },
        &all_again,
    );
    // The monitor was read again.
    change(
        |h| {
            h.modes = vec![mode(600, 2_000, true)];
            h.state.mode = Some(h.modes[0]);
        },
        &[
            "finished()",
            "finished()",
            "finished()",
            "mode(_)",
            "size(600 500)",
            "refresh(2000)",
            "preferred()",
            "current_mode(_)",
            "position(9 9)",
            "transform(1)",
            "scale(1.5)",
        ],
    );
}

#[test]
fn heads_come_and_go_in_one_done() {
    let (mut desk, mut app, _) = start(&[head(1)]);
    heard(&mut desk, &mut app);
    desk.host.clients.set_heads(vec![head(2)]);
    let heard = heard(&mut desk, &mut app);
    assert_eq!(heard[..3], ["finished()", "finished()", "finished()"]);
    assert_eq!(heard[3..5], ["head(_)", "name(S-2)"]);
    let dones = heard.iter().filter(|e| e.starts_with("done")).count();
    assert_eq!((dones, heard.last().unwrap().as_str()), (1, "done(3)"));
}

#[test]
fn who_stopped_hears_no_more() {
    let (mut desk, mut app, manager) = start(&[head(1)]);
    heard(&mut desk, &mut app);
    app.call(manager, "stop", vec![]);
    assert_eq!(heard(&mut desk, &mut app), ["finished()"]);
    desk.host.clients.set_heads(vec![]);
    assert_eq!(heard(&mut desk, &mut app), [""; 0]);
}

/// The one layout that was asked for.
fn asked(desk: &mut Desk) -> (LayoutId, u32, bool, Vec<(String, Option<HeadWish>)>) {
    let heard = <[_; 1]>::try_from(desk.heard());
    match heard {
        Ok(
            [
                poise_wayland::ClientEvent::Screen(ScreenEvent::LayoutAsked {
                    layout,
                    serial,
                    test_only,
                    heads,
                }),
            ],
        ) => (layout, serial, test_only, heads),
        heard => panic!("{heard:?}"),
    }
}

fn create(app: &mut RawClient, manager: u32, serial: u32) -> u32 {
    app.call(manager, "create_configuration", vec![A::U(serial)])
}

fn enable(app: &mut RawClient, layout: u32, head: u32) -> u32 {
    app.call(layout, "enable_head", vec![A::O(head)])
}

#[test]
fn a_layout_is_told_as_it_was_said() {
    let (mut desk, mut app, manager) = start(&[head(1), head(2), head(3)]);
    let heads = objects(&app, "zwlr_output_head_v1");
    let modes = objects(&app, "zwlr_output_mode_v1");
    let layout = create(&mut app, manager, 77);
    let (one, two) = (
        enable(&mut app, layout, heads[2]),
        enable(&mut app, layout, heads[0]),
    );
    app.call(layout, "disable_head", vec![A::O(heads[1])]);
    // The modes of the third head, of which the last is the other one.
    app.call(one, "set_mode", vec![A::O(modes[5])]);
    app.call(one, "set_position", vec![A::I(-5), A::I(6)]);
    app.call(two, "set_custom_mode", vec![A::I(640), A::I(480), A::I(0)]);
    app.call(two, "set_transform", vec![A::I(4)]);
    app.call(two, "set_scale", vec![A::F(1.25)]);
    app.call(two, "set_adaptive_sync", vec![A::U(1)]);
    app.call(layout, "apply", vec![]);
    desk.roundtrip(&mut app);
    let (id, serial, test_only, said) = asked(&mut desk);
    let expected = [
        (
            "S-3".to_owned(),
            Some(HeadWish {
                mode: Some(ModeWish {
                    width: 800,
                    height: 500,
                    refresh_mhz: Some(50_000),
                }),
                place: Some((-5, 6)),
                ..HeadWish::default()
            }),
        ),
        (
            "S-1".to_owned(),
            Some(HeadWish {
                mode: Some(ModeWish {
                    width: 640,
                    height: 480,
                    refresh_mhz: None,
                }),
                place: None,
                transform: Some(OutputTransform::Flipped),
                scale: Some(1.25),
                adaptive_sync: Some(true),
            }),
        ),
        ("S-2".to_owned(), None),
    ];
    assert_eq!((serial, test_only, &*said), (77, false, &expected[..]));

    // It can say no more, and is answered once.
    app.call(one, "set_scale", vec![A::F(2.0)]);
    assert!(desk.host.clients.who_asked(id).is_some());
    for _ in 0..2 {
        desk.host.clients.finish_layout(id, LayoutResult::Done);
    }
    assert!(desk.host.clients.who_asked(id).is_none());
    desk.roundtrip(&mut app);
    assert_eq!(app.count(layout, "succeeded"), 1);
}

#[test]
fn each_answer_has_its_word() {
    let (mut desk, mut app, manager) = start(&[]);
    for (result, word) in [
        (LayoutResult::Done, "succeeded"),
        (LayoutResult::Failed, "failed"),
        (LayoutResult::Stale, "cancelled"),
    ] {
        let layout = create(&mut app, manager, 1);
        app.call(layout, "test", vec![]);
        desk.roundtrip(&mut app);
        let (id, _, test_only, said) = asked(&mut desk);
        assert!(test_only && said.is_empty());
        desk.host.clients.finish_layout(id, result);
        desk.roundtrip(&mut app);
        assert_eq!(app.count(layout, word), 1);
    }
    // Nobody waits for this one.
    let layout = create(&mut app, manager, 1);
    app.call(layout, "apply", vec![]);
    app.call(layout, "destroy", vec![]);
    desk.roundtrip(&mut app);
    let (id, ..) = asked(&mut desk);
    desk.host.clients.finish_layout(id, LayoutResult::Done);
    desk.roundtrip(&mut app);
}

#[test]
fn what_makes_no_sense_is_refused() {
    type Wrong = fn(&mut RawClient, u32, &[u32], &[u32]);
    let cases: [(&str, u32, Wrong); 14] = [
        (LAYOUT, 1, |app, layout, heads, _| {
            enable(app, layout, heads[0]);
            enable(app, layout, heads[0]);
        }),
        (LAYOUT, 1, |app, layout, heads, _| {
            enable(app, layout, heads[0]);
            app.call(layout, "disable_head", vec![A::O(heads[0])]);
        }),
        (LAYOUT, 3, |app, layout, _, _| {
            app.call(layout, "test", vec![]);
            app.call(layout, "apply", vec![]);
        }),
        (LAYOUT, 3, |app, layout, heads, _| {
            app.call(layout, "apply", vec![]);
            enable(app, layout, heads[0]);
        }),
        (HEAD, 1, |app, layout, heads, modes| {
            let head = enable(app, layout, heads[0]);
            app.call(head, "set_mode", vec![A::O(modes[0])]);
            app.call(head, "set_custom_mode", vec![A::I(1), A::I(1), A::I(1)]);
        }),
        (HEAD, 1, |app, layout, heads, _| {
            let head = enable(app, layout, heads[0]);
            app.call(head, "set_position", vec![A::I(0), A::I(0)]);
            app.call(head, "set_position", vec![A::I(0), A::I(0)]);
        }),
        (HEAD, 1, |app, layout, heads, _| {
            let head = enable(app, layout, heads[0]);
            app.call(head, "set_scale", vec![A::F(1.0)]);
            app.call(head, "set_scale", vec![A::F(1.0)]);
        }),
        (HEAD, 2, |app, layout, heads, modes| {
            let head = enable(app, layout, heads[0]);
            app.call(head, "set_mode", vec![A::O(modes[2])]);
        }),
        (HEAD, 3, |app, layout, heads, _| {
            let head = enable(app, layout, heads[0]);
            app.call(head, "set_custom_mode", vec![A::I(1), A::I(0), A::I(1)]);
        }),
        (HEAD, 3, |app, layout, heads, _| {
            let head = enable(app, layout, heads[0]);
            app.call(head, "set_custom_mode", vec![A::I(1), A::I(1), A::I(-1)]);
        }),
        (HEAD, 4, |app, layout, heads, _| {
            let head = enable(app, layout, heads[0]);
            app.call(head, "set_transform", vec![A::I(8)]);
        }),
        (HEAD, 5, |app, layout, heads, _| {
            let head = enable(app, layout, heads[0]);
            app.call(head, "set_scale", vec![A::F(0.0)]);
        }),
        (HEAD, 5, |app, layout, heads, _| {
            let head = enable(app, layout, heads[0]);
            app.call(head, "set_scale", vec![A::F(-1.0)]);
        }),
        (HEAD, 6, |app, layout, heads, _| {
            let head = enable(app, layout, heads[0]);
            app.call(head, "set_adaptive_sync", vec![A::U(2)]);
        }),
    ];
    for (at, (object, error, wrong)) in cases.into_iter().enumerate() {
        let (mut desk, mut app, manager) = start(&[head(1), head(2)]);
        let heads = objects(&app, "zwlr_output_head_v1");
        let modes = objects(&app, "zwlr_output_mode_v1");
        let layout = create(&mut app, manager, 1);
        wrong(&mut app, layout, &heads, &modes);
        println!("case {at}");
        desk.refuses(&mut app, &format!("{object} {error}"));
    }
}

/// The head went while the app put its layout together.
#[test]
fn a_head_that_is_gone_can_still_be_named() {
    let (mut desk, mut app, manager) = start(&[head(1)]);
    let heads = objects(&app, "zwlr_output_head_v1");
    desk.host.clients.set_heads(vec![]);
    let layout = create(&mut app, manager, 2);
    enable(&mut app, layout, heads[0]);
    app.call(layout, "apply", vec![]);
    desk.roundtrip(&mut app);
    let (_, serial, _, said) = asked(&mut desk);
    assert_eq!(said, [("S-1".to_owned(), Some(HeadWish::default()))]);
    assert_ne!(serial, desk.host.clients.heads_serial());
}

#[test]
fn the_objects_go_in_any_order() {
    for order in orders() {
        let (mut desk, mut app, manager) = start(&[head(1)]);
        let heads = objects(&app, "zwlr_output_head_v1");
        let layout = create(&mut app, manager, 1);
        let wish = enable(&mut app, layout, heads[0]);
        desk.roundtrip(&mut app);
        let mut layout_gone = false;
        for what in order {
            match what {
                0 => drop(app.call(manager, "stop", vec![])),
                1 => {
                    app.call(layout, "destroy", vec![]);
                    layout_gone = true;
                }
                // To say something for a layout that is gone is nothing.
                _ => {
                    app.call(wish, "set_scale", vec![A::F(2.0)]);
                    if layout_gone {
                        app.call(wish, "set_scale", vec![A::F(2.0)]);
                    }
                }
            }
            desk.roundtrip(&mut app);
        }
        assert_eq!(desk.heard(), []);
    }
    let mut desk = Desk::new();
    let mut app = desk.app();
    let manager = app.global("zwlr_output_manager_v1");
    let layout = create(&mut app, manager, 1);
    app.call(layout, "apply", vec![]);
    create(&mut app, manager, 1);
    desk.roundtrip(&mut app);
    desk.crash(app);
    desk.heard();
    let all = format!("{:?}", desk.host.clients);
    for left in ["drafts: {}", "asked: {}", "managers: []"] {
        assert!(all.contains(left), "{left}: {all}");
    }
}
