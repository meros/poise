//! Logout: `swaymsg exit` ends the compositor, and a monitor such as Home Manager's
//! `swaymsg -mt subscribe '[]'` (which stops `sway-session.target` when it returns) sees it go.

use std::sync::mpsc;
use std::time::Duration;

use poise_harness::HeadlessCompositor;

#[test]
fn exit_ends_the_session_and_disconnects_an_empty_subscription() {
    let comp = HeadlessCompositor::start(640, 480);
    let mut monitor = comp.ipc();
    let reply = monitor.subscribe(&[]).expect("subscribe to nothing");
    assert!(reply.contains("\"success\":true"), "{reply}");

    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        // An event keeps the monitor waiting; only the closed socket ends it.
        while monitor.next_event().is_ok() {}
        let _ = tx.send(());
    });
    assert!(
        rx.recv_timeout(Duration::from_millis(300)).is_err(),
        "the monitor must stay connected while the session runs"
    );

    let reply = comp.run_command("exit");
    assert!(reply.contains("\"success\":true"), "{reply}");
    rx.recv_timeout(Duration::from_secs(5))
        .expect("the compositor must exit and close its IPC socket");
}
