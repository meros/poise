//! What Poise asks of the kernel for its screens. The real card and [`crate::fake`] answer it.

use std::io;
use std::os::fd::OwnedFd;
use std::time::Duration;

use drm::control::{AtomicCommitFlags, connector, crtc, framebuffer};
use poise_buffer::Dmabuf;

use crate::ports::{About, Port};
use crate::properties::Objects;
use crate::request::Request;

/// A graphics card's screens. It keeps nothing of its own: [`crate::Card`] does.
pub trait Kernel {
    /// What the card has now, and what its properties are set to.
    fn objects(&self) -> io::Result<Objects>;

    fn about(&self) -> About;

    /// `look`: the driver asks the cable who is there, which takes a while. Without it the kernel says
    /// what it knows.
    fn port(&self, id: connector::Handle, look: bool) -> io::Result<Port>;

    /// How many steps the ramp of `screen` has by the kernel's old call for it. 0: that has none.
    fn old_gamma_steps(&self, screen: crtc::Handle) -> u32;

    /// A picture in memory that the pointer's layer reads, from rows of 32 bits a pixel without gaps.
    fn pointer_picture(&self, size: (u32, u32), argb: &[u8]) -> io::Result<Dmabuf>;

    fn create_blob(&self, data: &[u8]) -> io::Result<u64>;
    fn destroy_blob(&self, id: u64) -> io::Result<()>;
    /// What is in a blob that a property is set to.
    fn blob(&self, id: u64) -> io::Result<Vec<u8>>;

    /// `opaque`: its alpha is not looked at.
    fn add_framebuffer(&self, buffer: &Dmabuf, opaque: bool) -> io::Result<framebuffer::Handle>;
    /// It leaves the screen too, if it is shown.
    fn remove_framebuffer(&self, id: framebuffer::Handle) -> io::Result<()>;
    /// All that were made on this open file, by whoever had it, and not taken back.
    fn framebuffers(&self) -> io::Result<Vec<framebuffer::Handle>>;
    /// It stays on the screen, and the kernel frees it once nothing shows it. Linux before 6.8 cannot.
    fn close_framebuffer(&self, id: framebuffer::Handle) -> io::Result<()>;

    /// `number` comes back with the event of each screen that the request names.
    fn commit(&self, request: &Request, flags: AtomicCommitFlags, number: u64) -> io::Result<()>;

    /// Adds the flips that were done since the last call. It does not wait.
    fn flips(&self, out: &mut Vec<Flip>) -> io::Result<()>;

    /// Can be read while there are flips to ask for.
    fn news(&self) -> io::Result<OwnedFd>;
}

/// The kernel says that a screen shows a commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Flip {
    pub number: u64,
    pub crtc: crtc::Handle,
    /// On `CLOCK_MONOTONIC`.
    pub at: Duration,
    /// Counts the refreshes.
    pub sequence: u32,
}
