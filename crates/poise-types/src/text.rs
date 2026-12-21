//! The font a text label asks for, and how a look measures text without depending on the
//! renderer.

use std::sync::Arc;

/// Which family a label is shaped with.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum FontFamily {
    /// The configured font (sway's `font`), including its size, which then wins over the
    /// label's own size. Without a configured font this is the source's sans-serif.
    #[default]
    Configured,
    /// The generic sans-serif family.
    SansSerif,
    /// The generic monospace family.
    Monospace,
    /// A family by name: an installed one, or one a look registered with the renderer.
    /// Glyphs it lacks fall back as for the configured font.
    Named(Arc<str>),
}

/// How glyphs are rasterized.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum TextRender {
    /// Antialiased outlines at subpixel positions.
    #[default]
    Antialiased,
    /// Whole-pixel positions and hard edges, for pixel fonts: each pixel is either covered or
    /// not. Colour glyphs (emoji) are left out.
    Pixel,
}

/// The font of a text label. The default is the configured font, unchanged.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct TextFont {
    pub family: FontFamily,
    /// CSS weight (400 regular, 700 bold); `None` keeps the family's configured weight (400 for
    /// a family that has none configured).
    pub weight: Option<u16>,
    pub render: TextRender,
}

impl TextFont {
    /// A named family at its regular weight, antialiased.
    #[must_use]
    pub fn named(family: &str) -> Self {
        Self {
            family: FontFamily::Named(Arc::from(family)),
            ..Self::default()
        }
    }

    /// The same font with this weight.
    #[must_use]
    pub fn with_weight(mut self, weight: u16) -> Self {
        self.weight = Some(weight);
        self
    }

    /// The same font with this rasterization.
    #[must_use]
    pub fn with_render(mut self, render: TextRender) -> Self {
        self.render = render;
        self
    }
}

/// Measures text the way the renderer draws it: the same fonts, fallback and shaping. The
/// renderer implements it; a look gets one from the compositor, so it never depends on the
/// renderer itself.
pub trait TextMeasure: std::fmt::Debug + Send + Sync {
    /// The advance width of `text` on one line, in the same pixels as `size_px`.
    fn text_width(&self, text: &str, font: &TextFont, size_px: f32) -> f32;

    /// The height of `font` at `size_px` as sway takes it from Pango: ascent and descent of its
    /// primary face, each rounded down to a whole pixel, added. Sway's title bar is this plus
    /// twice its vertical padding.
    fn line_height(&self, font: &TextFont, size_px: f32) -> f32;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_font_is_the_configured_one_antialiased() {
        let f = TextFont::default();
        assert_eq!(f.family, FontFamily::Configured);
        assert_eq!(f.weight, None);
        assert_eq!(f.render, TextRender::Antialiased);
        let p = TextFont::named("Fixed")
            .with_weight(700)
            .with_render(TextRender::Pixel);
        assert_eq!(p.family, FontFamily::Named(Arc::from("Fixed")));
        assert_eq!(p.weight, Some(700));
        assert_eq!(p.render, TextRender::Pixel);
    }
}
