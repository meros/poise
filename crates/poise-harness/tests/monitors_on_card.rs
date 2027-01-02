//! Monitors that change on a port that stays connected, modes that the card refuses, and cables that
//! stop carrying the picture. The screen beside it stays lit and is not set again.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use poise_buffer::Modifier;
use poise_harness::common::run;
use poise_harness::on_card::OnCard;
use poise_kms::fake::{Attempt, Monitor};
use rustix::io::Errno;
use serde_json::Value;

const BEST: (u32, u32) = (1024, 768);
const LOWER: (u32, u32) = (800, 600);
const LOWEST: (u32, u32) = (640, 480);
/// The port of the monitor that changes, and of the one that does not.
const PORT: &str = "DP-2";
const OTHER: &str = "DP-1";

fn plug(on: &OnCard, serial: &str, modes: &[(u32, u32)]) {
    let modes = modes.iter().map(|m| (m.0 as u16, m.1 as u16, 60));
    let monitor = Monitor {
        serial: serial.to_owned(),
        modes: modes.collect(),
        ..Monitor::default()
    };
    (on.stage).plug(on.stage.card().connector(PORT), Some(monitor));
    on.refresh(5);
}

/// The monitor has a picture in this mode, and Poise tells its apps the same.
#[track_caller]
fn shows(on: &OnCard, serial: &str, mode: (u32, u32), what: &str) {
    let seen = on.seen(PORT).unwrap_or_else(|| panic!("{what}: dark"));
    assert_eq!((seen.size, seen.link_good), (mode, true), "{what}");
    assert!(!seen.layers.is_empty(), "{what}: no picture");
    let outputs = on.get_outputs();
    let told = outputs.iter().find(|o| o.name == PORT).expect("told");
    let size = (told.current_mode.width, told.current_mode.height);
    let size = (size.0 as u32, size.1 as u32);
    assert_eq!((told.serial.as_str(), size), (serial, mode), "{what}");
    assert!(on.seen(OTHER).is_some(), "{what}: the other one is dark");
}

/// How often a mode was set on a port.
fn modesets(on: &OnCard, port: &str) -> u64 {
    let dump: Value = serde_json::from_str(&on.inspect("dump")).expect("json");
    let outputs = dump["backend"]["gpus"][0]["outputs"].as_array();
    let mut outputs = outputs.expect("screens").iter();
    let output = outputs.find(|o| o["name"] == port).expect("the screen");
    output["modesets"].as_u64().expect("a number")
}

/// From now on, and until the answer is set to `false`, the card refuses what sets a mode on
/// [`PORT`] and is so.
fn refuse(
    on: &OnCard,
    errno: Errno,
    so: fn(&Attempt, (u32, u32), Modifier) -> bool,
) -> Arc<AtomicBool> {
    let card = on.stage.card();
    let port = card.connector(PORT);
    let holds = Arc::new(AtomicBool::new(true));
    let still = Arc::clone(&holds);
    card.rule(move |attempt| {
        let mut screens = attempt.screens.iter();
        let screen = screens.find(|s| s.connectors.contains(&port))?;
        let layout = screen
            .layers
            .first()
            .map_or(Modifier::Linear, |l| l.format.modifier);
        let sets = still.load(Ordering::Relaxed) && attempt.sets("MODE_ID");
        (sets && so(attempt, screen.size, layout)).then_some(errno)
    });
    holds
}

#[test]
fn another_monitor_on_a_connected_port_is_read_again() {
    let on = OnCard::start();
    let other = modesets(&on, OTHER);
    let space = || {
        let outputs = on.get_outputs();
        let told = outputs.into_iter().find(|o| o.name == PORT);
        told.expect("the screen").current_workspace
    };
    plug(&on, "S1", &[BEST, LOWER, LOWEST]);
    shows(&on, "S1", BEST, "another monitor");
    plug(&on, "S2", &[LOWER, LOWEST]);
    shows(&on, "S2", LOWER, "one with fewer modes");
    let before = space();
    plug(&on, "S2", &[BEST, LOWER, LOWEST]);
    shows(&on, "S2", BEST, "the same one through a faster link");
    assert_eq!(space(), before, "its workspace stays");
    assert_eq!(modesets(&on, OTHER), other, "the other one was set again");
}

/// The card says no in its test, or takes the test and refuses the frame, as when screens share too
/// little bandwidth.
#[test]
fn a_mode_that_the_card_refuses_gives_way_to_a_lower_one() {
    type So = fn(&Attempt, (u32, u32), Modifier) -> bool;
    let ways: [(&str, Errno, So); 2] = [
        ("in the test", Errno::INVAL, |_, size, _| size > LOWER),
        ("in the frame", Errno::NOSPC, |a, size, _| {
            !a.test && size > LOWER
        }),
    ];
    for (what, errno, so) in ways {
        let on = OnCard::start();
        let other = modesets(&on, OTHER);
        let refuses = refuse(&on, errno, so);
        plug(&on, "S3", &[BEST, LOWER, LOWEST]);
        shows(&on, "S3", LOWER, what);

        on.run_command(&format!("output {PORT} mode 1024x768"));
        on.refresh(5);
        shows(&on, "S3", LOWER, "it is asked for by name");
        run(&on, &format!("output {PORT} scale 1.25"));
        on.refresh(5);
        shows(&on, "S3", LOWER, "another command still works");
        assert_eq!(modesets(&on, OTHER), other, "the other one was set again");

        refuses.store(false, Ordering::Relaxed);
        plug(&on, "S4", &[BEST, LOWER, LOWEST]);
        shows(&on, "S4", BEST, "nothing is refused any more");
    }
}

/// The card has no mode for it at all. The one beside it goes on.
#[test]
fn a_monitor_with_no_mode_that_works_leaves_the_others_alone() {
    let on = OnCard::start();
    let mut app = on.window("app");
    refuse(&on, Errno::INVAL, |_, _, _| true);
    plug(&on, "S5", &[BEST, LOWER]);
    assert!(on.seen(OTHER).is_some());
    for _ in 0..10 {
        on.draws_again(&mut app, 1);
    }
}

#[test]
fn a_plainer_buffer_comes_before_a_lower_mode() {
    let on = OnCard::start();
    let packed = Modifier::I915_y_tiled_gen12_rc_ccs;
    let layout = |port| on.seen(port).expect("lit").layers[0].format.modifier;
    assert_eq!(layout(OTHER), packed, "the best layout comes first");
    refuse(&on, Errno::NOSPC, |a, _, layout| {
        !a.test && layout != Modifier::Linear
    });
    plug(&on, "S6", &[BEST, LOWER, LOWEST]);
    shows(&on, "S6", BEST, "a plainer buffer");
    assert_eq!(layout(PORT), Modifier::Linear);
    assert_eq!(layout(OTHER), packed, "the other one has to do with less");
}

#[test]
fn a_bad_link_is_set_again_and_then_with_a_lower_mode() {
    let on = OnCard::start();
    let other = modesets(&on, OTHER);
    plug(&on, "S7", &[BEST, LOWER, LOWEST]);
    let breaks = || {
        on.stage.break_link(on.stage.card().connector(PORT));
        on.refresh(5);
    };
    let own = modesets(&on, PORT);
    breaks();
    shows(&on, "S7", BEST, "the same mode first");
    assert_eq!(modesets(&on, PORT), own + 1);
    breaks();
    shows(&on, "S7", LOWER, "a lower one when it goes bad again");
    breaks();
    shows(&on, "S7", LOWEST, "and the lowest");
    breaks();
    breaks();
    let own = modesets(&on, PORT);
    on.stage.advance(Duration::from_secs(60));
    assert_eq!(modesets(&on, PORT), own, "it is set for ever");
    assert_eq!(modesets(&on, OTHER), other, "the other one was set again");
}
