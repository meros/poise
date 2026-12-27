//! Buffers as the kernel shows them: a framebuffer for each, and how it is let go.

use smithay::backend::allocator::dmabuf::AsDmabuf;
use smithay::backend::allocator::gbm::{GbmBuffer, GbmDevice};
use smithay::backend::allocator::{Format as DrmFormat, Fourcc, Modifier};
use smithay::backend::drm::DrmDeviceFd;
use smithay::backend::drm::exporter::gbm::GbmFramebufferExporter;
use smithay::backend::drm::exporter::{ExportBuffer, ExportFramebuffer};
use smithay::backend::drm::gbm::GbmFramebuffer;
use smithay::reexports::drm::control::Device as ControlDevice;
use smithay::reexports::drm::control::framebuffer;
use smithay::reexports::drm::node::DrmNode;

/// A framebuffer on the KMS file: Smithay's, or under `poise-host` one made from a dmabuf that
/// leaves no GEM handle on the shared file.
#[derive(Debug)]
pub enum KmsFramebuffer {
    Gbm(GbmFramebuffer),
    Shared(SharedFramebuffer),
}

impl AsRef<framebuffer::Handle> for KmsFramebuffer {
    fn as_ref(&self) -> &framebuffer::Handle {
        match self {
            Self::Gbm(fb) => fb.as_ref(),
            Self::Shared(fb) => &fb.fb,
        }
    }
}

impl smithay::backend::drm::Framebuffer for KmsFramebuffer {
    fn format(&self) -> DrmFormat {
        match self {
            Self::Gbm(fb) => smithay::backend::drm::Framebuffer::format(fb),
            Self::Shared(fb) => fb.format,
        }
    }
}

/// A framebuffer on the shared KMS file whose buffer only the framebuffer holds. Removed on drop.
#[derive(Debug)]
pub struct SharedFramebuffer {
    pub(super) fb: framebuffer::Handle,
    pub(super) format: DrmFormat,
    pub(super) drm: DrmDeviceFd,
}

impl Drop for SharedFramebuffer {
    fn drop(&mut self) {
        if let Err(err) = self.drm.destroy_framebuffer(self.fb) {
            tracing::debug!(
                fb = u32::from(self.fb),
                "removing a framebuffer failed: {err}"
            );
        }
    }
}

struct PlanesOf {
    pub(super) size: (u32, u32),
    pub(super) format: Fourcc,
    pub(super) modifier: Option<Modifier>,
    pitches: [u32; 4],
    handles: [Option<smithay::reexports::drm::buffer::Handle>; 4],
    offsets: [u32; 4],
}

impl smithay::reexports::drm::buffer::PlanarBuffer for PlanesOf {
    fn size(&self) -> (u32, u32) {
        self.size
    }
    fn format(&self) -> Fourcc {
        self.format
    }
    fn modifier(&self) -> Option<Modifier> {
        self.modifier
    }
    fn pitches(&self) -> [u32; 4] {
        self.pitches
    }
    fn handles(&self) -> [Option<smithay::reexports::drm::buffer::Handle>; 4] {
        self.handles
    }
    fn offsets(&self) -> [u32; 4] {
        self.offsets
    }
}

/// Put `dmabuf` on the KMS file `drm` as a framebuffer. The GEM handles of the import are closed
/// at once, so the framebuffer holds the only reference: a killed Poise leaves nothing else on the
/// shared file. Unlike Smithay's GBM import this opens no GBM device (no driver screen) there.
pub fn shared_framebuffer(
    drm: &DrmDeviceFd,
    dmabuf: &smithay::backend::allocator::dmabuf::Dmabuf,
    use_opaque: bool,
) -> std::io::Result<SharedFramebuffer> {
    use smithay::backend::allocator::Buffer as _;
    use smithay::reexports::drm::control::{Device as _, FbCmd2Flags};
    let mut handles = [None; 4];
    let mut pitches = [0; 4];
    let mut offsets = [0; 4];
    let mut opened = Vec::with_capacity(4);
    let mut result = Ok(());
    for (i, ((fd, offset), stride)) in dmabuf
        .handles()
        .zip(dmabuf.offsets())
        .zip(dmabuf.strides())
        .enumerate()
        .take(4)
    {
        match drm.prime_fd_to_buffer(fd) {
            Ok(h) => {
                if !opened.contains(&h) {
                    opened.push(h);
                }
                handles[i] = Some(h);
                offsets[i] = offset;
                pitches[i] = stride;
            }
            Err(err) => {
                result = Err(err);
                break;
            }
        }
    }
    let format = dmabuf.format();
    let code = if use_opaque {
        smithay::backend::allocator::format::get_opaque(format.code).unwrap_or(format.code)
    } else {
        format.code
    };
    let modifier = (format.modifier != Modifier::Invalid).then_some(format.modifier);
    let fb = result.and_then(|()| {
        let size = dmabuf.size();
        let planes = PlanesOf {
            size: (size.w as u32, size.h as u32),
            format: code,
            modifier,
            pitches,
            handles,
            offsets,
        };
        let flags = if modifier.is_some() {
            FbCmd2Flags::MODIFIERS
        } else {
            FbCmd2Flags::empty()
        };
        drm.add_planar_framebuffer(&planes, flags)
    });
    for h in opened {
        let _ = drm.close_buffer(h);
    }
    Ok(SharedFramebuffer {
        fb: fb?,
        format: DrmFormat {
            code,
            modifier: format.modifier,
        },
        drm: drm.clone(),
    })
}

/// Makes KMS framebuffers. Without `poise-host` this is Smithay's GBM exporter as is.
///
/// Under `poise-host` (`split`) Poise renders on a file of its own (the render node, or a private
/// open of the card), while framebuffers go on the KMS file that the host keeps for the session.
/// Every buffer, Poise's or a client's, then goes there as a dmabuf through
/// [`shared_framebuffer`]: a killed Poise leaves nothing on the shared file but framebuffers,
/// which the next one closes.
#[derive(Debug, Clone)]
pub struct KmsExporter {
    inner: GbmFramebufferExporter<DrmDeviceFd>,
    pub split: bool,
}

impl KmsExporter {
    /// `gbm`: the device buffers are allocated on; `split`: it is not the KMS file's.
    #[must_use]
    pub fn new(gbm: GbmDevice<DrmDeviceFd>, split: bool, import_node: Option<DrmNode>) -> Self {
        Self {
            inner: GbmFramebufferExporter::new(gbm, import_node),
            split,
        }
    }
}

type ExportError = smithay::backend::drm::exporter::gbm::Error;

fn import_error(err: std::io::Error) -> ExportError {
    ExportError::Gbm(smithay::backend::drm::gbm::Error::Import(err))
}

impl ExportFramebuffer<GbmBuffer> for KmsExporter {
    type Framebuffer = KmsFramebuffer;
    type Error = ExportError;

    fn add_framebuffer(
        &self,
        drm: &DrmDeviceFd,
        buffer: ExportBuffer<'_, GbmBuffer>,
        use_opaque: bool,
    ) -> Result<Option<KmsFramebuffer>, Self::Error> {
        if !self.split {
            return Ok(self
                .inner
                .add_framebuffer(drm, buffer, use_opaque)?
                .map(KmsFramebuffer::Gbm));
        }
        // A handle of the render file means nothing on the KMS file, even on the same card.
        let dmabuf = match buffer {
            ExportBuffer::Allocator(bo) => bo.export()?,
            ExportBuffer::Wayland(wl) => match smithay::wayland::dmabuf::get_dmabuf(wl) {
                Ok(dmabuf) => dmabuf.clone(),
                // Only dmabufs can be scanned out from here.
                Err(_) => return Ok(None),
            },
        };
        shared_framebuffer(drm, &dmabuf, use_opaque)
            .map(|fb| Some(KmsFramebuffer::Shared(fb)))
            .map_err(import_error)
    }

    fn can_add_framebuffer(&self, buffer: &ExportBuffer<'_, GbmBuffer>) -> bool {
        self.inner.can_add_framebuffer(buffer)
    }
}
