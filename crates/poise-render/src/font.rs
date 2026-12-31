//! Real vector HiDPI typography powered by `cosmic-text` + `swash` with a dynamic
//! shelf-packed GPU glyph atlas texture.
//!
//! Two font sources ([`FontSource`]):
//!
//! - **Embedded**: `Inter Regular` and `Inter Bold` 3.019 (SIL OFL 1.1), compiled in. The
//!   default, and what every test and golden frame uses, so GitHub and `llvmpipe`
//!   goldens never depend on the host's fonts. Bold is there so tests can exercise weights.
//! - **System**: the fonts fontconfig's configuration names (read by `fontdb`, no libfontconfig),
//!   plus Inter as the last resort, with per-glyph fallback to colour emoji and CJK fonts. The
//!   compositor selects it at startup with [`configure_fonts`]; the database loads on a helper
//!   thread while the backend starts.
//!
//! The family, weight, style and size come from a [`FontDescription`] (sway's `font` directive).

mod system;

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use cosmic_text::{
    Buffer, CacheKey, FontSystem, Metrics, Shaping, SubpixelBin, SwashCache, SwashContent, Wrap,
};
use poise_types::{TextFont, TextMeasure, TextRender};

use system::{GLOBAL_GENERATION, TextStyle, build_font_system, global_settings, label_attrs};

pub use system::{
    FontSettings, FontSource, configure_fonts, preload_system_fonts, update_font_description,
};

/// Embedded SIL OFL 1.1 `Inter Regular` vector font bytes (deterministic, zero host dependency).
pub const EMBEDDED_FONT_BYTES: &[u8] = include_bytes!("../assets/fonts/Inter-Regular.ttf");

/// Embedded SIL OFL 1.1 `Inter Bold` 3.019 (the release's `Inter Desktop/Inter-Bold.otf`,
/// unmodified), for weights of 600 and up in the embedded source only.
pub const EMBEDDED_BOLD_FONT_BYTES: &[u8] = include_bytes!("../assets/fonts/Inter-Bold.otf");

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
    /// `true` for a colour glyph (emoji): draw its texels, not the text colour.
    pub color: bool,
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
    color: bool,
}

/// Dynamic shelf-packed RGBA8 glyph atlas backed by `cosmic-text` shaping & `swash` rasterization.
///
/// Glyphs are white with coverage in alpha, except colour glyphs (emoji), which keep their colour:
/// [`PositionedGlyph::color`] tells them apart.
pub struct GlyphAtlas {
    font_system: FontSystem,
    text_style: TextStyle,
    /// `Some(generation)` when the atlas follows [`configure_fonts`]; `None` when its fonts were
    /// given to it.
    settings_generation: Option<u64>,
    swash_cache: SwashCache,
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    shelves: Vec<Shelf>,
    next_shelf_y: u32,
    /// Rasterized glyphs by key and whether they were drawn as pixel glyphs.
    cache: HashMap<(CacheKey, bool), CachedGlyph>,
    generation: u64,
    dirty_rect: Option<AtlasDirtyRect>,
    /// What [`GlyphAtlas::line_height`] found, by font and size: every title bar asks on every
    /// draw. A desktop has a handful of them.
    line_heights: Vec<(TextFont, f32, f32)>,
    /// The lines that were shaped, by their text. Every frame draws the same few again, and one
    /// that is cut is shaped several times to find where.
    lines: HashMap<String, Vec<ShapedLine>>,
}

/// Where each glyph of a line goes, in pixels from its start.
type LineGlyphs = Arc<[(i32, i32, CacheKey)]>;

/// A line of text in one font, size and width: where each glyph goes, and how long it is.
struct ShapedLine {
    font: TextFont,
    font_size: f32,
    max_width: f32,
    glyphs: LineGlyphs,
    width: f32,
}

/// Not more texts than this are kept, and of each not more than [`MAX_WAYS`]: then they start over.
const MAX_LINES: usize = 256;
const MAX_WAYS: usize = 8;

/// More sizes than this at once are not a desktop's; they start over.
const MAX_LINE_HEIGHTS: usize = 64;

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

    /// Create a new dynamic shelf-packed glyph atlas with explicit dimensions. It uses the fonts
    /// [`configure_fonts`] set (the embedded font until something calls it) and follows changes.
    #[must_use]
    pub fn with_dimensions(width: u32, height: u32) -> Self {
        let (generation, settings) = global_settings();
        let mut atlas = Self::with_dimensions_and_fonts(width, height, &settings);
        atlas.settings_generation = Some(generation);
        atlas
    }

    /// Create an atlas with these fonts, which [`configure_fonts`] does not change.
    #[must_use]
    pub fn with_fonts(settings: &FontSettings) -> Self {
        Self::with_dimensions_and_fonts(DEFAULT_ATLAS_W, DEFAULT_ATLAS_H, settings)
    }

    /// Create an atlas with explicit dimensions and these fonts, which [`configure_fonts`] does
    /// not change.
    #[must_use]
    pub fn with_dimensions_and_fonts(width: u32, height: u32, settings: &FontSettings) -> Self {
        let width = width.max(64);
        let height = height.max(64);
        let (font_system, text_style) = build_font_system(settings);
        let swash_cache = SwashCache::new();
        Self {
            font_system,
            text_style,
            settings_generation: None,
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
            line_heights: Vec::new(),
            lines: HashMap::new(),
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

    /// The configured font size in logical pixels (sway's `font … 10` is `13.33`), if any.
    /// Callers scale it to physical pixels and pass it as `font_size_px`. It applies only to
    /// labels whose family is [`FontFamily::Configured`].
    pub fn configured_size_px(&mut self) -> Option<f32> {
        self.follow_global_settings();
        self.text_style.size_px
    }

    /// Rebuild the font system when [`configure_fonts`] changed the settings this atlas follows.
    /// Clears the atlas, so glyph UVs from before are stale (the generation says so).
    fn follow_global_settings(&mut self) {
        let Some(mine) = self.settings_generation else {
            return;
        };
        if GLOBAL_GENERATION.load(Ordering::Acquire) == mine {
            return;
        }
        let (generation, settings) = global_settings();
        let (font_system, text_style) = build_font_system(&settings);
        self.font_system = font_system;
        self.text_style = text_style;
        self.line_heights.clear();
        self.lines.clear();
        self.swash_cache = SwashCache::new();
        self.settings_generation = Some(generation);
        self.reset_atlas();
    }

    /// Measure the shaped horizontal advance width of `text` in `font` at `font_size_px`
    /// physical pixels. Uses the same fonts and fallback as [`GlyphAtlas::layout_text_line`].
    pub fn measure_text_width(&mut self, text: &str, font: &TextFont, font_size_px: f32) -> f32 {
        self.follow_global_settings();
        if text.is_empty() {
            return 0.0;
        }
        let font_size = font_size_px.clamp(6.0, 256.0);
        let line_height = (font_size * 1.25).ceil().max(font_size + 2.0);
        let buf = self.shape_single_line(text, font, font_size, line_height);
        buf.layout_runs().next().map_or(0.0, |run| run.line_w)
    }

    /// The height of `font` at `font_size_px` as sway takes it from Pango (`get_text_metrics`:
    /// integer ascent plus integer descent): ascent and descent of the face the font resolves
    /// to, scaled to the size, each rounded down, added. Falls back to the layout line height
    /// when the font has no glyph for a probe character.
    pub fn line_height(&mut self, font: &TextFont, font_size_px: f32) -> f32 {
        self.follow_global_settings();
        let font_size = font_size_px.clamp(6.0, 256.0);
        let known = |(f, size, _): &&(TextFont, f32, f32)| *size == font_size && f == font;
        if let Some((.., height)) = self.line_heights.iter().find(known) {
            return *height;
        }
        let height = self.find_line_height(font, font_size);
        if self.line_heights.len() == MAX_LINE_HEIGHTS {
            self.line_heights.clear();
        }
        self.line_heights.push((font.clone(), font_size, height));
        height
    }

    fn find_line_height(&mut self, font: &TextFont, font_size: f32) -> f32 {
        let layout_height = (font_size * 1.25).ceil().max(font_size + 2.0);
        let buf = self.shape_single_line("x", font, font_size, layout_height);
        let face = buf
            .layout_runs()
            .next()
            .and_then(|run| run.glyphs.first().map(|g| (g.font_id, g.font_weight)));
        let Some((id, weight)) = face else {
            return layout_height;
        };
        let Some(face) = self.font_system.get_font(id, weight) else {
            return layout_height;
        };
        let m = face.metrics();
        if m.units_per_em == 0 {
            return layout_height;
        }
        // skrifa's descent is negative, as in the font tables. The small slack keeps a value
        // that is a whole pixel up to float error from rounding down a pixel less.
        let px = |units: f32| (units * font_size / f32::from(m.units_per_em) + 1e-3).floor();
        px(m.ascent) + px(-m.descent)
    }

    /// Shape, truncate with `…` if wider than `max_width_px`, rasterize into the shelf-packed
    /// atlas, and return `(glyphs, total_width_px, line_height_px)`.
    pub fn layout_text_line(
        &mut self,
        text: &str,
        font: &TextFont,
        max_width_px: f32,
        font_size_px: f32,
    ) -> (Vec<PositionedGlyph>, f32, f32) {
        self.follow_global_settings();
        let font_size = font_size_px.clamp(6.0, 256.0);
        let line_height = (font_size * 1.25).ceil().max(font_size + 2.0);
        if text.is_empty() || max_width_px <= 1.0 {
            return (Vec::new(), 0.0, line_height);
        }

        let pixel = font.render == TextRender::Pixel;
        let (physical_glyphs, total_w) = self.shaped_line(text, font, max_width_px, font_size);

        // Ensure every glyph fits in the current atlas generation. If packing triggers a reset
        // mid-run, retry once cleanly so all returned UVs belong to the same atlas state.
        for attempt in 0..2 {
            let start_gen = self.generation;
            let mut out = Vec::with_capacity(physical_glyphs.len());
            let mut reset_happened = false;

            let atlas_w = self.width as f32;
            let atlas_h = self.height as f32;

            for &(px_x, px_y, key) in physical_glyphs.iter() {
                let entry = self.get_or_rasterize(key, pixel);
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
                    color: entry.color,
                });
            }

            if !reset_happened || attempt == 1 {
                return (out, total_w, line_height);
            }
        }

        (Vec::new(), total_w, line_height)
    }

    /// The glyphs of `text`, cut with `…` to `max_width`, and how wide they are: as shaped before,
    /// if it was.
    fn shaped_line(
        &mut self,
        text: &str,
        font: &TextFont,
        max_width: f32,
        font_size: f32,
    ) -> (LineGlyphs, f32) {
        let known = self.lines.get(text).and_then(|ways| {
            ways.iter().find(|line| {
                line.font_size == font_size && line.max_width == max_width && line.font == *font
            })
        });
        if let Some(line) = known {
            return (Arc::clone(&line.glyphs), line.width);
        }
        let line_height = (font_size * 1.25).ceil().max(font_size + 2.0);
        let buf = self.shape_truncated_line(text, font, max_width, font_size, line_height);
        let pixel = font.render == TextRender::Pixel;
        let (glyphs, width) = buf.layout_runs().next().map_or_else(
            || (Arc::default(), 0.0),
            |run| {
                let glyphs = run.glyphs.iter().map(|g| {
                    let mut phys = g.physical((0.0, run.line_y), 1.0);
                    if pixel {
                        // Whole pixels: round the position and drop the subpixel offset.
                        let x = (phys.x as f32 + phys.cache_key.x_bin.as_float()).round() as i32;
                        let y = (phys.y as f32 + phys.cache_key.y_bin.as_float()).round() as i32;
                        phys.cache_key.x_bin = SubpixelBin::Zero;
                        phys.cache_key.y_bin = SubpixelBin::Zero;
                        (phys.x, phys.y) = (x, y);
                    }
                    (phys.x, phys.y, phys.cache_key)
                });
                (glyphs.collect(), run.line_w)
            },
        );
        if self.lines.len() >= MAX_LINES && !self.lines.contains_key(text) {
            self.lines.clear();
        }
        let ways = self.lines.entry(text.to_string()).or_default();
        if ways.len() == MAX_WAYS {
            ways.clear();
        }
        ways.push(ShapedLine {
            font: font.clone(),
            font_size,
            max_width,
            glyphs: Arc::clone(&glyphs),
            width,
        });
        (glyphs, width)
    }

    fn shape_single_line(
        &mut self,
        text: &str,
        font: &TextFont,
        font_size: f32,
        line_height: f32,
    ) -> Buffer {
        let mut buffer = Buffer::new(&mut self.font_system, Metrics::new(font_size, line_height));
        buffer.set_wrap(Wrap::None);
        buffer.set_size(None, Some(line_height * 2.0));
        let attrs = label_attrs(&self.text_style, font);
        buffer.set_text(text, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut self.font_system, false);
        buffer
    }

    /// `(glyph id, font family)` of each shaped glyph in `text`; glyph id `0` is a missing glyph.
    #[cfg(test)]
    fn shaped_glyphs(&mut self, text: &str) -> Vec<(u16, String)> {
        let buf = self.shape_single_line(text, &TextFont::default(), 16.0, 20.0);
        let ids: Vec<(u16, cosmic_text::fontdb::ID)> = buf
            .layout_runs()
            .flat_map(|run| run.glyphs.iter().map(|g| (g.glyph_id, g.font_id)))
            .collect();
        ids.into_iter()
            .map(|(glyph, font)| {
                let family = self
                    .font_system
                    .db()
                    .face(font)
                    .and_then(|f| f.families.first().map(|(n, _)| n.clone()))
                    .unwrap_or_default();
                (glyph, family)
            })
            .collect()
    }

    fn shape_truncated_line(
        &mut self,
        text: &str,
        font: &TextFont,
        max_width_px: f32,
        font_size: f32,
        line_height: f32,
    ) -> Buffer {
        let full = self.shape_single_line(text, font, font_size, line_height);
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
            let buf = self.shape_single_line(&candidate, font, font_size, line_height);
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
        let ell = self.shape_single_line("…", font, font_size, line_height);
        let ell_w = ell.layout_runs().next().map_or(0.0, |r| r.line_w);
        if ell_w <= max_width_px + 0.5 {
            ell
        } else {
            self.shape_single_line("", font, font_size, line_height)
        }
    }

    /// Rasterize `key` into the atlas once. A `pixel` glyph has hard edges (coverage below half
    /// is dropped, the rest is full) and a colour glyph is left out of it.
    fn get_or_rasterize(&mut self, key: CacheKey, pixel: bool) -> CachedGlyph {
        if let Some(&cached) = self.cache.get(&(key, pixel)) {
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
                color: false,
            };
            self.cache.insert((key, pixel), empty);
            return empty;
        };

        let gw = image.placement.width;
        let gh = image.placement.height;
        if gw == 0 || gh == 0 || (pixel && matches!(image.content, SwashContent::Color)) {
            let empty = CachedGlyph {
                atlas_x: 0,
                atlas_y: 0,
                width: 0,
                height: 0,
                placement_left: image.placement.left,
                placement_top: image.placement.top,
                is_empty: true,
                color: false,
            };
            self.cache.insert((key, pixel), empty);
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
                            color: false,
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
                        let alpha = hard_edge(image.data[src_row + col as usize], pixel);
                        let dst_off = dst_y * stride + ((ax + col) as usize) * 4;
                        self.pixels[dst_off] = 255;
                        self.pixels[dst_off + 1] = 255;
                        self.pixels[dst_off + 2] = 255;
                        self.pixels[dst_off + 3] = alpha;
                    }
                }
            }
            SwashContent::Color => {
                // Straight sRGB from swash, stored premultiplied so bilinear sampling at glyph
                // edges does not bleed the transparent black around it. The shader undoes it.
                for row in 0..gh {
                    let dst_y = (ay + row) as usize;
                    let src_row = (row * gw * 4) as usize;
                    for col in 0..gw {
                        let s = src_row + (col as usize) * 4;
                        let a = u16::from(image.data[s + 3]);
                        let dst_off = dst_y * stride + ((ax + col) as usize) * 4;
                        for c in 0..3 {
                            let v = u16::from(image.data[s + c]);
                            self.pixels[dst_off + c] = ((v * a + 127) / 255) as u8;
                        }
                        self.pixels[dst_off + 3] = a as u8;
                    }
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
                        let cov = hard_edge(((r + g + b) / 3) as u8, pixel);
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
            color: matches!(image.content, SwashContent::Color),
        };
        self.cache.insert((key, pixel), cached);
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

/// Coverage as drawn: unchanged, or for a pixel glyph all or nothing.
const fn hard_edge(coverage: u8, pixel: bool) -> u8 {
    if !pixel {
        coverage
    } else if coverage >= 128 {
        255
    } else {
        0
    }
}

/// Convenience one-shot text width measurement of `text` in the configured font at
/// `font_size_px` pixels. Builds a font system on each call: keep a [`RendererTextMeasure`] to
/// measure often.
#[must_use]
pub fn measure_text_width(text: &str, font_size_px: f32) -> f32 {
    measure_text_width_in(text, &TextFont::default(), font_size_px)
}

/// [`measure_text_width`] in `font`.
#[must_use]
pub fn measure_text_width_in(text: &str, font: &TextFont, font_size_px: f32) -> f32 {
    let mut atlas = GlyphAtlas::with_dimensions(64, 64);
    atlas.measure_text_width(text, font, font_size_px)
}

/// [`TextMeasure`] with the fonts the renderer draws with: it follows [`configure_fonts`] as
/// the renderer's atlases do. Measuring rasterizes nothing.
pub struct RendererTextMeasure {
    atlas: Mutex<GlyphAtlas>,
}

impl std::fmt::Debug for RendererTextMeasure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RendererTextMeasure")
            .finish_non_exhaustive()
    }
}

impl Default for RendererTextMeasure {
    fn default() -> Self {
        Self::new()
    }
}

impl RendererTextMeasure {
    #[must_use]
    pub fn new() -> Self {
        Self {
            atlas: Mutex::new(GlyphAtlas::with_dimensions(64, 64)),
        }
    }
}

impl TextMeasure for RendererTextMeasure {
    fn text_width(&self, text: &str, font: &TextFont, size_px: f32) -> f32 {
        self.atlas
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .measure_text_width(text, font, size_px)
    }

    fn line_height(&self, font: &TextFont, size_px: f32) -> f32 {
        self.atlas
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .line_height(font, size_px)
    }
}

#[cfg(test)]
mod tests;
