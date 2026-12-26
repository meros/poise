//! `poisectl report`, with stand-ins for the programs that it asks.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

fn stand_in(dir: &Path, name: &str, script: &str) {
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{script}\n")).expect("write");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
}

#[test]
fn a_report_is_one_private_file_with_the_logs_and_the_journal() {
    let dir = tempfile::tempdir().expect("dir");
    let (bin, state) = (dir.path().join("bin"), dir.path().join("state/poise"));
    fs::create_dir_all(&bin).expect("dir");
    fs::create_dir_all(&state).expect("dir");
    for name in ["coredumpctl", "loginctl", "poise"] {
        stand_in(&bin, name, &format!("echo \"{name} $*\""));
    }
    let host = r#"{"command": ["/gone/poise"], "given": ["GIVEN"]}"#;
    let host = host.replace("GIVEN", &bin.join("poise").to_string_lossy());
    stand_in(&bin, "poise-host", &format!("echo '{host}'"));
    stand_in(
        &bin,
        "journalctl",
        "echo \"journalctl $*\"; echo 'kernel: xe 0000: GPU hang'",
    );
    for name in ["poise.2026-12-26.log", "crash-1.log", "secret.txt"] {
        fs::write(state.join(name), name).expect("write");
    }

    let path = std::env::var("PATH").expect("PATH");
    let out = Command::new(env!("CARGO_BIN_EXE_poisectl"))
        .args(["report", "1 hour ago"])
        .env("PATH", format!("{}:{path}", bin.display()))
        .env("XDG_STATE_HOME", dir.path().join("state"))
        .env("SWAYSOCK", "/nonexistent/poise.sock")
        .output()
        .expect("poisectl runs");
    assert!(out.status.success(), "{out:?}");
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("nothing was sent"), "{said}");
    assert!(said.contains("poise-host ctl switch"), "{said}");
    let file = String::from_utf8(out.stdout).expect("text");
    let file = Path::new(file.trim());
    let mode = fs::metadata(file).expect("the report").permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    // Beside it only what was there.
    assert_eq!(fs::read_dir(&state).expect("dir").count(), 4);

    let to = dir.path().join("open");
    fs::create_dir(&to).expect("dir");
    let mut tar = Command::new("tar");
    tar.arg("-xzf").arg(file).arg("-C").arg(&to);
    assert!(tar.status().expect("tar").success());
    let read = |name: &str| fs::read_to_string(to.join(name)).expect(name);
    assert!(!to.join("secret.txt").exists());
    let journal = read("journal-poise.txt");
    assert!(journal.contains("--since 1 hour ago"), "{journal}");
    assert!(journal.contains("SYSLOG_IDENTIFIER=poise "), "{journal}");
    assert!(journal.contains("+ _COMM=.poise-wrapped"), "{journal}");
    assert_eq!(
        journal.matches("journalctl").count(),
        1,
        "one query: no line twice"
    );
    assert_eq!(read("journal-kernel.txt"), "kernel: xe 0000: GPU hang\n");
    assert!(read("coredumps.txt").contains(" .poise-wrapped"));
    assert!(read("config-check.txt").contains("poise --check-config"));
    assert!(read("installed.txt").contains("runs: /gone/poise"));
    // Every file is explained.
    let about = read("ABOUT.txt");
    for found in fs::read_dir(&to).expect("dir").flatten() {
        let name = found.file_name().into_string().expect("text");
        let kind = name.split(['.', '-']).next().expect("a word");
        assert!(name == "ABOUT.txt" || about.contains(kind), "{name}");
    }
}
