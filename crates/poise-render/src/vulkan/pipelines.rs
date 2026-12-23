//! The graphics pipelines. They are made when the renderer starts and when its scene format is set,
//! never on a frame.

use std::collections::HashMap;

use ash::vk;

use super::device::Device;
use super::shaders::{self, FIRST_SAMPLER, FRAG_BLOCK, INPUT_ATTACHMENT, MAX_SAMPLERS, VERT_BLOCK};
use super::vk_err;
use crate::backend::RenderError;

/// Encoded 8-bit copies of the scene, for blur and glass.
pub(super) const EFFECT_FORMAT: vk::Format = vk::Format::R8G8B8A8_UNORM;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Program {
    Solid,
    /// An outline that fades in sRGB over the pixel under it.
    SolidFetch,
    Surface,
    /// Reads the pixel under it to blend in sRGB.
    SurfaceFetch,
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
}

impl Program {
    fn stages(self) -> (Vertex, &'static [u8]) {
        match self {
            Self::Solid => (Vertex::Quad, shaders::solid::SPV),
            Self::SolidFetch => (Vertex::Quad, shaders::solid_fetch::SPV),
            Self::Surface => (Vertex::Quad, shaders::surface::SPV),
            Self::SurfaceFetch => (Vertex::Quad, shaders::surface_fetch::SPV),
            Self::Crossfade => (Vertex::Quad, shaders::crossfade::SPV),
            Self::CrossfadeFetch => (Vertex::Quad, shaders::crossfade_fetch::SPV),
            Self::Text => (Vertex::Text, shaders::text::SPV),
            Self::BackdropBlur => (Vertex::Quad, shaders::backdrop_blur::SPV),
            Self::WindowShadow => (Vertex::Quad, shaders::window_shadow::SPV),
            Self::LiquidGlass => (Vertex::Quad, shaders::liquid_glass::SPV),
            Self::Lanczos => (Vertex::Fullscreen, shaders::lanczos::SPV),
            Self::KawaseDown => (Vertex::Fullscreen, shaders::kawase_down::SPV),
            Self::KawaseUp => (Vertex::Fullscreen, shaders::kawase_up::SPV),
            Self::EncodeSrgb => (Vertex::Fullscreen, shaders::encode_srgb::SPV),
            Self::Present => (Vertex::Fullscreen, shaders::present::SPV),
        }
    }

    /// Premultiplied "over" blending; the others write what they compute.
    fn blends(self) -> bool {
        matches!(
            self,
            Self::Solid
                | Self::Surface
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
            Self::SolidFetch | Self::SurfaceFetch | Self::CrossfadeFetch
        )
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

    const ALL: [Self; 15] = [
        Self::Solid,
        Self::SolidFetch,
        Self::Surface,
        Self::SurfaceFetch,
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
    /// One layout for every pipeline: two uniform blocks, the samplers and the input attachment.
    pub layout: vk::PipelineLayout,
    made: HashMap<(Program, vk::Format), vk::Pipeline>,
}

impl Pipelines {
    /// Pipelines for scenes in `scene`; [`Self::add_scene_format`] adds others.
    pub fn new(dev: &Device, scene: vk::Format) -> Result<Self, RenderError> {
        let binding = |n: u32, ty, stage| {
            vk::DescriptorSetLayoutBinding::default()
                .binding(n)
                .descriptor_type(ty)
                .descriptor_count(1)
                .stage_flags(stage)
        };
        let mut bindings = vec![
            binding(
                VERT_BLOCK,
                vk::DescriptorType::UNIFORM_BUFFER,
                vk::ShaderStageFlags::VERTEX,
            ),
            binding(
                FRAG_BLOCK,
                vk::DescriptorType::UNIFORM_BUFFER,
                vk::ShaderStageFlags::FRAGMENT,
            ),
            binding(
                INPUT_ATTACHMENT,
                vk::DescriptorType::INPUT_ATTACHMENT,
                vk::ShaderStageFlags::FRAGMENT,
            ),
        ];
        bindings.extend((0..MAX_SAMPLERS).map(|i| {
            binding(
                FIRST_SAMPLER + i,
                vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
                vk::ShaderStageFlags::FRAGMENT,
            )
        }));
        let set_info = vk::DescriptorSetLayoutCreateInfo::default()
            .flags(vk::DescriptorSetLayoutCreateFlags::PUSH_DESCRIPTOR_KHR)
            .bindings(&bindings);
        // SAFETY: valid create infos on a live device.
        let set_layout = unsafe { dev.raw.create_descriptor_set_layout(&set_info, None) }
            .map_err(|e| vk_err("vkCreateDescriptorSetLayout", e))?;
        let sets = [set_layout];
        let layout_info = vk::PipelineLayoutCreateInfo::default().set_layouts(&sets);
        // SAFETY: as above.
        let layout = match unsafe { dev.raw.create_pipeline_layout(&layout_info, None) } {
            Ok(l) => l,
            Err(e) => {
                // SAFETY: nothing uses the set layout yet.
                unsafe { dev.raw.destroy_descriptor_set_layout(set_layout, None) };
                return Err(vk_err("vkCreatePipelineLayout", e));
            }
        };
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

    /// Makes what is missing for scenes in `scene`.
    pub fn add_scene_format(&mut self, dev: &Device, scene: vk::Format) -> Result<(), RenderError> {
        for program in Program::ALL {
            for format in program.formats(scene) {
                if let std::collections::hash_map::Entry::Vacant(slot) =
                    self.made.entry((program, format))
                {
                    slot.insert(build(dev, self.layout, program, format)?);
                }
            }
        }
        Ok(())
    }

    pub fn get(&self, program: Program, format: vk::Format) -> Result<vk::Pipeline, RenderError> {
        self.made.get(&(program, format)).copied().ok_or_else(|| {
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
        let made = dev
            .raw
            .create_graphics_pipelines(vk::PipelineCache::null(), &[info], None);
        dev.raw.destroy_shader_module(vert, None);
        dev.raw.destroy_shader_module(frag, None);
        made.map(|p| p[0])
            .map_err(|(_, e)| vk_err("vkCreateGraphicsPipelines", e))
    }
}
