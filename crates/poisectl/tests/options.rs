//! Options that need no Poise are answered without one, and none of them goes out as a command.

use std::process::{Command, Output};

fn poisectl(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_poisectl"))
        .args(args)
        .env("SWAYSOCK", "/nonexistent/poise.sock")
        .env_remove("I3SOCK")
        .output()
        .expect("poisectl runs")
}

#[test]
fn version_is_printed_without_a_session() {
    for flag in ["--version", "-V", "-v"] {
        let out = poisectl(&[flag]);
        assert!(out.status.success(), "{flag}: {out:?}");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            format!("poisectl {}\n", env!("CARGO_PKG_VERSION"))
        );
    }
}

#[test]
fn an_unknown_option_is_an_error_and_no_command() {
    let out = poisectl(&["--no-such-option"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("unknown option: --no-such-option"));
    // Past the first word everything is the command's: this one gets as far as the socket.
    let out = poisectl(&["exec", "foot", "--version"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
}

/// `poisectl ... | grep -q x`: grep ends at the first match.
#[test]
fn a_reader_that_ends_early_is_no_error() {
    let (reader, writer) = std::os::unix::net::UnixStream::pair().expect("a pair of sockets");
    drop(reader);
    let out = Command::new(env!("CARGO_BIN_EXE_poisectl"))
        .arg("--version")
        .stdout(std::os::fd::OwnedFd::from(writer))
        .stderr(std::process::Stdio::piped())
        .output()
        .expect("poisectl runs");
    assert!(out.status.success(), "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
}
