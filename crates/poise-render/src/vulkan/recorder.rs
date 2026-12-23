//! Records one command buffer: barriers, render targets, uniforms and draws.

use ash::vk;

use super::device::{Buffer, COLOR_LAYER, COLOR_RANGE, Device, Image, ImageState};
use super::pipelines::{Pipelines, Program};
use super::shaders::{Block, FIRST_SAMPLER, FRAG_BLOCK, INPUT_ATTACHMENT, VERT_BLOCK};
use super::vk_err;
use crate::backend::RenderError;
use crate::geometry::Scissor;

const CHUNK_BYTES: u64 = 256 * 1024;

/// Memory for one frame's uniforms, vertices and small uploads. It grows by chunks, so a frame
/// has no fixed limit on its draws, and the chunks are kept for the next frame.
#[derive(Default)]
struct Arena {
    chunks: Vec<Buffer>,
    current: usize,
    used: u64,
}

impl Arena {
    fn push(
        &mut self,
        dev: &Device,
        len: u64,
        align: u64,
        fill: impl FnOnce(&mut [u8]),
    ) -> Result<(vk::Buffer, u64), RenderError> {
        loop {
            let at = self.used.next_multiple_of(align);
            if let Some(chunk) = self.chunks.get_mut(self.current) {
                if at + len <= chunk.size {
                    fill(&mut chunk.bytes_mut()[at as usize..(at + len) as usize]);
                    self.used = at + len;
                    return Ok((chunk.raw, at));
                }
                self.current += 1;
                self.used = 0;
                continue;
            }
            self.chunks.push(dev.create_buffer(
                len.max(CHUNK_BYTES),
                vk::BufferUsageFlags::UNIFORM_BUFFER
                    | vk::BufferUsageFlags::VERTEX_BUFFER
                    | vk::BufferUsageFlags::TRANSFER_SRC,
                false,
            )?);
        }
    }
}

/// Where a render target starts.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Load {
    Clear([f32; 4]),
    Keep,
}

/// What a draw reads its vertices from.
#[derive(Clone, Copy)]
pub(super) enum Vertices {
    /// The unit quad.
    Quad,
    Buffer {
        buffer: vk::Buffer,
        offset: u64,
        count: u32,
    },
}

pub(super) struct Recorder {
    pool: vk::CommandPool,
    cmd: vk::CommandBuffer,
    fence: vk::Fence,
    arena: Arena,
    quad: Buffer,
    sampler: vk::Sampler,
    target: Option<OpenTarget>,
    bound: vk::Pipeline,
}

/// The target being drawn to.
#[derive(Clone, Copy)]
struct OpenTarget {
    format: vk::Format,
    view: vk::ImageView,
    /// Nothing may be drawn outside it.
    area: vk::Rect2D,
}

type WriteBlock<'a> = &'a dyn Fn(&mut [u8]);

impl Recorder {
    pub fn new(dev: &Device) -> Result<Self, RenderError> {
        let pool_info = vk::CommandPoolCreateInfo::default()
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
            .queue_family_index(dev.queue_family);
        let sampler_info = vk::SamplerCreateInfo::default()
            .mag_filter(vk::Filter::LINEAR)
            .min_filter(vk::Filter::LINEAR)
            .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE);
        let mut quad = dev.create_buffer(32, vk::BufferUsageFlags::VERTEX_BUFFER, false)?;
        for (slot, v) in quad
            .bytes_mut()
            .chunks_exact_mut(4)
            .zip([0.0f32, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0, 1.0])
        {
            slot.copy_from_slice(&v.to_ne_bytes());
        }
        let mut this = Self {
            pool: vk::CommandPool::null(),
            cmd: vk::CommandBuffer::null(),
            fence: vk::Fence::null(),
            arena: Arena::default(),
            quad,
            sampler: vk::Sampler::null(),
            target: None,
            bound: vk::Pipeline::null(),
        };
        // SAFETY: valid create infos on a live device; `destroy` accepts null handles.
        let made = unsafe {
            (|| {
                this.pool = dev.raw.create_command_pool(&pool_info, None)?;
                let cmd_info = vk::CommandBufferAllocateInfo::default()
                    .command_pool(this.pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1);
                this.cmd = dev.raw.allocate_command_buffers(&cmd_info)?[0];
                this.fence = dev
                    .raw
                    .create_fence(&vk::FenceCreateInfo::default(), None)?;
                this.sampler = dev.raw.create_sampler(&sampler_info, None)?;
                Ok(())
            })()
        };
        match made {
            Ok(()) => Ok(this),
            Err(e) => {
                // SAFETY: nothing was submitted.
                unsafe { this.destroy(dev) };
                Err(vk_err("command resources", e))
            }
        }
    }

    /// # Safety
    ///
    /// No submitted work may be left.
    pub unsafe fn destroy(self, dev: &Device) {
        // SAFETY: the caller's promise; destroying a null handle does nothing.
        unsafe {
            for chunk in self.arena.chunks {
                dev.destroy_buffer(chunk);
            }
            dev.destroy_buffer(self.quad);
            dev.raw.destroy_sampler(self.sampler, None);
            dev.raw.destroy_fence(self.fence, None);
            dev.raw.destroy_command_pool(self.pool, None);
        }
    }

    pub fn begin(&mut self, dev: &Device) -> Result<(), RenderError> {
        self.arena.current = 0;
        self.arena.used = 0;
        self.target = None;
        self.bound = vk::Pipeline::null();
        let info = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        // SAFETY: the last submission of this buffer was waited for in `submit_and_wait`. The reset
        // drops a recording that an error cut short.
        unsafe {
            dev.raw
                .reset_command_buffer(self.cmd, vk::CommandBufferResetFlags::empty())
                .and_then(|()| dev.raw.begin_command_buffer(self.cmd, &info))
        }
        .map_err(|e| vk_err("vkBeginCommandBuffer", e))
    }

    /// Runs what was recorded and waits until the GPU is done with it.
    pub fn submit_and_wait(&mut self, dev: &Device) -> Result<(), RenderError> {
        let cmds = [vk::CommandBufferSubmitInfo::default().command_buffer(self.cmd)];
        let submit = [vk::SubmitInfo2::default().command_buffer_infos(&cmds)];
        // SAFETY: the buffer is complete, and everything it uses outlives the wait below.
        unsafe {
            dev.raw
                .end_command_buffer(self.cmd)
                .map_err(|e| vk_err("vkEndCommandBuffer", e))?;
            dev.raw
                .queue_submit2(dev.queue, &submit, self.fence)
                .map_err(|e| vk_err("vkQueueSubmit2", e))?;
            dev.raw
                .wait_for_fences(&[self.fence], true, u64::MAX)
                .map_err(|e| vk_err("vkWaitForFences", e))?;
            dev.raw
                .reset_fences(&[self.fence])
                .map_err(|e| vk_err("vkResetFences", e))
        }
    }

    /// Makes `image` ready for its next use. Not while a target is open.
    pub fn use_image(&self, dev: &Device, image: &Image, next: ImageState) {
        debug_assert!(self.target.is_none(), "barrier inside a render target");
        let last = image.state.replace(next);
        if last == next && matches!(next, ImageState::Sampled | ImageState::CopySrc) {
            return;
        }
        let (src_stage, src_access) = image.sync(last);
        let (dst_stage, dst_access) = image.sync(next);
        let barrier = [vk::ImageMemoryBarrier2::default()
            .src_stage_mask(src_stage)
            .src_access_mask(src_access)
            .dst_stage_mask(dst_stage)
            .dst_access_mask(dst_access)
            .old_layout(image.layout(last))
            .new_layout(image.layout(next))
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .image(image.raw)
            .subresource_range(COLOR_RANGE)];
        let info = vk::DependencyInfo::default().image_memory_barriers(&barrier);
        // SAFETY: recording is open and the image is alive.
        unsafe { dev.raw.cmd_pipeline_barrier2(self.cmd, &info) };
    }

    /// Starts drawing to `image`, inside `area` (its own rows; `None`: all of it).
    pub fn open(&mut self, dev: &Device, image: &Image, load: Load, area: Option<Scissor>) {
        self.use_image(dev, image, ImageState::Target);
        let extent = image.extent();
        let area = area.map_or(
            vk::Rect2D {
                offset: vk::Offset2D::default(),
                extent,
            },
            rect2d,
        );
        let attachment = vk::RenderingAttachmentInfo::default()
            .image_view(image.view)
            .image_layout(image.layout(ImageState::Target))
            .store_op(vk::AttachmentStoreOp::STORE);
        let attachments =
            [match load {
                Load::Clear(float32) => attachment
                    .load_op(vk::AttachmentLoadOp::CLEAR)
                    .clear_value(vk::ClearValue {
                        color: vk::ClearColorValue { float32 },
                    }),
                Load::Keep => attachment.load_op(vk::AttachmentLoadOp::LOAD),
            }];
        let info = vk::RenderingInfo::default()
            .render_area(area)
            .layer_count(1)
            .color_attachments(&attachments);
        let viewport = [vk::Viewport {
            x: 0.0,
            y: 0.0,
            width: extent.width as f32,
            height: extent.height as f32,
            min_depth: 0.0,
            max_depth: 1.0,
        }];
        // SAFETY: recording is open, no other target is.
        unsafe {
            dev.raw.cmd_begin_rendering(self.cmd, &info);
            dev.raw.cmd_set_viewport(self.cmd, 0, &viewport);
            dev.raw.cmd_set_scissor(self.cmd, 0, &[area]);
        }
        self.target = Some(OpenTarget {
            format: image.format,
            view: image.view,
            area,
        });
    }

    pub fn close(&mut self, dev: &Device) {
        if self.target.take().is_some() {
            // SAFETY: a target is open.
            unsafe { dev.raw.cmd_end_rendering(self.cmd) };
        }
    }

    /// Limits the draws that follow, inside the area the target was opened with; `None` lifts the
    /// limit. An empty scissor draws nothing.
    pub fn scissor(&self, dev: &Device, scissor: Option<Scissor>) {
        let Some(target) = self.target else {
            return;
        };
        let rect = scissor.map_or(target.area, rect2d);
        // SAFETY: recording is open.
        unsafe { dev.raw.cmd_set_scissor(self.cmd, 0, &[rect]) };
    }

    /// Copies vertices into this frame's memory.
    pub fn vertices(
        &mut self,
        dev: &Device,
        data: &[f32],
        floats: usize,
    ) -> Result<Vertices, RenderError> {
        let (buffer, offset) =
            self.arena
                .push(dev, std::mem::size_of_val(data) as u64, 16, |out| {
                    for (slot, v) in out.chunks_exact_mut(4).zip(data) {
                        slot.copy_from_slice(&v.to_ne_bytes());
                    }
                })?;
        Ok(Vertices::Buffer {
            buffer,
            offset,
            count: (data.len() / floats) as u32,
        })
    }

    /// Draws into the open target. `textures` go to the samplers in declaration order and must
    /// already be in [`ImageState::Sampled`].
    #[allow(clippy::too_many_arguments)]
    pub fn draw<V: Block, F: Block>(
        &mut self,
        dev: &Device,
        pipelines: &Pipelines,
        program: Program,
        vert: &V,
        frag: &F,
        textures: &[&Image],
        vertices: Vertices,
    ) -> Result<(), RenderError> {
        let Some(target) = self.target else {
            return Err(RenderError::Backend("draw without a target".to_string()));
        };
        let pipeline = pipelines.get(program, target.format)?;

        let mut blocks = [vk::DescriptorBufferInfo::default(); 2];
        let mut block_count = 0;
        let mut block_bindings = [0u32; 2];
        let write_vert = |out: &mut [u8]| vert.write(out);
        let write_frag = |out: &mut [u8]| frag.write(out);
        let stages: [(u32, usize, WriteBlock<'_>); 2] = [
            (VERT_BLOCK, V::SIZE, &write_vert),
            (FRAG_BLOCK, F::SIZE, &write_frag),
        ];
        for (binding, size, write) in stages {
            if size == 0 {
                continue;
            }
            let (buffer, offset) = self
                .arena
                .push(dev, size as u64, dev.uniform_align, |out| write(out))?;
            blocks[block_count] = vk::DescriptorBufferInfo {
                buffer,
                offset,
                range: size as u64,
            };
            block_bindings[block_count] = binding;
            block_count += 1;
        }
        let images: Vec<[vk::DescriptorImageInfo; 1]> = textures
            .iter()
            .map(|t| {
                debug_assert_eq!(t.state.get(), ImageState::Sampled);
                [vk::DescriptorImageInfo {
                    sampler: self.sampler,
                    image_view: t.view,
                    image_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                }]
            })
            .collect();
        let under = [vk::DescriptorImageInfo {
            sampler: vk::Sampler::null(),
            image_view: target.view,
            image_layout: vk::ImageLayout::RENDERING_LOCAL_READ_KHR,
        }];
        let mut writes = Vec::with_capacity(7);
        for (info, binding) in blocks[..block_count].iter().zip(block_bindings) {
            writes.push(
                vk::WriteDescriptorSet::default()
                    .dst_binding(binding)
                    .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                    .buffer_info(std::slice::from_ref(info)),
            );
        }
        for (i, info) in images.iter().enumerate() {
            writes.push(
                vk::WriteDescriptorSet::default()
                    .dst_binding(FIRST_SAMPLER + i as u32)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(info),
            );
        }
        if program.fetches() {
            writes.push(
                vk::WriteDescriptorSet::default()
                    .dst_binding(INPUT_ATTACHMENT)
                    .descriptor_type(vk::DescriptorType::INPUT_ATTACHMENT)
                    .image_info(&under),
            );
        }
        let (buffer, offset, count) = match vertices {
            Vertices::Quad => (self.quad.raw, 0, 4),
            Vertices::Buffer {
                buffer,
                offset,
                count,
            } => (buffer, offset, count),
        };
        // SAFETY: recording is open inside a target; every handle lives until the frame is done.
        unsafe {
            if program.fetches() {
                // What is already drawn must be there before the shader reads it.
                let barrier = [vk::MemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
                    .src_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
                    .dst_access_mask(vk::AccessFlags2::INPUT_ATTACHMENT_READ)];
                let info = vk::DependencyInfo::default()
                    .dependency_flags(vk::DependencyFlags::BY_REGION)
                    .memory_barriers(&barrier);
                dev.raw.cmd_pipeline_barrier2(self.cmd, &info);
            }
            if self.bound != pipeline {
                dev.raw
                    .cmd_bind_pipeline(self.cmd, vk::PipelineBindPoint::GRAPHICS, pipeline);
                self.bound = pipeline;
            }
            if !writes.is_empty() {
                dev.push.cmd_push_descriptor_set(
                    self.cmd,
                    vk::PipelineBindPoint::GRAPHICS,
                    pipelines.layout,
                    0,
                    &writes,
                );
            }
            dev.raw
                .cmd_bind_vertex_buffers(self.cmd, 0, &[buffer], &[offset]);
            dev.raw.cmd_draw(self.cmd, count, 1, 0, 0);
        }
        Ok(())
    }

    /// Uploads tightly packed pixels to `(x, y, w, h)` of `image` and leaves it ready to sample.
    pub fn upload(
        &mut self,
        dev: &Device,
        image: &Image,
        (x, y, w, h): (u32, u32, u32, u32),
        pixels: &[u8],
    ) -> Result<(), RenderError> {
        let (buffer, offset) = self.arena.push(dev, pixels.len() as u64, 16, |out| {
            out.copy_from_slice(pixels)
        })?;
        self.use_image(dev, image, ImageState::CopyDst);
        let region = [vk::BufferImageCopy::default()
            .buffer_offset(offset)
            .image_subresource(COLOR_LAYER)
            .image_offset(vk::Offset3D {
                x: x as i32,
                y: y as i32,
                z: 0,
            })
            .image_extent(vk::Extent3D {
                width: w,
                height: h,
                depth: 1,
            })];
        // SAFETY: recording is open; the caller's rectangle lies inside the image.
        unsafe {
            dev.raw.cmd_copy_buffer_to_image(
                self.cmd,
                buffer,
                image.raw,
                image.layout(ImageState::CopyDst),
                &region,
            );
        }
        self.use_image(dev, image, ImageState::Sampled);
        Ok(())
    }

    /// Clears a new image, so reads outside what a frame drew there are defined.
    pub fn clear(&mut self, dev: &Device, image: &Image) {
        self.use_image(dev, image, ImageState::CopyDst);
        // SAFETY: recording is open and the image is a clearable colour image.
        unsafe {
            dev.raw.cmd_clear_color_image(
                self.cmd,
                image.raw,
                image.layout(ImageState::CopyDst),
                &vk::ClearColorValue::default(),
                &[COLOR_RANGE],
            );
        }
    }

    /// Copies the `areas` of `src` to the same places in `dst`, which has its size and format.
    pub fn copy(
        &mut self,
        dev: &Device,
        src: &Image,
        dst: &Image,
        areas: impl Iterator<Item = Scissor>,
    ) {
        let regions: Vec<vk::ImageCopy> = areas
            .map(rect2d)
            .filter(|r| r.extent.width > 0 && r.extent.height > 0)
            .map(|r| {
                let at = vk::Offset3D {
                    x: r.offset.x,
                    y: r.offset.y,
                    z: 0,
                };
                vk::ImageCopy::default()
                    .src_subresource(COLOR_LAYER)
                    .src_offset(at)
                    .dst_subresource(COLOR_LAYER)
                    .dst_offset(at)
                    .extent(vk::Extent3D {
                        width: r.extent.width,
                        height: r.extent.height,
                        depth: 1,
                    })
            })
            .collect();
        if regions.is_empty() {
            return;
        }
        self.use_image(dev, src, ImageState::CopySrc);
        self.use_image(dev, dst, ImageState::CopyDst);
        // SAFETY: recording is open, no target is; the caller keeps the areas inside both images.
        unsafe {
            dev.raw.cmd_copy_image(
                self.cmd,
                src.raw,
                src.layout(ImageState::CopySrc),
                dst.raw,
                dst.layout(ImageState::CopyDst),
                &regions,
            );
        }
    }

    /// Copies a whole image into `buffer`, for the CPU.
    pub fn read_back(&mut self, dev: &Device, image: &Image, buffer: &Buffer) {
        self.use_image(dev, image, ImageState::CopySrc);
        let region = [vk::BufferImageCopy::default()
            .image_subresource(COLOR_LAYER)
            .image_extent(vk::Extent3D {
                width: image.width,
                height: image.height,
                depth: 1,
            })];
        let barrier = [vk::MemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::COPY)
            .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::HOST)
            .dst_access_mask(vk::AccessFlags2::HOST_READ)];
        let info = vk::DependencyInfo::default().memory_barriers(&barrier);
        // SAFETY: recording is open and the buffer holds the image.
        unsafe {
            dev.raw.cmd_copy_image_to_buffer(
                self.cmd,
                image.raw,
                image.layout(ImageState::CopySrc),
                buffer.raw,
                &region,
            );
            dev.raw.cmd_pipeline_barrier2(self.cmd, &info);
        }
    }
}

fn rect2d((x, y, w, h): Scissor) -> vk::Rect2D {
    vk::Rect2D {
        offset: vk::Offset2D {
            x: x.max(0),
            y: y.max(0),
        },
        extent: vk::Extent2D {
            width: w.max(0) as u32,
            height: h.max(0) as u32,
        },
    }
}
