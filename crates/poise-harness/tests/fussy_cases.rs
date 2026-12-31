//! The cases of `fussy` (docs/internals/FUSSY.md) on a Poise that nobody uses. What passes before a
//! change to a protocol has to pass after it.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use fussy::cases;
use fussy::offers::Offers;
use fussy::record::Record;
use fussy::run::{Report, Verdict, run};
use fussy::stage::Options;
use poise_harness::HeadlessCompositor;

/// Run one case. Only the guard against a hang is a time.
fn act(poise: &HeadlessCompositor, name: &str) -> Report {
    let options = Options {
        display: Some(poise.wayland_socket.clone()),
        // The bus of whoever runs the tests is not theirs to use.
        bus: Some("unix:path=/nonexistent".into()),
        test_session: true,
        person: Duration::ZERO,
        answer: Duration::from_secs(30),
    };
    let case = cases::named(name).expect("a case")[0];
    let offers = Offers::look(options.display.as_deref(), options.bus.as_deref());
    let cancel = Arc::new(AtomicBool::new(false));
    run(case, &offers, &options, Record::default(), cancel)
}

fn passes(name: &str) {
    let poise = HeadlessCompositor::start(1280, 720);
    let report = act(&poise, name);
    assert_eq!(report.verdict, Verdict::Passed, "{:#}", report.to_json());
}

#[test]
fn pointer_lock() {
    passes("pointer-lock");
}

#[test]
fn popup_grab() {
    passes("popup-grab");
}

/// The host and the relay know a protocol from Poise's tables; `fussy` has a list of its own.
#[test]
fn fussy_speaks_every_protocol_that_poise_does() {
    for global in poise_backend::protocols::tables::globals() {
        let known = fussy::protocols::version(global.name);
        assert!(
            known.is_some_and(|v| v >= global.version),
            "{}",
            global.name
        );
    }
}

/// Every case is a test here, or is named with the reason why not.
#[test]
fn every_case_is_tested_here() {
    let elsewhere = ["notify-actions"]; // It needs a person, and a shell.
    let here = include_str!("fussy_cases.rs");
    for case in cases::ALL {
        let tested = here.contains(&format!("passes(\"{}\")", case.name));
        assert!(tested != elsewhere.contains(&case.name), "{}", case.name);
    }
}
