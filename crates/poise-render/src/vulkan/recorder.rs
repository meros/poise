//! Records command buffers: barriers, render targets, uniforms and draws.
//!
//! The CPU does not wait for the GPU between frames. Each submission has its own command buffer and
//! memory, used again once the GPU is done with it. Uploads of client pixels are recorded apart from
//! frames and go ahead of the next one in the same submission, so a frame that fails half way does
//! not lose them.

use std::collections::VecDeque;
use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};
use std::time::{Duration, Instant};

use ash::vk;

use super::device::{Buffer, COLOR_LAYER, COLOR_RANGE, Device, Image, ImageState};
use super::pipelines::{Pipelines, Program};
use super::shaders::{Block, FIRST_SAMPLER, FRAG_BLOCK, INPUT_ATTACHMENT, VERT_BLOCK, put};
use super::vk_err;
use crate::backend::RenderError;
use crate::driver_time::driver_call;
use crate::geometry::Scissor;

const CHUNK_BYTES: u64 = 256 * 1024;

/// Submissions the GPU may have before the CPU waits for the oldest. Two frames for each of a few
/// screens fit.
const MAX_IN_FLIGHT: usize = 8;

/// Uploads that no frame has taken along are submitted when they hold this much.
const UPLOAD_BYTES: u64 = 32 << 20;

/// Memory of a large upload that waits for the next one is not used for one much smaller, which
/// would keep it from being let go.
const MAX_SPARE_FACTOR: u64 = 4;

/// Memory for one submission's uniforms, vertices and small uploads. It grows by chunks, so a frame
/// has no fixed limit on its draws, and the chunks it used are kept for the next one.
#[derive(Default)]
struct Arena {
    chunks: Vec<Buffer>,
    current: usize,
    used: u64,
}

impl Arena {
    /// Starts over, without the chunks the last use did not reach. The GPU is done with all.
    fn restart(&mut self, dev: &Device) {
        let used = if self.used == 0 {
            self.current
        } else {
            self.current + 1
        };
        for chunk in self.chunks.drain(used.min(self.chunks.len())..) {
            // SAFETY: see above.
            unsafe { dev.destroy_buffer(chunk) };
        }
        self.current = 0;
        self.used = 0;
    }

    /// Bytes up to where it is filled.
    fn filled(&self) -> u64 {
        self.chunks[..self.current.min(self.chunks.len())]
            .iter()
            .map(|c| c.size)
            .sum::<u64>()
            + self.used
    }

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
    /// For a pass that writes every pixel of the area without reading it. A clear would fill it
    /// twice: not every GPU has fast ones (Intel has none from Xe2 on).
    Discard,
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

/// One submission's command buffer and what it uses.
#[derive(Default)]
struct Slot {
    cmd: vk::CommandBuffer,
    arena: Arena,
    /// Memory of the uploads too large for a chunk, one buffer for each.
    large: Vec<Buffer>,
    /// The submission it was last used for.
    serial: u64,
    /// Semaphores that take a sync_file to wait for, one for each.
    waits: Vec<vk::Semaphore>,
    /// Signalled at the end and exported as a sync_file.
    done: vk::Semaphore,
}

impl Slot {
    /// Bytes of its uploads and what it draws with.
    fn filled(&self) -> u64 {
        self.arena.filled() + self.large.iter().map(|b| b.size).sum::<u64>()
    }

    /// # Safety
    ///
    /// The GPU is done with it.
    unsafe fn destroy(self, dev: &Device) {
        // SAFETY: the caller's promise; the command buffer goes with its pool.
        unsafe {
            for buffer in self.arena.chunks.into_iter().chain(self.large) {
                dev.destroy_buffer(buffer);
            }
            for semaphore in self.waits.into_iter().chain([self.done]) {
                dev.raw.destroy_semaphore(semaphore, None);
            }
        }
    }
}

/// Memory of a large upload that the GPU is done with, kept for the next one.
struct Spare {
    buffer: Buffer,
    /// When it was first seen unused.
    since: Option<Instant>,
}

pub(super) struct Recorder {
    pool: vk::CommandPool,
    /// Slots of frames, the one used longest ago first.
    frames: VecDeque<Slot>,
    /// Slots of uploads, whose memory is of another size.
    uploads: VecDeque<Slot>,
    spares: Vec<Spare>,
    /// What is being recorded.
    cur: Slot,
    cur_open: bool,
    /// Uploads that go with the next submission.
    pending: Option<Slot>,
    quad: Buffer,
    sampler: vk::Sampler,
    target: Option<OpenTarget>,
    bound: vk::Pipeline,
    timing: Option<Timing>,
}

/// Passes of one frame that are timed at most.
const TIMED_PASSES: u32 = 64;

/// The GPU's time in each pass of the last recording. For measurements.
#[derive(Default)]
struct Timing {
    pool: vk::QueryPool,
    /// The size of each pass, and what it draws with.
    passes: Vec<(vk::Extent2D, Vec<Program>)>,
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
            .flags(
                vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER
                    | vk::CommandPoolCreateFlags::TRANSIENT,
            )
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
            frames: VecDeque::new(),
            uploads: VecDeque::new(),
            spares: Vec::new(),
            cur: Slot::default(),
            cur_open: false,
            pending: None,
            quad,
            sampler: vk::Sampler::null(),
            target: None,
            bound: vk::Pipeline::null(),
            timing: None,
        };
        // SAFETY: valid create infos on a live device; `destroy` accepts null handles.
        let made = unsafe {
            (|| {
                this.pool = dev.raw.create_command_pool(&pool_info, None)?;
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
            for slot in self
                .frames
                .into_iter()
                .chain(self.uploads)
                .chain(self.pending)
                .chain([self.cur])
            {
                slot.destroy(dev);
            }
            for spare in self.spares {
                dev.destroy_buffer(spare.buffer);
            }
            dev.destroy_buffer(self.quad);
            dev.raw.destroy_sampler(self.sampler, None);
            if let Some(timing) = self.timing {
                dev.raw.destroy_query_pool(timing.pool, None);
            }
            dev.raw.destroy_command_pool(self.pool, None);
        }
    }

    /// A slot ready to record into: one the GPU is done with, or a new one.
    fn take(
        pool: vk::CommandPool,
        slots: &mut VecDeque<Slot>,
        dev: &Device,
    ) -> Result<Slot, RenderError> {
        let done = dev.completed()?;
        let full = slots.len() >= MAX_IN_FLIGHT;
        if let Some(oldest) = slots.front()
            && (oldest.serial <= done || full)
        {
            if oldest.serial > done {
                dev.wait(oldest.serial)?;
            }
            return Ok(slots.pop_front().expect("there is a front"));
        }
        let info = vk::CommandBufferAllocateInfo::default()
            .command_pool(pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(1);
        // SAFETY: the pool is alive.
        let cmd = unsafe { dev.raw.allocate_command_buffers(&info) }
            .map_err(|e| vk_err("vkAllocateCommandBuffers", e))?[0];
        Ok(Slot {
            cmd,
            ..Slot::default()
        })
    }

    /// Opens `cur`, which the GPU is done with.
    fn open_cur(&mut self, dev: &Device) -> Result<(), RenderError> {
        self.cur_open = true;
        self.cur.arena.restart(dev);
        Self::spare(&mut self.spares, &mut self.cur);
        self.target = None;
        self.bound = vk::Pipeline::null();
        let info = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        // SAFETY: the reset also drops a recording that an error cut short.
        unsafe {
            dev.raw
                .reset_command_buffer(self.cur.cmd, vk::CommandBufferResetFlags::empty())
                .and_then(|()| dev.raw.begin_command_buffer(self.cur.cmd, &info))
        }
        .map_err(|e| {
            dev.broken.set(true);
            vk_err("vkBeginCommandBuffer", e)
        })
    }

    /// Starts a recording. One that an error cut short is dropped.
    pub fn begin(&mut self, dev: &Device) -> Result<(), RenderError> {
        dev.check()?;
        dev.collect()?;
        if !self.cur_open {
            self.cur = Self::take(self.pool, &mut self.frames, dev)?;
        }
        dev.recording.set(true);
        self.open_cur(dev)?;
        if let Some(timing) = &mut self.timing {
            timing.passes.clear();
            // SAFETY: recording is open, outside a target, and the frame before is read.
            unsafe {
                dev.raw
                    .cmd_reset_query_pool(self.cur.cmd, timing.pool, 0, TIMED_PASSES * 2);
            }
        }
        Ok(())
    }

    /// Times the passes of every recording from now on. The caller waits for each frame, and reads
    /// it with [`Self::pass_times`] before the next.
    pub fn time_passes(&mut self, dev: &Device) -> Result<(), RenderError> {
        if self.timing.is_none() {
            let info = vk::QueryPoolCreateInfo::default()
                .query_type(vk::QueryType::TIMESTAMP)
                .query_count(TIMED_PASSES * 2);
            // SAFETY: a valid create info on a live device.
            let pool = unsafe { dev.raw.create_query_pool(&info, None) }
                .map_err(|e| vk_err("vkCreateQueryPool", e))?;
            self.timing = Some(Timing {
                pool,
                passes: Vec::new(),
            });
        }
        Ok(())
    }

    /// When each pass of the last frame began and ended, in microseconds since the first began, and
    /// what it was.
    pub fn pass_times(&self, dev: &Device) -> Result<Vec<(String, f64, f64)>, RenderError> {
        let Some(timing) = self.timing.as_ref().filter(|t| !t.passes.is_empty()) else {
            return Ok(Vec::new());
        };
        let mut ticks = vec![0u64; timing.passes.len() * 2];
        // SAFETY: every query up to here was written by the recording, which is submitted.
        unsafe {
            dev.raw.get_query_pool_results(
                timing.pool,
                0,
                &mut ticks,
                vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT,
            )
        }
        .map_err(|e| vk_err("vkGetQueryPoolResults", e))?;
        let us = |t: u64| t.wrapping_sub(ticks[0]) as f64 * f64::from(dev.timestamp_ns) / 1e3;
        Ok(timing
            .passes
            .iter()
            .zip(ticks.chunks_exact(2))
            .map(|((size, programs), t)| {
                let name = format!("{}x{} {programs:?}", size.width, size.height);
                (name, us(t[0]), us(t[1]))
            })
            .collect())
    }

    /// Notes the GPU's time at the `end` or the start of a pass.
    fn stamp(&self, dev: &Device, end: bool) {
        let Some(timing) = &self.timing else {
            return;
        };
        let pass = timing.passes.len() as u32;
        if pass == 0 || pass > TIMED_PASSES {
            return;
        }
        // SAFETY: recording is open, and the query was reset at its start.
        unsafe {
            dev.raw.cmd_write_timestamp2(
                self.cur.cmd,
                vk::PipelineStageFlags2::ALL_COMMANDS,
                timing.pool,
                (pass - 1) * 2 + u32::from(end),
            );
        }
    }

    /// Records `uploads` to go ahead of the next submission. Not between [`Self::begin`] and
    /// [`Self::submit`].
    pub fn with_uploads(
        &mut self,
        dev: &Device,
        uploads: impl FnOnce(&mut Self) -> Result<(), RenderError>,
    ) -> Result<(), RenderError> {
        dev.check()?;
        // A recording that an error cut short is still open; the GPU never saw it.
        let left = self.cur_open.then(|| std::mem::take(&mut self.cur));
        let done = match self.pending.take() {
            Some(slot) => {
                self.cur = slot;
                self.cur_open = true;
                self.target = None;
                Ok(())
            }
            None => dev
                .collect()
                .and_then(|()| Self::take(self.pool, &mut self.uploads, dev))
                .and_then(|slot| {
                    self.cur = slot;
                    self.open_cur(dev)
                }),
        }
        .and_then(|()| {
            dev.recording.set(true);
            uploads(self)
        });
        if self.cur.cmd != vk::CommandBuffer::null() {
            self.pending = Some(std::mem::take(&mut self.cur));
        }
        self.cur_open = left.is_some();
        self.cur = left.unwrap_or_default();
        done?;
        if self
            .pending
            .as_ref()
            .is_some_and(|p| p.filled() > UPLOAD_BYTES)
        {
            self.flush_uploads(dev)?;
        }
        Ok(())
    }

    /// Submits uploads that no frame has taken along.
    pub fn flush_uploads(&mut self, dev: &Device) -> Result<(), RenderError> {
        if self.pending.is_none() {
            return Ok(());
        }
        let left = self.cur_open.then(|| std::mem::take(&mut self.cur));
        self.cur_open = false;
        let done = self.submit(dev, Vec::new(), false).map(|_| ());
        self.cur_open = left.is_some();
        self.cur = left.unwrap_or_default();
        done
    }

    /// Runs what was recorded, after the uploads, once the sync_files in `waits` have signalled.
    ///
    /// With `fence` it returns a sync_file that signals when the GPU is done; `None` then means it
    /// is done already.
    pub fn submit(
        &mut self,
        dev: &Device,
        waits: Vec<OwnedFd>,
        fence: bool,
    ) -> Result<Option<OwnedFd>, RenderError> {
        if self.pending.is_none() && !self.cur_open {
            return Ok(None);
        }
        dev.check()?;
        let done = self.try_submit(dev, waits, fence);
        if done.is_err() {
            // The uploads and the fences to wait for are gone, and the images' states are wrong.
            dev.broken.set(true);
        }
        done
    }

    fn try_submit(
        &mut self,
        dev: &Device,
        waits: Vec<OwnedFd>,
        fence: bool,
    ) -> Result<Option<OwnedFd>, RenderError> {
        let everything = vk::PipelineStageFlags2::ALL_COMMANDS;
        let mut wait_infos = Vec::with_capacity(waits.len());
        for (i, sync_file) in waits.into_iter().enumerate() {
            if self.cur.waits.len() == i {
                self.cur.waits.push(new_semaphore(dev, false)?);
            }
            let semaphore = self.cur.waits[i];
            import_sync_file(dev, semaphore, sync_file)?;
            wait_infos.push(
                vk::SemaphoreSubmitInfo::default()
                    .semaphore(semaphore)
                    .stage_mask(everything),
            );
        }
        let serial = dev.submitted.get() + 1;
        let mut signals = vec![
            vk::SemaphoreSubmitInfo::default()
                .semaphore(dev.timeline)
                .value(serial)
                .stage_mask(everything),
        ];
        if fence {
            if self.cur.done == vk::Semaphore::null() {
                self.cur.done = new_semaphore(dev, true)?;
            }
            signals.push(
                vk::SemaphoreSubmitInfo::default()
                    .semaphore(self.cur.done)
                    .stage_mask(everything),
            );
        }
        let mut cmds = Vec::with_capacity(2);
        for cmd in self
            .pending
            .iter()
            .chain(self.cur_open.then_some(&self.cur))
            .map(|s| s.cmd)
        {
            // SAFETY: recording is open.
            unsafe { dev.raw.end_command_buffer(cmd) }
                .map_err(|e| vk_err("vkEndCommandBuffer", e))?;
            cmds.push(vk::CommandBufferSubmitInfo::default().command_buffer(cmd));
        }
        let submit = [vk::SubmitInfo2::default()
            .wait_semaphore_infos(&wait_infos)
            .command_buffer_infos(&cmds)
            .signal_semaphore_infos(&signals)];
        // SAFETY: the buffers are complete. What they use is retired, not destroyed, until the GPU
        // has finished `serial`.
        driver_call("vkQueueSubmit2", || unsafe {
            let _queue = dev.gate.hold();
            dev.raw.queue_submit2(dev.queue, &submit, vk::Fence::null())
        })
        .map_err(|e| vk_err("vkQueueSubmit2", e))?;
        dev.submitted.set(serial);
        self.target = None;
        if let Some(mut slot) = self.pending.take() {
            slot.serial = serial;
            self.uploads.push_back(slot);
        }
        let mut out = None;
        if self.cur_open {
            self.cur_open = false;
            let mut slot = std::mem::take(&mut self.cur);
            slot.serial = serial;
            if fence {
                match export_sync_file(dev, slot.done) {
                    Ok(sync_file) => out = sync_file,
                    Err(e) => {
                        tracing::warn!("no fence for a frame, waiting for it: {e}");
                        dev.wait(serial)?;
                        // It stays signalled, so it cannot be used again.
                        // SAFETY: the GPU is done with it.
                        unsafe { dev.raw.destroy_semaphore(slot.done, None) };
                        slot.done = vk::Semaphore::null();
                    }
                }
            }
            self.frames.push_back(slot);
        }
        dev.recording.set(false);
        Ok(out)
    }

    /// Runs what was recorded and waits until the GPU is done with it.
    pub fn submit_and_wait(
        &mut self,
        dev: &Device,
        waits: Vec<OwnedFd>,
    ) -> Result<(), RenderError> {
        self.submit(dev, waits, false)?;
        dev.wait(dev.submitted.get())
    }

    /// Bytes of the mapped buffers kept for frames and uploads.
    pub fn buffer_bytes(&self) -> u64 {
        self.frames
            .iter()
            .chain(&self.uploads)
            .chain(&self.pending)
            .chain([&self.cur])
            .flat_map(|slot| slot.arena.chunks.iter().chain(&slot.large))
            .chain(self.spares.iter().map(|s| &s.buffer))
            .chain([&self.quad])
            .map(|chunk| chunk.size)
            .sum()
    }

    /// Frees the command buffers' memory that the GPU is done with, for when no frame comes.
    pub fn trim(&mut self, dev: &Device) -> Result<(), RenderError> {
        let done = dev.completed()?;
        for slot in self.frames.iter_mut().chain(&mut self.uploads) {
            if slot.serial <= done {
                for chunk in slot.arena.chunks.drain(..) {
                    // SAFETY: the GPU has finished the slot's last submission.
                    unsafe { dev.destroy_buffer(chunk) };
                }
                slot.arena.restart(dev);
            }
        }
        Ok(())
    }

    /// The GPU is done with `slot`, so its large buffers can take other uploads.
    fn spare(spares: &mut Vec<Spare>, slot: &mut Slot) {
        spares.extend(slot.large.drain(..).map(|buffer| Spare {
            buffer,
            since: None,
        }));
    }

    /// Collects the large buffers of every submission the GPU is done with.
    fn collect_spares(&mut self, dev: &Device) -> Result<(), RenderError> {
        let mut slots = self.frames.iter_mut().chain(&mut self.uploads);
        if slots.all(|s| s.large.is_empty()) {
            return Ok(());
        }
        let done = dev.completed()?;
        for slot in self.frames.iter_mut().chain(&mut self.uploads) {
            if slot.serial <= done {
                Self::spare(&mut self.spares, slot);
            }
        }
        Ok(())
    }

    /// Frees the memory of large uploads that no upload has used for `after`.
    pub fn release_spares(
        &mut self,
        dev: &Device,
        now: Instant,
        after: Duration,
    ) -> Result<(), RenderError> {
        self.collect_spares(dev)?;
        for mut spare in std::mem::take(&mut self.spares) {
            let since = *spare.since.get_or_insert(now);
            if now.saturating_duration_since(since) < after {
                self.spares.push(spare);
            } else {
                // SAFETY: the GPU has finished what used it.
                unsafe { dev.destroy_buffer(spare.buffer) };
            }
        }
        Ok(())
    }

    /// Memory for `len` bytes to upload in what is being recorded, written by `fill`.
    fn push_upload(
        &mut self,
        dev: &Device,
        len: u64,
        fill: impl FnOnce(&mut [u8]),
    ) -> Result<(vk::Buffer, u64), RenderError> {
        if len <= CHUNK_BYTES {
            return self.cur.arena.push(dev, len, 16, fill);
        }
        self.collect_spares(dev)?;
        let fits = len..=len.saturating_mul(MAX_SPARE_FACTOR);
        let best = (0..self.spares.len())
            .filter(|&i| fits.contains(&self.spares[i].buffer.size))
            .min_by_key(|&i| self.spares[i].buffer.size);
        let mut buffer = match best {
            Some(i) => self.spares.swap_remove(i).buffer,
            None => dev.create_buffer(
                len.next_multiple_of(CHUNK_BYTES),
                vk::BufferUsageFlags::TRANSFER_SRC,
                false,
            )?,
        };
        fill(&mut buffer.bytes_mut()[..len as usize]);
        let raw = buffer.raw;
        self.cur.large.push(buffer);
        Ok((raw, 0))
    }

    /// Makes `image` ready for its next use. Not while a target is open.
    pub fn use_image(&self, dev: &Device, image: &Image, next: ImageState) {
        debug_assert!(self.target.is_none(), "barrier inside a render target");
        let last = image.state.replace(next);
        if last == next
            && matches!(
                next,
                ImageState::Sampled | ImageState::CopySrc | ImageState::Foreign
            )
        {
            return;
        }
        let (src_stage, src_access) = image.sync(last);
        let (dst_stage, dst_access) = image.sync(next);
        // The buffer changes hands on the way in and out. What it held is kept, unless nothing is
        // known of it yet.
        let (from, to) = match (last, next) {
            (ImageState::Foreign, _) => (vk::QUEUE_FAMILY_FOREIGN_EXT, dev.queue_family),
            (_, ImageState::Foreign) => (dev.queue_family, vk::QUEUE_FAMILY_FOREIGN_EXT),
            _ => (vk::QUEUE_FAMILY_IGNORED, vk::QUEUE_FAMILY_IGNORED),
        };
        let barrier = |raw| {
            vk::ImageMemoryBarrier2::default()
                .src_stage_mask(src_stage)
                .src_access_mask(src_access)
                .dst_stage_mask(dst_stage)
                .dst_access_mask(dst_access)
                .old_layout(image.layout(last))
                .new_layout(image.layout(next))
                .src_queue_family_index(from)
                .dst_queue_family_index(to)
                .image(raw)
                .subresource_range(COLOR_RANGE)
        };
        let chroma = image.chroma.as_ref();
        let barriers = [
            barrier(image.raw),
            barrier(chroma.map_or(vk::Image::null(), |c| c.raw)),
        ];
        let info = vk::DependencyInfo::default()
            .image_memory_barriers(&barriers[..1 + usize::from(chroma.is_some())]);
        // SAFETY: recording is open and the image is alive.
        unsafe { dev.raw.cmd_pipeline_barrier2(self.cur.cmd, &info) };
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
        if let Some(timing) = &mut self.timing {
            timing.passes.push((area.extent, Vec::new()));
        }
        self.stamp(dev, false);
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
                Load::Discard => attachment.load_op(vk::AttachmentLoadOp::DONT_CARE),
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
            dev.raw.cmd_begin_rendering(self.cur.cmd, &info);
            dev.raw.cmd_set_viewport(self.cur.cmd, 0, &viewport);
            dev.raw.cmd_set_scissor(self.cur.cmd, 0, &[area]);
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
            unsafe { dev.raw.cmd_end_rendering(self.cur.cmd) };
            self.stamp(dev, true);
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
        unsafe { dev.raw.cmd_set_scissor(self.cur.cmd, 0, &[rect]) };
    }

    /// Copies vertices into this frame's memory.
    pub fn vertices(
        &mut self,
        dev: &Device,
        data: &[f32],
        floats: usize,
    ) -> Result<Vertices, RenderError> {
        let (buffer, offset) =
            self.cur
                .arena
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
        // A video buffer fills the first two samplers.
        let chroma = textures.first().and_then(|t| t.chroma.as_ref());
        let program = match chroma {
            Some(_) => program.for_planes().ok_or_else(|| {
                RenderError::Backend(format!("{program:?} cannot read a video buffer"))
            })?,
            None => program,
        };
        debug_assert!(chroma.is_none() || textures.len() == 1);
        let (pipeline, layout) = pipelines.get(program, target.format)?;
        if let Some((_, programs)) = self.timing.as_mut().and_then(|t| t.passes.last_mut())
            && !programs.contains(&program)
        {
            programs.push(program);
        }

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
            let (buffer, offset) =
                self.cur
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
                t.view
            })
            .chain(chroma.map(|c| c.view))
            .map(|image_view| {
                [vk::DescriptorImageInfo {
                    sampler: self.sampler,
                    image_view,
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
                dev.raw.cmd_pipeline_barrier2(self.cur.cmd, &info);
            }
            if self.bound != pipeline {
                dev.raw
                    .cmd_bind_pipeline(self.cur.cmd, vk::PipelineBindPoint::GRAPHICS, pipeline);
                self.bound = pipeline;
            }
            if chroma.is_some() {
                let matrix = textures[0].coding.to_rgb();
                let mut bytes = [0; 64];
                put(&mut bytes, 0, &matrix);
                let fragment = vk::ShaderStageFlags::FRAGMENT;
                dev.raw
                    .cmd_push_constants(self.cur.cmd, layout, fragment, 0, &bytes);
            }
            if !writes.is_empty() {
                dev.push.cmd_push_descriptor_set(
                    self.cur.cmd,
                    vk::PipelineBindPoint::GRAPHICS,
                    layout,
                    0,
                    &writes,
                );
            }
            dev.raw
                .cmd_bind_vertex_buffers(self.cur.cmd, 0, &[buffer], &[offset]);
            dev.raw.cmd_draw(self.cur.cmd, count, 1, 0, 0);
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
        let row = pixels.len() / h.max(1) as usize;
        self.upload_rows(dev, image, &[(x, y, w, h)], |_| {
            pixels.chunks_exact(row.max(1))
        })
    }

    /// Uploads parts of `image`, which do not overlap, and leaves it ready to sample. `rows` gives
    /// the pixels of a part, row by row.
    pub fn upload_rows<'p, I: Iterator<Item = &'p [u8]>>(
        &mut self,
        dev: &Device,
        image: &Image,
        parts: &[(u32, u32, u32, u32)],
        rows: impl Fn((u32, u32, u32, u32)) -> I,
    ) -> Result<(), RenderError> {
        let mut copies = Vec::with_capacity(parts.len());
        for part in parts {
            let (x, y, w, h) = *part;
            let row = w as usize * image.pixel_bytes() as usize;
            let len = row as u64 * u64::from(h);
            let (buffer, offset) = self.push_upload(dev, len, |out| {
                for (to, from) in out.chunks_exact_mut(row).zip(rows(*part)) {
                    to.copy_from_slice(from);
                }
            })?;
            let region = vk::BufferImageCopy::default()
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
                });
            copies.push((buffer, region));
        }
        self.use_image(dev, image, ImageState::CopyDst);
        for (buffer, region) in copies {
            // SAFETY: recording is open; the caller's rectangle lies inside the image.
            unsafe {
                dev.raw.cmd_copy_buffer_to_image(
                    self.cur.cmd,
                    buffer,
                    image.raw,
                    image.layout(ImageState::CopyDst),
                    &[region],
                );
            }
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
                self.cur.cmd,
                image.raw,
                image.layout(ImageState::CopyDst),
                &vk::ClearColorValue::default(),
                &[COLOR_RANGE],
            );
        }
    }

    /// Copies the `areas` of `src` to `dst`, which has its format, each moved by `by`.
    pub fn copy(
        &mut self,
        dev: &Device,
        src: &Image,
        dst: &Image,
        areas: impl Iterator<Item = Scissor>,
        by: (i32, i32),
    ) {
        let regions: Vec<vk::ImageCopy> = areas
            .map(rect2d)
            .filter(|r| r.extent.width > 0 && r.extent.height > 0)
            .map(|r| {
                let at = |(dx, dy): (i32, i32)| vk::Offset3D {
                    x: r.offset.x + dx,
                    y: r.offset.y + dy,
                    z: 0,
                };
                vk::ImageCopy::default()
                    .src_subresource(COLOR_LAYER)
                    .src_offset(at((0, 0)))
                    .dst_subresource(COLOR_LAYER)
                    .dst_offset(at(by))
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
                self.cur.cmd,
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
        self.read_back_at(dev, image, buffer, 0);
    }

    /// As [`Self::read_back`], into `buffer` from byte `offset` on.
    pub fn read_back_at(&mut self, dev: &Device, image: &Image, buffer: &Buffer, offset: u64) {
        self.use_image(dev, image, ImageState::CopySrc);
        let region = [vk::BufferImageCopy::default()
            .buffer_offset(offset)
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
                self.cur.cmd,
                image.raw,
                image.layout(ImageState::CopySrc),
                buffer.raw,
                &region,
            );
            dev.raw.cmd_pipeline_barrier2(self.cur.cmd, &info);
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

/// A binary semaphore; `exported` ones can be turned into a sync_file.
fn new_semaphore(dev: &Device, exported: bool) -> Result<vk::Semaphore, RenderError> {
    let mut export = vk::ExportSemaphoreCreateInfo::default()
        .handle_types(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
    let mut info = vk::SemaphoreCreateInfo::default();
    if exported {
        info = info.push_next(&mut export);
    }
    // SAFETY: a valid create info on a live device.
    unsafe { dev.raw.create_semaphore(&info, None) }.map_err(|e| vk_err("vkCreateSemaphore", e))
}

fn sync_file_functions(
    dev: &Device,
) -> Result<&ash::khr::external_semaphore_fd::Device, RenderError> {
    dev.external
        .as_ref()
        .map(|e| &e.semaphore_fd)
        .ok_or_else(|| RenderError::Backend("the device has no sync_file fences".to_string()))
}

/// Makes the next wait of `semaphore` wait for `sync_file`.
fn import_sync_file(
    dev: &Device,
    semaphore: vk::Semaphore,
    sync_file: OwnedFd,
) -> Result<(), RenderError> {
    let functions = sync_file_functions(dev)?;
    let fd = sync_file.into_raw_fd();
    let info = vk::ImportSemaphoreFdInfoKHR::default()
        .semaphore(semaphore)
        .flags(vk::SemaphoreImportFlags::TEMPORARY)
        .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD)
        .fd(fd);
    // SAFETY: nothing pending uses the semaphore; Vulkan owns the fd once this succeeds.
    driver_call("vkImportSemaphoreFdKHR", || unsafe {
        functions.import_semaphore_fd(&info)
    })
    .map_err(|e| {
        // SAFETY: a failed import leaves the fd with us.
        drop(unsafe { OwnedFd::from_raw_fd(fd) });
        vk_err("vkImportSemaphoreFdKHR", e)
    })
}

/// The sync_file of a semaphore whose signal has been submitted; `None` when it is done.
fn export_sync_file(
    dev: &Device,
    semaphore: vk::Semaphore,
) -> Result<Option<OwnedFd>, RenderError> {
    let info = vk::SemaphoreGetFdInfoKHR::default()
        .semaphore(semaphore)
        .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
    // SAFETY: the signal was submitted. The export also resets the semaphore.
    let functions = sync_file_functions(dev)?;
    let fd = driver_call("vkGetSemaphoreFdKHR", || unsafe {
        functions.get_semaphore_fd(&info)
    })
    .map_err(|e| vk_err("vkGetSemaphoreFdKHR", e))?;
    // SAFETY: a valid fd is ours.
    Ok((fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) }))
}
