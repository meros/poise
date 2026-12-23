//! What a renderer holds on the GPU, by kind. Both renderers fill in the same report.

use serde::Serialize;

/// Bytes the backend holds on the GPU, by kind. Client buffers are in [`ClientTextureMemory`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct GpuMemory {
    /// The linear scene target of each output.
    pub scene: u64,
    /// The Dual-Kawase down and up chains of each output.
    pub blur_pyramid: u64,
    /// The three sRGB copies that glass samples.
    pub glass: u64,
    /// The cached x-ray blur of each output.
    pub xray: u64,
    /// The scene snapshot (backdrop readers inside a frame).
    pub snapshot: u64,
    /// The band kept around a damage slice that blur grows.
    pub band_save: u64,
    /// Offscreen group slots (clipped or faded windows with children).
    pub group: u64,
    /// Lanczos mipmap pyramids of minified buffers (overview, thumbnails).
    pub mipmap: u64,
    pub glyph_atlas: u64,
    pub wallpaper: u64,
    /// Mapped buffers for vertices, uniforms and uploads. Only Vulkan: the GL driver has its own,
    /// which it does not tell about.
    pub staging: u64,
    /// The sum of the above.
    pub total: u64,
    pub output_pools: u64,
    pub mipmap_entries: u64,
}

/// Textures Poise made from client buffers. `shm` and single-pixel uploads are Poise's own
/// memory; imported DMA-BUFs belong to the client and are shared.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct ClientTextureMemory {
    pub uploaded: u64,
    pub uploaded_count: u64,
    pub imported: u64,
    pub imported_count: u64,
}

impl GpuMemory {
    /// With `total` as the sum of the kinds.
    #[must_use]
    pub fn summed(mut self) -> Self {
        self.total = self.scene
            + self.blur_pyramid
            + self.glass
            + self.xray
            + self.snapshot
            + self.band_save
            + self.group
            + self.mipmap
            + self.glyph_atlas
            + self.wallpaper
            + self.staging;
        self
    }
}
