//! When a `sync_file` fence signaled, on `CLOCK_MONOTONIC`: the time the GPU finished a frame.
//!
//! `SYNC_IOC_FILE_INFO` gives each fence of the file with its status and, once signaled, its
//! timestamp (`ktime_get`, the clock of DRM's vblank timestamps). The health counters judge a
//! missed flip from it: shown later than the first vblank after the frame was ready.

use std::os::fd::{AsRawFd, BorrowedFd};
use std::time::Duration;

#[repr(C)]
#[derive(Default)]
struct SyncFileInfo {
    name: [u8; 32],
    status: i32,
    flags: u32,
    num_fences: u32,
    pad: u32,
    sync_fence_info: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SyncFenceInfo {
    obj_name: [u8; 32],
    driver_name: [u8; 32],
    status: i32,
    flags: u32,
    timestamp_ns: u64,
}

/// `_IOWR('>', 4, struct sync_file_info)`.
const SYNC_IOC_FILE_INFO: libc::c_ulong = (3 << 30)
    | ((std::mem::size_of::<SyncFileInfo>() as libc::c_ulong) << 16)
    | ((b'>' as libc::c_ulong) << 8)
    | 4;

/// When every fence of `fd` had signaled (the latest of their timestamps), or `None` while one
/// is still pending, failed, or the file is not a `sync_file`.
#[must_use]
pub fn signaled_at(fd: BorrowedFd<'_>) -> Option<Duration> {
    let mut info = SyncFileInfo::default();
    // SAFETY: `info` is a valid `sync_file_info`; with `num_fences == 0` the kernel only fills in
    // the count and writes through no pointer.
    if unsafe { libc::ioctl(fd.as_raw_fd(), SYNC_IOC_FILE_INFO, &raw mut info) } != 0 {
        return None;
    }
    if info.status != 1 || info.num_fences == 0 || info.num_fences > 64 {
        return None;
    }
    let empty = SyncFenceInfo {
        obj_name: [0; 32],
        driver_name: [0; 32],
        status: 0,
        flags: 0,
        timestamp_ns: 0,
    };
    let mut fences = vec![empty; info.num_fences as usize];
    let mut info = SyncFileInfo {
        num_fences: info.num_fences,
        sync_fence_info: fences.as_mut_ptr() as u64,
        ..SyncFileInfo::default()
    };
    // SAFETY: `sync_fence_info` points at `num_fences` writable `sync_fence_info` entries, which
    // outlive the call.
    if unsafe { libc::ioctl(fd.as_raw_fd(), SYNC_IOC_FILE_INFO, &raw mut info) } != 0 {
        return None;
    }
    let count = (info.num_fences as usize).min(fences.len());
    let fences = &fences[..count];
    if fences.is_empty() || fences.iter().any(|f| f.status != 1) {
        return None;
    }
    fences
        .iter()
        .map(|f| Duration::from_nanos(f.timestamp_ns))
        .max()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ioctl_number_matches_the_kernel_header() {
        assert_eq!(std::mem::size_of::<SyncFileInfo>(), 56);
        assert_eq!(std::mem::size_of::<SyncFenceInfo>(), 80);
        assert_eq!(SYNC_IOC_FILE_INFO, 0xC038_3E04);
    }

    #[test]
    fn a_file_that_is_not_a_sync_file_has_no_time() {
        let file = tempfile::tempfile().expect("file");
        assert_eq!(signaled_at(std::os::fd::AsFd::as_fd(&file)), None);
    }
}
