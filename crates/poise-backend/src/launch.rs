//! Apps are nobody's children, as under sway, so that none ends because Poise does.
//!
//! An app can ask the kernel to be killed when its parent ends (`PR_SET_PDEATHSIG`), and what runs
//! under `bwrap --die-with-parent` does. Poise ends at every live switch. So a process in between
//! starts the app and ends, and only then the app runs: its parent is then the one that takes in
//! orphans, which outlives Poise and also clears the app away when it ends.

use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::Command;

/// Start `cmd` as a child of nobody. Returns its process id.
///
/// # Errors
/// It cannot be started.
pub(crate) fn orphan(mut cmd: Command) -> io::Result<u32> {
    let (mut told, tell) = UnixStream::pair()?;
    let tell_fd = tell.as_raw_fd();
    // SAFETY: runs in the forked child before exec, which has one thread, and only makes system
    // calls. `tell` is open until the child has gone its way.
    unsafe {
        cmd.pre_exec(move || {
            let between = libc::getpid();
            match libc::fork() {
                -1 => Err(io::Error::last_os_error()),
                0 => {
                    // A parent that ends after the app asked to end with it would still take it
                    // along.
                    while libc::getppid() == between {
                        libc::usleep(20);
                    }
                    Ok(())
                }
                app => {
                    let pid = app.to_ne_bytes();
                    let sent = libc::write(tell_fd, pid.as_ptr().cast(), pid.len());
                    libc::_exit(i32::from(sent != 4));
                }
            }
        });
    }
    // Returns once the app runs, or could not.
    cmd.spawn()?.wait()?;
    drop(tell);
    let mut pid = [0; 4];
    told.read_exact(&mut pid)?;
    Ok(u32::from_ne_bytes(pid))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_has_another_parent_from_its_first_moment() {
        let dir = tempfile::tempdir().expect("temp dir");
        let out = dir.path().join("out");
        let mut cmd = Command::new("sh");
        cmd.arg("-c")
            .arg("echo $$ $PPID > \"$0.new\"; mv \"$0.new\" \"$0\"")
            .arg(&out);
        let pid = orphan(cmd).expect("start");
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !out.exists() {
            assert!(std::time::Instant::now() < until, "it never ran");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let text = std::fs::read_to_string(&out).expect("out");
        let ids: Vec<u32> = text.split(' ').map(|n| n.trim().parse().unwrap()).collect();
        assert_eq!(ids[0], pid, "the id is that of the app");
        assert_ne!(ids[1], std::process::id(), "Poise is its parent");
        assert!(
            ids[1] == 1 || std::path::Path::new(&format!("/proc/{}", ids[1])).exists(),
            "its parent is the process in between"
        );
    }

    #[test]
    fn a_program_that_is_not_there_is_an_error() {
        let err = orphan(Command::new("/nowhere/program")).expect_err("no program");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }
}
