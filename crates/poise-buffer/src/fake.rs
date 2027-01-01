//! Buffers for tests, in the memory of this process. They go where those of a card go, as file
//! descriptors, and a test can read and write what is in them.

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use rustix::fs::{MemfdFlags, memfd_create};

use crate::dmabuf::{DmabufFlags, Plane};
use crate::{Allocator, Dmabuf, Format, Fourcc, Modifier, WeakDmabuf, format};

/// An allocator without a card. Clones are the same one.
#[derive(Debug, Clone, Default)]
pub struct Memory(Arc<Mutex<Inner>>);

#[derive(Debug, Default)]
struct Inner {
    /// How many more there is room for. `None`: as many as anybody asks for.
    left: Option<usize>,
    made: Vec<(WeakDmabuf, Asked)>,
}

/// What the allocator was asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asked {
    pub size: (u32, u32),
    pub fourcc: Fourcc,
    pub modifiers: Vec<Modifier>,
}

impl Memory {
    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// There is room for so many more buffers. `None`: for any number.
    pub fn set_left(&self, left: Option<usize>) {
        self.inner().left = left;
    }

    /// What was asked for and made, in order.
    #[must_use]
    pub fn made(&self) -> Vec<Asked> {
        let inner = self.inner();
        inner.made.iter().map(|(_, asked)| asked.clone()).collect()
    }

    /// How many of them somebody still has.
    #[must_use]
    pub fn alive(&self) -> usize {
        let inner = self.inner();
        inner.made.iter().filter(|(b, _)| !b.is_gone()).count()
    }
}

impl Allocator for Memory {
    type Buffer = Dmabuf;

    /// In the first of `modifiers`. The bytes lie as in a linear one, whatever its name.
    fn create_buffer(
        &mut self,
        size: (u32, u32),
        fourcc: Fourcc,
        modifiers: &[Modifier],
    ) -> io::Result<Dmabuf> {
        let modifier = *modifiers.first().ok_or(io::ErrorKind::InvalidInput)?;
        let mut inner = self.inner();
        if let Some(left) = &mut inner.left {
            *left = left.checked_sub(1).ok_or(io::ErrorKind::OutOfMemory)?;
        }
        let code = fourcc;
        let buffer = buffer(size, Format { code, modifier })?;
        let modifiers = modifiers.to_vec();
        let asked = Asked {
            size,
            fourcc,
            modifiers,
        };
        inner.made.push((buffer.weak(), asked));
        Ok(buffer)
    }
}

/// A buffer full of zeros, as an app might send it.
///
/// # Errors
///
/// A format that this does not know, or no memory.
pub fn buffer(size: (u32, u32), format: Format) -> io::Result<Dmabuf> {
    let (width, height) = size;
    // Bytes in a row, and rows, of each plane.
    let planes = match format.code {
        Fourcc::Nv12 => vec![(width, height), (width, height.div_ceil(2))],
        Fourcc::P010 => vec![(width * 2, height), (width * 2, height.div_ceil(2))],
        code => {
            let bits = format::bits_per_pixel(code).ok_or(io::ErrorKind::Unsupported)?;
            vec![(width * bits as u32 / 8, height)]
        }
    };
    let memory = File::from(memfd_create("fake dmabuf", MemfdFlags::CLOEXEC)?);
    let mut offset = 0;
    let mut all = Vec::new();
    for (stride, rows) in planes {
        let fd = memory.try_clone()?.into();
        all.push(Plane { fd, offset, stride });
        offset += stride * rows;
    }
    memory.set_len(offset.into())?;
    Dmabuf::new(all, size, format, DmabufFlags::empty(), None)
}

/// The bytes of a plane of a buffer that was made here, `length` from its start.
///
/// # Errors
///
/// It is the memory of a card, or shorter.
pub fn read(buffer: &Dmabuf, plane: usize, length: usize) -> io::Result<Vec<u8>> {
    let plane = &buffer.planes()[plane];
    let mut bytes = vec![0; length];
    File::from(plane.fd.try_clone()?).read_exact_at(&mut bytes, plane.offset.into())?;
    Ok(bytes)
}

/// Writes `bytes` from the start of a plane on.
///
/// # Errors
///
/// It is the memory of a card.
pub fn write(buffer: &Dmabuf, plane: usize, bytes: &[u8]) -> io::Result<()> {
    let plane = &buffer.planes()[plane];
    File::from(plane.fd.try_clone()?).write_all_at(bytes, plane.offset.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINEAR: [Modifier; 1] = [Modifier::Linear];

    #[test]
    fn a_video_has_its_colours_behind_its_light() {
        let format = Format {
            code: Fourcc::Nv12,
            modifier: Modifier::Linear,
        };
        let video = buffer((4, 2), format).expect("a buffer");
        assert!(video.planes().len() == 2 && video.is_in_one_memory());
        write(&video, 0, &[1; 8]).expect("memory");
        write(&video, 1, &[2; 4]).expect("memory");
        assert_eq!(
            read(&video, 0, 12).expect("all of it"),
            [[1; 4], [1; 4], [2; 4]].concat()
        );
        assert!(read(&video, 1, 5).is_err(), "behind the end");
    }

    #[test]
    fn clones_share_what_is_left() {
        let memory = Memory::default();
        memory.set_left(Some(1));
        let size = (2, 2);
        let mut clone = memory.clone();
        let first = clone.create_buffer(size, Fourcc::Xrgb8888, &LINEAR);
        let second = memory
            .clone()
            .create_buffer(size, Fourcc::Xrgb8888, &LINEAR);
        assert_eq!(second.expect_err("full").kind(), io::ErrorKind::OutOfMemory);
        assert_eq!((memory.alive(), memory.made().len()), (1, 1));
        drop(first);
        assert_eq!(memory.alive(), 0);
        memory.set_left(None);
        assert!(
            clone.create_buffer(size, Fourcc::R8, &[]).is_err(),
            "no layout"
        );
        assert!(clone.create_buffer(size, Fourcc::R8, &LINEAR).is_ok());
    }
}
