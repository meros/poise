//! Tier 3: what an app hears of the screens, in which order, and until when it may ask for one.
//! Bars, `kanshi` and `wdisplays` count on the order.

use std::time::Duration;

use fussy::client::{A, RawClient};
use poise_harness::HeadlessCompositor;
use poise_harness::common::{run, two_scale_desk};

/// An app that has bound `HEADLESS-1` in `version`, with what it heard at once.
fn app(comp: &HeadlessCompositor, version: u32, xdg_version: u32) -> (RawClient, [u32; 2]) {
    let mut app = RawClient::connect(&comp.wayland_socket);
    let name = app.globals["wl_output"][0].0;
    let screen = app.bind("wl_output", name, version);
    let manager = app.globals["zxdg_output_manager_v1"][0].0;
    let manager = app.bind("zxdg_output_manager_v1", manager, xdg_version);
    let xdg = app.call(manager, "get_xdg_output", vec![A::O(screen)]);
    app.roundtrip();
    (app, [screen, xdg])
}

/// The events of `objects` since the last call, by name, and the numbers of some.
fn heard(app: &mut RawClient, objects: &[u32]) -> Vec<String> {
    for _ in 0..3 {
        app.pump(Duration::from_millis(20));
        app.roundtrip();
    }
    let all = std::mem::take(&mut app.events);
    let ours = all.iter().filter(|e| objects.contains(&e.object));
    ours.map(|e| match &*e.name {
        "logical_size" | "logical_position" => format!("{} {} {}", e.name, e.int(0), e.int(1)),
        "mode" => format!("mode {} {}", e.int(1), e.int(2)),
        "geometry" => format!("geometry {} {} {}", e.int(0), e.int(1), e.int(7)),
        "scale" => format!("scale {}", e.int(0)),
        name => name.to_owned(),
    })
    .collect()
}

/// A layout is never half done for the apps: what one command changes ends with one `done`.
#[test]
fn a_command_changes_a_screen_in_one_piece() {
    let comp = two_scale_desk();
    let (mut app, objects) = app(&comp, 4, 3);
    let mut change = |command: &str, expected: &[&str]| {
        run(&comp, &format!("output HEADLESS-1 {command}"));
        assert_eq!(heard(&mut app, &objects), expected, "{command}");
    };
    let all = [
        "geometry 0 0 0",
        "mode 2560 1440",
        "name",
        "description",
        "scale 2",
        "done",
        "logical_position 0 0",
        "logical_size 1280 720",
        "name",
        "description",
        "done",
    ];
    change("scale 2", &all);
    change("scale 1.5", &["logical_size 1707 960", "done"]);
    change(
        "transform 90",
        &["logical_size 960 1707", "geometry 0 0 3", "done"],
    );
    change(
        "position 100 50",
        &["logical_position 100 50", "geometry 100 50 3", "done"],
    );
    change("position 100 50", &[]);
    change(
        "mode 1280x720 position 0 0 transform normal scale 1",
        &[
            "logical_size 1280 720",
            "logical_position 0 0",
            "mode 1280 720",
            "geometry 0 0 0",
            "scale 1",
            "done",
        ],
    );
}

/// It is not closed for asking: it did not know yet.
#[test]
fn a_screen_may_go_while_an_app_binds_it() {
    let comp = two_scale_desk();
    let mut app = RawClient::connect(&comp.wayland_socket);
    let name = app.globals["wl_output"][1].0;
    run(&comp, "poise_remove_virtual_output DP-1");
    let screen = app.bind("wl_output", name, 4);
    assert_eq!(heard(&mut app, &[screen]), [""; 0]);
    assert_eq!(app.error, None);
}
