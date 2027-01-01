//! An open graphics card. The buffers made on it know which card it is.
//!
//! Made from Smithay's `backend/drm/device/fd.rs`,
//! © 2017 Victor Berger and Victoria Brekenfeld, MIT (`vendor/smithay/LICENSE.txt`).

use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::{Arc, Weak};

use drm::node::DrmNode;

#[derive(Debug)]
struct OpenCard {
    fd: OwnedFd,
    node: Option<DrmNode>,
}

impl AsFd for OpenCard {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

/// An open device file of a card or of its render node. Clones share the file, and the last one
/// closes it.
#[derive(Debug, Clone)]
pub struct CardFile(Arc<OpenCard>);

impl CardFile {
    /// Who decides what the card shows, its DRM master lock, is the session's affair.
    #[must_use]
    pub fn new(fd: OwnedFd) -> Self {
        let node = DrmNode::from_file(&fd).ok();
        Self(Arc::new(OpenCard { fd, node }))
    }

    /// Which card this is. `None` for a file that is no DRM device.
    #[must_use]
    pub fn node(&self) -> Option<DrmNode> {
        self.0.node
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
        assert!(weak == card && weak != other && card == card.clone() && card != other);
        assert!(weak.upgrade().is_some_and(|c| c == card));
        drop(card);
        assert!(weak.upgrade().is_none() && WeakCardFile::default().upgrade().is_none());
    }
}
