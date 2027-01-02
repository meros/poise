//! Images over dmabufs of clients and screens, and the sync_files that order them with other users.
//!
//! The rules this follows, with where they come from, are in `docs/internals/RENDERING.md`.

use std::cell::Cell;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd};
use std::time::Duration;

use ash::vk;
use poise_buffer::{Dmabuf, Fence, Format, Fourcc, Modifier, dmabuf};
use poise_math::YuvCoding;

use super::device::{COLOR_RANGE, Device, Image, ImageKind, ImageState, Plane};
use super::vk_err;
use crate::backend::RenderError;
use crate::driver_time::driver_call;

/// A format and layout that the device can import.
#[derive(Debug, Clone, Copy)]
pub(super) struct Importable {
    pub(super) format: Format,
    /// Clients may use it for their buffers.
    pub(super) sampled: bool,
    /// The renderer can draw a screen into it.
    pub(super) target: bool,
    planes: u32,
    max_size: (u32, u32),
}

struct Known {
    fourcc: Fourcc,
    vk: vk::Format,
    /// The alpha bits hold nothing.
    no_alpha: bool,
}

const fn known_as(fourcc: Fourcc, vk: vk::Format, no_alpha: bool) -> Known {
    Known {
        fourcc,
        vk,
        no_alpha,
    }
}

/// DRM names a format from its highest bit down, and Vulkan's unpacked formats from the first byte.
const FORMATS: [Known; 13] = [
    known_as(Fourcc::Argb8888, vk::Format::B8G8R8A8_UNORM, false),
    known_as(Fourcc::Xrgb8888, vk::Format::B8G8R8A8_UNORM, true),
    known_as(Fourcc::Abgr8888, vk::Format::R8G8B8A8_UNORM, false),
    known_as(Fourcc::Xbgr8888, vk::Format::R8G8B8A8_UNORM, true),
    known_as(
        Fourcc::Argb2101010,
        vk::Format::A2R10G10B10_UNORM_PACK32,
        false,
    ),
    known_as(
        Fourcc::Xrgb2101010,
        vk::Format::A2R10G10B10_UNORM_PACK32,
        true,
    ),
    known_as(
        Fourcc::Abgr2101010,
        vk::Format::A2B10G10R10_UNORM_PACK32,
        false,
    ),
    known_as(
        Fourcc::Xbgr2101010,
        vk::Format::A2B10G10R10_UNORM_PACK32,
        true,
    ),
    known_as(
        Fourcc::Abgr16161616f,
        vk::Format::R16G16B16A16_SFLOAT,
        false,
    ),
    known_as(Fourcc::Xbgr16161616f, vk::Format::R16G16B16A16_SFLOAT, true),
    known_as(Fourcc::Rgb565, vk::Format::R5G6B5_UNORM_PACK16, true),
    known_as(Fourcc::Nv12, NV12, true),
    known_as(Fourcc::P010, P010, true),
];

const NV12: vk::Format = vk::Format::G8_B8R8_2PLANE_420_UNORM;
const P010: vk::Format = vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16;

/// The formats of the brightness and the colour of a video format. Each plane is an image of its own,
/// as in Mesa's GLES. The sampler conversions of Vulkan are no way: Intel has none for P010, and
/// Lavapipe none with the colour in the middle.
fn plane_formats(format: vk::Format) -> Option<[vk::Format; 2]> {
    match format {
        NV12 => Some([vk::Format::R8_UNORM, vk::Format::R8G8_UNORM]),
        P010 => Some([vk::Format::R16_UNORM, vk::Format::R16G16_UNORM]),
        _ => None,
    }
}

fn known(fourcc: Fourcc) -> Option<&'static Known> {
    FORMATS.iter().find(|f| f.fourcc == fourcc)
}

/// The Vulkan format of an RGB `fourcc` with four bytes a pixel, for `wl_shm`.
pub(super) fn shm_format(fourcc: Fourcc) -> Option<vk::Format> {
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

/// What the device can import, for each format Poise knows.
///
/// # Safety
///
/// `physical` belongs to `instance` and has the dmabuf extensions.
pub(super) unsafe fn probe(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
) -> Vec<Importable> {
    use vk::FormatFeatureFlags2 as F;
    let mut out = Vec::new();
    for format in &FORMATS {
        // SAFETY: the caller's promise.
        let modifiers = unsafe { modifiers(instance, physical, format.vk) };
        // A video buffer's modifiers are those that also work for each of its planes.
        let planes = plane_formats(format.vk).map(|planes| {
            // SAFETY: as above.
            planes.map(|p| (p, unsafe { self::modifiers(instance, physical, p) }))
        });
        for m in modifiers {
            let features = m.drm_format_modifier_tiling_features;
            let sample = F::SAMPLED_IMAGE | F::SAMPLED_IMAGE_FILTER_LINEAR;
            // SAFETY: as above.
            let max = |format, usage| unsafe {
                importable(instance, physical, format, m.drm_format_modifier, usage)
            };
            let (sampled, target) = if let Some(planes) = &planes {
                let [y, c] = planes.each_ref().map(|(format, modifiers)| {
                    modifiers
                        .iter()
                        .any(|p| {
                            p.drm_format_modifier == m.drm_format_modifier
                                && p.drm_format_modifier_plane_count == 1
                                && p.drm_format_modifier_tiling_features.contains(sample)
                        })
                        .then(|| max(*format, vk::ImageUsageFlags::SAMPLED))
                        .flatten()
                });
                let both = m.drm_format_modifier_plane_count == 2 && c.is_some();
                (y.filter(|_| both), None)
            } else {
                let on = |feature, usage| {
                    features
                        .contains(feature)
                        .then(|| max(format.vk, usage))
                        .flatten()
                };
                (
                    on(sample, vk::ImageUsageFlags::SAMPLED),
                    on(F::COLOR_ATTACHMENT, vk::ImageUsageFlags::COLOR_ATTACHMENT),
                )
            };
            let Some(max_size) = sampled.or(target) else {
                continue;
            };
            out.push(Importable {
                format: Format {
                    code: format.fourcc,
                    modifier: m.drm_format_modifier.into(),
                },
                sampled: sampled.is_some(),
                target: target.is_some(),
                planes: m.drm_format_modifier_plane_count,
                max_size,
            });
        }
    }
    out
}

/// The linear ones of `formats` once more, without the name, to draw into: planes that name no layouts
/// show such buffers, and the kernel made them linear. An app's could have any layout, so none is read.
pub(super) fn unnamed(formats: &[Importable]) -> Vec<Importable> {
    let linear = formats
        .iter()
        .filter(|f| f.target && f.format.modifier == Modifier::Linear);
    let unnamed = linear.map(|f| Importable {
        format: Format {
            modifier: Modifier::Invalid,
            ..f.format
        },
        sampled: false,
        ..*f
    });
    unnamed.collect()
}

/// The modifiers the driver knows for `format`, with what each can do.
///
/// # Safety
///
/// As [`probe`].
unsafe fn modifiers(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
    format: vk::Format,
) -> Vec<vk::DrmFormatModifierProperties2EXT> {
    let mut list = vk::DrmFormatModifierPropertiesList2EXT::default();
    let mut props = vk::FormatProperties2::default().push_next(&mut list);
    // SAFETY: the caller's promise. The first call counts, the second fills as many.
    unsafe {
        instance.get_physical_device_format_properties2(physical, format, &mut props);
    }
    let count = list.drm_format_modifier_count as usize;
    let mut modifiers = vec![vk::DrmFormatModifierProperties2EXT::default(); count];
    let mut list = vk::DrmFormatModifierPropertiesList2EXT::default()
        .drm_format_modifier_properties(&mut modifiers);
    let mut props = vk::FormatProperties2::default().push_next(&mut list);
    // SAFETY: as above.
    unsafe {
        instance.get_physical_device_format_properties2(physical, format, &mut props);
    }
    modifiers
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

/// Makes an image over the dmabuf: a client's to sample, or a screen's to draw to.
pub(super) fn import(
    dev: &Device,
    dmabuf: &Dmabuf,
    coding: YuvCoding,
    target: bool,
) -> Result<Image, RenderError> {
    let size = dmabuf.size();
    let Format { code, modifier } = dmabuf.format();
    let refuse = |why: &str| {
        RenderError::Backend(format!(
            "cannot import a {}x{} dmabuf {code} with modifier {:#x}: {why}",
            size.0,
            size.1,
            u64::from(modifier)
        ))
    };
    let format = known(code).ok_or_else(|| refuse("unknown format"))?;
    let offered = (dev.dmabuf_formats.iter())
        .find(|f| f.format == dmabuf.format())
        .ok_or_else(|| refuse("the device does not offer it"))?;
    // Only software offers a layout without a name ([`unnamed`]).
    let modifier = match modifier {
        Modifier::Invalid => Modifier::Linear,
        named => named,
    };
    if target && !offered.target {
        return Err(refuse("the driver only reads it"));
    }
    if !target && !offered.sampled {
        return Err(refuse("the driver does not read it"));
    }
    let planes = dmabuf.planes();
    if planes.len() != offered.planes as usize {
        return Err(refuse("wrong number of planes"));
    }
    if size.0 == 0 || size.1 == 0 || size.0 > offered.max_size.0 || size.1 > offered.max_size.1 {
        return Err(refuse("bad size"));
    }
    if !dmabuf.is_in_one_memory() {
        return Err(refuse("its planes are in different buffers"));
    }

    let fd = planes[0]
        .fd
        .try_clone()
        .map_err(|e| RenderError::Backend(format!("dup of a dmabuf: {e}")))?;
    let modifier = u64::from(modifier);
    let (image, chroma) = if let Some([y, c]) = plane_formats(format.vk) {
        let y = import_plane(dev, y, size, modifier, &planes[..1], target, false)?;
        let half = (size.0.div_ceil(2), size.1.div_ceil(2));
        match import_plane(dev, c, half, modifier, &planes[1..], target, false) {
            Ok(c) => (y, Some(c)),
            Err(e) => {
                // SAFETY: nothing uses the plane yet.
                unsafe { dev.destroy_plane(y) };
                return Err(e);
            }
        }
    } else {
        let no_alpha = format.no_alpha && !target;
        (
            import_plane(dev, format.vk, size, modifier, planes, target, no_alpha)?,
            None,
        )
    };
    Ok(Image {
        raw: image.raw,
        view: image.view,
        memory: image.memory,
        chroma,
        coding,
        width: size.0,
        height: size.1,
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
    })
}

/// Makes an image over `planes`, which lie in one buffer. The format, modifier, usage and size are
/// among those the device offers.
fn import_plane(
    dev: &Device,
    format: vk::Format,
    (width, height): (u32, u32),
    modifier: u64,
    planes: &[dmabuf::Plane],
    target: bool,
    no_alpha: bool,
) -> Result<Plane, RenderError> {
    let external = dev
        .external
        .as_ref()
        .ok_or_else(|| RenderError::Backend("the device has no dmabuf import".to_string()))?;
    // A size of 0 is required here; the driver works it out.
    let layouts: Vec<vk::SubresourceLayout> = planes
        .iter()
        .map(|p| {
            vk::SubresourceLayout::default()
                .offset(u64::from(p.offset))
                .row_pitch(u64::from(p.stride))
        })
        .collect();
    let mut by_modifier = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
        .drm_format_modifier(modifier)
        .plane_layouts(&layouts);
    let mut handles = vk::ExternalMemoryImageCreateInfo::default()
        .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    let info = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(format)
        .extent(vk::Extent3D {
            width,
            height,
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
    // SAFETY: the caller's promise.
    let raw = unsafe { dev.raw.create_image(&info, None) }
        .map_err(|e| vk_err("vkCreateImage for a dmabuf", e))?;
    let memory = match allocate(dev, external, raw, planes[0].fd.as_fd()) {
        Ok(m) => m,
        Err(e) => {
            // SAFETY: nothing uses the image yet.
            unsafe { dev.raw.destroy_image(raw, None) };
            return Err(e);
        }
    };
    let mut view_info = vk::ImageViewCreateInfo::default()
        .image(raw)
        .view_type(vk::ImageViewType::TYPE_2D)
        .format(format)
        .subresource_range(COLOR_RANGE);
    if no_alpha {
        view_info = view_info.components(vk::ComponentMapping {
            a: vk::ComponentSwizzle::ONE,
            ..Default::default()
        });
    }
    // SAFETY: the memory was made for this image. Each failure frees what came before it.
    unsafe {
        dev.raw
            .bind_image_memory(raw, memory, 0)
            .and_then(|()| dev.raw.create_image_view(&view_info, None))
            .map(|view| Plane { raw, view, memory })
            .map_err(|e| {
                dev.raw.destroy_image(raw, None);
                dev.raw.free_memory(memory, None);
                vk_err("a dmabuf's memory or view", e)
            })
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
    driver_call("vkGetMemoryFdPropertiesKHR", || unsafe {
        external
            .memory_fd
            .get_memory_fd_properties(kind, fd.as_raw_fd(), &mut of_fd)
    })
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
    driver_call("import of a dmabuf (vkAllocateMemory)", || unsafe {
        dev.raw.allocate_memory(&info, None)
    })
    .map_err(|e| {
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
pub(super) fn fence_before(dmabuf: BorrowedFd<'_>, usage: Use) -> Option<Fence> {
    let mut arg = SyncFileArg {
        flags: usage as u32,
        fd: -1,
    };
    // SAFETY: the kernel reads and writes `arg`, which has the ioctl's layout.
    let ret = driver_call("DMA_BUF_IOCTL_EXPORT_SYNC_FILE", || unsafe {
        libc::ioctl(
            dmabuf.as_raw_fd(),
            EXPORT_SYNC_FILE as libc::Ioctl,
            &raw mut arg,
        )
    });
    if ret == 0 && arg.fd >= 0 {
        // SAFETY: the kernel made this fd for us.
        let fence = Fence::from(unsafe { OwnedFd::from_raw_fd(arg.fd) });
        return (!fence.is_signaled()).then_some(fence);
    }
    let events = match usage {
        Use::Read => libc::POLLIN,
        Use::Write => libc::POLLOUT,
    };
    if !driver_call("poll of a dmabuf", || wait(&dmabuf, events, CPU_WAIT)) {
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
    driver_call("DMA_BUF_IOCTL_IMPORT_SYNC_FILE", || unsafe {
        libc::ioctl(
            dmabuf.as_raw_fd(),
            IMPORT_SYNC_FILE as libc::Ioctl,
            &raw const arg,
        ) == 0
    })
}

/// Whether `fd` becomes ready within `limit`.
fn wait(fd: &impl AsRawFd, events: i16, limit: Duration) -> bool {
    let mut poll = libc::pollfd {
        fd: fd.as_raw_fd(),
        events,
        revents: 0,
    };
    // SAFETY: one valid pollfd.
    unsafe { libc::poll(&raw mut poll, 1, limit.as_millis() as libc::c_int) > 0 }
}
