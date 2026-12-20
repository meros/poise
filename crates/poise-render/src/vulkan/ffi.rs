//! Minimal, zero-dependency Vulkan 1.3 dynamic loader (`libvulkan.so.1`) and C-ABI types.
//!
//! Dynamically loads `libvulkan.so.1` via `libc::dlopen` so Poise never hard-links against Vulkan
//! and gracefully falls back to GLES3 on hosts without a Vulkan loader or ICD.

#![allow(non_camel_case_types, non_snake_case, dead_code)]

use std::ffi::{CStr, CString, c_char, c_void};
use std::ptr;

pub type VkResult = i32;
pub type VkFlags = u32;
pub type VkBool32 = u32;
pub type VkDeviceSize = u64;
pub type VkStructureType = u32;
pub type VkFormat = u32;
pub type VkImageLayout = u32;
pub type VkImageTiling = u32;
pub type VkImageType = u32;
pub type VkImageViewType = u32;
pub type VkSharingMode = u32;
pub type VkSampleCountFlags = u32;
pub type VkImageUsageFlags = u32;
pub type VkBufferUsageFlags = u32;
pub type VkMemoryPropertyFlags = u32;
pub type VkImageAspectFlags = u32;
pub type VkAccessFlags = u32;
pub type VkPipelineStageFlags = u32;
pub type VkShaderStageFlags = u32;
pub type VkDescriptorType = u32;
pub type VkPipelineBindPoint = u32;
pub type VkFilter = u32;
pub type VkSamplerMipmapMode = u32;
pub type VkSamplerAddressMode = u32;
pub type VkBorderColor = u32;
pub type VkCompareOp = u32;
pub type VkCommandBufferLevel = u32;
pub type VkPhysicalDeviceType = u32;
pub type VkComponentSwizzle = u32;
pub type VkFormatFeatureFlags = u32;

// Dispatchable handles
pub type VkInstance = *mut c_void;
pub type VkPhysicalDevice = *mut c_void;
pub type VkDevice = *mut c_void;
pub type VkQueue = *mut c_void;
pub type VkCommandBuffer = *mut c_void;

// Non-dispatchable 64-bit handles
pub type VkDeviceMemory = u64;
pub type VkBuffer = u64;
pub type VkImage = u64;
pub type VkImageView = u64;
pub type VkSampler = u64;
pub type VkShaderModule = u64;
pub type VkDescriptorSetLayout = u64;
pub type VkDescriptorPool = u64;
pub type VkDescriptorSet = u64;
pub type VkPipelineLayout = u64;
pub type VkPipeline = u64;
pub type VkPipelineCache = u64;
pub type VkCommandPool = u64;
pub type VkFence = u64;
pub type VkSemaphore = u64;

pub const VK_NULL_HANDLE: u64 = 0;
pub const VK_SUCCESS: VkResult = 0;
pub const VK_FALSE: VkBool32 = 0;
pub const VK_TRUE: VkBool32 = 1;
pub const VK_WHOLE_SIZE: VkDeviceSize = u64::MAX;
pub const VK_QUEUE_FAMILY_IGNORED: u32 = u32::MAX;

#[must_use]
pub const fn vk_make_api_version(variant: u32, major: u32, minor: u32, patch: u32) -> u32 {
    (variant << 29) | (major << 22) | (minor << 12) | patch
}

#[must_use]
pub const fn vk_api_version_major(v: u32) -> u32 {
    (v >> 22) & 0x7F
}

#[must_use]
pub const fn vk_api_version_minor(v: u32) -> u32 {
    (v >> 12) & 0x3FF
}

#[must_use]
pub const fn vk_api_version_patch(v: u32) -> u32 {
    v & 0xFFF
}

pub const VK_API_VERSION_1_0: u32 = vk_make_api_version(0, 1, 0, 0);
pub const VK_API_VERSION_1_1: u32 = vk_make_api_version(0, 1, 1, 0);
pub const VK_API_VERSION_1_2: u32 = vk_make_api_version(0, 1, 2, 0);
pub const VK_API_VERSION_1_3: u32 = vk_make_api_version(0, 1, 3, 0);

// VkStructureType
pub const VK_STRUCTURE_TYPE_APPLICATION_INFO: VkStructureType = 0;
pub const VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO: VkStructureType = 1;
pub const VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO: VkStructureType = 2;
pub const VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO: VkStructureType = 3;
pub const VK_STRUCTURE_TYPE_SUBMIT_INFO: VkStructureType = 4;
pub const VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO: VkStructureType = 5;
pub const VK_STRUCTURE_TYPE_FENCE_CREATE_INFO: VkStructureType = 8;
pub const VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO: VkStructureType = 12;
pub const VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO: VkStructureType = 14;
pub const VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO: VkStructureType = 15;
pub const VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO: VkStructureType = 16;
pub const VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO: VkStructureType = 18;
pub const VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO: VkStructureType = 29;
pub const VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO: VkStructureType = 30;
pub const VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO: VkStructureType = 31;
pub const VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO: VkStructureType = 32;
pub const VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO: VkStructureType = 33;
pub const VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO: VkStructureType = 34;
pub const VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET: VkStructureType = 35;
pub const VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO: VkStructureType = 39;
pub const VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO: VkStructureType = 40;
pub const VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO: VkStructureType = 42;
pub const VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER: VkStructureType = 45;

// VkFormat
pub const VK_FORMAT_R8G8B8A8_UNORM: VkFormat = 37;
pub const VK_FORMAT_A2B10G10R10_UNORM_PACK32: VkFormat = 64;
pub const VK_FORMAT_R16G16B16A16_SFLOAT: VkFormat = 97;
pub const VK_FORMAT_R32G32B32A32_SFLOAT: VkFormat = 109;

// VkFormatFeatureFlagBits
pub const VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT: VkFormatFeatureFlags = 0x0000_0001;
pub const VK_FORMAT_FEATURE_STORAGE_IMAGE_BIT: VkFormatFeatureFlags = 0x0000_0002;
pub const VK_FORMAT_FEATURE_SAMPLED_IMAGE_FILTER_LINEAR_BIT: VkFormatFeatureFlags = 0x0000_1000;

// VkPhysicalDeviceType
pub const VK_PHYSICAL_DEVICE_TYPE_OTHER: VkPhysicalDeviceType = 0;
pub const VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU: VkPhysicalDeviceType = 1;
pub const VK_PHYSICAL_DEVICE_TYPE_DISCRETE_GPU: VkPhysicalDeviceType = 2;
pub const VK_PHYSICAL_DEVICE_TYPE_VIRTUAL_GPU: VkPhysicalDeviceType = 3;
pub const VK_PHYSICAL_DEVICE_TYPE_CPU: VkPhysicalDeviceType = 4;

// Queue flags
pub const VK_QUEUE_GRAPHICS_BIT: VkFlags = 0x0000_0001;
pub const VK_QUEUE_COMPUTE_BIT: VkFlags = 0x0000_0002;
pub const VK_QUEUE_TRANSFER_BIT: VkFlags = 0x0000_0004;

// Image / Buffer / Memory flags
pub const VK_IMAGE_TYPE_2D: VkImageType = 1;
pub const VK_IMAGE_VIEW_TYPE_2D: VkImageViewType = 1;
pub const VK_IMAGE_TILING_OPTIMAL: VkImageTiling = 0;
pub const VK_SHARING_MODE_EXCLUSIVE: VkSharingMode = 0;
pub const VK_SAMPLE_COUNT_1_BIT: VkSampleCountFlags = 1;
pub const VK_IMAGE_LAYOUT_UNDEFINED: VkImageLayout = 0;
pub const VK_IMAGE_LAYOUT_GENERAL: VkImageLayout = 1;
pub const VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL: VkImageLayout = 5;
pub const VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL: VkImageLayout = 6;
pub const VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL: VkImageLayout = 7;

pub const VK_IMAGE_USAGE_TRANSFER_SRC_BIT: VkImageUsageFlags = 0x0000_0001;
pub const VK_IMAGE_USAGE_TRANSFER_DST_BIT: VkImageUsageFlags = 0x0000_0002;
pub const VK_IMAGE_USAGE_SAMPLED_BIT: VkImageUsageFlags = 0x0000_0004;
pub const VK_IMAGE_USAGE_STORAGE_BIT: VkImageUsageFlags = 0x0000_0008;

pub const VK_BUFFER_USAGE_TRANSFER_SRC_BIT: VkBufferUsageFlags = 0x0000_0001;
pub const VK_BUFFER_USAGE_TRANSFER_DST_BIT: VkBufferUsageFlags = 0x0000_0002;
pub const VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT: VkBufferUsageFlags = 0x0000_0010;

pub const VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT: VkMemoryPropertyFlags = 0x0000_0001;
pub const VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT: VkMemoryPropertyFlags = 0x0000_0002;
pub const VK_MEMORY_PROPERTY_HOST_COHERENT_BIT: VkMemoryPropertyFlags = 0x0000_0004;

pub const VK_IMAGE_ASPECT_COLOR_BIT: VkImageAspectFlags = 0x0000_0001;
pub const VK_COMPONENT_SWIZZLE_IDENTITY: VkComponentSwizzle = 0;

// Pipeline / Descriptor / Sampler / Barrier constants
pub const VK_SHADER_STAGE_COMPUTE_BIT: VkShaderStageFlags = 0x0000_0020;
pub const VK_PIPELINE_BIND_POINT_COMPUTE: VkPipelineBindPoint = 1;
pub const VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER: VkDescriptorType = 1;
pub const VK_DESCRIPTOR_TYPE_STORAGE_IMAGE: VkDescriptorType = 3;
pub const VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER: VkDescriptorType = 6;
pub const VK_DESCRIPTOR_POOL_CREATE_FREE_DESCRIPTOR_SET_BIT: VkFlags = 0x0000_0001;

pub const VK_FILTER_NEAREST: VkFilter = 0;
pub const VK_FILTER_LINEAR: VkFilter = 1;
pub const VK_SAMPLER_MIPMAP_MODE_NEAREST: VkSamplerMipmapMode = 0;
pub const VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE: VkSamplerAddressMode = 2;
pub const VK_BORDER_COLOR_FLOAT_TRANSPARENT_BLACK: VkBorderColor = 0;
pub const VK_COMPARE_OP_NEVER: VkCompareOp = 0;

pub const VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT: VkFlags = 0x0000_0002;
pub const VK_COMMAND_BUFFER_LEVEL_PRIMARY: VkCommandBufferLevel = 0;
pub const VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT: VkFlags = 0x0000_0001;

pub const VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT: VkPipelineStageFlags = 0x0000_0001;
pub const VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT: VkPipelineStageFlags = 0x0000_0800;
pub const VK_PIPELINE_STAGE_TRANSFER_BIT: VkPipelineStageFlags = 0x0000_1000;
pub const VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT: VkPipelineStageFlags = 0x0000_2000;
pub const VK_PIPELINE_STAGE_ALL_COMMANDS_BIT: VkPipelineStageFlags = 0x0001_0000;

pub const VK_ACCESS_SHADER_READ_BIT: VkAccessFlags = 0x0000_0020;
pub const VK_ACCESS_SHADER_WRITE_BIT: VkAccessFlags = 0x0000_0040;
pub const VK_ACCESS_TRANSFER_READ_BIT: VkAccessFlags = 0x0000_0800;
pub const VK_ACCESS_TRANSFER_WRITE_BIT: VkAccessFlags = 0x0000_1000;

// ---------------------------------------------------------------------------
// C-ABI structs
// ---------------------------------------------------------------------------

#[repr(C)]
pub struct VkApplicationInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub pApplicationName: *const c_char,
    pub applicationVersion: u32,
    pub pEngineName: *const c_char,
    pub engineVersion: u32,
    pub apiVersion: u32,
}

#[repr(C)]
pub struct VkInstanceCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub pApplicationInfo: *const VkApplicationInfo,
    pub enabledLayerCount: u32,
    pub ppEnabledLayerNames: *const *const c_char,
    pub enabledExtensionCount: u32,
    pub ppEnabledExtensionNames: *const *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkExtent3D {
    pub width: u32,
    pub height: u32,
    pub depth: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkOffset3D {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPhysicalDeviceProperties {
    pub apiVersion: u32,
    pub driverVersion: u32,
    pub vendorID: u32,
    pub deviceID: u32,
    pub deviceType: VkPhysicalDeviceType,
    pub deviceName: [c_char; 256],
    pub pipelineCacheUUID: [u8; 16],
    pub _limits_and_sparse: [u64; 66],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkQueueFamilyProperties {
    pub queueFlags: VkFlags,
    pub queueCount: u32,
    pub timestampValidBits: u32,
    pub minImageTransferGranularity: VkExtent3D,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkMemoryType {
    pub propertyFlags: VkMemoryPropertyFlags,
    pub heapIndex: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkMemoryHeap {
    pub size: VkDeviceSize,
    pub flags: VkFlags,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPhysicalDeviceMemoryProperties {
    pub memoryTypeCount: u32,
    pub memoryTypes: [VkMemoryType; 32],
    pub memoryHeapCount: u32,
    pub memoryHeaps: [VkMemoryHeap; 16],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkExtensionProperties {
    pub extensionName: [c_char; 256],
    pub specVersion: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkFormatProperties {
    pub linearTilingFeatures: VkFormatFeatureFlags,
    pub optimalTilingFeatures: VkFormatFeatureFlags,
    pub bufferFeatures: VkFormatFeatureFlags,
}

#[repr(C)]
pub struct VkDeviceQueueCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub queueFamilyIndex: u32,
    pub queueCount: u32,
    pub pQueuePriorities: *const f32,
}

#[repr(C)]
pub struct VkDeviceCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub queueCreateInfoCount: u32,
    pub pQueueCreateInfos: *const VkDeviceQueueCreateInfo,
    pub enabledLayerCount: u32,
    pub ppEnabledLayerNames: *const *const c_char,
    pub enabledExtensionCount: u32,
    pub ppEnabledExtensionNames: *const *const c_char,
    pub pEnabledFeatures: *const c_void,
}

#[repr(C)]
pub struct VkCommandPoolCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub queueFamilyIndex: u32,
}

#[repr(C)]
pub struct VkCommandBufferAllocateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub commandPool: VkCommandPool,
    pub level: VkCommandBufferLevel,
    pub commandBufferCount: u32,
}

#[repr(C)]
pub struct VkCommandBufferBeginInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub pInheritanceInfo: *const c_void,
}

#[repr(C)]
pub struct VkSubmitInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub waitSemaphoreCount: u32,
    pub pWaitSemaphores: *const VkSemaphore,
    pub pWaitDstStageMask: *const VkPipelineStageFlags,
    pub commandBufferCount: u32,
    pub pCommandBuffers: *const VkCommandBuffer,
    pub signalSemaphoreCount: u32,
    pub pSignalSemaphores: *const VkSemaphore,
}

#[repr(C)]
pub struct VkFenceCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
}

#[repr(C)]
pub struct VkBufferCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub size: VkDeviceSize,
    pub usage: VkBufferUsageFlags,
    pub sharingMode: VkSharingMode,
    pub queueFamilyIndexCount: u32,
    pub pQueueFamilyIndices: *const u32,
}

#[repr(C)]
pub struct VkImageCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub imageType: VkImageType,
    pub format: VkFormat,
    pub extent: VkExtent3D,
    pub mipLevels: u32,
    pub arrayLayers: u32,
    pub samples: VkSampleCountFlags,
    pub tiling: VkImageTiling,
    pub usage: VkImageUsageFlags,
    pub sharingMode: VkSharingMode,
    pub queueFamilyIndexCount: u32,
    pub pQueueFamilyIndices: *const u32,
    pub initialLayout: VkImageLayout,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkComponentMapping {
    pub r: VkComponentSwizzle,
    pub g: VkComponentSwizzle,
    pub b: VkComponentSwizzle,
    pub a: VkComponentSwizzle,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkImageSubresourceRange {
    pub aspectMask: VkImageAspectFlags,
    pub baseMipLevel: u32,
    pub levelCount: u32,
    pub baseArrayLayer: u32,
    pub layerCount: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkImageSubresourceLayers {
    pub aspectMask: VkImageAspectFlags,
    pub mipLevel: u32,
    pub baseArrayLayer: u32,
    pub layerCount: u32,
}

#[repr(C)]
pub struct VkImageViewCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub image: VkImage,
    pub viewType: VkImageViewType,
    pub format: VkFormat,
    pub components: VkComponentMapping,
    pub subresourceRange: VkImageSubresourceRange,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkMemoryRequirements {
    pub size: VkDeviceSize,
    pub alignment: VkDeviceSize,
    pub memoryTypeBits: u32,
}

#[repr(C)]
pub struct VkMemoryAllocateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub allocationSize: VkDeviceSize,
    pub memoryTypeIndex: u32,
}

#[repr(C)]
pub struct VkSamplerCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub magFilter: VkFilter,
    pub minFilter: VkFilter,
    pub mipmapMode: VkSamplerMipmapMode,
    pub addressModeU: VkSamplerAddressMode,
    pub addressModeV: VkSamplerAddressMode,
    pub addressModeW: VkSamplerAddressMode,
    pub mipLodBias: f32,
    pub anisotropyEnable: VkBool32,
    pub maxAnisotropy: f32,
    pub compareEnable: VkBool32,
    pub compareOp: VkCompareOp,
    pub minLod: f32,
    pub maxLod: f32,
    pub borderColor: VkBorderColor,
    pub unnormalizedCoordinates: VkBool32,
}

#[repr(C)]
pub struct VkShaderModuleCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub codeSize: usize,
    pub pCode: *const u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkDescriptorSetLayoutBinding {
    pub binding: u32,
    pub descriptorType: VkDescriptorType,
    pub descriptorCount: u32,
    pub stageFlags: VkShaderStageFlags,
    pub pImmutableSamplers: *const VkSampler,
}

#[repr(C)]
pub struct VkDescriptorSetLayoutCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub bindingCount: u32,
    pub pBindings: *const VkDescriptorSetLayoutBinding,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkDescriptorPoolSize {
    pub ty: VkDescriptorType,
    pub descriptorCount: u32,
}

#[repr(C)]
pub struct VkDescriptorPoolCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub maxSets: u32,
    pub poolSizeCount: u32,
    pub pPoolSizes: *const VkDescriptorPoolSize,
}

#[repr(C)]
pub struct VkDescriptorSetAllocateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub descriptorPool: VkDescriptorPool,
    pub descriptorSetCount: u32,
    pub pSetLayouts: *const VkDescriptorSetLayout,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkDescriptorImageInfo {
    pub sampler: VkSampler,
    pub imageView: VkImageView,
    pub imageLayout: VkImageLayout,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkDescriptorBufferInfo {
    pub buffer: VkBuffer,
    pub offset: VkDeviceSize,
    pub range: VkDeviceSize,
}

#[repr(C)]
pub struct VkWriteDescriptorSet {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub dstSet: VkDescriptorSet,
    pub dstBinding: u32,
    pub dstArrayElement: u32,
    pub descriptorCount: u32,
    pub descriptorType: VkDescriptorType,
    pub pImageInfo: *const VkDescriptorImageInfo,
    pub pBufferInfo: *const VkDescriptorBufferInfo,
    pub pTexelBufferView: *const u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPushConstantRange {
    pub stageFlags: VkShaderStageFlags,
    pub offset: u32,
    pub size: u32,
}

#[repr(C)]
pub struct VkPipelineLayoutCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub setLayoutCount: u32,
    pub pSetLayouts: *const VkDescriptorSetLayout,
    pub pushConstantRangeCount: u32,
    pub pPushConstantRanges: *const VkPushConstantRange,
}

#[repr(C)]
pub struct VkPipelineShaderStageCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub stage: VkShaderStageFlags,
    pub module: VkShaderModule,
    pub pName: *const c_char,
    pub pSpecializationInfo: *const c_void,
}

#[repr(C)]
pub struct VkComputePipelineCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub stage: VkPipelineShaderStageCreateInfo,
    pub layout: VkPipelineLayout,
    pub basePipelineHandle: VkPipeline,
    pub basePipelineIndex: i32,
}

#[repr(C)]
pub struct VkImageMemoryBarrier {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub srcAccessMask: VkAccessFlags,
    pub dstAccessMask: VkAccessFlags,
    pub oldLayout: VkImageLayout,
    pub newLayout: VkImageLayout,
    pub srcQueueFamilyIndex: u32,
    pub dstQueueFamilyIndex: u32,
    pub image: VkImage,
    pub subresourceRange: VkImageSubresourceRange,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkBufferImageCopy {
    pub bufferOffset: VkDeviceSize,
    pub bufferRowLength: u32,
    pub bufferImageHeight: u32,
    pub imageSubresource: VkImageSubresourceLayers,
    pub imageOffset: VkOffset3D,
    pub imageExtent: VkExtent3D,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union VkClearColorValue {
    pub float32: [f32; 4],
    pub int32: [i32; 4],
    pub uint32: [u32; 4],
}

// Compile-time ABI checks verified against Khronos Vulkan 1.4 headers.
const _: () = {
    assert!(std::mem::size_of::<VkPhysicalDeviceProperties>() == 824);
    assert!(std::mem::size_of::<VkPhysicalDeviceMemoryProperties>() == 520);
    assert!(std::mem::size_of::<VkExtensionProperties>() == 260);
    assert!(std::mem::size_of::<VkFormatProperties>() == 12);
    assert!(std::mem::size_of::<VkQueueFamilyProperties>() == 24);
    assert!(std::mem::size_of::<VkMemoryRequirements>() == 24);
};

// ---------------------------------------------------------------------------
// Function pointer types & dynamic loader
// ---------------------------------------------------------------------------

pub type PfnVoidFunction = unsafe extern "C" fn();
pub type PfnGetInstanceProcAddr =
    unsafe extern "C" fn(VkInstance, *const c_char) -> Option<PfnVoidFunction>;
pub type PfnGetDeviceProcAddr =
    unsafe extern "C" fn(VkDevice, *const c_char) -> Option<PfnVoidFunction>;

pub type PfnEnumerateInstanceVersion = unsafe extern "C" fn(*mut u32) -> VkResult;
pub type PfnCreateInstance =
    unsafe extern "C" fn(*const VkInstanceCreateInfo, *const c_void, *mut VkInstance) -> VkResult;
pub type PfnDestroyInstance = unsafe extern "C" fn(VkInstance, *const c_void);
pub type PfnEnumeratePhysicalDevices =
    unsafe extern "C" fn(VkInstance, *mut u32, *mut VkPhysicalDevice) -> VkResult;
pub type PfnGetPhysicalDeviceProperties =
    unsafe extern "C" fn(VkPhysicalDevice, *mut VkPhysicalDeviceProperties);
pub type PfnGetPhysicalDeviceQueueFamilyProperties =
    unsafe extern "C" fn(VkPhysicalDevice, *mut u32, *mut VkQueueFamilyProperties);
pub type PfnGetPhysicalDeviceMemoryProperties =
    unsafe extern "C" fn(VkPhysicalDevice, *mut VkPhysicalDeviceMemoryProperties);
pub type PfnGetPhysicalDeviceFormatProperties =
    unsafe extern "C" fn(VkPhysicalDevice, VkFormat, *mut VkFormatProperties);
pub type PfnEnumerateDeviceExtensionProperties = unsafe extern "C" fn(
    VkPhysicalDevice,
    *const c_char,
    *mut u32,
    *mut VkExtensionProperties,
) -> VkResult;
pub type PfnCreateDevice = unsafe extern "C" fn(
    VkPhysicalDevice,
    *const VkDeviceCreateInfo,
    *const c_void,
    *mut VkDevice,
) -> VkResult;

pub type PfnDestroyDevice = unsafe extern "C" fn(VkDevice, *const c_void);
pub type PfnGetDeviceQueue = unsafe extern "C" fn(VkDevice, u32, u32, *mut VkQueue);
pub type PfnDeviceWaitIdle = unsafe extern "C" fn(VkDevice) -> VkResult;
pub type PfnQueueSubmit =
    unsafe extern "C" fn(VkQueue, u32, *const VkSubmitInfo, VkFence) -> VkResult;
pub type PfnQueueWaitIdle = unsafe extern "C" fn(VkQueue) -> VkResult;
pub type PfnCreateFence = unsafe extern "C" fn(
    VkDevice,
    *const VkFenceCreateInfo,
    *const c_void,
    *mut VkFence,
) -> VkResult;
pub type PfnDestroyFence = unsafe extern "C" fn(VkDevice, VkFence, *const c_void);
pub type PfnWaitForFences =
    unsafe extern "C" fn(VkDevice, u32, *const VkFence, VkBool32, u64) -> VkResult;
pub type PfnResetFences = unsafe extern "C" fn(VkDevice, u32, *const VkFence) -> VkResult;
pub type PfnCreateCommandPool = unsafe extern "C" fn(
    VkDevice,
    *const VkCommandPoolCreateInfo,
    *const c_void,
    *mut VkCommandPool,
) -> VkResult;
pub type PfnDestroyCommandPool = unsafe extern "C" fn(VkDevice, VkCommandPool, *const c_void);
pub type PfnAllocateCommandBuffers = unsafe extern "C" fn(
    VkDevice,
    *const VkCommandBufferAllocateInfo,
    *mut VkCommandBuffer,
) -> VkResult;
pub type PfnBeginCommandBuffer =
    unsafe extern "C" fn(VkCommandBuffer, *const VkCommandBufferBeginInfo) -> VkResult;
pub type PfnEndCommandBuffer = unsafe extern "C" fn(VkCommandBuffer) -> VkResult;
pub type PfnResetCommandBuffer = unsafe extern "C" fn(VkCommandBuffer, VkFlags) -> VkResult;
pub type PfnCreateBuffer = unsafe extern "C" fn(
    VkDevice,
    *const VkBufferCreateInfo,
    *const c_void,
    *mut VkBuffer,
) -> VkResult;
pub type PfnDestroyBuffer = unsafe extern "C" fn(VkDevice, VkBuffer, *const c_void);
pub type PfnGetBufferMemoryRequirements =
    unsafe extern "C" fn(VkDevice, VkBuffer, *mut VkMemoryRequirements);
pub type PfnBindBufferMemory =
    unsafe extern "C" fn(VkDevice, VkBuffer, VkDeviceMemory, VkDeviceSize) -> VkResult;
pub type PfnCreateImage = unsafe extern "C" fn(
    VkDevice,
    *const VkImageCreateInfo,
    *const c_void,
    *mut VkImage,
) -> VkResult;
pub type PfnDestroyImage = unsafe extern "C" fn(VkDevice, VkImage, *const c_void);
pub type PfnGetImageMemoryRequirements =
    unsafe extern "C" fn(VkDevice, VkImage, *mut VkMemoryRequirements);
pub type PfnBindImageMemory =
    unsafe extern "C" fn(VkDevice, VkImage, VkDeviceMemory, VkDeviceSize) -> VkResult;
pub type PfnCreateImageView = unsafe extern "C" fn(
    VkDevice,
    *const VkImageViewCreateInfo,
    *const c_void,
    *mut VkImageView,
) -> VkResult;
pub type PfnDestroyImageView = unsafe extern "C" fn(VkDevice, VkImageView, *const c_void);
pub type PfnAllocateMemory = unsafe extern "C" fn(
    VkDevice,
    *const VkMemoryAllocateInfo,
    *const c_void,
    *mut VkDeviceMemory,
) -> VkResult;
pub type PfnFreeMemory = unsafe extern "C" fn(VkDevice, VkDeviceMemory, *const c_void);
pub type PfnMapMemory = unsafe extern "C" fn(
    VkDevice,
    VkDeviceMemory,
    VkDeviceSize,
    VkDeviceSize,
    VkFlags,
    *mut *mut c_void,
) -> VkResult;
pub type PfnUnmapMemory = unsafe extern "C" fn(VkDevice, VkDeviceMemory);
pub type PfnCreateSampler = unsafe extern "C" fn(
    VkDevice,
    *const VkSamplerCreateInfo,
    *const c_void,
    *mut VkSampler,
) -> VkResult;
pub type PfnDestroySampler = unsafe extern "C" fn(VkDevice, VkSampler, *const c_void);
pub type PfnCreateShaderModule = unsafe extern "C" fn(
    VkDevice,
    *const VkShaderModuleCreateInfo,
    *const c_void,
    *mut VkShaderModule,
) -> VkResult;
pub type PfnDestroyShaderModule = unsafe extern "C" fn(VkDevice, VkShaderModule, *const c_void);
pub type PfnCreateDescriptorSetLayout = unsafe extern "C" fn(
    VkDevice,
    *const VkDescriptorSetLayoutCreateInfo,
    *const c_void,
    *mut VkDescriptorSetLayout,
) -> VkResult;
pub type PfnDestroyDescriptorSetLayout =
    unsafe extern "C" fn(VkDevice, VkDescriptorSetLayout, *const c_void);
pub type PfnCreateDescriptorPool = unsafe extern "C" fn(
    VkDevice,
    *const VkDescriptorPoolCreateInfo,
    *const c_void,
    *mut VkDescriptorPool,
) -> VkResult;
pub type PfnDestroyDescriptorPool = unsafe extern "C" fn(VkDevice, VkDescriptorPool, *const c_void);
pub type PfnResetDescriptorPool =
    unsafe extern "C" fn(VkDevice, VkDescriptorPool, VkFlags) -> VkResult;
pub type PfnAllocateDescriptorSets = unsafe extern "C" fn(
    VkDevice,
    *const VkDescriptorSetAllocateInfo,
    *mut VkDescriptorSet,
) -> VkResult;
pub type PfnUpdateDescriptorSets =
    unsafe extern "C" fn(VkDevice, u32, *const VkWriteDescriptorSet, u32, *const c_void);
pub type PfnCreatePipelineLayout = unsafe extern "C" fn(
    VkDevice,
    *const VkPipelineLayoutCreateInfo,
    *const c_void,
    *mut VkPipelineLayout,
) -> VkResult;
pub type PfnDestroyPipelineLayout = unsafe extern "C" fn(VkDevice, VkPipelineLayout, *const c_void);
pub type PfnCreateComputePipelines = unsafe extern "C" fn(
    VkDevice,
    VkPipelineCache,
    u32,
    *const VkComputePipelineCreateInfo,
    *const c_void,
    *mut VkPipeline,
) -> VkResult;
pub type PfnDestroyPipeline = unsafe extern "C" fn(VkDevice, VkPipeline, *const c_void);
pub type PfnCmdPipelineBarrier = unsafe extern "C" fn(
    VkCommandBuffer,
    VkPipelineStageFlags,
    VkPipelineStageFlags,
    VkFlags,
    u32,
    *const c_void,
    u32,
    *const c_void,
    u32,
    *const VkImageMemoryBarrier,
);
pub type PfnCmdBindPipeline =
    unsafe extern "C" fn(VkCommandBuffer, VkPipelineBindPoint, VkPipeline);
pub type PfnCmdBindDescriptorSets = unsafe extern "C" fn(
    VkCommandBuffer,
    VkPipelineBindPoint,
    VkPipelineLayout,
    u32,
    u32,
    *const VkDescriptorSet,
    u32,
    *const u32,
);
pub type PfnCmdPushConstants = unsafe extern "C" fn(
    VkCommandBuffer,
    VkPipelineLayout,
    VkShaderStageFlags,
    u32,
    u32,
    *const c_void,
);
pub type PfnCmdDispatch = unsafe extern "C" fn(VkCommandBuffer, u32, u32, u32);
pub type PfnCmdCopyBufferToImage = unsafe extern "C" fn(
    VkCommandBuffer,
    VkBuffer,
    VkImage,
    VkImageLayout,
    u32,
    *const VkBufferImageCopy,
);
pub type PfnCmdCopyImageToBuffer = unsafe extern "C" fn(
    VkCommandBuffer,
    VkImage,
    VkImageLayout,
    VkBuffer,
    u32,
    *const VkBufferImageCopy,
);
pub type PfnCmdClearColorImage = unsafe extern "C" fn(
    VkCommandBuffer,
    VkImage,
    VkImageLayout,
    *const VkClearColorValue,
    u32,
    *const VkImageSubresourceRange,
);

/// Dynamically loaded `libvulkan.so.1` handle.
pub struct VulkanLibrary {
    handle: *mut c_void,
    pub get_instance_proc_addr: PfnGetInstanceProcAddr,
}

// SAFETY: Vulkan loader handles and resolved entry points are thread-safe to transfer.
unsafe impl Send for VulkanLibrary {}

impl VulkanLibrary {
    pub fn load() -> Result<Self, String> {
        for candidate in [
            "libvulkan.so.1",
            "libvulkan.so",
            "/run/opengl-driver/lib/libvulkan.so.1",
        ] {
            let cname = CString::new(candidate).expect("static C string");
            // SAFETY: `cname` is a valid NUL-terminated path; RTLD_NOW | RTLD_LOCAL isolates symbols.
            let handle = unsafe { libc::dlopen(cname.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            if !handle.is_null() {
                let sym = CString::new("vkGetInstanceProcAddr").expect("static C string");
                // SAFETY: `handle` is non-null from `dlopen`.
                let ptr = unsafe { libc::dlsym(handle, sym.as_ptr()) };
                if !ptr.is_null() {
                    // SAFETY: `vkGetInstanceProcAddr` matches `PfnGetInstanceProcAddr`.
                    let get_instance_proc_addr: PfnGetInstanceProcAddr =
                        unsafe { std::mem::transmute(ptr) };
                    return Ok(Self {
                        handle,
                        get_instance_proc_addr,
                    });
                }
                // SAFETY: clean up library handle if symbol missing.
                unsafe {
                    libc::dlclose(handle);
                }
            }
        }
        Err("could not load libvulkan.so.1 (Vulkan loader unavailable)".to_string())
    }

    /// Load a Vulkan global or instance-level function pointer by symbol name.
    ///
    /// # Safety
    /// `instance` must be either null (for global commands) or a valid `VkInstance`, and `T` must
    /// match the exact C ABI signature of the Vulkan command `name`.
    pub unsafe fn load_instance_fn<T: Copy>(
        &self,
        instance: VkInstance,
        name: &CStr,
    ) -> Result<T, String> {
        // SAFETY: caller ensures `instance` is valid (or null for global functions) and `T` matches signature.
        let pfn = unsafe { (self.get_instance_proc_addr)(instance, name.as_ptr()) }
            .ok_or_else(|| format!("missing Vulkan symbol {}", name.to_string_lossy()))?;
        Ok(unsafe { std::mem::transmute_copy(&pfn) })
    }
}

impl Drop for VulkanLibrary {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: handle opened by `dlopen` in `Self::load`.
            unsafe {
                libc::dlclose(self.handle);
            }
            self.handle = ptr::null_mut();
        }
    }
}

pub struct InstanceFns {
    pub destroy_instance: PfnDestroyInstance,
    pub enumerate_physical_devices: PfnEnumeratePhysicalDevices,
    pub get_physical_device_properties: PfnGetPhysicalDeviceProperties,
    pub get_physical_device_queue_family_properties: PfnGetPhysicalDeviceQueueFamilyProperties,
    pub get_physical_device_memory_properties: PfnGetPhysicalDeviceMemoryProperties,
    pub get_physical_device_format_properties: PfnGetPhysicalDeviceFormatProperties,
    pub enumerate_device_extension_properties: PfnEnumerateDeviceExtensionProperties,
    pub create_device: PfnCreateDevice,
    pub get_device_proc_addr: PfnGetDeviceProcAddr,
}

impl InstanceFns {
    /// Resolve core Vulkan instance-level commands from `lib`.
    ///
    /// # Safety
    /// `instance` must be a valid `VkInstance` created by `lib`.
    pub unsafe fn load(lib: &VulkanLibrary, instance: VkInstance) -> Result<Self, String> {
        unsafe {
            Ok(Self {
                destroy_instance: lib.load_instance_fn(instance, c"vkDestroyInstance")?,
                enumerate_physical_devices: lib
                    .load_instance_fn(instance, c"vkEnumeratePhysicalDevices")?,
                get_physical_device_properties: lib
                    .load_instance_fn(instance, c"vkGetPhysicalDeviceProperties")?,
                get_physical_device_queue_family_properties: lib
                    .load_instance_fn(instance, c"vkGetPhysicalDeviceQueueFamilyProperties")?,
                get_physical_device_memory_properties: lib
                    .load_instance_fn(instance, c"vkGetPhysicalDeviceMemoryProperties")?,
                get_physical_device_format_properties: lib
                    .load_instance_fn(instance, c"vkGetPhysicalDeviceFormatProperties")?,
                enumerate_device_extension_properties: lib
                    .load_instance_fn(instance, c"vkEnumerateDeviceExtensionProperties")?,
                create_device: lib.load_instance_fn(instance, c"vkCreateDevice")?,
                get_device_proc_addr: lib.load_instance_fn(instance, c"vkGetDeviceProcAddr")?,
            })
        }
    }
}

pub struct DeviceFns {
    pub destroy_device: PfnDestroyDevice,
    pub get_device_queue: PfnGetDeviceQueue,
    pub device_wait_idle: PfnDeviceWaitIdle,
    pub queue_submit: PfnQueueSubmit,
    pub queue_wait_idle: PfnQueueWaitIdle,
    pub create_fence: PfnCreateFence,
    pub destroy_fence: PfnDestroyFence,
    pub wait_for_fences: PfnWaitForFences,
    pub reset_fences: PfnResetFences,
    pub create_command_pool: PfnCreateCommandPool,
    pub destroy_command_pool: PfnDestroyCommandPool,
    pub allocate_command_buffers: PfnAllocateCommandBuffers,
    pub begin_command_buffer: PfnBeginCommandBuffer,
    pub end_command_buffer: PfnEndCommandBuffer,
    pub reset_command_buffer: PfnResetCommandBuffer,
    pub create_buffer: PfnCreateBuffer,
    pub destroy_buffer: PfnDestroyBuffer,
    pub get_buffer_memory_requirements: PfnGetBufferMemoryRequirements,
    pub bind_buffer_memory: PfnBindBufferMemory,
    pub create_image: PfnCreateImage,
    pub destroy_image: PfnDestroyImage,
    pub get_image_memory_requirements: PfnGetImageMemoryRequirements,
    pub bind_image_memory: PfnBindImageMemory,
    pub create_image_view: PfnCreateImageView,
    pub destroy_image_view: PfnDestroyImageView,
    pub allocate_memory: PfnAllocateMemory,
    pub free_memory: PfnFreeMemory,
    pub map_memory: PfnMapMemory,
    pub unmap_memory: PfnUnmapMemory,
    pub create_sampler: PfnCreateSampler,
    pub destroy_sampler: PfnDestroySampler,
    pub create_shader_module: PfnCreateShaderModule,
    pub destroy_shader_module: PfnDestroyShaderModule,
    pub create_descriptor_set_layout: PfnCreateDescriptorSetLayout,
    pub destroy_descriptor_set_layout: PfnDestroyDescriptorSetLayout,
    pub create_descriptor_pool: PfnCreateDescriptorPool,
    pub destroy_descriptor_pool: PfnDestroyDescriptorPool,
    pub reset_descriptor_pool: PfnResetDescriptorPool,
    pub allocate_descriptor_sets: PfnAllocateDescriptorSets,
    pub update_descriptor_sets: PfnUpdateDescriptorSets,
    pub create_pipeline_layout: PfnCreatePipelineLayout,
    pub destroy_pipeline_layout: PfnDestroyPipelineLayout,
    pub create_compute_pipelines: PfnCreateComputePipelines,
    pub destroy_pipeline: PfnDestroyPipeline,
    pub cmd_pipeline_barrier: PfnCmdPipelineBarrier,
    pub cmd_bind_pipeline: PfnCmdBindPipeline,
    pub cmd_bind_descriptor_sets: PfnCmdBindDescriptorSets,
    pub cmd_push_constants: PfnCmdPushConstants,
    pub cmd_dispatch: PfnCmdDispatch,
    pub cmd_copy_buffer_to_image: PfnCmdCopyBufferToImage,
    pub cmd_copy_image_to_buffer: PfnCmdCopyImageToBuffer,
    pub cmd_clear_color_image: PfnCmdClearColorImage,
}

impl DeviceFns {
    /// Resolve core Vulkan device-level commands from `get_device_proc_addr`.
    ///
    /// # Safety
    /// `device` must be a valid `VkDevice` and `get_device_proc_addr` must belong to its instance.
    pub unsafe fn load(
        get_device_proc_addr: PfnGetDeviceProcAddr,
        device: VkDevice,
    ) -> Result<Self, String> {
        let load_fn = |name: &CStr| -> Result<PfnVoidFunction, String> {
            // SAFETY: `device` is valid and `name` is a NUL-terminated Vulkan command name.
            unsafe { get_device_proc_addr(device, name.as_ptr()) }
                .ok_or_else(|| format!("missing Vulkan device fn {}", name.to_string_lossy()))
        };
        macro_rules! f {
            ($name:literal) => {
                unsafe { std::mem::transmute_copy(&load_fn($name)?) }
            };
        }
        Ok(Self {
            destroy_device: f!(c"vkDestroyDevice"),
            get_device_queue: f!(c"vkGetDeviceQueue"),
            device_wait_idle: f!(c"vkDeviceWaitIdle"),
            queue_submit: f!(c"vkQueueSubmit"),
            queue_wait_idle: f!(c"vkQueueWaitIdle"),
            create_fence: f!(c"vkCreateFence"),
            destroy_fence: f!(c"vkDestroyFence"),
            wait_for_fences: f!(c"vkWaitForFences"),
            reset_fences: f!(c"vkResetFences"),
            create_command_pool: f!(c"vkCreateCommandPool"),
            destroy_command_pool: f!(c"vkDestroyCommandPool"),
            allocate_command_buffers: f!(c"vkAllocateCommandBuffers"),
            begin_command_buffer: f!(c"vkBeginCommandBuffer"),
            end_command_buffer: f!(c"vkEndCommandBuffer"),
            reset_command_buffer: f!(c"vkResetCommandBuffer"),
            create_buffer: f!(c"vkCreateBuffer"),
            destroy_buffer: f!(c"vkDestroyBuffer"),
            get_buffer_memory_requirements: f!(c"vkGetBufferMemoryRequirements"),
            bind_buffer_memory: f!(c"vkBindBufferMemory"),
            create_image: f!(c"vkCreateImage"),
            destroy_image: f!(c"vkDestroyImage"),
            get_image_memory_requirements: f!(c"vkGetImageMemoryRequirements"),
            bind_image_memory: f!(c"vkBindImageMemory"),
            create_image_view: f!(c"vkCreateImageView"),
            destroy_image_view: f!(c"vkDestroyImageView"),
            allocate_memory: f!(c"vkAllocateMemory"),
            free_memory: f!(c"vkFreeMemory"),
            map_memory: f!(c"vkMapMemory"),
            unmap_memory: f!(c"vkUnmapMemory"),
            create_sampler: f!(c"vkCreateSampler"),
            destroy_sampler: f!(c"vkDestroySampler"),
            create_shader_module: f!(c"vkCreateShaderModule"),
            destroy_shader_module: f!(c"vkDestroyShaderModule"),
            create_descriptor_set_layout: f!(c"vkCreateDescriptorSetLayout"),
            destroy_descriptor_set_layout: f!(c"vkDestroyDescriptorSetLayout"),
            create_descriptor_pool: f!(c"vkCreateDescriptorPool"),
            destroy_descriptor_pool: f!(c"vkDestroyDescriptorPool"),
            reset_descriptor_pool: f!(c"vkResetDescriptorPool"),
            allocate_descriptor_sets: f!(c"vkAllocateDescriptorSets"),
            update_descriptor_sets: f!(c"vkUpdateDescriptorSets"),
            create_pipeline_layout: f!(c"vkCreatePipelineLayout"),
            destroy_pipeline_layout: f!(c"vkDestroyPipelineLayout"),
            create_compute_pipelines: f!(c"vkCreateComputePipelines"),
            destroy_pipeline: f!(c"vkDestroyPipeline"),
            cmd_pipeline_barrier: f!(c"vkCmdPipelineBarrier"),
            cmd_bind_pipeline: f!(c"vkCmdBindPipeline"),
            cmd_bind_descriptor_sets: f!(c"vkCmdBindDescriptorSets"),
            cmd_push_constants: f!(c"vkCmdPushConstants"),
            cmd_dispatch: f!(c"vkCmdDispatch"),
            cmd_copy_buffer_to_image: f!(c"vkCmdCopyBufferToImage"),
            cmd_copy_image_to_buffer: f!(c"vkCmdCopyImageToBuffer"),
            cmd_clear_color_image: f!(c"vkCmdClearColorImage"),
        })
    }
}
