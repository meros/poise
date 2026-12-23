//! Images over dmabufs of clients and screens, and the sync_files that order them with other users.
//!
//! The rules this follows, with where they come from, are in `docs/VULKAN.md`.

use std::cell::Cell;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd};
use std::time::Duration;

use ash::vk;

use super::device::{COLOR_RANGE, Device, Image, ImageKind, ImageState};
use super::vk_err;
use crate::backend::RenderError;

/// One plane of a [`DmabufDesc`].
#[derive(Debug, Clone, Copy)]
pub struct DmabufPlane<'a> {
    pub fd: BorrowedFd<'a>,
    pub offset: u32,
    pub stride: u32,
}

/// A dmabuf as Wayland and GBM describe one. The fds stay the caller's.
#[derive(Debug, Clone)]
pub struct DmabufDesc<'a> {
    pub width: u32,
    pub height: u32,
    /// `DRM_FORMAT_*`.
    pub fourcc: u32,
    /// `DRM_FORMAT_MOD_*`. An implicit one (`INVALID`) cannot be imported.
    pub modifier: u64,
    pub planes: Vec<DmabufPlane<'a>>,
    /// The first row in memory is the bottom one.
    pub y_inverted: bool,
}

/// A format and modifier the device can import.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DmabufFormat {
    pub fourcc: u32,
    pub modifier: u64,
    /// Clients may use it for their buffers.
    pub sampled: bool,
    /// The renderer can draw a screen into it.
    pub target: bool,
    planes: u32,
    max_size: (u32, u32),
}

const fn fourcc(code: [u8; 4]) -> u32 {
    u32::from_le_bytes(code)
}

struct Format {
    fourcc: u32,
    vk: vk::Format,
    /// The alpha bits hold nothing.
    no_alpha: bool,
}

const fn format(code: [u8; 4], vk: vk::Format, no_alpha: bool) -> Format {
    Format {
        fourcc: fourcc(code),
        vk,
        no_alpha,
    }
}

/// DRM names a format from its highest bit down, and Vulkan's unpacked formats from the first byte.
const FORMATS: [Format; 13] = [
    format(*b"AR24", vk::Format::B8G8R8A8_UNORM, false),
    format(*b"XR24", vk::Format::B8G8R8A8_UNORM, true),
    format(*b"AB24", vk::Format::R8G8B8A8_UNORM, false),
    format(*b"XB24", vk::Format::R8G8B8A8_UNORM, true),
    format(*b"AR30", vk::Format::A2R10G10B10_UNORM_PACK32, false),
    format(*b"XR30", vk::Format::A2R10G10B10_UNORM_PACK32, true),
    format(*b"AB30", vk::Format::A2B10G10R10_UNORM_PACK32, false),
    format(*b"XB30", vk::Format::A2B10G10R10_UNORM_PACK32, true),
    format(*b"AB4H", vk::Format::R16G16B16A16_SFLOAT, false),
    format(*b"XB4H", vk::Format::R16G16B16A16_SFLOAT, true),
    format(*b"RG16", vk::Format::R5G6B5_UNORM_PACK16, true),
    format(*b"NV12", NV12, true),
    format(*b"P010", P010, true),
];

const NV12: vk::Format = vk::Format::G8_B8R8_2PLANE_420_UNORM;
const P010: vk::Format = vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16;

/// The formats that are sampled through a conversion.
pub(super) const YUV_FORMATS: [vk::Format; 2] = [NV12, P010];

pub(super) fn is_yuv(fourcc: u32) -> bool {
    known(fourcc).is_some_and(|f| YUV_FORMATS.contains(&f.vk))
}

fn known(fourcc: u32) -> Option<&'static Format> {
    FORMATS.iter().find(|f| f.fourcc == fourcc)
}

/// The Vulkan format of an RGB `fourcc` with four bytes a pixel, for `wl_shm`.
pub(super) fn shm_format(fourcc: u32) -> Option<vk::Format> {
    known(fourcc).map(|f| f.vk).filter(|f| {
        matches!(
            *f,
            vk::Format::B8G8R8A8_UNORM
                | vk::Format::R8G8B8A8_UNORM
                | vk::Format::A2R10G10B10_UNORM_PACK32
                | vk::Format::A2B10G10R10_UNORM_PACK32
        )
    })
}

/// Steps of a channel in a screen of `format`, for dithering; 0 for floats.
pub(super) const fn quant_steps(format: vk::Format) -> f32 {
    match format {
        vk::Format::R16G16B16A16_SFLOAT => 0.0,
        vk::Format::A2R10G10B10_UNORM_PACK32 | vk::Format::A2B10G10R10_UNORM_PACK32 => 1023.0,
        _ => 255.0,
    }
}

/// What tells one dmabuf from another: the kernel's buffers and how the image lies in them. An
/// inode is not used again while the buffer lives, and an imported image keeps it alive.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct DmabufKey {
    size: (u32, u32),
    fourcc: u32,
    modifier: u64,
    y_inverted: bool,
    planes: Vec<(u64, u32, u32)>,
}

impl DmabufKey {
    pub fn of(desc: &DmabufDesc<'_>) -> Result<Self, RenderError> {
        let planes = desc
            .planes
            .iter()
            .map(|p| Ok((inode(p.fd)?, p.offset, p.stride)))
            .collect::<Result<_, RenderError>>()?;
        Ok(Self {
            size: (desc.width, desc.height),
            fourcc: desc.fourcc,
            modifier: desc.modifier,
            y_inverted: desc.y_inverted,
            planes,
        })
    }

    /// Whether all planes lie in one kernel buffer.
    fn one_buffer(&self) -> bool {
        self.planes.iter().all(|p| p.0 == self.planes[0].0)
    }
}

fn os_err(what: &str) -> RenderError {
    RenderError::Backend(format!("{what}: {}", std::io::Error::last_os_error()))
}

fn inode(fd: BorrowedFd<'_>) -> Result<u64, RenderError> {
    // SAFETY: `stat` is plain data the call fills; the fd is open.
    unsafe {
        let mut stat: libc::stat = std::mem::zeroed();
        if libc::fstat(fd.as_raw_fd(), &raw mut stat) != 0 {
            return Err(os_err("fstat of a dmabuf"));
        }
        Ok(stat.st_ino as u64)
    }
}

/// What the device can import, for each format Poise knows.
///
/// # Safety
///
/// `physical` belongs to `instance` and has the dmabuf extensions.
pub(super) unsafe fn probe(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
) -> (Vec<DmabufFormat>, Vec<(vk::Format, YuvSupport)>) {
    use vk::FormatFeatureFlags2 as F;
    let mut out = Vec::new();
    let mut yuv = Vec::new();
    for format in &FORMATS {
        let is_yuv = YUV_FORMATS.contains(&format.vk);
        let mut list = vk::DrmFormatModifierPropertiesList2EXT::default();
        let mut props = vk::FormatProperties2::default().push_next(&mut list);
        // SAFETY: the caller's promise. The first call counts, the second fills as many.
        unsafe {
            instance.get_physical_device_format_properties2(physical, format.vk, &mut props);
        }
        let count = list.drm_format_modifier_count as usize;
        let mut modifiers = vec![vk::DrmFormatModifierProperties2EXT::default(); count];
        let mut list = vk::DrmFormatModifierPropertiesList2EXT::default()
            .drm_format_modifier_properties(&mut modifiers);
        let mut props = vk::FormatProperties2::default().push_next(&mut list);
        // SAFETY: as above.
        unsafe {
            instance.get_physical_device_format_properties2(physical, format.vk, &mut props);
        }
        let mut support = YuvSupport {
            midpoint: true,
            linear: true,
        };
        for m in modifiers {
            let features = m.drm_format_modifier_tiling_features;
            let sample = F::SAMPLED_IMAGE
                | if is_yuv {
                    F::empty()
                } else {
                    F::SAMPLED_IMAGE_FILTER_LINEAR
                };
            // SAFETY: as above.
            let max = |usage| unsafe {
                importable(instance, physical, format.vk, m.drm_format_modifier, usage)
            };
            let sampled = features
                .contains(sample)
                .then(|| max(vk::ImageUsageFlags::SAMPLED))
                .flatten();
            let target = (!is_yuv && features.contains(F::COLOR_ATTACHMENT))
                .then(|| max(vk::ImageUsageFlags::COLOR_ATTACHMENT))
                .flatten();
            let Some(max_size) = sampled.or(target) else {
                continue;
            };
            if is_yuv {
                support.midpoint &= features.contains(F::MIDPOINT_CHROMA_SAMPLES);
                support.linear &= features.contains(
                    F::SAMPLED_IMAGE_FILTER_LINEAR
                        | F::SAMPLED_IMAGE_YCBCR_CONVERSION_LINEAR_FILTER,
                );
            }
            out.push(DmabufFormat {
                fourcc: format.fourcc,
                modifier: m.drm_format_modifier,
                sampled: sampled.is_some(),
                target: target.is_some(),
                planes: m.drm_format_modifier_plane_count,
                max_size,
            });
        }
        if is_yuv && out.iter().any(|f| f.fourcc == format.fourcc) {
            yuv.push((format.vk, support));
        }
    }
    (out, yuv)
}

/// How a YUV format may be sampled, with every modifier it has.
#[derive(Debug, Clone, Copy)]
pub(super) struct YuvSupport {
    midpoint: bool,
    linear: bool,
}

/// The largest image of this kind that a dmabuf can be imported as, or `None` for never.
unsafe fn importable(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
    format: vk::Format,
    modifier: u64,
    usage: vk::ImageUsageFlags,
) -> Option<(u32, u32)> {
    let mut by_modifier = vk::PhysicalDeviceImageDrmFormatModifierInfoEXT::default()
        .drm_format_modifier(modifier)
        .sharing_mode(vk::SharingMode::EXCLUSIVE);
    let mut external = vk::PhysicalDeviceExternalImageFormatInfo::default()
        .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    let info = vk::PhysicalDeviceImageFormatInfo2::default()
        .format(format)
        .ty(vk::ImageType::TYPE_2D)
        .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
        .usage(usage)
        .push_next(&mut by_modifier)
        .push_next(&mut external);
    let mut external_out = vk::ExternalImageFormatProperties::default();
    let mut out = vk::ImageFormatProperties2::default().push_next(&mut external_out);
    // SAFETY: the caller's promise.
    unsafe { instance.get_physical_device_image_format_properties2(physical, &info, &mut out) }
        .ok()?;
    let max = out.image_format_properties.max_extent;
    external_out
        .external_memory_properties
        .external_memory_features
        .contains(vk::ExternalMemoryFeatureFlags::IMPORTABLE)
        .then_some((max.width, max.height))
}

/// How a YUV format is turned into RGB while it is sampled.
pub(super) struct YuvSampler {
    pub format: vk::Format,
    pub conversion: vk::SamplerYcbcrConversion,
    pub sampler: vk::Sampler,
}

impl YuvSampler {
    /// BT.601 in narrow range, as Mesa's GLES reads a dmabuf that nothing else is said about.
    pub fn new(
        dev: &ash::Device,
        format: vk::Format,
        support: YuvSupport,
    ) -> Result<Self, RenderError> {
        let siting = if support.midpoint {
            vk::ChromaLocation::MIDPOINT
        } else {
            vk::ChromaLocation::COSITED_EVEN
        };
        let filter = if support.linear {
            vk::Filter::LINEAR
        } else {
            vk::Filter::NEAREST
        };
        let info = vk::SamplerYcbcrConversionCreateInfo::default()
            .format(format)
            .ycbcr_model(vk::SamplerYcbcrModelConversion::YCBCR_601)
            .ycbcr_range(vk::SamplerYcbcrRange::ITU_NARROW)
            .x_chroma_offset(siting)
            .y_chroma_offset(siting)
            .chroma_filter(filter);
        // SAFETY: the feature is on, and `support` is what the format offers.
        let conversion = unsafe { dev.create_sampler_ycbcr_conversion(&info, None) }
            .map_err(|e| vk_err("vkCreateSamplerYcbcrConversion", e))?;
        let mut with = vk::SamplerYcbcrConversionInfo::default().conversion(conversion);
        let info = vk::SamplerCreateInfo::default()
            .mag_filter(filter)
            .min_filter(filter)
            .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .push_next(&mut with);
        // SAFETY: as above.
        match unsafe { dev.create_sampler(&info, None) } {
            Ok(sampler) => Ok(Self {
                format,
                conversion,
                sampler,
            }),
            Err(e) => {
                // SAFETY: nothing uses the conversion.
                unsafe { dev.destroy_sampler_ycbcr_conversion(conversion, None) };
                Err(vk_err("vkCreateSampler", e))
            }
        }
    }

    /// # Safety
    ///
    /// No submitted work, pipeline or view may still use it.
    pub unsafe fn destroy(&self, dev: &ash::Device) {
        // SAFETY: the caller's promise.
        unsafe {
            dev.destroy_sampler(self.sampler, None);
            dev.destroy_sampler_ycbcr_conversion(self.conversion, None);
        }
    }
}

/// Makes an image over the dmabuf: a client's to sample, or a screen's to draw to.
pub(super) fn import(
    dev: &Device,
    desc: &DmabufDesc<'_>,
    key: &DmabufKey,
    target: bool,
) -> Result<Image, RenderError> {
    let refuse = |why: &str| {
        let code = desc.fourcc.to_le_bytes();
        RenderError::Backend(format!(
            "cannot import a {}x{} dmabuf {} with modifier {:#x}: {why}",
            desc.width,
            desc.height,
            String::from_utf8_lossy(&code),
            desc.modifier
        ))
    };
    let external = dev
        .external
        .as_ref()
        .ok_or_else(|| refuse("the device has no dmabuf import"))?;
    let format = known(desc.fourcc).ok_or_else(|| refuse("unknown format"))?;
    let offered = dev
        .dmabuf_formats
        .iter()
        .find(|f| {
            (f.fourcc, f.modifier) == (desc.fourcc, desc.modifier)
                && if target { f.target } else { f.sampled }
        })
        .ok_or_else(|| refuse("the device does not offer it"))?;
    if desc.planes.is_empty() || desc.planes.len() != offered.planes as usize {
        return Err(refuse("wrong number of planes"));
    }
    if desc.width == 0
        || desc.height == 0
        || desc.width > offered.max_size.0
        || desc.height > offered.max_size.1
    {
        return Err(refuse("bad size"));
    }
    if !key.one_buffer() {
        return Err(refuse("its planes are in different buffers"));
    }

    // A size of 0 is required here; the driver works it out.
    let planes: Vec<vk::SubresourceLayout> = desc
        .planes
        .iter()
        .map(|p| {
            vk::SubresourceLayout::default()
                .offset(u64::from(p.offset))
                .row_pitch(u64::from(p.stride))
        })
        .collect();
    let mut by_modifier = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
        .drm_format_modifier(desc.modifier)
        .plane_layouts(&planes);
    let mut handles = vk::ExternalMemoryImageCreateInfo::default()
        .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    let info = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(format.vk)
        .extent(vk::Extent3D {
            width: desc.width,
            height: desc.height,
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
        .usage(if target {
            vk::ImageUsageFlags::COLOR_ATTACHMENT
        } else {
            vk::ImageUsageFlags::SAMPLED
        })
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED)
        .push_next(&mut by_modifier)
        .push_next(&mut handles);
    let fd = desc.planes[0]
        .fd
        .try_clone_to_owned()
        .map_err(|e| RenderError::Backend(format!("dup of a dmabuf: {e}")))?;
    // SAFETY: the format, modifier, usage and size are among those the device offers.
    let raw = unsafe { dev.raw.create_image(&info, None) }
        .map_err(|e| vk_err("vkCreateImage for a dmabuf", e))?;
    let memory = match allocate(dev, external, raw, desc.planes[0].fd) {
        Ok(m) => m,
        Err(e) => {
            // SAFETY: nothing uses the image yet.
            unsafe { dev.raw.destroy_image(raw, None) };
            return Err(e);
        }
    };
    let conversion = dev.yuv_sampler(format.vk).map(|y| y.conversion);
    let mut through =
        vk::SamplerYcbcrConversionInfo::default().conversion(conversion.unwrap_or_default());
    let mut view_info = vk::ImageViewCreateInfo::default()
        .image(raw)
        .view_type(vk::ImageViewType::TYPE_2D)
        .format(format.vk)
        .subresource_range(COLOR_RANGE);
    if conversion.is_some() {
        view_info = view_info.push_next(&mut through);
    } else if format.no_alpha && !target {
        view_info = view_info.components(vk::ComponentMapping {
            a: vk::ComponentSwizzle::ONE,
            ..Default::default()
        });
    }
    // SAFETY: the memory was made for this image. Each failure frees what came before it.
    let view = unsafe {
        dev.raw
            .bind_image_memory(raw, memory, 0)
            .and_then(|()| dev.raw.create_image_view(&view_info, None))
    };
    match view {
        Ok(view) => Ok(Image {
            raw,
            view,
            memory,
            width: desc.width,
            height: desc.height,
            format: format.vk,
            kind: if target {
                ImageKind::Target
            } else {
                ImageKind::Texture
            },
            // A client's buffer holds its picture. What a screen's holds is not known.
            state: Cell::new(if target {
                ImageState::Undefined
            } else {
                ImageState::Foreign
            }),
            dmabuf: Some(fd),
        }),
        Err(e) => {
            // SAFETY: nothing uses the image yet.
            unsafe {
                dev.raw.destroy_image(raw, None);
                dev.raw.free_memory(memory, None);
            }
            Err(vk_err("a dmabuf's memory or view", e))
        }
    }
}

/// Imports the buffer behind `fd` as the memory of `image`.
fn allocate(
    dev: &Device,
    external: &super::device::External,
    image: vk::Image,
    fd: BorrowedFd<'_>,
) -> Result<vk::DeviceMemory, RenderError> {
    let kind = vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT;
    let mut of_fd = vk::MemoryFdPropertiesKHR::default();
    // SAFETY: `fd` is an open dmabuf; a wrong one is an error.
    unsafe {
        external
            .memory_fd
            .get_memory_fd_properties(kind, fd.as_raw_fd(), &mut of_fd)
    }
    .map_err(|e| vk_err("vkGetMemoryFdPropertiesKHR", e))?;
    // SAFETY: the image is alive.
    let req = unsafe { dev.raw.get_image_memory_requirements(image) };
    let bits = req.memory_type_bits & of_fd.memory_type_bits;
    let index = dev
        .memory_type(bits, vk::MemoryPropertyFlags::empty())
        .ok_or_else(|| RenderError::Backend("no Vulkan memory type for a dmabuf".to_string()))?;
    // SAFETY: seeking a dmabuf only reports its size.
    let size = unsafe { libc::lseek(fd.as_raw_fd(), 0, libc::SEEK_END) };
    if u64::try_from(size).is_ok_and(|have| have < req.size) {
        return Err(RenderError::Backend(format!(
            "a dmabuf of {size} bytes is too small for its image of {}",
            req.size
        )));
    }
    let owned = fd
        .try_clone_to_owned()
        .map_err(|e| RenderError::Backend(format!("dup of a dmabuf: {e}")))?
        .into_raw_fd();
    let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
    let mut import = vk::ImportMemoryFdInfoKHR::default()
        .handle_type(kind)
        .fd(owned);
    let info = vk::MemoryAllocateInfo::default()
        .allocation_size(req.size)
        .memory_type_index(index)
        .push_next(&mut dedicated)
        .push_next(&mut import);
    // SAFETY: the type is one both the image and the fd allow.
    unsafe { dev.raw.allocate_memory(&info, None) }.map_err(|e| {
        // SAFETY: a failed import leaves the fd with us.
        drop(unsafe { OwnedFd::from_raw_fd(owned) });
        vk_err("import of a dmabuf's memory", e)
    })
}

/// `struct dma_buf_export_sync_file` and `dma_buf_import_sync_file`.
#[repr(C)]
struct SyncFileArg {
    flags: u32,
    fd: i32,
}

/// `DMA_BUF_IOCTL_EXPORT_SYNC_FILE`: `_IOWR('b', 2, 8 bytes)`.
const EXPORT_SYNC_FILE: u32 = 0xC008_6202;
/// `DMA_BUF_IOCTL_IMPORT_SYNC_FILE`: `_IOW('b', 3, 8 bytes)`.
const IMPORT_SYNC_FILE: u32 = 0x4008_6203;

/// What we are about to do, or did, with a dmabuf.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub(super) enum Use {
    Read = 1,
    Write = 2,
}

/// How long the CPU waits for a buffer whose fences cannot be handed to the GPU.
const CPU_WAIT: Duration = Duration::from_secs(1);

/// The fence `usage` of the dmabuf has to wait for, or `None` when it may start now. When the
/// kernel gives none out, this waits for the buffer itself.
pub(super) fn fence_before(dmabuf: BorrowedFd<'_>, usage: Use) -> Option<OwnedFd> {
    let mut arg = SyncFileArg {
        flags: usage as u32,
        fd: -1,
    };
    // SAFETY: the kernel reads and writes `arg`, which has the ioctl's layout.
    let ret = unsafe {
        libc::ioctl(
            dmabuf.as_raw_fd(),
            EXPORT_SYNC_FILE as libc::Ioctl,
            &raw mut arg,
        )
    };
    if ret == 0 && arg.fd >= 0 {
        // SAFETY: the kernel made this fd for us.
        let fence = unsafe { OwnedFd::from_raw_fd(arg.fd) };
        return (!wait(&fence, libc::POLLIN, Duration::ZERO)).then_some(fence);
    }
    let events = match usage {
        Use::Read => libc::POLLIN,
        Use::Write => libc::POLLOUT,
    };
    if !wait(&dmabuf, events, CPU_WAIT) {
        tracing::warn!("a dmabuf was still in use after {CPU_WAIT:?}");
    }
    None
}

/// Makes others wait for `fence` before they touch what we used. `false` when the kernel refuses.
pub(super) fn fence_after(dmabuf: BorrowedFd<'_>, usage: Use, fence: BorrowedFd<'_>) -> bool {
    let arg = SyncFileArg {
        flags: usage as u32,
        fd: fence.as_raw_fd(),
    };
    // SAFETY: the kernel only reads `arg`, which has the ioctl's layout.
    unsafe {
        libc::ioctl(
            dmabuf.as_raw_fd(),
            IMPORT_SYNC_FILE as libc::Ioctl,
            &raw const arg,
        ) == 0
    }
}

/// Whether `fd` becomes ready within `limit`.
pub(super) fn wait(fd: &impl AsRawFd, events: i16, limit: Duration) -> bool {
    let mut poll = libc::pollfd {
        fd: fd.as_raw_fd(),
        events,
        revents: 0,
    };
    // SAFETY: one valid pollfd.
    unsafe { libc::poll(&raw mut poll, 1, limit.as_millis() as libc::c_int) > 0 }
}
