//! The Vulkan instance, device and queue, and what is allocated from them.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::ffi::{CStr, c_void};
use std::os::fd::OwnedFd;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ash::{khr, vk};
use poise_math::YuvCoding;
use tracing::warn;

use super::dmabuf::{self, Importable};
use super::lavapipe::Lavapipe;
use super::{VulkanCapabilities, VulkanDevicePreference, vk_err};
use crate::backend::RenderError;
use crate::driver_time::driver_call;

const VALIDATION_LAYER: &CStr = c"VK_LAYER_KHRONOS_validation";

/// Extensions the renderer cannot draw without. Both are core in Vulkan 1.4.
const REQUIRED_EXTENSIONS: [&CStr; 2] = [
    khr::push_descriptor::NAME,
    khr::dynamic_rendering_local_read::NAME,
];

/// What client and screen buffers need. Without all of them the renderer draws only into memory.
const DMABUF_EXTENSIONS: [&CStr; 5] = [
    khr::external_memory_fd::NAME,
    ash::ext::external_memory_dma_buf::NAME,
    ash::ext::image_drm_format_modifier::NAME,
    ash::ext::queue_family_foreign::NAME,
    khr::external_semaphore_fd::NAME,
];

/// The functions of [`DMABUF_EXTENSIONS`].
pub(super) struct External {
    pub memory_fd: khr::external_memory_fd::Device,
    pub semaphore_fd: khr::external_semaphore_fd::Device,
}

/// Something the GPU may still use.
enum Garbage {
    Image(Image),
    Buffer(Buffer),
}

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
    /// Held while the queue is used. A [`GpuWaker`] may use it from another thread.
    pub gate: Arc<Gate>,
    pub queue_family: u32,
    pub capabilities: VulkanCapabilities,
    memory: vk::PhysicalDeviceMemoryProperties,
    pub external: Option<External>,
    /// The dmabufs it can import.
    pub dmabuf_formats: Vec<Importable>,
    /// Counts the submissions the GPU has finished.
    pub timeline: vk::Semaphore,
    /// The last submission's number.
    pub submitted: Cell<u64>,
    /// Commands are recorded that have not been submitted.
    pub recording: Cell<bool>,
    /// A submission failed, so what the GPU holds is not what the renderer thinks.
    pub broken: Cell<bool>,
    /// What to destroy, with the submission that must be done first, in that order.
    trash: RefCell<VecDeque<(u64, Garbage)>>,
    /// Render targets made so far.
    targets_made: Cell<u64>,
    /// Every allocation that is not freed yet, without imported dmabufs; the spare ones too.
    allocations: RefCell<HashMap<vk::DeviceMemory, Allocation>>,
    /// Small memory the GPU is done with, for the next allocation of its type ([`SPARE_BYTES`]).
    spare: RefCell<Vec<vk::DeviceMemory>>,
    /// With `POISE_VK_ALLOC_SITES` set: how many allocations each line that makes an image or a
    /// buffer asked for, and how many bytes, logged when the device goes. To see which of them
    /// make memory every frame.
    sites: Option<RefCell<HashMap<&'static std::panic::Location<'static>, Site>>>,
    /// Alignment of a uniform block's offset.
    pub uniform_align: u64,
    /// Nanoseconds in one tick of the GPU's clock.
    pub timestamp_ns: f32,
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
    timestamp_ns: f32,
    dmabufs: bool,
    score: u32,
}

impl Device {
    pub fn new(pref: VulkanDevicePreference, validation: bool) -> Result<Self, RenderError> {
        // SAFETY: the loader is a normal library; nothing else of this process unloads it.
        let entry = unsafe { ash::Entry::load() }
            .map_err(|e| RenderError::Backend(format!("no Vulkan loader: {e}")))?;
        let alone = match pref {
            VulkanDevicePreference::Software => Lavapipe::open(),
            _ => None,
        };
        let (instance, messenger, log) = create_instance(&entry, alone.as_ref(), validation)?;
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
        let external = chosen.dmabufs.then(|| External {
            memory_fd: khr::external_memory_fd::Device::new(&instance, &raw),
            semaphore_fd: khr::external_semaphore_fd::Device::new(&instance, &raw),
        });
        let mut dmabuf_formats = if chosen.dmabufs {
            // SAFETY: the device has the extensions.
            unsafe { dmabuf::probe(&instance, chosen.physical) }
        } else {
            Vec::new()
        };
        if chosen.capabilities.is_software {
            dmabuf_formats.extend(dmabuf::unnamed(&dmabuf_formats));
        }
        let mut this = Self {
            push: khr::push_descriptor::Device::new(&instance, &raw),
            raw,
            queue,
            gate: Arc::new(Gate(Mutex::new(true))),
            queue_family: chosen.queue_family,
            capabilities: chosen.capabilities,
            memory,
            external,
            dmabuf_formats,
            timeline: vk::Semaphore::null(),
            submitted: Cell::new(0),
            recording: Cell::new(false),
            broken: Cell::new(false),
            trash: RefCell::new(VecDeque::new()),
            targets_made: Cell::new(0),
            allocations: RefCell::default(),
            spare: RefCell::default(),
            sites: std::env::var_os("POISE_VK_ALLOC_SITES").map(|_| RefCell::default()),
            uniform_align: chosen.uniform_align,
            timestamp_ns: chosen.timestamp_ns,
            messenger,
            validation: log,
            instance,
            _entry: entry,
        };
        // An error from here on drops `this`, which destroys what there is.
        this.make_timeline()?;
        Ok(this)
    }

    fn make_timeline(&mut self) -> Result<(), RenderError> {
        let mut kind = vk::SemaphoreTypeCreateInfo::default()
            .semaphore_type(vk::SemaphoreType::TIMELINE)
            .initial_value(0);
        let info = vk::SemaphoreCreateInfo::default().push_next(&mut kind);
        // SAFETY: a valid create info on a live device with timeline semaphores.
        self.timeline = unsafe { self.raw.create_semaphore(&info, None) }
            .map_err(|e| vk_err("vkCreateSemaphore", e))?;
        Ok(())
    }

    /// An error once a submission has failed.
    pub fn check(&self) -> Result<(), RenderError> {
        if self.broken.get() {
            return Err(RenderError::Backend(
                "a Vulkan submission failed; the renderer must be made again".to_string(),
            ));
        }
        Ok(())
    }

    /// The number of the last submission the GPU has finished.
    pub fn completed(&self) -> Result<u64, RenderError> {
        // SAFETY: the semaphore lives as long as the device.
        unsafe { self.raw.get_semaphore_counter_value(self.timeline) }
            .map_err(|e| self.lost("vkGetSemaphoreCounterValue", e))
    }

    /// Waits until the GPU has finished submission `serial`.
    pub fn wait(&self, serial: u64) -> Result<(), RenderError> {
        let (semaphores, values) = ([self.timeline], [serial]);
        let info = vk::SemaphoreWaitInfo::default()
            .semaphores(&semaphores)
            .values(&values);
        // SAFETY: as in `completed`; the submission was made.
        driver_call("vkWaitSemaphores", || unsafe {
            self.raw.wait_semaphores(&info, u64::MAX)
        })
        .map_err(|e| self.lost("vkWaitSemaphores", e))
    }

    /// An error after which nothing more can be drawn.
    fn lost(&self, what: &str, err: vk::Result) -> RenderError {
        self.broken.set(true);
        vk_err(what, err)
    }

    /// Waits until the GPU has finished everything, or is lost.
    pub fn wait_idle(&self) {
        let _queue = self.gate.hold();
        // SAFETY: the device is alive, and nobody else uses its queue.
        let _ = driver_call("vkDeviceWaitIdle", || unsafe {
            self.raw.device_wait_idle()
        });
    }

    pub fn waker(&self) -> GpuWaker {
        GpuWaker {
            raw: self.raw.clone(),
            queue: self.queue,
            queue_family: self.queue_family,
            gate: Arc::clone(&self.gate),
        }
    }

    fn throw(&self, garbage: Garbage) {
        let serial = self.submitted.get() + u64::from(self.recording.get());
        self.trash.borrow_mut().push_back((serial, garbage));
    }

    /// Destroys `image` once the GPU is done with all that was recorded so far.
    pub fn retire_image(&self, image: Image) {
        self.throw(Garbage::Image(image));
    }

    /// As [`Self::retire_image`].
    pub fn retire_buffer(&self, buffer: Buffer) {
        self.throw(Garbage::Buffer(buffer));
    }

    pub fn retired(&self) -> usize {
        self.trash.borrow().len()
    }

    /// Destroys what was retired and is no longer in use.
    pub fn collect(&self) -> Result<(), RenderError> {
        if self.trash.borrow().is_empty() {
            return Ok(());
        }
        let done = self.completed()?;
        // SAFETY: the GPU has finished every submission that could use these.
        unsafe { self.empty_trash(done) };
        Ok(())
    }

    /// # Safety
    ///
    /// The GPU has finished submission `done`.
    unsafe fn empty_trash(&self, done: u64) {
        let mut trash = self.trash.borrow_mut();
        while trash.front().is_some_and(|(serial, _)| *serial <= done) {
            let Some((_, garbage)) = trash.pop_front() else {
                break;
            };
            // SAFETY: the caller's promise.
            unsafe {
                match garbage {
                    Garbage::Image(i) => self.destroy_image(i),
                    Garbage::Buffer(b) => self.destroy_buffer(b),
                }
            }
        }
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
        let extensions: Vec<_> = REQUIRED_EXTENSIONS
            .iter()
            .chain(
                chosen
                    .dmabufs
                    .then_some(&DMABUF_EXTENSIONS)
                    .into_iter()
                    .flatten(),
            )
            .map(|e| e.as_ptr())
            .collect();
        let mut core12 = vk::PhysicalDeviceVulkan12Features::default().timeline_semaphore(true);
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
            .push_next(&mut core12)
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

    pub fn memory_type(&self, bits: u32, want: vk::MemoryPropertyFlags) -> Option<u32> {
        (0..self.memory.memory_type_count).find(|&i| {
            bits & (1 << i) != 0
                && self.memory.memory_types[i as usize]
                    .property_flags
                    .contains(want)
        })
    }

    /// Memory for `req` of the first type `wants` finds. A small one may be spare memory, which
    /// comes with its old contents, and mapped if it ever was ([`Self::map_once`]). One that is not
    /// `spareable` (an image that wants memory of its own) never is, and never becomes spare.
    #[track_caller]
    fn allocate(
        &self,
        req: vk::MemoryRequirements,
        wants: &[vk::MemoryPropertyFlags],
        spareable: bool,
    ) -> Result<vk::DeviceMemory, RenderError> {
        let index = wants
            .iter()
            .find_map(|w| self.memory_type(req.memory_type_bits, *w))
            .ok_or_else(|| RenderError::Backend(format!("no Vulkan memory type for {wants:?}")))?;
        let spareable = spareable && req.size <= SPARE_MAX_EACH;
        let spare = spareable
            .then(|| self.take_spare(index, req.size))
            .flatten();
        if let Some(sites) = &self.sites {
            let mut sites = sites.borrow_mut();
            let site = sites.entry(std::panic::Location::caller()).or_default();
            if spare.is_some() {
                site.reused += 1;
            } else {
                site.made += 1;
                site.bytes += req.size;
                site.made_small += u64::from(spareable);
            }
        }
        if let Some(memory) = spare {
            return Ok(memory);
        }
        let info = vk::MemoryAllocateInfo::default()
            .allocation_size(req.size)
            .memory_type_index(index);
        // SAFETY: the index is one of this device's memory types.
        let memory = driver_call("vkAllocateMemory", || unsafe {
            self.raw.allocate_memory(&info, None)
        })
        .map_err(|e| vk_err("vkAllocateMemory", e))?;
        self.allocations.borrow_mut().insert(
            memory,
            Allocation {
                size: req.size,
                index,
                spareable,
                mapped: None,
            },
        );
        Ok(memory)
    }

    /// Where `memory`, which [`Self::allocate`] made, is mapped. Memory may be mapped only once,
    /// and spare memory keeps its mapping whoever had it last.
    fn map_once(&self, memory: vk::DeviceMemory) -> Result<NonNull<u8>, RenderError> {
        if let Some(ptr) = self
            .allocations
            .borrow()
            .get(&memory)
            .and_then(|a| a.mapped)
        {
            return Ok(ptr);
        }
        // SAFETY: the memory is this device's and not mapped.
        let ptr = driver_call("vkMapMemory", || unsafe {
            (self.raw).map_memory(memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())
        })
        .map_err(|e| vk_err("vkMapMemory", e))?;
        let ptr = NonNull::new(ptr.cast()).expect("mapped memory is not null");
        if let Some(a) = self.allocations.borrow_mut().get_mut(&memory) {
            a.mapped = Some(ptr);
        }
        Ok(ptr)
    }

    /// The smallest spare memory of type `index` that holds `size` bytes, if it is at most twice
    /// as large. Memory starts at offset 0, which every alignment allows.
    fn take_spare(&self, index: u32, size: u64) -> Option<vk::DeviceMemory> {
        let mut spare = self.spare.borrow_mut();
        let allocations = self.allocations.borrow();
        let best = (0..spare.len())
            .filter(|&i| {
                let a = &allocations[&spare[i]];
                a.index == index && (size..=size.saturating_mul(2)).contains(&a.size)
            })
            .min_by_key(|&i| allocations[&spare[i]].size)?;
        Some(spare.swap_remove(best))
    }

    /// Bytes of spare memory.
    fn spare_bytes(&self) -> u64 {
        let allocations = self.allocations.borrow();
        let spare = self.spare.borrow();
        spare.iter().map(|m| allocations[m].size).sum()
    }

    /// # Safety
    ///
    /// Nothing may use `memory` any more. It may be imported.
    unsafe fn free(&self, memory: vk::DeviceMemory) {
        let size = self
            .allocations
            .borrow()
            .get(&memory)
            .filter(|a| a.spareable)
            .map(|a| a.size);
        if let Some(size) = size
            && self.spare_bytes() + size <= SPARE_BYTES
        {
            self.spare.borrow_mut().push(memory);
            return;
        }
        self.allocations.borrow_mut().remove(&memory);
        // SAFETY: the caller's promise; freeing unmaps it.
        driver_call("vkFreeMemory", || unsafe {
            self.raw.free_memory(memory, None)
        });
    }

    /// Frees all spare memory, as when nothing is drawn for a while.
    pub fn release_spare_memory(&self) {
        let spare = std::mem::take(&mut *self.spare.borrow_mut());
        let mut allocations = self.allocations.borrow_mut();
        for memory in spare {
            allocations.remove(&memory);
            // SAFETY: spare memory is used by nothing.
            driver_call("vkFreeMemory", || unsafe {
                self.raw.free_memory(memory, None)
            });
        }
    }

    /// Bytes allocated and not freed yet, as the driver rounds them: with padding, compression
    /// data and what waits for the GPU. Imported dmabufs and the driver's own memory are not here.
    pub fn allocated(&self) -> u64 {
        self.allocations.borrow().values().map(|a| a.size).sum()
    }

    /// An image the GPU samples, and also draws to with `target`.
    #[track_caller]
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
            let mut dedicated = vk::MemoryDedicatedRequirements::default();
            let mut req = vk::MemoryRequirements2::default().push_next(&mut dedicated);
            self.raw.get_image_memory_requirements2(
                &vk::ImageMemoryRequirementsInfo2::default().image(raw),
                &mut req,
            );
            let req = req.memory_requirements;
            // An image the driver wants memory of its own for gets it, and gives it back.
            let own = dedicated.prefers_dedicated_allocation == vk::TRUE
                || dedicated.requires_dedicated_allocation == vk::TRUE;
            let memory = match self.allocate(
                req,
                &[
                    vk::MemoryPropertyFlags::DEVICE_LOCAL,
                    vk::MemoryPropertyFlags::empty(),
                ],
                !own,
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
                    chroma: None,
                    coding: YuvCoding::default(),
                    width,
                    height,
                    format,
                    kind,
                    state: Cell::new(ImageState::Undefined),
                    dmabuf: None,
                }),
                Err(e) => {
                    self.raw.destroy_image(raw, None);
                    self.free(memory);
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
            if let Some(chroma) = image.chroma {
                self.destroy_plane(chroma);
            }
            self.raw.destroy_image_view(image.view, None);
            self.raw.destroy_image(image.raw, None);
            self.free(image.memory);
        }
    }

    /// # Safety
    ///
    /// No submitted work may still use the plane.
    pub unsafe fn destroy_plane(&self, plane: Plane) {
        // SAFETY: the caller's promise; the handles are owned by `plane`.
        unsafe {
            self.raw.destroy_image_view(plane.view, None);
            self.raw.destroy_image(plane.raw, None);
            self.free(plane.memory);
        }
    }

    /// A buffer the CPU writes or reads, mapped for its whole life.
    #[track_caller]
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
            let memory =
                match self.allocate(self.raw.get_buffer_memory_requirements(raw), &wants, true) {
                    Ok(m) => m,
                    Err(e) => {
                        self.raw.destroy_buffer(raw, None);
                        return Err(e);
                    }
                };
            let mapped = (self.raw.bind_buffer_memory(raw, memory, 0))
                .map_err(|e| vk_err("vkBindBufferMemory", e))
                .and_then(|()| self.map_once(memory));
            match mapped {
                Ok(mapped) => Ok(Buffer {
                    raw,
                    memory,
                    mapped,
                    size: size.max(16),
                }),
                Err(e) => {
                    self.raw.destroy_buffer(raw, None);
                    self.free(memory);
                    Err(e)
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
            self.free(buffer.memory);
        }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        if let Some(sites) = &self.sites {
            let mut sites: Vec<_> = sites.borrow().iter().map(|(at, n)| (*at, *n)).collect();
            sites.sort_by_key(|(_, site)| std::cmp::Reverse(site.made));
            for (at, site) in sites {
                // Asked for by hand, for a terminal.
                eprintln!(
                    "Vulkan allocations at {at}: {} made ({} bytes, {} of them small enough to \
                     be spare), {} from spare memory",
                    site.made, site.bytes, site.made_small, site.reused
                );
            }
        }
        // SAFETY: the renderer destroyed everything else it made from the device before this, and
        // nothing runs on an idle device.
        self.wait_idle();
        // From here on a waker does nothing.
        *self.gate.hold() = false;
        // SAFETY: as above.
        unsafe {
            self.empty_trash(u64::MAX);
            self.release_spare_memory();
            self.raw.destroy_semaphore(self.timeline, None);
            self.raw.destroy_device(None);
            if let Some((ext, m)) = &self.messenger {
                ext.destroy_debug_utils_messenger(*m, None);
            }
            self.instance.destroy_instance(None);
        }
    }
}

/// Spare memory holds at most this much in all: a resize makes and frees a few small images and
/// buffers each frame, and without the driver's slabs (`ANV_DEBUG=no-slab`) each would be a new
/// kernel object. Emptied whenever the renderer lets go of memory, so rest is as before. A resize
/// of 40 tiles frees about 11 MB of pictures a step: with 8 MB, 845 kernel objects a run of
/// `tiled_resize_40hz/40`; with 16 MB, 300 (3203 without spare memory), for 8 MB more at the peak.
const SPARE_BYTES: u64 = 16 << 20;
/// Larger memory is never spare, as the driver's slabs held none.
const SPARE_MAX_EACH: u64 = 1 << 20;

/// What [`Device::allocate`] made.
struct Allocation {
    size: u64,
    /// Its memory type.
    index: u32,
    /// It may become spare memory when freed.
    spareable: bool,
    /// Where it is mapped. It stays mapped until it is freed, spare or not, since memory may be
    /// mapped only once.
    mapped: Option<NonNull<u8>>,
}

/// What one line of code asked [`Device::allocate`] for (`POISE_VK_ALLOC_SITES`).
#[derive(Default, Clone, Copy)]
struct Site {
    /// New allocations, each a kernel object with `ANV_DEBUG=no-slab`.
    made: u64,
    bytes: u64,
    /// Of `made`, those small enough to have been given spare memory: misses.
    made_small: u64,
    /// Given spare memory.
    reused: u64,
}

/// Guards a device's queue. It holds whether the device is still alive.
pub(super) struct Gate(Mutex<bool>);

impl Gate {
    pub fn hold(&self) -> MutexGuard<'_, bool> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Makes the GPU do nothing, from another thread. A driver brings all memory of the device back
/// from swap in the first submission after a while away, which can take seconds, and this lets
/// somebody else than the drawing thread wait for that. It may outlive its renderer.
#[derive(Clone)]
pub struct GpuWaker {
    raw: ash::Device,
    queue: vk::Queue,
    queue_family: u32,
    gate: Arc<Gate>,
}

impl GpuWaker {
    /// Returns when the GPU has run an empty command buffer. The renderer cannot draw meanwhile.
    pub fn wake(&self) -> Result<(), RenderError> {
        let alive = self.gate.hold();
        if !*alive {
            return Ok(());
        }
        let info = vk::CommandPoolCreateInfo::default().queue_family_index(self.queue_family);
        // SAFETY: the device lives while the gate is held, and the queue is ours. Nothing made here
        // is in use when it is destroyed: the wait for the fence has no limit, and after an error
        // the device runs nothing more.
        unsafe {
            let pool = self
                .raw
                .create_command_pool(&info, None)
                .map_err(|e| vk_err("vkCreateCommandPool", e))?;
            let fence = self
                .raw
                .create_fence(&vk::FenceCreateInfo::default(), None)
                .map_err(|e| vk_err("vkCreateFence", e));
            let done = fence.and_then(|fence| {
                let done = self.run_nothing(pool, fence);
                self.raw.destroy_fence(fence, None);
                done.map_err(|e| vk_err("an empty submission", e))
            });
            self.raw.destroy_command_pool(pool, None);
            done
        }
    }

    /// # Safety
    ///
    /// The gate is held and says that the device is alive.
    unsafe fn run_nothing(
        &self,
        pool: vk::CommandPool,
        fence: vk::Fence,
    ) -> Result<(), vk::Result> {
        let info = vk::CommandBufferAllocateInfo::default()
            .command_pool(pool)
            .command_buffer_count(1);
        let begin = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        // SAFETY: the caller's promise.
        unsafe {
            let cmd = self.raw.allocate_command_buffers(&info)?[0];
            self.raw.begin_command_buffer(cmd, &begin)?;
            self.raw.end_command_buffer(cmd)?;
            let cmds = [vk::CommandBufferSubmitInfo::default().command_buffer(cmd)];
            let submit = [vk::SubmitInfo2::default().command_buffer_infos(&cmds)];
            self.raw.queue_submit2(self.queue, &submit, fence)?;
            self.raw.wait_for_fences(&[fence], true, u64::MAX)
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
    /// A dmabuf in the hands of its client or the screen.
    Foreign,
}

/// One image over a dmabuf.
pub(super) struct Plane {
    pub raw: vk::Image,
    pub view: vk::ImageView,
    pub memory: vk::DeviceMemory,
}

pub(super) struct Image {
    pub raw: vk::Image,
    pub view: vk::ImageView,
    pub memory: vk::DeviceMemory,
    /// The colour of a video buffer, whose brightness is the image itself. Both are always in the
    /// same state.
    pub chroma: Option<Plane>,
    /// How a video buffer is coded. RGB has no use for it.
    pub coding: YuvCoding,
    pub width: u32,
    pub height: u32,
    pub format: vk::Format,
    pub kind: ImageKind,
    pub state: Cell<ImageState>,
    /// The buffer of an imported image.
    pub dmabuf: Option<OwnedFd>,
}

impl Image {
    /// Bytes of its pixels.
    pub fn bytes(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height) * self.pixel_bytes()
    }

    pub fn pixel_bytes(&self) -> u64 {
        match self.format {
            vk::Format::R32G32B32A32_SFLOAT => 16,
            vk::Format::R16G16B16A16_SFLOAT => 8,
            _ => 4,
        }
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
            // The semaphores that order the other user are waited for and signalled at all stages.
            ImageState::Foreign => (S::ALL_COMMANDS, A::NONE),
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
            ImageState::Foreign => vk::ImageLayout::GENERAL,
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

/// With `alone` the loader gets this driver and opens no other.
fn create_instance(
    entry: &ash::Entry,
    alone: Option<&Lavapipe>,
    validation: bool,
) -> Result<OpenInstance, RenderError> {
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
    let mut extensions = Vec::new();
    extensions.extend(validation.then_some(ash::ext::debug_utils::NAME.as_ptr()));
    extensions.extend(alone.map(|_| ash::lunarg::direct_driver_loading::NAME.as_ptr()));
    let drivers: Vec<_> = alone.map(Lavapipe::info).into_iter().collect();
    let mut list = vk::DirectDriverLoadingListLUNARG::default()
        .mode(vk::DirectDriverLoadingModeLUNARG::EXCLUSIVE)
        .drivers(&drivers);
    let checks = [vk::ValidationFeatureEnableEXT::SYNCHRONIZATION_VALIDATION];
    let mut features = vk::ValidationFeaturesEXT::default().enabled_validation_features(&checks);
    let mut info = vk::InstanceCreateInfo::default()
        .application_info(&app)
        .enabled_extension_names(&extensions);
    if validation {
        info = info.enabled_layer_names(&layers).push_next(&mut features);
    }
    if alone.is_some() {
        info = info.push_next(&mut list);
    }
    // SAFETY: the layer and its extension were found above. The driver in the list stays loaded.
    let instance = match unsafe { entry.create_instance(&info, None) } {
        Ok(instance) => instance,
        // Asking first would load every driver. This loader is older than 1.3.237.
        Err(vk::Result::ERROR_EXTENSION_NOT_PRESENT) if alone.is_some() => {
            warn!("the Vulkan loader cannot load one driver alone, so it loads them all");
            return create_instance(entry, None, validation);
        }
        Err(e) => return Err(vk_err("vkCreateInstance", e)),
    };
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

/// # Safety
///
/// `physical` belongs to `instance` and has `VK_EXT_physical_device_drm`.
unsafe fn render_node(instance: &ash::Instance, physical: vk::PhysicalDevice) -> Option<u64> {
    let mut drm = vk::PhysicalDeviceDrmPropertiesEXT::default();
    let mut props = vk::PhysicalDeviceProperties2::default().push_next(&mut drm);
    // SAFETY: the caller's promise.
    unsafe { instance.get_physical_device_properties2(physical, &mut props) };
    let major = u32::try_from(drm.render_major).ok()?;
    let minor = u32::try_from(drm.render_minor).ok()?;
    (drm.has_render == vk::TRUE).then(|| libc::makedev(major, minor))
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
            VulkanDevicePreference::Software if !software => return None,
            VulkanDevicePreference::Software => 100,
            VulkanDevicePreference::Auto
            | VulkanDevicePreference::HardwareOnly
            | VulkanDevicePreference::RenderNode(_) => match props.device_type {
                vk::PhysicalDeviceType::DISCRETE_GPU => 100,
                vk::PhysicalDeviceType::INTEGRATED_GPU => 80,
                vk::PhysicalDeviceType::VIRTUAL_GPU => 40,
                vk::PhysicalDeviceType::CPU => 10,
                _ => 5,
            },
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
        let render_node = has(ash::ext::physical_device_drm::NAME)
            .then(|| render_node(instance, physical))
            .flatten();
        if let VulkanDevicePreference::RenderNode(want) = pref
            && render_node != Some(want)
        {
            return None;
        }
        let mut core12 = vk::PhysicalDeviceVulkan12Features::default();
        let mut core13 = vk::PhysicalDeviceVulkan13Features::default();
        let mut local_read = vk::PhysicalDeviceDynamicRenderingLocalReadFeaturesKHR::default();
        let mut features = vk::PhysicalDeviceFeatures2::default()
            .push_next(&mut core12)
            .push_next(&mut core13)
            .push_next(&mut local_read);
        instance.get_physical_device_features2(physical, &mut features);
        if core13.dynamic_rendering == vk::FALSE
            || core13.synchronization2 == vk::FALSE
            || core12.timeline_semaphore == vk::FALSE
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
        let dmabufs = DMABUF_EXTENSIONS.iter().all(|e| has(e));
        Some(Candidate {
            dmabufs,
            physical,
            queue_family,
            timestamp_ns: props.limits.timestamp_period,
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
                is_virtual: props.device_type == vk::PhysicalDeviceType::VIRTUAL_GPU,
                supports_f16_target: true,
                supports_hdr10_format: supports(
                    vk::Format::A2B10G10R10_UNORM_PACK32,
                    vk::FormatFeatureFlags::COLOR_ATTACHMENT,
                ),
                supports_dmabuf_import: dmabufs,
                supports_sync_file: has(khr::external_semaphore_fd::NAME),
                render_node,
            },
            score,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Memory that was a buffer's goes on to an image and back to a buffer. It is mapped once, in
    /// the type that both may have (Lavapipe's, or a GPU whose device-local memory the CPU sees),
    /// which this test picks by hand so as not to depend on the device.
    #[test]
    fn spare_memory_is_mapped_once_whoever_had_it() {
        let dev = Device::new(VulkanDevicePreference::Software, false).expect("Lavapipe");
        let before = dev.allocated();
        let shared = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        let index = dev
            .memory_type(u32::MAX, shared)
            .expect("host-visible memory");
        let req = vk::MemoryRequirements {
            size: 64 << 10,
            alignment: 256,
            memory_type_bits: 1 << index,
        };
        let any = [vk::MemoryPropertyFlags::empty()];
        // SAFETY: none of this memory is bound to anything the GPU uses.
        unsafe {
            let buffer = dev.allocate(req, &any, true).unwrap();
            let ptr = dev.map_once(buffer).unwrap();
            dev.free(buffer);
            // As an image's, which maps nothing.
            let image = dev.allocate(req, &any, true).unwrap();
            assert_eq!(image, buffer, "spare memory of its type is taken");
            dev.free(image);
            let again = dev.allocate(req, &any, true).unwrap();
            assert_eq!(again, buffer);
            assert_eq!(dev.map_once(again).unwrap(), ptr, "no second vkMapMemory");
            dev.free(again);
        }
        assert_eq!(
            dev.allocated(),
            before + req.size,
            "spare memory is counted"
        );
        dev.release_spare_memory();
        assert_eq!(dev.allocated(), before);
    }
}
