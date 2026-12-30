//! A loaded computer: Poise, the host or logind stand still for a while. Nobody who only was slow is
//! killed, the console switch goes on without them, and the log says who stood still.

use std::time::{Duration, Instant};

use poise_harness::hosted::{HostedDesk, signal};
use poise_harness::raw_client::RawClient;

const AT_ONCE: Duration = Duration::ZERO;

fn window(desk: &HostedDesk) -> RawClient {
    let mut app = RawClient::connect(&desk.wayland_socket);
    let w = app.window("app");
    app.draw(w.surface, 640, 480, 0xff20_4060);
    app.roundtrip();
    app
}

fn wait_log(desk: &HostedDesk, text: &str, limit: Duration) {
    let until = Instant::now() + limit;
    while !desk.log().contains(text) {
        assert!(Instant::now() < until, "not in the log: {text}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Everything still works, and it is the same Poise.
fn goes_on(desk: &HostedDesk, pid: i32, app: &mut RawClient) {
    app.roundtrip();
    assert_eq!(desk.windows().len(), 1);
    assert_eq!(desk.poise_pid(), pid);
    assert_eq!(desk.generation(), 1);
    assert!(!desk.log().contains("does not answer"));
}

/// The fault that this file is about: VT 3 was asked for, Poise stood still, and nothing happened.
#[test]
fn the_console_switches_although_poise_stands_still() {
    let desk = HostedDesk::start_with_seat(AT_ONCE, &["--hang-limit", "60"], &[]);
    let mut app = window(&desk);
    let pid = desk.poise_pid();
    signal(pid, libc::SIGSTOP);
    assert!(desk.ctl(&["session", "away"]).0);
    wait_log(
        &desk,
        "did not stop using the devices in time",
        Duration::from_secs(5),
    );
    assert_eq!(desk.status()["seat"]["active"], false);
    // The user comes back before Poise has said a word.
    assert!(desk.ctl(&["session", "back"]).0);
    wait_log(&desk, "the session is back", Duration::from_secs(5));
    assert_eq!(desk.status()["seat"]["active"], true);
    signal(pid, libc::SIGCONT);
    goes_on(&desk, pid, &mut app);
    // And it goes on working after the next switch.
    assert!(desk.ctl(&["session", "away"]).0);
    assert!(desk.ctl(&["session", "back"]).0);
    goes_on(&desk, pid, &mut app);
}

/// logind takes 2 s for each answer: the host answers everybody else meanwhile.
#[test]
fn a_slow_logind_holds_nobody() {
    let slow = Duration::from_secs(2);
    let desk = HostedDesk::start_with_seat(slow, &["--hang-limit", "1"], &[]);
    let mut app = window(&desk);
    let pid = desk.poise_pid();
    std::thread::scope(|s| {
        let began = Instant::now();
        let switch = s.spawn(|| desk.ctl(&["vt", "2"]));
        assert!(desk.ctl(&["session", "away"]).0);
        while !switch.is_finished() {
            let asked = Instant::now();
            goes_on(&desk, pid, &mut app);
            assert!(asked.elapsed() < slow / 2, "the host waited for logind");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(began.elapsed() >= slow, "logind was not slow");
    });
    assert!(desk.ctl(&["session", "back"]).0);
    goes_on(&desk, pid, &mut app);
    assert!(!desk.log().contains("the host stood still"));
}

/// Poise gets little of the processor, but it works.
#[test]
fn a_slow_poise_is_not_killed() {
    let desk = HostedDesk::start_with(&["--probation", "0", "--hang-limit", "2"], &[]);
    let mut app = window(&desk);
    let pid = desk.poise_pid();
    let until = Instant::now() + Duration::from_secs(6);
    while Instant::now() < until {
        signal(pid, libc::SIGSTOP);
        std::thread::sleep(Duration::from_millis(1000));
        signal(pid, libc::SIGCONT);
        std::thread::sleep(Duration::from_millis(200));
    }
    goes_on(&desk, pid, &mut app);
}

/// The host stood still for longer than Poise may: that is not Poise's fault.
#[test]
fn a_host_that_stood_still_does_not_blame_poise() {
    let desk = HostedDesk::start_with(&["--probation", "0", "--hang-limit", "1"], &[]);
    let mut app = window(&desk);
    let pid = desk.poise_pid();
    for _ in 0..3 {
        signal(desk.host_pid(), libc::SIGSTOP);
        std::thread::sleep(Duration::from_millis(1500));
        signal(desk.host_pid(), libc::SIGCONT);
        std::thread::sleep(Duration::from_millis(300));
    }
    goes_on(&desk, pid, &mut app);
}

/// Both stand still, as after a resume, and Poise needs a moment longer.
#[test]
fn poise_has_its_time_after_both_stood_still() {
    let desk = HostedDesk::start_with(&["--probation", "0", "--hang-limit", "2"], &[]);
    let mut app = window(&desk);
    let pid = desk.poise_pid();
    signal(pid, libc::SIGSTOP);
    signal(desk.host_pid(), libc::SIGSTOP);
    std::thread::sleep(Duration::from_secs(3));
    signal(desk.host_pid(), libc::SIGCONT);
    std::thread::sleep(Duration::from_secs(1));
    signal(pid, libc::SIGCONT);
    goes_on(&desk, pid, &mut app);
}

#[test]
fn the_log_says_where_both_stood() {
    let desk = HostedDesk::start_with(&["--probation", "0", "--hang-limit", "1"], &[]);
    let mut app = window(&desk);
    signal(desk.poise_pid(), libc::SIGSTOP);
    desk.wait_for(2);
    app.roundtrip();
    let log = desk.log();
    for text in [
        "has said nothing for 1.",
        "questions wait",
        "Poise: T",
        "longest turn",
        "in swap",
        "Poise does not answer; restarting it",
    ] {
        assert!(log.contains(text), "{text} is not in the log");
    }
}
