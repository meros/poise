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

/// As `swaymsg`: a script sees from the exit status that a command failed. The reply is printed
/// all the same.
#[test]
fn a_command_that_failed_is_a_failure() {
    use std::io::{Read, Write};

    let dir = std::env::temp_dir().join(format!("poisectl-status-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let socket = dir.join("sock");
    let _ = std::fs::remove_file(&socket);
    let listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind");
    for (reply, status) in [
        (r#"[{"success":true},{"success":false,"error":"why"}]"#, 2),
        (r#"[{"success":true,"warning":"a part"}]"#, 0),
    ] {
        let child = Command::new(env!("CARGO_BIN_EXE_poisectl"))
            .args(["-s", socket.to_str().expect("a path"), "-r", "kill"])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("poisectl runs");
        let (mut client, _) = listener.accept().expect("a client");
        let mut request = [0; 14 + 4];
        client.read_exact(&mut request).expect("a request");
        let mut answer = b"i3-ipc".to_vec();
        answer.extend(u32::try_from(reply.len()).expect("short").to_le_bytes());
        answer.extend(0_u32.to_le_bytes());
        answer.extend(reply.as_bytes());
        client.write_all(&answer).expect("answer");
        let out = child.wait_with_output().expect("it ends");
        assert_eq!(out.status.code(), Some(status), "{reply}");
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), reply);
    }
    let _ = std::fs::remove_dir_all(&dir);
}
