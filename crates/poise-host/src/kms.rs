//! Make the screens dark without drawing anything: one atomic commit that takes every plane off.
//!
//! Used in one case only: Poise ended while an app had asked to lock the screen and the lock was not
//! yet shown. The frame left on the screen may then show the desktop, and the next Poise can take
//! seconds to start (or to fall back to the build before). No buffer is made, no mode is set: the
//! CRTCs stay lit, so the next Poise takes over without a modeset and draws the lock colour.

use std::io;
use std::os::fd::{AsFd, BorrowedFd};

use drm::control::atomic::AtomicModeReq;
use drm::control::{AtomicCommitFlags, Device as ControlDevice, property};
use drm::{ClientCapability, Device as _};

struct Card<'a>(BorrowedFd<'a>);

impl AsFd for Card<'_> {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0
    }
}

impl drm::Device for Card<'_> {}
impl ControlDevice for Card<'_> {}

/// Take every plane that shows something off its CRTC. Returns how many were turned off.
///
/// # Errors
/// The card refused (not DRM master, no atomic support, or the driver needs a plane on a lit CRTC).
pub fn planes_off(fd: BorrowedFd<'_>) -> io::Result<usize> {
    let card = Card(fd);
    // Poise set both on this open file already; they are per file, so this changes nothing for it.
    card.set_client_capability(ClientCapability::UniversalPlanes, true)?;
    card.set_client_capability(ClientCapability::Atomic, true)?;
    let mut req = AtomicModeReq::new();
    let mut count = 0;
    for plane in card.plane_handles()? {
        let info = card.get_plane(plane)?;
        if info.crtc().is_none() && info.framebuffer().is_none() {
            continue;
        }
        let (mut fb, mut crtc) = (None, None);
        for handle in card.get_properties(plane)?.as_props_and_values().0 {
            match card.get_property(*handle)?.name().to_bytes() {
                b"FB_ID" => fb = Some(*handle),
                b"CRTC_ID" => crtc = Some(*handle),
                _ => {}
            }
        }
        if let (Some(fb), Some(crtc)) = (fb, crtc) {
            req.add_property(plane, fb, property::Value::Framebuffer(None));
            req.add_property(plane, crtc, property::Value::CRTC(None));
            count += 1;
        }
    }
    if count > 0 {
        // Blocking and without ALLOW_MODESET: waits for a flip in flight, never sets a mode.
        card.atomic_commit(AtomicCommitFlags::empty(), req)?;
    }
    Ok(count)
}
