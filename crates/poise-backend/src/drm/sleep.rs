//! Notices that the computer slept.
//!
//! libseat does not pause the session for a sleep, and the lid or a key may light a screen before
//! any message about the sleep could arrive. The kernel's clocks tell at once: `CLOCK_BOOTTIME`
//! goes on during a sleep, `CLOCK_MONOTONIC` does not.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::Duration;

use calloop::generic::Generic;
use calloop::{Interest, LoopHandle, Mode, PostAction};
use tracing::warn;

use crate::state::PoiseState;

/// Less than this between the clocks is not taken for a sleep.
const SHORTEST: Duration = Duration::from_millis(10);

/// `CLOCK_BOOTTIME`, with `CLOCK_MONOTONIC` read before and after it: the thread may lose the
/// processor in between, and that is no sleep.
#[derive(Debug, Clone, Copy)]
struct Clocks {
    before: Duration,
    boot: Duration,
    after: Duration,
}

impl Clocks {
    fn read() -> Self {
        Self {
            before: clock(libc::CLOCK_MONOTONIC),
            boot: clock(libc::CLOCK_BOOTTIME),
            after: clock(libc::CLOCK_MONOTONIC),
        }
    }

    /// The time slept since the computer started is at least the first and at most the second.
    const fn slept(self) -> (Duration, Duration) {
        (
            self.boot.saturating_sub(self.after),
            self.boot.saturating_sub(self.before),
        )
    }
}

fn clock(id: libc::clockid_t) -> Duration {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is valid, and both clocks exist on every Linux that Poise runs on.
    unsafe { libc::clock_gettime(id, &raw mut ts) };
    Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32)
}

#[derive(Debug)]
pub(super) struct SleepWatch {
    /// The most the computer can have slept when last asked.
    known: Duration,
}

impl SleepWatch {
    pub(super) fn new() -> Self {
        Self {
            known: Clocks::read().slept().1,
        }
    }

    /// How long the computer slept since this was last asked, if it did.
    pub(super) fn slept(&mut self) -> Option<Duration> {
        self.step(Clocks::read())
    }

    fn step(&mut self, now: Clocks) -> Option<Duration> {
        let (least, most) = now.slept();
        let slept = least.saturating_sub(self.known);
        if slept < SHORTEST {
            self.known = self.known.min(most);
            return None;
        }
        self.known = most;
        Some(slept)
    }
}

/// Have the loop wake up after a sleep, also when nothing else happens. The kernel cancels such a
/// timer when the wall clock is set, which it does on every resume.
pub(super) fn wake_after_sleep(loop_handle: &LoopHandle<'static, PoiseState>) {
    let added = timer().map_err(|e| e.to_string()).and_then(|timer| {
        loop_handle
            .insert_source(
                Generic::new(timer, Interest::READ, Mode::Level),
                |_, timer, _| {
                    let mut count = 0u64;
                    // SAFETY: a timer gives 8 bytes, which fit. A cancelled one gives an error,
                    // and is armed as before.
                    unsafe { libc::read(timer.as_raw_fd(), (&raw mut count).cast(), 8) };
                    Ok(PostAction::Continue)
                },
            )
            .map_err(|e| e.error.to_string())
    });
    if let Err(err) = added {
        warn!("no timer to wake up after a sleep: {err}");
    }
}

fn timer() -> io::Result<OwnedFd> {
    // SAFETY: no pointers; a valid fd is ours.
    let timer = unsafe {
        let fd = libc::timerfd_create(libc::CLOCK_REALTIME, libc::TFD_CLOEXEC | libc::TFD_NONBLOCK);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        OwnedFd::from_raw_fd(fd)
    };
    let never = libc::itimerspec {
        it_interval: libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        },
        it_value: libc::timespec {
            tv_sec: libc::time_t::from(i32::MAX),
            tv_nsec: 0,
        },
    };
    // SAFETY: the timer is open and `never` is valid; the old value is not asked for.
    let set = unsafe {
        libc::timerfd_settime(
            timer.as_raw_fd(),
            libc::TFD_TIMER_ABSTIME | libc::TFD_TIMER_CANCEL_ON_SET,
            &raw const never,
            std::ptr::null_mut(),
        )
    };
    if set < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(timer)
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn at(before: u64, boot: u64, after: u64) -> Clocks {
        Clocks {
            before: Duration::from_millis(before),
            boot: Duration::from_millis(boot),
            after: Duration::from_millis(after),
        }
    }

    #[test]
    fn a_sleep_is_told_once() {
        let mut watch = SleepWatch {
            known: Duration::from_millis(5000),
        };
        assert_eq!(watch.step(at(1000, 6000, 1000)), None);
        assert_eq!(
            watch.step(at(1100, 26_100, 1100)),
            Some(Duration::from_millis(20_000))
        );
        assert_eq!(watch.step(at(1200, 26_200, 1200)), None);
    }

    #[test]
    fn a_thread_that_waited_for_the_processor_did_not_sleep() {
        let mut watch = SleepWatch {
            known: Duration::ZERO,
        };
        // Between the first two clocks, and between the last two.
        assert_eq!(watch.step(at(1000, 1900, 1900)), None);
        assert_eq!(watch.step(at(2000, 2000, 2900)), None);
        // Neither hides the sleep after it.
        assert_eq!(
            watch.step(at(3000, 3500, 3000)),
            Some(Duration::from_millis(500))
        );
    }

    #[test]
    fn the_real_clocks_run_together() {
        let mut watch = SleepWatch::new();
        assert_eq!(watch.slept(), None);
        assert!(timer().is_ok());
    }
}
