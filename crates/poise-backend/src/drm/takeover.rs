//! Taking over the screens from the last Poise under `poise-host`, without a black moment.

use std::collections::HashSet;
use std::path::Path;

use poise_buffer::CardFile;
use smithay::backend::drm::DrmDevice;
use smithay::reexports::drm::control::{Device as ControlDevice, crtc};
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
    pub(super) fn release_unused_crtcs(&self, dev_id: libc::dev_t) {
        use smithay::reexports::drm::control::atomic::AtomicModeReq;
        use smithay::reexports::drm::control::{AtomicCommitFlags, property};
        let Some(gpu) = self.gpus.get(&dev_id) else {
            return;
        };
        let drm = &gpu.drm;
        fn prop<T: smithay::reexports::drm::control::ResourceHandle>(
            drm: &DrmDevice,
            handle: T,
            name: &str,
        ) -> Option<property::Handle> {
            let props = drm.get_properties(handle).ok()?;
            let (ids, _) = props.as_props_and_values();
            ids.iter().copied().find(|id| {
                drm.get_property(*id)
                    .is_ok_and(|info| info.name().to_bytes() == name.as_bytes())
            })
        }
        let Ok(res) = drm.resource_handles() else {
            return;
        };
        let unused: Vec<crtc::Handle> = res
            .crtcs()
            .iter()
            .copied()
            .filter(|c| !gpu.outputs.contains_key(c))
            .filter(|c| drm.get_crtc(*c).is_ok_and(|i| i.mode().is_some()))
            .collect();
        if unused.is_empty() {
            return;
        }
        let mut req = AtomicModeReq::new();
        for c in &unused {
            if let (Some(active), Some(mode)) = (prop(drm, *c, "ACTIVE"), prop(drm, *c, "MODE_ID"))
            {
                req.add_property(*c, active, property::Value::Boolean(false));
                req.add_property(*c, mode, property::Value::Unknown(0));
            }
        }
        for p in drm.plane_handles().unwrap_or_default() {
            let on_unused = drm
                .get_plane(p)
                .ok()
                .and_then(|i| i.crtc())
                .is_some_and(|c| unused.contains(&c));
            if let (true, Some(fb), Some(crtc)) =
                (on_unused, prop(drm, p, "FB_ID"), prop(drm, p, "CRTC_ID"))
            {
                req.add_property(p, fb, property::Value::Framebuffer(None));
                req.add_property(p, crtc, property::Value::CRTC(None));
            }
        }
        for conn in res.connectors() {
            let on_unused = drm
                .get_connector(*conn, false)
                .ok()
                .and_then(|i| i.current_encoder())
                .and_then(|e| drm.get_encoder(e).ok())
                .and_then(|e| e.crtc())
                .is_some_and(|c| unused.contains(&c));
            if let (true, Some(crtc)) = (on_unused, prop(drm, *conn, "CRTC_ID")) {
                req.add_property(*conn, crtc, property::Value::CRTC(None));
            }
        }
        match drm.atomic_commit(AtomicCommitFlags::ALLOW_MODESET, req) {
            Ok(()) => info!(
                crtcs = unused.len(),
                "switched off screens the last Poise lit and this one does not drive"
            ),
            Err(err) => warn!("cannot switch off the screens this Poise does not drive: {err}"),
        }
    }
}
