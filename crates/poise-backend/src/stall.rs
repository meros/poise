//! What a slow frame waited for, as far as the kernel can say it afterwards.
//!
//! A frame takes one reading when it starts, which is one system call of well under a
//! microsecond. All the rest is read only for a frame that was slow.

use std::time::Duration;

/// What the calling thread has used so far.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ThreadUse {
    /// Page faults that had to read from disk or swap. What the GPU driver brings back for a
    /// submit is not among them: that shows as waiting, and in `memory_pressure`.
    pub major_faults: i64,
    pub cpu: Duration,
}

impl ThreadUse {
    pub(crate) fn now() -> Self {
        let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
        // SAFETY: `usage` is a valid place for one `rusage`, and zeroes are a valid one.
        let usage = unsafe {
            libc::getrusage(libc::RUSAGE_THREAD, usage.as_mut_ptr());
            usage.assume_init()
        };
        let time = |t: libc::timeval| {
            Duration::from_secs(t.tv_sec.unsigned_abs())
                + Duration::from_micros(t.tv_usec.unsigned_abs())
        };
        Self {
            major_faults: usage.ru_majflt,
            cpu: time(usage.ru_utime) + time(usage.ru_stime),
        }
    }

    /// What the thread has used since this reading.
    pub(crate) fn since(self) -> Self {
        let now = Self::now();
        Self {
            major_faults: now.major_faults - self.major_faults,
            cpu: now.cpu.saturating_sub(self.cpu),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waiting_costs_the_thread_no_time() {
        let start = ThreadUse::now();
        std::thread::sleep(Duration::from_millis(30));
        let waited = start.since();
        assert!(waited.cpu < Duration::from_millis(20), "{waited:?}");
        assert!(waited.major_faults >= 0);
    }
}
