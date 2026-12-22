//! What the GLES backend holds on the GPU, by kind, for `poise_debug_dump` and the baseline
//! benchmark (docs/EFFICIENCY.md, M4). Sizes are computed from each target's width, height and
//! format, the way the driver allocates them before padding and compression.

use std::collections::HashMap;

use serde::Serialize;
use smithay::backend::renderer::Texture;

use super::pool::{FboTarget, OutputFboPool};
use super::{GlesRenderBackend, ImportedTexture};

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

/// Bytes per pixel of a 4-channel texture: half floats or 8-bit.
fn fbo_bytes(fbo: &FboTarget) -> u64 {
    let per_pixel = if fbo.is_f16 { 8 } else { 4 };
    fbo.width.max(0) as u64 * fbo.height.max(0) as u64 * per_pixel
}

fn texture_bytes(texture: &ImportedTexture) -> u64 {
    u64::from(texture.texture.width()) * u64::from(texture.texture.height()) * 4
}

impl GpuMemory {
    fn add_pool(&mut self, pool: &OutputFboPool) {
        self.output_pools += 1;
        self.scene += fbo_bytes(&pool.scene_fbo);
        self.blur_pyramid += pool
            .kawase_down_fbos
            .iter()
            .chain(&pool.kawase_up_fbos)
            .map(fbo_bytes)
            .sum::<u64>();
        if let Some(glass) = &pool.glass_fbos {
            self.glass +=
                fbo_bytes(&glass.sharp) + fbo_bytes(&glass.frost) + fbo_bytes(&glass.frost_wide);
        }
        self.xray += pool.xray.as_ref().map_or(0, |x| fbo_bytes(&x.fbo));
        self.snapshot += pool.scene_snapshot_fbo.as_ref().map_or(0, fbo_bytes);
        self.band_save += pool.band_save_fbo.as_ref().map_or(0, fbo_bytes);
    }

    fn finish(mut self) -> Self {
        self.total = self.scene
            + self.blur_pyramid
            + self.glass
            + self.xray
            + self.snapshot
            + self.band_save
            + self.group
            + self.mipmap
            + self.glyph_atlas
            + self.wallpaper;
        self
    }
}

impl ClientTextureMemory {
    /// Sum `textures`, the map the backend draws client buffers from.
    #[must_use]
    pub fn of(textures: &HashMap<u64, ImportedTexture>) -> Self {
        let mut memory = Self::default();
        for texture in textures.values() {
            let bytes = texture_bytes(texture);
            if texture.imported {
                memory.imported += bytes;
                memory.imported_count += 1;
            } else {
                memory.uploaded += bytes;
                memory.uploaded_count += 1;
            }
        }
        memory
    }
}

impl GlesRenderBackend {
    /// What this backend holds on the GPU now.
    #[must_use]
    pub fn gpu_memory(&self) -> GpuMemory {
        let mut memory = GpuMemory {
            wallpaper: self.wallpaper_texture.as_ref().map_or(0, texture_bytes),
            ..GpuMemory::default()
        };
        let Some(pipe) = self.pipeline.as_ref() else {
            return memory.finish();
        };
        for pool in pipe.output_pools.values() {
            memory.add_pool(pool);
        }
        memory.group = pipe.offscreen_group_fbos.iter().map(fbo_bytes).sum();
        for pyramid in pipe.mipmap_cache.values() {
            memory.mipmap_entries += 1;
            memory.mipmap += pyramid.levels.iter().map(fbo_bytes).sum::<u64>();
        }
        memory.glyph_atlas =
            u64::from(pipe.glyph_atlas.width()) * u64::from(pipe.glyph_atlas.height()) * 4;
        memory.finish()
    }
}
