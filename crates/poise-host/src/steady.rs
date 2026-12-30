//! What keeps the host quick on a busy computer: it goes before ordinary programs for the
//! processor, and its memory does not go to swap. Every app talks through this one process.
//!
//! Neither may turn into a danger of its own. A loop that never ends would hold a processor at
//! real-time priority, so the kernel tells the host after [`BUSY_LIMIT`] without a pause, and it
//! goes back to ordinary priority for a while. And only memory that is in use is locked, never
//! what comes later (`MCL_FUTURE`): past the user's limit that makes allocations fail.

use std::fs;
use std::io;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::logger::log;
use crate::sys;

/// So long may the host work without sleeping once at real-time priority.
const BUSY_LIMIT: Duration = Duration::from_millis(500);
/// So long it is an ordinary program after that.
pub const STEP_BACK: Duration = Duration::from_secs(10);
/// How often to look for memory that is new since the last lock.
const LOOK_AGAIN: Duration = Duration::from_secs(60);

static STEPPED_BACK: AtomicBool = AtomicBool::new(false);
static OLD_BUSY_LIMIT: OnceLock<libc::rlimit> = OnceLock::new();

/// The lowest real-time priority for the calling thread, as Poise's drawing thread has. Programs
/// and threads that it starts are ordinary.
///
/// # Errors
/// The user's limit for `rtprio` is 0.
pub fn go_first() -> io::Result<()> {
    // SAFETY: plain values, `param` lives through the call, and 0 names the calling thread.
    let result = unsafe {
        let param = libc::sched_param {
            sched_priority: libc::sched_get_priority_min(libc::SCHED_RR),
        };
        let policy = libc::SCHED_RR | libc::SCHED_RESET_ON_FORK;
        libc::sched_setscheduler(0, policy, &raw const param)
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// SIGXCPU: the kernel sends it to the thread that did not sleep for [`BUSY_LIMIT`].
extern "C" fn step_back(_: libc::c_int) {
    // SAFETY: one system call with plain values, which a signal handler may make. It must leave
    // `errno` as it was.
    unsafe {
        let errno = libc::__errno_location();
        let was = *errno;
        let param = libc::sched_param { sched_priority: 0 };
        libc::sched_setscheduler(0, libc::SCHED_OTHER, &raw const param);
        *errno = was;
    }
    STEPPED_BACK.store(true, Ordering::Release);
}

fn limit_busy() {
    // SAFETY: valid pointers to local structs; the handler only does what a handler may.
    unsafe {
        let mut old = libc::rlimit {
            rlim_cur: libc::RLIM_INFINITY,
            rlim_max: libc::RLIM_INFINITY,
        };
        libc::getrlimit(libc::RLIMIT_RTTIME, &raw mut old);
        let old = OLD_BUSY_LIMIT.get_or_init(|| old);
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = step_back as extern "C" fn(libc::c_int) as libc::sighandler_t;
        action.sa_flags = libc::SA_RESTART;
        libc::sigaction(libc::SIGXCPU, &raw const action, std::ptr::null_mut());
        // The hard limit stays: at that one the kernel kills.
        let new = libc::rlimit {
            rlim_cur: (BUSY_LIMIT.as_micros() as libc::rlim_t).min(old.rlim_max),
            rlim_max: old.rlim_max,
        };
        libc::setrlimit(libc::RLIMIT_RTTIME, &raw const new);
    }
}

/// The limit that programs the host starts must get back: they do not have the handler, and the
/// signal would end them. Async-signal-safe when the value was read before the fork.
#[must_use]
pub fn busy_limit_of_children() -> Option<libc::rlimit> {
    OLD_BUSY_LIMIT.get().copied()
}

/// Real-time priority with the limit on it, for the thread that runs the host.
pub fn begin() {
    limit_busy();
    match go_first() {
        Ok(()) => log("running with real-time priority"),
        Err(e) => log(&format!(
            "running with ordinary priority, apps may wait while the computer is busy: {e}"
        )),
    }
}

/// Whether the watchdog took the priority away since the last call.
#[must_use]
pub fn stepped_back() -> bool {
    STEPPED_BACK.swap(false, Ordering::AcqRel)
}

/// Real-time priority again, some time after [`stepped_back`].
pub fn go_on() {
    // The kernel raised the limit by a second when it told.
    limit_busy();
    let _ = go_first();
}

/// A part of `/proc/self/maps`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Region {
    from: usize,
    to: usize,
    /// Its own data goes before code, and code before the rest: that is the order in which a
    /// limit that is too small is used up.
    rank: u8,
}

fn regions(maps: &str) -> Vec<Region> {
    let mut found: Vec<Region> = maps
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let (from, to) = words.next()?.split_once('-')?;
            let rights = words.next()?;
            let name = words.nth(3).unwrap_or_default();
            // The kernel's own pages cannot be locked.
            if !rights.starts_with('r') || name.starts_with("[v") {
                return None;
            }
            Some(Region {
                from: usize::from_str_radix(from, 16).ok()?,
                to: usize::from_str_radix(to, 16).ok()?,
                rank: match rights.as_bytes() {
                    [_, b'w', ..] => 0,
                    [_, _, b'x', ..] => 1,
                    _ => 2,
                },
            })
        })
        .collect();
    found.sort_by_key(|r| r.rank);
    found
}

/// What of `regions` fits into `limit` bytes, the last one in part.
fn within(regions: &[Region], limit: usize) -> Vec<Region> {
    let mut left = limit & !4095;
    regions
        .iter()
        .map_while(|r| {
            let size = (r.to - r.from).min(left);
            left -= size;
            (size > 0).then_some(Region {
                to: r.from + size,
                ..*r
            })
        })
        .collect()
}

/// Bring the host's memory in and keep it there, as far as the user's limit goes. Returns the
/// locked and the whole size in bytes.
fn lock_memory(ranks: std::ops::RangeInclusive<u8>) -> (usize, usize) {
    let mut all = regions(&fs::read_to_string("/proc/self/maps").unwrap_or_default());
    all.retain(|r| ranks.contains(&r.rank));
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: a valid pointer to a local struct.
    unsafe { libc::getrlimit(libc::RLIMIT_MEMLOCK, &raw mut limit) };
    let limit = usize::try_from(limit.rlim_cur).unwrap_or(usize::MAX);
    for r in &all {
        // SAFETY: reads pages in and changes nothing; a range that is gone by now is an error.
        unsafe {
            libc::madvise(
                r.from as *mut libc::c_void,
                r.to - r.from,
                libc::MADV_POPULATE_READ,
            )
        };
    }
    let mut locked = 0;
    for r in within(&all, limit) {
        let size = r.to - r.from;
        // SAFETY: as above.
        if unsafe { libc::mlock(r.from as *const libc::c_void, size) } == 0 {
            locked += size;
        }
    }
    (locked, all.iter().map(|r| r.to - r.from).sum())
}

/// Lock the memory that is there now, and on a thread of its own what is added later.
pub fn hold_memory() {
    let (locked, all) = lock_memory(0..=2);
    log(&format!(
        "{} of {} kB of memory stay out of swap",
        locked / 1024,
        all / 1024
    ));
    let again = move || {
        let mut had = 0;
        loop {
            std::thread::sleep(LOOK_AGAIN);
            let maps = fs::read_to_string("/proc/self/maps").unwrap_or_default();
            let has: usize = regions(&maps)
                .iter()
                .filter(|r| r.rank == 0)
                .map(|r| r.to - r.from)
                .sum();
            if std::mem::replace(&mut had, has) != has {
                let _ = lock_memory(0..=0);
            }
        }
    };
    if let Err(e) = sys::thread("host-memory", again) {
        log(&format!("new memory may go to swap: {e}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    const MAPS: &str = "\
5000-7000 r--p 00000000 103:02 12 /bin/poise-host
7000-9000 r-xp 00002000 103:02 12 /bin/poise-host
9000-a000 rw-p 00004000 103:02 12 /bin/poise-host
b000-d000 rw-p 00000000 00:00 0 [heap]
d000-e000 ---p 00000000 00:00 0
e000-f000 r--p 00000000 00:00 0 [vvar]
f000-10000 r-xp 00000000 00:00 0 [vdso]
";

    #[test]
    fn its_own_data_is_locked_before_code() {
        let all = regions(MAPS);
        let starts: Vec<usize> = all.iter().map(|r| r.from).collect();
        assert_eq!(starts, [0x9000, 0xb000, 0x7000, 0x5000]);
        let some: Vec<(usize, usize)> = within(&all, 0x4fff)
            .iter()
            .map(|r| (r.from, r.to))
            .collect();
        assert_eq!(some, [(0x9000, 0xa000), (0xb000, 0xd000), (0x7000, 0x8000)]);
        assert!(within(&all, 0).is_empty());
        assert_eq!(within(&all, usize::MAX).len(), 4);
    }

    #[test]
    fn memory_is_locked_as_far_as_the_limit_goes() {
        let (locked, all) = lock_memory(0..=2);
        assert!(locked <= all);
        let status = fs::read_to_string("/proc/self/status").unwrap();
        let line = status.lines().find(|l| l.starts_with("VmLck:")).unwrap();
        let kb: usize = line.split_whitespace().nth(1).unwrap().parse().unwrap();
        assert!(locked == 0 || kb > 0, "{locked} locked, but {line}");
    }

    /// The test process as it would be without the watchdog could take a processor for ever.
    #[test]
    fn a_loop_without_end_loses_the_priority() {
        std::thread::spawn(|| {
            limit_busy();
            // SAFETY: asks for the calling thread's policy.
            let policy = || unsafe { libc::sched_getscheduler(0) } & !libc::SCHED_RESET_ON_FORK;
            if go_first().is_err() {
                eprintln!("no right to real-time priority here: nothing to test");
                return;
            }
            assert_eq!(policy(), libc::SCHED_RR);
            let began = Instant::now();
            while policy() == libc::SCHED_RR {
                assert!(began.elapsed() < Duration::from_secs(20), "still first");
            }
            assert!(began.elapsed() >= BUSY_LIMIT / 2);
            assert!(stepped_back());
            assert!(!stepped_back(), "told once");
            go_on();
            assert_eq!(policy(), libc::SCHED_RR);
        })
        .join()
        .unwrap();
    }
}
