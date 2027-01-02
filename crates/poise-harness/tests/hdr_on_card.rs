//! Screens that go between SDR and HDR: asked for at runtime, after dark and sleep and another
//! session, and refused by the driver. A change of the signal makes a real screen black for a
//! moment, so the tests count them.

use std::time::Duration;

use poise_harness::HeadlessCompositor;
use poise_harness::common::run;
use poise_harness::on_card::OnCard;
use poise_kms::fake::{Attempt, FakeCard, Model, Monitor};
use rustix::io::Errno;
use serde_json::Value;

const PORTS: [&str; 2] = ["DP-1", "DP-2"];
const SWITCHES_OF_A_SLEEP: u32 = 2 * PORTS.len() as u32;

/// Two screens that take HDR or not.
fn start(hdr: bool) -> OnCard {
    let card = FakeCard::new(Model::Full);
    for port in PORTS {
        let monitor = Monitor {
            hdr,
            ..Monitor::default()
        };
        card.plug(card.connector(port), Some(monitor));
    }
    OnCard::start_with(card, HeadlessCompositor::plain_config())
}

/// [`start`] with HDR on.
fn start_in_hdr() -> OnCard {
    let on = start(true);
    run(&on, "output * hdr on");
    wait_for(&on, true);
    on
}

/// What each screen gets, as the monitor sees it. `None`: one is dark.
fn hdr(on: &OnCard) -> Option<Vec<bool>> {
    let all = PORTS.iter().map(|port| on.seen(port).map(|seen| seen.hdr));
    all.collect()
}

#[track_caller]
fn wait_for(on: &OnCard, want: bool) {
    let what = if want { "HDR on both" } else { "SDR on both" };
    on.until(what, || hdr(on) == Some(vec![want; PORTS.len()]));
    draws(on);
}

/// What Poise says about HDR on each screen.
fn told(on: &OnCard, key: &str) -> Vec<Value> {
    let dump: Value = serde_json::from_str(&on.inspect("dump")).expect("json");
    let outputs = dump["backend"]["gpus"][0]["outputs"].as_array();
    let outputs = outputs.expect("screens").iter();
    outputs.map(|o| o["hdr"][key].clone()).collect()
}

/// The screens are not stuck: what moves is shown.
#[track_caller]
fn draws(on: &OnCard) {
    let before = on.stage.card().calls().commits;
    run(on, "seat - cursor move 40 3");
    on.refresh(2);
    run(on, "seat - cursor set 100 100");
    on.refresh(2);
    let after = on.stage.card().calls().commits;
    assert!(after > before, "a moved pointer is not shown");
}

fn signals(on: &OnCard) -> u32 {
    on.stage.card().calls().signals
}

fn sleep(on: &OnCard) {
    run(on, "poise_test_session sleep");
    on.refresh(1);
}

/// SDR shows first after a sleep.
#[track_caller]
fn sdr_shows_first(on: &OnCard) {
    on.until("an SDR picture first", || {
        hdr(on) == Some(vec![false; PORTS.len()])
    });
    assert_eq!(told(on, "sdr_first"), [true, true]);
}

fn power(on: &OnCard, to: &str) {
    run(on, &format!("output * power {to}"));
    on.refresh(2);
    assert_eq!(hdr(on).is_some(), to == "on", "power {to}");
}

#[test]
fn a_screen_without_hdr_stays_in_sdr() {
    let on = start(false);
    run(&on, "output * hdr on");
    wait_for(&on, false);
    assert_eq!(told(&on, "supported"), [false, false]);
    assert_eq!(told(&on, "refused"), [Value::Null, Value::Null]);
    assert_eq!(signals(&on), 0);
}

#[test]
fn hdr_goes_on_and_off_while_poise_runs() {
    let on = start(true);
    wait_for(&on, false);
    assert_eq!(told(&on, "supported"), [true, true]);
    run(&on, "output * hdr on");
    wait_for(&on, true);
    run(&on, "output * hdr off");
    wait_for(&on, false);
    run(&on, "reload");
    on.refresh(30);
    wait_for(&on, false);
    run(&on, "output * hdr on");
    wait_for(&on, true);
}

#[test]
fn hdr_comes_back_after_dark_and_after_another_session() {
    let on = start_in_hdr();
    let before = signals(&on);
    power(&on, "off");
    power(&on, "on");
    wait_for(&on, true);
    assert_eq!(signals(&on), before, "the signal is the same as before");
    on.stage.switch_away();
    on.stage.advance(Duration::from_secs(1));
    on.stage.switch_back();
    wait_for(&on, true);
}

/// The screen gets an SDR picture, and HDR after that: one change for each.
#[test]
fn a_sleep_ends_in_sdr_first() {
    for dark in [true, false] {
        let on = start_in_hdr();
        let before = signals(&on);
        if dark {
            power(&on, "off");
        }
        sleep(&on);
        if dark {
            run(&on, "output * power on");
        }
        sdr_shows_first(&on);
        wait_for(&on, true);
        assert_eq!(told(&on, "sdr_first"), [false, false]);
        assert_eq!(signals(&on) - before, SWITCHES_OF_A_SLEEP, "dark: {dark}");
    }
}

/// Something else happens while SDR shows first, and the screen is in HDR in the end.
#[test]
fn hdr_comes_back_whatever_happens_after_a_sleep() {
    type Act = fn(&OnCard);
    let meanwhile: [(&str, Act); 3] = [
        ("a second sleep", sleep),
        ("power off and on", |on| {
            power(on, "off");
            on.stage.advance(Duration::from_millis(1500));
            power(on, "on");
        }),
        ("another session", |on| {
            on.stage.switch_away();
            on.stage.advance(Duration::from_millis(500));
            on.stage.switch_back();
        }),
    ];
    for (what, act) in meanwhile {
        let on = start_in_hdr();
        sleep(&on);
        sdr_shows_first(&on);
        act(&on);
        wait_for(&on, true);
        on.stage.advance(Duration::from_secs(10));
        assert_eq!(hdr(&on), Some(vec![true, true]), "{what}");
    }
}

#[test]
fn hdr_off_after_a_sleep_holds() {
    let on = start_in_hdr();
    sleep(&on);
    sdr_shows_first(&on);
    run(&on, "output * hdr off");
    on.stage.advance(Duration::from_secs(10));
    wait_for(&on, false);

    let before = signals(&on);
    sleep(&on);
    on.stage.advance(Duration::from_secs(10));
    wait_for(&on, false);
    assert_eq!(signals(&on), before, "a lit SDR screen does not blink");
    run(&on, "output * hdr on");
    wait_for(&on, true);
}

/// The other way after a sleep: a screen that is still in HDR stays there.
#[test]
fn a_direct_switch_changes_no_signal_after_a_sleep() {
    for dark in [true, false] {
        let on = start_in_hdr();
        run(&on, "poise_hdr_switch direct");
        let before = signals(&on);
        if dark {
            power(&on, "off");
        }
        sleep(&on);
        if dark {
            power(&on, "on");
        }
        assert_eq!(told(&on, "sdr_first"), [false, false]);
        wait_for(&on, true);
        assert_eq!(signals(&on), before, "dark: {dark}");
        run(&on, "output * hdr off");
        wait_for(&on, false);
        run(&on, "output * hdr on");
        wait_for(&on, true);
    }
}

#[test]
fn white_of_sdr_windows_is_as_bright_as_asked() {
    let on = start_in_hdr();
    for nits in [40.0, 300.0] {
        run(&on, &format!("output * sdr_brightness {nits}"));
        wait_for(&on, true);
        let told = told(&on, "sdr_white_nits");
        assert!(told.iter().all(|n| n.as_f64() == Some(nits)), "{told:?}");
    }
}

/// The driver refuses HDR when it is tested, or takes it then and refuses the frame. The screen
/// shows SDR, and `hdr on` tries again.
#[test]
fn a_refused_hdr_leaves_sdr() {
    for only_frames in [false, true] {
        let on = start(true);
        on.stage.card().rule(move |attempt: &Attempt| {
            let refused = attempt.sets("HDR_OUTPUT_METADATA") && !(only_frames && attempt.test);
            refused.then_some(Errno::INVAL)
        });
        for _ in 0..2 {
            run(&on, "output * hdr on");
            on.until("it is refused", || {
                told(&on, "refused").iter().all(|r| !r.is_null())
            });
            wait_for(&on, false);
            run(&on, "output * hdr off");
            on.until("no word of it is left", || {
                told(&on, "refused").iter().all(Value::is_null)
            });
            wait_for(&on, false);
        }
        run(&on, "output * hdr on");
        on.refresh(5);
        power(&on, "off");
        power(&on, "on");
        wait_for(&on, false);
    }
}
