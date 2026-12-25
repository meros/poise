//! The socket for AI agents is off until the config turns it on (`poise_ai_socket on`).

use std::path::Path;
use std::time::Duration;

use poise_ai::AiClient;
use poise_harness::HeadlessCompositor;
use poise_harness::wait::Patience;

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let mut patience = Patience::new();
    while !done() {
        assert!(!patience.exhausted(), "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// `POISE_AI_SOCK` in a program that Poise starts now.
fn in_a_new_program(comp: &HeadlessCompositor, dir: &Path) -> String {
    let out = dir.join("env");
    let _ = std::fs::remove_file(&out);
    comp.run_command(&format!(
        "exec env > {0}.tmp && mv {0}.tmp {0}",
        out.display()
    ));
    until("the program ran", || out.exists());
    let env = std::fs::read_to_string(&out).expect("env");
    let line = env.lines().find_map(|l| l.strip_prefix("POISE_AI_SOCK="));
    line.unwrap_or_default().to_owned()
}

#[test]
fn only_the_config_opens_the_socket_for_agents() {
    // SAFETY: the only test in this binary, and no compositor thread runs yet.
    unsafe { std::env::remove_var("POISE_AI_SOCK") };
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("config");
    let write = |text: &str| std::fs::write(&path, text).expect("write");
    write("gaps inner 4\n");
    let comp = HeadlessCompositor::start_from_config_alone(640, 480, path.clone());
    let socket = &comp.ai_socket;
    assert!(!socket.exists(), "off by default");
    assert_eq!(in_a_new_program(&comp, dir.path()), "");

    write("poise_ai_socket on\n");
    comp.run_command("reload");
    until("a reload opens it", || socket.exists());
    let mut agent = AiClient::connect(socket).expect("connect");
    agent.get_desktop().expect("an answer");
    assert_eq!(
        in_a_new_program(&comp, dir.path()),
        socket.to_string_lossy()
    );

    // Another reload keeps the connection.
    comp.run_command("reload");
    agent.get_desktop().expect("still there");

    write("poise_ai_socket off\n");
    comp.run_command("reload");
    until("a reload closes it", || !socket.exists());
    assert!(agent.get_desktop().is_err(), "the agent is cut off");
    assert_eq!(in_a_new_program(&comp, dir.path()), "");
}
