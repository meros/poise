//! Make the screens dark without drawing anything: one atomic commit that takes every plane off.
//!
//! Used in one case only: Poise ended while an app had asked to lock the screen and the lock was not
//! yet shown. The frame left on the screen may then show the desktop, and the next Poise can take
//! seconds to start (or to fall back to the build before). No buffer is made, no mode is set: the
//! CRTCs stay lit, so the next Poise takes over without a modeset and draws the lock colour. A
//! driver that refuses a lit CRTC without a plane (amdgpu) gets the CRTCs switched off instead;
//! the next Poise then sets the mode again.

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

/// Drop or take DRM master, as logind does at a console switch. For test seats.
///
/// # Errors
/// The kernel refused.
pub fn set_master(fd: BorrowedFd<'_>, master: bool) -> io::Result<()> {
    if master {
        Card(fd).acquire_master_lock()
    } else {
        Card(fd).release_master_lock()
    }
}

/// What [`planes_off`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dark {
    pub planes: usize,
    /// CRTCs switched off because the driver refused the planes alone.
    pub crtcs_off: usize,
}

fn prop_of<T: drm::control::ResourceHandle>(
    card: &Card<'_>,
    handle: T,
    name: &[u8],
) -> io::Result<Option<property::Handle>> {
    for id in card.get_properties(handle)?.as_props_and_values().0 {
        if card.get_property(*id)?.name().to_bytes() == name {
            return Ok(Some(*id));
        }
    }
    Ok(None)
}

/// Take every plane that shows something off its CRTC; if the driver refuses, switch the lit
/// CRTCs off too.
///
/// # Errors
/// The card refused both (not DRM master, or no atomic support).
pub fn planes_off(fd: BorrowedFd<'_>) -> io::Result<Dark> {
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
    if count == 0 {
        return Ok(Dark {
            planes: 0,
            crtcs_off: 0,
        });
    }
    // Blocking and without ALLOW_MODESET: waits for a flip in flight, never sets a mode.
    let Err(refused) = card.atomic_commit(AtomicCommitFlags::empty(), req.clone()) else {
        return Ok(Dark {
            planes: count,
            crtcs_off: 0,
        });
    };
    let mut crtcs_off = 0;
    for crtc in card.resource_handles()?.crtcs() {
        if card.get_crtc(*crtc)?.mode().is_none() {
            continue;
        }
        if let Some(active) = prop_of(&card, *crtc, b"ACTIVE")? {
            req.add_property(*crtc, active, property::Value::Boolean(false));
            crtcs_off += 1;
        }
    }
    if crtcs_off == 0 {
        return Err(refused);
    }
    card.atomic_commit(AtomicCommitFlags::ALLOW_MODESET, req)?;
    Ok(Dark {
        planes: count,
        crtcs_off,
    })
}
