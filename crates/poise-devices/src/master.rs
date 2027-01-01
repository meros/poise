//! The DRM master lock of a card: whoever has it decides what the screens show.

use std::io;
use std::os::fd::{AsFd, BorrowedFd};

use drm::Device as _;

struct Card<'a>(BorrowedFd<'a>);

impl AsFd for Card<'_> {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0
    }
}
impl drm::Device for Card<'_> {}

pub fn take(card: BorrowedFd<'_>) -> io::Result<()> {
    Card(card).acquire_master_lock()
}

pub fn give(card: BorrowedFd<'_>) -> io::Result<()> {
    Card(card).release_master_lock()
}

/// Whether this open file has the lock now, whoever took it.
#[expect(
    deprecated,
    reason = "a token is for the card itself, not for a render node"
)]
pub fn has(card: BorrowedFd<'_>) -> bool {
    // Only a master may let in others, and letting in oneself changes nothing. `EACCES` is the
    // kernel's word for not being one; any other failure comes after that check.
    let card = Card(card);
    let asked = card
        .generate_auth_token()
        .and_then(|own| card.authenticate_auth_token(own));
    asked.err().and_then(|err| err.raw_os_error()) != Some(libc::EACCES)
}
