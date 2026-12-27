//! Looks at the drawing thread while the kernel holds it.
//!
//! Afterwards nobody can say what a frame waited for. So a thread of its own waits on a timer that
//! each frame sets when it starts and stops when it ends (two system calls). Only a frame that takes
//! longer than [`LATE`] wakes it. Then it notes, until the frame ends, which system call the drawing
//! thread is in and which function of the kernel it sleeps in; and after [`LOOK_AROUND`], once, which
//! threads of the user's other programs wait in the graphics driver too, or wait for a processor.
//! The kernel leaves its lock functions out, so a wait for a lock shows as the function that wants
//! the lock. Everything is read from `/proc` without rights beyond the user's own.

use std::fmt::Write as _;
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tracing::warn;

/// A frame that takes this long is looked at.
const LATE: Duration = Duration::from_millis(200);
/// Between two looks at the drawing thread.
const EVERY: Duration = Duration::from_millis(20);
/// How long a frame has been held when the other programs are looked at.
const LOOK_AROUND: Duration = Duration::from_millis(600);
/// At most one report in this time, but always one for a wait of [`LONG`].
const REPORT_INTERVAL: Duration = Duration::from_secs(10);
const LONG: Duration = Duration::from_secs(1);
/// Threads of other programs that are named at most.
const MAX_OTHERS: usize = 12;

struct Shared {
    timer: OwnedFd,
    /// Odd while a frame is being drawn.
    frame: AtomicU64,
    ends: AtomicBool,
}

impl Shared {
    fn set(&self, after: Duration) {
        let spec = libc::itimerspec {
            it_interval: libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
            it_value: libc::timespec {
                tv_sec: after.as_secs() as libc::time_t,
                tv_nsec: after.subsec_nanos() as libc::c_long,
            },
        };
        // SAFETY: the timer is open and `spec` is valid; the old value is not asked for.
        unsafe {
            libc::timerfd_settime(
                self.timer.as_raw_fd(),
                0,
                &raw const spec,
                std::ptr::null_mut(),
            )
        };
    }

    /// Sleeps until the timer has run out. `false` when it cannot.
    fn sleep(&self) -> bool {
        let mut count = 0u64;
        loop {
            // SAFETY: a timer gives 8 bytes, which fit.
            let n = unsafe { libc::read(self.timer.as_raw_fd(), (&raw mut count).cast(), 8) };
            if n == 8 {
                return true;
            }
            if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                return false;
            }
        }
    }
}

/// Watches the thread that made it.
pub(crate) struct StallWatch(Arc<Shared>);

impl StallWatch {
    /// `None` when the kernel gives no timer or thread; frames are then drawn unwatched.
    pub(crate) fn start() -> Option<Self> {
        Self::start_with(Report::log)
    }

    fn start_with(tell: impl FnMut(Report) + Send + 'static) -> Option<Self> {
        // SAFETY: no pointers; a valid fd is ours.
        let timer = unsafe {
            let fd = libc::timerfd_create(libc::CLOCK_MONOTONIC, libc::TFD_CLOEXEC);
            (fd >= 0).then(|| OwnedFd::from_raw_fd(fd))
        }?;
        // SAFETY: always succeeds.
        let thread = unsafe { libc::gettid() };
        let shared = Arc::new(Shared {
            timer,
            frame: AtomicU64::new(0),
            ends: AtomicBool::new(false),
        });
        let watched = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("poise-stall".into())
            .spawn(move || watch(&watched, thread, tell))
            .ok()?;
        Some(Self(shared))
    }

    /// A frame starts. It ends when what this returns is dropped.
    pub(crate) fn frame(&self) -> WatchedFrame {
        self.0.frame.fetch_or(1, Ordering::Release);
        self.0.set(LATE);
        WatchedFrame(Arc::clone(&self.0))
    }
}

pub(crate) struct WatchedFrame(Arc<Shared>);

impl Drop for WatchedFrame {
    fn drop(&mut self) {
        let frame = self.0.frame.load(Ordering::Relaxed);
        self.0.frame.store((frame | 1) + 1, Ordering::Release);
        self.0.set(Duration::ZERO);
    }
}

impl Drop for StallWatch {
    fn drop(&mut self) {
        self.0.ends.store(true, Ordering::Release);
        self.0.set(Duration::from_nanos(1));
    }
}

/// What held one frame.
struct Report {
    held: Duration,
    /// How long the thread was ready to run but had no processor, from [`LATE`] on.
    cpu_queue: Duration,
    waits: String,
    others: Option<String>,
}

impl Report {
    #[allow(clippy::needless_pass_by_value)]
    fn log(self) {
        warn!(
            held_ms = self.held.as_millis() as u64,
            cpu_queue_ms = self.cpu_queue.as_millis() as u64,
            waits = %self.waits,
            others = self.others.as_deref().unwrap_or("not looked at"),
            "what held a slow frame"
        );
    }
}

fn watch(shared: &Shared, thread: i32, mut tell: impl FnMut(Report)) {
    let mut reported: Option<Instant> = None;
    while shared.sleep() && !shared.ends.load(Ordering::Acquire) {
        let frame = shared.frame.load(Ordering::Acquire);
        if frame % 2 == 0 {
            continue;
        }
        let started = Instant::now();
        let held = || started.elapsed() + LATE;
        let queued = cpu_queue(thread);
        let mut waits = Waits::default();
        let mut others = None;
        while shared.frame.load(Ordering::Acquire) == frame && !shared.ends.load(Ordering::Acquire)
        {
            waits.add(place(thread));
            if others.is_none() && held() >= LOOK_AROUND {
                others = Some(look_around());
            }
            std::thread::sleep(EVERY);
        }
        let held = held();
        if held < LONG && reported.is_some_and(|t| t.elapsed() < REPORT_INTERVAL) {
            continue;
        }
        reported = Some(Instant::now());
        tell(Report {
            held,
            cpu_queue: cpu_queue(thread).saturating_sub(queued),
            waits: waits.text(),
            others,
        });
    }
}

/// How often the thread was seen at each place.
#[derive(Default)]
struct Waits(Vec<(String, u32)>);

impl Waits {
    fn add(&mut self, place: String) {
        match self.0.iter_mut().find(|(p, _)| *p == place) {
            Some((_, n)) => *n += 1,
            None => self.0.push((place, 1)),
        }
    }

    /// The most frequent first.
    fn text(&self) -> String {
        let mut all: Vec<_> = self.0.iter().collect();
        all.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
        let all: Vec<_> = all
            .iter()
            .take(6)
            .map(|(place, n)| format!("{place} x{n}"))
            .collect();
        all.join(", ")
    }
}

/// Where a thread of ours is: its system call and the kernel's function it sleeps in.
fn place(thread: i32) -> String {
    let read = |name| fs::read_to_string(format!("/proc/self/task/{thread}/{name}"));
    let call = read("syscall").unwrap_or_default();
    match sleeps_in(&read("wchan").unwrap_or_default()) {
        Some(function) => format!("{} in {function}", call_name(&call)),
        None => call_name(&call),
    }
}

/// `/proc/PID/wchan`: `0` for a thread that does not sleep, or that we may not look at.
fn sleeps_in(wchan: &str) -> Option<&str> {
    let name = wchan.trim();
    (!name.is_empty() && name != "0").then_some(name)
}

/// The text of `/proc/PID/syscall` for people: the number and arguments, or `running`.
fn call_name(text: &str) -> String {
    let mut words = text.split_whitespace();
    let Some(first) = words.next() else {
        return "unknown".into();
    };
    let Ok(number) = first.parse::<i64>() else {
        return first.into();
    };
    let argument = |words: &mut std::str::SplitWhitespace<'_>, n| {
        let word = words.nth(n)?;
        u64::from_str_radix(word.trim_start_matches("0x"), 16).ok()
    };
    match number {
        // Outside a system call: a page fault.
        -1 => "no call".into(),
        n if n == libc::SYS_ioctl => match argument(&mut words, 1) {
            // `_IOC`: the driver's letter in bits 8 to 15, the request in 0 to 7.
            Some(request) => format!(
                "ioctl {}:{:#04x}",
                char::from((request >> 8) as u8).escape_default(),
                request & 0xff
            ),
            None => "ioctl".into(),
        },
        n if n == libc::SYS_futex => "futex".into(),
        n if n == libc::SYS_mmap => "mmap".into(),
        n if n == libc::SYS_munmap => "munmap".into(),
        n if n == libc::SYS_close => "close".into(),
        n if n == libc::SYS_ppoll => "ppoll".into(),
        n => format!("call {n}"),
    }
}

/// How long the thread was ready but had no processor, since it started.
fn cpu_queue(thread: i32) -> Duration {
    fs::read_to_string(format!("/proc/self/task/{thread}/schedstat"))
        .ok()
        .and_then(|text| text.split_whitespace().nth(1)?.parse().ok())
        .map_or(Duration::ZERO, Duration::from_nanos)
}

/// Whether a thread that sleeps in `function` waits for the graphics driver or what it needs.
fn is_graphics_wait(function: &str) -> bool {
    [
        "xe_",
        "i915",
        "amdgpu",
        "nouveau",
        "nvkm",
        "drm",
        "dma_fence",
        "dma_resv",
        "dma_buf",
        "ttm_",
        "shmem",
        "shrink",
        "reclaim",
    ]
    .iter()
    .any(|part| function.contains(part))
}

/// The state, nice value and scheduling policy in the text of `/proc/PID/stat`.
fn state_of(stat: &str) -> Option<(char, i32, u32)> {
    // The name is in brackets and may hold anything.
    let mut fields = stat.rsplit_once(')')?.1.split_whitespace();
    let state = fields.next()?.chars().next()?;
    let nice = fields.nth(15)?.parse().ok()?;
    let policy = fields.nth(21)?.parse().ok()?;
    Some((state, nice, policy))
}

/// Threads of other programs that wait in the graphics driver or the disk, and those of low priority
/// that are ready to run: one of them may hold the lock that the frame waits for.
fn look_around() -> String {
    let own = std::process::id().to_string();
    let mut found = String::new();
    let mut count = 0;
    let programs = fs::read_dir("/proc").into_iter().flatten().flatten();
    for program in programs {
        let id = program.file_name();
        let id = id.to_string_lossy();
        if !id.bytes().all(|b| b.is_ascii_digit()) || *id == own {
            continue;
        }
        let tasks = fs::read_dir(program.path().join("task"));
        for task in tasks.into_iter().flatten().flatten() {
            let read = |name| fs::read_to_string(task.path().join(name)).unwrap_or_default();
            let wchan = read("wchan");
            let function = sleeps_in(&wchan);
            // Most threads sleep elsewhere, and are done with after one read.
            if function.is_some_and(|f| !is_graphics_wait(f)) {
                continue;
            }
            let Some((state, nice, policy)) = state_of(&read("stat")) else {
                continue;
            };
            let low = nice > 0 || policy == libc::SCHED_IDLE as u32;
            if function.is_none() && !(state == 'D' || state == 'R' && low) {
                continue;
            }
            count += 1;
            if count > MAX_OTHERS {
                continue;
            }
            let _ = write!(
                found,
                "{}{}[{id}] {state} nice {nice} policy {policy} in {}",
                if found.is_empty() { "" } else { ", " },
                read("comm").trim(),
                function.unwrap_or("-"),
            );
        }
    }
    match count {
        0 => "none".into(),
        n if n > MAX_OTHERS => format!("{found}, and {} more", n - MAX_OTHERS),
        _ => found,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_system_call_is_named() {
        let ioctl = libc::SYS_ioctl;
        // DRM_IOCTL_XE_EXEC: `_IOW('d', 0x49, 56 bytes)`.
        let text = format!("{ioctl} 0x14 0x40386449 0x7ffd 0x0 0x0 0x0 0x7ffd 0x7f41\n");
        assert_eq!(call_name(&text), "ioctl d:0x49");
        assert_eq!(call_name("running\n"), "running");
        assert_eq!(call_name("-1 0x7ffd 0x7f41\n"), "no call");
        assert_eq!(call_name("99999 0x0\n"), "call 99999");
        assert_eq!(call_name(""), "unknown");
    }

    #[test]
    fn a_thread_is_read_past_a_strange_name() {
        let own = fs::read_to_string("/proc/thread-self/stat").unwrap();
        let (state, nice, _) = state_of(&own).unwrap();
        assert_eq!(state, 'R');
        assert!((-20..20).contains(&nice));
        let fields = "S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 20 19 1 0 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 0 3 0";
        let stat = format!("42 (a) R 1) {fields}");
        assert_eq!(state_of(&stat), Some(('S', 19, 3)));
        assert_eq!(state_of("42 (a"), None);
    }

    #[test]
    fn waits_are_counted_the_longest_first() {
        let mut waits = Waits::default();
        for place in ["a", "b", "b"] {
            waits.add(place.into());
        }
        assert_eq!(waits.text(), "b x2, a x1");
    }

    #[test]
    fn a_sleeping_thread_is_seen_where_it_sleeps() {
        let (tell, thread) = std::sync::mpsc::channel();
        let (end, wait) = std::sync::mpsc::channel::<()>();
        let sleeper = std::thread::spawn(move || {
            // SAFETY: always succeeds.
            tell.send(unsafe { libc::gettid() }).unwrap();
            let _ = wait.recv();
        });
        let thread = thread.recv().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !place(thread).starts_with("futex") {
            assert!(Instant::now() < deadline, "{}", place(thread));
            std::thread::sleep(Duration::from_millis(5));
        }
        end.send(()).unwrap();
        sleeper.join().unwrap();
    }

    #[test]
    fn a_held_frame_is_reported_and_a_quick_one_is_not() {
        let (tell, reports) = std::sync::mpsc::channel();
        let watch = StallWatch::start_with(move |r| tell.send(r).unwrap()).unwrap();
        for _ in 0..20 {
            drop(watch.frame());
        }
        let frame = watch.frame();
        std::thread::sleep(LOOK_AROUND + Duration::from_millis(200));
        drop(frame);
        let report = reports.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(report.held >= LOOK_AROUND, "{:?}", report.held);
        assert!(report.waits.contains("nanosleep"), "{}", report.waits);
        assert!(report.others.is_some());
        assert!(reports.try_recv().is_err());
    }

    #[test]
    fn the_watcher_ends_with_its_owner() {
        let watch = StallWatch::start().unwrap();
        drop(watch.frame());
        assert_eq!(watch.0.frame.load(Ordering::Relaxed), 2);
        let shared = Arc::downgrade(&watch.0);
        drop(watch);
        let deadline = Instant::now() + Duration::from_secs(5);
        while shared.upgrade().is_some() {
            assert!(Instant::now() < deadline, "the thread did not end");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn only_waits_for_graphics_count() {
        assert!(is_graphics_wait("xe_validation_lock"));
        assert!(is_graphics_wait("dma_fence_default_wait"));
        assert!(!is_graphics_wait("futex_do_wait"));
        assert!(!is_graphics_wait("do_epoll_wait"));
    }
}
