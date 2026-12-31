//! An open graphics card. The buffers made on it know which card it is.
//!
//! Made from Smithay's `backend/drm/device/fd.rs`,
//! © 2017 Victor Berger and Victoria Brekenfeld, MIT (`vendor/smithay/LICENSE.txt`).

use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::{Arc, Weak};

use drm::Device as _;
use drm::node::{DrmNode, NodeType};
use tracing::{error, warn};

#[derive(Debug)]
struct OpenCard {
    fd: OwnedFd,
    node: Option<DrmNode>,
    master: bool,
}

impl AsFd for OpenCard {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}
impl drm::Device for OpenCard {}

impl Drop for OpenCard {
    fn drop(&mut self) {
        if self.master
            && let Err(err) = self.release_master_lock()
        {
            error!(node = ?self.node, "giving back the DRM master lock failed: {err}");
        }
    }
}

/// An open device file of a card or of its render node. Clones share the file, and the last one
/// closes it.
#[derive(Debug, Clone)]
pub struct CardFile(Arc<OpenCard>);

impl CardFile {
    /// Takes the DRM master lock too, which goes back when the file closes. Make one `CardFile` of
    /// a file and clone that: a second one would give the lock back too early.
    #[must_use]
    pub fn new(fd: OwnedFd) -> Self {
        let node = DrmNode::from_file(&fd).ok();
        let mut card = OpenCard {
            fd,
            node,
            master: false,
        };
        // Render nodes have no master, the kernel refuses it there.
        if node.is_none_or(|node| node.ty() != NodeType::Render) {
            // Newer kernels give it by themselves when nobody has it, so this may fail.
            card.master = card.acquire_master_lock().is_ok();
            if !card.master {
                warn!("Unable to become drm master, assuming unprivileged mode");
            }
        }
        Self(Arc::new(card))
    }

    /// Which card this is. `None` for a file that is no DRM device.
    #[must_use]
    pub fn node(&self) -> Option<DrmNode> {
        self.0.node
    }

    /// Whether [`Self::new`] took the DRM master lock.
    #[must_use]
    pub fn took_master(&self) -> bool {
        self.0.master
    }

    /// Whether this open file has the DRM master lock now, whoever took it.
    #[must_use]
    #[expect(
        deprecated,
        reason = "a token is for the card itself, not for a render node"
    )]
    pub fn is_master(&self) -> bool {
        // Only a master may let in others, and letting in oneself changes nothing. `EACCES` is the
        // kernel's word for not being one; any other failure comes after that check.
        let asked = self
            .generate_auth_token()
            .and_then(|own| self.authenticate_auth_token(own));
        asked.err().and_then(|err| err.raw_os_error())
            != Some(rustix::io::Errno::ACCESS.raw_os_error())
    }

    /// A reference that does not keep the file open.
    #[must_use]
    pub fn downgrade(&self) -> WeakCardFile {
        WeakCardFile(Arc::downgrade(&self.0))
    }
}

impl AsFd for CardFile {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}
impl drm::Device for CardFile {}
impl drm::control::Device for CardFile {}

impl PartialEq for CardFile {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// A [`CardFile`] that may be closed by now. The default never was open.
#[derive(Debug, Clone, Default)]
pub struct WeakCardFile(Weak<OpenCard>);

impl WeakCardFile {
    /// The file, if it is still open.
    #[must_use]
    pub fn upgrade(&self) -> Option<CardFile> {
        self.0.upgrade().map(CardFile)
    }
}

impl PartialEq<CardFile> for WeakCardFile {
    fn eq(&self, other: &CardFile) -> bool {
        std::ptr::eq(self.0.as_ptr(), Arc::as_ptr(&other.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_weak_card_file_does_not_keep_it_open() {
        let open = || CardFile::new(tempfile::tempfile().expect("a file").into());
        let (card, other) = (open(), open());
        let weak = card.downgrade();
        assert_eq!(card.node(), None, "no DRM device");
        assert!(!card.took_master());
        assert!(weak == card && weak != other && card == card.clone() && card != other);
        assert!(weak.upgrade().is_some_and(|c| c == card));
        drop(card);
        assert!(weak.upgrade().is_none() && WeakCardFile::default().upgrade().is_none());
    }
}
