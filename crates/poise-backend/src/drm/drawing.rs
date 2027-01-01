//! Draws a frame into the next buffer of a screen.
//!
//! [`Drawing`] has the screen's buffers and knows what is in each. It gets a render graph and a renderer,
//! and gives the picture with the fence that says when the GPU is done. What the graph shows has to be
//! with the renderer before. It knows nothing of planes, commits or the rest of Poise.

use poise_buffer::{
    Allocator, Dmabuf, Fence, GbmAllocator, GbmBuffer, GbmBufferFlags, GbmDevice, Layouts, Slot,
    Swapchain,
};
use poise_math::{LinearRgba, Rect};
use poise_render::{FrameCpuTimes, RenderGraph};

use crate::renderer::{AnyScene, ScreenFrame};

const USE: GbmBufferFlags = GbmBufferFlags::RENDERING.union(GbmBufferFlags::SCANOUT);

/// A frame in one of the buffers.
pub struct Drawn {
    pub picture: Dmabuf,
    /// Signals when the GPU has finished it.
    pub done: Option<Fence>,
    pub times: FrameCpuTimes,
    /// Windows that had no texture yet.
    pub missing_textures: usize,
}

/// See the [module](self).
pub struct Drawing {
    pub swapchain: Swapchain<GbmAllocator>,
    /// Allocates the buffers, on Poise's own render file.
    gbm: GbmDevice,
    /// What the buffers may be in SDR, and in HDR if there is a format with 10 bits.
    sdr: Layouts,
    hdr: Option<Layouts>,
    /// Where the last frame lacks small copies, which the next one makes.
    copies_wait_at: Vec<Rect>,
    /// Buffers in the last frame that their clients were still drawing into.
    pub unfinished_buffers: Vec<u64>,
}

impl Drawing {
    #[must_use]
    pub fn new(gbm: GbmDevice, size: (u32, u32), sdr: Layouts, hdr: Option<Layouts>) -> Self {
        let allocator = GbmAllocator::new(gbm.clone(), USE);
        Self {
            swapchain: Swapchain::new(allocator, size, sdr.clone()),
            gbm,
            sdr,
            hdr,
            copies_wait_at: Vec::new(),
            unfinished_buffers: Vec::new(),
        }
    }

    /// Whether the screen and the renderer share a format with 10 bits.
    #[must_use]
    pub const fn has_10bit_format(&self) -> bool {
        self.hdr.is_some()
    }

    fn layouts(&self, hdr: bool) -> &Layouts {
        self.hdr.as_ref().filter(|_| hdr).unwrap_or(&self.sdr)
    }

    /// The buffers of the next frames are for HDR, or not.
    pub fn set_hdr(&mut self, hdr: bool) {
        let layouts = self.hdr.as_ref().filter(|_| hdr);
        self.swapchain.set_layouts(layouts.unwrap_or(&self.sdr));
    }

    /// Asks `card` with buffers as the frames will have: with the best layout, and where it refuses that,
    /// with the plainest.
    pub fn ask(
        &self,
        size: (u32, u32),
        hdr: bool,
        mut card: impl FnMut(&Dmabuf) -> Result<(), String>,
    ) -> Result<(), String> {
        let layouts = self.layouts(hdr);
        let mut allocator = GbmAllocator::new(self.gbm.clone(), USE);
        let mut ask = |modifiers: &[_]| {
            let buffer = allocator
                .create_buffer(size, layouts.fourcc(), modifiers)
                .and_then(|buffer| buffer.export())
                .map_err(|e| format!("test buffer: {e}"))?;
            card(&buffer)
        };
        let steps = layouts.steps();
        ask(&steps[0]).or_else(|refused| match steps {
            [_, .., plainest] => ask(plainest),
            _ => Err(refused),
        })
    }

    /// The buffer for the next frame. `None` while all are in use.
    pub fn next(&mut self) -> Result<Option<Slot<GbmBuffer>>, String> {
        let slot = self.swapchain.acquire();
        slot.map_err(|e| format!("swapchain acquire failed: {e}"))
    }

    /// Draws `graph` into `slot`: what changed since its picture, or all of it. `clear` is where nothing
    /// is.
    pub fn draw(
        &mut self,
        scene: &mut AnyScene,
        slot: &Slot<GbmBuffer>,
        graph: &RenderGraph,
        clear: LinearRgba,
    ) -> Result<Drawn, String> {
        let age = self.swapchain.begin(slot);
        let picture = slot
            .export()
            .map_err(|e| format!("swapchain dmabuf export failed: {e}"))?;
        let frame = ScreenFrame {
            buffer: &picture,
            age,
            clear,
        };
        let (stats, done) = scene.draw_screen(graph, &frame)?;
        self.copies_wait_at = stats.copies_wait_at;
        self.unfinished_buffers = stats.unfinished_buffers;
        Ok(Drawn {
            picture,
            done,
            times: stats.cpu,
            missing_textures: stats.missing_textures,
        })
    }

    /// The frame in `slot` is on its way to the screen. Gives what the next one draws again.
    pub fn sent(&mut self, slot: &Slot<GbmBuffer>) -> Vec<Rect> {
        self.swapchain.submitted(slot);
        std::mem::take(&mut self.copies_wait_at)
    }
}
