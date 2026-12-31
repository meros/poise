//! Drawing into memory: boxes, rounded boxes and text. Enough for plain windows, without OpenGL.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use cosmic_text::fontdb::Source;
use cosmic_text::{
    Attrs, Buffer, Color, Family, FontSystem, Metrics, Shaping, SwashCache, Weight, Wrap,
};

// Inter, SIL OFL 1.1: the text looks the same everywhere, also where no fonts are installed.
const REGULAR: &[u8] = include_bytes!("../../poise-render/assets/fonts/Inter-Regular.ttf");
const BOLD: &[u8] = include_bytes!("../../poise-render/assets/fonts/Inter-Bold.otf");

/// Shaped texts that are kept. A window shows fewer; a long log pushes the old ones out.
const MOST_TEXTS: usize = 1500;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    #[must_use]
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    #[must_use]
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }
}

/// How a text looks: size in points of the surface, `0xAARRGGBB`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Style {
    pub size: f32,
    pub bold: bool,
    pub colour: u32,
}

/// The fonts, and the texts that were laid out.
pub struct Painter {
    fonts: FontSystem,
    glyphs: SwashCache,
    texts: HashMap<Key, Buffer>,
}

#[derive(PartialEq, Eq, Hash)]
struct Key {
    text: String,
    size: u32,
    bold: bool,
    width: Option<u32>,
}

impl Default for Painter {
    fn default() -> Self {
        let bytes = |b: &'static [u8]| Source::Binary(Arc::new(b));
        Self {
            // With the fonts of the system behind it, for the scripts that Inter does not have.
            fonts: FontSystem::new_with_fonts([bytes(REGULAR), bytes(BOLD)]),
            glyphs: SwashCache::new(),
            texts: HashMap::new(),
        }
    }
}

impl Painter {
    /// `text` laid out for `scale`, on lines of `width` or on one line.
    fn lay_out(&mut self, text: &str, style: Style, width: Option<f32>, scale: f32) -> &mut Buffer {
        if self.texts.len() > MOST_TEXTS {
            self.texts.clear();
        }
        let size = style.size * scale;
        let width = width.map(|w| w * scale);
        let key = Key {
            text: text.to_owned(),
            size: size.to_bits(),
            bold: style.bold,
            width: width.map(f32::to_bits),
        };
        let fonts = &mut self.fonts;
        self.texts.entry(key).or_insert_with(|| {
            let mut buffer = Buffer::new(fonts, Metrics::relative(size, 1.45));
            buffer.set_wrap(if width.is_some() {
                Wrap::WordOrGlyph
            } else {
                Wrap::None
            });
            buffer.set_size(width, None);
            let weight = if style.bold {
                Weight::BOLD
            } else {
                Weight::NORMAL
            };
            let attrs = Attrs::new().family(Family::Name("Inter")).weight(weight);
            buffer.set_text(text, &attrs, Shaping::Advanced, None);
            buffer.shape_until_scroll(fonts, false);
            buffer
        })
    }

    /// The size of `text`, in points.
    pub fn measure(
        &mut self,
        text: &str,
        style: Style,
        width: Option<f32>,
        scale: f32,
    ) -> (f32, f32) {
        let buffer = self.lay_out(text, style, width, scale);
        let (mut w, mut h) = (0.0_f32, 0.0);
        for run in buffer.layout_runs() {
            w = w.max(run.line_w);
            h += run.line_height;
        }
        (w / scale, h / scale)
    }
}

/// The painter of this process: reading the fonts takes a while.
pub fn painter() -> MutexGuard<'static, Painter> {
    static SHARED: OnceLock<Mutex<Painter>> = OnceLock::new();
    let shared = SHARED.get_or_init(Mutex::default);
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A picture that is being drawn. Positions are in points; `scale` pixels make one.
pub struct Canvas {
    pub width: usize,
    pub height: usize,
    pub scale: f32,
    /// `0xAARRGGBB`, premultiplied, as `wl_shm` wants it.
    pub pixels: Vec<u32>,
    clip: [i32; 4],
}

impl Canvas {
    #[must_use]
    pub fn new(width: usize, height: usize, scale: f32, colour: u32) -> Self {
        Self {
            width,
            height,
            scale,
            pixels: vec![colour; width * height],
            clip: [0, 0, width as i32, height as i32],
        }
    }

    /// Draw only inside `rect`, or everywhere again.
    pub fn clip(&mut self, rect: Option<Rect>) {
        let (w, h) = (self.width as i32, self.height as i32);
        self.clip = rect.map_or([0, 0, w, h], |r| {
            let at = |v: f32| (v * self.scale).round() as i32;
            [
                at(r.x).max(0),
                at(r.y).max(0),
                at(r.x + r.w).min(w),
                at(r.y + r.h).min(h),
            ]
        });
    }

    fn blend(&mut self, x: i32, y: i32, colour: u32, cover: f32) {
        let [x0, y0, x1, y1] = self.clip;
        if x < x0 || y < y0 || x >= x1 || y >= y1 {
            return;
        }
        let at = &mut self.pixels[y as usize * self.width + x as usize];
        let alpha = (colour >> 24) as f32 / 255.0 * cover;
        let mix = |shift: u32, new: f32| {
            let old = ((*at >> shift) & 0xff) as f32;
            ((new * alpha + old * (1.0 - alpha)).round() as u32).min(255) << shift
        };
        let part = |shift: u32| ((colour >> shift) & 0xff) as f32;
        *at = mix(24, 255.0) | mix(16, part(16)) | mix(8, part(8)) | mix(0, part(0));
    }

    /// A box with corners of `radius`.
    pub fn fill(&mut self, rect: Rect, radius: f32, colour: u32) {
        let s = self.scale;
        let (x0, y0) = (rect.x * s, rect.y * s);
        let (x1, y1) = (x0 + rect.w * s, y0 + rect.h * s);
        let radius = (radius * s).min((x1 - x0) / 2.0).min((y1 - y0) / 2.0);
        for y in (y0.floor() as i32).max(self.clip[1])..(y1.ceil() as i32).min(self.clip[3]) {
            for x in (x0.floor() as i32).max(self.clip[0])..(x1.ceil() as i32).min(self.clip[2]) {
                let (cx, cy) = (x as f32 + 0.5, y as f32 + 0.5);
                // How far the middle of the pixel is outside of the box: below zero inside.
                let dx = (x0 + radius - cx).max(cx - (x1 - radius));
                let dy = (y0 + radius - cy).max(cy - (y1 - radius));
                let out = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - radius;
                let cover = (0.5 - out).clamp(0.0, 1.0);
                if cover > 0.0 {
                    self.blend(x, y, colour, cover);
                }
            }
        }
    }

    /// Draws `text` with its top left corner at `(x, y)` and returns its height.
    pub fn text(
        &mut self,
        painter: &mut Painter,
        (x, y): (f32, f32),
        text: &str,
        style: Style,
        width: Option<f32>,
    ) -> f32 {
        let (_, height) = painter.measure(text, style, width, self.scale);
        let (left, top) = (
            (x * self.scale).round() as i32,
            (y * self.scale).round() as i32,
        );
        let seen = top < self.clip[3] && top + (height * self.scale).ceil() as i32 > self.clip[1];
        if !seen {
            return height;
        }
        painter.lay_out(text, style, width, self.scale);
        let key = Key {
            text: text.to_owned(),
            size: (style.size * self.scale).to_bits(),
            bold: style.bold,
            width: width.map(|w| (w * self.scale).to_bits()),
        };
        let Painter {
            fonts,
            glyphs,
            texts,
        } = painter;
        let Some(buffer) = texts.get_mut(&key) else {
            return height;
        };
        let [_, r, g, b] = style.colour.to_be_bytes();
        buffer.draw(
            fonts,
            glyphs,
            Color::rgb(r, g, b),
            |gx, gy, w, h, colour| {
                let argb = colour.0;
                for dy in 0..h as i32 {
                    for dx in 0..w as i32 {
                        self.blend(left + gx + dx, top + gy + dy, argb, 1.0);
                    }
                }
            },
        );
        height
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STYLE: Style = Style {
        size: 14.0,
        bold: false,
        colour: 0xff00_0000,
    };

    #[test]
    fn text_is_drawn_where_it_is_measured() {
        let mut painter = Painter::default();
        for scale in [1.0, 1.25, 2.0] {
            let mut canvas = Canvas::new(400, 100, scale, 0xffff_ffff);
            let (w, h) = painter.measure("Fussy", STYLE, None, scale);
            canvas.text(&mut painter, (10.0, 10.0), "Fussy", STYLE, None);
            let dark = canvas.pixels.iter().enumerate();
            let dark = dark.filter(|(_, p)| **p != 0xffff_ffff);
            let (mut left, mut right, mut low) = (f32::MAX, 0.0_f32, 0.0_f32);
            for (i, _) in dark {
                left = left.min((i % 400) as f32 / scale);
                right = right.max((i % 400) as f32 / scale);
                low = low.max((i / 400) as f32 / scale);
            }
            assert!(left >= 9.0 && right <= 12.0 + w && low <= 10.0 + h);
            assert!(right > 0.8 * w, "nothing was drawn at scale {scale}");
        }
    }

    #[test]
    fn long_text_wraps_and_the_clip_holds() {
        let mut painter = Painter::default();
        let one = painter.measure("word", STYLE, Some(100.0), 1.0).1;
        let many = painter
            .measure(&"word ".repeat(30), STYLE, Some(100.0), 1.0)
            .1;
        assert!(many > 5.0 * one);
        let mut canvas = Canvas::new(50, 50, 1.0, 0);
        canvas.clip(Some(Rect::new(10.0, 10.0, 5.0, 5.0)));
        canvas.fill(Rect::new(0.0, 0.0, 50.0, 50.0), 0.0, 0xffff_ffff);
        assert_eq!(canvas.pixels.iter().filter(|p| **p == u32::MAX).count(), 25);
        assert_eq!(canvas.pixels.iter().filter(|p| **p == 0).count(), 2475);
    }
}
