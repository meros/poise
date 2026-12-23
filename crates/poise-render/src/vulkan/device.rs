//! The Vulkan instance, device and queue, and what is allocated from them.

use std::cell::Cell;
use std::ffi::{CStr, c_void};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering};

use ash::{khr, vk};
use tracing::warn;

use super::{VulkanCapabilities, VulkanDevicePreference, vk_err};
use crate::backend::RenderError;

const VALIDATION_LAYER: &CStr = c"VK_LAYER_KHRONOS_validation";

/// Extensions the renderer cannot draw without. Both are core in Vulkan 1.4.
const REQUIRED_EXTENSIONS: [&CStr; 2] = [
    khr::push_descriptor::NAME,
    khr::dynamic_rendering_local_read::NAME,
];

/// Messages the validation layer reported, for tests.
#[derive(Default)]
struct ValidationLog {
    messages: AtomicUsize,
}

/// Owns the instance and the device; everything made from them must be destroyed first.
pub(super) struct Device {
    pub raw: ash::Device,
    pub push: khr::push_descriptor::Device,
    pub queue: vk::Queue,
    pub queue_family: u32,
    pub capabilities: VulkanCapabilities,
    memory: vk::PhysicalDeviceMemoryProperties,
    /// Render targets made so far.
    targets_made: Cell<u64>,
    /// Alignment of a uniform block's offset.
    pub uniform_align: u64,
    messenger: Option<(ash::ext::debug_utils::Instance, vk::DebugUtilsMessengerEXT)>,
    validation: Option<Box<ValidationLog>>,
    instance: ash::Instance,
    /// Keeps the loader library mapped.
    _entry: ash::Entry,
}

struct Candidate {
    physical: vk::PhysicalDevice,
    queue_family: u32,
    capabilities: VulkanCapabilities,
    uniform_align: u64,
    score: u32,
}

impl Device {
    pub fn new(pref: VulkanDevicePreference, validation: bool) -> Result<Self, RenderError> {
        // SAFETY: the loader is a normal library; nothing else of this process unloads it.
        let entry = unsafe { ash::Entry::load() }
            .map_err(|e| RenderError::Backend(format!("no Vulkan loader: {e}")))?;
        let (instance, messenger, log) = create_instance(&entry, validation)?;
        let made = Self::open(&instance, pref);
        let (raw, chosen) = match made {
            Ok(v) => v,
            Err(err) => {
                // SAFETY: nothing made from the instance is left but the messenger.
                unsafe {
                    if let Some((ext, m)) = &messenger {
                        ext.destroy_debug_utils_messenger(*m, None);
                    }
                    instance.destroy_instance(None);
                }
                return Err(err);
            }
        };
        // SAFETY: the queue family has a queue, which `open` asked for.
        let queue = unsafe { raw.get_device_queue(chosen.queue_family, 0) };
        // SAFETY: `physical` belongs to this instance.
        let memory = unsafe { instance.get_physical_device_memory_properties(chosen.physical) };
        Ok(Self {
            push: khr::push_descriptor::Device::new(&instance, &raw),
            raw,
            queue,
            queue_family: chosen.queue_family,
            capabilities: chosen.capabilities,
            memory,
            targets_made: Cell::new(0),
            uniform_align: chosen.uniform_align,
            messenger,
            validation: log,
            instance,
            _entry: entry,
        })
    }

    /// Picks a physical device and opens it.
    fn open(
        instance: &ash::Instance,
        pref: VulkanDevicePreference,
    ) -> Result<(ash::Device, Candidate), RenderError> {
        // SAFETY: plain queries on a live instance.
        let devices = unsafe { instance.enumerate_physical_devices() }
            .map_err(|e| vk_err("vkEnumeratePhysicalDevices", e))?;
        let chosen = devices
            .into_iter()
            .filter_map(|p| candidate(instance, p, pref))
            .max_by_key(|c| c.score)
            .ok_or_else(|| {
                RenderError::Backend(format!(
                    "no Vulkan 1.3 device with push descriptors, dynamic rendering local read and \
                     RGBA16F targets for {pref:?}"
                ))
            })?;

        let priorities = [1.0f32];
        let queues = [vk::DeviceQueueCreateInfo::default()
            .queue_family_index(chosen.queue_family)
            .queue_priorities(&priorities)];
        let extensions = REQUIRED_EXTENSIONS.map(CStr::as_ptr);
        let mut core13 = vk::PhysicalDeviceVulkan13Features::default()
            .dynamic_rendering(true)
            .synchronization2(true)
            // `discard` compiles to a demote; every 1.3 device has it.
            .shader_demote_to_helper_invocation(true);
        let mut local_read = vk::PhysicalDeviceDynamicRenderingLocalReadFeaturesKHR::default()
            .dynamic_rendering_local_read(true);
        let info = vk::DeviceCreateInfo::default()
            .queue_create_infos(&queues)
            .enabled_extension_names(&extensions)
            .push_next(&mut core13)
            .push_next(&mut local_read);
        // SAFETY: `candidate` checked that the device has these extensions and features.
        let raw = unsafe { instance.create_device(chosen.physical, &info, None) }
            .map_err(|e| vk_err("vkCreateDevice", e))?;
        Ok((raw, chosen))
    }

    /// Render targets made so far; a steady frame makes none.
    pub fn targets_made(&self) -> u64 {
        self.targets_made.get()
    }

    /// Messages of the validation layer so far; `None` when it is not on.
    pub fn validation_messages(&self) -> Option<usize> {
        self.validation
            .as_ref()
            .map(|l| l.messages.load(Ordering::Relaxed))
    }

    fn memory_type(&self, bits: u32, want: vk::MemoryPropertyFlags) -> Option<u32> {
        (0..self.memory.memory_type_count).find(|&i| {
            bits & (1 << i) != 0
                && self.memory.memory_types[i as usize]
                    .property_flags
                    .contains(want)
        })
    }

    fn allocate(
        &self,
        req: vk::MemoryRequirements,
        wants: &[vk::MemoryPropertyFlags],
    ) -> Result<vk::DeviceMemory, RenderError> {
        let index = wants
            .iter()
            .find_map(|w| self.memory_type(req.memory_type_bits, *w))
            .ok_or_else(|| RenderError::Backend(format!("no Vulkan memory type for {wants:?}")))?;
        let info = vk::MemoryAllocateInfo::default()
            .allocation_size(req.size)
            .memory_type_index(index);
        // SAFETY: the index is one of this device's memory types.
        unsafe { self.raw.allocate_memory(&info, None) }.map_err(|e| vk_err("vkAllocateMemory", e))
    }

    /// An image the GPU samples, and also draws to with `target`.
    pub fn create_image(
        &self,
        width: u32,
        height: u32,
        format: vk::Format,
        kind: ImageKind,
    ) -> Result<Image, RenderError> {
        let usage = vk::ImageUsageFlags::SAMPLED
            | vk::ImageUsageFlags::TRANSFER_DST
            | match kind {
                ImageKind::Texture => vk::ImageUsageFlags::empty(),
                ImageKind::Target => {
                    vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC
                }
                ImageKind::Scene => {
                    vk::ImageUsageFlags::COLOR_ATTACHMENT
                        | vk::ImageUsageFlags::INPUT_ATTACHMENT
                        | vk::ImageUsageFlags::TRANSFER_SRC
                }
            };
        if kind != ImageKind::Texture {
            self.targets_made.set(self.targets_made.get() + 1);
        }
        let (width, height) = (width.max(1), height.max(1));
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
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        // SAFETY: valid create infos on a live device; each failure frees what came before it.
        unsafe {
            let raw = self
                .raw
                .create_image(&info, None)
                .map_err(|e| vk_err("vkCreateImage", e))?;
            let memory = match self.allocate(
                self.raw.get_image_memory_requirements(raw),
                &[
                    vk::MemoryPropertyFlags::DEVICE_LOCAL,
                    vk::MemoryPropertyFlags::empty(),
                ],
            ) {
                Ok(m) => m,
                Err(e) => {
                    self.raw.destroy_image(raw, None);
                    return Err(e);
                }
            };
            let view_info = vk::ImageViewCreateInfo::default()
                .image(raw)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(format)
                .subresource_range(COLOR_RANGE);
            let view = self
                .raw
                .bind_image_memory(raw, memory, 0)
                .and_then(|()| self.raw.create_image_view(&view_info, None));
            match view {
                Ok(view) => Ok(Image {
                    raw,
                    view,
                    memory,
                    width,
                    height,
                    format,
                    kind,
                    state: Cell::new(ImageState::Undefined),
                }),
                Err(e) => {
                    self.raw.destroy_image(raw, None);
                    self.raw.free_memory(memory, None);
                    Err(vk_err("image memory or view", e))
                }
            }
        }
    }

    /// # Safety
    ///
    /// No submitted work may still use the image.
    pub unsafe fn destroy_image(&self, image: Image) {
        // SAFETY: the caller's promise; the handles are owned by `image`.
        unsafe {
            self.raw.destroy_image_view(image.view, None);
            self.raw.destroy_image(image.raw, None);
            self.raw.free_memory(image.memory, None);
        }
    }

    /// A buffer the CPU writes or reads, mapped for its whole life.
    pub fn create_buffer(
        &self,
        size: u64,
        usage: vk::BufferUsageFlags,
        readback: bool,
    ) -> Result<Buffer, RenderError> {
        let info = vk::BufferCreateInfo::default()
            .size(size.max(16))
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        let coherent =
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        // Reading uncached memory with the CPU is very slow.
        let wants = if readback {
            [coherent | vk::MemoryPropertyFlags::HOST_CACHED, coherent]
        } else {
            [coherent, coherent]
        };
        // SAFETY: as in `create_image`.
        unsafe {
            let raw = self
                .raw
                .create_buffer(&info, None)
                .map_err(|e| vk_err("vkCreateBuffer", e))?;
            let memory = match self.allocate(self.raw.get_buffer_memory_requirements(raw), &wants) {
                Ok(m) => m,
                Err(e) => {
                    self.raw.destroy_buffer(raw, None);
                    return Err(e);
                }
            };
            let mapped = self.raw.bind_buffer_memory(raw, memory, 0).and_then(|()| {
                self.raw
                    .map_memory(memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())
            });
            match mapped {
                Ok(ptr) => Ok(Buffer {
                    raw,
                    memory,
                    mapped: NonNull::new(ptr.cast()).expect("mapped memory is not null"),
                    size: size.max(16),
                }),
                Err(e) => {
                    self.raw.destroy_buffer(raw, None);
                    self.raw.free_memory(memory, None);
                    Err(vk_err("buffer memory", e))
                }
            }
        }
    }

    /// # Safety
    ///
    /// No submitted work may still use the buffer.
    pub unsafe fn destroy_buffer(&self, buffer: Buffer) {
        // SAFETY: the caller's promise; freeing the memory unmaps it.
        unsafe {
            self.raw.destroy_buffer(buffer.raw, None);
            self.raw.free_memory(buffer.memory, None);
        }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: the renderer destroyed everything it made from the device before this.
        unsafe {
            self.raw.destroy_device(None);
            if let Some((ext, m)) = &self.messenger {
                ext.destroy_debug_utils_messenger(*m, None);
            }
            self.instance.destroy_instance(None);
        }
    }
}

pub(super) const COLOR_RANGE: vk::ImageSubresourceRange = vk::ImageSubresourceRange {
    aspect_mask: vk::ImageAspectFlags::COLOR,
    base_mip_level: 0,
    level_count: 1,
    base_array_layer: 0,
    layer_count: 1,
};

pub(super) const COLOR_LAYER: vk::ImageSubresourceLayers = vk::ImageSubresourceLayers {
    aspect_mask: vk::ImageAspectFlags::COLOR,
    mip_level: 0,
    base_array_layer: 0,
    layer_count: 1,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ImageKind {
    /// Only sampled: client buffers, the glyph atlas.
    Texture,
    /// Drawn to, then sampled or copied.
    Target,
    /// Like `Target`, and the shaders of translucent sRGB clients read it while drawing to it.
    Scene,
}

/// What the GPU last used an image for; it decides the next barrier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ImageState {
    Undefined,
    Target,
    Sampled,
    CopySrc,
    CopyDst,
}

pub(super) struct Image {
    pub raw: vk::Image,
    pub view: vk::ImageView,
    memory: vk::DeviceMemory,
    pub width: u32,
    pub height: u32,
    pub format: vk::Format,
    pub kind: ImageKind,
    pub state: Cell<ImageState>,
}

impl Image {
    /// Bytes of its pixels.
    pub fn bytes(&self) -> u64 {
        let pixel = match self.format {
            vk::Format::R32G32B32A32_SFLOAT => 16,
            vk::Format::R16G16B16A16_SFLOAT => 8,
            _ => 4,
        };
        u64::from(self.width) * u64::from(self.height) * pixel
    }

    pub fn extent(&self) -> vk::Extent2D {
        vk::Extent2D {
            width: self.width,
            height: self.height,
        }
    }

    pub fn sync(&self, state: ImageState) -> (vk::PipelineStageFlags2, vk::AccessFlags2) {
        use vk::{AccessFlags2 as A, PipelineStageFlags2 as S};
        match state {
            ImageState::Undefined => (S::NONE, A::NONE),
            ImageState::Target => (
                S::COLOR_ATTACHMENT_OUTPUT | S::FRAGMENT_SHADER,
                A::COLOR_ATTACHMENT_READ
                    | A::COLOR_ATTACHMENT_WRITE
                    | if self.kind == ImageKind::Scene {
                        A::INPUT_ATTACHMENT_READ
                    } else {
                        A::NONE
                    },
            ),
            ImageState::Sampled => (S::FRAGMENT_SHADER, A::SHADER_SAMPLED_READ),
            ImageState::CopySrc => (S::COPY, A::TRANSFER_READ),
            ImageState::CopyDst => (S::COPY | S::CLEAR, A::TRANSFER_WRITE),
        }
    }

    pub fn layout(&self, state: ImageState) -> vk::ImageLayout {
        match state {
            ImageState::Undefined => vk::ImageLayout::UNDEFINED,
            ImageState::Target if self.kind == ImageKind::Scene => {
                vk::ImageLayout::RENDERING_LOCAL_READ_KHR
            }
            ImageState::Target => vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            ImageState::Sampled => vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            ImageState::CopySrc => vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            ImageState::CopyDst => vk::ImageLayout::TRANSFER_DST_OPTIMAL,
        }
    }
}

pub(super) struct Buffer {
    pub raw: vk::Buffer,
    memory: vk::DeviceMemory,
    mapped: NonNull<u8>,
    pub size: u64,
}

// SAFETY: the mapping belongs to this buffer alone and is only reached through it.
unsafe impl Send for Buffer {}

impl Buffer {
    /// The mapped bytes. The GPU must not be using the part that is read or written.
    pub fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: mapped for the buffer's life with at least `size` bytes; `&mut self` keeps other
        // CPU accesses out.
        unsafe { std::slice::from_raw_parts_mut(self.mapped.as_ptr(), self.size as usize) }
    }
}

type OpenInstance = (ash::Instance, Option<Messenger>, Option<Box<ValidationLog>>);
type Messenger = (ash::ext::debug_utils::Instance, vk::DebugUtilsMessengerEXT);

fn create_instance(entry: &ash::Entry, validation: bool) -> Result<OpenInstance, RenderError> {
    // SAFETY: plain queries on the loader.
    let version = unsafe { entry.try_enumerate_instance_version() }
        .map_err(|e| vk_err("vkEnumerateInstanceVersion", e))?
        .unwrap_or(vk::API_VERSION_1_0);
    if version < vk::API_VERSION_1_3 {
        return Err(RenderError::Backend(
            "the Vulkan loader is older than 1.3".to_string(),
        ));
    }
    if validation {
        // SAFETY: a plain query.
        let layers = unsafe { entry.enumerate_instance_layer_properties() }
            .map_err(|e| vk_err("vkEnumerateInstanceLayerProperties", e))?;
        if !layers
            .iter()
            .any(|l| l.layer_name_as_c_str() == Ok(VALIDATION_LAYER))
        {
            return Err(RenderError::Backend(
                "the Vulkan validation layer is not installed".to_string(),
            ));
        }
    }
    let app = vk::ApplicationInfo::default()
        .application_name(c"poise")
        .engine_name(c"poise-render")
        .api_version(vk::API_VERSION_1_3);
    let layers = [VALIDATION_LAYER.as_ptr()];
    let extensions = [ash::ext::debug_utils::NAME.as_ptr()];
    let checks = [vk::ValidationFeatureEnableEXT::SYNCHRONIZATION_VALIDATION];
    let mut features = vk::ValidationFeaturesEXT::default().enabled_validation_features(&checks);
    let mut info = vk::InstanceCreateInfo::default().application_info(&app);
    if validation {
        info = info
            .enabled_layer_names(&layers)
            .enabled_extension_names(&extensions)
            .push_next(&mut features);
    }
    // SAFETY: the layer and its extension were found above.
    let instance =
        unsafe { entry.create_instance(&info, None) }.map_err(|e| vk_err("vkCreateInstance", e))?;
    if !validation {
        return Ok((instance, None, None));
    }
    let log = Box::new(ValidationLog::default());
    let user: *const ValidationLog = &raw const *log;
    let messenger = vk::DebugUtilsMessengerCreateInfoEXT::default()
        .message_severity(
            vk::DebugUtilsMessageSeverityFlagsEXT::ERROR
                | vk::DebugUtilsMessageSeverityFlagsEXT::WARNING,
        )
        .message_type(vk::DebugUtilsMessageTypeFlagsEXT::VALIDATION)
        .pfn_user_callback(Some(on_validation))
        .user_data(user.cast_mut().cast());
    let ext = ash::ext::debug_utils::Instance::new(entry, &instance);
    // SAFETY: `log` is boxed and lives in the `Device` until after the messenger is destroyed.
    match unsafe { ext.create_debug_utils_messenger(&messenger, None) } {
        Ok(m) => Ok((instance, Some((ext, m)), Some(log))),
        Err(e) => {
            // SAFETY: nothing was made from the instance.
            unsafe { instance.destroy_instance(None) };
            Err(vk_err("vkCreateDebugUtilsMessengerEXT", e))
        }
    }
}

unsafe extern "system" fn on_validation(
    _severity: vk::DebugUtilsMessageSeverityFlagsEXT,
    _kind: vk::DebugUtilsMessageTypeFlagsEXT,
    data: *const vk::DebugUtilsMessengerCallbackDataEXT<'_>,
    user: *mut c_void,
) -> vk::Bool32 {
    // SAFETY: the layer passes valid data, and `user` is the boxed log.
    unsafe {
        if let Some(text) = (*data).message_as_c_str() {
            warn!("Vulkan validation: {}", text.to_string_lossy());
            eprintln!("Vulkan validation: {}", text.to_string_lossy());
        }
        (*user.cast::<ValidationLog>())
            .messages
            .fetch_add(1, Ordering::Relaxed);
    }
    vk::FALSE
}

/// What a physical device offers, or `None` when the renderer cannot use it.
fn candidate(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
    pref: VulkanDevicePreference,
) -> Option<Candidate> {
    // SAFETY: plain queries on a device of this instance.
    unsafe {
        let props = instance.get_physical_device_properties(physical);
        if props.api_version < vk::API_VERSION_1_3 {
            return None;
        }
        let software = props.device_type == vk::PhysicalDeviceType::CPU;
        let score = match pref {
            VulkanDevicePreference::HardwareOnly if software => return None,
            VulkanDevicePreference::Software => {
                if software {
                    100
                } else {
                    10
                }
            }
            VulkanDevicePreference::Auto | VulkanDevicePreference::HardwareOnly => {
                match props.device_type {
                    vk::PhysicalDeviceType::DISCRETE_GPU => 100,
                    vk::PhysicalDeviceType::INTEGRATED_GPU => 80,
                    vk::PhysicalDeviceType::VIRTUAL_GPU => 40,
                    vk::PhysicalDeviceType::CPU => 10,
                    _ => 5,
                }
            }
        };
        let queue_family = instance
            .get_physical_device_queue_family_properties(physical)
            .iter()
            .position(|q| q.queue_count > 0 && q.queue_flags.contains(vk::QueueFlags::GRAPHICS))?
            as u32;
        let extensions = instance
            .enumerate_device_extension_properties(physical)
            .ok()?;
        let has = |name: &CStr| {
            extensions
                .iter()
                .any(|e| e.extension_name_as_c_str() == Ok(name))
        };
        if !REQUIRED_EXTENSIONS.iter().all(|e| has(e)) {
            return None;
        }
        let mut core13 = vk::PhysicalDeviceVulkan13Features::default();
        let mut local_read = vk::PhysicalDeviceDynamicRenderingLocalReadFeaturesKHR::default();
        let mut features = vk::PhysicalDeviceFeatures2::default()
            .push_next(&mut core13)
            .push_next(&mut local_read);
        instance.get_physical_device_features2(physical, &mut features);
        if core13.dynamic_rendering == vk::FALSE
            || core13.synchronization2 == vk::FALSE
            || core13.shader_demote_to_helper_invocation == vk::FALSE
            || local_read.dynamic_rendering_local_read == vk::FALSE
        {
            return None;
        }
        let supports = |format, want| {
            instance
                .get_physical_device_format_properties(physical, format)
                .optimal_tiling_features
                .contains(want)
        };
        let drawn = vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR
            | vk::FormatFeatureFlags::COLOR_ATTACHMENT_BLEND;
        if !supports(vk::Format::R16G16B16A16_SFLOAT, drawn) {
            return None;
        }
        Some(Candidate {
            physical,
            queue_family,
            uniform_align: props.limits.min_uniform_buffer_offset_alignment.max(16),
            capabilities: VulkanCapabilities {
                device_name: props
                    .device_name_as_c_str()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                api_version: (
                    vk::api_version_major(props.api_version),
                    vk::api_version_minor(props.api_version),
                    vk::api_version_patch(props.api_version),
                ),
                is_software: software,
                supports_f16_target: true,
                supports_hdr10_format: supports(
                    vk::Format::A2B10G10R10_UNORM_PACK32,
                    vk::FormatFeatureFlags::COLOR_ATTACHMENT,
                ),
                supports_dmabuf_import: has(ash::ext::external_memory_dma_buf::NAME)
                    && has(ash::ext::image_drm_format_modifier::NAME)
                    && has(ash::ext::queue_family_foreign::NAME),
                supports_sync_file: has(khr::external_semaphore_fd::NAME),
            },
            score,
        })
    }
}
