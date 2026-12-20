//! Real vector HiDPI typography powered by `cosmic-text` + `swash` with a dynamic
//! shelf-packed GPU glyph atlas texture.
//!
//! Embeds a compact, permissive-licensed sans-serif font (`Inter Regular`, SIL OFL 1.1) so
//! offline/sandboxed `nix flake check` builds and Mesa `llvmpipe` golden-frame tests produce
//! 100% deterministic, razor-sharp anti-aliased text with zero host font dependency.

use std::collections::HashMap;
use std::sync::Arc;

use cosmic_text::fontdb::{Database, Source};
use cosmic_text::{
    Attrs, Buffer, CacheKey, Family, FontSystem, Metrics, Shaping, SwashCache, SwashContent, Wrap,
};

/// Embedded SIL OFL 1.1 `Inter Regular` vector font bytes (deterministic, zero host dependency).
pub const EMBEDDED_FONT_BYTES: &[u8] = include_bytes!("../assets/fonts/Inter-Regular.ttf");

/// Default dynamic shelf-packed glyph atlas width in pixels.
pub const DEFAULT_ATLAS_W: u32 = 1024;
/// Default dynamic shelf-packed glyph atlas height in pixels.
pub const DEFAULT_ATLAS_H: u32 = 1024;
/// Transparent pixel gutter between packed glyphs to prevent bilinear texture bleed.
const GLYPH_PAD: u32 = 1;

/// One laid-out vector glyph quad ready for batched GPU submission.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PositionedGlyph {
    /// Horizontal offset from the start of the text run in physical pixels.
    pub x: f32,
    /// Vertical offset from the top of the text run line box in physical pixels.
    pub y: f32,
    /// Width of the rasterized glyph quad in physical pixels.
    pub w: f32,
    /// Height of the rasterized glyph quad in physical pixels.
    pub h: f32,
    /// Normalized `(u0, v0, u_span, v_span)` inside the dynamic glyph atlas texture.
    pub uv: [f32; 4],
}

/// Dirty sub-rectangle of the RGBA8 glyph atlas pending upload to the GPU texture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtlasDirtyRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl AtlasDirtyRect {
    fn union(self, other: Self) -> Self {
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = (self.x + self.width).max(other.x + other.width);
        let y1 = (self.y + self.height).max(other.y + other.height);
        Self {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Shelf {
    y: u32,
    height: u32,
    next_x: u32,
}

#[derive(Debug, Clone, Copy)]
struct CachedGlyph {
    atlas_x: u32,
    atlas_y: u32,
    width: u32,
    height: u32,
    placement_left: i32,
    placement_top: i32,
    is_empty: bool,
}

/// Dynamic shelf-packed RGBA8 glyph atlas backed by `cosmic-text` shaping & `swash` rasterization.
pub struct GlyphAtlas {
    font_system: FontSystem,
    swash_cache: SwashCache,
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    shelves: Vec<Shelf>,
    next_shelf_y: u32,
    cache: HashMap<CacheKey, CachedGlyph>,
    generation: u64,
    dirty_rect: Option<AtlasDirtyRect>,
}

impl Default for GlyphAtlas {
    fn default() -> Self {
        Self::new()
    }
}

impl GlyphAtlas {
    /// Create a new dynamic shelf-packed glyph atlas with default `1024x1024` dimensions.
    #[must_use]
    pub fn new() -> Self {
        Self::with_dimensions(DEFAULT_ATLAS_W, DEFAULT_ATLAS_H)
    }

    /// Create a new dynamic shelf-packed glyph atlas with explicit dimensions.
    #[must_use]
    pub fn with_dimensions(width: u32, height: u32) -> Self {
        let width = width.max(64);
        let height = height.max(64);
        let font_system = build_embedded_font_system();
        let swash_cache = SwashCache::new();
        Self {
            font_system,
            swash_cache,
            width,
            height,
            pixels: vec![0u8; (width as usize) * (height as usize) * 4],
            shelves: Vec::new(),
            next_shelf_y: GLYPH_PAD,
            cache: HashMap::new(),
            generation: 1,
            dirty_rect: Some(AtlasDirtyRect {
                x: 0,
                y: 0,
                width,
                height,
            }),
        }
    }

    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    #[must_use]
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// Monotonic generation bumped whenever the atlas is cleared/repacked.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    #[must_use]
    pub fn cached_glyph_count(&self) -> usize {
        self.cache.len()
    }

    /// Return and clear the pending dirty region to upload to the GPU atlas texture.
    pub fn take_dirty_rect(&mut self) -> Option<AtlasDirtyRect> {
        self.dirty_rect.take()
    }

    /// Extract tightly packed RGBA8 sub-rectangle pixels for `glTexSubImage2D`.
    #[must_use]
    pub fn extract_subrect_rgba8(&self, rect: AtlasDirtyRect) -> Vec<u8> {
        let mut out = Vec::with_capacity((rect.width as usize) * (rect.height as usize) * 4);
        let stride = (self.width as usize) * 4;
        let row_bytes = (rect.width as usize) * 4;
        for row in rect.y..(rect.y + rect.height) {
            let start = (row as usize) * stride + (rect.x as usize) * 4;
            out.extend_from_slice(&self.pixels[start..start + row_bytes]);
        }
        out
    }

    /// Measure the shaped horizontal advance width of `text` at `font_size_px` physical pixels.
    pub fn measure_text_width(&mut self, text: &str, font_size_px: f32) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let font_size = font_size_px.clamp(6.0, 256.0);
        let line_height = (font_size * 1.25).ceil().max(font_size + 2.0);
        let buf = self.shape_single_line(text, font_size, line_height);
        buf.layout_runs().next().map_or(0.0, |run| run.line_w)
    }

    /// Shape, truncate with `…` if wider than `max_width_px`, rasterize into the shelf-packed
    /// atlas, and return `(glyphs, total_width_px, line_height_px)`.
    pub fn layout_text_line(
        &mut self,
        text: &str,
        max_width_px: f32,
        font_size_px: f32,
    ) -> (Vec<PositionedGlyph>, f32, f32) {
        let font_size = font_size_px.clamp(6.0, 256.0);
        let line_height = (font_size * 1.25).ceil().max(font_size + 2.0);
        if text.is_empty() || max_width_px <= 1.0 {
            return (Vec::new(), 0.0, line_height);
        }

        let buf = self.shape_truncated_line(text, max_width_px, font_size, line_height);
        let Some(run) = buf.layout_runs().next() else {
            return (Vec::new(), 0.0, line_height);
        };
        let total_w = run.line_w;
        let line_y = run.line_y;

        // Collect physical glyph descriptors first to avoid borrowing `buf` while mutating atlas.
        let physical_glyphs: Vec<(i32, i32, CacheKey)> = run
            .glyphs
            .iter()
            .map(|g| {
                let phys = g.physical((0.0, line_y), 1.0);
                (phys.x, phys.y, phys.cache_key)
            })
            .collect();

        // Ensure every glyph fits in the current atlas generation. If packing triggers a reset
        // mid-run, retry once cleanly so all returned UVs belong to the same atlas state.
        for attempt in 0..2 {
            let start_gen = self.generation;
            let mut out = Vec::with_capacity(physical_glyphs.len());
            let mut reset_happened = false;

            let atlas_w = self.width as f32;
            let atlas_h = self.height as f32;

            for &(px_x, px_y, key) in &physical_glyphs {
                let entry = self.get_or_rasterize(key);
                if self.generation != start_gen {
                    reset_happened = true;
                    break;
                }
                if entry.is_empty || entry.width == 0 || entry.height == 0 {
                    continue;
                }
                let gx = (px_x + entry.placement_left) as f32;
                let gy = (px_y - entry.placement_top) as f32;
                let u0 = entry.atlas_x as f32 / atlas_w;
                let v0 = entry.atlas_y as f32 / atlas_h;
                let u_span = entry.width as f32 / atlas_w;
                let v_span = entry.height as f32 / atlas_h;
                out.push(PositionedGlyph {
                    x: gx,
                    y: gy,
                    w: entry.width as f32,
                    h: entry.height as f32,
                    uv: [u0, v0, u_span, v_span],
                });
            }

            if !reset_happened || attempt == 1 {
                return (out, total_w, line_height);
            }
        }

        (Vec::new(), total_w, line_height)
    }

    fn shape_single_line(&mut self, text: &str, font_size: f32, line_height: f32) -> Buffer {
        let mut buffer = Buffer::new(&mut self.font_system, Metrics::new(font_size, line_height));
        buffer.set_wrap(Wrap::None);
        buffer.set_size(None, Some(line_height * 2.0));
        let attrs = Attrs::new().family(Family::SansSerif);
        buffer.set_text(text, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut self.font_system, false);
        buffer
    }

    fn shape_truncated_line(
        &mut self,
        text: &str,
        max_width_px: f32,
        font_size: f32,
        line_height: f32,
    ) -> Buffer {
        let full = self.shape_single_line(text, font_size, line_height);
        let full_w = full.layout_runs().next().map_or(0.0, |r| r.line_w);
        if full_w <= max_width_px + 0.5 {
            return full;
        }

        // Binary-search the longest character prefix that fits with `"…"` appended.
        let char_ends: Vec<usize> = text
            .char_indices()
            .map(|(i, ch)| i + ch.len_utf8())
            .collect();
        let mut lo = 0usize;
        let mut hi = char_ends.len();
        let mut best_buf: Option<Buffer> = None;

        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            let prefix = text[..char_ends[mid - 1]].trim_end();
            let candidate = format!("{prefix}…");
            let buf = self.shape_single_line(&candidate, font_size, line_height);
            let w = buf.layout_runs().next().map_or(0.0, |r| r.line_w);
            if w <= max_width_px + 0.5 {
                best_buf = Some(buf);
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }

        if let Some(buf) = best_buf {
            return buf;
        }

        // Even 1 char + ellipsis didn't fit; fall back to just `"…"` if it fits.
        let ell = self.shape_single_line("…", font_size, line_height);
        let ell_w = ell.layout_runs().next().map_or(0.0, |r| r.line_w);
        if ell_w <= max_width_px + 0.5 {
            ell
        } else {
            self.shape_single_line("", font_size, line_height)
        }
    }

    fn get_or_rasterize(&mut self, key: CacheKey) -> CachedGlyph {
        if let Some(&cached) = self.cache.get(&key) {
            return cached;
        }

        let Some(image) = self
            .swash_cache
            .get_image_uncached(&mut self.font_system, key)
        else {
            let empty = CachedGlyph {
                atlas_x: 0,
                atlas_y: 0,
                width: 0,
                height: 0,
                placement_left: 0,
                placement_top: 0,
                is_empty: true,
            };
            self.cache.insert(key, empty);
            return empty;
        };

        let gw = image.placement.width;
        let gh = image.placement.height;
        if gw == 0 || gh == 0 {
            let empty = CachedGlyph {
                atlas_x: 0,
                atlas_y: 0,
                width: 0,
                height: 0,
                placement_left: image.placement.left,
                placement_top: image.placement.top,
                is_empty: true,
            };
            self.cache.insert(key, empty);
            return empty;
        }

        // Allocate space in a shelf; reset the atlas once if full.
        let (ax, ay) = match self.allocate_shelf_rect(gw, gh) {
            Some(pos) => pos,
            None => {
                self.reset_atlas();
                match self.allocate_shelf_rect(gw, gh) {
                    Some(pos) => pos,
                    None => {
                        let empty = CachedGlyph {
                            atlas_x: 0,
                            atlas_y: 0,
                            width: 0,
                            height: 0,
                            placement_left: 0,
                            placement_top: 0,
                            is_empty: true,
                        };
                        return empty;
                    }
                }
            }
        };

        // Blit rasterized swash coverage/color pixels into RGBA8 atlas backing store.
        let stride = (self.width as usize) * 4;
        match image.content {
            SwashContent::Mask => {
                for row in 0..gh {
                    let dst_y = (ay + row) as usize;
                    let src_row = (row * gw) as usize;
                    for col in 0..gw {
                        let alpha = image.data[src_row + col as usize];
                        let dst_off = dst_y * stride + ((ax + col) as usize) * 4;
                        self.pixels[dst_off] = 255;
                        self.pixels[dst_off + 1] = 255;
                        self.pixels[dst_off + 2] = 255;
                        self.pixels[dst_off + 3] = alpha;
                    }
                }
            }
            SwashContent::Color => {
                for row in 0..gh {
                    let dst_y = (ay + row) as usize;
                    let src_row = (row * gw * 4) as usize;
                    let dst_off = dst_y * stride + (ax as usize) * 4;
                    let row_bytes = (gw as usize) * 4;
                    self.pixels[dst_off..dst_off + row_bytes]
                        .copy_from_slice(&image.data[src_row..src_row + row_bytes]);
                }
            }
            SwashContent::SubpixelMask => {
                for row in 0..gh {
                    let dst_y = (ay + row) as usize;
                    let src_row = (row * gw * 4) as usize;
                    for col in 0..gw {
                        let s = src_row + (col as usize) * 4;
                        let r = u16::from(image.data[s]);
                        let g = u16::from(image.data[s + 1]);
                        let b = u16::from(image.data[s + 2]);
                        let cov = ((r + g + b) / 3) as u8;
                        let dst_off = dst_y * stride + ((ax + col) as usize) * 4;
                        self.pixels[dst_off] = 255;
                        self.pixels[dst_off + 1] = 255;
                        self.pixels[dst_off + 2] = 255;
                        self.pixels[dst_off + 3] = cov;
                    }
                }
            }
        }

        let dirty = AtlasDirtyRect {
            x: ax.saturating_sub(GLYPH_PAD),
            y: ay.saturating_sub(GLYPH_PAD),
            width: (gw + GLYPH_PAD * 2).min(self.width - ax.saturating_sub(GLYPH_PAD)),
            height: (gh + GLYPH_PAD * 2).min(self.height - ay.saturating_sub(GLYPH_PAD)),
        };
        self.dirty_rect = Some(match self.dirty_rect {
            Some(prev) => prev.union(dirty),
            None => dirty,
        });

        let cached = CachedGlyph {
            atlas_x: ax,
            atlas_y: ay,
            width: gw,
            height: gh,
            placement_left: image.placement.left,
            placement_top: image.placement.top,
            is_empty: false,
        };
        self.cache.insert(key, cached);
        cached
    }

    fn allocate_shelf_rect(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        let need_w = w.checked_add(GLYPH_PAD)?;
        let need_h = h.checked_add(GLYPH_PAD)?;
        if need_w + GLYPH_PAD > self.width || need_h + GLYPH_PAD > self.height {
            return None;
        }

        // Best-fit existing shelf whose height matches closely (within 1.5x).
        let mut best_idx = None;
        let mut best_waste = u32::MAX;
        for (idx, shelf) in self.shelves.iter().enumerate() {
            if shelf.height >= h
                && shelf.height <= h.saturating_mul(2).max(16)
                && shelf.next_x + need_w <= self.width
            {
                let waste = shelf.height - h;
                if waste < best_waste {
                    best_waste = waste;
                    best_idx = Some(idx);
                }
            }
        }

        if let Some(idx) = best_idx {
            let shelf = &mut self.shelves[idx];
            let x = shelf.next_x;
            let y = shelf.y;
            shelf.next_x += need_w;
            return Some((x, y));
        }

        // Open a new shelf.
        if self.next_shelf_y + need_h <= self.height {
            let y = self.next_shelf_y;
            let shelf_h = h.max(12);
            self.next_shelf_y = y + shelf_h + GLYPH_PAD;
            self.shelves.push(Shelf {
                y,
                height: shelf_h,
                next_x: GLYPH_PAD + need_w,
            });
            return Some((GLYPH_PAD, y));
        }

        None
    }

    fn reset_atlas(&mut self) {
        self.pixels.fill(0);
        self.shelves.clear();
        self.next_shelf_y = GLYPH_PAD;
        self.cache.clear();
        self.generation = self.generation.saturating_add(1);
        self.dirty_rect = Some(AtlasDirtyRect {
            x: 0,
            y: 0,
            width: self.width,
            height: self.height,
        });
    }
}

fn build_embedded_font_system() -> FontSystem {
    let mut db = Database::new();
    db.load_font_source(Source::Binary(Arc::new(EMBEDDED_FONT_BYTES)));
    db.set_sans_serif_family("Inter");
    db.set_serif_family("Inter");
    db.set_monospace_family("Inter");
    FontSystem::new_with_locale_and_db("en-US".to_string(), db)
}

/// Convenience one-shot text width measurement at `font_size_px` physical pixels.
#[must_use]
pub fn measure_text_width(text: &str, font_size_px: f32) -> f32 {
    let mut atlas = GlyphAtlas::with_dimensions(256, 256);
    atlas.measure_text_width(text, font_size_px)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vector_glyph_atlas_packs_hidpi_antialiased_glyphs_and_tracks_dirty_rect() {
        let mut atlas = GlyphAtlas::new();
        assert!(atlas.take_dirty_rect().is_some());
        assert!(atlas.take_dirty_rect().is_none());

        let (glyphs_1x, w_1x, h_1x) = atlas.layout_text_line("Poise Compositor", 400.0, 14.0);
        assert!(!glyphs_1x.is_empty());
        assert!(w_1x > 60.0);
        assert!(h_1x >= 16.0);
        let dirty_1x = atlas
            .take_dirty_rect()
            .expect("packing new glyphs marks dirty rect");
        assert!(dirty_1x.width > 0 && dirty_1x.height > 0);

        // Second identical layout hits the shelf cache with zero dirty pixels.
        let (glyphs_repeat, _, _) = atlas.layout_text_line("Poise Compositor", 400.0, 14.0);
        assert_eq!(glyphs_1x, glyphs_repeat);
        assert!(
            atlas.take_dirty_rect().is_none(),
            "cached glyphs must not re-dirty the GPU atlas"
        );

        // HiDPI 2x renders sharper, larger vector glyphs (approx 2x dimensions).
        let (glyphs_2x, w_2x, h_2x) = atlas.layout_text_line("Poise Compositor", 800.0, 28.0);
        assert!(!glyphs_2x.is_empty());
        assert!(
            w_2x > w_1x * 1.7 && w_2x < w_1x * 2.3,
            "2x HiDPI width should scale cleanly: 1x={w_1x}, 2x={w_2x}"
        );
        assert!(h_2x > h_1x * 1.7);

        // Verify real anti-aliased grayscale coverage values (intermediate alpha, not 1-bit bitmap).
        let has_antialiased_edge = atlas
            .pixels()
            .chunks_exact(4)
            .any(|px| px[3] > 16 && px[3] < 240);
        assert!(
            has_antialiased_edge,
            "swash rasterization must emit smooth anti-aliased coverage"
        );
    }

    #[test]
    fn layout_truncates_with_ellipsis_when_width_is_constrained() {
        let mut atlas = GlyphAtlas::new();
        let text = "Alacritty — ~/git/personal/poise";
        let full_w = atlas.measure_text_width(text, 14.0);
        assert!(full_w > 150.0);

        let (glyphs, total_w, line_h) = atlas.layout_text_line(text, 80.0, 14.0);
        assert!(!glyphs.is_empty());
        assert!(
            total_w <= 80.5,
            "truncated width {total_w} must fit within 80px"
        );
        assert!(line_h >= 16.0);
    }

    #[test]
    fn proportional_advances_give_narrow_i_and_wide_m() {
        let mut atlas = GlyphAtlas::new();
        let wi = atlas.measure_text_width("i", 16.0);
        let wm = atlas.measure_text_width("m", 16.0);
        assert!(
            wi < wm * 0.5,
            "expected proportional width: i={wi} << m={wm}"
        );
    }

    #[test]
    fn nordic_and_unicode_punctuation_rasterize_cleanly() {
        let mut atlas = GlyphAtlas::new();
        let (glyphs, width, _) = atlas.layout_text_line("ÅÄÖ åäö Øø Éé — – … •", 500.0, 16.0);
        assert!(glyphs.len() >= 12);
        assert!(width > 80.0);
    }

    #[test]
    fn shelf_packer_resets_cleanly_when_small_atlas_fills() {
        let mut atlas = GlyphAtlas::with_dimensions(64, 64);
        let gen0 = atlas.generation();
        // Pack large glyphs until the tiny 64x64 atlas wraps around.
        for size in [20.0, 24.0, 28.0, 32.0, 36.0] {
            let (glyphs, _, _) = atlas.layout_text_line("ABCDEFGH", 500.0, size);
            assert!(!glyphs.is_empty());
        }
        assert!(
            atlas.generation() > gen0,
            "expected atlas generation bump on overflow reset"
        );
    }
}
