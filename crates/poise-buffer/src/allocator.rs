//! Who makes the buffers that are drawn into: GBM for the card's own renderer, the kernel for one on the
//! processor, and memory in tests.

use std::io;

#[cfg(any(test, feature = "fake"))]
use crate::fake::Memory;
use crate::{Dmabuf, DumbAllocator, Fourcc, GbmAllocator, GbmBuffer, Modifier};

/// Makes buffers.
pub trait Allocator {
    type Buffer;

    /// A buffer of `size`, in one of `modifiers`.
    ///
    /// # Errors
    ///
    /// The driver takes none of them, or has no memory left.
    fn create_buffer(
        &mut self,
        size: (u32, u32),
        fourcc: Fourcc,
        modifiers: &[Modifier],
    ) -> io::Result<Self::Buffer>;
}

/// The allocator of a card. Clones share its memory.
#[derive(Debug, Clone)]
pub enum CardAllocator {
    Gbm(GbmAllocator),
    Dumb(DumbAllocator),
    #[cfg(any(test, feature = "fake"))]
    Memory(Memory),
}

/// A buffer of a [`CardAllocator`].
#[derive(Debug)]
pub enum CardBuffer {
    Gbm(GbmBuffer),
    Dumb(Dmabuf),
    #[cfg(any(test, feature = "fake"))]
    Memory(Dmabuf),
}

impl CardBuffer {
    /// This buffer as a dmabuf, the same one each time.
    ///
    /// # Errors
    ///
    /// The driver gives no descriptor for it.
    pub fn export(&self) -> io::Result<Dmabuf> {
        match self {
            Self::Gbm(buffer) => buffer.export(),
            Self::Dumb(buffer) => Ok(buffer.clone()),
            #[cfg(any(test, feature = "fake"))]
            Self::Memory(buffer) => Ok(buffer.clone()),
        }
    }
}

impl Allocator for CardAllocator {
    type Buffer = CardBuffer;

    fn create_buffer(
        &mut self,
        size: (u32, u32),
        fourcc: Fourcc,
        modifiers: &[Modifier],
    ) -> io::Result<CardBuffer> {
        match self {
            Self::Gbm(gbm) => gbm
                .create_buffer(size, fourcc, modifiers)
                .map(CardBuffer::Gbm),
            Self::Dumb(dumb) => dumb
                .create_buffer(size, fourcc, modifiers)
                .map(CardBuffer::Dumb),
            #[cfg(any(test, feature = "fake"))]
            Self::Memory(memory) => memory
                .create_buffer(size, fourcc, modifiers)
                .map(CardBuffer::Memory),
        }
    }
}
