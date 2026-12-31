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
fn pointer_confine() {
    passes("pointer-confine");
}

#[test]
fn text_input() {
    passes("text-input");
}

#[test]
fn shortcuts_inhibit() {
    passes("shortcuts-inhibit");
}

#[test]
fn idle_inhibit() {
    passes("idle-inhibit");
}

#[test]
fn cursor_shapes() {
    passes("cursor-shapes");
}

#[test]
fn cursor_own() {
    passes("cursor-own");
}

#[test]
fn scroll() {
    passes("scroll");
}

#[test]
fn virtual_keyboard() {
    passes("virtual-keyboard");
}

#[test]
fn virtual_pointer() {
    passes("virtual-pointer");
}

#[test]
fn popup_grab() {
    passes("popup-grab");
}

#[test]
fn popup_edge() {
    passes("popup-edge");
}

#[test]
fn popup_moves() {
    passes("popup-moves");
}

#[test]
fn activation_token() {
    passes("activation-token");
}

#[test]
fn activation_no_token() {
    passes("activation-no-token");
}

#[test]
fn resize_late() {
    passes("resize-late");
}

#[test]
fn resize_never() {
    passes("resize-never");
}

#[test]
fn resize_other_size() {
    passes("resize-other-size");
}

#[test]
fn dialog() {
    passes("dialog");
}

#[test]
fn size_limits() {
    passes("size-limits");
}

#[test]
fn ask_fullscreen() {
    passes("ask-fullscreen");
}

#[test]
fn ask_maximize() {
    passes("ask-maximize");
}

#[test]
fn ask_minimize() {
    passes("ask-minimize");
}

#[test]
fn decoration() {
    passes("decoration");
}

#[test]
fn window_returns() {
    passes("window-returns");
}

#[test]
fn content_type() {
    passes("content-type");
}

#[test]
fn drag_types() {
    passes("drag-types");
}

#[test]
fn drag_cancel() {
    passes("drag-cancel");
}

#[test]
fn drag_window() {
    passes("drag-window");
}

#[test]
fn clipboard_large() {
    passes("clipboard-large");
}

#[test]
fn clipboard_slow() {
    passes("clipboard-slow");
}

#[test]
fn clipboard_primary() {
    passes("clipboard-primary");
}

#[test]
fn clipboard_manager() {
    passes("clipboard-manager");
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
    let elsewhere = [
        // They need a person with the device.
        "pen",
        "touch",
        "gestures",
        // They need a person who holds a button, or who looks at the desktop.
        "hung",
        "move-by-app",
        "resize-by-app",
        // Poise does not have the protocol yet.
        "pointer-warp",
        "decoration-kde",
        "window-icon",
        "foreign-parent",
        // It needs a person, and a shell.
        "notify-actions",
    ];
    let here = include_str!("fussy_cases.rs");
    for case in cases::ALL {
        let tested = here.contains(&format!("passes(\"{}\")", case.name));
        assert!(tested != elsewhere.contains(&case.name), "{}", case.name);
    }
}
