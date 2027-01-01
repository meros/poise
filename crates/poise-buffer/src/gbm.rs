//! Buffers from GBM, the library that knows how a card's driver lays out its memory.
//!
//! Made from Smithay's `backend/allocator/gbm.rs`,
//! © 2017 Victor Berger and Victoria Brekenfeld, MIT (`vendor/smithay/LICENSE.txt`).

use std::io;
use std::sync::OnceLock;

use drm::buffer::{Handle, PlanarBuffer};
use drm::node::DrmNode;
pub use gbm::AsRaw;
use gbm::BufferObject;
pub use gbm::BufferObjectFlags as GbmBufferFlags;

use crate::dmabuf::{DmabufFlags, MAX_PLANES, Plane};
use crate::{Allocator, CardFile, Dmabuf, Format, Fourcc, Modifier};

/// GBM on an open card.
pub type GbmDevice = gbm::Device<CardFile>;

/// A buffer from GBM, which knows the card it is on.
#[derive(Debug)]
pub struct GbmBuffer {
    bo: BufferObject<()>,
    node: Option<DrmNode>,
    format: Format,
    exported: OnceLock<Dmabuf>,
}

impl GbmBuffer {
    /// `implicit`: `bo` was made without naming a layout. GBM may then name one that is not true, so
    /// the buffer says [`Modifier::Invalid`]. `node`: the card of the device it was made with.
    #[must_use]
    pub fn new(bo: BufferObject<()>, implicit: bool, node: Option<DrmNode>) -> Self {
        let modifier = if implicit {
            Modifier::Invalid
        } else {
            bo.modifier()
        };
        let code = bo.format();
        Self {
            bo,
            node,
            format: Format { code, modifier },
            exported: OnceLock::new(),
        }
    }

    /// `dmabuf`'s memory as a buffer of `gbm`.
    ///
    /// # Errors
    ///
    /// The driver cannot read it, or not as `usage` asks.
    pub fn import(gbm: &GbmDevice, dmabuf: &Dmabuf, usage: GbmBufferFlags) -> io::Result<Self> {
        use std::os::fd::AsFd;
        let planes = dmabuf.planes();
        let (width, height) = dmabuf.size();
        let Format { code, modifier } = dmabuf.format();
        let first = &planes[0];
        if dmabuf.has_modifier() || planes.len() > 1 || first.offset != 0 {
            let of = |i: usize| planes.get(i);
            let bo = gbm.import_buffer_object_from_dma_buf_with_modifiers(
                planes.len() as u32,
                std::array::from_fn::<_, MAX_PLANES, _>(|i| of(i).map(|p| p.fd.as_fd())),
                width,
                height,
                code,
                usage,
                std::array::from_fn(|i| of(i).map_or(0, |p| p.stride as i32)),
                std::array::from_fn(|i| of(i).map_or(0, |p| p.offset as i32)),
                modifier,
            )?;
            return Ok(Self::new(bo, false, gbm.node()));
        }
        let linear = modifier == Modifier::Linear;
        let layout = if linear {
            GbmBufferFlags::LINEAR
        } else {
            GbmBufferFlags::empty()
        };
        let bo = gbm.import_buffer_object_from_dma_buf(
            first.fd.as_fd(),
            width,
            height,
            first.stride,
            code,
            usage | layout,
        )?;
        Ok(Self::new(bo, true, gbm.node()))
    }

    /// Width and height in pixels.
    #[must_use]
    pub fn size(&self) -> (u32, u32) {
        (self.bo.width(), self.bo.height())
    }

    #[must_use]
    pub const fn format(&self) -> Format {
        self.format
    }

    /// The card of the device that the buffer was made with.
    #[must_use]
    pub const fn node(&self) -> Option<DrmNode> {
        self.node
    }

    /// This buffer as a dmabuf, the same one each time.
    ///
    /// # Errors
    ///
    /// The driver gives no descriptor for it.
    pub fn export(&self) -> io::Result<Dmabuf> {
        if let Some(dmabuf) = self.exported.get() {
            return Ok(dmabuf.clone());
        }
        let plane = |i| {
            Ok(Plane {
                fd: self.bo.fd_for_plane(i).map_err(io::Error::other)?,
                offset: self.bo.offset(i),
                stride: self.bo.stride_for_plane(i),
            })
        };
        let planes = (0..self.bo.plane_count() as i32).map(plane);
        let planes = planes.collect::<io::Result<_>>()?;
        let none = DmabufFlags::empty();
        let dmabuf = Dmabuf::new(planes, self.size(), self.format, none, self.node)?;
        Ok(self.exported.get_or_init(|| dmabuf).clone())
    }
}

impl std::ops::Deref for GbmBuffer {
    type Target = BufferObject<()>;

    fn deref(&self) -> &Self::Target {
        &self.bo
    }
}

impl std::ops::DerefMut for GbmBuffer {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.bo
    }
}

impl PlanarBuffer for GbmBuffer {
    fn size(&self) -> (u32, u32) {
        self.size()
    }
    fn format(&self) -> Fourcc {
        self.format.code
    }
    fn modifier(&self) -> Option<Modifier> {
        Some(self.format.modifier).filter(|m| *m != Modifier::Invalid)
    }
    fn pitches(&self) -> [u32; 4] {
        self.bo.pitches()
    }
    fn handles(&self) -> [Option<Handle>; 4] {
        self.bo.handles()
    }
    fn offsets(&self) -> [u32; 4] {
        self.bo.offsets()
    }
}

/// Makes buffers with one set of flags.
#[derive(Clone, Debug)]
pub struct GbmAllocator {
    device: GbmDevice,
    flags: GbmBufferFlags,
}

impl GbmAllocator {
    #[must_use]
    pub const fn new(device: GbmDevice, flags: GbmBufferFlags) -> Self {
        Self { device, flags }
    }
}

impl Allocator for GbmAllocator {
    type Buffer = GbmBuffer;

    fn create_buffer(
        &mut self,
        (width, height): (u32, u32),
        fourcc: Fourcc,
        modifiers: &[Modifier],
    ) -> io::Result<GbmBuffer> {
        let (device, node) = (&self.device, self.device.node());
        let named = modifiers.iter().copied();
        device
            .create_buffer_object_with_modifiers2(width, height, fourcc, named, self.flags)
            .map(|bo| GbmBuffer::new(bo, false, node))
            .or_else(|err| {
                // A driver without named layouts refuses every list.
                let plain = [Modifier::Invalid, Modifier::Linear];
                if !modifiers.iter().any(|m| plain.contains(m)) {
                    return Err(err);
                }
                let bo = device.create_buffer_object(width, height, fourcc, self.flags)?;
                Ok(GbmBuffer::new(bo, true, node))
            })
    }
}
