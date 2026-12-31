//! Taking over the screens from the last Poise under `poise-host`, without a black moment.

use std::collections::HashSet;
use std::path::Path;

use poise_buffer::CardFile;
use smithay::reexports::drm::control::Device as ControlDevice;
use tracing::{debug, info, warn};

use super::DrmRuntime;

/// What a Poise after the first under `poise-host` keeps from the last one.
#[derive(Debug, Default)]
pub(super) struct Takeover {
    /// Outputs that were powered off, by connector name: they stay off.
    pub(super) outputs_off: HashSet<String>,
}

/// `DRM_IOCTL_MODE_CLOSEFB` (Linux 6.8): take a framebuffer off this file without taking it off
/// the screen; the kernel frees it once no plane shows it.
const DRM_IOCTL_MODE_CLOSEFB: u64 = 0xC008_64D0;

/// Read and drop every DRM event waiting on `fd` now.
pub(super) fn drain_kms_events(fd: &CardFile) -> usize {
    use std::os::fd::{AsFd, AsRawFd};
    let mut count = 0;
    loop {
        let mut poll = [libc::pollfd {
            fd: fd.as_fd().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        }];
        // SAFETY: one valid pollfd, no wait.
        if unsafe { libc::poll(poll.as_mut_ptr(), 1, 0) } <= 0 {
            return count;
        }
        match fd.receive_events() {
            Ok(events) => count += events.count(),
            Err(_) => return count,
        }
    }
}

/// Take the last Poise's framebuffers off the shared KMS file. A shown one stays on the screen
/// until this Poise's first flip replaces it (`CLOSEFB`); a kernel without `CLOSEFB` removes them,
/// which takes them off the screen at once.
pub(super) fn release_foreign_framebuffers(fd: &CardFile, path: &Path) {
    use std::os::fd::{AsFd, AsRawFd};
    #[repr(C)]
    struct CloseFb {
        fb_id: u32,
        pad: u32,
    }
    let fbs = match fd.resource_handles() {
        Ok(r) => r.framebuffers().to_vec(),
        Err(err) => {
            warn!(path = %path.display(), "cannot list the last Poise's framebuffers: {err}");
            return;
        }
    };
    if fbs.is_empty() {
        return;
    }
    let (mut closed, mut removed) = (0, 0);
    for fb in &fbs {
        let mut arg = CloseFb {
            fb_id: u32::from(*fb),
            pad: 0,
        };
        // SAFETY: a valid DRM fd and a `struct drm_mode_closefb` that outlives the call.
        let ret = unsafe {
            libc::ioctl(
                fd.as_fd().as_raw_fd(),
                DRM_IOCTL_MODE_CLOSEFB as _,
                &mut arg as *mut CloseFb,
            )
        };
        if ret == 0 {
            closed += 1;
            continue;
        }
        let err = std::io::Error::last_os_error();
        match fd.destroy_framebuffer(*fb) {
            Ok(()) => removed += 1,
            Err(rm) => debug!(
                fb = arg.fb_id,
                "framebuffer neither closed ({err}) nor removed: {rm}"
            ),
        }
    }
    if removed > 0 {
        warn!(
            path = %path.display(),
            closed,
            removed,
            "the kernel has no CLOSEFB: the last Poise's frame left the screen before this Poise's first"
        );
    } else {
        info!(path = %path.display(), closed, "took the last Poise's framebuffers off the shared file");
    }
}

impl DrmRuntime {
    /// After a takeover: switch off every CRTC still lit with the last Poise's frame that this
    /// Poise does not drive (a screen it leaves off, one it could not enable, a new config). Its
    /// frame would stay there with no end, also under a lock.
    pub(super) fn release_unused_crtcs(&mut self, dev_id: libc::dev_t) {
        let Some(gpu) = self.gpus.get_mut(&dev_id) else {
            return;
        };
        let driven: Vec<_> = gpu.outputs.keys().copied().collect();
        let screens = gpu.card.screens().filter(|c| !driven.contains(c));
        let crtcs = screens.filter(|c| gpu.card.is_lit(*c)).count();
        match gpu.card.clear_unknown(&driven) {
            Ok(()) if crtcs == 0 => {}
            Ok(()) => info!(
                crtcs,
                "switched off screens the last Poise lit and this one does not drive"
            ),
            Err(err) => warn!("cannot switch off the screens this Poise does not drive: {err}"),
        }
    }
}
