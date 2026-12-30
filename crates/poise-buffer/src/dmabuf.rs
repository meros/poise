//! A buffer in the memory of a graphics card, which goes from one program, card or renderer to
//! another as file descriptors.
//!
//! Made from Smithay's `backend/allocator/dmabuf.rs`,
//! © 2017 Victor Berger and Victoria Brekenfeld, MIT (`vendor/smithay/LICENSE.txt`).

use std::hash::{Hash, Hasher};
use std::io;
use std::os::fd::OwnedFd;
use std::sync::{Arc, Weak};

use drm::node::DrmNode;

use crate::{Format, Modifier};

/// The most planes that a format has.
pub const MAX_PLANES: usize = 4;

bitflags::bitflags! {
    /// How the picture lies in a buffer, as `linux-dmabuf` names it.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub struct DmabufFlags: u32 {
        /// The first row is the lowest.
        const Y_INVERT = 1;
        const INTERLACED = 2;
        const BOTTOM_FIRST = 4;
    }
}

/// Where a part of the picture lies.
#[derive(Debug)]
pub struct Plane {
    pub fd: OwnedFd,
    /// Bytes from the start of the memory behind `fd`.
    pub offset: u32,
    /// Bytes from one row to the next.
    pub stride: u32,
}

/// What makes two dmabufs the same picture in memory. The kernel gives the memory a number, which
/// every descriptor for it shares, however it came here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Identity {
    /// Device and inode of the memory, offset and stride.
    planes: [Option<(u64, u64, u32, u32)>; MAX_PLANES],
    size: (u32, u32),
    format: Format,
    flags: DmabufFlags,
}

impl Hash for Identity {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // Two pictures in one memory are rare, so its number says nearly all.
        self.planes[0].hash(state);
    }
}

#[derive(Debug)]
struct Shared {
    planes: Vec<Plane>,
    node: Option<DrmNode>,
}

/// A buffer in the memory of a graphics card. Clones share the descriptors, and the last one closes
/// them.
///
/// Two dmabufs are equal when they are the same picture in the same memory, also when one came twice:
/// what a cache has for the one is right for the other. The numbers are read once, when it is made.
#[derive(Debug, Clone)]
pub struct Dmabuf {
    shared: Arc<Shared>,
    id: Identity,
}

impl Dmabuf {
    /// `planes`: in the order of the format, one to [`MAX_PLANES`]. `node`: the card that the buffer
    /// was made on, or that its sender made it for. The kernel does not tell, so `None` when nobody
    /// said it.
    ///
    /// # Errors
    ///
    /// The number of planes, or a descriptor that the kernel does not know.
    pub fn new(
        planes: Vec<Plane>,
        size: (u32, u32),
        format: Format,
        flags: DmabufFlags,
        node: Option<DrmNode>,
    ) -> io::Result<Self> {
        if !(1..=MAX_PLANES).contains(&planes.len()) {
            let wrong = format!(
                "a dmabuf has 1 to {MAX_PLANES} planes, not {}",
                planes.len()
            );
            return Err(io::Error::new(io::ErrorKind::InvalidInput, wrong));
        }
        let mut id = Identity {
            planes: [None; MAX_PLANES],
            size,
            format,
            flags,
        };
        for (id, plane) in id.planes.iter_mut().zip(&planes) {
            let memory = rustix::fs::fstat(&plane.fd)?;
            *id = Some((memory.st_dev, memory.st_ino, plane.offset, plane.stride));
        }
        let shared = Arc::new(Shared { planes, node });
        Ok(Self { shared, id })
    }

    /// One to [`MAX_PLANES`], in the order of the format.
    #[must_use]
    pub fn planes(&self) -> &[Plane] {
        &self.shared.planes
    }

    /// Width and height in pixels.
    #[must_use]
    pub const fn size(&self) -> (u32, u32) {
        self.id.size
    }

    #[must_use]
    pub const fn format(&self) -> Format {
        self.id.format
    }

    /// Whether the picture lies in a named layout other than linear.
    #[must_use]
    pub fn has_modifier(&self) -> bool {
        !matches!(
            self.id.format.modifier,
            Modifier::Invalid | Modifier::Linear
        )
    }

    /// Whether all planes lie in the same memory.
    #[must_use]
    pub fn is_in_one_memory(&self) -> bool {
        let mut memory = self.id.planes.iter().flatten().map(|p| (p.0, p.1));
        let first = memory.next();
        memory.all(|other| Some(other) == first)
    }

    /// Whether the first row is the lowest.
    #[must_use]
    pub const fn y_inverted(&self) -> bool {
        self.id.flags.contains(DmabufFlags::Y_INVERT)
    }

    /// The card that the buffer was made on, or that its sender made it for, as far as anybody said.
    #[must_use]
    pub fn node(&self) -> Option<DrmNode> {
        self.shared.node
    }

    /// The same buffer for a cache: it does not keep the memory.
    #[must_use]
    pub fn weak(&self) -> WeakDmabuf {
        WeakDmabuf {
            shared: Arc::downgrade(&self.shared),
            id: self.id,
        }
    }
}

impl PartialEq for Dmabuf {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}
impl Eq for Dmabuf {}
impl Hash for Dmabuf {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

/// A [`Dmabuf`] that does not keep the memory. Equal like that one, also when it is gone.
#[derive(Debug, Clone)]
pub struct WeakDmabuf {
    shared: Weak<Shared>,
    id: Identity,
}

impl WeakDmabuf {
    /// The buffer, if a clone of it still exists.
    #[must_use]
    pub fn upgrade(&self) -> Option<Dmabuf> {
        let shared = self.shared.upgrade()?;
        Some(Dmabuf {
            shared,
            id: self.id,
        })
    }

    #[must_use]
    pub fn is_gone(&self) -> bool {
        self.shared.strong_count() == 0
    }
}

impl PartialEq for WeakDmabuf {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}
impl Eq for WeakDmabuf {}
impl Hash for WeakDmabuf {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs::File;

    use super::*;
    use crate::Fourcc;

    const XRGB: Format = Format {
        code: Fourcc::Xrgb8888,
        modifier: Modifier::Linear,
    };

    /// Any file has a number of its own, as a dmabuf has.
    fn memory() -> File {
        tempfile::tempfile().expect("a file")
    }

    /// A descriptor of its own for `memory`, as each message from an app brings one.
    fn plane(memory: &File, offset: u32) -> Plane {
        Plane {
            fd: memory.try_clone().expect("a descriptor").into(),
            offset,
            stride: 256,
        }
    }

    fn buffer(planes: Vec<Plane>, size: (u32, u32), format: Format) -> Dmabuf {
        Dmabuf::new(planes, size, format, DmabufFlags::empty(), None).expect("a dmabuf")
    }

    #[test]
    fn the_same_memory_is_the_same_buffer_however_often_it_comes() {
        let (one, two) = (memory(), memory());
        let whole = |of: &File| buffer(vec![plane(of, 0)], (64, 64), XRGB);
        let first = whole(&one);
        let mut textures = HashMap::from([(first.weak(), "texture")]);
        assert_eq!(first, whole(&one));
        assert_eq!(textures.get(&whole(&one).weak()), Some(&"texture"));
        assert_ne!(first, whole(&two));
        assert_eq!(textures.get(&whole(&two).weak()), None);

        // It keeps its place when it is gone, so that a cache can find it to let it go.
        let weak = first.weak();
        assert!(!weak.is_gone() && weak.upgrade().is_some_and(|b| b == first));
        drop(first);
        assert!(weak.is_gone() && weak.upgrade().is_none());
        textures.retain(|buffer, _| !buffer.is_gone());
        assert!(textures.is_empty());
    }

    #[test]
    fn another_picture_in_the_same_memory_is_another_buffer() {
        let memory = memory();
        let new = |offset, size, format, flags| {
            Dmabuf::new(vec![plane(&memory, offset)], size, format, flags, None).expect("a dmabuf")
        };
        let none = DmabufFlags::empty();
        let whole = new(0, (64, 64), XRGB, none);
        let argb = Format {
            code: Fourcc::Argb8888,
            ..XRGB
        };
        let tiled = Format {
            modifier: Modifier::I915_x_tiled,
            ..XRGB
        };
        assert_ne!(whole, new(4096, (64, 64), XRGB, none));
        assert_ne!(whole, new(0, (64, 32), XRGB, none));
        assert_ne!(whole, new(0, (64, 64), argb, none));
        assert_ne!(whole, new(0, (64, 64), tiled, none));
        assert_ne!(whole, new(0, (64, 64), XRGB, DmabufFlags::Y_INVERT));
        let two = buffer(vec![plane(&memory, 0), plane(&memory, 64)], (64, 64), XRGB);
        assert_ne!(whole, two);
        assert!(!whole.has_modifier() && new(0, (64, 64), tiled, none).has_modifier());
    }

    #[test]
    fn a_buffer_has_one_to_four_planes() {
        let memory = memory();
        let planes = |n| (0..n).map(|_| plane(&memory, 0)).collect::<Vec<_>>();
        let new = |n| Dmabuf::new(planes(n), (64, 64), XRGB, DmabufFlags::empty(), None);
        assert!(new(0).is_err() && new(5).is_err());
        assert!((1..=4).all(|n| new(n).is_ok_and(|b| b.planes().len() == n)));
    }
}
