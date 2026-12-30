//! When a graphics card is done with a piece of work, as a sync file: a descriptor that goes to
//! other programs, other cards and the screen.

use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::time::Duration;

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::Errno;
use rustix::ioctl;

/// Signals once, when the work is done. Whoever makes one flushes that work first, so that it is
/// done some day without more from us.
///
/// Where the answer to "when is it done" may be "it is", that is an `Option<Fence>`, and `None`
/// says so.
#[derive(Debug)]
pub struct Fence(OwnedFd);

impl From<OwnedFd> for Fence {
    /// `file` is a sync file. Any other that becomes readable once works too, but does not know
    /// [when](Fence::signaled_at).
    fn from(file: OwnedFd) -> Self {
        Self(file)
    }
}

impl From<Fence> for OwnedFd {
    fn from(fence: Fence) -> Self {
        fence.0
    }
}

impl AsFd for Fence {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl Fence {
    /// The same fence with a descriptor of its own.
    pub fn try_clone(&self) -> io::Result<Self> {
        self.0.try_clone().map(Self)
    }

    /// Whether the work is done, or has failed.
    #[must_use]
    pub fn is_signaled(&self) -> bool {
        self.poll(Some(&Timespec::default())).unwrap_or(false)
    }

    /// Waits until the work is done.
    pub fn wait(&self) -> io::Result<()> {
        self.poll(None).map(drop)
    }

    /// Waits until the work is done, at most for `limit`. `false` if it is not done then.
    pub fn wait_for(&self, limit: Duration) -> io::Result<bool> {
        self.poll(Some(&limit.try_into().map_err(io::Error::other)?))
    }

    fn poll(&self, limit: Option<&Timespec>) -> io::Result<bool> {
        loop {
            match poll(&mut [PollFd::new(&self.0, PollFlags::IN)], limit) {
                Err(Errno::INTR) => {}
                ready => return Ok(ready? > 0),
            }
        }
    }

    /// When the work was done, on `CLOCK_MONOTONIC` as the times of a screen's frames. `None` while
    /// it is not, and when it failed.
    #[must_use]
    pub fn signaled_at(&self) -> Option<Duration> {
        let mut parts = [Part::default(); MOST_PARTS];
        let mut info = FileInfo {
            num_fences: MOST_PARTS as u32,
            sync_fence_info: parts.as_mut_ptr() as u64,
            ..FileInfo::default()
        };
        // SAFETY: the kernel fills in `info`, which has the ioctl's layout, and at most
        // `num_fences` entries of `parts`, which outlives the call.
        unsafe { ioctl::ioctl(&self.0, ioctl::Updater::<FILE_INFO, _>::new(&mut info)) }.ok()?;
        let parts = &parts[..parts.len().min(info.num_fences as usize)];
        let done = info.status == DONE && parts.iter().all(|part| part.status == DONE);
        let last = parts.iter().map(|part| part.timestamp_ns).max();
        last.filter(|_| done).map(Duration::from_nanos)
    }
}

/// One file can stand for the work of several queues. More than these is an error.
const MOST_PARTS: usize = 64;

/// The kernel's `status` of what is done. 0 is not done, less is an error.
const DONE: i32 = 1;

/// `SYNC_IOC_FILE_INFO`
const FILE_INFO: ioctl::Opcode = ioctl::opcode::read_write::<FileInfo>(b'>', 4);

/// `struct sync_file_info`
#[repr(C)]
#[derive(Default)]
struct FileInfo {
    name: [u8; 32],
    status: i32,
    flags: u32,
    num_fences: u32,
    pad: u32,
    sync_fence_info: u64,
}

/// `struct sync_fence_info`
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Part {
    obj_name: [u8; 32],
    driver_name: [u8; 32],
    status: i32,
    flags: u32,
    timestamp_ns: u64,
}

#[cfg(test)]
mod tests {
    use std::io::{PipeWriter, Write as _, pipe};
    use std::time::Instant;

    use super::*;

    /// A fence that signals when the test writes.
    fn not_done() -> (Fence, PipeWriter) {
        let (read, write) = pipe().expect("a pipe");
        (Fence::from(OwnedFd::from(read)), write)
    }

    #[test]
    fn the_layouts_are_the_kernels() {
        assert_eq!(size_of::<FileInfo>(), 56);
        assert_eq!(size_of::<Part>(), 80);
        assert_eq!(FILE_INFO, 0xC038_3E04);
    }

    #[test]
    fn a_fence_and_its_clone_signal_when_the_work_is_done() {
        let (fence, mut work) = not_done();
        let clone = fence.try_clone().expect("a clone");
        let started = Instant::now();
        assert!(!fence.is_signaled() && !clone.is_signaled());
        assert!(!fence.wait_for(Duration::from_millis(5)).expect("a wait"));
        assert!(started.elapsed() >= Duration::from_millis(5));

        work.write_all(&[1]).expect("done");
        assert!(fence.is_signaled());
        assert!(fence.wait_for(Duration::from_secs(9)).expect("a wait"));
        clone.wait().expect("a wait");
    }

    #[test]
    fn a_file_that_is_no_sync_file_has_no_time() {
        let (fence, mut work) = not_done();
        work.write_all(&[1]).expect("done");
        assert_eq!(fence.signaled_at(), None);
    }
}
