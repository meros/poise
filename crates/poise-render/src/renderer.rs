//! What Poise asks of whatever draws, the same of GLES and of Vulkan: take the pictures of apps, draw
//! a frame for a screen, draw a capture. `tests/one_renderer.rs` asks both the same questions.

use std::time::Duration;

use poise_buffer::{Dmabuf, Fence, FormatSet, Fourcc};
use poise_math::{LinearRgba, YuvCoding};
use serde::Serialize;

use crate::backend::{ActiveRendererKind, FrameStats, RenderError};
use crate::graph::RenderGraph;
use crate::memory::{ClientTextureMemory, GpuMemory};
use crate::png::RgbaFrame;

/// `x`, `y`, width and height in pixels.
pub type PixelRect = (u32, u32, u32, u32);

/// A picture in memory, 4 bytes a pixel, the top row first.
#[derive(Debug, Clone, Copy)]
pub struct Pixels<'a> {
    pub fourcc: Fourcc,
    pub size: (u32, u32),
    /// Bytes from one row to the next.
    pub stride: usize,
    /// The last row may end with its last pixel.
    pub bytes: &'a [u8],
}

impl<'a> Pixels<'a> {
    /// RGBA with premultiplied alpha, its rows without padding.
    #[must_use]
    pub fn rgba(size: (u32, u32), bytes: &'a [u8]) -> Self {
        Self {
            fourcc: Fourcc::Abgr8888,
            size,
            stride: size.0 as usize * 4,
            bytes,
        }
    }

    /// Whether there is a picture, and all of it. A client says its size and its stride.
    pub(crate) fn check(&self) -> Result<(), RenderError> {
        let ((width, height), stride) = (self.size, self.stride);
        let row = width as usize * 4;
        let needed = stride
            .checked_mul((height as usize).saturating_sub(1))
            .and_then(|n| n.checked_add(row));
        let have = self.bytes.len();
        if width == 0 || height == 0 || stride < row || needed.is_none_or(|n| have < n) {
            return Err(RenderError::Backend(format!(
                "{have} bytes are too few for {width}x{height} with {stride} bytes a row"
            )));
        }
        Ok(())
    }
}

/// How a capture differs from a frame for the screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CaptureLook {
    pub clear_color: LinearRgba,
    pub wallpaper: bool,
    /// The picture's size in pixels.
    pub size: (u32, u32),
}

/// What a renderer holds on the GPU, for the debug dump.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct RendererMemory {
    pub renderer: GpuMemory,
    pub client_textures: ClientTextureMemory,
    /// All of it, as the driver rounds it. Only Vulkan knows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allocated: Option<u64>,
    /// Images and buffers that go once the GPU is done with them. Only Vulkan knows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting_for_the_gpu: Option<usize>,
}

/// Draws compiled `RenderGraph`s. It keeps the pictures of apps by the ids that the graphs name them
/// by, until it is told to let them go.
pub trait Renderer {
    fn kind(&self) -> ActiveRendererKind;

    /// What it draws with, as the driver calls it.
    fn device_name(&self) -> &str;

    /// The device number of the GPU's render node, if there is one.
    fn render_node(&self) -> Option<u64>;

    /// The dmabufs that clients may send.
    fn dmabuf_formats(&self) -> FormatSet;

    /// The dmabufs that this can draw into, such as the screens'.
    fn dmabuf_render_formats(&self) -> FormatSet;

    /// Shows a client's `dmabuf` as `id`. Every commit has an id of its own, also of a buffer that
    /// was here before. Nothing is copied, so the client must not get the buffer back before the
    /// last frame that shows it is done. `coding` is for video, RGB has no use for it.
    fn import(
        &mut self,
        id: u64,
        dmabuf: &Dmabuf,
        coding: YuvCoding,
        opaque: bool,
    ) -> Result<(), RenderError>;

    /// Shows `pixels` as `id`. Where it has a picture of that size and format by that id, it reads
    /// only the `damage`; with no damage all of it. An error leaves nothing of it half done.
    fn upload(
        &mut self,
        id: u64,
        pixels: &Pixels<'_>,
        damage: &[PixelRect],
        opaque: bool,
    ) -> Result<(), RenderError>;

    /// Makes a copy of the dmabuf `id` and shows that from the next frame on, so that the client may
    /// have its buffer back when the GPU is done with that frame. `false` where it cannot.
    fn take_over(&mut self, id: u64) -> Result<bool, RenderError>;

    /// Lets go of the pictures of apps that `keep` says no to.
    fn retain(&mut self, keep: &dyn Fn(u64) -> bool);

    /// How many pictures of apps it has.
    fn picture_count(&self) -> usize;

    /// Lets go of the dmabufs that no frame has shown for `after`, but those in `keep`, and returns
    /// their ids: where the driver pays for every buffer that it knows, shown or not. Otherwise
    /// there is nothing to do.
    fn forget_unshown(&mut self, _after: Duration, _keep: &[u64]) -> Vec<u64> {
        Vec::new()
    }

    /// The picture behind all windows, or none.
    fn set_wallpaper(&mut self, wallpaper: Option<&Pixels<'_>>) -> Result<(), RenderError>;

    /// The pointer to draw where a frame has one and no client's buffer for it, or none.
    fn set_cursor(&mut self, cursor: Option<&Pixels<'_>>) -> Result<(), RenderError>;

    /// Draws the damage of `graph` into a screen's `buffer`, which has the size of the output and
    /// holds the frame drawn `age` frames ago, or nothing usable for 0. The GPU waits for whoever
    /// used the buffer before.
    ///
    /// The fence signals when the picture is there; `None` when it is already.
    fn draw(
        &mut self,
        graph: &RenderGraph,
        buffer: &Dmabuf,
        age: u8,
        clear: LinearRgba,
    ) -> Result<(FrameStats, Option<Fence>), RenderError>;

    /// Draws the damage of `graph` into memory, and returns the whole picture. Each call draws into
    /// the same memory while the size stays.
    fn draw_pixels(&mut self, graph: &RenderGraph) -> Result<(FrameStats, RgbaFrame), RenderError>;

    /// Draws the damage of `graph` as a screen's frame for nobody to see, and waits for the GPU. For
    /// measurements.
    fn draw_unread(&mut self, graph: &RenderGraph) -> Result<FrameStats, RenderError>;

    /// Draws all of `graph` as a capture. Transparent parts have premultiplied colours, as in a
    /// client's buffer.
    fn capture(
        &mut self,
        graph: &RenderGraph,
        look: CaptureLook,
    ) -> Result<(FrameStats, RgbaFrame), RenderError>;

    /// The same into a client's `buffer`. The fence is as that of [`Self::draw`].
    fn capture_into(
        &mut self,
        graph: &RenderGraph,
        look: CaptureLook,
        buffer: &Dmabuf,
    ) -> Result<Option<Fence>, RenderError>;

    /// Gives back the memory that uploads went through: nothing plays.
    fn release_uploads(&mut self) -> Result<(), RenderError>;

    /// Frees all that the next frame can make again.
    fn release_rebuildable(&mut self) -> Result<(), RenderError>;

    /// Frees what no frame has needed for `idle_for`, for when no frame comes that would do it.
    fn trim(&mut self, idle_for: Duration) -> Result<(), RenderError>;

    fn memory(&self) -> RendererMemory;

    /// The device is gone, as after a reset of the GPU. Nothing works from then on, and only a new
    /// renderer helps.
    fn is_lost(&self) -> bool;
}
