//! The graphics pipelines. They are made when the renderer starts and when its scene format is set,
//! never on a frame.

use std::collections::HashMap;

use ash::vk;

use super::device::Device;
use super::shaders::{self, FIRST_SAMPLER, FRAG_BLOCK, INPUT_ATTACHMENT, MAX_SAMPLERS, VERT_BLOCK};
use super::vk_err;
use crate::backend::RenderError;
use crate::driver_time::driver_call;

/// The push constant of the shaders that read a video buffer: [`poise_math::YuvCoding::to_rgb`].
const YUV_MATRIX_BYTES: u32 = 64;

/// Encoded 8-bit copies of the scene, for blur and glass.
pub(super) const EFFECT_FORMAT: vk::Format = vk::Format::R8G8B8A8_UNORM;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Program {
    Solid,
    /// An opaque colour on every pixel. Blending would read the pixels under it for nothing.
    SolidOver,
    /// An outline that fades in sRGB over the pixel under it.
    SolidFetch,
    /// These two draw an outline that is wider on some sides.
    SolidHeavy,
    SolidHeavyFetch,
    Surface,
    /// An opaque picture on every pixel, as [`Self::SolidOver`].
    SurfaceOver,
    /// Reads the pixel under it to blend in sRGB.
    SurfaceFetch,
    /// These two read the planes of a video buffer.
    SurfaceYuv,
    SurfaceFetchYuv,
    Crossfade,
    CrossfadeFetch,
    Text,
    BackdropBlur,
    WindowShadow,
    LiquidGlass,
    Lanczos,
    KawaseDown,
    KawaseUp,
    EncodeSrgb,
    Present,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Vertex {
    Quad,
    Text,
    Fullscreen,
    /// From one target that holds a region to another.
    Region,
}

impl Program {
    fn stages(self) -> (Vertex, &'static [u8]) {
        match self {
            Self::Solid | Self::SolidOver => (Vertex::Quad, shaders::solid::SPV),
            Self::SolidFetch => (Vertex::Quad, shaders::solid_fetch::SPV),
            Self::SolidHeavy => (Vertex::Quad, shaders::solid_heavy::SPV),
            Self::SolidHeavyFetch => (Vertex::Quad, shaders::solid_heavy_fetch::SPV),
            Self::Surface | Self::SurfaceOver => (Vertex::Quad, shaders::surface::SPV),
            Self::SurfaceFetch => (Vertex::Quad, shaders::surface_fetch::SPV),
            Self::SurfaceYuv => (Vertex::Quad, shaders::surface_yuv::SPV),
            Self::SurfaceFetchYuv => (Vertex::Quad, shaders::surface_fetch_yuv::SPV),
            Self::Crossfade => (Vertex::Quad, shaders::crossfade::SPV),
            Self::CrossfadeFetch => (Vertex::Quad, shaders::crossfade_fetch::SPV),
            Self::Text => (Vertex::Text, shaders::text::SPV),
            Self::BackdropBlur => (Vertex::Quad, shaders::backdrop_blur::SPV),
            Self::WindowShadow => (Vertex::Quad, shaders::window_shadow::SPV),
            Self::LiquidGlass => (Vertex::Quad, shaders::liquid_glass::SPV),
            Self::Lanczos => (Vertex::Fullscreen, shaders::lanczos::SPV),
            Self::KawaseDown => (Vertex::Region, shaders::kawase_down::SPV),
            Self::KawaseUp => (Vertex::Region, shaders::kawase_up::SPV),
            Self::EncodeSrgb => (Vertex::Region, shaders::encode_srgb::SPV),
            Self::Present => (Vertex::Fullscreen, shaders::present::SPV),
        }
    }

    /// Premultiplied "over" blending; the others write what they compute.
    fn blends(self) -> bool {
        matches!(
            self,
            Self::Solid
                | Self::SolidHeavy
                | Self::Surface
                | Self::SurfaceYuv
                | Self::Crossfade
                | Self::Text
                | Self::BackdropBlur
                | Self::WindowShadow
                | Self::LiquidGlass
        )
    }

    /// Whether the shader reads the colour attachment it writes.
    pub fn fetches(self) -> bool {
        matches!(
            self,
            Self::SolidFetch
                | Self::SolidHeavyFetch
                | Self::SurfaceFetch
                | Self::SurfaceFetchYuv
                | Self::CrossfadeFetch
        )
    }

    /// The variant that reads a video buffer as it is. The others get an RGB copy.
    pub fn for_planes(self) -> Option<Self> {
        match self {
            Self::Surface | Self::SurfaceOver => Some(Self::SurfaceYuv),
            Self::SurfaceFetch => Some(Self::SurfaceFetchYuv),
            _ => None,
        }
    }

    /// What it draws into, for scenes in `scene`.
    fn formats(self, scene: vk::Format) -> Vec<vk::Format> {
        match self {
            Self::KawaseUp => vec![scene, EFFECT_FORMAT],
            Self::EncodeSrgb => vec![EFFECT_FORMAT],
            Self::Present => vec![vk::Format::R8G8B8A8_UNORM, vk::Format::R32G32B32A32_SFLOAT],
            _ => vec![scene],
        }
    }

    const ALL: [Self; 21] = [
        Self::Solid,
        Self::SolidOver,
        Self::SolidFetch,
        Self::SolidHeavy,
        Self::SolidHeavyFetch,
        Self::Surface,
        Self::SurfaceOver,
        Self::SurfaceFetch,
        Self::SurfaceYuv,
        Self::SurfaceFetchYuv,
        Self::Crossfade,
        Self::CrossfadeFetch,
        Self::Text,
        Self::BackdropBlur,
        Self::WindowShadow,
        Self::LiquidGlass,
        Self::Lanczos,
        Self::KawaseDown,
        Self::KawaseUp,
        Self::EncodeSrgb,
        Self::Present,
    ];
}

pub(super) struct Pipelines {
    set_layout: vk::DescriptorSetLayout,
    /// One layout for every pipeline: two uniform blocks, the samplers, the input
    /// attachment, and the matrix of a video buffer.
    layout: vk::PipelineLayout,
    /// By program and target format.
    made: HashMap<Key, vk::Pipeline>,
}

type Key = (Program, vk::Format);

impl Pipelines {
    /// Pipelines for scenes in `scene`; [`Self::add_scene_format`] adds others.
    pub fn new(dev: &Device, scene: vk::Format) -> Result<Self, RenderError> {
        let (set_layout, layout) = make_layout(dev)?;
        let mut this = Self {
            set_layout,
            layout,
            made: HashMap::new(),
        };
        if let Err(e) = this.add_scene_format(dev, scene) {
            // SAFETY: no command uses the pipelines yet.
            unsafe { this.destroy(dev) };
            return Err(e);
        }
        Ok(this)
    }

    fn add(&mut self, dev: &Device, key: Key) -> Result<(), RenderError> {
        if self.made.contains_key(&key) {
            return Ok(());
        }
        let pipeline = build(dev, self.layout, key.0, key.1)?;
        self.made.insert(key, pipeline);
        Ok(())
    }

    /// Makes what is missing for scenes in `scene`.
    pub fn add_scene_format(&mut self, dev: &Device, scene: vk::Format) -> Result<(), RenderError> {
        for program in Program::ALL {
            for format in program.formats(scene) {
                self.add(dev, (program, format))?;
            }
        }
        Ok(())
    }

    /// Makes what is missing to present to screens in `format`.
    pub fn add_screen_format(
        &mut self,
        dev: &Device,
        format: vk::Format,
    ) -> Result<(), RenderError> {
        self.add(dev, (Program::Present, format))
    }

    pub fn get(
        &self,
        program: Program,
        format: vk::Format,
    ) -> Result<(vk::Pipeline, vk::PipelineLayout), RenderError> {
        self.made
            .get(&(program, format))
            .map(|p| (*p, self.layout))
            .ok_or_else(|| {
                RenderError::Backend(format!(
                    "no Vulkan pipeline for {program:?} into {format:?}"
                ))
            })
    }

    /// # Safety
    ///
    /// No submitted work may still use the pipelines.
    pub unsafe fn destroy(&mut self, dev: &Device) {
        // SAFETY: the caller's promise.
        unsafe {
            for (_, p) in self.made.drain() {
                dev.raw.destroy_pipeline(p, None);
            }
            dev.raw.destroy_pipeline_layout(self.layout, None);
            dev.raw.destroy_descriptor_set_layout(self.set_layout, None);
        }
    }
}

fn make_layout(dev: &Device) -> Result<(vk::DescriptorSetLayout, vk::PipelineLayout), RenderError> {
    let binding = |n: u32, ty, stage| {
        vk::DescriptorSetLayoutBinding::default()
            .binding(n)
            .descriptor_type(ty)
            .descriptor_count(1)
            .stage_flags(stage)
    };
    let fragment = vk::ShaderStageFlags::FRAGMENT;
    let mut bindings = vec![
        binding(
            VERT_BLOCK,
            vk::DescriptorType::UNIFORM_BUFFER,
            vk::ShaderStageFlags::VERTEX,
        ),
        binding(FRAG_BLOCK, vk::DescriptorType::UNIFORM_BUFFER, fragment),
        binding(
            INPUT_ATTACHMENT,
            vk::DescriptorType::INPUT_ATTACHMENT,
            fragment,
        ),
    ];
    bindings.extend((0..MAX_SAMPLERS).map(|i| {
        binding(
            FIRST_SAMPLER + i,
            vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
            fragment,
        )
    }));
    let set_info = vk::DescriptorSetLayoutCreateInfo::default()
        .flags(vk::DescriptorSetLayoutCreateFlags::PUSH_DESCRIPTOR_KHR)
        .bindings(&bindings);
    // SAFETY: valid create infos on a live device.
    let set_layout = unsafe { dev.raw.create_descriptor_set_layout(&set_info, None) }
        .map_err(|e| vk_err("vkCreateDescriptorSetLayout", e))?;
    let sets = [set_layout];
    // The matrix of a video buffer.
    let ranges = [vk::PushConstantRange::default()
        .stage_flags(fragment)
        .size(YUV_MATRIX_BYTES)];
    let layout_info = vk::PipelineLayoutCreateInfo::default()
        .set_layouts(&sets)
        .push_constant_ranges(&ranges);
    // SAFETY: as above.
    unsafe { dev.raw.create_pipeline_layout(&layout_info, None) }
        .map(|layout| (set_layout, layout))
        .map_err(|e| {
            // SAFETY: nothing uses the set layout yet.
            unsafe { dev.raw.destroy_descriptor_set_layout(set_layout, None) };
            vk_err("vkCreatePipelineLayout", e)
        })
}

fn module(dev: &Device, spv: &[u8]) -> Result<vk::ShaderModule, RenderError> {
    let code = ash::util::read_spv(&mut std::io::Cursor::new(spv))
        .map_err(|e| RenderError::Backend(format!("bad SPIR-V: {e}")))?;
    let info = vk::ShaderModuleCreateInfo::default().code(&code);
    // SAFETY: glslang made the SPIR-V at build time.
    unsafe { dev.raw.create_shader_module(&info, None) }
        .map_err(|e| vk_err("vkCreateShaderModule", e))
}

fn build(
    dev: &Device,
    layout: vk::PipelineLayout,
    program: Program,
    format: vk::Format,
) -> Result<vk::Pipeline, RenderError> {
    let (vertex, frag_spv) = program.stages();
    let vert_spv = match vertex {
        Vertex::Quad => shaders::quad_vert::SPV,
        Vertex::Text => shaders::text_vert::SPV,
        Vertex::Fullscreen => shaders::fullscreen_vert::SPV,
        Vertex::Region => shaders::region_vert::SPV,
    };
    let vert = module(dev, vert_spv)?;
    let frag = match module(dev, frag_spv) {
        Ok(m) => m,
        Err(e) => {
            // SAFETY: nothing uses the module.
            unsafe { dev.raw.destroy_shader_module(vert, None) };
            return Err(e);
        }
    };
    let stage = |s, m| {
        vk::PipelineShaderStageCreateInfo::default()
            .stage(s)
            .module(m)
            .name(c"main")
    };
    let stages = [
        stage(vk::ShaderStageFlags::VERTEX, vert),
        stage(vk::ShaderStageFlags::FRAGMENT, frag),
    ];
    let attribute = |location, format, floats: u32| {
        vk::VertexInputAttributeDescription::default()
            .location(location)
            .binding(0)
            .format(format)
            .offset(floats * 4)
    };
    let (stride, attributes, topology) = if vertex == Vertex::Text {
        (
            super::TEXT_VERTEX_FLOATS as u32 * 4,
            vec![
                attribute(0, vk::Format::R32G32_SFLOAT, 0),
                attribute(1, vk::Format::R32G32_SFLOAT, 2),
                attribute(2, vk::Format::R32_SFLOAT, 4),
            ],
            vk::PrimitiveTopology::TRIANGLE_LIST,
        )
    } else {
        (
            8,
            vec![attribute(0, vk::Format::R32G32_SFLOAT, 0)],
            vk::PrimitiveTopology::TRIANGLE_STRIP,
        )
    };
    let bindings = [vk::VertexInputBindingDescription::default()
        .binding(0)
        .stride(stride)
        .input_rate(vk::VertexInputRate::VERTEX)];
    let vertex_input = vk::PipelineVertexInputStateCreateInfo::default()
        .vertex_binding_descriptions(&bindings)
        .vertex_attribute_descriptions(&attributes);
    let assembly = vk::PipelineInputAssemblyStateCreateInfo::default().topology(topology);
    let viewport = vk::PipelineViewportStateCreateInfo::default()
        .viewport_count(1)
        .scissor_count(1);
    let raster = vk::PipelineRasterizationStateCreateInfo::default()
        .polygon_mode(vk::PolygonMode::FILL)
        .cull_mode(vk::CullModeFlags::NONE)
        .line_width(1.0);
    let samples = vk::PipelineMultisampleStateCreateInfo::default()
        .rasterization_samples(vk::SampleCountFlags::TYPE_1);
    let blend = vk::PipelineColorBlendAttachmentState::default()
        .blend_enable(program.blends())
        .src_color_blend_factor(vk::BlendFactor::ONE)
        .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
        .color_blend_op(vk::BlendOp::ADD)
        .src_alpha_blend_factor(vk::BlendFactor::ONE)
        .dst_alpha_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
        .alpha_blend_op(vk::BlendOp::ADD)
        .color_write_mask(vk::ColorComponentFlags::RGBA);
    let blends = [blend];
    let blending = vk::PipelineColorBlendStateCreateInfo::default().attachments(&blends);
    let dynamic = vk::PipelineDynamicStateCreateInfo::default()
        .dynamic_states(&[vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR]);
    let formats = [format];
    let mut rendering =
        vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&formats);
    let info = vk::GraphicsPipelineCreateInfo::default()
        .stages(&stages)
        .vertex_input_state(&vertex_input)
        .input_assembly_state(&assembly)
        .viewport_state(&viewport)
        .rasterization_state(&raster)
        .multisample_state(&samples)
        .color_blend_state(&blending)
        .dynamic_state(&dynamic)
        .layout(layout)
        .push_next(&mut rendering);
    // SAFETY: every structure the info points to is alive here; the modules are only needed while
    // the pipeline is made.
    unsafe {
        let made = driver_call("vkCreateGraphicsPipelines", || {
            dev.raw
                .create_graphics_pipelines(vk::PipelineCache::null(), &[info], None)
        });
        dev.raw.destroy_shader_module(vert, None);
        dev.raw.destroy_shader_module(frag, None);
        made.map(|p| p[0])
            .map_err(|(_, e)| vk_err("vkCreateGraphicsPipelines", e))
    }
}
