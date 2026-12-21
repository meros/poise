//! Stage 2 native Vulkan 1.3 linear-`F16` / HDR10 Plane 4 compositor backend.
//!
//! Executes Poise's explicit `RenderGraph` DAG using Vulkan 1.3 compute pipelines operating on a
//! `VK_FORMAT_R16G16B16A16_SFLOAT` (`RGBA16F`) linear working buffer:
//! - Per-surface `wp-color-management-v1` EOTF decoding (sRGB, Gamma22/28, BT.1886, ST 2084 PQ,
//!   HLG, ExtendedLinear/scRGB, Power) + reference-white luminance anchoring + 3×3 gamut matrix.
//! - Linear-light Oklch halos & $C^2$ squircle borders gamut-converted into Display-P3 / BT.2020.
//! - Dual-Kawase frosted blur pyramids, analytical window shadows, and full Liquid Glass optics
//!   (refraction, Cauchy dispersion, Fresnel reflection, Oklab photochromic tone, v2 feathering).
//! - Final ITU-R BT.2408 Hermite knee tone-mapping and target OETF encoding to SDR sRGB,
//!   wide-gamut Display-P3, HDR10 BT.2020/PQ (`A2B10G10R10` 10-bit & `RGBA32F`), HLG, or scRGB.
//!
//! Loads `libvulkan.so.1` dynamically at runtime so hosts without Vulkan gracefully fall back to
//! Stage 1 GLES3. Runs hermetically on Mesa Lavapipe inside `nix flake check`.

pub mod ffi;

use std::collections::HashMap;
use std::ffi::{CStr, c_void};
use std::ptr;

use poise_math::{
    ColorPrimaries, LinearRgba, OutputColorTransform, Rect, SurfaceColorTransform,
    gamut_conversion_matrix,
};
use poise_types::{GlassSurfaceKind, MAX_BLUR_PASSES, parse_hex_rgb};
use tracing::{debug, info};

use crate::backend::{ActiveRendererKind, FrameStats, HdrFrame, RenderError};
use crate::font::{GlyphAtlas, PositionedGlyph};
use crate::graph::{DrawOp, PassKind, RenderGraph};
use crate::png::RgbaFrame;
use ffi::*;

/// Default dark slate linear clear color matching GLES3's `DEFAULT_CLEAR_LINEAR`.
pub const DEFAULT_VK_CLEAR_LINEAR: LinearRgba = LinearRgba::new(0.008, 0.010, 0.015, 1.0);

const SOLID_SQUIRCLE_SPV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/solid_squircle.spv"));
const SURFACE_COMPOSITE_SPV: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/surface_composite.spv"));
const CROSSFADE_SURFACE_SPV: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/crossfade_surface.spv"));
const KAWASE_BLUR_SPV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/kawase_blur.spv"));
const BACKDROP_BLUR_SPV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/backdrop_blur.spv"));
const WINDOW_SHADOW_SPV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/window_shadow.spv"));
const LIQUID_GLASS_SPV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/liquid_glass.spv"));
const TEXT_GLYPH_SPV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/text_glyph.spv"));
const TONEMAP_PRESENT_SPV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/tonemap_present.spv"));

const MAX_KAWASE_LEVELS: usize = MAX_BLUR_PASSES as usize;
const UBO_SLOTS_PER_FRAME: usize = 256;
const UBO_SLOT_STRIDE: usize = 1024; // >= sizeof(GlassParamsUbo) and >= minUniformBufferOffsetAlignment (256)

/// Probed Vulkan 1.3 physical device & HDR/DMA-BUF capability summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VulkanCapabilities {
    pub device_name: String,
    pub api_version: (u32, u32, u32),
    pub is_software: bool,
    pub supports_f16_storage: bool,
    pub supports_hdr10_format: bool,
    pub supports_dmabuf_import: bool,
    pub supports_timeline_semaphore: bool,
    pub supports_hdr_metadata: bool,
    pub supports_dynamic_rendering: bool,
}

impl VulkanCapabilities {
    #[must_use]
    pub fn api_version_string(&self) -> String {
        format!(
            "{}.{}.{}",
            self.api_version.0, self.api_version.1, self.api_version.2
        )
    }
}

/// Device-selection policy for initializing `VulkanRenderBackend`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VulkanDevicePreference {
    /// Prefer discrete/integrated hardware GPU; fall back to CPU (Lavapipe) if only software exists.
    Auto,
    /// Require a non-CPU hardware GPU (rejects Lavapipe).
    HardwareOnly,
    /// Prefer CPU / software Vulkan (Mesa Lavapipe) for deterministic hermetic tests.
    Software,
}

// ---------------------------------------------------------------------------
// GPU resource helpers
// ---------------------------------------------------------------------------

struct VkGpuImage {
    image: VkImage,
    memory: VkDeviceMemory,
    view: VkImageView,
    width: u32,
    height: u32,
    layout: VkImageLayout,
}

struct VkGpuBuffer {
    buffer: VkBuffer,
    memory: VkDeviceMemory,
    mapped: *mut u8,
}

// SAFETY: `mapped` points to host-visible coherent Vulkan memory owned exclusively by this struct.
unsafe impl Send for VkGpuBuffer {}

struct ComputePipelineBundle {
    set_layout: VkDescriptorSetLayout,
    pipeline_layout: VkPipelineLayout,
    pipeline: VkPipeline,
}

struct FrameTargets {
    width: u32,
    height: u32,
    scene_f16: VkGpuImage,
    sharp_srgb: VkGpuImage,
    frost_srgb: VkGpuImage,
    frost_wide_srgb: VkGpuImage,
    xray_srgb: VkGpuImage,
    kawase_chain: Vec<VkGpuImage>,
    out_f32: VkGpuImage,
    out_rgba8: VkGpuImage,
    readback_f32: VkGpuBuffer,
    readback_rgba8: VkGpuBuffer,
}

/// Uploaded client surface texture stored on the Vulkan device.
pub struct VulkanTexture {
    image: VkGpuImage,
    pub opaque: bool,
}

// ---------------------------------------------------------------------------
// Shader push constants & std140 UBOs (exact match to shaders/vulkan/*.comp)
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy)]
struct SolidPush {
    rect: [f32; 4],
    color: [f32; 4],
    params: [f32; 4],
    extra: [f32; 4],
    clip: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct KawasePush {
    params: [f32; 4],
    size: [u32; 4],
    clip_uv: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct BackdropBlurPush {
    rect: [f32; 4],
    params: [f32; 4],
    effects: [f32; 4],
    output_size: [f32; 4],
    clip: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ShadowPush {
    rect: [f32; 4],
    color: [f32; 4],
    window: [f32; 4],
    params: [f32; 4],
    out_sz: [f32; 4],
    clip: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct TextPush {
    rect: [f32; 4],
    uv_rect: [f32; 4],
    color: [f32; 4],
    params: [f32; 4],
    clip: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SurfaceParamsUbo {
    rect: [f32; 4],
    src_uv: [f32; 4],
    clip_params: [f32; 4],
    fill_key: [f32; 4],
    fill_key_params: [f32; 4],
    flags: [u32; 4],
    gamut_row0: [f32; 4],
    gamut_row1: [f32; 4],
    gamut_row2: [f32; 4],
    output_size: [u32; 4],
    clip: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CrossfadeParamsUbo {
    rect: [f32; 4],
    old_src_uv: [f32; 4],
    new_src_uv: [f32; 4],
    sizes_px: [f32; 4],
    clip_params: [f32; 4],
    blend_params: [f32; 4],
    edge_fill_color: [f32; 4],
    flags0: [u32; 4],
    flags1: [u32; 4],
    gamut_row0: [f32; 4],
    gamut_row1: [f32; 4],
    gamut_row2: [f32; 4],
    output_size: [u32; 4],
    clip: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct GlassParamsUbo {
    bbox: [f32; 4],
    output_size: [f32; 4],
    surface_rect: [f32; 4],
    surface_src_uv: [f32; 4],
    flags0: [u32; 4],
    flags1: [u32; 4],
    optics0: [f32; 4],
    optics1: [f32; 4],
    optics2: [f32; 4],
    optics3: [f32; 4],
    fill_color: [f32; 4],
    shape_rects: [[f32; 4]; 16],
    shape_radii: [[f32; 4]; 16],
    shape_feathers: [[f32; 4]; 4],
    clip: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PresentParamsUbo {
    dims_flags: [u32; 4],
    tone_params: [f32; 4],
    gamut_row0: [f32; 4],
    gamut_row1: [f32; 4],
    gamut_row2: [f32; 4],
}

const _: () = {
    assert!(std::mem::size_of::<SurfaceParamsUbo>() <= UBO_SLOT_STRIDE);
    assert!(std::mem::size_of::<CrossfadeParamsUbo>() <= UBO_SLOT_STRIDE);
    assert!(std::mem::size_of::<GlassParamsUbo>() <= UBO_SLOT_STRIDE);
    assert!(std::mem::size_of::<PresentParamsUbo>() <= UBO_SLOT_STRIDE);
};

// ---------------------------------------------------------------------------
// VulkanRenderBackend
// ---------------------------------------------------------------------------

/// Native Vulkan 1.3 linear `F16` / HDR10 compositor renderer.
pub struct VulkanRenderBackend {
    _lib: VulkanLibrary,
    instance: VkInstance,
    inst_fns: InstanceFns,
    _phys_device: VkPhysicalDevice,
    mem_props: VkPhysicalDeviceMemoryProperties,
    device: VkDevice,
    dev_fns: DeviceFns,
    queue: VkQueue,
    cmd_pool: VkCommandPool,
    cmd_buf: VkCommandBuffer,
    fence: VkFence,
    desc_pool: VkDescriptorPool,
    linear_sampler: VkSampler,
    nearest_sampler: VkSampler,
    ubo_ring: VkGpuBuffer,
    ubo_cursor: usize,
    dummy_tex: VkGpuImage,
    glyph_atlas: VkGpuImage,
    glyph_atlas_cpu: GlyphAtlas,
    solid_pipe: ComputePipelineBundle,
    surface_pipe: ComputePipelineBundle,
    crossfade_pipe: ComputePipelineBundle,
    kawase_pipe: ComputePipelineBundle,
    backdrop_pipe: ComputePipelineBundle,
    shadow_pipe: ComputePipelineBundle,
    glass_pipe: ComputePipelineBundle,
    text_pipe: ComputePipelineBundle,
    present_pipe: ComputePipelineBundle,
    targets: Option<FrameTargets>,
    textures: HashMap<u64, VulkanTexture>,
    capabilities: VulkanCapabilities,
    pub clear_color: LinearRgba,
    /// The scene clip of the ops being recorded, `(x0, y0, x1, y1)` in physical pixels.
    clip_box: Option<[f32; 4]>,
}

// SAFETY: `VulkanRenderBackend` exclusively owns all Vulkan handles and is not shared concurrently.
unsafe impl Send for VulkanRenderBackend {}

impl VulkanRenderBackend {
    /// Probe Vulkan 1.3 availability and capabilities without keeping a device open.
    #[must_use]
    pub fn probe_capabilities(pref: VulkanDevicePreference) -> Option<VulkanCapabilities> {
        Self::new(pref).ok().map(|b| b.capabilities.clone())
    }

    /// Initialize preferring a hardware Vulkan GPU, falling back to Lavapipe software Vulkan.
    pub fn new_auto() -> Result<Self, RenderError> {
        Self::new(VulkanDevicePreference::Auto)
    }

    /// Initialize requiring a hardware Vulkan GPU (for `RendererPreference::Auto` probing).
    pub fn new_hardware_only() -> Result<Self, RenderError> {
        Self::new(VulkanDevicePreference::HardwareOnly)
    }

    /// Initialize preferring Mesa Lavapipe software Vulkan for deterministic CI / Nix tests.
    pub fn new_software() -> Result<Self, RenderError> {
        Self::new(VulkanDevicePreference::Software)
    }

    pub fn new(pref: VulkanDevicePreference) -> Result<Self, RenderError> {
        let lib = VulkanLibrary::load().map_err(RenderError::Backend)?;

        // Query instance API version (optional in Vulkan 1.0 loaders).
        let instance_api = unsafe {
            lib.load_instance_fn::<PfnEnumerateInstanceVersion>(
                ptr::null_mut(),
                c"vkEnumerateInstanceVersion",
            )
            .ok()
            .and_then(|f| {
                let mut v = VK_API_VERSION_1_0;
                (f(&raw mut v) == VK_SUCCESS).then_some(v)
            })
            .unwrap_or(VK_API_VERSION_1_0)
        };
        let requested_api = if instance_api >= VK_API_VERSION_1_3 {
            VK_API_VERSION_1_3
        } else if instance_api >= VK_API_VERSION_1_2 {
            VK_API_VERSION_1_2
        } else if instance_api >= VK_API_VERSION_1_1 {
            VK_API_VERSION_1_1
        } else {
            VK_API_VERSION_1_0
        };

        let create_instance: PfnCreateInstance = unsafe {
            lib.load_instance_fn(ptr::null_mut(), c"vkCreateInstance")
                .map_err(RenderError::Backend)?
        };
        let app_info = VkApplicationInfo {
            sType: VK_STRUCTURE_TYPE_APPLICATION_INFO,
            pNext: ptr::null(),
            pApplicationName: c"poise".as_ptr(),
            applicationVersion: 1,
            pEngineName: c"poise-render".as_ptr(),
            engineVersion: 1,
            apiVersion: requested_api,
        };
        let inst_ci = VkInstanceCreateInfo {
            sType: VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            pApplicationInfo: &raw const app_info,
            enabledLayerCount: 0,
            ppEnabledLayerNames: ptr::null(),
            enabledExtensionCount: 0,
            ppEnabledExtensionNames: ptr::null(),
        };
        let mut instance: VkInstance = ptr::null_mut();
        let res = unsafe { create_instance(&raw const inst_ci, ptr::null(), &raw mut instance) };
        if res != VK_SUCCESS || instance.is_null() {
            return Err(RenderError::Backend(format!(
                "vkCreateInstance failed (VkResult={res})"
            )));
        }
        let inst_fns = unsafe { InstanceFns::load(&lib, instance) }.map_err(|e| {
            RenderError::Backend(format!("loading Vulkan instance symbols failed: {e}"))
        })?;

        // Enumerate physical devices and choose best candidate according to `pref`.
        let mut dev_count = 0u32;
        let res = unsafe {
            (inst_fns.enumerate_physical_devices)(instance, &raw mut dev_count, ptr::null_mut())
        };
        if res != VK_SUCCESS || dev_count == 0 {
            unsafe { (inst_fns.destroy_instance)(instance, ptr::null()) };
            return Err(RenderError::Backend(
                "no Vulkan physical devices available".to_string(),
            ));
        }
        let mut phys_devs = vec![ptr::null_mut(); dev_count as usize];
        let res = unsafe {
            (inst_fns.enumerate_physical_devices)(
                instance,
                &raw mut dev_count,
                phys_devs.as_mut_ptr(),
            )
        };
        if res != VK_SUCCESS {
            unsafe { (inst_fns.destroy_instance)(instance, ptr::null()) };
            return Err(RenderError::Backend(format!(
                "vkEnumeratePhysicalDevices failed ({res})"
            )));
        }

        let mut chosen: Option<(VkPhysicalDevice, u32, VulkanCapabilities, i32)> = None;
        for phys in phys_devs {
            let mut props: VkPhysicalDeviceProperties = unsafe { std::mem::zeroed() };
            unsafe { (inst_fns.get_physical_device_properties)(phys, &raw mut props) };
            let is_sw = props.deviceType == VK_PHYSICAL_DEVICE_TYPE_CPU;
            if pref == VulkanDevicePreference::HardwareOnly && is_sw {
                continue;
            }

            let Some(q_family) = find_compute_queue_family(&inst_fns, phys) else {
                continue;
            };
            let caps = probe_device_caps(&inst_fns, phys, &props);
            if !caps.supports_f16_storage {
                continue;
            }

            let score = match pref {
                VulkanDevicePreference::Software => {
                    if is_sw {
                        100
                    } else {
                        10
                    }
                }
                VulkanDevicePreference::Auto | VulkanDevicePreference::HardwareOnly => {
                    match props.deviceType {
                        VK_PHYSICAL_DEVICE_TYPE_DISCRETE_GPU => 100,
                        VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU => 80,
                        VK_PHYSICAL_DEVICE_TYPE_VIRTUAL_GPU => 40,
                        VK_PHYSICAL_DEVICE_TYPE_CPU => 10,
                        _ => 5,
                    }
                }
            };
            if chosen.as_ref().is_none_or(|c| score > c.3) {
                chosen = Some((phys, q_family, caps, score));
            }
        }

        let Some((phys_device, queue_family, capabilities, _)) = chosen else {
            unsafe { (inst_fns.destroy_instance)(instance, ptr::null()) };
            return Err(RenderError::Backend(format!(
                "no suitable Vulkan 1.3 F16 compute device found for preference {pref:?}"
            )));
        };

        let mut mem_props: VkPhysicalDeviceMemoryProperties = unsafe { std::mem::zeroed() };
        unsafe {
            (inst_fns.get_physical_device_memory_properties)(phys_device, &raw mut mem_props)
        };

        let prio = 1.0_f32;
        let queue_ci = VkDeviceQueueCreateInfo {
            sType: VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            queueFamilyIndex: queue_family,
            queueCount: 1,
            pQueuePriorities: &raw const prio,
        };
        let dev_ci = VkDeviceCreateInfo {
            sType: VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            queueCreateInfoCount: 1,
            pQueueCreateInfos: &raw const queue_ci,
            enabledLayerCount: 0,
            ppEnabledLayerNames: ptr::null(),
            enabledExtensionCount: 0,
            ppEnabledExtensionNames: ptr::null(),
            pEnabledFeatures: ptr::null(),
        };
        let mut device: VkDevice = ptr::null_mut();
        let res = unsafe {
            (inst_fns.create_device)(phys_device, &raw const dev_ci, ptr::null(), &raw mut device)
        };
        if res != VK_SUCCESS || device.is_null() {
            unsafe { (inst_fns.destroy_instance)(instance, ptr::null()) };
            return Err(RenderError::Backend(format!(
                "vkCreateDevice failed (VkResult={res})"
            )));
        }

        let dev_fns =
            unsafe { DeviceFns::load(inst_fns.get_device_proc_addr, device) }.map_err(|e| {
                unsafe { (inst_fns.destroy_instance)(instance, ptr::null()) };
                RenderError::Backend(e)
            })?;

        let mut queue: VkQueue = ptr::null_mut();
        unsafe { (dev_fns.get_device_queue)(device, queue_family, 0, &raw mut queue) };

        // Command pool & primary command buffer.
        let cp_ci = VkCommandPoolCreateInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
            pNext: ptr::null(),
            flags: VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,
            queueFamilyIndex: queue_family,
        };
        let mut cmd_pool = VK_NULL_HANDLE;
        vk_check(
            unsafe {
                (dev_fns.create_command_pool)(
                    device,
                    &raw const cp_ci,
                    ptr::null(),
                    &raw mut cmd_pool,
                )
            },
            "vkCreateCommandPool",
        )?;

        let cb_ai = VkCommandBufferAllocateInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
            pNext: ptr::null(),
            commandPool: cmd_pool,
            level: VK_COMMAND_BUFFER_LEVEL_PRIMARY,
            commandBufferCount: 1,
        };
        let mut cmd_buf: VkCommandBuffer = ptr::null_mut();
        vk_check(
            unsafe {
                (dev_fns.allocate_command_buffers)(device, &raw const cb_ai, &raw mut cmd_buf)
            },
            "vkAllocateCommandBuffers",
        )?;

        let fence_ci = VkFenceCreateInfo {
            sType: VK_STRUCTURE_TYPE_FENCE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
        };
        let mut fence = VK_NULL_HANDLE;
        vk_check(
            unsafe {
                (dev_fns.create_fence)(device, &raw const fence_ci, ptr::null(), &raw mut fence)
            },
            "vkCreateFence",
        )?;

        // Descriptor pool resettable once per frame.
        let pool_sizes = [
            VkDescriptorPoolSize {
                ty: VK_DESCRIPTOR_TYPE_STORAGE_IMAGE,
                descriptorCount: 1024,
            },
            VkDescriptorPoolSize {
                ty: VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
                descriptorCount: 2048,
            },
            VkDescriptorPoolSize {
                ty: VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER,
                descriptorCount: 1024,
            },
        ];
        let dp_ci = VkDescriptorPoolCreateInfo {
            sType: VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            maxSets: 1024,
            poolSizeCount: pool_sizes.len() as u32,
            pPoolSizes: pool_sizes.as_ptr(),
        };
        let mut desc_pool = VK_NULL_HANDLE;
        vk_check(
            unsafe {
                (dev_fns.create_descriptor_pool)(
                    device,
                    &raw const dp_ci,
                    ptr::null(),
                    &raw mut desc_pool,
                )
            },
            "vkCreateDescriptorPool",
        )?;

        let linear_sampler = create_sampler(&dev_fns, device, VK_FILTER_LINEAR)?;
        let nearest_sampler = create_sampler(&dev_fns, device, VK_FILTER_NEAREST)?;

        // Persistent mapped UBO ring buffer.
        let ubo_ring = create_host_buffer(
            &dev_fns,
            device,
            &mem_props,
            (UBO_SLOTS_PER_FRAME * UBO_SLOT_STRIDE) as u64,
            VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT,
        )?;

        // Compile all 8 SPIR-V compute pipelines.
        let solid_pipe = build_compute_pipeline(
            &dev_fns,
            device,
            SOLID_SQUIRCLE_SPV,
            &[desc_binding(0, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE)],
            std::mem::size_of::<SolidPush>() as u32,
        )?;
        let surface_pipe = build_compute_pipeline(
            &dev_fns,
            device,
            SURFACE_COMPOSITE_SPV,
            &[
                desc_binding(0, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE),
                desc_binding(1, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER),
                desc_binding(2, VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER),
            ],
            0,
        )?;
        let crossfade_pipe = build_compute_pipeline(
            &dev_fns,
            device,
            CROSSFADE_SURFACE_SPV,
            &[
                desc_binding(0, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE),
                desc_binding(1, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER),
                desc_binding(2, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER),
                desc_binding(3, VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER),
            ],
            0,
        )?;
        let kawase_pipe = build_compute_pipeline(
            &dev_fns,
            device,
            KAWASE_BLUR_SPV,
            &[
                desc_binding(0, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE),
                desc_binding(1, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER),
            ],
            std::mem::size_of::<KawasePush>() as u32,
        )?;
        let backdrop_pipe = build_compute_pipeline(
            &dev_fns,
            device,
            BACKDROP_BLUR_SPV,
            &[
                desc_binding(0, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE),
                desc_binding(1, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER),
            ],
            std::mem::size_of::<BackdropBlurPush>() as u32,
        )?;
        let shadow_pipe = build_compute_pipeline(
            &dev_fns,
            device,
            WINDOW_SHADOW_SPV,
            &[desc_binding(0, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE)],
            std::mem::size_of::<ShadowPush>() as u32,
        )?;
        let glass_pipe = build_compute_pipeline(
            &dev_fns,
            device,
            LIQUID_GLASS_SPV,
            &[
                desc_binding(0, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE),
                desc_binding(1, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER),
                desc_binding(2, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER),
                desc_binding(3, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER),
                desc_binding(4, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER),
                desc_binding(5, VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER),
            ],
            0,
        )?;
        let text_pipe = build_compute_pipeline(
            &dev_fns,
            device,
            TEXT_GLYPH_SPV,
            &[
                desc_binding(0, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE),
                desc_binding(1, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER),
            ],
            std::mem::size_of::<TextPush>() as u32,
        )?;
        let present_pipe = build_compute_pipeline(
            &dev_fns,
            device,
            TONEMAP_PRESENT_SPV,
            &[
                desc_binding(0, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER),
                desc_binding(1, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE),
                desc_binding(2, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE),
                desc_binding(3, VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER),
            ],
            0,
        )?;

        // Upload 1x1 transparent dummy texture and embedded glyph atlas.
        let dummy_tex = upload_image_bytes(
            &dev_fns,
            device,
            &mem_props,
            queue,
            cmd_buf,
            fence,
            1,
            1,
            VK_FORMAT_R8G8B8A8_UNORM,
            &[0, 0, 0, 0],
        )?;
        let mut glyph_atlas_cpu = GlyphAtlas::new();
        let _ = glyph_atlas_cpu.take_dirty_rect();
        let glyph_atlas = upload_image_bytes(
            &dev_fns,
            device,
            &mem_props,
            queue,
            cmd_buf,
            fence,
            glyph_atlas_cpu.width(),
            glyph_atlas_cpu.height(),
            VK_FORMAT_R8G8B8A8_UNORM,
            glyph_atlas_cpu.pixels(),
        )?;

        info!(
            device = %capabilities.device_name,
            api = %capabilities.api_version_string(),
            software = capabilities.is_software,
            hdr10 = capabilities.supports_hdr10_format,
            dmabuf = capabilities.supports_dmabuf_import,
            "initialized Vulkan 1.3 linear F16/HDR Plane 4 renderer"
        );

        Ok(Self {
            _lib: lib,
            instance,
            inst_fns,
            _phys_device: phys_device,
            mem_props,
            device,
            dev_fns,
            queue,
            cmd_pool,
            cmd_buf,
            fence,
            desc_pool,
            linear_sampler,
            nearest_sampler,
            ubo_ring,
            ubo_cursor: 0,
            dummy_tex,
            glyph_atlas,
            glyph_atlas_cpu,
            solid_pipe,
            surface_pipe,
            crossfade_pipe,
            kawase_pipe,
            backdrop_pipe,
            shadow_pipe,
            glass_pipe,
            text_pipe,
            present_pipe,
            targets: None,
            textures: HashMap::new(),
            capabilities,
            clear_color: DEFAULT_VK_CLEAR_LINEAR,
            clip_box: None,
        })
    }

    #[must_use]
    pub fn capabilities(&self) -> &VulkanCapabilities {
        &self.capabilities
    }

    /// Upload an 8-bit RGBA client buffer into the Vulkan texture cache keyed by `buffer_id`.
    pub fn import_rgba8(
        &mut self,
        buffer_id: u64,
        width: u32,
        height: u32,
        rgba: &[u8],
        opaque: bool,
    ) -> Result<(), RenderError> {
        let expected = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        if rgba.len() != expected {
            return Err(RenderError::Backend(format!(
                "import_rgba8 size mismatch: got {}, expected {}",
                rgba.len(),
                expected
            )));
        }
        let img = upload_image_bytes(
            &self.dev_fns,
            self.device,
            &self.mem_props,
            self.queue,
            self.cmd_buf,
            self.fence,
            width.max(1),
            height.max(1),
            VK_FORMAT_R8G8B8A8_UNORM,
            rgba,
        )?;
        if let Some(old) = self
            .textures
            .insert(buffer_id, VulkanTexture { image: img, opaque })
        {
            destroy_image(&self.dev_fns, self.device, old.image);
        }
        Ok(())
    }

    /// Upload a high-precision 32-bit float RGBA client buffer (for HDR10/PQ, HLG, or scRGB
    /// floating-point surface inputs) into the Vulkan texture cache keyed by `buffer_id`.
    pub fn import_rgba32f(
        &mut self,
        buffer_id: u64,
        width: u32,
        height: u32,
        rgba_f32: &[f32],
        opaque: bool,
    ) -> Result<(), RenderError> {
        let expected = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        if rgba_f32.len() != expected {
            return Err(RenderError::Backend(format!(
                "import_rgba32f size mismatch: got {}, expected {}",
                rgba_f32.len(),
                expected
            )));
        }
        // SAFETY: `f32` slice has no padding and valid byte representation for memcpy to staging buffer.
        let bytes = unsafe {
            std::slice::from_raw_parts(
                rgba_f32.as_ptr().cast::<u8>(),
                std::mem::size_of_val(rgba_f32),
            )
        };
        let img = upload_image_bytes(
            &self.dev_fns,
            self.device,
            &self.mem_props,
            self.queue,
            self.cmd_buf,
            self.fence,
            width.max(1),
            height.max(1),
            VK_FORMAT_R32G32B32A32_SFLOAT,
            bytes,
        )?;
        if let Some(old) = self
            .textures
            .insert(buffer_id, VulkanTexture { image: img, opaque })
        {
            destroy_image(&self.dev_fns, self.device, old.image);
        }
        Ok(())
    }

    pub fn remove_texture(&mut self, buffer_id: u64) {
        if let Some(old) = self.textures.remove(&buffer_id) {
            destroy_image(&self.dev_fns, self.device, old.image);
        }
    }

    pub fn clear_textures(&mut self) {
        for (_, old) in self.textures.drain() {
            destroy_image(&self.dev_fns, self.device, old.image);
        }
    }

    /// Render `graph` through the Vulkan 1.3 linear `F16` pipeline and return `(FrameStats, HdrFrame)`.
    pub fn render_hdr(
        &mut self,
        graph: &RenderGraph,
    ) -> Result<(FrameStats, HdrFrame), RenderError> {
        let (stats, width, height) = self.execute_graph_internal(graph, true)?;
        let targets = self.targets.as_ref().expect("targets allocated");
        let floats = (width as usize) * (height as usize) * 4;
        let mut rgba_f32 = vec![0.0_f32; floats];
        unsafe {
            ptr::copy_nonoverlapping(
                targets.readback_f32.mapped.cast::<f32>(),
                rgba_f32.as_mut_ptr(),
                floats,
            );
        }
        let frame = HdrFrame::from_f32(width, height, rgba_f32, graph.output_color.clone())?;
        Ok((stats, frame))
    }

    /// Render `graph` through the Vulkan 1.3 linear `F16` pipeline and return 8-bit `(FrameStats, RgbaFrame)`.
    pub fn render_rgba(
        &mut self,
        graph: &RenderGraph,
    ) -> Result<(FrameStats, RgbaFrame), RenderError> {
        let (stats, width, height) = self.execute_graph_internal(graph, false)?;
        let targets = self.targets.as_ref().expect("targets allocated");
        let byte_len = (width as usize) * (height as usize) * 4;
        let mut pixels = vec![0u8; byte_len];
        unsafe {
            ptr::copy_nonoverlapping(targets.readback_rgba8.mapped, pixels.as_mut_ptr(), byte_len);
        }
        let frame = RgbaFrame::from_rgba(width, height, pixels)
            .map_err(|e| RenderError::Backend(format!("rgba8 readback error: {e}")))?;
        Ok((stats, frame))
    }

    /// Render `graph` in HDR10 / 10-bit mode and pack into `A2B10G10R10` (`u32`) scanout pixels.
    pub fn render_abgr2101010(
        &mut self,
        graph: &RenderGraph,
    ) -> Result<(FrameStats, Vec<u32>), RenderError> {
        let (stats, hdr) = self.render_hdr(graph)?;
        Ok((stats, hdr.pack_abgr2101010()))
    }

    fn ensure_targets(&mut self, width: u32, height: u32) -> Result<(), RenderError> {
        let w = width.max(1);
        let h = height.max(1);
        if self
            .targets
            .as_ref()
            .is_some_and(|t| t.width == w && t.height == h)
        {
            return Ok(());
        }
        if let Some(old) = self.targets.take() {
            destroy_targets(&self.dev_fns, self.device, old);
        }
        let f16_usage = VK_IMAGE_USAGE_STORAGE_BIT
            | VK_IMAGE_USAGE_SAMPLED_BIT
            | VK_IMAGE_USAGE_TRANSFER_DST_BIT
            | VK_IMAGE_USAGE_TRANSFER_SRC_BIT;
        let out_usage = VK_IMAGE_USAGE_STORAGE_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT;

        let scene_f16 = create_gpu_image(
            &self.dev_fns,
            self.device,
            &self.mem_props,
            w,
            h,
            VK_FORMAT_R16G16B16A16_SFLOAT,
            f16_usage,
        )?;
        let sharp_srgb = create_gpu_image(
            &self.dev_fns,
            self.device,
            &self.mem_props,
            w,
            h,
            VK_FORMAT_R16G16B16A16_SFLOAT,
            f16_usage,
        )?;
        let frost_srgb = create_gpu_image(
            &self.dev_fns,
            self.device,
            &self.mem_props,
            w,
            h,
            VK_FORMAT_R16G16B16A16_SFLOAT,
            f16_usage,
        )?;
        let frost_wide_srgb = create_gpu_image(
            &self.dev_fns,
            self.device,
            &self.mem_props,
            w,
            h,
            VK_FORMAT_R16G16B16A16_SFLOAT,
            f16_usage,
        )?;
        let xray_srgb = create_gpu_image(
            &self.dev_fns,
            self.device,
            &self.mem_props,
            w,
            h,
            VK_FORMAT_R16G16B16A16_SFLOAT,
            f16_usage,
        )?;

        let mut kawase_chain = Vec::with_capacity(MAX_KAWASE_LEVELS);
        let mut kw = w;
        let mut kh = h;
        for _ in 0..MAX_KAWASE_LEVELS {
            kw = (kw / 2).max(1);
            kh = (kh / 2).max(1);
            kawase_chain.push(create_gpu_image(
                &self.dev_fns,
                self.device,
                &self.mem_props,
                kw,
                kh,
                VK_FORMAT_R16G16B16A16_SFLOAT,
                f16_usage,
            )?);
        }

        let out_f32 = create_gpu_image(
            &self.dev_fns,
            self.device,
            &self.mem_props,
            w,
            h,
            VK_FORMAT_R32G32B32A32_SFLOAT,
            out_usage,
        )?;
        let out_rgba8 = create_gpu_image(
            &self.dev_fns,
            self.device,
            &self.mem_props,
            w,
            h,
            VK_FORMAT_R8G8B8A8_UNORM,
            out_usage,
        )?;

        let readback_f32 = create_host_buffer(
            &self.dev_fns,
            self.device,
            &self.mem_props,
            u64::from(w) * u64::from(h) * 16,
            VK_BUFFER_USAGE_TRANSFER_DST_BIT,
        )?;
        let readback_rgba8 = create_host_buffer(
            &self.dev_fns,
            self.device,
            &self.mem_props,
            u64::from(w) * u64::from(h) * 4,
            VK_BUFFER_USAGE_TRANSFER_DST_BIT,
        )?;

        self.targets = Some(FrameTargets {
            width: w,
            height: h,
            scene_f16,
            sharp_srgb,
            frost_srgb,
            frost_wide_srgb,
            xray_srgb,
            kawase_chain,
            out_f32,
            out_rgba8,
            readback_f32,
            readback_rgba8,
        });
        Ok(())
    }

    fn alloc_ubo<T: Copy>(&mut self, val: &T) -> Result<(u64, u64), RenderError> {
        let slot = self.ubo_cursor;
        if slot >= UBO_SLOTS_PER_FRAME {
            return Err(RenderError::Backend(
                "Vulkan per-frame UBO ring exhausted".to_string(),
            ));
        }
        self.ubo_cursor += 1;
        let offset = (slot * UBO_SLOT_STRIDE) as u64;
        let size = std::mem::size_of::<T>() as u64;
        unsafe {
            ptr::copy_nonoverlapping(
                (val as *const T).cast::<u8>(),
                self.ubo_ring.mapped.add(offset as usize),
                size as usize,
            );
        }
        Ok((offset, size))
    }

    fn alloc_descriptor_set(
        &self,
        layout: VkDescriptorSetLayout,
    ) -> Result<VkDescriptorSet, RenderError> {
        let ai = VkDescriptorSetAllocateInfo {
            sType: VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
            pNext: ptr::null(),
            descriptorPool: self.desc_pool,
            descriptorSetCount: 1,
            pSetLayouts: &raw const layout,
        };
        let mut set = VK_NULL_HANDLE;
        vk_check(
            unsafe {
                (self.dev_fns.allocate_descriptor_sets)(self.device, &raw const ai, &raw mut set)
            },
            "vkAllocateDescriptorSets",
        )?;
        Ok(set)
    }

    fn execute_graph_internal(
        &mut self,
        graph: &RenderGraph,
        readback_hdr: bool,
    ) -> Result<(FrameStats, u32, u32), RenderError> {
        let scale = graph.kms_plan.scale.clamp(0.25, 8.0);
        let width = (graph.output_rect.w * scale).round().max(1.0) as u32;
        let height = (graph.output_rect.h * scale).round().max(1.0) as u32;
        self.ensure_targets(width, height)?;

        // Pre-shape and rasterize all text runs into `glyph_atlas_cpu` before beginning the
        // command buffer so any dirty atlas upload completes cleanly prior to rendering.
        let mut laid_out_text: Vec<(Vec<PositionedGlyph>, f32)> = Vec::new();
        for pass in &graph.passes {
            if let PassKind::MainComposite { ops } = &pass.kind {
                for op in ops {
                    if let DrawOp::Text {
                        rect,
                        text,
                        font_size,
                        font,
                        ..
                    } = op
                    {
                        let (glyphs, _total_w, line_h) = self.glyph_atlas_cpu.layout_text_line(
                            text,
                            font,
                            rect.w * scale,
                            *font_size * scale,
                        );
                        laid_out_text.push((glyphs, line_h));
                    }
                }
            }
        }
        if self.glyph_atlas_cpu.take_dirty_rect().is_some() {
            let updated = upload_image_bytes(
                &self.dev_fns,
                self.device,
                &self.mem_props,
                self.queue,
                self.cmd_buf,
                self.fence,
                self.glyph_atlas_cpu.width(),
                self.glyph_atlas_cpu.height(),
                VK_FORMAT_R8G8B8A8_UNORM,
                self.glyph_atlas_cpu.pixels(),
            )?;
            let old = std::mem::replace(&mut self.glyph_atlas, updated);
            destroy_image(&self.dev_fns, self.device, old);
        }
        let mut text_cursor = 0usize;

        // Reset per-frame descriptor pool & UBO cursor.
        vk_check(
            unsafe { (self.dev_fns.reset_descriptor_pool)(self.device, self.desc_pool, 0) },
            "vkResetDescriptorPool",
        )?;
        self.ubo_cursor = 0;

        vk_check(
            unsafe { (self.dev_fns.reset_command_buffer)(self.cmd_buf, 0) },
            "vkResetCommandBuffer",
        )?;
        let begin = VkCommandBufferBeginInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
            pNext: ptr::null(),
            flags: VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
            pInheritanceInfo: ptr::null(),
        };
        vk_check(
            unsafe { (self.dev_fns.begin_command_buffer)(self.cmd_buf, &raw const begin) },
            "vkBeginCommandBuffer",
        )?;

        let working_prim = graph.output_color.primaries.chromaticities();
        let srgb_to_working = gamut_conversion_matrix(&ColorPrimaries::SRGB, &working_prim, true);
        let clear_rgb =
            srgb_to_working.mul_vec3([self.clear_color.r, self.clear_color.g, self.clear_color.b]);

        // Clear linear F16 scene image.
        {
            let targets = self.targets.as_mut().expect("targets");
            transition_image(
                &self.dev_fns,
                self.cmd_buf,
                &mut targets.scene_f16,
                VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
            );
            let clear = VkClearColorValue {
                float32: [
                    clear_rgb[0].max(0.0),
                    clear_rgb[1].max(0.0),
                    clear_rgb[2].max(0.0),
                    1.0,
                ],
            };
            let range = full_color_range();
            unsafe {
                (self.dev_fns.cmd_clear_color_image)(
                    self.cmd_buf,
                    targets.scene_f16.image,
                    VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                    &raw const clear,
                    1,
                    &raw const range,
                );
            }
            transition_image(
                &self.dev_fns,
                self.cmd_buf,
                &mut targets.scene_f16,
                VK_IMAGE_LAYOUT_GENERAL,
            );
        }

        let mut stats = FrameStats {
            pass_count: graph.passes.len(),
            direct_scanout: graph.direct_scanout,
            hardware_cursor_plane: graph.kms_plan.uses_hardware_cursor(),
            unique_surface_sources: graph.unique_surface_sources,
            culled_nodes: graph.culled_nodes,
            overlay_planes: graph.kms_plan.overlays.len(),
            hdr_active: graph.output_color.is_hdr(),
            renderer_kind: ActiveRendererKind::Vulkan,
            ..FrameStats::default()
        };
        let mut max_scene_peak_ref = graph.output_color.peak_in_ref_white_units().max(1.0);

        let out_origin = graph.output_rect;
        let to_phys_rect = |r: Rect| -> [f32; 4] {
            [
                (r.x - out_origin.x) * scale,
                (r.y - out_origin.y) * scale,
                r.w * scale,
                r.h * scale,
            ]
        };
        // A quad that samples a texture lands on whole physical pixels, as in the GLES path
        // (see `crate::graph::snap_span`), so a buffer at the output's scale is drawn 1:1.
        let to_phys_texture_rect = |r: Rect| -> [f32; 4] {
            let (x, w) = crate::graph::snap_span(r.x - out_origin.x, r.w, scale);
            let (y, h) = crate::graph::snap_span(r.y - out_origin.y, r.h, scale);
            [x, y, w, h]
        };

        for pass in &graph.passes {
            match &pass.kind {
                PassKind::DirectScanout { buffer, .. } => {
                    // When rendering offscreen on Vulkan, draw the direct-scanout surface directly.
                    let rect = to_phys_rect(out_origin);
                    let xform = SurfaceColorTransform::new(
                        &graph.output_color,
                        &working_prim,
                        poise_math::RenderingIntent::Perceptual,
                    );
                    if let Some(tex) = self.textures.get(&buffer.id) {
                        let view = tex.image.view;
                        let opaque = buffer.opaque || tex.opaque;
                        self.record_surface_draw(
                            rect,
                            [0.0, 0.0, 1.0, 1.0],
                            0.0,
                            2.0,
                            1.0,
                            None,
                            false,
                            opaque,
                            false,
                            xform,
                            view,
                            width,
                            height,
                        )?;
                    } else {
                        stats.missing_textures += 1;
                    }
                    stats.draw_op_count += 1;
                }
                PassKind::MipmapDownscale { .. } => stats.mipmap_passes += 1,
                PassKind::OffscreenGroup { .. } => stats.offscreen_group_passes += 1,
                PassKind::BackdropBlur { .. } => stats.blur_passes += 1,
                PassKind::LiquidGlass { .. } => stats.liquid_glass_passes += 1,
                PassKind::CustomPass(_) => stats.custom_passes += 1,
                PassKind::MainComposite { ops } => {
                    self.clip_box = None;
                    for op in ops {
                        stats.draw_op_count += 1;
                        match op {
                            DrawOp::Clip { rect } => {
                                // Snapped to whole physical pixels, like the GLES scissor.
                                self.clip_box = rect.map(|r| {
                                    let p = to_phys_rect(r);
                                    [
                                        p[0].round(),
                                        p[1].round(),
                                        (p[0] + p[2]).round(),
                                        (p[1] + p[3]).round(),
                                    ]
                                });
                            }
                            DrawOp::SolidRect {
                                rect,
                                color,
                                opacity,
                                clip,
                                ..
                            } => {
                                let mapped = srgb_to_working.mul_vec3([color.r, color.g, color.b]);
                                let (cr, exp) =
                                    clip.map_or((0.0, 2.0), |c| (c.radius * scale, c.exponent));
                                self.record_solid_draw(
                                    to_phys_rect(*rect),
                                    [
                                        mapped[0].max(0.0),
                                        mapped[1].max(0.0),
                                        mapped[2].max(0.0),
                                        color.a,
                                    ],
                                    cr,
                                    exp,
                                    *opacity,
                                    0.0,
                                    0.0,
                                    width,
                                    height,
                                )?;
                            }
                            DrawOp::HaloOutline {
                                rect,
                                color,
                                thickness,
                                opacity,
                                clip,
                                rim_highlight,
                                ..
                            } => {
                                let mapped = srgb_to_working.mul_vec3([color.r, color.g, color.b]);
                                let (cr, exp) =
                                    clip.map_or((0.0, 2.0), |c| (c.radius * scale, c.exponent));
                                self.record_solid_draw(
                                    to_phys_rect(*rect),
                                    [
                                        mapped[0].max(0.0),
                                        mapped[1].max(0.0),
                                        mapped[2].max(0.0),
                                        color.a,
                                    ],
                                    cr,
                                    exp,
                                    *opacity,
                                    *rim_highlight,
                                    (*thickness * scale).max(1.0),
                                    width,
                                    height,
                                )?;
                            }
                            DrawOp::Text {
                                rect,
                                color,
                                opacity,
                                ..
                            } => {
                                let mapped = srgb_to_working.mul_vec3([color.r, color.g, color.b]);
                                let col = [
                                    mapped[0].max(0.0),
                                    mapped[1].max(0.0),
                                    mapped[2].max(0.0),
                                    color.a,
                                ];
                                let (glyphs, line_h) = &laid_out_text[text_cursor];
                                text_cursor += 1;
                                let phys = to_phys_rect(*rect);
                                let base_x = phys[0].round();
                                let base_y = (phys[1] + (phys[3] - *line_h) * 0.5).round();
                                if !glyphs.is_empty() {
                                    stats.text_draw_calls += 1;
                                }
                                for g in glyphs {
                                    self.record_text_draw(
                                        [base_x + g.x, base_y + g.y, g.w, g.h],
                                        g.uv,
                                        col,
                                        *opacity,
                                        width,
                                        height,
                                    )?;
                                }
                            }
                            DrawOp::OffscreenGroup { .. } => {}
                            DrawOp::Surface {
                                buffer,
                                src_rect,
                                world_bounds,
                                opacity,
                                clip,
                                fill_key,
                                srgb_blend,
                                color_description,
                                rendering_intent,
                                ..
                            } => {
                                let xform = SurfaceColorTransform::new(
                                    color_description,
                                    &working_prim,
                                    *rendering_intent,
                                );
                                max_scene_peak_ref = max_scene_peak_ref.max(xform.src_peak_ref);
                                let (cr, exp) =
                                    clip.map_or((0.0, 2.0), |c| (c.radius * scale, c.exponent));
                                if let Some(tex) = self.textures.get(&buffer.id) {
                                    let tw = tex.image.width.max(1) as f32;
                                    let th = tex.image.height.max(1) as f32;
                                    let src_uv = match src_rect {
                                        Some(sr) if sr.w > 0.0 && sr.h > 0.0 => [
                                            (sr.x / tw).clamp(0.0, 1.0),
                                            (sr.y / th).clamp(0.0, 1.0),
                                            (sr.w / tw).clamp(0.0, 1.0),
                                            (sr.h / th).clamp(0.0, 1.0),
                                        ],
                                        _ => [0.0, 0.0, 1.0, 1.0],
                                    };
                                    let view = tex.image.view;
                                    let opaque = buffer.opaque || tex.opaque;
                                    self.record_surface_draw(
                                        to_phys_texture_rect(*world_bounds),
                                        src_uv,
                                        cr,
                                        exp,
                                        *opacity,
                                        *fill_key,
                                        false,
                                        opaque,
                                        *srgb_blend,
                                        xform,
                                        view,
                                        width,
                                        height,
                                    )?;
                                } else {
                                    stats.missing_textures += 1;
                                }
                            }
                            DrawOp::CrossfadeSurface {
                                old_buffer,
                                old_src_rect,
                                old_logical_size,
                                new_buffer,
                                new_src_rect,
                                new_logical_size,
                                world_bounds,
                                blend,
                                scale_both,
                                edge_fill_color,
                                edge_fill_alpha,
                                opacity,
                                clip,
                                srgb_blend,
                                color_description,
                                rendering_intent,
                                ..
                            } => {
                                let xform = SurfaceColorTransform::new(
                                    color_description,
                                    &working_prim,
                                    *rendering_intent,
                                );
                                max_scene_peak_ref = max_scene_peak_ref.max(xform.src_peak_ref);
                                let (cr, exp) =
                                    clip.map_or((0.0, 2.0), |c| (c.radius * scale, c.exponent));
                                let compute_src_uv = |tex: &VulkanTexture, sr: Option<Rect>| {
                                    let tw = tex.image.width.max(1) as f32;
                                    let th = tex.image.height.max(1) as f32;
                                    match sr {
                                        Some(r) if r.w > 0.0 && r.h > 0.0 => [
                                            (r.x / tw).clamp(0.0, 1.0),
                                            (r.y / th).clamp(0.0, 1.0),
                                            (r.w / tw).clamp(0.0, 1.0),
                                            (r.h / th).clamp(0.0, 1.0),
                                        ],
                                        _ => [0.0, 0.0, 1.0, 1.0],
                                    }
                                };
                                let old_tex = self.textures.get(&old_buffer.id);
                                let new_tex = self.textures.get(&new_buffer.id);
                                match (old_tex, new_tex) {
                                    (Some(ot), Some(nt)) => {
                                        let old_uv = compute_src_uv(ot, *old_src_rect);
                                        let new_uv = compute_src_uv(nt, *new_src_rect);
                                        let old_view = ot.image.view;
                                        let new_view = nt.image.view;
                                        let old_opaque = old_buffer.opaque || ot.opaque;
                                        let new_opaque = new_buffer.opaque || nt.opaque;
                                        let edge_col = edge_fill_color.map_or([0.0; 4], |c| {
                                            let m = srgb_to_working.mul_vec3([c.r, c.g, c.b]);
                                            [m[0].max(0.0), m[1].max(0.0), m[2].max(0.0), c.a]
                                        });
                                        let edge_alpha = if edge_fill_color.is_some() {
                                            *edge_fill_alpha
                                        } else {
                                            0.0
                                        };
                                        self.record_crossfade_draw(
                                            to_phys_texture_rect(*world_bounds),
                                            old_uv,
                                            new_uv,
                                            [
                                                (old_logical_size.0 * scale).max(1.0),
                                                (old_logical_size.1 * scale).max(1.0),
                                                (new_logical_size.0 * scale).max(1.0),
                                                (new_logical_size.1 * scale).max(1.0),
                                            ],
                                            cr,
                                            exp,
                                            *opacity,
                                            *blend,
                                            *scale_both,
                                            edge_col,
                                            edge_alpha,
                                            false,
                                            old_opaque,
                                            false,
                                            new_opaque,
                                            *srgb_blend,
                                            xform,
                                            old_view,
                                            new_view,
                                            width,
                                            height,
                                        )?;
                                    }
                                    (Some(ot), None) => {
                                        let src_uv = compute_src_uv(ot, *old_src_rect);
                                        let view = ot.image.view;
                                        let opaque = old_buffer.opaque || ot.opaque;
                                        self.record_surface_draw(
                                            to_phys_texture_rect(*world_bounds),
                                            src_uv,
                                            cr,
                                            exp,
                                            *opacity,
                                            None,
                                            false,
                                            opaque,
                                            *srgb_blend,
                                            xform,
                                            view,
                                            width,
                                            height,
                                        )?;
                                    }
                                    (None, Some(nt)) => {
                                        let src_uv = compute_src_uv(nt, *new_src_rect);
                                        let view = nt.image.view;
                                        let opaque = new_buffer.opaque || nt.opaque;
                                        self.record_surface_draw(
                                            to_phys_texture_rect(*world_bounds),
                                            src_uv,
                                            cr,
                                            exp,
                                            *opacity,
                                            None,
                                            false,
                                            opaque,
                                            *srgb_blend,
                                            xform,
                                            view,
                                            width,
                                            height,
                                        )?;
                                    }
                                    (None, None) => {
                                        stats.missing_textures += 1;
                                    }
                                }
                            }
                            DrawOp::XrayBlur { blur } => {
                                self.record_kawase_from_scene(
                                    blur.passes.clamp(1, MAX_BLUR_PASSES) as usize,
                                    blur.radius.max(0.5),
                                    KawaseTarget::Xray,
                                )?;
                            }
                            DrawOp::BackdropBlurOverlay {
                                rect,
                                blur,
                                xray,
                                opacity,
                                clip,
                                ..
                            } => {
                                if !*xray {
                                    self.record_kawase_from_scene(
                                        blur.passes.clamp(1, MAX_BLUR_PASSES) as usize,
                                        blur.radius.max(0.5),
                                        KawaseTarget::Frost,
                                    )?;
                                }
                                let (cr, exp) =
                                    clip.map_or((0.0, 2.0), |c| (c.radius * scale, c.exponent));
                                self.record_backdrop_blur_draw(
                                    to_phys_rect(*rect),
                                    cr,
                                    exp,
                                    *opacity,
                                    [blur.brightness, blur.contrast, blur.saturation, blur.noise],
                                    *xray,
                                    width,
                                    height,
                                )?;
                            }
                            DrawOp::WindowShadow {
                                window,
                                clip,
                                color,
                                blur_radius,
                                offset,
                                opacity,
                            } => {
                                let br = (*blur_radius * scale).max(0.5);
                                let win_p = to_phys_rect(*window);
                                let off_x = offset[0] * scale;
                                let off_y = offset[1] * scale;
                                let quad = [
                                    win_p[0] + off_x - br,
                                    win_p[1] + off_y - br,
                                    win_p[2] + br * 2.0,
                                    win_p[3] + br * 2.0,
                                ];
                                let (cr, exp) =
                                    clip.map_or((0.0, 2.0), |c| (c.radius * scale, c.exponent));
                                self.record_shadow_draw(
                                    quad,
                                    [
                                        color.r,
                                        color.g,
                                        color.b,
                                        (color.a * *opacity).clamp(0.0, 1.0),
                                    ],
                                    [win_p[2], win_p[3], off_x, off_y],
                                    [br, cr, exp, 0.0],
                                    width,
                                    height,
                                )?;
                            }
                            DrawOp::LiquidGlassOverlay {
                                origin,
                                shapes,
                                material,
                                effective_alpha,
                                surface_buffer,
                                surface_src_rect,
                                ..
                            } => {
                                if shapes.is_empty() || *effective_alpha <= 0.001 {
                                    continue;
                                }
                                let wide_radius =
                                    (material.effective_blur_radius() * scale).max(0.0);
                                let narrow_radius = (wide_radius * material.frost).max(0.0);
                                let has_frost = wide_radius >= 0.5;
                                let frost_reach = if has_frost {
                                    (narrow_radius / 1.5).clamp(0.0, 1.0)
                                } else {
                                    0.0
                                };
                                // 1. Sharp sRGB copy of scene under glass.
                                self.record_encode_scene_srgb()?;
                                if has_frost {
                                    let narrow_passes = blur_passes_for_radius(narrow_radius);
                                    let wide_passes = blur_passes_for_radius(wide_radius);
                                    self.record_kawase_from_sharp(
                                        narrow_passes,
                                        blur_offset_for_radius(narrow_radius, narrow_passes),
                                        KawaseTarget::Frost,
                                    )?;
                                    self.record_kawase_from_sharp(
                                        wide_passes,
                                        blur_offset_for_radius(wide_radius, wide_passes),
                                        KawaseTarget::FrostWide,
                                    )?;
                                }
                                self.record_liquid_glass_draw(
                                    *origin,
                                    shapes,
                                    material,
                                    *effective_alpha,
                                    has_frost,
                                    frost_reach,
                                    *surface_buffer,
                                    *surface_src_rect,
                                    scale,
                                    out_origin,
                                    width,
                                    height,
                                )?;
                            }
                        }
                    }
                }
            }
        }

        // Final tone-map & color-space encoding presentation pass.
        let out_xform =
            OutputColorTransform::new(&working_prim, &graph.output_color, max_scene_peak_ref);
        self.record_present_and_copy(out_xform, width, height, readback_hdr)?;

        vk_check(
            unsafe { (self.dev_fns.end_command_buffer)(self.cmd_buf) },
            "vkEndCommandBuffer",
        )?;

        vk_check(
            unsafe { (self.dev_fns.reset_fences)(self.device, 1, &raw const self.fence) },
            "vkResetFences",
        )?;
        let submit = VkSubmitInfo {
            sType: VK_STRUCTURE_TYPE_SUBMIT_INFO,
            pNext: ptr::null(),
            waitSemaphoreCount: 0,
            pWaitSemaphores: ptr::null(),
            pWaitDstStageMask: ptr::null(),
            commandBufferCount: 1,
            pCommandBuffers: &raw const self.cmd_buf,
            signalSemaphoreCount: 0,
            pSignalSemaphores: ptr::null(),
        };
        vk_check(
            unsafe { (self.dev_fns.queue_submit)(self.queue, 1, &raw const submit, self.fence) },
            "vkQueueSubmit",
        )?;
        vk_check(
            unsafe {
                (self.dev_fns.wait_for_fences)(
                    self.device,
                    1,
                    &raw const self.fence,
                    VK_TRUE,
                    u64::MAX,
                )
            },
            "vkWaitForFences",
        )?;

        debug!(
            width,
            height,
            draw_ops = stats.draw_op_count,
            hdr = stats.hdr_active,
            "Vulkan 1.3 frame complete"
        );
        Ok((stats, width, height))
    }

    /// The scene clip of the ops being recorded, or the whole output.
    fn clip_or_output(&self, out_w: u32, out_h: u32) -> [f32; 4] {
        self.clip_box
            .unwrap_or([0.0, 0.0, out_w as f32, out_h as f32])
    }

    /// The UV box the taps of a kawase pass stay in: a whole source texel inside the scene clip,
    /// so a blur under a clip never reads what the clip hides. Without a clip, the whole image.
    fn kawase_clip_uv(&self, dst_w: u32, dst_h: u32, mode: f32) -> [f32; 4] {
        let (Some(b), Some(t)) = (self.clip_box, self.targets.as_ref()) else {
            return [0.0, 0.0, 1.0, 1.0];
        };
        let (fw, fh) = (
            t.scene_f16.width.max(1) as f32,
            t.scene_f16.height.max(1) as f32,
        );
        // A downsample reads a source twice its size, an upsample one half its size.
        let src_scale = if mode < 0.5 { 2.0 } else { 0.5 };
        let tx = 1.0 / (dst_w.max(1) as f32 * src_scale).max(1.0);
        let ty = 1.0 / (dst_h.max(1) as f32 * src_scale).max(1.0);
        let axis = |lo: f32, hi: f32, t: f32| {
            let (a, b) = (lo + t, hi - t);
            if a <= b {
                (a, b)
            } else {
                ((lo + hi) * 0.5, (lo + hi) * 0.5)
            }
        };
        let (u0, u1) = axis(b[0] / fw, b[2] / fw, tx);
        let (v0, v1) = axis(b[1] / fh, b[3] / fh, ty);
        [u0, v0, u1, v1]
    }

    #[allow(clippy::too_many_arguments)]
    fn record_solid_draw(
        &mut self,
        rect: [f32; 4],
        color: [f32; 4],
        corner_radius: f32,
        squircle_exp: f32,
        opacity: f32,
        rim_highlight: f32,
        border_thickness: f32,
        out_w: u32,
        out_h: u32,
    ) -> Result<(), RenderError> {
        if rect[2] <= 0.0 || rect[3] <= 0.0 {
            return Ok(());
        }
        let set = self.alloc_descriptor_set(self.solid_pipe.set_layout)?;
        let scene_view = self.targets.as_ref().expect("targets").scene_f16.view;
        update_storage_image(&self.dev_fns, self.device, set, 0, scene_view);

        // This path draws no transforms, so an unrounded rect is always axis-aligned: exact
        // box-filter coverage, sharp on whole pixels.
        let sharp = corner_radius <= 0.0;
        let push = SolidPush {
            rect,
            color,
            params: [corner_radius, squircle_exp, opacity, rim_highlight],
            extra: [
                border_thickness,
                out_w as f32,
                out_h as f32,
                if sharp { 1.0 } else { 0.0 },
            ],
            clip: self.clip_or_output(out_w, out_h),
        };
        // Every pixel from the one holding the left/top edge to the one holding the right/bottom.
        let span = |start: f32, len: f32| ((start + len).ceil() - start.floor()).max(1.0) as u32;
        let gx = span(rect[0], rect[2]).div_ceil(8).max(1);
        let gy = span(rect[1], rect[3]).div_ceil(8).max(1);
        unsafe {
            (self.dev_fns.cmd_bind_pipeline)(
                self.cmd_buf,
                VK_PIPELINE_BIND_POINT_COMPUTE,
                self.solid_pipe.pipeline,
            );
            (self.dev_fns.cmd_bind_descriptor_sets)(
                self.cmd_buf,
                VK_PIPELINE_BIND_POINT_COMPUTE,
                self.solid_pipe.pipeline_layout,
                0,
                1,
                &raw const set,
                0,
                ptr::null(),
            );
            (self.dev_fns.cmd_push_constants)(
                self.cmd_buf,
                self.solid_pipe.pipeline_layout,
                VK_SHADER_STAGE_COMPUTE_BIT,
                0,
                std::mem::size_of::<SolidPush>() as u32,
                (&raw const push).cast(),
            );
            (self.dev_fns.cmd_dispatch)(self.cmd_buf, gx, gy, 1);
        }
        self.scene_rw_barrier();
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn record_surface_draw(
        &mut self,
        rect: [f32; 4],
        src_uv: [f32; 4],
        corner_radius: f32,
        squircle_exp: f32,
        opacity: f32,
        fill_key: Option<poise_types::FillKey>,
        y_inverted: bool,
        opaque: bool,
        srgb_blend: bool,
        xform: SurfaceColorTransform,
        tex_view: VkImageView,
        out_w: u32,
        out_h: u32,
    ) -> Result<(), RenderError> {
        if rect[2] <= 0.0 || rect[3] <= 0.0 {
            return Ok(());
        }
        let (fk_rgba, fk_tol, fk_ramp) = match fill_key {
            Some(k) => (
                [k.color[0], k.color[1], k.color[2], k.alpha],
                k.tolerance,
                k.ramp,
            ),
            None => ([0.0; 4], 0.0, 0.0),
        };
        let rows = xform.gamut_matrix.to_std140_rows();
        let ubo = SurfaceParamsUbo {
            rect,
            src_uv,
            clip_params: [corner_radius, squircle_exp, opacity, xform.decode_scale],
            fill_key: fk_rgba,
            fill_key_params: [fk_tol, fk_ramp, xform.src_transfer.power_exponent(), 0.0],
            flags: [
                u32::from(y_inverted),
                u32::from(opaque),
                u32::from(srgb_blend),
                xform.src_transfer.shader_code(),
            ],
            gamut_row0: rows[0],
            gamut_row1: rows[1],
            gamut_row2: rows[2],
            output_size: [out_w, out_h, 0, 0],
            clip: self.clip_or_output(out_w, out_h),
        };
        let (ubo_off, ubo_sz) = self.alloc_ubo(&ubo)?;
        let set = self.alloc_descriptor_set(self.surface_pipe.set_layout)?;
        let scene_view = self.targets.as_ref().expect("targets").scene_f16.view;

        let img0 = VkDescriptorImageInfo {
            sampler: VK_NULL_HANDLE,
            imageView: scene_view,
            imageLayout: VK_IMAGE_LAYOUT_GENERAL,
        };
        let img1 = VkDescriptorImageInfo {
            sampler: self.linear_sampler,
            imageView: tex_view,
            imageLayout: VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
        };
        let buf2 = VkDescriptorBufferInfo {
            buffer: self.ubo_ring.buffer,
            offset: ubo_off,
            range: ubo_sz,
        };
        let writes = [
            write_img_desc(set, 0, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, &raw const img0),
            write_img_desc(
                set,
                1,
                VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
                &raw const img1,
            ),
            write_buf_desc(set, 2, &raw const buf2),
        ];
        unsafe {
            (self.dev_fns.update_descriptor_sets)(
                self.device,
                writes.len() as u32,
                writes.as_ptr(),
                0,
                ptr::null(),
            );
            (self.dev_fns.cmd_bind_pipeline)(
                self.cmd_buf,
                VK_PIPELINE_BIND_POINT_COMPUTE,
                self.surface_pipe.pipeline,
            );
            (self.dev_fns.cmd_bind_descriptor_sets)(
                self.cmd_buf,
                VK_PIPELINE_BIND_POINT_COMPUTE,
                self.surface_pipe.pipeline_layout,
                0,
                1,
                &raw const set,
                0,
                ptr::null(),
            );
            let gx = (rect[2].ceil() as u32).div_ceil(8).max(1);
            let gy = (rect[3].ceil() as u32).div_ceil(8).max(1);
            (self.dev_fns.cmd_dispatch)(self.cmd_buf, gx, gy, 1);
        }
        self.scene_rw_barrier();
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn record_crossfade_draw(
        &mut self,
        rect: [f32; 4],
        old_src_uv: [f32; 4],
        new_src_uv: [f32; 4],
        sizes_px: [f32; 4],
        corner_radius: f32,
        squircle_exp: f32,
        opacity: f32,
        blend: f32,
        scale_both: bool,
        edge_fill_color: [f32; 4],
        edge_fill_alpha: f32,
        old_y_inverted: bool,
        old_opaque: bool,
        new_y_inverted: bool,
        new_opaque: bool,
        srgb_blend: bool,
        xform: SurfaceColorTransform,
        old_view: VkImageView,
        new_view: VkImageView,
        out_w: u32,
        out_h: u32,
    ) -> Result<(), RenderError> {
        if rect[2] <= 0.0 || rect[3] <= 0.0 || opacity <= 0.001 {
            return Ok(());
        }
        let rows = xform.gamut_matrix.to_std140_rows();
        let ubo = CrossfadeParamsUbo {
            rect,
            old_src_uv,
            new_src_uv,
            sizes_px,
            clip_params: [corner_radius, squircle_exp, opacity, xform.decode_scale],
            blend_params: [
                blend.clamp(0.0, 1.0),
                edge_fill_alpha.clamp(0.0, 1.0),
                xform.src_transfer.power_exponent(),
                0.0,
            ],
            edge_fill_color,
            flags0: [
                u32::from(old_y_inverted),
                u32::from(old_opaque),
                u32::from(new_y_inverted),
                u32::from(new_opaque),
            ],
            flags1: [
                u32::from(scale_both),
                u32::from(srgb_blend),
                xform.src_transfer.shader_code(),
                0,
            ],
            gamut_row0: rows[0],
            gamut_row1: rows[1],
            gamut_row2: rows[2],
            output_size: [out_w, out_h, 0, 0],
            clip: self.clip_or_output(out_w, out_h),
        };
        let (ubo_off, ubo_sz) = self.alloc_ubo(&ubo)?;
        let set = self.alloc_descriptor_set(self.crossfade_pipe.set_layout)?;
        let scene_view = self.targets.as_ref().expect("targets").scene_f16.view;

        let img0 = VkDescriptorImageInfo {
            sampler: VK_NULL_HANDLE,
            imageView: scene_view,
            imageLayout: VK_IMAGE_LAYOUT_GENERAL,
        };
        let img1 = VkDescriptorImageInfo {
            sampler: self.linear_sampler,
            imageView: old_view,
            imageLayout: VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
        };
        let img2 = VkDescriptorImageInfo {
            sampler: self.linear_sampler,
            imageView: new_view,
            imageLayout: VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
        };
        let buf3 = VkDescriptorBufferInfo {
            buffer: self.ubo_ring.buffer,
            offset: ubo_off,
            range: ubo_sz,
        };
        let writes = [
            write_img_desc(set, 0, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, &raw const img0),
            write_img_desc(
                set,
                1,
                VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
                &raw const img1,
            ),
            write_img_desc(
                set,
                2,
                VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
                &raw const img2,
            ),
            write_buf_desc(set, 3, &raw const buf3),
        ];
        unsafe {
            (self.dev_fns.update_descriptor_sets)(
                self.device,
                writes.len() as u32,
                writes.as_ptr(),
                0,
                ptr::null(),
            );
            (self.dev_fns.cmd_bind_pipeline)(
                self.cmd_buf,
                VK_PIPELINE_BIND_POINT_COMPUTE,
                self.crossfade_pipe.pipeline,
            );
            (self.dev_fns.cmd_bind_descriptor_sets)(
                self.cmd_buf,
                VK_PIPELINE_BIND_POINT_COMPUTE,
                self.crossfade_pipe.pipeline_layout,
                0,
                1,
                &raw const set,
                0,
                ptr::null(),
            );
            let gx = (rect[2].ceil() as u32).div_ceil(8).max(1);
            let gy = (rect[3].ceil() as u32).div_ceil(8).max(1);
            (self.dev_fns.cmd_dispatch)(self.cmd_buf, gx, gy, 1);
        }
        self.scene_rw_barrier();
        Ok(())
    }

    fn record_text_draw(
        &mut self,
        rect: [f32; 4],
        uv_rect: [f32; 4],
        color: [f32; 4],
        opacity: f32,
        out_w: u32,
        out_h: u32,
    ) -> Result<(), RenderError> {
        if rect[2] <= 0.0 || rect[3] <= 0.0 {
            return Ok(());
        }
        let set = self.alloc_descriptor_set(self.text_pipe.set_layout)?;
        let scene_view = self.targets.as_ref().expect("targets").scene_f16.view;
        let img0 = VkDescriptorImageInfo {
            sampler: VK_NULL_HANDLE,
            imageView: scene_view,
            imageLayout: VK_IMAGE_LAYOUT_GENERAL,
        };
        let img1 = VkDescriptorImageInfo {
            sampler: self.nearest_sampler,
            imageView: self.glyph_atlas.view,
            imageLayout: VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
        };
        let writes = [
            write_img_desc(set, 0, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, &raw const img0),
            write_img_desc(
                set,
                1,
                VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
                &raw const img1,
            ),
        ];
        let push = TextPush {
            rect,
            uv_rect,
            color,
            params: [opacity, out_w as f32, out_h as f32, 0.0],
            clip: self.clip_or_output(out_w, out_h),
        };
        unsafe {
            (self.dev_fns.update_descriptor_sets)(
                self.device,
                writes.len() as u32,
                writes.as_ptr(),
                0,
                ptr::null(),
            );
            (self.dev_fns.cmd_bind_pipeline)(
                self.cmd_buf,
                VK_PIPELINE_BIND_POINT_COMPUTE,
                self.text_pipe.pipeline,
            );
            (self.dev_fns.cmd_bind_descriptor_sets)(
                self.cmd_buf,
                VK_PIPELINE_BIND_POINT_COMPUTE,
                self.text_pipe.pipeline_layout,
                0,
                1,
                &raw const set,
                0,
                ptr::null(),
            );
            (self.dev_fns.cmd_push_constants)(
                self.cmd_buf,
                self.text_pipe.pipeline_layout,
                VK_SHADER_STAGE_COMPUTE_BIT,
                0,
                std::mem::size_of::<TextPush>() as u32,
                (&raw const push).cast(),
            );
            let gx = (rect[2].ceil() as u32).div_ceil(8).max(1);
            let gy = (rect[3].ceil() as u32).div_ceil(8).max(1);
            (self.dev_fns.cmd_dispatch)(self.cmd_buf, gx, gy, 1);
        }
        self.scene_rw_barrier();
        Ok(())
    }

    fn record_encode_scene_srgb(&mut self) -> Result<(), RenderError> {
        let (w, h, src_view, dst_view) = {
            let t = self.targets.as_mut().expect("targets");
            transition_image(
                &self.dev_fns,
                self.cmd_buf,
                &mut t.scene_f16,
                VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
            );
            transition_image(
                &self.dev_fns,
                self.cmd_buf,
                &mut t.sharp_srgb,
                VK_IMAGE_LAYOUT_GENERAL,
            );
            (t.width, t.height, t.scene_f16.view, t.sharp_srgb.view)
        };
        self.dispatch_kawase(src_view, dst_view, w, h, 1.0, 2.0)?;
        {
            let t = self.targets.as_mut().expect("targets");
            transition_image(
                &self.dev_fns,
                self.cmd_buf,
                &mut t.sharp_srgb,
                VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
            );
            transition_image(
                &self.dev_fns,
                self.cmd_buf,
                &mut t.scene_f16,
                VK_IMAGE_LAYOUT_GENERAL,
            );
        }
        Ok(())
    }

    fn record_kawase_from_scene(
        &mut self,
        passes: usize,
        offset: f32,
        target: KawaseTarget,
    ) -> Result<(), RenderError> {
        self.record_encode_scene_srgb()?;
        self.record_kawase_from_sharp(passes, offset, target)
    }

    fn record_kawase_from_sharp(
        &mut self,
        passes: usize,
        offset: f32,
        target: KawaseTarget,
    ) -> Result<(), RenderError> {
        let levels = passes.clamp(1, MAX_KAWASE_LEVELS);
        // Downsample: sharp_srgb -> chain[0] -> ... -> chain[levels-1].
        for i in 0..levels {
            let (src_view, dst_view, dw, dh) = {
                let t = self.targets.as_mut().expect("targets");
                if i == 0 {
                    transition_image(
                        &self.dev_fns,
                        self.cmd_buf,
                        &mut t.sharp_srgb,
                        VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
                    );
                    transition_image(
                        &self.dev_fns,
                        self.cmd_buf,
                        &mut t.kawase_chain[0],
                        VK_IMAGE_LAYOUT_GENERAL,
                    );
                    (
                        t.sharp_srgb.view,
                        t.kawase_chain[0].view,
                        t.kawase_chain[0].width,
                        t.kawase_chain[0].height,
                    )
                } else {
                    transition_image(
                        &self.dev_fns,
                        self.cmd_buf,
                        &mut t.kawase_chain[i - 1],
                        VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
                    );
                    transition_image(
                        &self.dev_fns,
                        self.cmd_buf,
                        &mut t.kawase_chain[i],
                        VK_IMAGE_LAYOUT_GENERAL,
                    );
                    (
                        t.kawase_chain[i - 1].view,
                        t.kawase_chain[i].view,
                        t.kawase_chain[i].width,
                        t.kawase_chain[i].height,
                    )
                }
            };
            self.dispatch_kawase(src_view, dst_view, dw, dh, offset, 0.0)?;
        }

        // Upsample: chain[levels-1] -> ... -> chain[0] -> final target.
        for i in (0..levels).rev() {
            let (src_view, dst_view, dw, dh) = {
                let t = self.targets.as_mut().expect("targets");
                transition_image(
                    &self.dev_fns,
                    self.cmd_buf,
                    &mut t.kawase_chain[i],
                    VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
                );
                if i == 0 {
                    let dst_img = match target {
                        KawaseTarget::Frost => &mut t.frost_srgb,
                        KawaseTarget::FrostWide => &mut t.frost_wide_srgb,
                        KawaseTarget::Xray => &mut t.xray_srgb,
                    };
                    transition_image(
                        &self.dev_fns,
                        self.cmd_buf,
                        dst_img,
                        VK_IMAGE_LAYOUT_GENERAL,
                    );
                    (
                        t.kawase_chain[0].view,
                        dst_img.view,
                        dst_img.width,
                        dst_img.height,
                    )
                } else {
                    transition_image(
                        &self.dev_fns,
                        self.cmd_buf,
                        &mut t.kawase_chain[i - 1],
                        VK_IMAGE_LAYOUT_GENERAL,
                    );
                    (
                        t.kawase_chain[i].view,
                        t.kawase_chain[i - 1].view,
                        t.kawase_chain[i - 1].width,
                        t.kawase_chain[i - 1].height,
                    )
                }
            };
            self.dispatch_kawase(src_view, dst_view, dw, dh, offset, 1.0)?;
        }

        let t = self.targets.as_mut().expect("targets");
        let dst_img = match target {
            KawaseTarget::Frost => &mut t.frost_srgb,
            KawaseTarget::FrostWide => &mut t.frost_wide_srgb,
            KawaseTarget::Xray => &mut t.xray_srgb,
        };
        transition_image(
            &self.dev_fns,
            self.cmd_buf,
            dst_img,
            VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
        );
        Ok(())
    }

    fn dispatch_kawase(
        &self,
        src_view: VkImageView,
        dst_view: VkImageView,
        dst_w: u32,
        dst_h: u32,
        offset: f32,
        mode: f32,
    ) -> Result<(), RenderError> {
        let set = self.alloc_descriptor_set(self.kawase_pipe.set_layout)?;
        let img0 = VkDescriptorImageInfo {
            sampler: VK_NULL_HANDLE,
            imageView: dst_view,
            imageLayout: VK_IMAGE_LAYOUT_GENERAL,
        };
        let img1 = VkDescriptorImageInfo {
            sampler: self.linear_sampler,
            imageView: src_view,
            imageLayout: VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
        };
        let writes = [
            write_img_desc(set, 0, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, &raw const img0),
            write_img_desc(
                set,
                1,
                VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
                &raw const img1,
            ),
        ];
        let push = KawasePush {
            params: [
                0.5 / (dst_w.max(1) as f32),
                0.5 / (dst_h.max(1) as f32),
                offset,
                mode,
            ],
            size: [dst_w, dst_h, 0, 0],
            clip_uv: self.kawase_clip_uv(dst_w, dst_h, mode),
        };
        unsafe {
            (self.dev_fns.update_descriptor_sets)(
                self.device,
                writes.len() as u32,
                writes.as_ptr(),
                0,
                ptr::null(),
            );
            (self.dev_fns.cmd_bind_pipeline)(
                self.cmd_buf,
                VK_PIPELINE_BIND_POINT_COMPUTE,
                self.kawase_pipe.pipeline,
            );
            (self.dev_fns.cmd_bind_descriptor_sets)(
                self.cmd_buf,
                VK_PIPELINE_BIND_POINT_COMPUTE,
                self.kawase_pipe.pipeline_layout,
                0,
                1,
                &raw const set,
                0,
                ptr::null(),
            );
            (self.dev_fns.cmd_push_constants)(
                self.cmd_buf,
                self.kawase_pipe.pipeline_layout,
                VK_SHADER_STAGE_COMPUTE_BIT,
                0,
                std::mem::size_of::<KawasePush>() as u32,
                (&raw const push).cast(),
            );
            (self.dev_fns.cmd_dispatch)(self.cmd_buf, dst_w.div_ceil(8), dst_h.div_ceil(8), 1);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn record_backdrop_blur_draw(
        &mut self,
        rect: [f32; 4],
        corner_radius: f32,
        squircle_exp: f32,
        opacity: f32,
        effects: [f32; 4],
        xray: bool,
        out_w: u32,
        out_h: u32,
    ) -> Result<(), RenderError> {
        if rect[2] <= 0.0 || rect[3] <= 0.0 {
            return Ok(());
        }
        let set = self.alloc_descriptor_set(self.backdrop_pipe.set_layout)?;
        let targets = self.targets.as_ref().expect("targets");
        let blur_view = if xray {
            targets.xray_srgb.view
        } else {
            targets.frost_srgb.view
        };
        let img0 = VkDescriptorImageInfo {
            sampler: VK_NULL_HANDLE,
            imageView: targets.scene_f16.view,
            imageLayout: VK_IMAGE_LAYOUT_GENERAL,
        };
        let img1 = VkDescriptorImageInfo {
            sampler: self.linear_sampler,
            imageView: blur_view,
            imageLayout: VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
        };
        let writes = [
            write_img_desc(set, 0, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, &raw const img0),
            write_img_desc(
                set,
                1,
                VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
                &raw const img1,
            ),
        ];
        let push = BackdropBlurPush {
            rect,
            params: [corner_radius, squircle_exp, opacity, 0.0],
            effects,
            output_size: [out_w as f32, out_h as f32, 0.0, 0.0],
            clip: self.clip_or_output(out_w, out_h),
        };
        unsafe {
            (self.dev_fns.update_descriptor_sets)(
                self.device,
                writes.len() as u32,
                writes.as_ptr(),
                0,
                ptr::null(),
            );
            (self.dev_fns.cmd_bind_pipeline)(
                self.cmd_buf,
                VK_PIPELINE_BIND_POINT_COMPUTE,
                self.backdrop_pipe.pipeline,
            );
            (self.dev_fns.cmd_bind_descriptor_sets)(
                self.cmd_buf,
                VK_PIPELINE_BIND_POINT_COMPUTE,
                self.backdrop_pipe.pipeline_layout,
                0,
                1,
                &raw const set,
                0,
                ptr::null(),
            );
            (self.dev_fns.cmd_push_constants)(
                self.cmd_buf,
                self.backdrop_pipe.pipeline_layout,
                VK_SHADER_STAGE_COMPUTE_BIT,
                0,
                std::mem::size_of::<BackdropBlurPush>() as u32,
                (&raw const push).cast(),
            );
            let gx = (rect[2].ceil() as u32).div_ceil(8).max(1);
            let gy = (rect[3].ceil() as u32).div_ceil(8).max(1);
            (self.dev_fns.cmd_dispatch)(self.cmd_buf, gx, gy, 1);
        }
        self.scene_rw_barrier();
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn record_shadow_draw(
        &mut self,
        quad: [f32; 4],
        color: [f32; 4],
        window: [f32; 4],
        params: [f32; 4],
        out_w: u32,
        out_h: u32,
    ) -> Result<(), RenderError> {
        if quad[2] <= 0.0 || quad[3] <= 0.0 {
            return Ok(());
        }
        let set = self.alloc_descriptor_set(self.shadow_pipe.set_layout)?;
        let scene_view = self.targets.as_ref().expect("targets").scene_f16.view;
        update_storage_image(&self.dev_fns, self.device, set, 0, scene_view);
        let push = ShadowPush {
            rect: quad,
            color,
            window,
            params,
            out_sz: [out_w as f32, out_h as f32, 0.0, 0.0],
            clip: self.clip_or_output(out_w, out_h),
        };
        unsafe {
            (self.dev_fns.cmd_bind_pipeline)(
                self.cmd_buf,
                VK_PIPELINE_BIND_POINT_COMPUTE,
                self.shadow_pipe.pipeline,
            );
            (self.dev_fns.cmd_bind_descriptor_sets)(
                self.cmd_buf,
                VK_PIPELINE_BIND_POINT_COMPUTE,
                self.shadow_pipe.pipeline_layout,
                0,
                1,
                &raw const set,
                0,
                ptr::null(),
            );
            (self.dev_fns.cmd_push_constants)(
                self.cmd_buf,
                self.shadow_pipe.pipeline_layout,
                VK_SHADER_STAGE_COMPUTE_BIT,
                0,
                std::mem::size_of::<ShadowPush>() as u32,
                (&raw const push).cast(),
            );
            let gx = (quad[2].ceil() as u32).div_ceil(8).max(1);
            let gy = (quad[3].ceil() as u32).div_ceil(8).max(1);
            (self.dev_fns.cmd_dispatch)(self.cmd_buf, gx, gy, 1);
        }
        self.scene_rw_barrier();
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn record_liquid_glass_draw(
        &mut self,
        origin: Rect,
        shapes: &[poise_scene::EffectShape],
        material: &poise_types::LayerEffects,
        effective_alpha: f32,
        has_frost: bool,
        frost_reach: f32,
        surface_buffer: Option<poise_scene::BufferHandle>,
        surface_src_rect: Option<Rect>,
        scale: f32,
        out_origin: Rect,
        out_w: u32,
        out_h: u32,
    ) -> Result<(), RenderError> {
        let count = shapes.len().min(16);
        let mut shape_rects = [[0.0_f32; 4]; 16];
        let mut shape_radii = [[0.0_f32; 4]; 16];
        let mut shape_feathers = [[0.0_f32; 4]; 4];
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;

        for (i, s) in shapes.iter().take(count).enumerate() {
            let x1 = (origin.x + s.rect.x - out_origin.x) * scale;
            let y1 = (origin.y + s.rect.y - out_origin.y) * scale;
            let x2 = x1 + s.rect.w * scale;
            let y2 = y1 + s.rect.h * scale;
            shape_rects[i] = [x1, y1, x2, y2];
            shape_radii[i] = [
                s.radii[0] * scale,
                s.radii[1] * scale,
                s.radii[2] * scale,
                s.radii[3] * scale,
            ];
            shape_feathers[i >> 2][i & 3] = s.feather * scale;
            min_x = min_x.min(x1 - 2.0);
            min_y = min_y.min(y1 - 2.0);
            max_x = max_x.max(x2 + 2.0);
            max_y = max_y.max(y2 + 2.0);
        }
        let bx = min_x.max(0.0);
        let by = min_y.max(0.0);
        let bw = (max_x.min(out_w as f32) - bx).max(0.0);
        let bh = (max_y.min(out_h as f32) - by).max(0.0);
        if bw <= 0.0 || bh <= 0.0 {
            return Ok(());
        }

        let (has_fill, fill_rgb) = match parse_hex_rgb(&material.fill_color) {
            Some(rgb) => (
                1u32,
                poise_math::Srgba::from_u8(rgb[0], rgb[1], rgb[2], 255).to_linear(),
            ),
            None => (0u32, LinearRgba::TRANSPARENT),
        };
        let fill_alpha = material.fill_alpha;

        let (surf_view, has_surf_tex, surf_src_uv) =
            match surface_buffer.and_then(|b| self.textures.get(&b.id)) {
                Some(tex) => {
                    let tw = tex.image.width.max(1) as f32;
                    let th = tex.image.height.max(1) as f32;
                    let uv = match surface_src_rect {
                        Some(sr) if sr.w > 0.0 && sr.h > 0.0 => {
                            [sr.x / tw, sr.y / th, sr.w / tw, sr.h / th]
                        }
                        _ => [0.0, 0.0, 1.0, 1.0],
                    };
                    (tex.image.view, 1u32, uv)
                }
                None => (self.dummy_tex.view, 0u32, [0.0, 0.0, 1.0, 1.0]),
            };

        let surf_kind = match material.surface {
            GlassSurfaceKind::ConvexSquircle => 0u32,
            GlassSurfaceKind::Droplet => 1u32,
        };
        let ubo = GlassParamsUbo {
            bbox: [bx, by, bw, bh],
            output_size: [out_w as f32, out_h as f32, frost_reach, effective_alpha],
            surface_rect: [
                (origin.x - out_origin.x) * scale,
                (origin.y - out_origin.y) * scale,
                origin.w * scale,
                origin.h * scale,
            ],
            surface_src_uv: surf_src_uv,
            flags0: [
                count as u32,
                u32::from(!material.liquid_glass),
                u32::from(has_frost),
                surf_kind,
            ],
            flags1: [
                has_surf_tex,
                0,
                has_fill,
                (material.samples.round() as u32).clamp(1, 16),
            ],
            optics0: [
                material.bezel * scale,
                material.thickness * scale,
                material.refraction,
                material.dispersion,
            ],
            optics1: [
                material.reflection,
                material.reflect_blur,
                material.lensing,
                material.frost,
            ],
            optics2: [
                material.absorb,
                material.photochromic,
                material.specular,
                material.shine,
            ],
            optics3: [
                material.contact_angle,
                material.tail,
                material.tail_length,
                material.mask_threshold,
            ],
            fill_color: [fill_rgb.r, fill_rgb.g, fill_rgb.b, fill_alpha],
            shape_rects,
            shape_radii,
            shape_feathers,
            clip: self.clip_or_output(out_w, out_h),
        };
        let (ubo_off, ubo_sz) = self.alloc_ubo(&ubo)?;
        let set = self.alloc_descriptor_set(self.glass_pipe.set_layout)?;
        let targets = self.targets.as_ref().expect("targets");
        let frost_view = if has_frost {
            targets.frost_srgb.view
        } else {
            targets.sharp_srgb.view
        };
        let wide_view = if has_frost {
            targets.frost_wide_srgb.view
        } else {
            targets.sharp_srgb.view
        };
        let img0 = VkDescriptorImageInfo {
            sampler: VK_NULL_HANDLE,
            imageView: targets.scene_f16.view,
            imageLayout: VK_IMAGE_LAYOUT_GENERAL,
        };
        let img1 = VkDescriptorImageInfo {
            sampler: self.linear_sampler,
            imageView: targets.sharp_srgb.view,
            imageLayout: VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
        };
        let img2 = VkDescriptorImageInfo {
            sampler: self.linear_sampler,
            imageView: frost_view,
            imageLayout: VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
        };
        let img3 = VkDescriptorImageInfo {
            sampler: self.linear_sampler,
            imageView: wide_view,
            imageLayout: VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
        };
        let img4 = VkDescriptorImageInfo {
            sampler: self.linear_sampler,
            imageView: surf_view,
            imageLayout: VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
        };
        let buf5 = VkDescriptorBufferInfo {
            buffer: self.ubo_ring.buffer,
            offset: ubo_off,
            range: ubo_sz,
        };
        let writes = [
            write_img_desc(set, 0, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, &raw const img0),
            write_img_desc(
                set,
                1,
                VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
                &raw const img1,
            ),
            write_img_desc(
                set,
                2,
                VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
                &raw const img2,
            ),
            write_img_desc(
                set,
                3,
                VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
                &raw const img3,
            ),
            write_img_desc(
                set,
                4,
                VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
                &raw const img4,
            ),
            write_buf_desc(set, 5, &raw const buf5),
        ];
        unsafe {
            (self.dev_fns.update_descriptor_sets)(
                self.device,
                writes.len() as u32,
                writes.as_ptr(),
                0,
                ptr::null(),
            );
            (self.dev_fns.cmd_bind_pipeline)(
                self.cmd_buf,
                VK_PIPELINE_BIND_POINT_COMPUTE,
                self.glass_pipe.pipeline,
            );
            (self.dev_fns.cmd_bind_descriptor_sets)(
                self.cmd_buf,
                VK_PIPELINE_BIND_POINT_COMPUTE,
                self.glass_pipe.pipeline_layout,
                0,
                1,
                &raw const set,
                0,
                ptr::null(),
            );
            let gx = (bw.ceil() as u32).div_ceil(8).max(1);
            let gy = (bh.ceil() as u32).div_ceil(8).max(1);
            (self.dev_fns.cmd_dispatch)(self.cmd_buf, gx, gy, 1);
        }
        self.scene_rw_barrier();
        Ok(())
    }

    fn record_present_and_copy(
        &mut self,
        xform: OutputColorTransform,
        width: u32,
        height: u32,
        readback_hdr: bool,
    ) -> Result<(), RenderError> {
        let rows = xform.gamut_matrix.to_std140_rows();
        let ubo = PresentParamsUbo {
            dims_flags: [
                width,
                height,
                xform.dst_transfer.shader_code(),
                u32::from(xform.is_sdr),
            ],
            tone_params: [
                xform.src_peak_ref,
                xform.dst_peak_ref,
                xform.encode_scale,
                xform.dst_transfer.power_exponent(),
            ],
            gamut_row0: rows[0],
            gamut_row1: rows[1],
            gamut_row2: rows[2],
        };
        let (ubo_off, ubo_sz) = self.alloc_ubo(&ubo)?;
        let set = self.alloc_descriptor_set(self.present_pipe.set_layout)?;

        let (scene_view, f32_view, rgba8_view) = {
            let t = self.targets.as_mut().expect("targets");
            transition_image(
                &self.dev_fns,
                self.cmd_buf,
                &mut t.scene_f16,
                VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
            );
            transition_image(
                &self.dev_fns,
                self.cmd_buf,
                &mut t.out_f32,
                VK_IMAGE_LAYOUT_GENERAL,
            );
            transition_image(
                &self.dev_fns,
                self.cmd_buf,
                &mut t.out_rgba8,
                VK_IMAGE_LAYOUT_GENERAL,
            );
            (t.scene_f16.view, t.out_f32.view, t.out_rgba8.view)
        };

        let img0 = VkDescriptorImageInfo {
            sampler: self.nearest_sampler,
            imageView: scene_view,
            imageLayout: VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
        };
        let img1 = VkDescriptorImageInfo {
            sampler: VK_NULL_HANDLE,
            imageView: f32_view,
            imageLayout: VK_IMAGE_LAYOUT_GENERAL,
        };
        let img2 = VkDescriptorImageInfo {
            sampler: VK_NULL_HANDLE,
            imageView: rgba8_view,
            imageLayout: VK_IMAGE_LAYOUT_GENERAL,
        };
        let buf3 = VkDescriptorBufferInfo {
            buffer: self.ubo_ring.buffer,
            offset: ubo_off,
            range: ubo_sz,
        };
        let writes = [
            write_img_desc(
                set,
                0,
                VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
                &raw const img0,
            ),
            write_img_desc(set, 1, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, &raw const img1),
            write_img_desc(set, 2, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, &raw const img2),
            write_buf_desc(set, 3, &raw const buf3),
        ];
        unsafe {
            (self.dev_fns.update_descriptor_sets)(
                self.device,
                writes.len() as u32,
                writes.as_ptr(),
                0,
                ptr::null(),
            );
            (self.dev_fns.cmd_bind_pipeline)(
                self.cmd_buf,
                VK_PIPELINE_BIND_POINT_COMPUTE,
                self.present_pipe.pipeline,
            );
            (self.dev_fns.cmd_bind_descriptor_sets)(
                self.cmd_buf,
                VK_PIPELINE_BIND_POINT_COMPUTE,
                self.present_pipe.pipeline_layout,
                0,
                1,
                &raw const set,
                0,
                ptr::null(),
            );
            (self.dev_fns.cmd_dispatch)(self.cmd_buf, width.div_ceil(8), height.div_ceil(8), 1);
        }

        let region = VkBufferImageCopy {
            bufferOffset: 0,
            bufferRowLength: 0,
            bufferImageHeight: 0,
            imageSubresource: VkImageSubresourceLayers {
                aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                mipLevel: 0,
                baseArrayLayer: 0,
                layerCount: 1,
            },
            imageOffset: VkOffset3D { x: 0, y: 0, z: 0 },
            imageExtent: VkExtent3D {
                width,
                height,
                depth: 1,
            },
        };
        let t = self.targets.as_mut().expect("targets");
        if readback_hdr {
            transition_image(
                &self.dev_fns,
                self.cmd_buf,
                &mut t.out_f32,
                VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
            );
            unsafe {
                (self.dev_fns.cmd_copy_image_to_buffer)(
                    self.cmd_buf,
                    t.out_f32.image,
                    VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                    t.readback_f32.buffer,
                    1,
                    &raw const region,
                );
            }
        } else {
            transition_image(
                &self.dev_fns,
                self.cmd_buf,
                &mut t.out_rgba8,
                VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
            );
            unsafe {
                (self.dev_fns.cmd_copy_image_to_buffer)(
                    self.cmd_buf,
                    t.out_rgba8.image,
                    VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                    t.readback_rgba8.buffer,
                    1,
                    &raw const region,
                );
            }
        }
        Ok(())
    }

    fn scene_rw_barrier(&self) {
        let scene_img = self.targets.as_ref().expect("targets").scene_f16.image;
        let barrier = VkImageMemoryBarrier {
            sType: VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
            pNext: ptr::null(),
            srcAccessMask: VK_ACCESS_SHADER_WRITE_BIT,
            dstAccessMask: VK_ACCESS_SHADER_READ_BIT | VK_ACCESS_SHADER_WRITE_BIT,
            oldLayout: VK_IMAGE_LAYOUT_GENERAL,
            newLayout: VK_IMAGE_LAYOUT_GENERAL,
            srcQueueFamilyIndex: VK_QUEUE_FAMILY_IGNORED,
            dstQueueFamilyIndex: VK_QUEUE_FAMILY_IGNORED,
            image: scene_img,
            subresourceRange: full_color_range(),
        };
        unsafe {
            (self.dev_fns.cmd_pipeline_barrier)(
                self.cmd_buf,
                VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,
                VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,
                0,
                0,
                ptr::null(),
                0,
                ptr::null(),
                1,
                &raw const barrier,
            );
        }
    }
}

impl Drop for VulkanRenderBackend {
    fn drop(&mut self) {
        unsafe {
            let _ = (self.dev_fns.device_wait_idle)(self.device);
        }
        if let Some(t) = self.targets.take() {
            destroy_targets(&self.dev_fns, self.device, t);
        }
        for (_, tex) in self.textures.drain() {
            destroy_image(&self.dev_fns, self.device, tex.image);
        }
        let dummy = self.dummy_tex_placeholder();
        let atlas = self.glyph_atlas_placeholder();
        destroy_image(&self.dev_fns, self.device, dummy);
        destroy_image(&self.dev_fns, self.device, atlas);
        destroy_buffer(&self.dev_fns, self.device, &self.ubo_ring);

        for pipe in [
            &self.solid_pipe,
            &self.surface_pipe,
            &self.crossfade_pipe,
            &self.kawase_pipe,
            &self.backdrop_pipe,
            &self.shadow_pipe,
            &self.glass_pipe,
            &self.text_pipe,
            &self.present_pipe,
        ] {
            unsafe {
                (self.dev_fns.destroy_pipeline)(self.device, pipe.pipeline, ptr::null());
                (self.dev_fns.destroy_pipeline_layout)(
                    self.device,
                    pipe.pipeline_layout,
                    ptr::null(),
                );
                (self.dev_fns.destroy_descriptor_set_layout)(
                    self.device,
                    pipe.set_layout,
                    ptr::null(),
                );
            }
        }
        unsafe {
            (self.dev_fns.destroy_sampler)(self.device, self.linear_sampler, ptr::null());
            (self.dev_fns.destroy_sampler)(self.device, self.nearest_sampler, ptr::null());
            (self.dev_fns.destroy_descriptor_pool)(self.device, self.desc_pool, ptr::null());
            (self.dev_fns.destroy_fence)(self.device, self.fence, ptr::null());
            (self.dev_fns.destroy_command_pool)(self.device, self.cmd_pool, ptr::null());
            (self.dev_fns.destroy_device)(self.device, ptr::null());
            (self.inst_fns.destroy_instance)(self.instance, ptr::null());
        }
    }
}

impl VulkanRenderBackend {
    fn dummy_tex_placeholder(&mut self) -> VkGpuImage {
        std::mem::replace(
            &mut self.dummy_tex,
            VkGpuImage {
                image: VK_NULL_HANDLE,
                memory: VK_NULL_HANDLE,
                view: VK_NULL_HANDLE,
                width: 0,
                height: 0,
                layout: VK_IMAGE_LAYOUT_UNDEFINED,
            },
        )
    }

    fn glyph_atlas_placeholder(&mut self) -> VkGpuImage {
        std::mem::replace(
            &mut self.glyph_atlas,
            VkGpuImage {
                image: VK_NULL_HANDLE,
                memory: VK_NULL_HANDLE,
                view: VK_NULL_HANDLE,
                width: 0,
                height: 0,
                layout: VK_IMAGE_LAYOUT_UNDEFINED,
            },
        )
    }
}

#[derive(Clone, Copy)]
enum KawaseTarget {
    Frost,
    FrostWide,
    Xray,
}

// ---------------------------------------------------------------------------
// Internal Vulkan helper functions
// ---------------------------------------------------------------------------

fn vk_check(res: VkResult, op: &str) -> Result<(), RenderError> {
    if res == VK_SUCCESS {
        Ok(())
    } else {
        Err(RenderError::Backend(format!(
            "{op} failed (VkResult={res})"
        )))
    }
}

fn full_color_range() -> VkImageSubresourceRange {
    VkImageSubresourceRange {
        aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
        baseMipLevel: 0,
        levelCount: 1,
        baseArrayLayer: 0,
        layerCount: 1,
    }
}

fn desc_binding(binding: u32, ty: VkDescriptorType) -> VkDescriptorSetLayoutBinding {
    VkDescriptorSetLayoutBinding {
        binding,
        descriptorType: ty,
        descriptorCount: 1,
        stageFlags: VK_SHADER_STAGE_COMPUTE_BIT,
        pImmutableSamplers: ptr::null(),
    }
}

fn write_img_desc(
    set: VkDescriptorSet,
    binding: u32,
    ty: VkDescriptorType,
    info: *const VkDescriptorImageInfo,
) -> VkWriteDescriptorSet {
    VkWriteDescriptorSet {
        sType: VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
        pNext: ptr::null(),
        dstSet: set,
        dstBinding: binding,
        dstArrayElement: 0,
        descriptorCount: 1,
        descriptorType: ty,
        pImageInfo: info,
        pBufferInfo: ptr::null(),
        pTexelBufferView: ptr::null(),
    }
}

fn write_buf_desc(
    set: VkDescriptorSet,
    binding: u32,
    info: *const VkDescriptorBufferInfo,
) -> VkWriteDescriptorSet {
    VkWriteDescriptorSet {
        sType: VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
        pNext: ptr::null(),
        dstSet: set,
        dstBinding: binding,
        dstArrayElement: 0,
        descriptorCount: 1,
        descriptorType: VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER,
        pImageInfo: ptr::null(),
        pBufferInfo: info,
        pTexelBufferView: ptr::null(),
    }
}

fn update_storage_image(
    dev_fns: &DeviceFns,
    device: VkDevice,
    set: VkDescriptorSet,
    binding: u32,
    view: VkImageView,
) {
    let info = VkDescriptorImageInfo {
        sampler: VK_NULL_HANDLE,
        imageView: view,
        imageLayout: VK_IMAGE_LAYOUT_GENERAL,
    };
    let write = write_img_desc(
        set,
        binding,
        VK_DESCRIPTOR_TYPE_STORAGE_IMAGE,
        &raw const info,
    );
    unsafe {
        (dev_fns.update_descriptor_sets)(device, 1, &raw const write, 0, ptr::null());
    }
}

fn find_compute_queue_family(inst_fns: &InstanceFns, phys: VkPhysicalDevice) -> Option<u32> {
    let mut count = 0u32;
    unsafe {
        (inst_fns.get_physical_device_queue_family_properties)(
            phys,
            &raw mut count,
            ptr::null_mut(),
        );
    }
    if count == 0 {
        return None;
    }
    let mut families = vec![
        VkQueueFamilyProperties {
            queueFlags: 0,
            queueCount: 0,
            timestampValidBits: 0,
            minImageTransferGranularity: VkExtent3D {
                width: 0,
                height: 0,
                depth: 0,
            },
        };
        count as usize
    ];
    unsafe {
        (inst_fns.get_physical_device_queue_family_properties)(
            phys,
            &raw mut count,
            families.as_mut_ptr(),
        );
    }
    families
        .iter()
        .enumerate()
        .find(|(_, f)| f.queueCount > 0 && (f.queueFlags & VK_QUEUE_COMPUTE_BIT) != 0)
        .map(|(i, _)| i as u32)
}

fn probe_device_caps(
    inst_fns: &InstanceFns,
    phys: VkPhysicalDevice,
    props: &VkPhysicalDeviceProperties,
) -> VulkanCapabilities {
    let name = unsafe { CStr::from_ptr(props.deviceName.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    let api = (
        vk_api_version_major(props.apiVersion),
        vk_api_version_minor(props.apiVersion),
        vk_api_version_patch(props.apiVersion),
    );

    let mut f16_props = VkFormatProperties::default();
    let mut hdr10_props = VkFormatProperties::default();
    unsafe {
        (inst_fns.get_physical_device_format_properties)(
            phys,
            VK_FORMAT_R16G16B16A16_SFLOAT,
            &raw mut f16_props,
        );
        (inst_fns.get_physical_device_format_properties)(
            phys,
            VK_FORMAT_A2B10G10R10_UNORM_PACK32,
            &raw mut hdr10_props,
        );
    }
    let supports_f16_storage = (f16_props.optimalTilingFeatures
        & (VK_FORMAT_FEATURE_STORAGE_IMAGE_BIT | VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT))
        == (VK_FORMAT_FEATURE_STORAGE_IMAGE_BIT | VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT);
    let supports_hdr10_format =
        (hdr10_props.optimalTilingFeatures & VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT) != 0;

    let mut ext_count = 0u32;
    let _ = unsafe {
        (inst_fns.enumerate_device_extension_properties)(
            phys,
            ptr::null(),
            &raw mut ext_count,
            ptr::null_mut(),
        )
    };
    let mut exts = vec![
        VkExtensionProperties {
            extensionName: [0; 256],
            specVersion: 0,
        };
        ext_count as usize
    ];
    if ext_count > 0 {
        let _ = unsafe {
            (inst_fns.enumerate_device_extension_properties)(
                phys,
                ptr::null(),
                &raw mut ext_count,
                exts.as_mut_ptr(),
            )
        };
    }
    let has_ext = |wanted: &str| {
        exts.iter().any(|e| {
            unsafe { CStr::from_ptr(e.extensionName.as_ptr()) }
                .to_str()
                .is_ok_and(|s| s == wanted)
        })
    };

    VulkanCapabilities {
        device_name: name,
        api_version: api,
        is_software: props.deviceType == VK_PHYSICAL_DEVICE_TYPE_CPU,
        supports_f16_storage,
        supports_hdr10_format,
        supports_dmabuf_import: has_ext("VK_EXT_external_memory_dma_buf")
            && has_ext("VK_EXT_image_drm_format_modifier"),
        supports_timeline_semaphore: props.apiVersion >= VK_API_VERSION_1_2
            || has_ext("VK_KHR_timeline_semaphore"),
        supports_hdr_metadata: has_ext("VK_EXT_hdr_metadata"),
        supports_dynamic_rendering: props.apiVersion >= VK_API_VERSION_1_3
            || has_ext("VK_KHR_dynamic_rendering"),
    }
}

fn find_memory_type(
    mem_props: &VkPhysicalDeviceMemoryProperties,
    type_bits: u32,
    required: VkMemoryPropertyFlags,
) -> Result<u32, RenderError> {
    for i in 0..mem_props.memoryTypeCount {
        if (type_bits & (1 << i)) != 0
            && (mem_props.memoryTypes[i as usize].propertyFlags & required) == required
        {
            return Ok(i);
        }
    }
    Err(RenderError::Backend(format!(
        "no matching Vulkan memory type for bits=0x{type_bits:x}, flags=0x{required:x}"
    )))
}

fn create_sampler(
    dev_fns: &DeviceFns,
    device: VkDevice,
    filter: VkFilter,
) -> Result<VkSampler, RenderError> {
    let ci = VkSamplerCreateInfo {
        sType: VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO,
        pNext: ptr::null(),
        flags: 0,
        magFilter: filter,
        minFilter: filter,
        mipmapMode: VK_SAMPLER_MIPMAP_MODE_NEAREST,
        addressModeU: VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
        addressModeV: VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
        addressModeW: VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
        mipLodBias: 0.0,
        anisotropyEnable: VK_FALSE,
        maxAnisotropy: 1.0,
        compareEnable: VK_FALSE,
        compareOp: VK_COMPARE_OP_NEVER,
        minLod: 0.0,
        maxLod: 0.0,
        borderColor: VK_BORDER_COLOR_FLOAT_TRANSPARENT_BLACK,
        unnormalizedCoordinates: VK_FALSE,
    };
    let mut sampler = VK_NULL_HANDLE;
    vk_check(
        unsafe { (dev_fns.create_sampler)(device, &raw const ci, ptr::null(), &raw mut sampler) },
        "vkCreateSampler",
    )?;
    Ok(sampler)
}

fn create_host_buffer(
    dev_fns: &DeviceFns,
    device: VkDevice,
    mem_props: &VkPhysicalDeviceMemoryProperties,
    size: u64,
    usage: VkBufferUsageFlags,
) -> Result<VkGpuBuffer, RenderError> {
    let ci = VkBufferCreateInfo {
        sType: VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
        pNext: ptr::null(),
        flags: 0,
        size: size.max(16),
        usage,
        sharingMode: VK_SHARING_MODE_EXCLUSIVE,
        queueFamilyIndexCount: 0,
        pQueueFamilyIndices: ptr::null(),
    };
    let mut buffer = VK_NULL_HANDLE;
    vk_check(
        unsafe { (dev_fns.create_buffer)(device, &raw const ci, ptr::null(), &raw mut buffer) },
        "vkCreateBuffer",
    )?;
    let mut req = VkMemoryRequirements::default();
    unsafe { (dev_fns.get_buffer_memory_requirements)(device, buffer, &raw mut req) };
    let mem_type = find_memory_type(
        mem_props,
        req.memoryTypeBits,
        VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
    )?;
    let alloc = VkMemoryAllocateInfo {
        sType: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
        pNext: ptr::null(),
        allocationSize: req.size,
        memoryTypeIndex: mem_type,
    };
    let mut memory = VK_NULL_HANDLE;
    vk_check(
        unsafe {
            (dev_fns.allocate_memory)(device, &raw const alloc, ptr::null(), &raw mut memory)
        },
        "vkAllocateMemory(buffer)",
    )?;
    vk_check(
        unsafe { (dev_fns.bind_buffer_memory)(device, buffer, memory, 0) },
        "vkBindBufferMemory",
    )?;
    let mut mapped: *mut c_void = ptr::null_mut();
    vk_check(
        unsafe { (dev_fns.map_memory)(device, memory, 0, VK_WHOLE_SIZE, 0, &raw mut mapped) },
        "vkMapMemory",
    )?;
    Ok(VkGpuBuffer {
        buffer,
        memory,
        mapped: mapped.cast::<u8>(),
    })
}

fn destroy_buffer(dev_fns: &DeviceFns, device: VkDevice, buf: &VkGpuBuffer) {
    if buf.memory != VK_NULL_HANDLE {
        unsafe {
            (dev_fns.unmap_memory)(device, buf.memory);
        }
    }
    if buf.buffer != VK_NULL_HANDLE {
        unsafe {
            (dev_fns.destroy_buffer)(device, buf.buffer, ptr::null());
        }
    }
    if buf.memory != VK_NULL_HANDLE {
        unsafe {
            (dev_fns.free_memory)(device, buf.memory, ptr::null());
        }
    }
}

fn create_gpu_image(
    dev_fns: &DeviceFns,
    device: VkDevice,
    mem_props: &VkPhysicalDeviceMemoryProperties,
    width: u32,
    height: u32,
    format: VkFormat,
    usage: VkImageUsageFlags,
) -> Result<VkGpuImage, RenderError> {
    let ci = VkImageCreateInfo {
        sType: VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
        pNext: ptr::null(),
        flags: 0,
        imageType: VK_IMAGE_TYPE_2D,
        format,
        extent: VkExtent3D {
            width: width.max(1),
            height: height.max(1),
            depth: 1,
        },
        mipLevels: 1,
        arrayLayers: 1,
        samples: VK_SAMPLE_COUNT_1_BIT,
        tiling: VK_IMAGE_TILING_OPTIMAL,
        usage,
        sharingMode: VK_SHARING_MODE_EXCLUSIVE,
        queueFamilyIndexCount: 0,
        pQueueFamilyIndices: ptr::null(),
        initialLayout: VK_IMAGE_LAYOUT_UNDEFINED,
    };
    let mut image = VK_NULL_HANDLE;
    vk_check(
        unsafe { (dev_fns.create_image)(device, &raw const ci, ptr::null(), &raw mut image) },
        "vkCreateImage",
    )?;
    let mut req = VkMemoryRequirements::default();
    unsafe { (dev_fns.get_image_memory_requirements)(device, image, &raw mut req) };
    let mem_type = find_memory_type(
        mem_props,
        req.memoryTypeBits,
        VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,
    )
    .or_else(|_| find_memory_type(mem_props, req.memoryTypeBits, 0))?;
    let alloc = VkMemoryAllocateInfo {
        sType: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
        pNext: ptr::null(),
        allocationSize: req.size,
        memoryTypeIndex: mem_type,
    };
    let mut memory = VK_NULL_HANDLE;
    vk_check(
        unsafe {
            (dev_fns.allocate_memory)(device, &raw const alloc, ptr::null(), &raw mut memory)
        },
        "vkAllocateMemory(image)",
    )?;
    vk_check(
        unsafe { (dev_fns.bind_image_memory)(device, image, memory, 0) },
        "vkBindImageMemory",
    )?;

    let view_ci = VkImageViewCreateInfo {
        sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
        pNext: ptr::null(),
        flags: 0,
        image,
        viewType: VK_IMAGE_VIEW_TYPE_2D,
        format,
        components: VkComponentMapping {
            r: VK_COMPONENT_SWIZZLE_IDENTITY,
            g: VK_COMPONENT_SWIZZLE_IDENTITY,
            b: VK_COMPONENT_SWIZZLE_IDENTITY,
            a: VK_COMPONENT_SWIZZLE_IDENTITY,
        },
        subresourceRange: full_color_range(),
    };
    let mut view = VK_NULL_HANDLE;
    vk_check(
        unsafe {
            (dev_fns.create_image_view)(device, &raw const view_ci, ptr::null(), &raw mut view)
        },
        "vkCreateImageView",
    )?;
    Ok(VkGpuImage {
        image,
        memory,
        view,
        width: width.max(1),
        height: height.max(1),
        layout: VK_IMAGE_LAYOUT_UNDEFINED,
    })
}

fn destroy_image(dev_fns: &DeviceFns, device: VkDevice, img: VkGpuImage) {
    if img.view != VK_NULL_HANDLE {
        unsafe { (dev_fns.destroy_image_view)(device, img.view, ptr::null()) };
    }
    if img.image != VK_NULL_HANDLE {
        unsafe { (dev_fns.destroy_image)(device, img.image, ptr::null()) };
    }
    if img.memory != VK_NULL_HANDLE {
        unsafe { (dev_fns.free_memory)(device, img.memory, ptr::null()) };
    }
}

fn destroy_targets(dev_fns: &DeviceFns, device: VkDevice, t: FrameTargets) {
    destroy_image(dev_fns, device, t.scene_f16);
    destroy_image(dev_fns, device, t.sharp_srgb);
    destroy_image(dev_fns, device, t.frost_srgb);
    destroy_image(dev_fns, device, t.frost_wide_srgb);
    destroy_image(dev_fns, device, t.xray_srgb);
    for img in t.kawase_chain {
        destroy_image(dev_fns, device, img);
    }
    destroy_image(dev_fns, device, t.out_f32);
    destroy_image(dev_fns, device, t.out_rgba8);
    destroy_buffer(dev_fns, device, &t.readback_f32);
    destroy_buffer(dev_fns, device, &t.readback_rgba8);
}

#[allow(clippy::too_many_arguments)]
fn upload_image_bytes(
    dev_fns: &DeviceFns,
    device: VkDevice,
    mem_props: &VkPhysicalDeviceMemoryProperties,
    queue: VkQueue,
    cmd_buf: VkCommandBuffer,
    fence: VkFence,
    width: u32,
    height: u32,
    format: VkFormat,
    bytes: &[u8],
) -> Result<VkGpuImage, RenderError> {
    let mut img = create_gpu_image(
        dev_fns,
        device,
        mem_props,
        width,
        height,
        format,
        VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_SAMPLED_BIT,
    )?;
    let staging = create_host_buffer(
        dev_fns,
        device,
        mem_props,
        bytes.len() as u64,
        VK_BUFFER_USAGE_TRANSFER_SRC_BIT,
    )?;
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), staging.mapped, bytes.len());
    }

    vk_check(
        unsafe { (dev_fns.reset_command_buffer)(cmd_buf, 0) },
        "vkResetCommandBuffer(upload)",
    )?;
    let begin = VkCommandBufferBeginInfo {
        sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
        pNext: ptr::null(),
        flags: VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
        pInheritanceInfo: ptr::null(),
    };
    vk_check(
        unsafe { (dev_fns.begin_command_buffer)(cmd_buf, &raw const begin) },
        "vkBeginCommandBuffer(upload)",
    )?;
    transition_image(
        dev_fns,
        cmd_buf,
        &mut img,
        VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
    );
    let region = VkBufferImageCopy {
        bufferOffset: 0,
        bufferRowLength: 0,
        bufferImageHeight: 0,
        imageSubresource: VkImageSubresourceLayers {
            aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
            mipLevel: 0,
            baseArrayLayer: 0,
            layerCount: 1,
        },
        imageOffset: VkOffset3D { x: 0, y: 0, z: 0 },
        imageExtent: VkExtent3D {
            width,
            height,
            depth: 1,
        },
    };
    unsafe {
        (dev_fns.cmd_copy_buffer_to_image)(
            cmd_buf,
            staging.buffer,
            img.image,
            VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
            1,
            &raw const region,
        );
    }
    transition_image(
        dev_fns,
        cmd_buf,
        &mut img,
        VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
    );
    vk_check(
        unsafe { (dev_fns.end_command_buffer)(cmd_buf) },
        "vkEndCommandBuffer(upload)",
    )?;
    vk_check(
        unsafe { (dev_fns.reset_fences)(device, 1, &raw const fence) },
        "vkResetFences(upload)",
    )?;
    let submit = VkSubmitInfo {
        sType: VK_STRUCTURE_TYPE_SUBMIT_INFO,
        pNext: ptr::null(),
        waitSemaphoreCount: 0,
        pWaitSemaphores: ptr::null(),
        pWaitDstStageMask: ptr::null(),
        commandBufferCount: 1,
        pCommandBuffers: &raw const cmd_buf,
        signalSemaphoreCount: 0,
        pSignalSemaphores: ptr::null(),
    };
    vk_check(
        unsafe { (dev_fns.queue_submit)(queue, 1, &raw const submit, fence) },
        "vkQueueSubmit(upload)",
    )?;
    vk_check(
        unsafe { (dev_fns.wait_for_fences)(device, 1, &raw const fence, VK_TRUE, u64::MAX) },
        "vkWaitForFences(upload)",
    )?;
    destroy_buffer(dev_fns, device, &staging);
    Ok(img)
}

fn transition_image(
    dev_fns: &DeviceFns,
    cmd_buf: VkCommandBuffer,
    img: &mut VkGpuImage,
    new_layout: VkImageLayout,
) {
    if img.layout == new_layout {
        return;
    }
    let (src_access, src_stage) = match img.layout {
        VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL => {
            (VK_ACCESS_TRANSFER_WRITE_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT)
        }
        VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL => {
            (VK_ACCESS_TRANSFER_READ_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT)
        }
        VK_IMAGE_LAYOUT_GENERAL => (
            VK_ACCESS_SHADER_READ_BIT | VK_ACCESS_SHADER_WRITE_BIT,
            VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,
        ),
        VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL => (
            VK_ACCESS_SHADER_READ_BIT,
            VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,
        ),
        _ => (0, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT),
    };
    let (dst_access, dst_stage) = match new_layout {
        VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL => {
            (VK_ACCESS_TRANSFER_WRITE_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT)
        }
        VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL => {
            (VK_ACCESS_TRANSFER_READ_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT)
        }
        VK_IMAGE_LAYOUT_GENERAL => (
            VK_ACCESS_SHADER_READ_BIT | VK_ACCESS_SHADER_WRITE_BIT,
            VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,
        ),
        VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL => (
            VK_ACCESS_SHADER_READ_BIT,
            VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,
        ),
        _ => (0, VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT),
    };
    let barrier = VkImageMemoryBarrier {
        sType: VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
        pNext: ptr::null(),
        srcAccessMask: src_access,
        dstAccessMask: dst_access,
        oldLayout: img.layout,
        newLayout: new_layout,
        srcQueueFamilyIndex: VK_QUEUE_FAMILY_IGNORED,
        dstQueueFamilyIndex: VK_QUEUE_FAMILY_IGNORED,
        image: img.image,
        subresourceRange: full_color_range(),
    };
    unsafe {
        (dev_fns.cmd_pipeline_barrier)(
            cmd_buf,
            src_stage,
            dst_stage,
            0,
            0,
            ptr::null(),
            0,
            ptr::null(),
            1,
            &raw const barrier,
        );
    }
    img.layout = new_layout;
}

fn build_compute_pipeline(
    dev_fns: &DeviceFns,
    device: VkDevice,
    spv_bytes: &[u8],
    bindings: &[VkDescriptorSetLayoutBinding],
    push_constant_size: u32,
) -> Result<ComputePipelineBundle, RenderError> {
    if spv_bytes.len() % 4 != 0 {
        return Err(RenderError::Backend(
            "SPIR-V bytecode length not a multiple of 4".to_string(),
        ));
    }
    let words: Vec<u32> = spv_bytes
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    let sm_ci = VkShaderModuleCreateInfo {
        sType: VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
        pNext: ptr::null(),
        flags: 0,
        codeSize: spv_bytes.len(),
        pCode: words.as_ptr(),
    };
    let mut shader_module = VK_NULL_HANDLE;
    vk_check(
        unsafe {
            (dev_fns.create_shader_module)(
                device,
                &raw const sm_ci,
                ptr::null(),
                &raw mut shader_module,
            )
        },
        "vkCreateShaderModule",
    )?;

    let dsl_ci = VkDescriptorSetLayoutCreateInfo {
        sType: VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
        pNext: ptr::null(),
        flags: 0,
        bindingCount: bindings.len() as u32,
        pBindings: bindings.as_ptr(),
    };
    let mut set_layout = VK_NULL_HANDLE;
    vk_check(
        unsafe {
            (dev_fns.create_descriptor_set_layout)(
                device,
                &raw const dsl_ci,
                ptr::null(),
                &raw mut set_layout,
            )
        },
        "vkCreateDescriptorSetLayout",
    )?;

    let push_range = VkPushConstantRange {
        stageFlags: VK_SHADER_STAGE_COMPUTE_BIT,
        offset: 0,
        size: push_constant_size,
    };
    let pl_ci = VkPipelineLayoutCreateInfo {
        sType: VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
        pNext: ptr::null(),
        flags: 0,
        setLayoutCount: 1,
        pSetLayouts: &raw const set_layout,
        pushConstantRangeCount: u32::from(push_constant_size > 0),
        pPushConstantRanges: if push_constant_size > 0 {
            &raw const push_range
        } else {
            ptr::null()
        },
    };
    let mut pipeline_layout = VK_NULL_HANDLE;
    vk_check(
        unsafe {
            (dev_fns.create_pipeline_layout)(
                device,
                &raw const pl_ci,
                ptr::null(),
                &raw mut pipeline_layout,
            )
        },
        "vkCreatePipelineLayout",
    )?;

    let cp_ci = VkComputePipelineCreateInfo {
        sType: VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
        pNext: ptr::null(),
        flags: 0,
        stage: VkPipelineShaderStageCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            stage: VK_SHADER_STAGE_COMPUTE_BIT,
            module: shader_module,
            pName: c"main".as_ptr(),
            pSpecializationInfo: ptr::null(),
        },
        layout: pipeline_layout,
        basePipelineHandle: VK_NULL_HANDLE,
        basePipelineIndex: -1,
    };
    let mut pipeline = VK_NULL_HANDLE;
    let res = unsafe {
        (dev_fns.create_compute_pipelines)(
            device,
            VK_NULL_HANDLE,
            1,
            &raw const cp_ci,
            ptr::null(),
            &raw mut pipeline,
        )
    };
    unsafe { (dev_fns.destroy_shader_module)(device, shader_module, ptr::null()) };
    vk_check(res, "vkCreateComputePipelines")?;

    Ok(ComputePipelineBundle {
        set_layout,
        pipeline_layout,
        pipeline,
    })
}

fn blur_passes_for_radius(radius: f32) -> usize {
    if radius <= 2.0 {
        1
    } else if radius <= 8.0 {
        2
    } else if radius <= 20.0 {
        3
    } else if radius <= 44.0 {
        4
    } else {
        5.min(MAX_KAWASE_LEVELS)
    }
}

fn blur_offset_for_radius(radius: f32, passes: usize) -> f32 {
    let denom = (1u32 << passes.min(6)) as f32;
    (radius / denom * 1.5).clamp(0.5, 4.0)
}
