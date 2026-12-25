//! An app that is thrown out loses all its windows, so the log must say which app and why.

use poise_harness::hosted::HostedDesk;
use poise_harness::raw_client::{A, RawClient};
use poise_harness::wait::Patience;

#[test]
fn a_buffer_error_is_logged_once_with_the_app_and_the_reason() {
    let desk = HostedDesk::start();
    let mut app = RawClient::connect(&desk.wayland_socket);
    app.window("editor");
    assert!(!desk.log().contains("disconnected"), "{}", desk.log());

    // A buffer that does not fit into its memory.
    let file = tempfile::tempfile().expect("shm file");
    file.set_len(16).expect("shm size");
    let shm = app.global("wl_shm");
    let pool = app.call(shm, "create_pool", vec![A::Fd(file.into()), A::I(16)]);
    let args = vec![A::I(0), A::I(8), A::I(8), A::I(32), A::U(0)];
    app.call(pool, "create_buffer", args);
    assert!(!app.try_roundtrip(), "Poise must refuse this");

    let pid = std::process::id();
    let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap();
    let who = format!("disconnected {} (pid {pid}): ", name.trim());
    let lines = || -> Vec<String> {
        let log = desk.log();
        let found = log.lines().filter(|l| l.contains(&who));
        found.map(ToOwned::to_owned).collect()
    };
    let mut patience = Patience::new();
    while lines().is_empty() && !patience.exhausted() {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let lines = lines();
    assert_eq!(lines.len(), 1, "{}", desk.log());
    assert!(lines[0].contains("WARN"), "{}", lines[0]);
    assert!(lines[0].contains("wl_shm_pool@"), "{}", lines[0]);
}
