//! Buffers that the kernel makes without the card's driver for drawing ("dumb" ones), for a renderer on
//! the processor. They lie row after row, and the processor can write them on every card that lights a
//! screen.

use std::io;

use drm::buffer::Buffer as _;
use drm::control::Device as _;

use crate::dmabuf::{DmabufFlags, Plane};
use crate::{Allocator, CardFile, Dmabuf, Format, Fourcc, Modifier};

/// Makes them on one card.
#[derive(Debug, Clone)]
pub struct DumbAllocator(CardFile);

impl DumbAllocator {
    /// `card` is a file of the card itself: its render node gives none out.
    #[must_use]
    pub const fn new(card: CardFile) -> Self {
        Self(card)
    }
}

impl Allocator for DumbAllocator {
    type Buffer = Dmabuf;

    fn create_buffer(
        &mut self,
        size: (u32, u32),
        code: Fourcc,
        modifiers: &[Modifier],
    ) -> io::Result<Dmabuf> {
        // A card without named layouts refuses a name, also this one.
        let modifier = *[Modifier::Linear, Modifier::Invalid]
            .iter()
            .find(|m| modifiers.contains(m))
            .ok_or_else(|| io::Error::other("a dumb buffer is linear"))?;
        // A screen's formats all have four bytes a pixel, but for the half floats.
        let bits = match code {
            Fourcc::Xrgb16161616f
            | Fourcc::Argb16161616f
            | Fourcc::Xbgr16161616f
            | Fourcc::Abgr16161616f => 64,
            _ => 32,
        };
        let buffer = self.0.create_dumb_buffer(size, code, bits)?;
        let stride = buffer.pitch();
        let handle = buffer.handle();
        let fd = self.0.buffer_to_prime_fd(handle, drm::CLOEXEC | drm::RDWR);
        // The descriptor holds the memory.
        self.0.destroy_dumb_buffer(buffer)?;
        let plane = Plane {
            fd: fd?,
            offset: 0,
            stride,
        };
        let none = DmabufFlags::empty();
        Dmabuf::new(
            vec![plane],
            size,
            Format { code, modifier },
            none,
            self.0.node(),
        )
    }
}
