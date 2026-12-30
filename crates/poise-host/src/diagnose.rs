//! Where a process stands, from `/proc`, for the log: what the host sees when Poise does not answer
//! must be enough to explain it later.

use std::fmt::Write as _;
use std::fs;
use std::os::fd::RawFd;

/// Threads that are named at most, besides the first.
const MAX_THREADS: usize = 6;

fn read(path: &str) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

/// The state letter of a thread or process: `D` waits in the kernel and cannot be killed.
#[must_use]
pub fn state(pid: i32) -> Option<char> {
    state_in(&read(&format!("/proc/{pid}/stat")))
}

/// Whether the first thread of `pid` runs no more: it has ended, or the kernel is ending it. How it
/// ends is settled then, and another signal does not change it.
#[must_use]
pub fn is_ending(pid: i32) -> bool {
    is_ending_in(&read(&format!("/proc/{pid}/stat")))
}

fn is_ending_in(stat: &str) -> bool {
    /// `PF_EXITING` in the kernel.
    const EXITING: u32 = 4;
    let rest = stat.rsplit_once(')').map_or("", |(_, rest)| rest);
    let flags = rest.split_whitespace().nth(6);
    flags
        .and_then(|f| f.parse::<u32>().ok())
        .is_none_or(|f| f & EXITING != 0)
}

/// Where the kernel sleeps when it brings memory back or waits for the graphics card or a disk.
const SLOW_WAITS: [&str; 10] = [
    "xe_",
    "i915_",
    "amdgpu_",
    "nouveau_",
    "drm_",
    "dma_",
    "ttm_",
    "folio_",
    "swap_",
    "io_schedule",
];

/// Whether the first thread of `pid` is in a call that the kernel has not finished: it does not
/// loop, and killing it would not help. On a loaded computer a frame waits for GPU memory for ten
/// seconds and more, and then goes on.
#[must_use]
pub fn held_by_kernel(pid: i32) -> bool {
    let sleeps_in = read(&format!("/proc/{pid}/wchan"));
    state(pid).is_some_and(|state| is_held(state, sleeps_in.trim()))
}

fn is_held(state: char, sleeps_in: &str) -> bool {
    state == 'D' || state == 'S' && SLOW_WAITS.iter().any(|w| sleeps_in.starts_with(w))
}

/// The field after the name, which stands in brackets and may itself hold any of them.
pub(crate) fn state_in(stat: &str) -> Option<char> {
    let rest = stat.rsplit_once(')')?.1;
    rest.split_whitespace().next()?.chars().next()
}

/// The value in kB of a line of `/proc/PID/status`.
fn kb(status: &str, name: &str) -> u64 {
    let line = status.lines().find_map(|l| l.strip_prefix(name));
    line.and_then(|l| l.trim_start_matches(':').split_whitespace().next())
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

/// Resident and swapped memory.
#[must_use]
pub fn memory(pid: i32) -> String {
    let status = read(&format!("/proc/{pid}/status"));
    format!(
        "{} kB in memory, {} kB in swap",
        kb(&status, "VmRSS"),
        kb(&status, "VmSwap")
    )
}

/// The system call, the kernel's function a thread sleeps in, and its kernel stack where the
/// kernel shows it (only to root, as a rule).
fn place(dir: &str) -> String {
    let mut text = state_in(&read(&format!("{dir}/stat"))).map_or("gone".into(), String::from);
    let wchan = read(&format!("{dir}/wchan"));
    if !matches!(wchan.trim(), "" | "0") {
        let _ = write!(text, " in {}", wchan.trim());
    }
    let call = read(&format!("{dir}/syscall"));
    if let Some(number) = call.split_whitespace().next() {
        let _ = write!(text, " (system call {number})");
    }
    let stack = read(&format!("{dir}/stack"));
    if !stack.trim().is_empty() {
        let frames: Vec<&str> = stack.lines().map(str::trim).take(12).collect();
        let _ = write!(text, " stack: {}", frames.join(" < "));
    }
    text
}

/// Where the first thread of `pid` stands, and those of the others that run or wait for a device.
#[must_use]
pub fn threads(pid: i32) -> String {
    let mut text = place(&format!("/proc/{pid}"));
    let mut named = 0;
    let tasks = fs::read_dir(format!("/proc/{pid}/task"));
    for task in tasks.into_iter().flatten().flatten() {
        let dir = task.path().to_string_lossy().into_owned();
        let busy = matches!(state_in(&read(&format!("{dir}/stat"))), Some('D' | 'R'));
        if !busy || task.file_name().to_string_lossy() == pid.to_string() {
            continue;
        }
        named += 1;
        if named <= MAX_THREADS {
            let name = read(&format!("{dir}/comm"));
            let _ = write!(text, "; {} {}", name.trim(), place(&dir));
        }
    }
    text
}

/// How busy the computer is.
#[must_use]
pub fn load() -> String {
    let first = |path: &str| read(path).lines().next().unwrap_or_default().to_owned();
    let load = first("/proc/loadavg");
    let load: Vec<&str> = load.split_whitespace().take(3).collect();
    format!(
        "load {}, memory pressure {}",
        load.join(" "),
        first("/proc/pressure/memory")
    )
}

/// Bytes sent on a Unix socket that the other side has not read. `None` when the kernel does not
/// say.
#[must_use]
pub fn unread(fd: RawFd) -> Option<usize> {
    let mut size: libc::c_int = 0;
    // SAFETY: TIOCOUTQ writes one int.
    let rc = unsafe { libc::ioctl(fd, libc::TIOCOUTQ, &raw mut size) };
    (rc == 0).then(|| usize::try_from(size).unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};
    use std::os::fd::AsRawFd as _;
    use std::os::unix::net::UnixStream;

    #[test]
    fn the_state_is_read_past_a_strange_name() {
        assert_eq!(state_in("42 (a) R 1) S 1 2 3"), Some('S'));
        assert_eq!(state_in("42 (a"), None);
        assert!(state(std::process::id() as i32).is_some());
        assert_eq!(state(-5), None);
    }

    #[test]
    fn a_process_that_ends_is_seen() {
        assert!(!is_ending(std::process::id() as i32));
        assert!(is_ending(-5));
        assert!(is_ending_in("42 (a) R 1) S 1 2 3 0 -1 4194308 9"));
        assert!(!is_ending_in("42 (a) R 1) S 1 2 3 0 -1 4194304 9"));
    }

    #[test]
    fn a_wait_for_the_card_is_the_kernels_and_an_idle_loop_is_not() {
        assert!(is_held('D', "0"));
        assert!(is_held('S', "xe_validation_lock"));
        assert!(is_held('S', "dma_fence_default_wait"));
        assert!(!is_held('S', "do_epoll_wait"));
        assert!(!is_held('S', "futex_do_wait"));
        assert!(!is_held('R', "0"));
        assert!(!is_held('T', "do_signal_stop"));
    }

    #[test]
    fn memory_is_read_by_name() {
        let status = "VmRSS:\t    120 kB\nVmSwap:\t      7 kB\n";
        assert_eq!((kb(status, "VmRSS"), kb(status, "VmSwap")), (120, 7));
        assert_eq!(kb(status, "VmLck"), 0);
    }

    #[test]
    fn it_tells_whether_a_message_was_read() {
        let (mut ours, mut theirs) = UnixStream::pair().unwrap();
        ours.write_all(b"are you there").unwrap();
        assert!(unread(ours.as_raw_fd()).unwrap() > 0);
        theirs.read_exact(&mut [0; 13]).unwrap();
        assert_eq!(unread(ours.as_raw_fd()), Some(0));
    }

    #[test]
    fn a_process_that_is_gone_is_no_error() {
        assert_eq!(threads(-5), "gone");
        assert!(threads(std::process::id() as i32).len() > 1);
        assert!(load().starts_with("load "));
    }
}
